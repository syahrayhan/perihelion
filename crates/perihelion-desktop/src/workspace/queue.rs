//! Follow-ups typed while an agent works: each waits in a per-thread queue
//! and goes out as its own turn, in order, once the running turn ends.
//!
//! Stopping a turn pauses that thread's queue so nothing leaves behind the
//! user's back; steering sends one follow-up first, see `steer`.

use std::collections::{HashMap, HashSet};

use perihelion_core::ThreadId;
use perihelion_engine::Steer;

use super::steer::{self, Steering};
use super::*;

/// One waiting follow-up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct QueuedPrompt {
    pub id: u64,
    pub thread_id: ThreadId,
    pub draft: ComposerDraft,
    /// Sent with `/clear` armed: it starts a fresh session.
    pub fresh: bool,
    /// The chat whose agent rewrote it; it is held to that chat's permissions.
    pub agent: Option<ThreadId>,
    /// Set once the running turn was stopped to send this one.
    pub steer: Option<Steer>,
    /// The app or an agent wrote it, not the user.
    pub by_app: bool,
    /// The agent may already have it: it goes only when the user says so.
    pub maybe_sent: bool,
    /// The agent, model and options picked when the user queued it, which it
    /// goes with, as in T3 Code. `None` follows the chat's pick.
    pub pick: Option<ChatModelChoice>,
}

impl QueuedPrompt {
    /// The first line with words on it, for a one-line row.
    pub fn preview(&self) -> String {
        let text = cite::written_out(&self.draft.text, &self.draft.references);
        text.lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .or_else(|| {
                let first = self.draft.comments.first()?;
                Some(first.text.as_str())
            })
            .or_else(|| self.draft.references.first().map(|r| r.title()))
            .unwrap_or("")
            .to_owned()
    }
}

/// Follow-ups of every thread, oldest first within a thread.
#[derive(Debug, Default)]
pub(super) struct FollowUpQueue {
    items: Vec<QueuedPrompt>,
    next_id: u64,
    /// What skills mean for what waits.
    pub skills: queued_skill::QueuedSkills,
    /// Threads whose queue waits for the user (after a plain Stop).
    paused: HashSet<ThreadId>,
    /// Threads whose long queue shows every row.
    unfolded: HashSet<ThreadId>,
    /// Threads whose follow-ups changed since the store was last written.
    dirty: HashSet<ThreadId>,
    /// The follow-up of each thread on its way to the agent, until it went.
    going: HashMap<ThreadId, QueuedPrompt>,
    /// Follow-ups on their way into a running turn, see `steer`.
    steering: Vec<Steering>,
    /// Follow-ups that came back from a turn, kept in the order they were sent.
    returned: HashSet<u64>,
    /// Scheduled runs an agent refused to take into its turn; they wait for a
    /// turn of their own.
    pub refused_runs: HashSet<String>,
}

/// A longer queue shows its first two follow-ups and a button for the rest, as in T3 Code.
const QUEUE_VISIBLE_ROWS: usize = 3;

impl FollowUpQueue {
    /// Adds `text` at the end of `thread_id`'s queue and returns its id.
    pub fn push(&mut self, thread_id: ThreadId, text: String) -> u64 {
        self.push_draft(
            thread_id,
            ComposerDraft {
                text,
                ..ComposerDraft::default()
            },
        )
    }

    /// Adds what the app or an agent's app page wrote.
    pub fn push_by_app(&mut self, thread_id: ThreadId, text: String) {
        let id = self.push(thread_id, text);
        if let Some(item) = self.items.iter_mut().find(|item| item.id == id) {
            item.by_app = true;
        }
    }

    pub fn push_draft(&mut self, thread_id: ThreadId, draft: ComposerDraft) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.dirty.insert(thread_id.clone());
        self.items.push(QueuedPrompt {
            id,
            thread_id,
            draft,
            fresh: false,
            agent: None,
            steer: None,
            by_app: false,
            maybe_sent: false,
            pick: None,
        });
        id
    }

    /// Puts back a follow-up an earlier run kept, at the end of its queue.
    pub fn restore(
        &mut self,
        thread_id: ThreadId,
        draft: ComposerDraft,
        fresh: bool,
        agent: Option<ThreadId>,
        steer: Option<Steer>,
        by_app: bool,
    ) -> u64 {
        let id = self.push_draft(thread_id, draft);
        if let Some(item) = self.items.last_mut() {
            (item.fresh, item.agent, item.steer, item.by_app) = (fresh, agent, steer, by_app);
        }
        id
    }

    pub fn set_pick(&mut self, id: u64, pick: Option<ChatModelChoice>) {
        if let Some(item) = self.items.iter_mut().find(|item| item.id == id) {
            item.pick = pick;
            self.dirty.insert(item.thread_id.clone());
        }
    }

    /// Sets or lifts the hold on a follow-up the agent may already have.
    pub fn set_maybe_sent(&mut self, id: u64, maybe_sent: bool) {
        if let Some(item) = self.items.iter_mut().find(|item| item.id == id)
            && item.maybe_sent != maybe_sent
        {
            item.maybe_sent = maybe_sent;
            self.dirty.insert(item.thread_id.clone());
        }
    }

    /// Gives the follow-up `id` the words an agent wrote. Its attachments stay.
    pub fn rewrite(&mut self, id: u64, text: String, agent: Option<ThreadId>) {
        if let Some(item) = self.items.iter_mut().find(|item| item.id == id) {
            item.draft.text = text;
            item.draft.references.clear();
            item.agent = agent;
            self.dirty.insert(item.thread_id.clone());
        }
    }

    /// Moves `id` before `before` of the same chat, or to its end.
    pub fn move_before(&mut self, id: u64, before: Option<u64>) {
        let Some(item) = self.remove(id) else { return };
        let ix = self
            .items
            .iter()
            .position(|q| Some(q.id) == before && q.thread_id == item.thread_id)
            .unwrap_or(self.items.len());
        self.dirty.insert(item.thread_id.clone());
        self.items.insert(ix, item);
    }

    /// Records that the running turn was stopped to send `id`.
    pub fn mark_steer(&mut self, id: u64, how: Steer) {
        if let Some(item) = self.items.iter_mut().find(|item| item.id == id) {
            item.steer = Some(how);
            self.dirty.insert(item.thread_id.clone());
        }
    }

    /// Makes the follow-up `id` start a fresh session.
    pub fn mark_fresh(&mut self, id: u64) {
        if let Some(item) = self.items.iter_mut().find(|item| item.id == id) {
            item.fresh = true;
            self.dirty.insert(item.thread_id.clone());
        }
    }

    pub fn has_fresh(&self, thread_id: &ThreadId) -> bool {
        self.for_thread(thread_id).any(|item| item.fresh)
    }

    /// The waiting follow-ups of `thread_id`, in sending order.
    pub fn for_thread<'a>(
        &'a self,
        thread_id: &'a ThreadId,
    ) -> impl Iterator<Item = &'a QueuedPrompt> + 'a {
        self.items.iter().filter(move |q| q.thread_id == *thread_id)
    }

    /// Every waiting follow-up, of every thread.
    pub fn iter(&self) -> impl Iterator<Item = &QueuedPrompt> {
        self.items.iter()
    }

    pub fn drafts(&self) -> impl Iterator<Item = (&ThreadId, &ComposerDraft)> {
        self.iter().map(|item| (&item.thread_id, &item.draft))
    }

    pub fn has(&self, thread_id: &ThreadId) -> bool {
        self.for_thread(thread_id).next().is_some()
    }

    pub fn len_for(&self, thread_id: &ThreadId) -> usize {
        self.for_thread(thread_id).count()
    }

    /// Takes the next follow-up of `thread_id`, unless its queue is paused.
    pub fn pop_next(&mut self, thread_id: &ThreadId) -> Option<QueuedPrompt> {
        if self.paused.contains(thread_id) {
            return None;
        }
        let ix = self.items.iter().position(|q| q.thread_id == *thread_id)?;
        // Whatever resumed the queue, this one waits for the user.
        if self.items[ix].maybe_sent {
            self.paused.insert(thread_id.clone());
            return None;
        }
        self.dirty.insert(thread_id.clone());
        Some(self.items.remove(ix))
    }

    /// Puts `item` back at the front of its thread's queue (it couldn't go).
    pub fn put_back(&mut self, item: QueuedPrompt) {
        self.going.retain(|_, going| going.id != item.id);
        let ix = self
            .items
            .iter()
            .position(|q| q.thread_id == item.thread_id)
            .unwrap_or(self.items.len());
        self.dirty.insert(item.thread_id.clone());
        self.items.insert(ix, item);
    }

    pub fn remove(&mut self, id: u64) -> Option<QueuedPrompt> {
        let ix = self.items.iter().position(|q| q.id == id)?;
        let item = self.items.remove(ix);
        self.dirty.insert(item.thread_id.clone());
        Some(item)
    }

    /// The pick the follow-up of `thread_id` on its way goes with.
    pub fn going_pick(&self, thread_id: &ThreadId) -> Option<&ChatModelChoice> {
        self.going.get(thread_id)?.pick.as_ref()
    }

    /// Keeps `item`, taken out to be sent, until the transcript has it.
    pub fn going(&mut self, item: QueuedPrompt) {
        self.dirty.insert(item.thread_id.clone());
        self.going.insert(item.thread_id.clone(), item);
    }

    /// The follow-up of `thread_id` that was on its way.
    pub fn take_going(&mut self, thread_id: &ThreadId) -> Option<QueuedPrompt> {
        let item = self.going.remove(thread_id)?;
        self.dirty.insert(thread_id.clone());
        Some(item)
    }

    /// The follow-ups of `thread_id` that left the queue and are not yet in the
    /// transcript.
    pub fn on_their_way<'a>(
        &'a self,
        thread_id: &'a ThreadId,
    ) -> impl Iterator<Item = &'a QueuedPrompt> + 'a {
        // A scheduled run is kept by its task, not here.
        let steering = self.steering.iter().filter(|s| s.task.is_none());
        let steering = steering.map(|s| &s.item);
        let steering = steering.filter(move |item| item.thread_id == *thread_id);
        self.going.get(thread_id).into_iter().chain(steering)
    }

    pub fn start_steering(&mut self, steering: Steering) {
        self.dirty.insert(steering.item.thread_id.clone());
        self.steering.push(steering);
    }

    pub fn steering_mut(&mut self, id: u64) -> Option<&mut Steering> {
        self.steering.iter_mut().find(|s| s.item.id == id)
    }

    pub fn end_steering(&mut self, id: u64) -> Option<Steering> {
        let ix = self.steering.iter().position(|s| s.item.id == id)?;
        let steering = self.steering.remove(ix);
        self.dirty.insert(steering.item.thread_id.clone());
        Some(steering)
    }

    /// The follow-ups of `thread_id` on their way into a turn.
    pub fn steering_of(&self, thread_id: &ThreadId) -> Vec<u64> {
        let of_thread = |s: &&Steering| s.item.thread_id == *thread_id;
        let open = self.steering.iter().filter(of_thread);
        open.map(|s| s.item.id).collect()
    }

    pub fn is_steering(&self, thread_id: &ThreadId) -> bool {
        steer::any_of(&self.steering, thread_id)
    }

    /// Puts back a follow-up the running turn did not take: ahead of the
    /// queue, behind those sent before it.
    pub fn put_returned(&mut self, item: QueuedPrompt) {
        let ix = (self.items.iter())
            .position(|q| q.thread_id == item.thread_id && !self.returned.contains(&q.id))
            .unwrap_or(self.items.len());
        self.returned.insert(item.id);
        self.dirty.insert(item.thread_id.clone());
        self.items.insert(ix, item);
    }

    /// Has `thread_id`'s queue written again, after a write that failed.
    pub fn mark_dirty(&mut self, thread_id: ThreadId) {
        self.dirty.insert(thread_id);
    }

    /// The threads whose follow-ups changed since this was last asked.
    pub fn take_dirty(&mut self) -> HashSet<ThreadId> {
        std::mem::take(&mut self.dirty)
    }

    /// Swaps `id` with the follow-up before it in the same thread.
    pub fn move_up(&mut self, id: u64) {
        let Some(ix) = self.items.iter().position(|q| q.id == id) else {
            return;
        };
        let thread = self.items[ix].thread_id.clone();
        if let Some(prev) = self.items[..ix].iter().rposition(|q| q.thread_id == thread) {
            self.items.swap(prev, ix);
            self.dirty.insert(thread);
        }
    }

    /// Swaps `id` with the follow-up after it in the same thread.
    pub fn move_down(&mut self, id: u64) {
        let Some(ix) = self.items.iter().position(|q| q.id == id) else {
            return;
        };
        let thread = self.items[ix].thread_id.clone();
        if let Some(next) = self.items[ix + 1..]
            .iter()
            .position(|q| q.thread_id == thread)
        {
            self.items.swap(ix, ix + 1 + next);
            self.dirty.insert(thread);
        }
    }

    /// Moves `id` to the front of its thread's queue.
    pub fn move_to_front(&mut self, id: u64) {
        if let Some(item) = self.remove(id) {
            self.put_back(item);
        }
    }

    /// Drops the follow-ups and pauses of chats that are gone.
    pub fn forget(&mut self, gone: impl Fn(&ThreadId) -> bool) {
        let lost = self.items.iter().filter(|item| gone(&item.thread_id));
        self.dirty.extend(lost.map(|item| item.thread_id.clone()));
        self.items.retain(|item| !gone(&item.thread_id));
        self.going.retain(|id, _| !gone(id));
        self.steering.retain(|s| !gone(&s.item.thread_id));
        self.paused.retain(|id| !gone(id));
        self.unfolded.retain(|id| !gone(id));
        self.skills.forget(gone);
    }

    pub fn pause(&mut self, thread_id: ThreadId) {
        self.paused.insert(thread_id);
    }

    pub fn resume(&mut self, thread_id: &ThreadId) {
        self.paused.remove(thread_id);
    }

    pub fn is_paused(&self, thread_id: &ThreadId) -> bool {
        self.paused.contains(thread_id)
    }

    #[cfg(test)]
    pub fn clear(&mut self) {
        self.items.clear();
        self.paused.clear();
    }
}

impl Workspace {
    /// The agent, model and options a message of `chat` goes with now.
    pub(super) fn pick_of(&self, chat: &ThreadId) -> Option<ChatModelChoice> {
        if self.popped(chat) {
            let thread = self.popped_thread(chat)?;
            return self.popped_pick(&thread).map(|(_, pick)| pick);
        }
        if self.shows(chat) && !self.holding_send() {
            return self.picked_agent().map(|_| self.composer_pick());
        }
        self.hidden_pick(chat)
    }

    /// Queues what the user wrote, with what is picked for it now.
    pub(super) fn queue_typed(&mut self, chat: ThreadId, draft: ComposerDraft) -> u64 {
        let pick = self.pick_of(&chat);
        let id = self.queue.push_draft(chat, draft);
        self.queue.set_pick(id, pick);
        id
    }

    /// Whether `item` was queued with another pick than its chat has now: in the
    /// message box it would go to that one.
    pub(super) fn picked_for_another(&self, item: &QueuedPrompt) -> bool {
        item.pick.is_some() && item.pick != self.pick_of(&item.thread_id)
    }

    /// Edits a waiting follow-up: its words go back into the composer.
    pub(super) fn edit_queued(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        if !self
            .queue
            .for_thread(&open.thread.id)
            .any(|item| item.id == id)
        {
            return;
        }
        let Some(mut item) = self.queue.remove(id) else {
            return;
        };
        if item.by_app || item.agent.is_some() {
            item.draft.text = agent_commands::as_not_typed(item.draft.text);
        }
        let current = self.current_draft(cx);
        if !current.is_empty() {
            self.spare_drafts
                .entry(item.thread_id.clone())
                .or_default()
                .push_back(current);
            self.persist_spare_drafts(&item.thread_id);
        }
        // Its pick comes back with its words, as in T3 Code.
        if let Some(pick) = item.pick {
            self.take_back_pick(&item.thread_id, pick, cx);
        }
        self.apply_composer_draft(item.draft, true, window, cx);
        cx.notify();
    }

    /// Makes the pick of an edited follow-up the chat's again, unless it can't
    /// be used: the chat keeps the one it has then.
    pub(super) fn take_back_pick(
        &mut self,
        chat: &ThreadId,
        pick: ChatModelChoice,
        cx: &mut Context<Self>,
    ) {
        if (self.turn_of(chat, &pick.agent_id, None, Vec::new())).is_none() {
            return;
        }
        if !self.shows(chat) {
            return self.keep_chat_pick(chat.clone(), pick);
        }
        if let Some(ix) =
            (self.agents.iter()).position(|agent| agent.provider_scope() == pick.agent_id)
        {
            self.select_agent(ix, cx);
            self.selected_model = pick.model;
            self.selected_options = pick.options;
            // While the sent chat still shows, it is the next draft's pick.
            if !self.carry_pick() {
                self.save_chat_pick();
            }
        }
    }

    /// Sends a waiting follow-up now, into the running turn or ahead of the
    /// others, see [`Self::send_now`].
    pub(super) fn steer_queued(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.send_now(id, Steer::Queued, window, cx);
    }

    /// The composer's Steer: sends the composer's words into the running turn,
    /// or as soon as it ends, ahead of anything already queued.
    pub(super) fn steer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dictation_takes_send(dictation::SendAs::Steer, cx) {
            return;
        }
        let mut draft = self.current_draft(cx);
        draft.boxes.clear();
        if self.holding_send() || self.held_by_keys(cx) || !self.check_reply_draft(&draft, cx) {
            return;
        }
        let Some(open) = &self.open else { return };
        if !draft.says_something() || open.running.is_none() {
            return;
        }
        // A fresh session never joins the running turn: it waits its turn, as in T3 Code.
        if self.fresh_session_due(&open.thread.id) {
            self.send(window, cx);
            return;
        }
        if self.still_attaching(cx)
            || self.refuses_long_message(&draft, cx)
            || self.refuses_attachments(&draft.files, cx)
        {
            return;
        }
        // No turn takes it: asked now, not when it would leave the queue.
        if self.asks_to_sign_out(draft.text.trim()) {
            self.ask_sign_out_here(window, cx);
            self.clear_composer(window, cx);
            return;
        }
        let Some(open) = &self.open else { return };
        let id = self.queue_typed(open.thread.id.clone(), draft);
        self.clear_composer(window, cx);
        self.send_now(id, Steer::Composer, window, cx);
    }

    /// Lets a paused queue go: the next follow-up leaves now if the thread is idle.
    pub(super) fn resume_queue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let thread_id = open.thread.id.clone();
        self.queue.resume(&thread_id);
        // "Send next" is the user's word for one that may have been sent.
        let next = self.queue.for_thread(&thread_id).next().map(|item| item.id);
        if let Some(id) = next {
            self.queue.set_maybe_sent(id, false);
        }
        self.dispatch_queued(window, cx);
        cx.notify();
    }

    /// The waiting follow-ups of the open thread, above the composer.
    pub(super) fn render_queue(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let thread_id = &open.thread.id;
        if !self.queue.has(thread_id) {
            return None;
        }
        let palette = theme::palette(cx);
        let paused = self.queue.is_paused(thread_id);
        let running = open.running.is_some();
        let count = self.queue.len_for(thread_id);
        let title = match (paused, count) {
            (true, 1) => "1 follow-up paused".to_string(),
            (true, n) => format!("{n} follow-ups paused"),
            (false, 1) => "1 follow-up queued".to_string(),
            (false, n) => format!("{n} follow-ups queued"),
        };
        let header = h_flex()
            .gap_2()
            .text_xs()
            .child(
                div()
                    .flex_1()
                    .font_medium()
                    .text_color(palette.text_secondary)
                    .child(title),
            )
            .when(paused && !running, |this| {
                this.child(
                    Button::new("queue-resume")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Play)
                        .label("Send next")
                        .tooltip("Send the next follow-up now")
                        .on_click(cx.listener(|this, _, window, cx| this.resume_queue(window, cx))),
                )
            })
            .child(
                Button::new("queue-clear")
                    .ghost()
                    .xsmall()
                    .label("Clear")
                    .tooltip("Drop every queued follow-up")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(open) = &this.open {
                            let ids: Vec<u64> = this
                                .queue
                                .for_thread(&open.thread.id)
                                .map(|q| q.id)
                                .collect();
                            for id in ids {
                                this.queue.remove(id);
                            }
                        }
                        cx.notify();
                    })),
            );
        let collapsible = count > QUEUE_VISIBLE_ROWS;
        let show_all = self.queue.unfolded.contains(thread_id);
        let visible = if collapsible && !show_all {
            QUEUE_VISIBLE_ROWS - 1
        } else {
            count
        };
        let rows = self
            .queue
            .for_thread(thread_id)
            .take(visible)
            .enumerate()
            .map(|(ix, item)| {
                let id = item.id;
                // Moved below the fold, the row would be gone: show every row.
                let folds_away = collapsible && !show_all && ix + 1 == visible;
                let thread = thread_id.clone();
                let send_now = self.row_tooltip(item);
                h_flex()
                    .id(("queued", id as usize))
                    .gap_1()
                    .text_xs()
                    .child(
                        div()
                            .flex_none()
                            .w_4()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{}.", ix + 1)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(palette.text_secondary)
                            .child(item.preview()),
                    )
                    .when(item.maybe_sent, |this| {
                        this.child(
                            div()
                                .flex_none()
                                .text_color(palette.warning)
                                .child("May have been sent"),
                        )
                    })
                    .child(
                        Button::new(("queued-steer", id as usize))
                            .ghost()
                            .xsmall()
                            .icon(IconName::ArrowUp)
                            .accessibility_label(send_now)
                            .tooltip(send_now)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.steer_queued(id, window, cx)
                            })),
                    )
                    .when(count > 1, |this| {
                        this.child(
                            Button::new(("queued-up", id as usize))
                                .ghost()
                                .xsmall()
                                .icon(IconName::ChevronUp)
                                .accessibility_label("Move up")
                                .tooltip("Move up")
                                .disabled(ix == 0)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.queue.move_up(id);
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new(("queued-down", id as usize))
                                .ghost()
                                .xsmall()
                                .icon(IconName::ChevronDown)
                                .accessibility_label("Move down")
                                .tooltip("Move down")
                                .disabled(ix + 1 == count)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.queue.move_down(id);
                                    if folds_away {
                                        this.queue.unfolded.insert(thread.clone());
                                    }
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        Button::new(("queued-edit", id as usize))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Pencil)
                            .accessibility_label("Edit")
                            .tooltip("Edit in the composer")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.edit_queued(id, window, cx)
                            })),
                    )
                    .child(
                        Button::new(("queued-remove", id as usize))
                            .ghost()
                            .xsmall()
                            .icon(IconName::X)
                            .accessibility_label("Remove")
                            .tooltip("Remove")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.queue.remove(id);
                                cx.notify();
                            })),
                    )
            })
            .collect::<Vec<_>>();
        Some(
            v_flex()
                .px_3()
                .py_1p5()
                .gap_1()
                .rounded(cx.theme().radius)
                .bg(palette.inset)
                .child(header)
                .children(rows)
                .children(self.skill_question(thread_id, cx))
                .when(collapsible, |this| {
                    let thread = thread_id.clone();
                    this.child(
                        h_flex().justify_end().child(
                            Button::new("queue-show-all")
                                .ghost()
                                .xsmall()
                                .label(if show_all {
                                    "Show fewer".to_string()
                                } else {
                                    format!("Show all {count} queued")
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if !this.queue.unfolded.remove(&thread) {
                                        this.queue.unfolded.insert(thread.clone());
                                    }
                                    cx.notify();
                                })),
                        ),
                    )
                })
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follow_ups_leave_one_at_a_time_in_order() {
        let mut queue = FollowUpQueue::default();
        let a = ThreadId::generate();
        let b = ThreadId::generate();
        queue.push(a.clone(), "first".into());
        queue.push(b.clone(), "other thread".into());
        queue.push(a.clone(), "second".into());
        assert_eq!(queue.len_for(&a), 2);
        assert_eq!(queue.pop_next(&a).unwrap().draft.text, "first");
        assert_eq!(queue.pop_next(&a).unwrap().draft.text, "second");
        assert!(queue.pop_next(&a).is_none());
        assert!(queue.has(&b));
    }

    #[test]
    fn a_paused_queue_keeps_its_follow_ups() {
        let mut queue = FollowUpQueue::default();
        let a = ThreadId::generate();
        queue.push(a.clone(), "wait".into());
        queue.pause(a.clone());
        assert!(queue.pop_next(&a).is_none());
        queue.resume(&a);
        assert_eq!(queue.pop_next(&a).unwrap().draft.text, "wait");
    }

    #[test]
    fn reordering_stays_within_a_thread() {
        let mut queue = FollowUpQueue::default();
        let a = ThreadId::generate();
        let b = ThreadId::generate();
        let one = queue.push(a.clone(), "one".into());
        queue.push(b.clone(), "b".into());
        let two = queue.push(a.clone(), "two".into());
        let three = queue.push(a.clone(), "three".into());
        queue.move_up(two);
        let order: Vec<_> = queue.for_thread(&a).map(|q| q.id).collect();
        assert_eq!(order, vec![two, one, three]);
        queue.move_to_front(three);
        let order: Vec<_> = queue.for_thread(&a).map(|q| q.id).collect();
        assert_eq!(order, vec![three, two, one]);
        // Moving the first one up does nothing.
        queue.move_up(three);
        assert_eq!(queue.for_thread(&a).next().unwrap().id, three);
        assert_eq!(queue.len_for(&b), 1);
        // Down steps over another chat's follow-up, and the last stays last.
        queue.move_down(three);
        let order: Vec<_> = queue.for_thread(&a).map(|q| q.id).collect();
        assert_eq!(order, vec![two, three, one]);
        queue.move_down(one);
        assert_eq!(queue.for_thread(&a).last().unwrap().id, one);
    }

    #[gpui_kit::test]
    fn a_queue_past_three_folds_behind_show_all(cx: &mut gpui_kit::TestAppContext) {
        use super::super::shortcuts::tests::memory_window;
        use gpui_kit::test::TestWindowExt as _;
        let (owner, window, ids, _dirs) = memory_window(cx, &["One"]);
        cx.update_window(window, |_, w, app| {
            let queued = owner.update(app, |view, cx| {
                view.open_thread(&ids[0], w, cx);
                view.open.as_mut().unwrap().running = Some("turn".into());
                ["a", "b", "c", "d"].map(|t| view.queue.push(ids[0].clone(), t.into()))
            });
            w.render_frame(app);
            assert!(w.try_find(("queued-edit", queued[1] as usize)).is_some());
            assert!(w.try_find(("queued-edit", queued[2] as usize)).is_none());
            w.click("queue-show-all", app);
            w.render_frame(app);
            assert!(w.try_find(("queued-edit", queued[3] as usize)).is_some());
            // Folded again, moving the last shown row down keeps it on screen.
            w.click("queue-show-all", app);
            w.render_frame(app);
            w.click(("queued-down", queued[1] as usize), app);
            w.render_frame(app);
            assert!(w.try_find(("queued-edit", queued[1] as usize)).is_some());
            let order: Vec<_> = owner
                .read(app)
                .queue
                .drafts()
                .map(|(_, d)| &d.text)
                .collect();
            assert_eq!(order, ["a", "c", "b", "d"]);
        })
        .unwrap();
    }

    #[test]
    fn a_follow_up_that_could_not_go_returns_to_the_front() {
        let mut queue = FollowUpQueue::default();
        let a = ThreadId::generate();
        queue.push(a.clone(), "one".into());
        queue.push(a.clone(), "two".into());
        let first = queue.pop_next(&a).unwrap();
        queue.put_back(first);
        assert_eq!(queue.pop_next(&a).unwrap().draft.text, "one");
    }

    #[test]
    fn queued_input_keeps_text_and_removable_files_across_a_refused_dispatch() {
        let mut queue = FollowUpQueue::default();
        let chat = ThreadId::generate();
        let draft = ComposerDraft {
            text: "  retry this  ".into(),
            files: vec!["photo.png".into(), "main.rs".into()],
            ..ComposerDraft::default()
        };
        let id = queue.push_draft(chat.clone(), draft.clone());
        let item = queue.pop_next(&chat).unwrap();
        assert_eq!(item.preview(), "retry this");
        queue.put_back(item);
        assert_eq!(queue.remove(id).unwrap().draft, draft);
    }

    #[test]
    fn comments_alone_make_a_queued_message() {
        let comment =
            crate::review_comment::ReviewComment::on_file("src/a.rs", "one", 1, 1, "Rename this")
                .unwrap();
        let item = QueuedPrompt {
            id: 1,
            thread_id: ThreadId::generate(),
            fresh: false,
            agent: None,
            steer: None,
            by_app: false,
            maybe_sent: false,
            pick: None,
            draft: ComposerDraft {
                comments: vec![comment],
                ..ComposerDraft::default()
            },
        };
        assert!(!item.draft.is_empty());
        assert_eq!(item.preview(), "Rename this");
        assert!(item.draft.prompt().starts_with("<review_comment "));
    }

    #[test]
    fn preview_skips_blank_lines() {
        let item = QueuedPrompt {
            id: 1,
            thread_id: ThreadId::generate(),
            fresh: false,
            agent: None,
            steer: None,
            by_app: false,
            maybe_sent: false,
            pick: None,
            draft: ComposerDraft {
                text: "\n\n  fix the test  \nmore".into(),
                ..ComposerDraft::default()
            },
        };
        assert_eq!(item.preview(), "fix the test");
    }
}
