//! Keeps the computer awake while a turn or a background agent runs, or while
//! Perihelion waits for a pull request's checks to carry on a chat. See [`perihelion_engine::KeepAwake`].

use super::*;
use perihelion_acp::SubagentState;

/// How soon the hold follows the work.
const LOOK_EVERY: Duration = Duration::from_secs(1);

/// Why a step that would close the agent's process waits, with no turn to stop.
pub(super) const WORKS_ON: &str =
    "Work in the background is still running. Wait for it, or restart the agent session to end it.";

impl Workspace {
    pub(super) fn start_keep_awake(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(LOOK_EVERY).await;
                if this.update(cx, |this, _| this.sync_keep_awake()).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn sync_keep_awake(&mut self) {
        let wanted = self.settings.keep_awake && self.has_active_work();
        self.awake.set(wanted);
    }

    /// A chat waiting for an approval or an answer counts: its turn is open.
    fn chats_at_work(&self) -> bool {
        !self.preparing.is_empty() || self.live.values().any(|live| live.recorder.is_some())
    }

    /// Whether the agent of `thread` has work left whose end is waited for.
    pub(super) fn awaits_background(&self, thread: &ThreadId) -> bool {
        self.live
            .values()
            .any(|live| live.thread_id == *thread && live.awaits())
    }

    /// Whether the agent of `thread` still works though no turn runs. Closing
    /// its process would end that work.
    pub(super) fn works_in_background(&self, thread: &ThreadId) -> bool {
        self.live
            .values()
            .any(|live| live.thread_id == *thread && live.works_on())
    }

    /// An agent runs for this window, or a chat's check does.
    pub(super) fn agents_at_work(&self) -> bool {
        self.chats_at_work()
            || self.live.values().any(Live::awaits)
            || self
                .checks
                .values()
                .any(|check| matches!(check, checks::CheckView::Running))
    }

    /// A process of `provider` is open for some chat, at work or idle.
    pub(super) fn has_agent_process(&self, provider: &str) -> bool {
        self.live.keys().any(|key| {
            let scope = key.split_once(':').map_or("", |(_, scope)| scope);
            scope.split('@').next() == Some(provider)
        })
    }

    fn has_active_work(&self) -> bool {
        self.chats_at_work()
            || self.live.values().any(Live::awaits)
            || !self.ship_waiting.is_empty()
            || !self.ci_waiting.is_empty()
    }

    /// An agent's own subagents and commands can outlive its turn. Its events
    /// tell of them, and they go when the process does.
    pub(super) fn background_agents_at_work(&self) -> bool {
        self.live.values().any(Live::works_on)
    }
}

impl Live {
    /// Notes which subagents the agent says are at work. The chat's rows cannot
    /// tell: the end of the turn closes them all.
    pub(super) fn follow_background(&mut self, event: &AgentEvent) {
        if let AgentEvent::BackgroundTasks {
            running, awaited, ..
        } = event
        {
            self.beside.tasks = *running;
            self.beside.awaited = *awaited;
        }
        let AgentEvent::Subagent {
            subagent_id,
            state: Some(state),
            ..
        } = event
        else {
            return;
        };
        if matches!(
            state,
            SubagentState::Running | SubagentState::RequiresAction
        ) {
            self.background.insert(subagent_id.clone());
        } else {
            self.background.remove(subagent_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use gpui_kit::TestAppContext;

    #[gpui_kit::test]
    fn the_computer_is_held_awake_only_while_work_runs_and_the_setting_is_on(
        cx: &mut TestAppContext,
    ) {
        let (owner, _window, ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update(|app| {
            owner.update(app, |this, _| {
                this.sync_keep_awake();
                assert!(!this.awake.holding());
                this.preparing.insert(ids[0].clone());
                this.sync_keep_awake();
                assert_eq!(this.awake.holding(), cfg!(any(unix, windows)));
                this.settings.keep_awake = false;
                this.sync_keep_awake();
                assert!(!this.awake.holding());
                this.settings.keep_awake = true;
                this.preparing.clear();
                this.ship_waiting.insert(ids[0].clone());
                this.sync_keep_awake();
                assert!(this.awake.holding());
                this.ship_waiting.clear();
                this.sync_keep_awake();
                assert!(!this.awake.holding());
            })
        });
    }
}
