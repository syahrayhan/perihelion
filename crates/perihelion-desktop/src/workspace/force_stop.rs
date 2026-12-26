//! Force stop, as in T3 Code: for an agent that does not answer Stop, the chat
//! says it is stopping and then offers to kill the agent's processes.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, AppContext as _, Context, IntoElement as _, ParentElement as _, Styled as _, Task,
    div, prelude::FluentBuilder as _,
};
use perihelion_acp::AgentEvent;
use perihelion_core::{RunId, ThreadId};

use super::render::timeline::duration_label;
use super::{OpenThread, Workspace};
use crate::theme;

/// How long a Stop waits for the agent to confirm before Force stop is
/// offered; T3's `ACP_STOP_CONFIRM_TIMEOUT_MS`.
pub(super) const STOP_CONFIRM: Duration = Duration::from_secs(10);

/// A Stop the agent has not confirmed yet.
pub(super) struct StopAsked {
    pub(super) run: RunId,
    pub(super) since: Instant,
}

/// The Stop of a chat's running turn.
pub(super) struct RunStop {
    pub(super) run: RunId,
    pub(super) waited: Duration,
}

impl RunStop {
    pub(super) fn unresponsive(&self) -> bool {
        self.waited >= STOP_CONFIRM
    }
}

impl Workspace {
    /// The unconfirmed Stop of `chat`, if one is waiting.
    pub(super) fn run_stop(&self, chat: &ThreadId) -> Option<RunStop> {
        self.live
            .values()
            .filter(|live| live.thread_id == *chat && live.stop_requested)
            .find_map(|live| {
                let asked = live.stop_asked.as_ref()?;
                (live.recorder.as_ref()?.run_id() == &asked.run).then(|| RunStop {
                    run: asked.run.clone(),
                    waited: asked.since.elapsed(),
                })
            })
    }

    /// Call after a Stop was sent: starts the wait for its confirmation.
    pub(super) fn note_stops(&mut self, cx: &mut Context<Self>) {
        let mut asked = Vec::new();
        for live in self.live.values_mut() {
            let Some(run) = live.recorder.as_ref().map(|recorder| recorder.run_id()) else {
                continue;
            };
            // A second Stop of the same turn does not start the wait again.
            if !live.stop_requested || live.stop_asked.as_ref().is_some_and(|a| a.run == *run) {
                continue;
            }
            live.stop_asked = Some(StopAsked {
                run: run.clone(),
                since: Instant::now(),
            });
            asked.push(live.thread_id.clone());
        }
        for chat in asked {
            // The running time on the card counts up.
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    let waiting = this.update(cx, |this, cx| {
                        cx.notify();
                        this.run_stop(&chat).is_some()
                    });
                    if !waiting.unwrap_or(false) {
                        break;
                    }
                }
            })
            .detach();
        }
    }

    /// Kills the agents of `chat` and everything they started. The running turn
    /// ends as stopped, and the next message starts an agent that resumes the
    /// conversation. `run` is the turn the person saw: once a newer one has
    /// started nothing is stopped.
    pub(super) fn force_stop(
        &mut self,
        chat: &ThreadId,
        run: Option<&RunId>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let mine: Vec<_> = self
            .live
            .iter()
            .filter(|(_, live)| live.thread_id == *chat)
            .map(|(key, live)| (key.clone(), live.generation, live.connection.clone()))
            .collect();
        let running = self
            .live
            .values()
            .filter(|live| live.thread_id == *chat)
            .find_map(|live| Some(live.recorder.as_ref()?.run_id().clone()));
        if let Some(run) = run {
            let latest = match &running {
                Some(running) => Some(running.clone()),
                None => self
                    .engine
                    .store()
                    .latest_run(chat)
                    .map_err(|error| error.to_string())?
                    .map(|latest| latest.id),
            };
            if latest.as_ref() != Some(run) {
                return Err("A new turn started, so nothing was force stopped.".into());
            }
        }
        // A side chat's agent counts as the chat's own in the notice of a
        // strained computer. A named run is the main chat's alone.
        let side = match run {
            None => self.drop_side_agent(chat, cx),
            Some(_) => None,
        };
        if mine.is_empty() && side.is_none() {
            return Err("No agent of this chat is running, so nothing was force stopped.".into());
        }
        // As Stop does: nothing else goes to this chat by itself.
        if running.is_some() {
            self.queue.pause(chat.clone());
            if let Some(goal) = self.goals.get_mut(chat) {
                goal.paused = true;
            }
            self.end_app_plans(chat, cx);
            self.engine.unwatch_all(chat);
            self.engine.stop_browser_requests(chat);
            self.stop_delegated(chat, cx);
        }
        for (key, generation, _) in &mine {
            let Some(live) = self.live.get_mut(key) else {
                continue;
            };
            live.stop_requested = true;
            if let Some(recorder) = live.recorder.as_mut() {
                recorder.force_stop();
                // Ends the turn now, keeping what was written: a process left
                // holding the agent's output would otherwise keep it open.
                self.on_agent_event(key, *generation, AgentEvent::Exited { code: None }, cx);
            }
            // Gone before the kill, so the next message gets a new agent.
            self.live.remove(key);
        }
        let running = self.running_kills.clone();
        let kill = cx.background_spawn(async move {
            let _running = running;
            // Every one is killed, also after one of them fails.
            let errors: Vec<_> = mine
                .into_iter()
                .map(|(_, _, connection)| connection)
                .chain(side)
                .filter_map(|connection| connection.kill_tree().err())
                .collect();
            errors.into_iter().next()
        });
        cx.spawn(async move |this, cx| {
            if let Some(error) = kill.await {
                let _ = this.update(cx, |this, cx| {
                    this.notice = Some(format!("Could not force stop the agent: {error}").into());
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
        Ok(())
    }

    /// Leaves no process held still by a force stop at quit. Done when those
    /// still killing are; gpui gives a quit 200 ms.
    pub(super) fn end_kills_for_quit(&mut self, cx: &mut Context<Self>) -> Task<()> {
        // For good, and every test's app quits in the same process.
        if !cfg!(test) {
            perihelion_acp::processes::kill_held();
        }
        let running = self.running_kills.clone();
        let timers = cx.background_executor().clone();
        cx.background_spawn(async move {
            // The window's and this one; each kill holds another.
            while Arc::strong_count(&running) > 2 {
                timers.timer(Duration::from_millis(10)).await;
            }
        })
    }

    /// The card above the composer while a Stop is unconfirmed.
    pub(super) fn render_run_stop(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let stop = self.run_stop(&open.thread.id)?;
        let unresponsive = stop.unresponsive();
        let palette = theme::palette(cx);
        let (chat, run) = (open.thread.id.clone(), stop.run.clone());
        Some(
            h_flex()
                .px_3()
                .py_1p5()
                .gap_2()
                .text_xs()
                .rounded(cx.theme().radius)
                .border_1()
                .map(|card| {
                    if unresponsive {
                        card.border_color(palette.warning.opacity(0.35))
                            .bg(palette.warning_surface)
                    } else {
                        card.border_color(cx.theme().border)
                    }
                })
                .child(if unresponsive {
                    Icon::new(IconName::TriangleAlert)
                        .xsmall()
                        .text_color(palette.warning)
                } else {
                    Icon::new(IconName::CircleX)
                        .xsmall()
                        .text_color(palette.text_secondary)
                })
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(if unresponsive {
                            "Agent not responding to Stop"
                        } else {
                            "Stopping"
                        })
                        .when(unresponsive, |text| {
                            text.child(div().text_color(palette.text_secondary).child(
                                "It may be short on memory. Force stop kills its processes.",
                            ))
                        }),
                )
                .child(
                    div()
                        .text_color(palette.text_secondary)
                        .child(duration_label(stop.waited.as_secs().max(1) as i64 * 1000)),
                )
                .when(unresponsive, |card| {
                    card.child(
                        Button::new("force-stop")
                            .ghost()
                            .xsmall()
                            .label("Force stop")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Err(error) = this.force_stop(&chat, Some(&run), cx) {
                                    this.notice = Some(
                                        format!("Could not force stop the agent: {error}").into(),
                                    );
                                    cx.notify();
                                }
                            })),
                    )
                })
                .into_any_element(),
        )
    }
}
