//! Background work that ended with its agent's process. The chat's next agent
//! is told, as it would otherwise wait for work that is gone.

use perihelion_core::ThreadId;
use perihelion_engine::TurnRecorder;

use super::Workspace;

/// Ahead of the first message a new agent of such a chat gets.
pub(super) const LOST_WORK: &str = "<system-reminder>The agent process ended while background \
    work was running (commands, monitors or subagents). That work is lost and will not report \
    back. Check what still needs doing before you rely on it.</system-reminder>";

/// The agent says, or its events show, that work runs which ends with it.
const RUNNING: &str = "running";
/// That agent is gone: only telling it removes the note.
const LOST: &str = "lost";

fn key(thread: &ThreadId) -> String {
    format!("lost_work:{thread}")
}

impl Workspace {
    /// Notes a change of what runs under the agent behind `key`. In the store,
    /// so that a quit or a crash of the app keeps it. Written only on a change,
    /// as this is the UI thread.
    pub(super) fn follow_lost_work(&mut self, key: &str) {
        let Some(live) = self.live.get_mut(key) else {
            return;
        };
        // A turn holds on to the commands that earlier turns left running.
        let running =
            live.works_on() || (live.recorder.as_ref()).is_some_and(TurnRecorder::runs_commands);
        if running == live.beside.noted {
            return;
        }
        live.beside.noted = running;
        let thread = live.thread_id.clone();
        // Another agent of the chat may still have some.
        let running = running
            || (self.live.values()).any(|live| live.thread_id == thread && live.beside.noted);
        if self.noted_work(&thread).as_deref() != Some(LOST) {
            self.note_work(&thread, running.then_some(RUNNING));
        }
    }

    /// The agent of `thread` ended with work running.
    pub(super) fn note_lost_work(&self, thread: &ThreadId) {
        self.note_work(thread, Some(LOST));
    }

    /// `prompt` for an agent of `thread` that has no work running, with the
    /// news if there is any. A command stays a command, and the news waits for
    /// the next message.
    pub(super) fn with_lost_work(&self, thread: &ThreadId, prompt: &str) -> Option<String> {
        // Nothing runs, so what is noted is lost: later work must not clear it.
        if self.noted_work(thread)? != LOST {
            self.note_lost_work(thread);
        }
        (!prompt.starts_with('/')).then(|| format!("{LOST_WORK}\n\n{prompt}"))
    }

    /// `prompt` has gone out to the agent behind `key`: news it carried is told, unless
    /// the agent turns the prompt down.
    pub(super) fn lost_work_told(&mut self, key: &str, prompt: &str) {
        let Some(live) = self.live.get_mut(key) else {
            return;
        };
        live.beside.told = prompt.starts_with(LOST_WORK);
        if live.beside.told {
            let thread = live.thread_id.clone();
            self.note_work(&thread, None);
        }
    }

    fn noted_work(&self, thread: &ThreadId) -> Option<String> {
        let noted = self.engine.store().get_setting(&key(thread));
        noted.unwrap_or_else(|error| {
            log::warn!("couldn't read the background work of {thread}: {error}");
            None
        })
    }

    fn note_work(&self, thread: &ThreadId, note: Option<&str>) {
        let store = self.engine.store();
        let written = match note {
            Some(note) => store.set_setting(&key(thread), note),
            None => store.delete_setting(&key(thread)).map(drop),
        };
        if let Err(error) = written {
            log::warn!("couldn't note the background work of {thread}: {error}");
        }
    }
}
