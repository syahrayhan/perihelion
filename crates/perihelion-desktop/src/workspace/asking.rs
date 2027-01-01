//! The questions agents wait on: their cards, sending the answer, and what
//! becomes of typed words when a question goes away unanswered.

use gpui_kit::FocusHandle;
use perihelion_acp::{AcpError, Answers};
use perihelion_engine::{AnswerFiles, PendingQuestion, QuestionOutcome, answers_with_files};

use super::question_card::{CardEvent, QuestionCard};
use super::*;

/// Which agent asked.
#[derive(Clone, PartialEq, Eq)]
pub(super) enum Asker {
    /// A chat's turn: its key in `live` and that process.
    Turn(String, u64),
}

/// A question with its card.
pub(super) struct Card {
    pub(super) asker: Asker,
    pub(super) request: String,
    pub(super) view: Entity<QuestionCard>,
    /// A link that came after its turn: no recorder holds it.
    after_turn: bool,
    _events: Subscription,
}

/// What an Enter meant for a card that has just gone may no longer do: send the chat's draft.
const SAME_ENTER: Duration = Duration::from_millis(500);

/// The focus while a card stands in the main window's composer's place.
#[derive(Default)]
pub(super) struct CardFocus {
    /// The open chat, when the last draw showed its card.
    shown: Option<ThreadId>,
    /// The composer came back in the last draw.
    pub(super) gone: bool,
    /// Where the focus waits for the composer, which the card gave it to.
    waits: Option<FocusHandle>,
    /// The open card holds the focus, as of the last draw.
    holds: bool,
    /// It held it until the last draw, in which another question has its place.
    pub(super) held_by_last: bool,
    /// The chats whose card went, and when, or when Enter was last held back for them.
    went: HashMap<ThreadId, Instant>,
    /// The last key no binding took repeats because it is held down: right for what a
    /// message box reports, stale for a bound key, see `send_keys::key_repeats`.
    pub(super) repeats: bool,
}

impl Workspace {
    /// Called on every draw of the main window.
    pub(super) fn note_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.open.as_ref().map(|open| open.thread.id.clone());
        let card = (open.as_ref())
            .filter(|id| !self.popped(id))
            .and_then(|id| self.question_card_of(id));
        let shown = open.clone().filter(|_| card.is_some());
        let holds = card.is_some_and(|card| card.read(cx).holds_focus(window, cx));
        self.card_focus.held_by_last = self.card_focus.holds && !holds;
        self.card_focus.holds = holds;
        self.card_focus.gone = shown.is_none() && open.is_some() && self.card_focus.shown == open;
        self.card_focus.shown = shown;
        if self.card_focus.shown.is_none()
            && let Some(at) = self.card_focus.waits.take()
            && self.card_focus.gone
            && at.is_focused(window)
        {
            self.focus_content(window, cx);
        }
    }

    /// The lost focus went to where the focus is now. The composer gets it back if it was
    /// the composer's or a card's before, and a card still stands there.
    pub(super) fn wait_for_composer(&mut self, window: &Window, cx: &App) {
        if self.card_focus.shown.is_some() {
            self.card_focus.waits = window.focused(cx);
        }
    }

    /// A card of `chat` went away.
    pub(super) fn card_went(&mut self, chat: ThreadId, cx: &App) {
        let now = cx.background_executor().now();
        let went = &mut self.card_focus.went;
        went.retain(|_, at| now.duration_since(*at) < SAME_ENTER);
        went.insert(chat, now);
    }

    /// Whether an Enter in `chat`'s message box belongs to the card that stood there
    /// before: pressed twice, or still held, which `repeats` says however late the first
    /// repeat comes.
    pub(super) fn enter_of_card(&mut self, chat: &ThreadId, repeats: bool, cx: &App) -> bool {
        let now = cx.background_executor().now();
        match self.card_focus.went.get_mut(chat) {
            Some(at) if now.duration_since(*at) < SAME_ENTER => {
                *at = now;
                true
            }
            _ => repeats,
        }
    }

    pub(super) fn new_card(
        &mut self,
        asker: Asker,
        question: PendingQuestion,
        cx: &mut Context<Self>,
    ) -> Card {
        let resize = self.settings.resize_image_attachments;
        let (message, elicitation) = (question.message, question.elicitation);
        let view = cx.new(|cx| QuestionCard::new(message, elicitation, resize, cx));
        let request = question.request_id;
        let events = {
            let (asker, request) = (asker.clone(), request.clone());
            cx.subscribe(&view, move |this, _, event: &CardEvent, cx| {
                let reply = match event {
                    CardEvent::Send(answers, files) => Some((answers.clone(), files.clone())),
                    CardEvent::Dismiss => None,
                };
                this.answer_question(&asker, &request, reply, cx);
            })
        };
        Card {
            asker,
            request,
            view,
            after_turn: false,
            _events: events,
        }
    }

    /// Brings the cards of the turn under `key` in line with its questions.
    /// Returns the chat when the agent has asked something new.
    pub(super) fn sync_questions(&mut self, key: &str, cx: &mut Context<Self>) -> Option<ThreadId> {
        let live = self.live.get(key)?;
        let asker = Asker::Turn(key.to_owned(), live.generation);
        let thread = live.thread_id.clone();
        let open: Vec<PendingQuestion> = live
            .recorder
            .as_ref()
            .map(|recorder| recorder.questions().cloned().collect())
            .unwrap_or_default();
        let (kept, gone): (Vec<Card>, Vec<Card>) = std::mem::take(&mut self.cards)
            .into_iter()
            .partition(|card| {
                !matches!(&card.asker, Asker::Turn(other, _) if other == key)
                    || card.asker == asker
                        && (card.after_turn || open.iter().any(|q| q.request_id == card.request))
            });
        self.cards = kept;
        // However a question went away, the agent gets a reply. One already
        // answered is unknown to the connection, so this sends nothing.
        for card in gone.iter().filter(|card| card.asker == asker) {
            let _ = live.connection.respond_question(&card.request, None);
        }
        if !gone.is_empty() {
            self.card_went(thread.clone(), cx);
        }
        self.keep_drafts(&thread, &gone, cx);
        let mut asked = None;
        for question in open {
            let known = self
                .cards
                .iter()
                .any(|card| card.asker == asker && card.request == question.request_id);
            if !known {
                let card = self.new_card(asker.clone(), question, cx);
                self.cards.push(card);
                asked = Some(thread.clone());
            }
        }
        asked
    }

    /// A sign-in link can follow the turn that asked for it, as after Claude's
    /// `/mcp reconnect`. Its card stays until it is answered or withdrawn.
    pub(super) fn ask_after_turn(
        &mut self,
        key: &str,
        question: PendingQuestion,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.live.get(key) else {
            return;
        };
        let asker = Asker::Turn(key.to_owned(), live.generation);
        let mut card = self.new_card(asker, question, cx);
        card.after_turn = true;
        self.cards.push(card);
    }

    pub(super) fn withdraw_after_turn(&mut self, key: &str, request: &str, cx: &App) {
        let before = self.cards.len();
        self.cards.retain(|card| {
            !(card.after_turn
                && card.request == request
                && matches!(&card.asker, Asker::Turn(other, _) if other == key))
        });
        if self.cards.len() < before
            && let Some(live) = self.live.get(key)
        {
            self.card_went(live.thread_id.clone(), cx);
        }
    }

    /// The agent says a link's flow is finished. That accepts it only when the
    /// user went there; otherwise it is turned down as not answered.
    pub(super) fn link_completed(&mut self, asker: &Asker, request: &str, cx: &mut Context<Self>) {
        let Some(card) = self.card(asker, request) else {
            return;
        };
        let opened = card.read(cx).opened();
        if !opened {
            card.update(cx, |card, _| card.ended_by_agent = true);
        }
        self.answer_question(asker, request, opened.then(Default::default), cx);
    }

    /// Words typed into questions that went away move to the chat's draft.
    pub(super) fn keep_drafts(&mut self, thread: &ThreadId, gone: &[Card], cx: &mut Context<Self>) {
        let typed: Vec<String> = gone
            .iter()
            .flat_map(|card| card.view.read(cx).drafts())
            .collect();
        let files: Vec<String> = gone
            .iter()
            .flat_map(|card| card.view.read(cx).attached())
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        if !typed.is_empty() || !files.is_empty() {
            let draft = drafts::ComposerDraft {
                text: typed.join("\n\n"),
                files,
                ..Default::default()
            };
            self.recover_draft_later(thread.clone(), draft, cx);
        }
    }

    /// The card to show for `thread`'s turn: the oldest question first.
    pub(super) fn question_card_of(&self, thread: &ThreadId) -> Option<Entity<QuestionCard>> {
        self.cards
            .iter()
            .find(|card| match &card.asker {
                Asker::Turn(key, generation) => self.live.get(key).is_some_and(|live| {
                    live.thread_id == *thread && live.generation == *generation
                }),
            })
            .map(|card| card.view.clone())
    }

    /// Files dropped on a chat that waits on a question go to its card, never
    /// into the composer's draft, which is out of sight. Says whether it did.
    pub(super) fn drop_on_question(
        &self,
        thread: &ThreadId,
        paths: &gpui_kit::ExternalPaths,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(card) = self.question_card_of(thread) else {
            return false;
        };
        card.update(cx, |card, cx| card.drop_files(paths.paths().to_vec(), cx));
        true
    }

    /// The card under a pane that only follows its chat.
    pub(super) fn pane_question(
        &self,
        thread: &ThreadId,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let card = self.question_card_of(thread)?;
        // The composer is another chat's here.
        card.update(cx, |card, _| card.stands_for(None));
        Some(div().flex_none().p_2().child(card))
    }

    /// The card in the composer's place, with the turn's Stop beside it.
    pub(super) fn render_question_composer(
        &self,
        open: &OpenThread,
        card: Entity<QuestionCard>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let composer = self.composer.focus_handle(cx);
        card.update(cx, |card, _| card.stands_for(Some(composer)));
        v_flex()
            .w_full()
            .min_w_0()
            .gap_1()
            .child(card)
            .when(open.running.is_some(), |this| {
                this.child(
                    h_flex().justify_end().child(
                        Button::new("question-stop")
                            .ghost()
                            .small()
                            .icon(IconName::CircleStop)
                            .label("Stop")
                            .tooltip("Stop the turn that asks")
                            .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                    ),
                )
            })
            .into_any_element()
    }

    /// Sends the answer, or with `None` the dismissal, and records it. Files
    /// are first copied to where the chat keeps them.
    pub(super) fn answer_question(
        &mut self,
        asker: &Asker,
        request: &str,
        reply: Option<(Answers, AnswerFiles)>,
        cx: &mut Context<Self>,
    ) {
        let thread = match asker {
            Asker::Turn(key, _) => self.live.get(key).map(|live| live.thread_id.clone()),
        };
        match (reply, thread) {
            (Some((answers, files)), Some(thread)) if !files.is_empty() => {
                let (asker, request) = (asker.clone(), request.to_owned());
                let engine = self.engine.clone();
                cx.spawn(async move |this, cx| {
                    let kept = cx
                        .background_spawn(async move { engine.keep_answer_files(&thread, &files) })
                        .await;
                    let _ = this.update(cx, |this, cx| match kept {
                        Ok(kept) => {
                            this.deliver_answer(&asker, &request, Some((answers, kept)), cx)
                        }
                        Err(error) => this.answer_failed(&asker, &request, &error.to_string(), cx),
                    });
                })
                .detach();
            }
            (reply, _) => self.deliver_answer(asker, request, reply, cx),
        }
    }

    fn answer_failed(&mut self, asker: &Asker, request: &str, error: &str, cx: &mut Context<Self>) {
        self.notice = Some(format!("Couldn't send the answer: {error}").into());
        if let Some(card) = self.card(asker, request) {
            card.update(cx, |card, cx| card.retry(cx));
        }
        cx.notify();
    }

    /// `reply` holds the answers as typed and the files as kept.
    fn deliver_answer(
        &mut self,
        asker: &Asker,
        request: &str,
        reply: Option<(Answers, AnswerFiles)>,
        cx: &mut Context<Self>,
    ) {
        let connection = match asker {
            Asker::Turn(key, generation) => self
                .live
                .get(key)
                .filter(|live| live.generation == *generation)
                .map(|live| live.connection.clone()),
        };
        let wire = reply.as_ref().map(|(answers, files)| {
            match self.card(asker, request).filter(|_| !files.is_empty()) {
                Some(card) => answers_with_files(card.read(cx).elicitation(), answers, files),
                None => answers.clone(),
            }
        });
        let sent = match connection {
            Some(connection) => connection.respond_question(request, wire.as_ref()),
            None => Err(AcpError::UnknownQuestion),
        };
        if let Err(error) = sent {
            if let Some((_, files)) = &reply {
                self.engine.drop_answer_files(files);
            }
            return self.answer_failed(asker, request, &error.to_string(), cx);
        }
        let ended_by_agent = self
            .card(asker, request)
            .is_some_and(|card| card.read(cx).ended_by_agent);
        match asker {
            Asker::Turn(key, _) => {
                // Removed first, so its words do not move to the composer.
                self.cards
                    .retain(|card| card.asker != *asker || card.request != request);
                let Some(thread) = self.live.get(key).map(|live| live.thread_id.clone()) else {
                    return;
                };
                self.card_went(thread.clone(), cx);
                let recorder = self
                    .live
                    .get_mut(key)
                    .and_then(|live| live.recorder.as_mut());
                let Some(recorder) = recorder else {
                    cx.notify();
                    return;
                };
                let outcome = match &reply {
                    Some((answers, files)) => QuestionOutcome::Answered { answers, files },
                    None if ended_by_agent => QuestionOutcome::Completed,
                    None => QuestionOutcome::Dismissed,
                };
                let changes = recorder.close_question(request, outcome);
                self.show_changes(&thread, changes);
                self.reload_projects();
            }
        }
        cx.notify();
    }

    fn card(&self, asker: &Asker, request: &str) -> Option<Entity<QuestionCard>> {
        (self.cards.iter())
            .find(|card| card.asker == *asker && card.request == request)
            .map(|card| card.view.clone())
    }

    fn show_changes(&mut self, thread: &ThreadId, changes: Vec<perihelion_engine::ItemChange>) {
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
}
