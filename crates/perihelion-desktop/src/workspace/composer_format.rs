//! The formatting keys of the message box and wrapping a selection by typing, as in T3 Code.

use super::*;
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
        // Without rich text the key stays the window's, as `Cmd+B` for the sidebar.
        if !self.settings.rich_text_composer || !composer.focus_handle(cx).is_focused(window) {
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
            assert_eq!(press(format!("{main}-shift-s"), w, app), "say ~~word~~ now");
            assert_eq!(press(format!("{main}-shift-s"), w, app), "say word now");
            assert_eq!(press(format!("{main}-e"), w, app), "say `word` now");
            assert_eq!(press(format!("{main}-e"), w, app), "say word now");
            assert_eq!(press("(".into(), w, app), "say (word) now");
            assert_eq!(press("\"".into(), w, app), "say (\"word\") now");
            // With nothing selected a character is only typed.
            composer.update(app, |state, cx| state.set_selected_range(0..0, cx));
            assert_eq!(press("(".into(), w, app), "(say (\"word\") now");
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
