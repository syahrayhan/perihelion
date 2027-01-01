//! Work that goes on beside the user's turns: subagents that outlive one, and
//! turns the agent starts on its own, as T3 Code shows them.

use super::*;
use gpui_kit::base::TestSupportExt as _;
use perihelion_core::ProviderSessionId;
use perihelion_engine::ItemChange;

/// How often a turn of the agent's own is looked at.
const LOOK_EVERY: Duration = Duration::from_secs(1);
/// Looks without a word after which such a turn ends, when the agent does not
/// say that it did.
const QUIET: u32 = 120;
/// The same once there is nothing left to wait for.
const SETTLED: u32 = 3;

/// A turn of the agent's own, which no prompt ends.
#[derive(Default)]
pub(super) struct OwnTurn {
    /// Looks since the agent last said something.
    quiet: u32,
    /// The agent itself wrote, did or asked something, not only a subagent.
    spoke: bool,
    /// A usage report closed its reply.
    closed: bool,
}

/// What [`Live`] keeps for work beside the user's turns.
#[derive(Default)]
pub(super) struct Beside {
    /// The record of the session the last prompt went to.
    pub(super) session: Option<ProviderSessionId>,
    /// The finished turn whose subagents still work.
    pub(super) earlier: Option<TurnRecorder>,
    pub(super) own: Option<OwnTurn>,
    /// The user stopped the work: what trails in starts no turn.
    pub(super) stopped: bool,
    /// The last turn was stopped. A subagent may say once more that it runs,
    /// when a stop refused what it asked: that alone starts no turn either.
    // shortcut: one the agent takes up again by itself says just the same, so
    // it is followed only once the agent speaks. And a new one announced just
    // as the user stops opens one more short turn.
    pub(super) halted: bool,
    /// The agent says it has commands or monitors running.
    pub(super) tasks: bool,
    /// Among them is work whose end it waits for.
    pub(super) awaited: bool,
    /// Work of this agent is noted as running, see `follow_lost_work`.
    pub(super) noted: bool,
    /// The last prompt carried the news of lost work.
    pub(super) told: bool,
    /// The agent says when its model turns end.
    pub(super) reports_ends: bool,
    /// What came while a turn was being prepared, to be recorded in it.
    pub(super) held: Vec<AgentEvent>,
}

impl Beside {
    /// Notes an event of the running turn.
    pub(super) fn note(&mut self, event: &AgentEvent, native: Option<&str>) {
        let Some(own) = &mut self.own else { return };
        match event {
            AgentEvent::MessageChunk { session_id, .. }
            | AgentEvent::ThoughtChunk { session_id, .. }
            | AgentEvent::ToolCall { session_id, .. }
            | AgentEvent::ToolCallUpdate { session_id, .. }
            | AgentEvent::Plan { session_id, .. } => {
                own.quiet = 0;
                if native == Some(session_id) {
                    own.spoke = true;
                    own.closed = false;
                }
            }
            AgentEvent::PermissionRequest { .. } | AgentEvent::Question { .. } => {
                own.quiet = 0;
                own.spoke |= native.is_some() && asked_by(event) == native;
            }
            AgentEvent::Usage { .. } => own.closed = true,
            _ => {}
        }
    }

    /// Forgets the held request `event` takes back. `false` when it takes none.
    fn withdraw(&mut self, event: &AgentEvent) -> bool {
        let (AgentEvent::PermissionWithdrawn { request_id: gone }
        | AgentEvent::QuestionWithdrawn { request_id: gone }) = event
        else {
            return false;
        };
        let before = self.held.len();
        self.held.retain(|held| {
            !matches!(
                held,
                AgentEvent::PermissionRequest { request_id, .. }
                    | AgentEvent::Question { request_id, .. } if request_id == gone
            )
        });
        self.held.len() < before
    }

    /// The turn that just ended, kept for what still works under it.
    pub(super) fn keep(&mut self, done: Option<TurnRecorder>) {
        self.earlier = done.and_then(TurnRecorder::into_lingering);
        self.own = None;
    }
}

impl Live {
    /// Whether the agent still has work though no turn runs: a subagent, a
    /// command or a monitor. Closing its process would end it.
    pub(super) fn works_on(&self) -> bool {
        self.awaits()
            || self.beside.tasks
            || (self.beside.earlier.as_ref()).is_some_and(TurnRecorder::runs_commands)
    }

    /// Whether that work is more than commands and monitors. Those are as often
    /// a server the agent left on, whose end never comes, so as in T3 Code they
    /// neither show the chat as working nor keep the computer awake.
    pub(super) fn awaits(&self) -> bool {
        !self.background.is_empty() || self.beside.awaited
    }

    /// Tells `recorder` what this agent may leave running after a turn.
    pub(super) fn let_work_outlive(&self, recorder: &mut TurnRecorder) {
        if self.beside.reports_ends {
            recorder.let_subagents_outlive();
        }
        // Codex and Copilot go on reporting on a command they left running.
        if matches!(
            self.provider.as_str(),
            "codex" | "registry-github-copilot-cli"
        ) {
            recorder.let_commands_outlive();
        }
    }
}

/// The line that stands where a turn of the agent's own began.
pub(super) fn marker(item: &Item, cx: &App) -> Option<AnyElement> {
    if !perihelion_engine::is_background_turn(item) {
        return None;
    }
    let line = || div().flex_1().h(px(1.)).bg(cx.theme().border);
    Some(
        h_flex()
            .id(SharedString::from(format!("background-turn-{}", item.id)))
            .test_support()
            .w_full()
            .py_1()
            .gap_2()
            .text_xs()
            .text_color(theme::palette(cx).text_secondary)
            .child(line())
            .child(Icon::new(IconName::Bot).xsmall())
            .child(item.text.clone())
            .child(line())
            .into_any_element(),
    )
}

/// Whether `event` is the agent doing something of its own accord.
fn starts_a_turn(live: &Live, event: &AgentEvent) -> bool {
    let own = |session: &String| live.native.as_ref() == Some(session) && !live.beside.stopped;
    match event {
        AgentEvent::MessageChunk { session_id, text }
        | AgentEvent::ThoughtChunk { session_id, text } => own(session_id) && !text.is_empty(),
        AgentEvent::ToolCall { session_id, .. } => own(session_id),
        AgentEvent::Plan {
            session_id,
            entries,
        } => own(session_id) && !entries.is_empty(),
        // One that had ended goes on, or a new one begins. Of an agent that
        // does not say when its turns end, such a turn would end the subagent.
        // Only a new one comes with its title.
        AgentEvent::Subagent {
            session_id,
            title,
            state: Some(perihelion_acp::SubagentState::Running),
            ..
        } => {
            own(session_id) && live.beside.reports_ends && (title.is_some() || !live.beside.halted)
        }
        _ => false,
    }
}

/// Whether `event` goes on with what came before it, so that it is held when
/// that is.
fn follows(event: &AgentEvent) -> bool {
    matches!(
        event,
        AgentEvent::MessageChunk { .. }
            | AgentEvent::ThoughtChunk { .. }
            | AgentEvent::AssistantImage { .. }
            | AgentEvent::ToolCall { .. }
            | AgentEvent::ToolCallUpdate { .. }
            | AgentEvent::ToolImages { .. }
            | AgentEvent::Plan { .. }
            | AgentEvent::Usage { .. }
            | AgentEvent::Subagent { .. }
            | AgentEvent::SessionMessage { .. }
            // What a request is judged by goes with the turn it is asked in.
            | AgentEvent::ToolPaths { .. }
            | AgentEvent::McpCall { .. }
            | AgentEvent::McpApproval { .. }
    )
}

/// The session that asks with `event`.
fn asked_by(event: &AgentEvent) -> Option<&str> {
    match event {
        AgentEvent::PermissionRequest { session_id, .. } => Some(session_id),
        AgentEvent::Question { session_id, .. } => session_id.as_deref(),
        _ => None,
    }
}

/// Tells the agent that nobody will answer what `event` asks.
fn refuse(live: &Live, event: &AgentEvent) {
    match event {
        AgentEvent::PermissionRequest { request_id, .. } => {
            let _ = (live.connection).respond_permission(request_id, PermissionDecision::Cancelled);
        }
        AgentEvent::Question { request_id, .. } => {
            let _ = live.connection.respond_question(request_id, None);
        }
        _ => {}
    }
}

/// Whether `event` waits for an answer from the user.
fn asks(live: &Live, event: &AgentEvent) -> bool {
    match event {
        AgentEvent::PermissionRequest { request_id, .. } => !live.answered.contains(request_id),
        // A link is asked on its own card, which no turn holds.
        AgentEvent::Question { elicitation, .. } => {
            !matches!(**elicitation, perihelion_acp::Elicitation::Link(_))
        }
        _ => false,
    }
}

impl Workspace {
    /// The `PromptFinished` that ends a turn of the agent's own when `event`
    /// says its model turn is over. `None` when there is nothing to do.
    pub(super) fn model_turn_ended(&mut self, key: &str, event: AgentEvent) -> Option<AgentEvent> {
        let AgentEvent::TurnEnded { session_id, failed } = event else {
            return Some(event);
        };
        let live = self.live.get_mut(key)?;
        if live.native.as_ref() != Some(&session_id) {
            return None;
        }
        live.beside.stopped = false;
        live.beside.halted = false;
        live.beside.reports_ends = true;
        if let Some(recorder) = &mut live.recorder {
            recorder.let_subagents_outlive();
        }
        if live.beside.own.is_none() || live.recorder.is_none() {
            // It ends what is held, so it waits behind it.
            if !live.beside.held.is_empty() {
                let ended = AgentEvent::TurnEnded { session_id, failed };
                live.beside.held.push(ended);
            }
            return None;
        }
        let stop_reason = if live.stop_requested {
            "cancelled"
        } else if failed {
            "error"
        } else {
            "end_turn"
        };
        Some(AgentEvent::PromptFinished {
            session_id,
            stop_reason: stop_reason.to_owned(),
        })
    }

    /// An event that came with no turn running. `true` when it needs no more.
    pub(super) fn beside_turn(
        &mut self,
        key: &str,
        event: &AgentEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(live) = self.live.get_mut(key) else {
            return false;
        };
        if live.recorder.is_some() {
            return false;
        }
        let asks = asks(live, event);
        if let Some(earlier) = &mut live.beside.earlier
            && !asks
        {
            let exited = matches!(event, AgentEvent::Exited { .. });
            if exited || earlier.claims(event) {
                let over = |earlier: &TurnRecorder, held: &AgentEvent| {
                    asked_by(held).is_some_and(|by| earlier.has_ended(by))
                };
                // One that had ended before it asked goes on, unrecorded so far.
                let held = std::mem::take(&mut live.beside.held);
                let goes_on: Vec<bool> = held.iter().map(|held| over(earlier, held)).collect();
                let changes = earlier.apply_background(event);
                let subagents = earlier.take_subagent_changes();
                let done = !earlier.lingers();
                // A subagent that ended now waits for no answer.
                let mut left = Vec::new();
                for (held, goes_on) in held.into_iter().zip(goes_on) {
                    match !goes_on && over(earlier, &held) {
                        true => left.push(held),
                        false => live.beside.held.push(held),
                    }
                }
                for event in &left {
                    refuse(live, event);
                }
                let thread = live.thread_id.clone();
                if done {
                    live.beside.earlier = None;
                }
                self.show_background_changes(&thread, changes);
                self.show_subagents(event, subagents, cx);
                self.reload_projects();
                cx.notify();
                return !exited;
            }
        }
        let Some(live) = self.live.get_mut(key) else {
            return false;
        };
        if live.beside.withdraw(event) {
            return true;
        }
        let goes_on = !live.beside.held.is_empty() && follows(event);
        if !asks && !goes_on && !starts_a_turn(live, event) {
            return false;
        }
        // A chat has one turn at a time, also with a second agent behind it.
        let thread = live.thread_id.clone();
        if self.thread_busy(&thread) {
            if let Some(live) = self.live.get_mut(key) {
                live.beside.held.push(event.clone());
            }
            return true;
        }
        // With no turn to show it, the caller refuses what is asked.
        self.start_own_turn(key, cx);
        false
    }

    /// Records what the agents of `thread` said while it could not have a
    /// turn of theirs: one was prepared, or another agent ran one.
    pub(super) fn replay_held(&mut self, thread: &ThreadId, cx: &mut Context<Self>) {
        let mut held = Vec::new();
        for (key, live) in &mut self.live {
            if live.thread_id == *thread && !live.beside.held.is_empty() {
                let events = std::mem::take(&mut live.beside.held);
                // A new session has nothing to do with what the old one said,
                // and no one is left to answer what it asked.
                if live.native.is_some() {
                    held.push((key.clone(), live.generation, events));
                    continue;
                }
                for event in &events {
                    refuse(live, event);
                }
            }
        }
        for (key, generation, events) in held {
            for event in events {
                self.on_agent_event(&key, generation, event, cx);
            }
        }
    }

    fn show_background_changes(&mut self, thread: &ThreadId, changes: Vec<ItemChange>) {
        for split in self.panes_of(thread) {
            for change in &changes {
                upsert(&mut split.items, change.item.clone());
            }
        }
        if let Some(open) = &mut self.open
            && open.thread.id == *thread
        {
            for change in changes {
                let ix = upsert(&mut open.items, change.item);
                open.transcript.changed(ix);
            }
        }
    }

    /// Starts recording a turn the agent began by itself.
    fn start_own_turn(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(live) = self.live.get(key) else {
            return;
        };
        let (thread, Some(session)) = (live.thread_id.clone(), live.beside.session.clone()) else {
            return;
        };
        let plan = match self.engine.begin_agent_turn(&thread, &session) {
            Ok(plan) => plan,
            Err(error) => {
                log::warn!("could not record a turn of the agent's own: {error}");
                return;
            }
        };
        let mut recorder = self.engine.recorder(&plan);
        let run = recorder.run_ordinal();
        let Some(live) = self.live.get_mut(key) else {
            return;
        };
        if let Some(native) = &live.native {
            recorder.prompt_dispatched(native);
        }
        recorder.follow(live.beside.earlier.take());
        live.let_work_outlive(&mut recorder);
        live.recorder = Some(recorder);
        live.stop_requested = false;
        live.beside.own = Some(OwnTurn::default());
        let generation = live.generation;
        let engine = self.engine.clone();
        let chat = thread.clone();
        cx.background_spawn(async move { engine.checkpoint_agent_turn(&chat, run) })
            .detach();
        self.next_prompt.forget(&thread);
        for split in self.panes_of(&thread) {
            upsert(&mut split.items, plan.user_item.clone());
            split.scroll_to_bottom();
        }
        if let Some(open) = &mut self.open
            && open.thread.id == thread
        {
            let ix = upsert(&mut open.items, plan.user_item.clone());
            open.transcript.changed(ix);
            open.running = Some(key.to_owned());
            open.thread.status = ThreadStatus::Running;
        }
        self.right.note(&thread);
        self.reload_projects();
        let key = key.to_owned();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(LOOK_EVERY).await;
                let more = this.update(cx, |this, cx| {
                    this.look_at_own_turn(&key, generation, run, cx)
                });
                if !matches!(more, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    /// Ends the turn of the agent's own once it has gone quiet. `false` when
    /// there is no more to look at.
    fn look_at_own_turn(
        &mut self,
        key: &str,
        generation: u64,
        run: u32,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(live) = self
            .live
            .get_mut(key)
            .filter(|live| live.generation == generation)
        else {
            return false;
        };
        let asking = live.permission().is_some();
        let (Some(recorder), Some(session), Some(own)) =
            (&live.recorder, &live.native, &mut live.beside.own)
        else {
            return false;
        };
        if recorder.run_ordinal() != run {
            return false;
        }
        if asking || recorder.questions().next().is_some() || recorder.has_open_tool() {
            own.quiet = 0;
            return true;
        }
        own.quiet += 1;
        let done = !own.spoke || own.closed && live.provider == "antigravity";
        if own.quiet < if done { SETTLED } else { QUIET } {
            return true;
        }
        live.connection.own_turn_over();
        let finished = AgentEvent::PromptFinished {
            session_id: session.clone(),
            stop_reason: "end_turn".to_owned(),
        };
        self.on_agent_event(key, generation, finished, cx);
        false
    }

    /// Ends the turn of the agent's own under `key` on Stop: no answer to a
    /// prompt will.
    pub(super) fn stop_own_turn(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(live) = self.live.get_mut(key) else {
            return;
        };
        let Some(own) = live.beside.own.as_ref().filter(|_| live.stop_requested) else {
            return;
        };
        // Where only a subagent was seen at work, most likely no model turn is
        // open whose end would take this back, so what the agent says is new.
        live.beside.stopped = own.spoke || !live.beside.reports_ends;
        let Some(session_id) = live.native.clone() else {
            return;
        };
        let generation = live.generation;
        let finished = AgentEvent::PromptFinished {
            session_id,
            stop_reason: "cancelled".to_owned(),
        };
        self.on_agent_event(key, generation, finished, cx);
    }
}
