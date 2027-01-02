//! A command sent in plan mode waits until the live session says it is planning.

use super::*;
use perihelion_engine::{ModeStanding, mode_standing};

const NOT_OFFERED: &str =
    "This session offers no plan mode, so the command was not sent. Turn plan mode off to run it.";
pub(super) const NOT_SWITCHED: &str =
    "The agent did not switch to plan mode, so the command was not sent.";
pub(super) const TURNED_OFF: &str =
    "Plan mode was turned off before the agent confirmed it, so the command was not sent.";
pub(super) const STOPPED: &str =
    "Stopped before the agent confirmed plan mode, so the command was not sent.";
pub(super) const ENDED: &str =
    "The agent ended before it confirmed plan mode, so the command was not sent.";

/// Said as an OpenCode that asks starts: what its rules refuse, and why.
pub(super) const SUBAGENTS_REFUSED: &str = "Below Full access, Perihelion can't show questions from \
    OpenCode's subagents, so what they would ask about is refused, and agents of mode `all` can't \
    be started as subagents. If a command such as /review waits without an end, press Stop.";

/// How long a started Kiro session has to list its `autopilot` option, and to
/// answer a request to set it.
const AUTOPILOT_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// How the reason starts when a prompt is kept from an agent's looser mode.
pub(super) const NOT_SENT: &str = "Not sent:";

/// Whether the agent's error says a mode switch failed.
pub(in crate::workspace) fn is_mode_failure(message: &str) -> bool {
    message.starts_with("session/set_mode failed")
}

/// Whether a held command may go: `None` keeps waiting, an error says why it
/// must not be sent. `refused` is whether the agent turned the switch down,
/// whenever that was.
pub(super) fn plan_gate(
    planning: bool,
    config: Option<&SessionConfig>,
    refused: bool,
) -> Option<Result<(), &'static str>> {
    if !planning {
        return Some(Err(TURNED_OFF));
    }
    if refused {
        return Some(Err(NOT_SWITCHED));
    }
    match config {
        Some(config) if in_plan_mode(config) => Some(Ok(())),
        Some(config) if has_plan_mode(config) => None,
        _ => Some(Err(NOT_OFFERED)),
    }
}

/// The mode to ask for so that the session matches the two selectors.
pub(super) fn mode_switch(
    provider: &str,
    runtime: RuntimeMode,
    interaction: InteractionMode,
    config: &SessionConfig,
) -> Option<String> {
    acp_mode_for(provider, runtime, interaction, config)
        .or_else(|| leaving_plan(provider, interaction, config))
        .filter(|mode| config.current_mode_id.as_deref() != Some(mode.as_str()))
}

/// Kiro's plan agent is left for its first other one, Default. The picked agent
/// follows with the next message, as every pick does.
fn leaving_plan(
    provider: &str,
    interaction: InteractionMode,
    config: &SessionConfig,
) -> Option<String> {
    let plans = |id: &str| id.to_lowercase().contains("plan");
    let in_plan = config.current_mode_id.as_deref().is_some_and(plans);
    (provider == "kiro" && interaction != InteractionMode::Plan && in_plan)
        .then(|| config.available_modes.iter().find(|mode| !plans(&mode.id)))
        .flatten()
        .map(|mode| mode.id.clone())
}

/// Kiro's `autopilot` session option has to match the chat before a prompt goes:
/// on for Full access alone, as in T3 Code. The value to ask for, unless the
/// session has it or was asked for it last: an unanswered request may still
/// change what it reported.
pub(super) fn autopilot_to_ask(live: &Live, runtime: RuntimeMode) -> Option<&'static str> {
    let config = live.session_config.as_ref()?;
    let option = config.config_options.iter().find(|o| o.id == "autopilot")?;
    let wanted = match runtime {
        RuntimeMode::FullAccess => "on",
        _ => "off",
    };
    let set = match live.mode.autopilot {
        Some(asked) => asked == wanted,
        None => !live.mode.autopilot_unknown && option.current_value == wanted,
    };
    (!set && (wanted == "off" || offers(option, wanted))).then_some(wanted)
}

/// Asks for `value`. The prompt goes once the session has it and nothing asked
/// for earlier can undo it.
pub(super) fn request_autopilot(
    live: &mut Live,
    session: &str,
    value: &'static str,
) -> perihelion_acp::Result<()> {
    live.connection
        .set_config_option(session, "autopilot", value)?;
    live.mode.autopilot = Some(value);
    live.mode.autopilot_open.push(value);
    live.mode.autopilot_unknown = true;
    live.mode.autopilot_refused = None;
    live.mode.autopilot_watched = false;
    Ok(())
}

fn lists_autopilot(live: &Live) -> bool {
    let config = live.session_config.as_ref();
    config.is_some_and(|config| config.config_options.iter().any(|o| o.id == "autopilot"))
}

/// A Kiro session with no way to turn Autopilot off, under a chat below Full
/// access: a reply it runs was sent in Full access.
pub(super) fn no_switch(live: &Live, runtime: RuntimeMode) -> bool {
    live.provider == "kiro" && runtime != RuntimeMode::FullAccess && !lists_autopilot(live)
}

/// Below Full access a Kiro session takes a message only once it has said that
/// Autopilot is off. Whether it has not.
pub(in crate::workspace) fn autopilot_unsaid(live: &Live, runtime: RuntimeMode) -> bool {
    let off = live.mode.autopilot.is_none()
        && !live.mode.autopilot_unknown
        && live.session_config.as_ref().is_some_and(|config| {
            let mut options = config.config_options.iter();
            options.any(|o| o.id == "autopilot" && o.current_value == "off")
        });
    live.provider == "kiro" && runtime != RuntimeMode::FullAccess && !off
}

/// What the prompt waits for, or why it is not sent, while Autopilot differs from
/// the chat's mode. `None`: it does not.
fn autopilot_gate(live: &mut Live, runtime: RuntimeMode, agent: &str) -> Option<PromptGate> {
    // An old `kiro-cli` has no switch, and one that has it may list it late.
    if !lists_autopilot(live) {
        if live.provider != "kiro" || runtime == RuntimeMode::FullAccess {
            return None;
        }
        return Some(match live.mode.autopilot_overdue {
            false => PromptGate::Wait,
            true => PromptGate::Refuse(format!(
                "{NOT_SENT} {agent} has no switch to turn Autopilot off, so it could act without \
                 asking in {}. Update Kiro CLI, or use Full access.",
                runtime.label()
            )),
        });
    }
    let refused = || {
        PromptGate::Refuse(format!(
            "{NOT_SENT} {agent} did not turn Autopilot off, so it would act without asking in {}.",
            runtime.label()
        ))
    };
    let Some(wanted) = autopilot_to_ask(live, runtime) else {
        return live.mode.autopilot.map(|_| PromptGate::Wait);
    };
    // Taken, so that the next message asks again. Autopilot left off only asks
    // more than the chat does.
    let asked = live.mode.autopilot_refused.take() != Some(wanted)
        && (live.native.clone())
            .is_some_and(|session| request_autopilot(live, &session, wanted).is_ok());
    match asked {
        true => Some(PromptGate::Wait),
        false => (wanted == "off").then(refused),
    }
}

/// The mode switch a session has not answered yet.
#[derive(Default)]
pub(in crate::workspace) struct ModeState {
    /// The mode asked for, and the one before it when that was known.
    switching: Option<(String, Option<String>)>,
    /// The agent turned down the latest switch.
    pub(super) refused: bool,
    /// The Autopilot value asked for last, until the session has it or not.
    autopilot: Option<&'static str>,
    /// What was asked for and never answered, in time or not: the agent may
    /// still do it.
    autopilot_open: Vec<&'static str>,
    /// What the session last reported of Autopilot may not hold.
    autopilot_unknown: bool,
    /// The Autopilot value the agent did not switch to.
    autopilot_refused: Option<&'static str>,
    /// A clock runs for the session to list its Autopilot option, or to answer.
    autopilot_watched: bool,
    /// The number of the latest clock; an earlier one counts for nothing.
    autopilot_clock: u32,
    /// The option was not listed in time.
    autopilot_overdue: bool,
    /// Autopilot came back on during this reply and was turned off once.
    autopilot_again: bool,
    /// The user was told that this agent's own mode decides.
    told: bool,
    /// Whether the chat of this session builds or plans.
    pub(in crate::workspace) interaction: InteractionMode,
}

/// Asks for `mode`. Until the answer, the session's mode is not known.
pub(super) fn request_mode(
    live: &mut Live,
    session: &str,
    mode: String,
) -> perihelion_acp::Result<()> {
    live.connection.set_mode(session, mode.clone())?;
    let now = live
        .session_config
        .as_mut()
        .and_then(|config| config.current_mode_id.take());
    let before = match live.mode.switching.take() {
        None => now,
        // Asked twice, as at a session's start: the mode before stands.
        Some((to, before)) if to == mode => now.or(before),
        // With another switch in flight the agent may be in either mode.
        Some(_) => None,
    };
    live.mode.switching = Some((mode, before));
    live.mode.refused = false;
    Ok(())
}

impl ModeState {
    /// Whether an open request may still take Autopilot away from `value`. An
    /// answer does not say which request it is to, nor does an update.
    fn may_leave(&self, value: &str) -> bool {
        self.autopilot_open.iter().any(|asked| *asked != value)
    }

    /// Forgets what the session before said of Autopilot.
    pub(super) fn new_session(&mut self) {
        self.autopilot = None;
        self.autopilot_open.clear();
        self.autopilot_unknown = false;
        self.autopilot_refused = None;
        self.autopilot_watched = false;
        self.autopilot_clock += 1;
        self.autopilot_overdue = false;
    }

    /// Forgets what ended the turn before: the next message asks again.
    pub(super) fn new_turn(&mut self) {
        self.autopilot_again = false;
        self.autopilot_refused = None;
    }

    /// Keeps track of the switch in flight as the agent answers.
    /// What an earlier session of the process says of Autopilot is not `native`'s.
    pub(super) fn on_event(
        &mut self,
        event: &AgentEvent,
        native: Option<&String>,
        config: Option<&mut SessionConfig>,
    ) {
        match event {
            AgentEvent::ConfigOptionsUpdated {
                session_id,
                config_options,
            } if native == Some(session_id) => {
                let now = config_options.iter().find(|o| o.id == "autopilot");
                if let Some(now) = now.map(|o| o.current_value.as_str()) {
                    self.autopilot_unknown = self.may_leave(now);
                    if !self.autopilot_unknown && self.autopilot == Some(now) {
                        self.autopilot = None;
                    }
                }
            }
            // What the session reports after an answer decides, not the answer.
            AgentEvent::ConfigOptionAnswered {
                session_id,
                config_id,
                value,
                ok,
            } if native == Some(session_id) && config_id == "autopilot" => {
                let Some(at) = (self.autopilot_open.iter()).position(|asked| asked == value) else {
                    return;
                };
                self.autopilot_open.remove(at);
                let set = config.as_ref().is_some_and(|config| {
                    let mut options = config.config_options.iter();
                    options.any(|o| o.id == "autopilot" && o.current_value == *value)
                });
                if *ok && set && !self.may_leave(value) {
                    self.autopilot_unknown = false;
                    self.autopilot = None;
                } else if self.autopilot_open.is_empty() {
                    self.autopilot_refused = self.autopilot.take();
                }
            }
            AgentEvent::ModeUpdated { mode_id, .. } => {
                self.refused = false;
                if self.switching.as_ref().is_some_and(|(to, _)| to == mode_id) {
                    self.switching = None;
                }
            }
            // A refused switch leaves the agent in the mode it was in.
            AgentEvent::Error { message } if is_mode_failure(message) => {
                if let Some((_, before)) = self.switching.take() {
                    self.refused = true;
                    if let Some(config) = config {
                        config.current_mode_id = config.current_mode_id.take().or(before);
                    }
                }
            }
            _ => {}
        }
    }
}

/// OpenCode reads its rules only as it starts: a process started for Full
/// access cannot be made to ask afterwards.
pub(super) fn acts_unasked(live: &Live, runtime: RuntimeMode) -> bool {
    live.provider == "opencode"
        && runtime != RuntimeMode::FullAccess
        && !live.connection.asks_first()
}

/// Whether a prompt may go to the agent in the mode its session is in.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::workspace) enum PromptGate {
    Send,
    /// Sent, with this said once: the agent's own mode decides.
    Tell(String),
    /// The switch to a mode that fits has not been answered.
    Wait,
    /// Not sent, for this reason.
    Refuse(String),
}

pub(super) fn prompt_gate(
    live: &mut Live,
    runtime: RuntimeMode,
    interaction: InteractionMode,
    agent: &str,
) -> PromptGate {
    if acts_unasked(live, runtime) {
        return PromptGate::Refuse(format!(
            "{NOT_SENT} {agent} was started with Full access and takes {} only when it starts \
             again. Stop this reply, then send the message again.",
            runtime.label()
        ));
    }
    if let Some(gate) = autopilot_gate(live, runtime, agent) {
        return gate;
    }
    let Some(config) = &live.session_config else {
        return PromptGate::Send;
    };
    let before = live.mode.switching.as_ref().and_then(|(_, m)| m.as_deref());
    let current = config.current_mode_id.as_deref().or(before);
    let standing = mode_standing(&live.provider, runtime, interaction, config, current);
    if standing == ModeStanding::Within {
        return PromptGate::Send;
    }
    if live.mode.switching.is_some() {
        return PromptGate::Wait;
    }
    let name = current
        .map(|id| {
            let mode = config.available_modes.iter().find(|m| m.id == id);
            mode.map_or(id, |m| m.name.as_str())
        })
        .map_or_else(
            || "an unknown mode".into(),
            |name| format!("\u{201c}{name}\u{201d}"),
        );
    let chat = runtime.label();
    if standing == ModeStanding::Looser || live.mode.refused {
        return PromptGate::Refuse(format!(
            "{NOT_SENT} {agent} is in {name} and has no mode to switch to that fits {chat}. Pick a looser \
             permission mode for this chat, or another agent."
        ));
    }
    if std::mem::replace(&mut live.mode.told, true) {
        return PromptGate::Send;
    }
    PromptGate::Tell(format!(
        "{agent} is in {name}, which Perihelion can't compare with {chat}: the agent's own mode \
         decides what it asks about."
    ))
}

impl Workspace {
    /// Asks a running session to plan for the command it holds. A new session
    /// is asked when it starts.
    pub(super) fn ask_for_plan(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(live) = self.live.get_mut(key).filter(|live| live.held_for_plan) else {
            return;
        };
        let planning = live.mode.interaction == InteractionMode::Plan;
        let runtime = self
            .engine
            .agent_runtime_mode(&live.thread_id, &live.provider);
        let Some(session) = live.native.clone() else {
            return;
        };
        let mode = live
            .session_config
            .as_ref()
            .filter(|config| has_plan_mode(config))
            .and_then(|config| {
                acp_mode_for(&live.provider, runtime, InteractionMode::Plan, config)
            });
        let refused = match mode {
            _ if !planning => Some(TURNED_OFF),
            None => Some(NOT_OFFERED),
            Some(mode) => request_mode(live, &session, mode)
                .err()
                .map(|_| NOT_SWITCHED),
        };
        if let Some(reason) = refused {
            self.drop_held_command(key, reason, cx);
        }
    }

    /// The gate for the prompt of the session under `key`.
    pub(in crate::workspace) fn gate_of(&mut self, key: &str) -> PromptGate {
        let agents = &self.agents;
        let Some(live) = self.live.get_mut(key) else {
            return PromptGate::Send;
        };
        let agent = agents
            .iter()
            .find(|choice| live_key(&live.thread_id, choice) == key)
            .map_or("the agent", |choice| choice.label.as_str());
        let runtime = self
            .engine
            .agent_runtime_mode(&live.thread_id, &live.provider);
        prompt_gate(live, runtime, live.mode.interaction, agent)
    }

    /// Starts the clock on what a session has yet to say of Autopilot: that it
    /// has the option, or the answer to a request. Silence counts as a no, so
    /// that no prompt waits for ever and no reply runs on with Autopilot on. An
    /// agent silent about turning it off is ended: the next message starts it
    /// again, with nothing left open.
    pub(super) fn watch_autopilot(&mut self, key: &str, cx: &mut Context<Self>) {
        let unlisted = |live: &Live| live.provider == "kiro" && !lists_autopilot(live);
        let Some(live) = self.live.get_mut(key) else {
            return;
        };
        if live.native.is_none()
            || (live.mode.autopilot.is_none() && !unlisted(live))
            || std::mem::replace(&mut live.mode.autopilot_watched, true)
        {
            return;
        }
        live.mode.autopilot_clock += 1;
        let (key, generation, clock) = (key.to_owned(), live.generation, live.mode.autopilot_clock);
        let wait = cx.background_executor().timer(AUTOPILOT_WAIT);
        cx.spawn(async move |this, cx| {
            wait.await;
            let _ = this.update(cx, |this, cx| {
                let Some(live) = (this.live.get_mut(&key))
                    .filter(|l| l.generation == generation && l.mode.autopilot_clock == clock)
                else {
                    return;
                };
                live.mode.autopilot_watched = false;
                let unanswered = live.mode.autopilot.take();
                if unanswered.is_some() {
                    live.mode.autopilot_refused = unanswered;
                } else if unlisted(live) {
                    live.mode.autopilot_overdue = true;
                } else {
                    return;
                }
                this.look_again(&key, cx);
                let waits = |live: &Live| live.pending_prompt.is_some();
                if unanswered == Some("off") && !this.live.get(&key).is_some_and(waits) {
                    this.end_at_once(&key, cx);
                }
            });
        })
        .detach();
    }

    /// Decides anew about the prompt that waits and the reply that runs under
    /// `key`, as an answer of the agent does. This one is to no request.
    fn look_again(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(live) = self.live.get(key) else {
            return;
        };
        let (generation, Some(session_id)) = (live.generation, live.native.clone()) else {
            return;
        };
        let event = AgentEvent::ConfigOptionAnswered {
            session_id,
            config_id: "autopilot".to_owned(),
            value: String::new(),
            ok: false,
        };
        self.on_agent_event(key, generation, event, cx);
    }

    /// Asks the running agent of `chat` for the modes the chat is in now. A
    /// message that waited for the modes before may go with these.
    pub(in crate::workspace) fn push_mode_to_live(
        &mut self,
        chat: &ThreadId,
        cx: &mut Context<Self>,
    ) {
        self.ask_live_mode(chat);
        let keys: Vec<_> = (self.live.iter())
            .filter(|(_, live)| live.thread_id == *chat)
            .map(|(key, live)| (key.clone(), live.pending_prompt.is_some()))
            .collect();
        for (key, waits) in keys {
            self.watch_autopilot(&key, cx);
            if waits {
                self.look_again(&key, cx);
            }
        }
    }

    /// Turns Autopilot off again when it comes on under a reply of a chat below
    /// Full access, and stops the reply where that does not hold.
    pub(super) fn hold_autopilot(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(live) = self.live.get_mut(key) else {
            return;
        };
        // Before the prompt goes the gate decides; an answer may be on its way.
        if live.recorder.is_none() || live.pending_prompt.is_some() || live.mode.autopilot.is_some()
        {
            return;
        }
        let runtime = self
            .engine
            .agent_runtime_mode(&live.thread_id, &live.provider);
        if autopilot_to_ask(live, runtime) != Some("off") {
            return;
        }
        // One refusal, or a second return, ends it: no going round.
        let failed = live.mode.autopilot_refused.take() == Some("off")
            || std::mem::replace(&mut live.mode.autopilot_again, true);
        if !failed
            && let Some(native) = live.native.clone()
            && request_autopilot(live, &native, "off").is_ok()
        {
            return self.watch_autopilot(key, cx);
        }
        let chat = live.thread_id.clone();
        let agent = self
            .agents
            .iter()
            .find(|choice| live_key(&chat, choice) == key)
            .map_or("The agent", |choice| choice.label.as_str());
        let said = format!(
            "Stopped: {agent} did not keep Autopilot off, so it would act without asking in {}.",
            runtime.label()
        );
        self.end_at_once(key, cx);
        self.notice_about(&chat, said);
        cx.notify();
    }

    /// Ends the agent under `key` now, keeping what its reply had written, and
    /// holds what is queued behind it.
    pub(in crate::workspace) fn end_at_once(&mut self, key: &str, cx: &mut Context<Self>) {
        if let Some(live) = self.live.get_mut(key) {
            live.connection.shutdown();
            let generation = live.generation;
            if let Some(recorder) = live.recorder.as_mut() {
                recorder.force_stop();
                live.stop_requested = true;
                let chat = live.thread_id.clone();
                self.queue.pause(chat);
                self.on_agent_event(key, generation, AgentEvent::Exited { code: None }, cx);
            }
        }
        self.live.remove(key);
    }

    /// Takes back the prompt that still waits for the session of `key` and
    /// ends its turn: nothing was sent, so no result will follow. False when
    /// none waits.
    pub(super) fn withdraw_prompt(
        &mut self,
        key: &str,
        refused: Option<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(live) = self.live.get_mut(key) else {
            return false;
        };
        let Some(session_id) = live.native.clone() else {
            return false;
        };
        if live.pending_prompt.take().is_none() {
            return false;
        }
        live.pending_images.clear();
        live.held_for_plan = false;
        let (generation, thread_id) = (live.generation, live.thread_id.clone());
        // A stopped message comes back to the composer.
        let draft = refused
            .is_none()
            .then(|| live.submitted_draft.take())
            .flatten();
        let stop_reason = if let Some(reason) = &refused {
            // What waits behind it was written for after it.
            self.queue.pause(thread_id.clone());
            let error = AgentEvent::Error {
                message: reason.clone(),
            };
            self.on_agent_event(key, generation, error, cx);
            "error"
        } else {
            live.stop_requested = true;
            "cancelled"
        };
        let ended = AgentEvent::PromptFinished {
            session_id,
            stop_reason: stop_reason.into(),
        };
        self.on_agent_event(key, generation, ended, cx);
        if let Some(sent) = draft {
            self.give_back(thread_id, sent, cx);
        }
        if let Some(reason) = refused {
            self.notice = Some(reason.into());
        }
        cx.notify();
        true
    }

    /// Ends the turn of a held command without sending it, and puts its text
    /// back. Does nothing when the session of `key` holds none.
    pub(super) fn drop_held_command(
        &mut self,
        key: &str,
        reason: &'static str,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.live.get_mut(key) else {
            return;
        };
        let Some(session_id) = live.native.clone() else {
            return;
        };
        if !std::mem::take(&mut live.held_for_plan) {
            return;
        }
        live.pending_prompt = None;
        live.pending_images.clear();
        let draft = live.submitted_draft.take();
        // Not a failure to alert about.
        let stopped = std::mem::replace(&mut live.stop_requested, true);
        let (generation, thread_id) = (live.generation, live.thread_id.clone());
        // What waits behind it was written for after it. Stop and Steer have their own say.
        if reason != STOPPED && !stopped {
            self.queue.pause(thread_id.clone());
        }
        // Nothing was sent, so no result will follow: end the turn here.
        let ended = AgentEvent::PromptFinished {
            session_id,
            stop_reason: "cancelled".into(),
        };
        self.on_agent_event(key, generation, ended, cx);
        if let Some(sent) = draft {
            self.give_back(thread_id, sent, cx);
        }
        self.notice = Some(reason.into());
        cx.notify();
    }

    /// Takes back a message its agent did not get. One queued for another agent
    /// than its chat has now waits for that one; else it is the message box's.
    pub(in crate::workspace) fn give_back(
        &mut self,
        id: ThreadId,
        (draft, pick): Submitted,
        cx: &mut Context<Self>,
    ) {
        if pick.is_some() && pick != self.pick_of(&id) {
            let item = self.queue.push_draft(id.clone(), draft);
            self.queue.set_pick(item, pick);
            self.queue.move_to_front(item);
            self.queue.pause(id);
            cx.notify();
        } else {
            self.recover_draft_later(id, draft, cx);
        }
    }

    /// [`Workspace::recover_draft`] from where no window is at hand.
    pub(in crate::workspace) fn recover_draft_later(
        &self,
        id: ThreadId,
        draft: ComposerDraft,
        cx: &mut Context<Self>,
    ) {
        let handle = self.window_handle;
        let entity = cx.entity();
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| {
                entity.update(cx, |this, cx| this.recover_draft(&id, draft, window, cx))
            });
        });
    }
}
