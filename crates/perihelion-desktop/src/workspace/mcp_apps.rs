//! The window's side of an MCP app: its messages go to the engine, its page
//! gets the answers, and what needs the user's word is asked above it.
//!
//! In the chat an app is a picture until the user is at it, like any visual:
//! drawing it only loads its data. It runs in place then, and full screen, and
//! asks above itself in both.

use super::*;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::scroll::Scrollbar;
use gpui_kit::component::{h_flex, v_flex};
use perihelion_engine::{McpApp, McpAppRequest, McpAppStep, mcp_app_of};
use std::sync::atomic::{AtomicU64, Ordering};

/// The scripts that post `messages` to the app in its page.
pub(super) fn scripts(messages: &[serde_json::Value]) -> impl Iterator<Item = String> {
    messages
        .iter()
        .map(|message| format!("window.perihelion?.({message})"))
}

/// Reads a message as the app sent it, off the UI thread: it can be large.
pub(super) async fn read(
    engine: &Engine,
    item: &ItemId,
    app: &McpApp,
    message: String,
    dark: bool,
    full: bool,
    cx: &mut gpui_kit::AsyncWindowContext,
) -> Option<McpAppStep> {
    let (engine, item, app) = (engine.clone(), item.clone(), app.clone());
    cx.background_spawn(async move {
        let message: serde_json::Value = serde_json::from_str(&message).ok()?;
        Some(engine.mcp_app_hear(&item, &app, &message["message"], dark, full))
    })
    .await
}

/// A request waiting for the user, and since when.
pub(super) struct AppAsk {
    question: SharedString,
    request: McpAppRequest,
    asked: std::time::Instant,
    scroll: gpui_kit::ScrollHandle,
}

impl AppAsk {
    pub(super) fn restart(&mut self, now: std::time::Instant) {
        self.asked = now;
    }
}

impl Workspace {
    pub(super) fn app_of(&self, item: &ItemId) -> Option<McpApp> {
        let items = &self.open.as_ref()?.items;
        items.iter().find(|i| i.id == *item).and_then(mcp_app_of)
    }

    fn post_to_app(&self, item: &ItemId, message: serde_json::Value, cx: &App) {
        let Some(run) = self.visuals.running(item) else {
            return;
        };
        let Some(page) = &run.page else { return };
        for script in scripts(&[message]) {
            if let Err(error) = page.view.read(cx).raw().evaluate_script(&script) {
                log::warn!("answering an app: {error}");
            }
        }
    }

    /// What a message of a running app came to.
    pub(super) fn apply_app_step(
        &mut self,
        item: &ItemId,
        step: McpAppStep,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match step {
            McpAppStep::Nothing | McpAppStep::Height(_) => {}
            McpAppStep::Send(messages) => {
                for message in messages {
                    self.post_to_app(item, message, cx);
                }
            }
            McpAppStep::Run(request) => self.run_app_request(item.clone(), request, window, cx),
            McpAppStep::Ask(question, request) => {
                let now = cx.background_executor().now();
                match self.visuals.running_mut(item) {
                    // One question at a time, so the app cannot swap it.
                    Some(run) if run.ask.is_none() => {
                        run.ask = Some(AppAsk {
                            question: question.into(),
                            request,
                            asked: now,
                            scroll: gpui_kit::ScrollHandle::new(),
                        });
                        run.moved(now);
                        self.page_moved_rows(cx);
                        self.remeasure_visual(item);
                        cx.notify();
                    }
                    _ => self.post_to_app(item, request.declined(), cx),
                }
            }
            McpAppStep::Close => {
                if (self.visuals.full.as_ref()).is_some_and(|full| full.item == *item) {
                    self.close_full_visual(window, cx)
                } else if self.page_may_close(item, window, cx) {
                    let asked = (self.visuals.running(item))
                        .is_some_and(|run| run.ask.is_some() || run.asks_link());
                    if asked {
                        self.page_moved_rows(cx);
                    }
                    self.retire_visual(item, window, cx)
                }
            }
        }
    }

    /// Runs it for a running app, which ends the wait when it closes.
    fn run_app_request(
        &mut self,
        item: ItemId,
        request: McpAppRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        static NUMBERS: AtomicU64 = AtomicU64::new(0);
        let number = NUMBERS.fetch_add(1, Ordering::Relaxed);
        let call = self.engine.mcp_app_start(&item, request);
        let of = item.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let Ok(done) = call.done.recv().await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if let Some(run) = this.visuals.running_mut(&item) {
                    run.calls.remove(&number);
                }
                if let Some(address) = done.open
                    && let Err(why) = crate::links::open_url(&address, cx)
                {
                    this.notice = Some(why.into());
                    cx.notify();
                }
                this.post_to_app(&item, done.reply, cx);
                if let Some(text) = done.message {
                    this.send_app_message(text, window, cx);
                }
            });
        });
        if let Some(run) = self.visuals.running_mut(&of) {
            run.calls.insert(number, task);
        }
    }

    /// The user allowed it: sent now, or after the running turn.
    fn send_app_message(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        self.queue.push_by_app(open.thread.id.clone(), text);
        self.dispatch_queued(window, cx);
        cx.notify();
    }

    fn answer_app(
        &mut self,
        item: &ItemId,
        allow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(run) = self.visuals.running_mut(item) else {
            return;
        };
        // A click meant for the page is no answer.
        let read = |ask: &AppAsk| cx.background_executor().now() - ask.asked >= visuals::UNREAD;
        if allow && !run.ask.as_ref().is_some_and(read) {
            return;
        }
        let Some(ask) = run.ask.take() else { return };
        if allow {
            self.run_app_request(item.clone(), ask.request, window, cx);
        } else {
            self.post_to_app(item, ask.request.declined(), cx);
        }
        // The page chose the height of what goes away.
        self.page_moved_rows(cx);
        self.remeasure_visual(item);
        cx.notify();
    }

    pub(super) fn render_app_ask(
        &self,
        run: &visuals::Running,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let ask = run.ask.as_ref()?;
        let item = run.item.clone();
        let answer = |allow: bool| {
            let item = item.clone();
            cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.answer_app(&item, allow, window, cx)
            })
        };
        let (allow, cancel) = (answer(true), answer(false));
        // The app chooses the order, so what matters can stand below the fold.
        let more = ask.question.lines().count() > 8 || ask.question.len() > 600;
        Some(
            h_flex()
                .id("visual-app-ask")
                .test_support()
                .w_full()
                .items_start()
                .gap_2()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .text_sm()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            div()
                                .relative()
                                .child(
                                    div()
                                        .id("visual-app-question")
                                        .max_h(px(240.))
                                        .overflow_y_scroll()
                                        .track_scroll(&ask.scroll)
                                        .child(ask.question.clone()),
                                )
                                .child(Scrollbar::vertical(&ask.scroll)),
                        )
                        .when(more, |it| {
                            it.child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("Scroll to read all of it before you allow it."),
                            )
                        }),
                )
                .child(
                    Button::new("visual-app-allow")
                        .primary()
                        .xsmall()
                        .label("Allow")
                        .on_click(allow),
                )
                .child(
                    Button::new("visual-app-cancel")
                        .ghost()
                        .xsmall()
                        .label("Cancel")
                        .on_click(cancel),
                )
                .into_any_element(),
        )
    }
}
