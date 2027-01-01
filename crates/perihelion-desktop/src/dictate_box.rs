//! Dictation into a text box other than the composer, as in T3 Code: citation,
//! diff and file comments, and the comment boxes of pull requests and issues.
//! The workspace owns the recording; a box only shows the controls and names
//! itself, and the words go to it wherever the focus moved meanwhile.

use std::rc::Rc;

use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _, WindowExt as _, h_flex,
};
use gpui_kit::{
    AnyElement, App, Context, Entity, EntityId, Global, IntoElement, ParentElement as _,
    RenderOnce, SharedString, Styled as _, WeakEntity, Window, div, px,
};
use perihelion_engine::spaced;

use crate::motion::Button;

/// A box that can be dictated into.
#[derive(Clone)]
pub(crate) enum TextBox {
    Line(WeakEntity<InputState>),
    Area(WeakEntity<TextareaState>),
}

impl From<&Entity<InputState>> for TextBox {
    fn from(state: &Entity<InputState>) -> Self {
        Self::Line(state.downgrade())
    }
}

impl From<&Entity<TextareaState>> for TextBox {
    fn from(state: &Entity<TextareaState>) -> Self {
        Self::Area(state.downgrade())
    }
}

impl TextBox {
    pub(crate) fn id(&self) -> EntityId {
        match self {
            Self::Line(state) => state.entity_id(),
            Self::Area(state) => state.entity_id(),
        }
    }

    /// Whether the box is still there.
    pub(crate) fn live(&self) -> bool {
        match self {
            Self::Line(state) => state.upgrade().is_some(),
            Self::Area(state) => state.upgrade().is_some(),
        }
    }

    /// The text before the cursor, the selection and what follows; `None` once
    /// the box is gone.
    pub(crate) fn around(&self, cx: &App) -> Option<(String, String, String)> {
        let (value, range) = match self {
            Self::Line(state) => {
                let state = state.upgrade()?;
                let state = state.read(cx);
                (state.value().to_string(), state.selected_range())
            }
            Self::Area(state) => {
                let state = state.upgrade()?;
                let state = state.read(cx);
                (state.value().to_string(), state.selected_range())
            }
        };
        Some((
            value.get(..range.start).unwrap_or_default().to_owned(),
            value.get(range.clone()).unwrap_or_default().to_owned(),
            value.get(range.end..).unwrap_or_default().to_owned(),
        ))
    }

    /// Puts `words` at the box's cursor. `false` when the box is gone.
    pub(crate) fn insert(&self, words: &str, window: &mut Window, cx: &mut App) -> bool {
        let Some((before, _, after)) = self.around(cx) else {
            return false;
        };
        let text = spaced(&before, words, &after);
        match self {
            Self::Line(state) => state.update(cx, |state, cx| state.replace(text, window, cx)),
            Self::Area(state) => state.update(cx, |state, cx| state.replace(text, window, cx)),
        }
        .is_ok()
    }
}

/// What a box's session is doing.
#[derive(Clone, PartialEq)]
pub(crate) enum State {
    Starting,
    Recording(usize),
    Working(&'static str),
    Cleaning,
}

/// What a box's controls ask of the workspace.
pub(crate) enum Act {
    /// Starts, or stops and writes.
    Toggle,
    Discard,
    /// Insert the words as heard.
    Skip,
}

/// What happens once the words are in, when the user pressed the box's send.
pub(crate) type Then = Box<dyn FnOnce(&mut Window, &mut App)>;

/// A press on a box's microphone.
type Press = Rc<dyn Fn(TextBox, Act, &mut Window, &mut App)>;
/// A box's send, run once its words are in.
type Send = Rc<dyn Fn(EntityId, Then, &mut App)>;
/// A box its user closed.
type Close = Rc<dyn Fn(EntityId, &mut App)>;

/// The workspace, as the boxes reach it.
pub(crate) struct Host {
    /// The box a session is on. Read while rendering, so the box repaints.
    pub(crate) state: Entity<Option<(EntityId, State)>>,
    pub(crate) act: Press,
    pub(crate) send: Send,
    pub(crate) close: Close,
    /// Whether dictation is on at all.
    pub(crate) on: Rc<dyn Fn(&App) -> bool>,
    /// The boxes drawn so far, for the shortcut.
    pub(crate) boxes: Vec<TextBox>,
}

impl Global for Host {}

/// The box that has the keyboard, for the dictation shortcut.
pub(crate) fn focused(window: &mut Window, cx: &mut App) -> Option<TextBox> {
    let input = window.focused_input(cx)?;
    let id = input
        .as_input()
        .map(Entity::entity_id)
        .or_else(|| input.as_textarea().map(Entity::entity_id))?;
    let boxes = &cx.try_global::<Host>()?.boxes;
    boxes.iter().find(|b| b.id() == id).cloned()
}

/// Whether words are still to come for the box: it records, or they are being
/// written. Nothing is said yet while the microphone opens.
pub(crate) fn pending(of: EntityId, cx: &App) -> bool {
    cx.try_global::<Host>().is_some_and(|host| {
        matches!(host.state.read(cx), Some((id, state)) if *id == of && *state != State::Starting)
    })
}

/// Whether a session is on the box, its microphone still opening included. What
/// holds the box then has to stay, or the words have nowhere to go.
pub(crate) fn on(of: EntityId, cx: &App) -> bool {
    cx.try_global::<Host>()
        .is_some_and(|host| matches!(host.state.read(cx), Some((id, _)) if *id == of))
}

/// The user closed the box, whose input the next comment uses again: what is
/// still being said into it goes too.
pub(crate) fn close(of: EntityId, cx: &mut App) {
    if let Some(close) = cx.try_global::<Host>().map(|host| host.close.clone()) {
        close(of, cx);
    }
}

/// Said when words arrive for something else than their Send was pressed on.
pub(crate) const NOT_SENT: &str = "Not posted: what you had on screen changed while your words were written. They stay in the box you spoke them into.";

/// Runs a box's send: now, or while words are still to come once they are in,
/// which also ends a recording. `target` is what the send acts on (the item, the
/// line, the audience): when it is another one by then, nothing is sent.
pub(crate) fn send<T: 'static, K: PartialEq + 'static>(
    of: EntityId,
    view: &mut T,
    cx: &mut Context<T>,
    target: impl Fn(&T, &App) -> K + 'static,
    send: impl FnOnce(&mut T, &mut Context<T>) + 'static,
) {
    let host = cx.try_global::<Host>().map(|host| host.send.clone());
    let (true, Some(host)) = (pending(of, cx), host) else {
        return send(view, cx);
    };
    let pressed = target(view, cx);
    let view = cx.entity().downgrade();
    let then = move |window: &mut Window, cx: &mut App| {
        let sent = view.update(cx, |view, cx| {
            let same = target(view, cx) == pressed;
            if same {
                send(view, cx);
            }
            same
        });
        if matches!(sent, Ok(false)) {
            window.push_notification(NOT_SENT, cx);
        }
    };
    host(of, Box::new(then), cx);
}

/// A recording in `of` with no microphone, holding back the box's send for the
/// test to run when it likes.
#[cfg(test)]
pub(crate) fn held_send(of: EntityId, cx: &mut App) -> Rc<std::cell::RefCell<Option<Then>>> {
    use gpui_kit::AppContext as _;
    let held = Rc::new(std::cell::RefCell::new(None));
    let (kept, state) = (held.clone(), cx.new(|_| Some((of, State::Recording(0)))));
    cx.set_global(Host {
        state,
        act: Rc::new(|_, _, _, _| {}),
        send: Rc::new(move |_, then, _| *kept.borrow_mut() = Some(then)),
        close: Rc::new(|_, _| {}),
        on: Rc::new(|_| true),
        boxes: Vec::new(),
    });
    held
}

/// The microphone of one box.
#[derive(IntoElement)]
pub(crate) struct Mic(TextBox);

pub(crate) fn mic(state: impl Into<TextBox>) -> Mic {
    Mic(state.into())
}

impl RenderOnce for Mic {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let Mic(into) = self;
        let id = into.id();
        if !cx.has_global::<Host>() {
            return div().into_any_element();
        }
        let host = cx.global_mut::<Host>();
        host.boxes.retain(|b| b.id() != id && b.live());
        host.boxes.push(into.clone());
        let host = cx.global::<Host>();
        if !(host.on)(cx) {
            return div().into_any_element();
        }
        let state = host.state.read(cx).clone();
        controls(into, state, cx)
    }
}

fn controls(into: TextBox, state: Option<(EntityId, State)>, cx: &App) -> AnyElement {
    let id = into.id();
    let button = |name: &str| Button::new(SharedString::from(format!("{name}-{}", id.as_u64())));
    let asks = |act: fn() -> Act, into: TextBox| {
        move |_: &gpui_kit::ClickEvent, window: &mut Window, cx: &mut App| {
            if let Some(run) = cx.try_global::<Host>().map(|host| host.act.clone()) {
                run(into.clone(), act(), window, cx);
            }
        }
    };
    let note = |text: String| {
        div()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(text)
    };
    let row = h_flex().gap_1().items_center();
    let discard = || {
        button("box-dictation-discard")
            .ghost()
            .xsmall()
            .icon(IconName::Close)
            .accessibility_label("Discard recording")
            .tooltip("Discard (Esc)")
            .on_click(asks(|| Act::Discard, into.clone()))
    };
    let mine = state.as_ref().filter(|(of, _)| *of == id);
    match mine.map(|(_, state)| state) {
        None => row
            .child(
                button("box-dictate")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Mic)
                    .accessibility_label("Dictate")
                    .tooltip("Dictate into this box")
                    // One recording at a time.
                    .disabled(state.is_some())
                    .on_click(asks(|| Act::Toggle, into.clone())),
            )
            .into_any_element(),
        Some(State::Starting) => row
            .child(Spinner::new())
            .child(discard())
            .into_any_element(),
        Some(State::Recording(seconds)) => row
            .child(div().size(px(8.)).rounded_full().bg(cx.theme().danger))
            .child(note(format!(
                "Recording {}:{:02}",
                seconds / 60,
                seconds % 60
            )))
            .child(discard())
            .child(
                button("box-dictation-stop")
                    .danger()
                    .xsmall()
                    .icon(IconName::Square)
                    .label("Stop")
                    .accessibility_label("Stop recording")
                    .on_click(asks(|| Act::Toggle, into.clone())),
            )
            .into_any_element(),
        Some(State::Working(what)) => row
            .child(Spinner::new())
            .child(note((*what).to_owned()))
            .child(discard())
            .into_any_element(),
        Some(State::Cleaning) => row
            .child(Spinner::new())
            .child(note("Cleaning up…".to_owned()))
            .child(
                button("box-dictation-skip")
                    .ghost()
                    .xsmall()
                    .label("Skip")
                    .tooltip("Insert the words as heard")
                    .on_click(asks(|| Act::Skip, into.clone())),
            )
            .into_any_element(),
    }
}
