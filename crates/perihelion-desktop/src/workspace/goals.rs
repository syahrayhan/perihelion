//! Goals an agent holds (`/goal` passed on to it), and every chat's goal kept
//! over a restart.
//!
//! The adapters report an agent's goal only to JetBrains AIR, so what is shown
//! is what was sent to it.

use perihelion_engine::GOAL_PREFIX;

use super::checks::Goal;
use super::*;

impl Workspace {
    /// The provider of the composer's agent, when it runs `/goal` itself.
    pub(super) fn goal_agent(&self) -> Option<String> {
        let open = self.open.as_ref()?;
        let choice = self.agents.get(self.agent_ix)?;
        self.agent_commands(&open.thread.id, choice)
            .iter()
            .any(|command| command.name == "goal")
            .then(|| choice.provider.clone())
    }

    /// Passes `/goal` on to the agent. As in T3 Code, a new or resumed goal
    /// interrupts the turn unless follow-ups queue, and `clear` and `pause`
    /// only when the agent is working on a goal.
    pub(super) fn agent_goal(
        &mut self,
        provider: String,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &self.open else { return };
        let thread_id = open.thread.id.clone();
        let running = open.running.is_some();
        if matches!(text, "pause" | "resume") && provider != "codex" {
            self.notice = Some(
                "This agent has no /goal pause or resume. Stop ends the turn and keeps the goal."
                    .into(),
            );
            cx.notify();
            return;
        }
        let active =
            (self.goals.get(&thread_id)).is_some_and(|goal| goal.agent.is_some() && !goal.paused);
        let interrupts = match text {
            "" => false,
            "clear" | "pause" => active,
            _ => true,
        };
        let command = format!("/goal {text}").trim_end().to_owned();
        // A message of its own: what is in the composer stays there.
        let paused = self.queue.is_paused(&thread_id);
        let fresh = self.fresh_session_due(&thread_id);
        let draft = ComposerDraft {
            text: command,
            ..ComposerDraft::default()
        };
        let id = self.queue_typed(thread_id.clone(), draft);
        if fresh {
            self.queue.mark_fresh(id);
        }
        if !running || (interrupts && !self.settings.queue_follow_ups) {
            self.queue.move_to_front(id);
            self.queue.resume(&thread_id);
            if running {
                self.stop_turn(cx);
            } else {
                self.dispatch_queued(window, cx);
                // What else waits goes on waiting.
                if paused && self.queue.has(&thread_id) {
                    self.queue.pause(thread_id.clone());
                }
            }
        }
        match text {
            "" => {}
            "clear" => {
                self.goals.remove(&thread_id);
            }
            "pause" | "resume" => {
                if let Some(goal) = self.goals.get_mut(&thread_id) {
                    goal.paused = text == "pause";
                    goal.agent = Some(provider);
                }
            }
            _ => {
                let goal = Goal {
                    text: text.to_owned(),
                    round: 0,
                    paused: false,
                    agent: Some(provider),
                };
                self.goals.insert(thread_id, goal);
            }
        }
        cx.notify();
    }

    /// Brings back the goals of an earlier run. Perihelion's own wait for
    /// `/goal resume`; an agent's goal stays as its session has it.
    pub(super) fn load_goals(&mut self) {
        for (id, mut goal) in self.goals.load(&self.engine, GOAL_PREFIX) {
            goal.paused |= goal.agent.is_none();
            self.goals.insert(id, goal);
        }
    }

    /// Writes the goals that changed.
    pub(super) fn save_goals(&mut self, _: &mut Context<Self>) {
        self.goals.save(&self.engine, GOAL_PREFIX, |_| true);
    }
}
