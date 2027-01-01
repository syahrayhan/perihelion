//! A queued skill. Claude and Codex run one only as a turn of its own, so it
//! cannot join a running turn: as T3 Code does, the turn is stopped for it only
//! on the user's word.

use perihelion_core::RunId;
use perihelion_engine::Steer;

use super::queue::QueuedPrompt;
use super::turn::live_key;
use super::*;

pub(super) const NEEDS_NEW_TURN: &str =
    "Skills can't join a running turn; this message will run when the turn ends.";
const AFTER_EARLIER: &str = "This skill will run after earlier queued work finishes.";
const CHANGED: &str = "The turn or queue changed. Check the queue and try again.";

#[derive(Debug, Default)]
pub(super) struct QueuedSkills {
    /// The skills on disk for the agent of each chat's last turn, read as it began
    /// and again whenever a list shows them.
    pub names: HashMap<ThreadId, Vec<String>>,
    /// The follow-up asked about, and the turn that would be stopped for it.
    asked: HashMap<ThreadId, (u64, RunId)>,
}

impl QueuedSkills {
    pub(super) fn forget(&mut self, gone: impl Fn(&ThreadId) -> bool) {
        self.names.retain(|id, _| !gone(id));
        self.asked.retain(|id, _| !gone(id));
    }
}

/// The names of the skills a turn of `choice` in `dir` can run. Reads files,
/// so call it off the UI thread.
pub(super) fn turn_skills(
    engine: &Engine,
    choice: &AgentChoice,
    thread: &ThreadId,
    dir: &std::path::Path,
) -> Vec<String> {
    if !runs_skills_alone(&choice.provider) {
        return Vec::new();
    }
    names_switched_on(engine, thread, &engine.skills(choice, dir))
}

pub(super) fn names_switched_on(
    engine: &Engine,
    thread: &ThreadId,
    skills: &[perihelion_engine::Skill],
) -> Vec<String> {
    let thread = engine.store().get_thread(thread).ok().flatten();
    let off = engine.disabled_skills(thread.map(|thread| thread.project_id).as_ref());
    (skills.iter().map(|skill| &skill.name))
        .filter(|name| !off.contains(name))
        .cloned()
        .collect()
}

fn runs_skills_alone(provider: &str) -> bool {
    matches!(provider, "claude-code" | "codex")
}

impl Workspace {
    /// Whether `item` calls a skill that the turn under `key` can't take.
    pub(super) fn needs_own_turn(&self, key: &str, item: &QueuedPrompt) -> bool {
        // Only the user's own words call a skill.
        if item.by_app || item.agent.is_some() || item.draft.template {
            return false;
        }
        let live = self.live.get(key);
        if !live.is_some_and(|live| runs_skills_alone(&live.provider)) {
            return false;
        }
        let chat = &item.thread_id;
        let offered = (self.agents.iter())
            .find(|choice| live_key(chat, choice) == key)
            .map(|choice| self.agent_commands(chat, choice))
            .unwrap_or_default();
        let on_disk = self.queue.skills.names.get(chat).into_iter().flatten();
        let names = on_disk.map(String::as_str).chain(
            offered
                .iter()
                .filter_map(|command| command.name.strip_prefix('$')),
        );
        agent_commands::skill_call_of(names, &item.draft.text).is_some()
    }

    /// The turn `chat` is running, and which start of its agent runs it.
    pub(super) fn running_turn(&self, chat: &ThreadId) -> Option<(RunId, String)> {
        let live = self.live.get(&self.running_key(chat)?)?;
        if live.stop_requested {
            return None;
        }
        let run = live.recorder.as_ref()?.run_id().clone();
        let attempt = format!("{run}:{}", live.generation);
        Some((run, attempt))
    }

    pub(super) fn first_queued(&self, chat: &ThreadId, id: u64) -> bool {
        let first = self.queue.for_thread(chat).next();
        first.is_some_and(|item| item.id == id)
    }

    /// Why an agent can't send the skill `id` of `chat` into the turn.
    pub(super) fn skill_refusal(&self, chat: &ThreadId, id: u64) -> &'static str {
        if self.first_queued(chat, id) {
            NEEDS_NEW_TURN
        } else {
            AFTER_EARLIER
        }
    }

    /// "Send now" on a skill: asks before the turn is stopped. Only the first in
    /// line may stop it; any other is to go there first. Says whether it asked.
    pub(super) fn ask_to_stop_for_skill(
        &mut self,
        chat: &ThreadId,
        id: u64,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((run, _)) = (self.running_turn(chat)).filter(|_| self.first_queued(chat, id))
        else {
            return false;
        };
        self.queue.skills.asked.insert(chat.clone(), (id, run));
        cx.notify();
        true
    }

    fn keep_skill_queued(&mut self, chat: &ThreadId, cx: &mut Context<Self>) {
        self.queue.skills.asked.remove(chat);
        cx.notify();
    }

    /// "Stop turn and send", for the turn that was asked about.
    fn confirm_skill_stop(&mut self, chat: &ThreadId, cx: &mut Context<Self>) {
        let Some((id, run)) = self.queue.skills.asked.remove(chat) else {
            return;
        };
        let same = self.running_turn(chat).is_some_and(|turn| turn.0 == run);
        if !same || !self.first_queued(chat, id) {
            self.notice_about(chat, CHANGED);
            cx.notify();
            return;
        }
        self.stop_turn_to_send(chat, id, cx);
    }

    /// [`Self::confirm_skill_stop`] for an agent, which names the turn it saw
    /// and may not release a paused queue.
    pub(super) fn restart_for_skill(
        &mut self,
        chat: &ThreadId,
        id: u64,
        run: &str,
        attempt: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let stands = self
            .running_turn(chat)
            .is_some_and(|turn| turn.0.to_string() == run && turn.1 == attempt);
        let item = self.queue.for_thread(chat).next();
        let skill = item.is_some_and(|item| {
            item.id == id
                && (self.running_key(chat)).is_some_and(|key| self.needs_own_turn(&key, item))
        });
        if !stands || !skill || self.queue.is_paused(chat) {
            return Err(CHANGED.into());
        }
        self.stop_turn_to_send(chat, id, cx);
        Ok(())
    }

    fn stop_turn_to_send(&mut self, chat: &ThreadId, id: u64, cx: &mut Context<Self>) {
        let Some(key) = self.running_key(chat) else {
            return;
        };
        self.queue.resume(chat);
        self.queue.set_maybe_sent(id, false);
        // A plain interrupt: what waits goes on, this one first.
        self.cancel_chat_turn(chat, cx);
        // A turn the agent refused to stop was not steered.
        if (self.live.get(&key)).is_none_or(|live| live.stop_requested) {
            self.queue.mark_steer(id, Steer::Queued);
        }
        cx.notify();
    }

    /// The question under the queue of `chat`, while it still applies.
    pub(super) fn skill_question(
        &self,
        chat: &ThreadId,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (id, run) = self.queue.skills.asked.get(chat)?;
        let same = self.running_turn(chat).is_some_and(|turn| turn.0 == *run);
        if !same || !self.first_queued(chat, *id) {
            return None;
        }
        let palette = theme::palette(cx);
        let (stop, keep) = (chat.clone(), chat.clone());
        Some(
            v_flex()
                .id("queued-skill-question")
                .gap_1()
                .text_xs()
                .child(
                    div()
                        .font_medium()
                        .child("Skill cannot be steered without a new turn"),
                )
                .child(
                    div()
                        .text_color(palette.text_secondary)
                        .child("This provider doesn't allow sending skills in a steer."),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("queued-skill-stop")
                                .outline()
                                .xsmall()
                                .label("Stop turn and send")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.confirm_skill_stop(&stop, cx)
                                })),
                        )
                        .child(
                            Button::new("queued-skill-keep")
                                .ghost()
                                .xsmall()
                                .label("Keep queued")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.keep_skill_queued(&keep, cx)
                                })),
                        ),
                )
                .into_any_element(),
        )
    }
}
