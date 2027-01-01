//! Background work that ended with its agent's process. The chat's next agent
//! is told, as it would otherwise wait for work that is gone.

use perihelion_core::ThreadId;

use super::Workspace;

/// Ahead of the first message a new agent of such a chat gets.
pub(super) const LOST_WORK: &str = "<system-reminder>The agent process ended while background \
    work was running (commands, monitors or subagents). That work is lost and will not report \
    back. Check what still needs doing before you rely on it.</system-reminder>";

fn key(thread: &ThreadId) -> String {
    format!("lost_work:{thread}")
}

impl Workspace {
    /// Notes whether the agent of `thread` has work that ends with its process.
    /// In the store, so that a restart of the app keeps it.
    pub(super) fn note_background(&self, thread: &ThreadId, running: bool) {
        let store = self.engine.store();
        let written = if running {
            store.set_setting(&key(thread), "1")
        } else {
            store.delete_setting(&key(thread)).map(drop)
        };
        if let Err(error) = written {
            log::warn!("couldn't note the background work of {thread}: {error}");
        }
    }

    /// `prompt` for an agent of `thread`, with the news if there is any. A
    /// command stays a command, and the news waits for the next message.
    pub(super) fn with_lost_work(&self, thread: &ThreadId, prompt: &str) -> Option<String> {
        if prompt.starts_with('/') {
            return None;
        }
        let lost = self.engine.store().get_setting(&key(thread));
        (lost.ok().flatten()).map(|_| format!("{LOST_WORK}\n\n{prompt}"))
    }

    /// `prompt` has gone out: news it carried is told.
    pub(super) fn lost_work_told(&self, thread: &ThreadId, prompt: &str) {
        if prompt.starts_with(LOST_WORK) {
            self.note_background(thread, false);
        }
    }
}
