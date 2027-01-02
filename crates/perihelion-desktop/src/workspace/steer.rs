//! Steer: a follow-up sent into the turn that is running, where the agent
//! takes it (`_session/steering`). Where it can't, the turn is stopped and the
//! follow-up goes first, as T3 Code's `interrupt_restart`.

use perihelion_acp::SteerOutcome;
use perihelion_core::{RunId, ThreadId};
use perihelion_engine::{
    JOIN_UNANSWERED, Steer, TaskDelivery, TaskDestination, TaskDispatch, UserMessageContext,
};

use super::composer_attachments::AttachmentSelection;
use super::queue::QueuedPrompt;
use super::turn::autopilot_unsaid;
use super::*;

/// How long after its turn ended a steer may still be answered.
const ANSWER_WAIT: Duration = Duration::from_secs(5);
const UNANSWERED: &str = "The agent didn't answer the steer. It may already have the message, \
    which waits in the queue, paused.";
/// Agents whose turn T3 Code does not restart for another agent's message.
fn outlasts(provider: &str) -> bool {
    matches!(provider, "claude-code" | "muse" | "pi")
        || provider.starts_with(perihelion_engine::REGISTRY_PROVIDER_PREFIX)
}

/// A running turn and the prompt that can go into it.
pub(super) type TaskWay = (String, QueuedPrompt);
const REFUSED: &str = "Couldn't steer the running turn. The message waits in the queue.";

/// A follow-up on its way into a running turn. Its id is the request's token.
#[derive(Clone, Debug)]
pub(super) struct Steering {
    pub item: QueuedPrompt,
    key: String,
    generation: u64,
    run: RunId,
    /// What is recorded with the message once the turn has it.
    context: UserMessageContext,
    /// The scheduled run whose prompt this is.
    pub(super) task: Option<Box<TaskDispatch>>,
}

/// How a follow-up gets to an agent that is working.
enum Way {
    Join,
    /// It goes once the turn has ended.
    Wait,
    /// A skill: the turn would have to be stopped for it.
    OwnTurn,
    Interrupt,
}

impl Workspace {
    /// Whether Steer puts a message into the running turn instead of stopping it.
    pub(super) fn joins_turn(&self) -> bool {
        let Some(open) = &self.open else { return false };
        let live = open.running.as_ref().and_then(|key| self.live.get(key));
        !send_keys::compacts(&open.items)
            && live.is_some_and(|live| live.connection.can_steer())
            && !self.picked_another_agent()
    }

    /// Whether the open chat's next message goes to another agent than the one
    /// that runs.
    fn picked_another_agent(&self) -> bool {
        let Some(open) = &self.open else { return false };
        let scope = self.pick_of(&open.thread.id).map(|pick| pick.agent_id);
        let key = scope.map(|scope| format!("{}:{scope}", open.thread.id));
        open.running.is_some() && key != open.running
    }

    /// Whether a Steer waits for the turn to end, as the agent that runs can't
    /// be restarted for another agent's message.
    pub(super) fn steer_waits(&self) -> bool {
        let running = (self.open.as_ref())
            .and_then(|open| open.running.as_ref())
            .and_then(|key| self.live.get(key));
        self.picked_another_agent() && running.is_some_and(|live| outlasts(&live.provider))
    }

    pub(super) fn steer_tooltip(&self) -> &'static str {
        if self.joins_turn() {
            "Send into the running turn"
        } else if self.steer_waits() {
            "Send after the running turn"
        } else {
            "Stop the agent and send this now"
        }
    }

    /// What the "Send now" of a follow-up does, which goes by the follow-up's
    /// own pick and not by the composer's.
    pub(super) fn row_tooltip(&self, item: &QueuedPrompt) -> &'static str {
        match self
            .running_key(&item.thread_id)
            .map(|key| self.steer_way(&key, item))
        {
            None => "Send this now",
            Some(Way::Join) => "Send into the running turn",
            Some(Way::Wait) => "Send after the running turn",
            Some(Way::OwnTurn | Way::Interrupt) => "Stop the agent and send this now",
        }
    }

    fn steer_way(&self, key: &str, item: &QueuedPrompt) -> Way {
        let chat = &item.thread_id;
        // A command, `/compact` and a fresh session are turns of their own.
        if item.fresh || !send_keys::lets_steer(&item.draft.text, self.items_shown(chat)) {
            return Way::Wait;
        }
        let Some(live) = self.live.get(key) else {
            return Way::Interrupt;
        };
        // Stopping would answer what the agent is asking.
        let asking = live.permission().is_some()
            || (live.recorder.as_ref()).is_some_and(|r| r.questions().next().is_some());
        let interrupt = if asking { Way::Wait } else { Way::Interrupt };
        // Another agent was picked: the running turn has the old one, so the
        // message never joins it. Another model or effort of the same agent
        // does, and counts from the next turn on, as in T3 Code.
        let picked = (item.pick.clone().or_else(|| self.pick_of(chat)))
            .map(|pick| format!("{chat}:{}", pick.agent_id));
        if picked.as_deref() != Some(key) {
            return if picked.is_some() && outlasts(&live.provider) {
                Way::Wait
            } else {
                interrupt
            };
        }
        if !live.connection.can_steer() || self.interaction_for(chat) != live.mode.interaction {
            return interrupt;
        }
        let ready = live.native.is_some()
            && live.recorder.is_some()
            && live.pending_prompt.is_none()
            && live.picking.is_none()
            && !live.stop_requested
            && !autopilot_unsaid(
                live,
                self.engine
                    .agent_runtime_mode(&live.thread_id, &live.provider),
            );
        if !ready {
            Way::Wait
        } else if self.needs_own_turn(key, item) {
            Way::OwnTurn
        } else {
            Way::Join
        }
    }

    /// Sends a waiting follow-up of the open chat ahead of the others.
    pub(super) fn send_now(
        &mut self,
        id: u64,
        how: Steer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(chat) = self.open.as_ref().map(|open| open.thread.id.clone()) {
            self.send_now_in(&chat, id, how, window, cx);
        }
    }

    /// [`Self::send_now`] for the follow-up `id` of `chat`, on screen or not.
    pub(super) fn send_now_in(
        &mut self,
        chat: &ThreadId,
        id: u64,
        how: Steer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let thread_id = chat.clone();
        let running = self.running_key(chat);
        // Already on its way: a second press does nothing.
        let Some(item) = self.queue.for_thread(&thread_id).find(|item| item.id == id) else {
            return;
        };
        let way = running.as_ref().map(|key| self.steer_way(key, item));
        if matches!(way, Some(Way::OwnTurn))
            && how == Steer::Queued
            && self.ask_to_stop_for_skill(chat, id, cx)
        {
            return;
        }
        self.queue.move_to_front(id);
        self.queue.resume(&thread_id);
        self.queue.set_maybe_sent(id, false);
        match (running, way) {
            (Some(key), Some(Way::Join)) => {
                if how == Steer::Composer {
                    self.decline_for_reply(chat, cx);
                }
                self.join_turn(&key, id, how, cx)
            }
            (Some(key), Some(Way::Interrupt)) => {
                self.cancel_chat_turn(chat, cx);
                // A turn the agent refused to stop was not steered.
                if (self.live.get(&key)).is_none_or(|live| live.stop_requested) {
                    self.queue.mark_steer(id, how);
                }
            }
            // The composer's Steer of a skill runs next, like a command; so does one
            // that others stood before.
            (Some(_), Some(Way::OwnTurn)) => self.notice_about(chat, queued_skill::NEEDS_NEW_TURN),
            (Some(_), _) => {}
            (None, _) => self.dispatch_queued_in(chat, window, cx),
        }
        cx.notify();
    }

    fn join_turn(&mut self, key: &str, id: u64, how: Steer, cx: &mut Context<Self>) {
        let Some(live) = self.live.get(key) else {
            return;
        };
        let thread_id = live.thread_id.clone();
        let stored = self.engine.store().get_thread(&thread_id).ok().flatten();
        let Some(workdir) = stored.and_then(|thread| self.engine.workdir(&thread).ok()) else {
            return;
        };
        let generation = live.generation;
        let Some(run) = live.recorder.as_ref().map(|r| r.run_id().clone()) else {
            return;
        };
        let provider = live.provider.clone();
        let audio = live.connection.supports_audio();
        let Some(item) = (self.queue.for_thread(&thread_id))
            .find(|item| item.id == id)
            .cloned()
        else {
            return;
        };
        let held = item.agent.as_ref().and_then(|agent| {
            self.engine
                .agent_write_refusal(agent, &thread_id)
                .or_else(|| {
                    self.engine
                        .agent_turn_refusal(Some(agent), &thread_id, &provider)
                })
        });
        if let Some(reason) = held {
            self.notice_about(&thread_id, reason);
            self.queue.pause(thread_id);
            return;
        }
        if !self.check_reply_in(&thread_id, &item.draft, cx) {
            self.queue.pause(thread_id);
            return;
        }
        let mut context = UserMessageContext::default().steering(how);
        if let Some(reply) = &item.draft.reply {
            context = context.with_reply_to(reply.source.clone());
        }
        if item.by_app || item.agent.is_some() {
            context = context.by_app();
        } else {
            self.dismiss_secret_cards(&thread_id, cx);
        }
        self.queue.remove(id);
        let files = item.draft.files.clone();
        let selected = AttachmentSelection::from_draft(&item.draft);
        self.queue.start_steering(Steering {
            item,
            key: key.to_owned(),
            generation,
            run,
            context,
            task: None,
        });
        // Noted as on its way before it goes, see `save_queue`.
        self.save_queue(cx);
        if files.is_empty() {
            self.send_steer(id, Vec::new(), cx);
            return;
        }
        cx.spawn(async move |this, cx| {
            let (captures, sent, images) = cx
                .background_spawn(async move {
                    let captures = selected.captures.clone();
                    let sent = selected.record(&workdir);
                    let images = split_images(&files, &workdir).0;
                    let images = encode_images(&images, &provider, audio);
                    (captures, sent, images)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(steering) = this.queue.steering_mut(id) {
                    let context = std::mem::take(&mut steering.context);
                    steering.context = context
                        .with_captures(captures)
                        .with_sent_attachments(sent.0, sent.1);
                }
                this.send_steer(id, images, cx);
            });
        })
        .detach();
    }

    /// The running turn of `chat` that the prompt of `dispatch` can go into
    /// right now, without stopping anything. "Steer or start" only.
    // shortcut: a compaction is looked for by the caller, off the UI thread.
    pub(super) fn task_joins(
        &mut self,
        dispatch: &TaskDispatch,
        chat: &ThreadId,
    ) -> Option<TaskWay> {
        let task = &dispatch.task;
        if task.delivery != TaskDelivery::Steer
            || task.destination != TaskDestination::Continue
            || self.queue.refused_runs.contains(&dispatch.run_id)
            || self.queue.has(chat)
            || self.queue.is_paused(chat)
            || self.queue.is_steering(chat)
        {
            return None;
        }
        let key = self.running_key(chat)?;
        // Taken out again at once: it waits with its task, not in the queue.
        let id = self.queue.push(chat.clone(), task.prompt.clone());
        let item = self
            .queue
            .for_thread(chat)
            .find(|item| item.id == id)?
            .clone();
        self.queue.remove(id);
        let live = self.live.get(&key)?;
        // Unattended, it joins only a turn that has the chat's model and options,
        // as T3 Code's `unattendedSteerAllowed`.
        let pick = self.pick_of(chat)?;
        let mut options: Vec<_> = pick.options.into_iter().collect();
        self.settings
            .fit_model_options(&pick.agent_id, pick.model.as_deref(), &mut options);
        let mut began = live.options.clone();
        options.sort();
        began.sort();
        if pick.model != live.model || options != began {
            return None;
        }
        let asking = live.permission().is_some()
            || (live.recorder.as_ref()).is_some_and(|r| r.questions().next().is_some());
        let joins = !asking && matches!(self.steer_way(&key, &item), Way::Join);
        joins.then_some((key, item))
    }

    /// Sends the prompt of a claimed run into the running turn of `chat`;
    /// `false` when it has to wait.
    pub(super) fn join_task_turn(
        &mut self,
        dispatch: &TaskDispatch,
        chat: &ThreadId,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((key, item)) = self.task_joins(dispatch, chat) else {
            return false;
        };
        let Some(live) = self.live.get(&key) else {
            return false;
        };
        let (generation, provider) = (live.generation, live.provider.clone());
        let Some(run) = live.recorder.as_ref().map(|r| r.run_id().clone()) else {
            return false;
        };
        let runs = self.engine.store().list_runs(chat).unwrap_or_default();
        let Some(turn) = runs.iter().find(|r| r.id == run).map(|r| r.ordinal) else {
            return false;
        };
        let context = UserMessageContext::default()
            .steering(Steer::Queued)
            .by_app();
        let context = self
            .engine
            .join_task_turn(dispatch, chat, &provider, turn, context);
        let context = match context {
            Ok(context) => context,
            Err(error) => {
                self.task_run_failed(dispatch, &error.to_string(), cx);
                return true;
            }
        };
        let id = item.id;
        self.queue.start_steering(Steering {
            item,
            key,
            generation,
            run,
            context,
            task: Some(Box::new(dispatch.clone())),
        });
        self.send_steer(id, Vec::new(), cx);
        true
    }

    /// The agent's answer to the prompt of a scheduled run.
    fn task_steered(
        &mut self,
        dispatch: &TaskDispatch,
        steering: Steering,
        outcome: SteerOutcome,
        cx: &mut Context<Self>,
    ) {
        let thread_id = steering.item.thread_id.clone();
        let result = match outcome {
            SteerOutcome::Injected => {
                let result = self.engine.task_joined(dispatch);
                self.record_joined(steering);
                self.task_turn_started(dispatch, &thread_id, true, cx);
                result
            }
            SteerOutcome::PromptRequired => self.engine.requeue_task_run(dispatch),
            SteerOutcome::Failed => {
                self.queue.refused_runs.insert(dispatch.run_id.clone());
                self.engine.requeue_task_run(dispatch)
            }
            SteerOutcome::Unanswered => {
                return self.task_run_failed(dispatch, JOIN_UNANSWERED, cx);
            }
        };
        if let Err(error) = result {
            log::warn!("saving a scheduled run: {error}");
        }
    }

    /// The words of a steered follow-up as they are recorded and sent.
    fn steered_text(&self, item: &QueuedPrompt) -> String {
        let text = item.draft.prompt();
        if self.settings.share_chats_with_agents {
            text
        } else {
            references::without_chat_reading(text)
        }
    }

    fn send_steer(&mut self, token: u64, images: Vec<PromptBlock>, cx: &mut Context<Self>) {
        // Gone with its chat.
        let Some(steering) = self.queue.steering_mut(token).cloned() else {
            return;
        };
        let text = self.steered_text(&steering.item);
        let live = self.live.get(&steering.key).filter(|live| {
            live.generation == steering.generation
                && !live.stop_requested
                && (live.recorder.as_ref()).is_some_and(|r| *r.run_id() == steering.run)
                && !autopilot_unsaid(
                    live,
                    self.engine
                        .agent_runtime_mode(&live.thread_id, &live.provider),
                )
        });
        // While the files were read the turn ended or was stopped, or the chat
        // left Full access and Kiro has not turned Autopilot off yet.
        let Some((live, native)) = live.and_then(|live| Some((live, live.native.clone()?))) else {
            return self.steered(token, SteerOutcome::PromptRequired, cx);
        };
        let mut blocks = vec![PromptBlock::Text(steering.context.joined_prompt(&text))];
        let taken = taken_media(&live.connection, &live.provider, &images);
        blocks.extend(taken.into_iter().cloned());
        if let Err(error) = live.connection.steer(&native, &blocks, token) {
            log::warn!("steering a turn: {error}");
            self.steered(token, SteerOutcome::Failed, cx);
        }
    }

    /// The agent's answer to a steered follow-up.
    pub(super) fn steered(&mut self, token: u64, outcome: SteerOutcome, cx: &mut Context<Self>) {
        let Some(mut steering) = self.queue.end_steering(token) else {
            return;
        };
        let thread_id = steering.item.thread_id.clone();
        match (steering.task.take(), outcome) {
            (Some(dispatch), outcome) => self.task_steered(&dispatch, steering, outcome, cx),
            (None, SteerOutcome::Injected) => self.record_joined(steering),
            (None, SteerOutcome::PromptRequired) => self.queue.put_returned(steering.item),
            (None, SteerOutcome::Failed) => {
                self.queue.put_returned(steering.item);
                self.notice_about(&thread_id, REFUSED);
            }
            (None, SteerOutcome::Unanswered) => self.hold_unanswered(steering.item),
        }
        // The turn may have ended while this was on its way.
        if !self.thread_busy(&thread_id) && !self.queue.is_steering(&thread_id) {
            if self.queue.has(&thread_id) {
                self.dispatch_queued_soon(&thread_id, cx);
            } else if !self.queue.is_paused(&thread_id) {
                self.after_turn(&thread_id, cx);
            }
        }
        cx.notify();
    }

    /// The agent may have `item` already, so it waits for the user's word.
    fn hold_unanswered(&mut self, item: QueuedPrompt) {
        let (id, thread_id) = (item.id, item.thread_id.clone());
        self.queue.put_returned(item);
        self.queue.set_maybe_sent(id, true);
        self.queue.pause(thread_id.clone());
        self.notice_about(&thread_id, UNANSWERED);
    }

    /// The turn of `thread_id` ended with a steer still open: an agent that
    /// never answers must not hold the queue for ever.
    pub(super) fn expire_steers(&mut self, thread_id: &ThreadId, cx: &mut Context<Self>) {
        let open = self.queue.steering_of(thread_id);
        if open.is_empty() {
            return;
        }
        let thread_id = thread_id.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(ANSWER_WAIT).await;
            let _ = this.update(cx, |this, cx| {
                // An answer that comes after this finds nothing and is ignored.
                let unanswered: Vec<_> = open
                    .into_iter()
                    .filter_map(|token| this.queue.end_steering(token))
                    .collect();
                if unanswered.is_empty() {
                    return;
                }
                // Stop leaves out what follows a turn.
                let stopped = this.queue.is_paused(&thread_id);
                for steering in unanswered {
                    match steering.task {
                        Some(dispatch) => this.task_run_failed(&dispatch, JOIN_UNANSWERED, cx),
                        None => this.hold_unanswered(steering.item),
                    }
                }
                // What the end of the turn left to the answer.
                if !stopped && !this.thread_busy(&thread_id) && !this.queue.is_steering(&thread_id)
                {
                    this.after_turn(&thread_id, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Puts an injected message in its turn's transcript.
    fn record_joined(&mut self, steering: Steering) {
        let thread_id = steering.item.thread_id.clone();
        let text = self.steered_text(&steering.item);
        let recorder = (self.live.get_mut(&steering.key))
            .filter(|live| live.generation == steering.generation)
            .and_then(|live| live.recorder.as_mut())
            .filter(|recorder| *recorder.run_id() == steering.run);
        let mut items: Vec<Item> = recorder
            .map(|recorder| recorder.join(&text, steering.context.clone()))
            .unwrap_or_default()
            .into_iter()
            .map(|change| change.item)
            .collect();
        if items.is_empty() {
            match self
                .engine
                .add_joined_message(&thread_id, &steering.run, &text, steering.context)
            {
                Ok(item) => items.push(item),
                Err(error) => return self.fail("Couldn't save the steered message", error),
            }
        }
        for split in self.panes_of(&thread_id) {
            for item in &items {
                upsert(&mut split.items, item.clone());
            }
            split.scroll_to_bottom();
        }
        if let Some(open) = &mut self.open
            && open.thread.id == thread_id
        {
            for item in items {
                let ix = upsert(&mut open.items, item);
                open.transcript.changed(ix);
            }
        }
    }
}

/// Whether a follow-up of `thread_id` is on its way into a turn.
pub(super) fn any_of(steering: &[Steering], thread_id: &ThreadId) -> bool {
    steering.iter().any(|s| s.item.thread_id == *thread_id)
}
