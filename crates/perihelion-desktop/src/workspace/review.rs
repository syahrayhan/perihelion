//! Review comments: brings the comments people leave on a chat's pull
//! request back to the chat's agent, by hand ("Send to agent" in the pull
//! request panel) or on its own with auto-send on (see
//! [`perihelion_engine::Engine::watch_review`]). Ship it sends them itself.

use perihelion_engine::FeedbackBatch;

use super::ci::SessionHint;
use super::*;

impl Workspace {
    /// The auto-send switch of the pull request panel: `None` hides it, for
    /// a chat that shares the project checkout.
    pub(super) fn auto_send_state(&self) -> Option<bool> {
        self.auto_send_of(&self.open.as_ref()?.thread)
    }

    pub(super) fn auto_send_of(&self, thread: &Thread) -> Option<bool> {
        thread.worktree_path.as_ref()?;
        Some(
            self.engine
                .review_autosend_enabled(&thread.id)
                .unwrap_or(false),
        )
    }

    /// Turns auto-send of review comments on or off for the open chat.
    pub(super) fn set_auto_send(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let Some(thread) = self.open.as_ref().map(|open| open.thread.clone()) else {
            return;
        };
        let view = self.pr_view.as_ref().map(|(view, _)| view.clone());
        self.set_auto_send_of(&thread, view, enabled, cx);
    }

    /// [`Self::set_auto_send`] for `thread`, saying it in `view`.
    pub(super) fn set_auto_send_of(
        &mut self,
        thread: &Thread,
        view: Option<Entity<PrView>>,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let result = self.engine.set_review_autosend(&thread.id, enabled);
        let shown = self.auto_send_of(thread);
        if let Some(view) = view {
            view.update(cx, |view, cx| {
                view.set_auto_send(shown, cx);
                match &result {
                    Ok(()) if enabled => view.set_status(
                        false,
                        "Auto-send is on. Perihelion looks for new review comments every 2 minutes \
                         while the app is open.",
                        cx,
                    ),
                    Ok(()) => view.set_status(false, "Auto-send is off.", cx),
                    Err(error) => {
                        view.set_status(true, format!("Couldn't change auto-send: {error}"), cx)
                    }
                }
            });
        }
        cx.notify();
    }

    /// "Send to agent": sends the review comments of the open chat's pull
    /// request that weren't sent yet, now or behind the running turn.
    pub(super) fn send_review_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            return;
        };
        let view = self.pr_view.as_ref().map(|(view, _)| view.clone());
        self.send_review_of(id, view, window, cx);
    }

    /// [`Self::send_review_now`] for the chat `thread_id`, saying it in `view`.
    pub(super) fn send_review_of(
        &mut self,
        thread_id: ThreadId,
        view: Option<Entity<PrView>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let engine = self.engine.clone();
        if let Some(view) = &view {
            view.update(cx, |view, cx| {
                view.set_status(false, "Reading the review comments\u{2026}", cx)
            });
        }
        cx.spawn_in(window, async move |this, cx| {
            let id = thread_id.clone();
            let result = cx
                .background_spawn(async move { engine.review_feedback_now(&id) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let message = match result {
                    Ok(Some(batch)) if this.still_on_screen(&thread_id) => {
                        if this.send_made_prompt(&thread_id, batch.prompt.clone(), window, cx) {
                            if let Err(error) =
                                this.engine.record_feedback_sent(&thread_id, &batch.ids)
                            {
                                log::warn!("couldn't record the review comments sent: {error}");
                            }
                            None
                        } else {
                            Some((
                                true,
                                "No agent could take the comments. Pick one in the composer."
                                    .to_string(),
                            ))
                        }
                    }
                    Ok(Some(_)) => None,
                    Ok(None) => Some((
                        false,
                        "Every review comment was already sent to the agent.".to_string(),
                    )),
                    Err(error) => Some((true, format!("Couldn't read the comments: {error}"))),
                };
                if let (Some((is_error, text)), Some(view)) = (message, &view) {
                    view.update(cx, |view, cx| view.set_status(is_error, text, cx));
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Starts a turn with the new review comments of `batch` on `thread_id`,
    /// unless a turn started there in the meantime (the next round retries).
    pub(super) fn deliver_review(
        &mut self,
        thread_id: &ThreadId,
        batch: FeedbackBatch,
        hint: SessionHint,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.thread_busy(thread_id) {
            return;
        }
        let Some(thread) = self
            .projects
            .iter()
            .flat_map(|entry| entry.threads.iter())
            .find(|thread| thread.id == *thread_id)
            .cloned()
        else {
            return;
        };
        let Ok(workdir) = self.engine.workdir(&thread) else {
            return;
        };
        let Some((choice, model)) = self.agent_for(&thread.project_id, hint) else {
            return;
        };
        let target = TurnTarget {
            thread_id: thread_id.clone(),
            workdir,
            model,
            options: Vec::new(),
        };
        let message = TurnMessage::App(batch.prompt.clone());
        if !self.launch_turn(target, choice, message, Vec::new(), window, cx) {
            return;
        }
        if let Err(error) = self.engine.record_feedback_sent(thread_id, &batch.ids) {
            log::warn!("couldn't record the review comments sent to {thread_id}: {error}");
        }
        self.notify_thread(
            thread_id,
            NoticeKind::Other,
            "got review comments; Perihelion sent them to the agent",
            cx,
        );
        self.notice = Some(
            format!(
                "New review comments on PR #{}. Sent them to \u{201c}{}\u{201d}.",
                batch.pr_number, thread.title
            )
            .into(),
        );
    }
}
