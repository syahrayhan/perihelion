//! The formatting keys of the message box and wrapping a selection by typing, as in T3 Code.

use super::*;
use crate::keybindings::{self, Place};
use crate::keybindings_file;
use gpui_kit::KeyDownEvent;
use perihelion_engine::{FormatMark, composer_surround, toggle_format};

gpui_kit::actions!(
    perihelion,
    [ToggleBold, ToggleItalic, ToggleStrikethrough, ToggleCode]
);

impl Workspace {
    /// Gives the box around the composer the formatting keys.
    pub(super) fn with_format_keys(
        &self,
        composer: gpui_kit::Div,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        composer
            .on_action(cx.listener(|this, _: &ToggleBold, window, cx| {
                this.format_composer(FormatMark::Bold, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleItalic, window, cx| {
                this.format_composer(FormatMark::Italic, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleStrikethrough, window, cx| {
                this.format_composer(FormatMark::Strike, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleCode, window, cx| {
                this.format_composer(FormatMark::Code, window, cx)
            }))
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.surround_typed(event, window, cx)
            }))
    }

    fn format_composer(&mut self, format: FormatMark, window: &mut Window, cx: &mut Context<Self>) {
        let composer = self.composer.read(cx);
        // As in T3 Code, a command of the window on the same key wins, `Cmd+B` for the
        // sidebar and `Cmd+Shift+S` to settle. Only bold over a selection goes first.
        let bold_selection = format == FormatMark::Bold && !composer.selected_range().is_empty();
        if !self.settings.rich_text_composer
            || !composer.focus_handle(cx).is_focused(window)
            || (!bold_selection && window_has_key(format, cx))
        {
            return cx.propagate();
        }
        if composer.is_composing() {
            return;
        }
        let edit = toggle_format(&composer.value(), composer.selected_range(), format);
        self.apply_composer_edit(edit, window, cx);
    }

    /// `(`, a quote or `*` typed over a selection puts it between the pair. While an
    /// input method composes, the character is its own.
    fn surround_typed(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keys = &event.keystroke;
        if keys.modifiers.control || keys.modifiers.platform || !self.edits_markdown(window, cx) {
            return;
        }
        let Some(mut typed) = keys.key_char.as_deref().map(str::chars) else {
            return;
        };
        let (Some(typed), None) = (typed.next(), typed.next()) else {
            return;
        };
        let composer = self.composer.read(cx);
        if let Some(edit) = composer_surround(&composer.value(), composer.selected_range(), typed) {
            self.apply_composer_edit(edit, window, cx);
        }
    }
}

fn window_has_key(format: FormatMark, cx: &App) -> bool {
    let id = match format {
        FormatMark::Bold => "composer.bold",
        FormatMark::Italic => "composer.italic",
        FormatMark::Strike => "composer.strikethrough",
        FormatMark::Code => "composer.inlineCode",
    };
    let keys = keybindings::effective(keybindings_file::rules(cx));
    let Some(chord) = &keys[id] else {
        return false;
    };
    keybindings::SHORTCUTS.iter().any(|item| {
        !matches!(item.place, Place::MessageBox | Place::ModelPicker)
            && item.place.overlaps(Place::Composer)
            && keys[item.id].as_ref() == Some(chord)
    })
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use gpui_kit::{AppContext as _, TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn formatting_keys_and_opening_characters_wrap_the_selection(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let main = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        cx.update_window(window, |_, w, app| {
            crate::workspace::init(app);
            owner.update(app, |this, cx| this.open_thread(&ids[0], w, cx));
            let composer = owner.read(app).composer.clone();
            composer.update(app, |state, cx| {
                state.set_value("say word now", w, cx);
                state.set_selected_range(4..8, cx);
                state.focus(w, cx);
            });
            let press = |key: String, w: &mut gpui_kit::Window, app: &mut gpui_kit::App| {
                w.render_frame(app);
                w.press(&key, app);
                composer.read(app).value().to_string()
            };
            assert_eq!(press(format!("{main}-b"), w, app), "say **word** now");
            // One step back, and the selection is still the word.
            assert_eq!(press(format!("{main}-z"), w, app), "say word now");
            assert_eq!(press(format!("{main}-i"), w, app), "say *word* now");
            assert_eq!(press(format!("{main}-i"), w, app), "say word now");
            // The window's command on the same key wins: the thread is settled.
            let settled = |app: &gpui_kit::App| {
                let view = owner.read(app);
                let mut threads = view.projects.iter().flat_map(|entry| &entry.threads);
                view.thread_flags(threads.find(|t| t.id == ids[0]).unwrap())
                    .settled
            };
            assert_eq!(press(format!("{main}-shift-s"), w, app), "say word now");
            assert!(settled(app));
            assert_eq!(press(format!("{main}-shift-s"), w, app), "say word now");
            assert!(!settled(app));
            assert_eq!(press(format!("{main}-e"), w, app), "say `word` now");
            assert_eq!(press(format!("{main}-e"), w, app), "say word now");
            assert_eq!(press("(".into(), w, app), "say (word) now");
            assert_eq!(press("\"".into(), w, app), "say (\"word\") now");
            // With nothing selected a character is only typed.
            composer.update(app, |state, cx| state.set_selected_range(0..0, cx));
            assert_eq!(press("(".into(), w, app), "(say (\"word\") now");
            // Bold with nothing selected is the sidebar's.
            composer.update(app, |state, cx| state.set_selected_range(0..0, cx));
            assert_eq!(press(format!("{main}-b"), w, app), "(say (\"word\") now");
            // With rich text off the keys and characters are what they were.
            owner.update(app, |this, _| this.settings.rich_text_composer = false);
            composer.update(app, |state, cx| {
                state.set_value("word", w, cx);
                state.set_selected_range(0..4, cx);
            });
            assert_eq!(press(format!("{main}-b"), w, app), "word");
            assert_eq!(press("(".into(), w, app), "(");
        })
        .unwrap();
    }
}
