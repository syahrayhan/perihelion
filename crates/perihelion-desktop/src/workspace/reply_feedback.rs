//! A reply typed while Claude waits for an approval declines it and goes to the agent as
//! feedback, as in T3 Code. ACP's answer to a request holds only the option, so the words are
//! steered into the running turn.

use super::*;

impl Workspace {
    /// Declines the waiting approval with what is typed. `false` leaves the reply to be sent as
    /// any other: no approval waits, the agent can't take it, or it is more than words.
    pub(super) fn decline_with_reply(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut draft = self.current_draft(cx);
        // A comment still being typed stays in its box.
        draft.boxes.clear();
        let words_only = !draft.text.is_empty()
            && draft.files.is_empty()
            && draft.references.is_empty()
            && draft.reply.is_none()
            && draft.comments.is_empty();
        let Some(open) = &self.open else { return false };
        let (Some(key), Some(permission)) = (&open.running, &open.permission) else {
            return false;
        };
        let Some(live) = self.live.get(key) else {
            return false;
        };
        let reject = live.recorder.as_ref().and_then(|recorder| {
            recorder
                .permissions()
                .find(|pending| pending.request_id == permission.request_id)?
                .options
                .iter()
                .find(|option| option.kind == PermissionKind::RejectOnce)
                .map(|option| option.id.clone())
        });
        // The session of the turn, not a subagent's: only it takes a message.
        let session = live.native.clone();
        let (Some(reject), Some(session)) = (reject, session) else {
            return false;
        };
        if !words_only || live.provider != "claude-code" || !live.connection.can_steer() {
            return false;
        }
        let (key, generation) = (key.clone(), live.generation);
        if self.holding_send() || self.held_by_keys(cx) || self.refuses_long_message(&draft, cx) {
            return true;
        }
        self.answer_permission(Some(reject), cx);
        let Some(live) = self.live.get(&key) else {
            return true;
        };
        let asked = live.connection.steer(&session, &draft.text);
        let thread = live.thread_id.clone();
        self.clear_composer(window, cx);
        cx.spawn(async move |this, cx| {
            let taken = match asked {
                Ok(answer) => answer.recv().await.unwrap_or(false),
                Err(_) => false,
            };
            let _ = this.update(cx, |this, cx| {
                this.reply_delivered(&key, generation, taken, thread, draft, cx)
            });
        })
        .detach();
        true
    }

    /// Shows a delivered reply in the chat. One the agent did not take waits as a follow-up.
    fn reply_delivered(
        &mut self,
        key: &str,
        generation: u64,
        taken: bool,
        thread: ThreadId,
        draft: drafts::ComposerDraft,
        cx: &mut Context<Self>,
    ) {
        let recorder = taken
            .then(|| self.live.get_mut(key))
            .flatten()
            .filter(|live| live.generation == generation)
            .and_then(|live| live.recorder.as_mut());
        let changes = recorder.map(|recorder| recorder.add_reply(&draft.text));
        match changes {
            Some(changes) if !changes.is_empty() => self.show_changes(&thread, changes),
            _ => {
                self.queue.push_draft(thread, draft);
                self.notice =
                    Some("Your reply couldn't reach the agent. It waits to be sent.".into());
            }
        }
        cx.notify();
    }
}
