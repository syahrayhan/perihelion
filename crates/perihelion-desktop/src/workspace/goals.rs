//! Goals an agent holds (`/goal` passed on to it), and every chat's goal kept
//! over a restart.
//!
//! The adapters report an agent's goal only to JetBrains AIR, so what is shown
//! is what was sent to it.

use std::ops::{Deref, DerefMut};

use perihelion_core::ThreadId;
use perihelion_engine::GOAL_PREFIX;

use super::checks::Goal;
use super::*;

/// The goal of each chat, and what of them the store has.
#[derive(Debug, Default)]
pub(super) struct Goals {
    map: HashMap<ThreadId, Goal>,
    saved: HashMap<ThreadId, Goal>,
}

impl Deref for Goals {
    type Target = HashMap<ThreadId, Goal>;

    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

impl DerefMut for Goals {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.map
    }
}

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
        if running && interrupts && !self.settings.queue_follow_ups {
            let id = self.queue.push(thread_id.clone(), command);
            self.queue.move_to_front(id);
            self.queue.resume(&thread_id);
            self.stop_turn(cx);
        } else {
            self.composer
                .update(cx, |state, cx| state.set_value(command, window, cx));
            if !self.send(window, cx) {
                return;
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
        let kept = self.engine.store().settings_with_prefix(GOAL_PREFIX);
        for (key, raw) in kept.unwrap_or_default() {
            let Some(id) = key.strip_prefix(GOAL_PREFIX) else {
                continue;
            };
            let Ok(mut goal) = serde_json::from_str::<Goal>(&raw) else {
                continue;
            };
            goal.paused |= goal.agent.is_none();
            self.goals.map.insert(ThreadId(id.to_owned()), goal);
        }
        self.goals.saved = self.goals.map.clone();
    }

    /// Writes the goals that changed.
    pub(super) fn save_goals(&mut self, _: &mut Context<Self>) {
        let Goals { map, saved } = &mut self.goals;
        if map == saved {
            return;
        }
        let store = self.engine.store();
        for (id, goal) in map.iter() {
            if saved.get(id) != Some(goal)
                && let Ok(json) = serde_json::to_string(goal)
                && let Err(error) = store.set_setting(&format!("{GOAL_PREFIX}{id}"), &json)
            {
                log::warn!("saving a goal: {error}");
            }
        }
        for id in saved.keys().filter(|id| !map.contains_key(id)) {
            if let Err(error) = store.delete_setting(&format!("{GOAL_PREFIX}{id}")) {
                log::warn!("removing a goal: {error}");
            }
        }
        saved.clone_from(map);
    }
}
