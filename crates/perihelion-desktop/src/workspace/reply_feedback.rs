//! A reply typed while Claude waits for an approval declines it and goes to the agent as
//! feedback, as in T3 Code. ACP's answer to a request holds only the option, so the words are
//! steered into the running turn.
// shortcut: a subagent's declined request sends the words to the main agent, until ACP can
// address a subagent.

use super::*;

impl Workspace {
    /// The approval that a reply typed in `chat` declines, and the option that says no.
    pub(super) fn declinable(&self, chat: &ThreadId) -> Option<(String, String)> {
        let live = self.live.get(&self.running_key(chat)?)?;
        if live.provider != "claude-code" || !live.connection.can_steer() {
            return None;
        }
        let asked = live.permission()?.request_id;
        let mut waiting = live.recorder.as_ref()?.permissions();
        let options = &waiting.find(|one| one.request_id == asked)?.options;
        let no = (options.iter()).find(|option| option.kind == PermissionKind::RejectOnce)?;
        Some((asked, no.id.clone()))
    }

    /// Declines what waits in `chat`, for a reply that joins its turn.
    pub(super) fn decline_for_reply(&mut self, chat: &ThreadId, cx: &mut Context<Self>) {
        if let Some((asked, no)) = self.declinable(chat) {
            self.answer_popped(chat, &asked, Some(no), cx);
        }
    }
}
