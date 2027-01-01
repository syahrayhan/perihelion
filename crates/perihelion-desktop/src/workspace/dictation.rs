//! Dictation into the composer and the other text boxes, as in T3 Code: the
//! microphone runs from the user's press to their stop, and the words land at
//! the cursor of the box it was started from. Nothing is sent unless they press
//! Send.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::EntityId;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::spinner::Spinner;
use perihelion_engine::{
    Access, Capture, Destination, DraftAround, MAX_RECORDING_SAMPLES, SAMPLE_RATE, VoiceHost,
    pick_microphone, spaced, wav,
};

use super::*;
use crate::dictate_box::{self, TextBox};
use crate::review_comment::ReviewComment;
use crate::voice::{self, MICROPHONE_SETTINGS};

const POLL: Duration = Duration::from_millis(100);
/// By the clock too: a device that delivers nothing never fills the samples.
const LIMIT: Duration = Duration::from_secs((MAX_RECORDING_SAMPLES / SAMPLE_RATE as usize) as u64);
const SPEECH_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_SpeechRecognition";

#[derive(Default)]
pub(super) struct Dictation {
    /// At most one per chat and one in a box, and one microphone open at all.
    /// The one of the chat on screen has the composer's controls; the others
    /// finish their text for where they started.
    sessions: Vec<Session>,
    /// Counts sessions. Never reset, so no answer can reach another session.
    count: u64,
    /// The permission macOS refused: its settings address and what to say.
    denied: Option<(&'static str, &'static str)>,
}

struct Session {
    id: u64,
    thread: ThreadId,
    project: Option<ProjectId>,
    /// The chat whose own window it was started in; `None` in the main one.
    window: Option<ThreadId>,
    /// The box it was started from, when that is not the composer.
    into: Option<TextBox>,
    /// The box's send, pressed before the words were in, and the chat that
    /// was open then.
    then: Option<(Option<ThreadId>, dictate_box::Then)>,
    /// The chat and lines of a diff or file comment box whose chat was left.
    /// Set once: the words are for there, whatever is opened later.
    parked_box: Option<(ThreadId, Box<ReviewComment>)>,
    phase: Phase,
    /// When the shortcut that started it went down, while it is still down.
    pressed: Option<Instant>,
    /// How the user asked to send it, to do once the words are in, and the
    /// draft they saw then.
    send: Option<(SendAs, Box<drafts::ComposerDraft>)>,
    /// The words are only the start of what was said, so nothing sends them.
    partial: bool,
    /// The recording is attached as it is, not transcribed.
    raw: bool,
    /// The chat was left: back in it the cursor was reset, so the words go to
    /// the end of the draft.
    left: bool,
    /// Send was pressed before the user went elsewhere, or closed the window:
    /// not sent by itself.
    held: bool,
    /// Set when the session goes: the permission wait opens no microphone,
    /// and a transcription or clean-up still running is stopped.
    stop: Arc<AtomicBool>,
    _escape: Subscription,
}

impl Session {
    fn records(&self) -> bool {
        matches!(self.phase, Phase::Recording { .. })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// The kind of send that waits for the words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SendAs {
    /// Enter or the Send button.
    Submit,
    /// The send chord.
    Chord,
    /// The Steer button.
    Steer,
}

enum Phase {
    Starting,
    Recording {
        capture: Box<dyn Capture>,
        samples: Vec<i16>,
        since: Instant,
    },
    Transcribing,
    /// Holds the words as heard, which Skip inserts.
    Cleaning(String),
}

enum Opened {
    Recording(Box<dyn Capture>),
    Denied(&'static str, &'static str),
    Failed(String),
}

/// What a session ends with.
enum Heard {
    Words(String),
    Recording(Written),
}

/// A recording file, removed unless a draft takes it.
struct Written(Option<PathBuf>);

impl Drop for Written {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            perihelion_engine::remove_recording(&crate::attachment_preview::pasted_root(), path);
        }
    }
}

/// Writes a recording where pasted files are kept, so it can be attached.
fn write_recording(samples: &[i16]) -> std::io::Result<Written> {
    let dir = crate::attachment_preview::pasted_root().join(ItemId::generate().to_string());
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("recording.wav");
    let written = Written(Some(path.clone()));
    std::fs::write(path, wav(samples))?;
    Ok(written)
}

/// Asks for what `destination` needs and starts recording. Blocks. Nothing is
/// transcribed without one.
fn open(
    host: &dyn VoiceHost,
    destination: Option<Destination>,
    priority: &[perihelion_engine::Microphone],
    stop: &AtomicBool,
) -> Opened {
    match host.microphone_access() {
        Access::Granted => {}
        Access::Denied => {
            return Opened::Denied(MICROPHONE_SETTINGS, "Microphone access is off.");
        }
        Access::Unavailable(why) => return Opened::Failed(why),
    }
    if destination == Some(Destination::Mac) {
        match host.speech_access() {
            Access::Granted => {}
            Access::Denied => {
                return Opened::Denied(SPEECH_SETTINGS, "Speech recognition access is off.");
            }
            Access::Unavailable(why) => return Opened::Failed(why),
        }
    }
    let connected = if priority.is_empty() {
        Vec::new()
    } else {
        host.microphones()
    };
    // Discarded while macOS was asking: the microphone stays shut.
    if stop.load(Ordering::Relaxed) {
        return Opened::Failed("Discarded.".to_owned());
    }
    match host.open(pick_microphone(priority, &connected)) {
        Ok(capture) => Opened::Recording(capture),
        Err(error) => Opened::Failed(error),
    }
}

impl Workspace {
    fn session(&mut self, id: u64) -> Option<&mut Session> {
        self.dictation.sessions.iter_mut().find(|s| s.id == id)
    }

    fn take_session(&mut self, id: u64) -> Option<Session> {
        let at = self.dictation.sessions.iter().position(|s| s.id == id)?;
        Some(self.dictation.sessions.remove(at))
    }

    /// The composer session of the chat on screen.
    fn dictating(&self) -> Option<&Session> {
        self.dictating_in(None)
    }

    /// The session of a message box: the main window's, or a chat's own
    /// window's.
    fn dictating_in(&self, of: Option<&ThreadId>) -> Option<&Session> {
        self.dictation.sessions.iter().find(|s| {
            s.into.is_none()
                && match of {
                    Some(chat) => s.thread == *chat && self.popped(chat),
                    None => self.composer_holds(&s.thread),
                }
        })
    }

    /// The session of another box.
    fn boxed(&self) -> Option<&Session> {
        self.dictation.sessions.iter().find(|s| s.into.is_some())
    }

    /// Whether the box on screen is still the one the session is for: always,
    /// until its chat was left, and then only on that chat's same lines.
    fn at_its_box(&self, session: &Session, cx: &App) -> bool {
        session.parked_box.as_ref().is_none_or(|(thread, anchor)| {
            let comment_box = self.comment_box_of(anchor).read(cx);
            let open = comment_box.anchor.as_ref();
            let into = session.into.as_ref().map(TextBox::id);
            into == Some(comment_box.input.entity_id())
                && self.shows(thread)
                && open.is_some_and(|open| open.same_lines(anchor))
        })
    }

    /// Whether the session still has somewhere to show its controls.
    fn shown(&self, id: u64, cx: &App) -> bool {
        match self.dictation.sessions.iter().find(|s| s.id == id) {
            Some(
                session @ Session {
                    into: Some(into), ..
                },
            ) => into.live() && self.at_its_box(session, cx),
            Some(session) => {
                self.popped(&session.thread)
                    || self.panel == Panel::Chat && self.composer_holds(&session.thread)
            }
            None => false,
        }
    }

    /// Lets the other text boxes dictate, and keeps their controls current.
    pub(super) fn serve_box_dictation(&mut self, cx: &mut Context<Self>) {
        let workspace = cx.entity().downgrade();
        let state = cx.new(|_| None);
        let act = {
            let workspace = workspace.clone();
            move |into: TextBox, act: dictate_box::Act, window: &mut Window, cx: &mut App| {
                let _ = workspace.update(cx, |this, cx| this.box_dictation(into, act, window, cx));
            }
        };
        let send = {
            let workspace = workspace.clone();
            move |of: EntityId, then: dictate_box::Then, cx: &mut App| {
                let workspace = workspace.clone();
                // The caller may be in the middle of an update.
                cx.defer(move |cx| {
                    let _ = workspace.update(cx, |this, cx| this.box_takes_send(of, then, cx));
                });
            }
        };
        let close = {
            let workspace = workspace.clone();
            move |of: EntityId, cx: &mut App| {
                let workspace = workspace.clone();
                cx.defer(move |cx| {
                    let _ = workspace.update(cx, |this, cx| this.box_closed(of, cx));
                });
            }
        };
        let on = move |cx: &App| {
            workspace.upgrade().is_some_and(|this| {
                this.read(cx).settings.voice.destination != Some(Destination::Off)
            })
        };
        cx.set_global(dictate_box::Host {
            state,
            act: std::rc::Rc::new(act),
            send: std::rc::Rc::new(send),
            close: std::rc::Rc::new(close),
            on: std::rc::Rc::new(on),
            boxes: Vec::new(),
        });
        cx.observe_self(|this, cx| this.publish_box_dictation(cx))
            .detach();
        // Which lines a box is on decides whether it shows a parked session.
        for comment_box in [&self.diff_box, &self.file_box] {
            cx.observe(comment_box, |this, _, cx| this.publish_box_dictation(cx))
                .detach();
        }
    }

    fn publish_box_dictation(&mut self, cx: &mut Context<Self>) {
        let here = self.boxed().filter(|s| self.at_its_box(s, cx));
        let now = here.and_then(|session| {
            let state = match &session.phase {
                Phase::Starting => dictate_box::State::Starting,
                Phase::Recording { samples, .. } => {
                    dictate_box::State::Recording(samples.len() / SAMPLE_RATE as usize)
                }
                Phase::Transcribing => dictate_box::State::Working("Transcribing…"),
                Phase::Cleaning(_) => dictate_box::State::Cleaning,
            };
            Some((session.into.as_ref()?.id(), state))
        });
        let Some(state) = cx
            .try_global::<dictate_box::Host>()
            .map(|h| h.state.clone())
        else {
            return;
        };
        state.update(cx, |state, cx| {
            if *state != now {
                *state = now;
                cx.notify();
            }
        });
    }

    fn box_dictation(
        &mut self,
        into: TextBox,
        act: dictate_box::Act,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use dictate_box::Act;
        match act {
            Act::Toggle => self.dictate_into(into, false, window, cx),
            Act::Discard => {
                if let Some(id) = self.boxed().map(|s| s.id) {
                    self.take_session(id);
                    cx.notify();
                }
            }
            Act::Skip => {
                if let Some(session) = self.boxed() {
                    self.skip_cleanup(session.id, cx);
                }
            }
        }
    }

    /// Drops what is being said into a box that was closed. Once its chat was
    /// left, only closing it on the same lines of that chat does.
    fn box_closed(&mut self, of: EntityId, cx: &mut Context<Self>) {
        let mine = |s: &&Session| s.into.as_ref().is_some_and(|b| b.id() == of);
        let Some(session) = self.boxed().filter(mine) else {
            return;
        };
        let ends = session.parked_box.as_ref().is_none_or(|(thread, anchor)| {
            let comment_box = self.comment_box_of(anchor);
            let closed = comment_box.read(cx).cancelled.as_ref();
            self.shows(thread) && closed.is_some_and(|closed| closed.same_lines(anchor))
        });
        if ends {
            let id = session.id;
            self.take_session(id);
            cx.notify();
        }
    }

    fn box_takes_send(&mut self, of: EntityId, then: dictate_box::Then, cx: &mut Context<Self>) {
        let Some((id, home)) = self
            .boxed()
            .filter(|s| s.into.as_ref().is_some_and(|b| b.id() == of))
            .map(|s| (s.id, s.window.clone()))
        else {
            return;
        };
        let chat = self.box_chat(home.as_ref()).map(|(chat, ..)| chat);
        if let Some(session) = self.session(id) {
            session.then = Some((chat, then));
        }
        self.finish_dictation(id, cx);
    }

    /// The microphone of a box, and the shortcut while the box has the keyboard.
    fn dictate_into(
        &mut self,
        into: TextBox,
        by_key: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = self.boxed()
            && session.into.as_ref().is_some_and(|b| b.id() == into.id())
            && self.at_its_box(session, cx)
        {
            if by_key && session.pressed.is_some() {
                return;
            }
            let id = session.id;
            match session.phase {
                Phase::Starting => {
                    self.take_session(id);
                    cx.notify();
                }
                Phase::Recording { .. } => self.finish_dictation(id, cx),
                Phase::Transcribing | Phase::Cleaning(_) => {}
            }
            return;
        }
        if self.boxed().is_some() || self.microphone_open() {
            let pressed_in = self.window_chat(window);
            self.say_dictation_busy(pressed_in.as_ref(), cx);
            return;
        }
        match self.settings.voice.destination {
            None => self.open_voice_settings(window, cx),
            Some(Destination::Off) => {}
            destination => self.start_dictation(None, destination, by_key, Some(into), window, cx),
        }
    }

    fn microphone_open(&self) -> bool {
        self.dictation
            .sessions
            .iter()
            .any(|s| matches!(s.phase, Phase::Starting | Phase::Recording { .. }))
    }

    /// Says in the window of `of`, else the main one, that a press does nothing.
    fn say_dictation_busy(&mut self, of: Option<&ThreadId>, cx: &mut Context<Self>) {
        let busy = "Finish or discard the dictation first.";
        match of {
            Some(chat) => self.refuse_popped(chat, busy, cx),
            None => self.notice = Some(busy.into()),
        }
        cx.notify();
    }

    /// Whether Send would end a recording.
    pub(super) fn recording(&self) -> bool {
        self.dictating()
            .is_some_and(|s| matches!(s.phase, Phase::Recording { .. }))
    }

    /// The microphone button and `mod+shift+d`: starts, or stops and writes.
    pub(super) fn toggle_dictation(
        &mut self,
        by_key: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_dictation_in(None, by_key, window, cx);
    }

    pub(super) fn toggle_dictation_in(
        &mut self,
        of: Option<&ThreadId>,
        by_key: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if by_key && let Some(into) = dictate_box::focused(window, cx) {
            return self.dictate_into(into, true, window, cx);
        }
        if self.dictating_in(of).is_none() && self.microphone_open() {
            self.say_dictation_busy(of, cx);
            return;
        }
        if let Some(session) = self.dictating_in(of) {
            // A held key repeats; only a press after it came up counts.
            // shortcut: macOS reports no key-up while Cmd stays down, so a
            // second tap without lifting Cmd is ignored.
            if by_key && session.pressed.is_some() {
                return;
            }
            let id = session.id;
            match session.phase {
                Phase::Starting => self.cancel_session(id, cx),
                Phase::Recording { .. } => self.finish_dictation(id, cx),
                Phase::Transcribing | Phase::Cleaning(_) => {}
            }
            return;
        }
        match self.settings.voice.destination {
            _ if self.records_raw(of) => self.start_dictation(of, None, by_key, None, window, cx),
            None => self.open_voice_settings(window, cx),
            Some(Destination::Off) => {}
            destination => self.start_dictation(of, destination, by_key, None, window, cx),
        }
    }

    /// Whether a press records audio for the chat's running agent.
    // shortcut: only a connected agent says it takes audio, so a new chat's
    // first recording is dictated.
    fn records_raw(&self, of: Option<&ThreadId>) -> bool {
        let Some((chat, ..)) = self.box_chat(of) else {
            return false;
        };
        self.settings.voice.raw_audio
            && self
                .live
                .values()
                .any(|live| live.thread_id == chat && live.connection.supports_audio())
    }

    fn open_voice_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Settings are in the main window.
        if self.window_chat(window).is_some() {
            return self.in_main(cx, |this, window, cx| {
                window.activate_window();
                this.open_voice_settings(window, cx);
            });
        }
        if self.panel != Panel::Settings {
            self.open_settings(window, cx);
        }
        if let Some((view, _)) = &self.settings_view {
            view.update(cx, |view, cx| view.show_voice(window, cx));
        }
    }

    fn start_dictation(
        &mut self,
        of: Option<&ThreadId>,
        destination: Option<Destination>,
        by_key: bool,
        into: Option<TextBox>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let home = match &into {
            Some(_) => self.window_chat(window),
            None => of.cloned(),
        };
        let (thread, project, input) = match &into {
            // Its own id, so nothing done to a chat's draft touches it.
            Some(_) => {
                let chat = self.box_chat(home.as_ref());
                let project = chat.map(|(_, project, _)| project);
                (ThreadId::generate(), project, None)
            }
            None => {
                if of.is_none() && self.panel != Panel::Chat {
                    return;
                }
                let (Some((thread, project, _)), Some(input)) =
                    (self.box_chat(of), self.input_of(of))
                else {
                    return;
                };
                (thread, Some(project), Some(input))
            }
        };
        // The microphone would hear it.
        self.stop_reading(cx);
        self.dictation.denied = None;
        self.dictation.count += 1;
        let id = self.dictation.count;
        let workspace = cx.entity().downgrade();
        let own = window.window_handle();
        let escape = cx.intercept_keystrokes(move |event, window, app| {
            if window.window_handle() == own && event.keystroke.key == "escape" {
                let _ = workspace.update(app, |this, cx| {
                    if this.shown(id, cx) {
                        cx.stop_propagation();
                        this.cancel_session(id, cx);
                    }
                });
            }
        });
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        self.dictation.sessions.push(Session {
            id,
            thread,
            project,
            window: home,
            into,
            then: None,
            parked_box: None,
            phase: Phase::Starting,
            pressed: by_key.then(Instant::now),
            send: None,
            partial: false,
            raw: destination.is_none(),
            left: false,
            held: false,
            stop,
            _escape: escape,
        });
        if let Some(input) = input {
            input.update(cx, |input, cx| input.focus(window, cx));
        }
        let host = voice::devices(cx);
        let priority = self.settings.voice.microphones.clone();
        cx.spawn(async move |this, cx| {
            let opened = cx
                .background_spawn(
                    async move { open(host.as_ref(), destination, &priority, &stopped) },
                )
                .await;
            let started = this.update(cx, |this, cx| this.dictation_opened(id, opened, cx));
            if !matches!(started, Ok(true)) {
                return;
            }
            loop {
                cx.background_executor().timer(POLL).await;
                let more = this.update(cx, |this, cx| this.poll_dictation(id, cx));
                if !matches!(more, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
        cx.notify();
    }

    /// Whether recording began. A capture nobody waits for is dropped, which
    /// releases the microphone.
    fn dictation_opened(&mut self, id: u64, opened: Opened, cx: &mut Context<Self>) -> bool {
        let since = cx.background_executor().now();
        let shown = self.shown(id, cx);
        let Some(session) = self.session(id) else {
            return false;
        };
        cx.notify();
        match opened {
            // Answered after the user went to Settings: not kept.
            Opened::Recording(_) if !shown => {}
            Opened::Recording(capture) => {
                session.phase = Phase::Recording {
                    capture,
                    samples: Vec::new(),
                    since,
                };
                return true;
            }
            Opened::Denied(address, message) => self.dictation.denied = Some((address, message)),
            Opened::Failed(error) => self.fail("Couldn't record", error),
        }
        self.take_session(id);
        false
    }

    /// Takes what was heard; `false` once there is nothing left to poll.
    fn poll_dictation(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        let now = cx.background_executor().now();
        let shown = self.shown(id, cx);
        let Some(session) = self.session(id) else {
            return false;
        };
        let Phase::Recording {
            capture,
            samples,
            since,
        } = &mut session.phase
        else {
            return false;
        };
        let failed = capture.read(samples).err();
        let full = samples.len() >= MAX_RECORDING_SAMPLES || now - *since >= LIMIT;
        cx.notify();
        // Leaving the chat releases the microphone; what was said is kept.
        if let Some(error) = &failed {
            self.fail("Recording stopped", error.clone());
        }
        if failed.is_some() || full || !shown {
            self.finish_dictation(id, cx);
            return false;
        }
        true
    }

    /// The chat on screen is going: its microphone is released at once, and
    /// what was said still reaches its draft.
    pub(super) fn leave_dictation(&mut self, cx: &mut Context<Self>) {
        self.dictation.denied = None;
        // A box's microphone closes too: its controls may be out of sight. One
        // of a chat's own window stays, as that window does.
        if let Some((id, starting)) = self
            .boxed()
            .filter(|s| s.window.is_none())
            .map(|s| (s.id, matches!(s.phase, Phase::Starting)))
        {
            if starting {
                self.take_session(id);
            } else {
                if let Some(open) = self.open.as_ref().map(|open| open.thread.id.clone()) {
                    let boxes = [self.diff_box.clone(), self.file_box.clone()];
                    self.park_comment_box(id, open, boxes, cx);
                }
                self.finish_dictation(id, cx);
            }
        }
        let Some((id, starting)) = self
            .dictating()
            .map(|s| (s.id, matches!(s.phase, Phase::Starting)))
        else {
            return;
        };
        if starting {
            // Nothing was said yet.
            self.take_session(id);
            return;
        }
        if let Some(session) = self.session(id) {
            session.left = true;
            session.held = session.send.is_some();
        }
        self.finish_dictation(id, cx);
    }

    /// The window of `chat`, whose panel had `boxes`, is closing: what was
    /// started in it ends now, and no later than that.
    pub(super) fn end_window_dictation(
        &mut self,
        chat: &ThreadId,
        boxes: Option<[Entity<CommentBox>; 2]>,
        cx: &mut Context<Self>,
    ) {
        let mine: Vec<_> = (self.dictation.sessions.iter())
            .filter(|s| s.window.as_ref() == Some(chat))
            .map(|s| (s.id, matches!(s.phase, Phase::Starting)))
            .collect();
        for (id, starting) in mine {
            if starting {
                self.take_session(id);
                continue;
            }
            if let Some(boxes) = boxes.clone() {
                self.park_comment_box(id, chat.clone(), boxes, cx);
            }
            if let Some(session) = self.session(id) {
                session.window = None;
                session.left = true;
                session.held = session.send.is_some() || session.then.is_some();
            }
            self.finish_dictation(id, cx);
        }
        cx.notify();
    }

    /// Diff and file comment boxes go with their chat or window, so what is
    /// being said into one of `boxes` is noted as `chat`'s before it does.
    fn park_comment_box(
        &mut self,
        id: u64,
        chat: ThreadId,
        boxes: [Entity<CommentBox>; 2],
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session(id).filter(|s| s.parked_box.is_none()) else {
            return;
        };
        let into = session.into.as_ref().map(TextBox::id);
        let anchor = boxes.iter().find_map(|comment_box| {
            let comment_box = comment_box.read(cx);
            let mine = Some(comment_box.input.entity_id()) == into;
            comment_box.anchor.clone().filter(|_| mine)
        });
        if let Some(mut anchor) = anchor {
            // What is typed stays with the chat's draft.
            anchor.text.clear();
            session.parked_box = Some((chat, Box::new(anchor)));
        }
    }

    /// The lines that words are still coming for, in the chats of `chats`.
    pub(super) fn parked_boxes_mut(
        &mut self,
        chats: &HashSet<ThreadId>,
    ) -> impl Iterator<Item = &mut ReviewComment> {
        let parked = self.dictation.sessions.iter_mut();
        parked
            .filter_map(|session| session.parked_box.as_mut())
            .filter(|(thread, _)| chats.contains(thread))
            .map(|(_, anchor)| &mut **anchor)
    }

    fn comment_box_of(&self, anchor: &ReviewComment) -> Entity<CommentBox> {
        match anchor.side {
            Some(_) => self.diff_box.clone(),
            None => self.file_box.clone(),
        }
    }

    /// Writes the words of a comment box whose chat was left into that chat's
    /// draft, on their lines. A box that is on other lines by now is left
    /// alone, and the words become a comment on the message, as the older of two
    /// boxes does when drafts meet.
    fn place_in_comment_box(
        &mut self,
        thread: &ThreadId,
        mut anchor: ReviewComment,
        words: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        words.clone_into(&mut anchor.text);
        if self.composer_holds(thread) {
            let comment_box = self.comment_box_of(&anchor);
            let open = comment_box.read(cx);
            // The words of a window's box that went, for lines open here.
            if (open.anchor.as_ref()).is_some_and(|open| open.same_lines(&anchor)) {
                let input = open.input.clone();
                TextBox::from(&input).insert(words, window, cx);
                return;
            }
            if open.anchor.is_none() {
                comment_box.update(cx, |b, cx| b.set_draft(Some(anchor), window, cx));
            } else {
                self.review_comments.update(cx, |list, cx| {
                    list.push(anchor);
                    cx.notify();
                });
            }
            return;
        }
        let draft = self.parked_draft(thread);
        if let Some(held) = draft.boxes.iter_mut().find(|b| b.same_lines(&anchor)) {
            let words = spaced(&held.text, words, "");
            held.text.push_str(&words);
        } else if draft
            .boxes
            .iter()
            .any(|b| b.side.is_some() == anchor.side.is_some())
        {
            draft.comments.push(anchor);
        } else {
            draft.boxes.push(anchor);
        }
        let draft = draft.clone();
        self.persist_composer_draft(thread, &draft);
    }

    /// Stops the microphone and turns what it heard into text.
    fn finish_dictation(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(session) = self.session(id) else {
            return;
        };
        let Phase::Recording {
            capture, samples, ..
        } = &mut session.phase
        else {
            return;
        };
        let _ = capture.read(samples);
        let mut samples = std::mem::take(samples);
        samples.truncate(MAX_RECORDING_SAMPLES);
        // Dropping the capture here releases the microphone.
        session.phase = Phase::Transcribing;
        let (project, raw) = (session.project.clone(), session.raw);
        let stop = session.stop.clone();
        cx.notify();
        if samples.is_empty() {
            self.take_session(id);
            self.notice = Some("No speech heard.".into());
            return;
        }
        if raw {
            return self.attach_recording(id, samples, cx);
        }
        let engine = self.engine.clone();
        let host = voice::devices(cx);
        cx.spawn(async move |this, cx| {
            let heard = cx
                .background_spawn(async move {
                    perihelion_git::cancellable(stop, || {
                        let project = project.as_ref().map(|p| p.0.as_str());
                        engine.transcribe(host.as_ref(), &samples, project)
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.session(id).is_none() {
                    return;
                }
                cx.notify();
                match heard {
                    Ok((text, early)) => {
                        if let Some(why) = &early {
                            this.fail_and_keep("Speech recognition stopped early", why.clone());
                            if let Some(session) = this.session(id) {
                                session.partial = true;
                            }
                        }
                        if !text.is_empty() {
                            return this.clean_up_dictation(id, text, cx);
                        }
                        this.take_session(id);
                        if early.is_none() {
                            this.notice = Some("No speech heard.".into());
                        }
                    }
                    Err(error) => {
                        this.take_session(id);
                        this.fail_and_keep("Couldn't transcribe the recording", error);
                    }
                }
            });
        })
        .detach();
    }

    fn attach_recording(&mut self, id: u64, samples: Vec<i16>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let written = cx
                .background_spawn(async move { write_recording(&samples) })
                .await;
            // Discarded meanwhile, or the workspace is gone: `written` removes
            // its file as it drops.
            let _ = this.update(cx, |this, cx| {
                if this.session(id).is_none() {
                    return;
                }
                match written {
                    Ok(written) => this.deliver_dictation(id, Heard::Recording(written), cx),
                    Err(error) => {
                        this.take_session(id);
                        this.fail_and_keep("Couldn't attach the recording", error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Ends the session and puts what it heard into the draft of its chat.
    fn deliver_dictation(&mut self, id: u64, heard: Heard, cx: &mut Context<Self>) {
        let (window, owner) = (self.window_handle, cx.entity());
        // Writing into the composer takes the window.
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| {
                owner.update(cx, |this, cx| {
                    // Taken only now, so a draft that moved meanwhile is followed.
                    if let Some(session) = this.take_session(id) {
                        this.place_dictation(session, heard, window, cx);
                    }
                })
            });
        });
        cx.notify();
    }

    fn place_dictation(
        &mut self,
        mut session: Session,
        heard: Heard,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.notify();
        if let Some(into) = &session.into {
            if let Heard::Words(text) = &heard {
                let chat = self.box_chat(session.window.as_ref());
                let chat = chat.map(|(chat, ..)| chat);
                let pressed = session.then.take().filter(|_| !session.partial);
                let held = session.held;
                let stands = |of: &Option<ThreadId>| !held && *of == chat;
                if pressed.as_ref().is_some_and(|(of, _)| !stands(of)) {
                    self.notice = Some(dictate_box::NOT_SENT.into());
                }
                let then = pressed.filter(|(of, _)| stands(of)).map(|(_, then)| then);
                // A box still open on its lines takes its words as usual.
                let here = self.at_its_box(&session, cx);
                let placed = match session.parked_box.take().filter(|_| !here) {
                    Some((thread, _))
                        if !matches!(self.engine.store().get_thread(&thread), Ok(Some(_))) =>
                    {
                        return self.say_chat_gone(&heard);
                    }
                    Some((thread, anchor)) => {
                        self.place_in_comment_box(&thread, *anchor, text, window, cx);
                        true
                    }
                    None => into.insert(text, window, cx),
                };
                if !placed {
                    let text: String = text.chars().take(80).collect();
                    self.notice = Some(format!("“{text}…” was for a box that is closed.").into());
                } else if let Some(then) = then {
                    window.defer(cx, then);
                }
            }
            return;
        }
        let thread = &session.thread;
        let Ok(Some(chat)) = self.engine.store().get_thread(thread) else {
            return self.say_chat_gone(&heard);
        };
        let on_screen = self.composer_holds(thread);
        let changed = on_screen
            && session
                .send
                .as_ref()
                .is_some_and(|(_, draft)| **draft != self.draft_to_send(cx));
        match heard {
            // The draft was reloaded since, so its cursor means nothing.
            Heard::Words(text) if on_screen && session.left => {
                let mut draft = self.composer.read(cx).value().to_string();
                draft.push_str(&spaced(&draft, &text, ""));
                self.write_draft_text(draft, window, cx);
            }
            Heard::Words(text) if on_screen => {
                let around = self.draft_around(thread, cx);
                let text = spaced(&around.before, &text, &around.after);
                self.composer
                    .update(cx, |input, cx| input.replace(text, window, cx));
            }
            Heard::Words(text) => {
                let draft = self.parked_draft(thread);
                let text = spaced(&draft.text, &text, "");
                draft.text.push_str(&text);
                let draft = draft.clone();
                self.persist_composer_draft(thread, &draft);
            }
            Heard::Recording(mut written) => {
                let (Some(path), Some(workdir)) = (written.0.clone(), self.draft_workdir(thread))
                else {
                    self.keep_line(super::toasts::Kind::Error, "Couldn't attach the recording.");
                    return;
                };
                if !on_screen {
                    self.parked_draft(thread);
                }
                let label = attachment_label(&path, &workdir);
                self.attach_to_draft(thread, &[path], &workdir, true, cx);
                // Refused ones say why and go.
                if self.holds_file(thread, &label) {
                    written.0 = None;
                }
            }
        }
        let Some((how, _)) = session.send else {
            return;
        };
        if !on_screen || session.held || self.panel != Panel::Chat {
            self.notice = Some(format!("Not sent: your message waits in “{}”.", chat.title).into());
        } else if changed {
            self.notice = Some("Not sent: the message changed meanwhile. Check it first.".into());
        } else if session.partial {
            self.notice =
                Some("Not sent: speech recognition stopped early. Check the words first.".into());
        } else if self.declinable(&session.thread).is_some() && !self.composer_holds_command(cx) {
            // The approval may have come after the user sent, so this is no
            // answer to it: the words wait for the turn.
            self.send(window, cx);
        } else {
            match how {
                SendAs::Chord => self.send_chord(window, cx),
                // A turn that ended meanwhile leaves nothing to stop.
                SendAs::Steer if self.turn_running() && !self.composer_holds_command(cx) => {
                    self.steer(window, cx)
                }
                SendAs::Submit | SendAs::Steer => self.submit(window, cx),
            }
        }
    }

    fn say_chat_gone(&mut self, heard: &Heard) {
        let what = match heard {
            Heard::Words(text) => format!("“{}…”", text.chars().take(80).collect::<String>()),
            Heard::Recording(_) => "A recording".to_owned(),
        };
        self.notice = Some(format!("{what} was for a chat that is gone.").into());
    }

    /// The draft of `from` moved to `to`: what is still being heard goes too.
    pub(super) fn move_dictation(&mut self, from: &ThreadId, to: &ThreadId) {
        let Ok(Some(chat)) = self.engine.store().get_thread(to) else {
            return;
        };
        for session in &mut self.dictation.sessions {
            if session.thread == *from {
                session.thread = to.clone();
                session.project = Some(chat.project_id.clone());
            }
            if let Some((thread, _)) = &mut session.parked_box
                && thread == from
            {
                *thread = to.clone();
            }
        }
    }

    fn holds_file(&self, thread: &ThreadId, file: &str) -> bool {
        let files = if self.composer_holds(thread) {
            Some(&self.attached_files)
        } else {
            self.drafts.get(thread).map(|draft| &draft.files)
        };
        files.is_some_and(|files| files.iter().any(|f| f == file))
    }

    /// Whether any draft, on screen, parked or queued, still names `path`.
    fn names_recording(&self, path: &Path) -> bool {
        let named = |thread: Option<&ThreadId>, files: &[String]| {
            let workdir = thread.and_then(|id| self.draft_workdir(id));
            files.iter().any(|file| {
                let full = workdir
                    .as_ref()
                    .map_or_else(|| file.into(), |dir| dir.join(file));
                full == path
            })
        };
        let open = self.open.as_ref().map(|o| &o.thread.id);
        named(open, &self.attached_files)
            || self.drafts.iter().any(|(id, d)| named(Some(id), &d.files))
            || self
                .spare_drafts
                .iter()
                .any(|(id, ds)| ds.iter().any(|d| named(Some(id), &d.files)))
            || self.queue.drafts().any(|(id, d)| named(Some(id), &d.files))
    }

    /// Removes the recordings among `files`, of the draft of `thread`, that no
    /// draft names any more.
    pub(super) fn drop_recordings(&self, thread: &ThreadId, files: &[String]) {
        let Some(workdir) = self.draft_workdir(thread) else {
            return;
        };
        for file in files {
            let path = workdir.join(file);
            if !self.names_recording(&path) {
                perihelion_engine::remove_recording(
                    &crate::attachment_preview::pasted_root(),
                    &path,
                );
            }
        }
    }

    /// Where the words will land, which clean-up reads.
    fn draft_around(&self, thread: &ThreadId, cx: &App) -> DraftAround {
        if !self.composer_holds(thread) {
            let before = self.drafts.get(thread).map(|draft| draft.text.clone());
            return DraftAround {
                before: before.unwrap_or_default(),
                selected: String::new(),
                after: String::new(),
            };
        }
        let composer = self.composer.read(cx);
        let value = composer.value();
        let range = composer.selected_range();
        DraftAround {
            before: value.get(..range.start).unwrap_or_default().to_owned(),
            selected: value.get(range.clone()).unwrap_or_default().to_owned(),
            after: value.get(range.end..).unwrap_or_default().to_owned(),
        }
    }

    /// What clean-up reads around the words of a box: nothing once the box on
    /// screen holds something else, which may be another chat's.
    fn box_around(&self, id: u64, cx: &App) -> DraftAround {
        let session = self.dictation.sessions.iter().find(|s| s.id == id);
        let (before, selected, after) = session
            .filter(|s| self.at_its_box(s, cx))
            .and_then(|s| s.into.as_ref()?.around(cx))
            .unwrap_or_default();
        DraftAround {
            before,
            selected,
            after,
        }
    }

    fn clean_up_dictation(&mut self, id: u64, text: String, cx: &mut Context<Self>) {
        if !self.settings.voice.cleanup {
            return self.deliver_dictation(id, Heard::Words(text), cx);
        }
        let Some((thread, into)) = self.session(id).map(|s| (s.thread.clone(), s.into.clone()))
        else {
            return;
        };
        let boxed = into.is_some();
        let draft = match into {
            Some(_) => self.box_around(id, cx),
            None => self.draft_around(&thread, cx),
        };
        let thread = (!boxed).then_some(thread);
        let Some(session) = self.session(id) else {
            return;
        };
        session.phase = Phase::Cleaning(text.clone());
        let (project, stop) = (session.project.clone(), session.stop.clone());
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let (cleaned, text) = cx
                .background_spawn(async move {
                    let cleaned = perihelion_git::cancellable(stop, || {
                        let project = project.as_ref().map(|p| p.0.as_str());
                        engine.clean_up_transcript(thread.as_ref(), project, &text, &draft)
                    });
                    (cleaned, text)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                // Skip or Escape already decided.
                if this.session(id).is_none() {
                    return;
                }
                let text = match cleaned {
                    Ok(cleaned) => cleaned.unwrap_or(text),
                    Err(error) => {
                        this.fail("Couldn't clean up the transcript", error);
                        text
                    }
                };
                this.deliver_dictation(id, Heard::Words(text), cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn skip_cleanup(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(Session {
            phase: Phase::Cleaning(text),
            ..
        }) = self.session(id)
        {
            let text = text.clone();
            self.deliver_dictation(id, Heard::Words(text), cx);
        }
    }

    fn draft_to_send(&self, cx: &App) -> drafts::ComposerDraft {
        let mut draft = self.current_draft(cx);
        // A comment still being typed stays in its box.
        draft.boxes.clear();
        draft
    }

    /// Whether words are still coming for the chat.
    pub(super) fn dictates_in(&self, thread: &ThreadId) -> bool {
        self.dictation.sessions.iter().any(|s| {
            let parked = s.parked_box.as_ref();
            s.thread == *thread || parked.is_some_and(|(of, _)| of == thread)
        })
    }

    /// The draft of `thread` was discarded: what is still being said goes too.
    /// A comment box on screen stays, and so does what is said into it.
    pub(super) fn discard_dictation(&mut self, thread: &ThreadId) {
        let on_screen = self.composer_holds(thread);
        self.dictation.sessions.retain(|s| {
            let parked = s.parked_box.as_ref();
            s.thread != *thread && (on_screen || parked.is_none_or(|(of, _)| of != thread))
        });
    }

    /// Discards the recording or the pending text of a session, and releases
    /// the microphone.
    fn cancel_session(&mut self, id: u64, cx: &mut Context<Self>) {
        self.take_session(id);
        cx.notify();
    }

    /// The app is quitting. `true` when a request has to be stopped first.
    // shortcut: gpui waits at most 100 ms on quit; a `curl` that takes longer
    // to die leaves its audio file for the sweep at the next start.
    pub(super) fn end_all_dictation(&mut self) -> bool {
        let busy = self
            .dictation
            .sessions
            .iter()
            .any(|s| matches!(s.phase, Phase::Transcribing | Phase::Cleaning(_)));
        self.dictation.sessions.clear();
        busy
    }

    /// A send while dictating waits for the words: ends the recording, or
    /// marks what is being worked on. `true` when the caller must not send.
    pub(super) fn is_dictating(&self) -> bool {
        self.dictating().is_some()
    }

    pub(super) fn dictation_takes_send(&mut self, how: SendAs, cx: &mut Context<Self>) -> bool {
        let Some(id) = self.dictating().map(|s| s.id) else {
            return false;
        };
        let draft = Box::new(self.draft_to_send(cx));
        let Some(session) = self.session(id) else {
            return false;
        };
        if matches!(session.phase, Phase::Starting) {
            return false;
        }
        session.send = Some((how, draft));
        // The user is here and asks.
        session.held = false;
        self.finish_dictation(id, cx);
        true
    }

    /// Whether a prompt of Perihelion's own has to wait: sent now it would go out
    /// with what is being dictated, which is for the user's message. Says so.
    pub(super) fn dictation_refuses_prompt(&mut self, cx: &mut Context<Self>) -> bool {
        let busy = self
            .dictating()
            .is_some_and(|session| !matches!(session.phase, Phase::Starting));
        if busy {
            self.notice = Some("Finish or discard the dictation first.".into());
            cx.notify();
        }
        busy
    }

    /// Whether the draft is only waiting for the words to go out.
    pub(super) fn dictation_sends(&self) -> bool {
        self.dictating()
            .is_some_and(|session| session.send.is_some() && !session.held)
    }

    /// The shortcut's keys came up in the own window of `of`, else the main one.
    pub(super) fn dictation_key_released(&mut self, of: Option<&ThreadId>, cx: &mut Context<Self>) {
        let mode = self.settings.voice.shortcut;
        let held = |s: &&Session| s.pressed.is_some() && s.window.as_ref() == of;
        let composer = self.dictating_in(of).filter(held).map(|s| s.id);
        let Some(id) = composer.or_else(|| self.boxed().filter(held).map(|s| s.id)) else {
            return;
        };
        let Some(session) = self.session(id) else {
            return;
        };
        let Some(pressed) = session.pressed.take() else {
            return;
        };
        if mode.release_stops(pressed.elapsed()) {
            match session.phase {
                Phase::Starting => {
                    self.take_session(id);
                    cx.notify();
                }
                _ => self.finish_dictation(id, cx),
            }
        }
    }

    /// What says that `session` is recording, with its Stop, added to `row`.
    fn stop_recording<E: gpui_kit::ParentElement>(
        &self,
        row: E,
        button: &'static str,
        session: &Session,
        cx: &mut Context<Self>,
    ) -> E {
        let id = session.id;
        row.child(div().size(px(8.)).rounded_full().bg(cx.theme().danger))
            .child(
                div()
                    .text_xs()
                    .text_color(theme::palette(cx).text_secondary)
                    .child(match session.into {
                        Some(_) => "Recording for a comment",
                        None => "Recording for the message",
                    }),
            )
            .child(
                Button::new(button)
                    .danger()
                    .small()
                    .icon(IconName::Square)
                    .label("Stop")
                    .accessibility_label("Stop recording")
                    .on_click(cx.listener(move |this, _, _, cx| this.finish_dictation(id, cx))),
            )
    }

    /// A recording while the composer, which has its Stop, is off screen or
    /// covered: a pill at the top of the window, as T3 Code shows one.
    pub(super) fn render_recording_away(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let chat = self.open.as_ref().map(|open| &open.thread.id);
        let composer = self.panel == Panel::Chat
            && !chat.is_some_and(|id| self.popped(id) || self.question_card_of(id).is_some())
            && !self.right_panel_maximized();
        let mut sessions = [self.boxed(), self.dictating()].into_iter().flatten();
        let session = sessions.find(|s| s.records()).filter(|_| !composer)?;
        Some(self.recording_pill(session, cx))
    }

    /// The same in the own window of `chat`, for what is said into that window.
    pub(super) fn render_popped_recording_away(
        &self,
        chat: &ThreadId,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let boxed = (self.boxed()).filter(|session| session.window.as_ref() == Some(chat));
        let mut sessions = [boxed, self.dictating_in(Some(chat))].into_iter().flatten();
        let shown = self.popped_box_shown(chat, window);
        let session = sessions.find(|s| s.records()).filter(|_| !shown)?;
        Some(self.recording_pill(session, cx))
    }

    fn recording_pill(&self, session: &Session, cx: &mut Context<Self>) -> AnyElement {
        let pill = h_flex()
            .id("recording-away")
            .test_support()
            .occlude()
            .gap_2()
            .items_center()
            .px_3()
            .py_1()
            .rounded_full()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .shadow_lg();
        h_flex()
            .absolute()
            .top_3()
            .left_0()
            .right_0()
            .justify_center()
            .child(self.stop_recording(pill, "dictation-stop-away", session, cx))
            .into_any_element()
    }

    /// The controls beside Send.
    pub(super) fn render_dictation(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.render_dictation_of(None, cx)
    }

    pub(super) fn render_dictation_of(
        &self,
        of: Option<&ThreadId>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let off = self.settings.voice.destination == Some(Destination::Off);
        if off && !self.settings.voice.raw_audio {
            return None;
        }
        let row = h_flex()
            .id("dictation")
            .test_support()
            .gap_1()
            .items_center();
        let note = |text: String| {
            div()
                .text_xs()
                .text_color(theme::palette(cx).text_secondary)
                .child(text)
        };
        let session = self.dictating_in(of);
        let boxed = self.boxed().filter(|s| s.records());
        let id = session.map_or(0, |s| s.id);
        let discard = || {
            Button::new("dictation-discard")
                .ghost()
                .small()
                .icon(IconName::Close)
                .accessibility_label("Discard recording")
                .tooltip("Discard (Esc)")
                .on_click(cx.listener(move |this, _, _, cx| this.cancel_session(id, cx)))
        };
        let chat = of.cloned();
        let row = match session.map(|s| &s.phase) {
            // Another box is recording: it can be stopped from here too.
            None if let Some(boxed) = boxed => {
                self.stop_recording(row, "dictation-stop-box", boxed, cx)
            }
            None => row
                .when_some(self.dictation.denied, |row, (address, message)| {
                    row.child(note(message.to_owned())).child(
                        Button::new("dictation-system-settings")
                            .outline()
                            .small()
                            .label("Open System Settings")
                            .on_click(move |_, _, cx| cx.open_url(address)),
                    )
                })
                .child(
                    Button::new("dictate")
                        .ghost()
                        .small()
                        .icon(IconName::Mic)
                        .accessibility_label("Dictate")
                        .tooltip("Dictate into the message")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.toggle_dictation_in(chat.as_ref(), false, window, cx)
                        })),
                ),
            Some(Phase::Starting) => row.child(Spinner::new()).child(discard()),
            Some(Phase::Recording { samples, .. }) => {
                let seconds = samples.len() / SAMPLE_RATE as usize;
                row.child(div().size(px(8.)).rounded_full().bg(cx.theme().danger))
                    .child(note(format!(
                        "Recording {}:{:02}",
                        seconds / 60,
                        seconds % 60
                    )))
                    .child(discard())
                    .child(
                        Button::new("dictation-stop")
                            .danger()
                            .small()
                            .icon(IconName::Square)
                            .label("Stop")
                            .accessibility_label("Stop recording")
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.finish_dictation(id, cx)),
                            ),
                    )
            }
            Some(Phase::Transcribing) => row
                .child(Spinner::new())
                .child(note(if session.is_some_and(|s| s.raw) {
                    "Attaching…".to_owned()
                } else {
                    "Transcribing…".to_owned()
                }))
                .child(discard()),
            Some(Phase::Cleaning(_)) => row
                .child(Spinner::new())
                .child(note("Cleaning up…".to_owned()))
                .child(
                    Button::new("dictation-skip")
                        .ghost()
                        .small()
                        .label("Skip")
                        .tooltip("Insert the words as heard")
                        .on_click(cx.listener(move |this, _, _, cx| this.skip_cleanup(id, cx))),
                ),
        };
        Some(row.into_any_element())
    }
}

#[cfg(test)]
#[path = "dictation_tests.rs"]
mod tests;
