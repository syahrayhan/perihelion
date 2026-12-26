//! Spelling suggestions when the message box is right-clicked on a misspelled
//! word, as T3 Code offers them. No underlining.

use std::ops::Range;

use gpui_kit::base::input::InputContextMenuCapabilities;
use gpui_kit::component::input::default_context_menu;
use gpui_kit::component::native_menu::NativeMenu;

use super::*;

/// Puts `with` where `word` was when the menu opened.
#[derive(gpui_kit::Action, Clone, PartialEq, Eq, serde::Deserialize)]
#[action(namespace = composer, no_json)]
pub(super) struct ReplaceMisspelling {
    start: usize,
    end: usize,
    word: String,
    with: String,
}

/// The word of `text` at byte `offset`. Mentions, commands, paths and names with `_` are left
/// alone: replacing a part of one would break it.
fn word_at(text: &str, offset: usize) -> Option<Range<usize>> {
    if !text.is_char_boundary(offset) {
        return None;
    }
    let in_word = |c: char| c.is_alphabetic() || c == '\'' || c == '\u{2019}';
    let start = offset - text[..offset].len() + text[..offset].trim_end_matches(in_word).len();
    let end = text.len() - text[offset..].trim_start_matches(in_word).len();
    let chunk_start = text[..start].rfind(char::is_whitespace).map_or(0, |at| {
        at + text[at..].chars().next().map_or(1, char::len_utf8)
    });
    let chunk = text[chunk_start..]
        .split(char::is_whitespace)
        .next()
        .unwrap_or_default();
    let special = chunk.starts_with(['@', '$', '/']) || chunk.contains(['/', '_']);
    (start < end && !special).then_some(start..end)
}

/// What the system's spell checker suggests for `word`: `None` when it is spelled right.
#[cfg(target_os = "macos")]
fn suggestions(word: &str) -> Option<Vec<String>> {
    use objc2_app_kit::NSSpellChecker;
    use objc2_foundation::{NSRange, NSString};

    let checker = NSSpellChecker::sharedSpellChecker();
    let word = NSString::from_str(word);
    if checker.checkSpellingOfString_startingAt(&word, 0).length == 0 {
        return None;
    }
    let guesses = checker.guessesForWordRange_inString_language_inSpellDocumentWithTag(
        NSRange::new(0, word.length()),
        &word,
        None,
        0,
    );
    Some(
        guesses
            .map(|guesses| guesses.iter().take(5).map(|g| g.to_string()).collect())
            .unwrap_or_default(),
    )
}

#[cfg(not(target_os = "macos"))]
fn suggestions(_: &str) -> Option<Vec<String>> {
    None
}

/// The message box's menu: the suggestions for the misspelled word under the pointer, then the
/// input's own items.
pub(super) fn menu(
    mut menu: NativeMenu,
    text: &str,
    offset: Option<usize>,
    capabilities: InputContextMenuCapabilities,
) -> NativeMenu {
    let editable = !capabilities.is_disabled() && !capabilities.is_readonly();
    let found = offset
        .filter(|_| editable)
        .and_then(|offset| word_at(text, offset))
        .and_then(|range| Some((suggestions(&text[range.clone()])?, range)));
    if let Some((guesses, range)) = found {
        if guesses.is_empty() {
            menu = menu.menu_with_disabled(
                "No suggestions",
                true,
                Box::new(gpui_kit::component::input::SelectAll),
            );
        }
        for with in guesses {
            let replace = ReplaceMisspelling {
                start: range.start,
                end: range.end,
                word: text[range.clone()].to_owned(),
                with: with.clone(),
            };
            menu = menu.menu(with, Box::new(replace));
        }
        menu = menu.separator();
    }
    default_context_menu(menu, capabilities)
}

impl Workspace {
    pub(super) fn replace_misspelling(
        &mut self,
        action: &ReplaceMisspelling,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dictation_sends() {
            return;
        }
        self.composer.update(cx, |composer, cx| {
            let range = action.start..action.end;
            // The text may have changed while the menu was open.
            if composer.value().get(range.clone()) != Some(action.word.as_str()) {
                return;
            }
            composer.set_selected_range(range, cx);
            composer.replace(action.with.clone(), window, cx);
        });
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{TestAppContext, base::Root, px, size};
    use perihelion_engine::Engine;

    use super::*;

    #[gpui_kit::test]
    fn a_suggestion_replaces_the_word_only_while_it_is_still_there(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        let mut owner = None;
        let window = cx.open_window(size(px(1200.), px(780.)), |window, app| {
            let entity = app.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            owner = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let workspace = owner.unwrap();
        cx.update_window(window.into(), |_, window, app| {
            workspace.update(app, |this, cx| {
                this.composer
                    .update(cx, |c, cx| c.set_value("fix teh bug", window, cx));
                let mut replace = ReplaceMisspelling {
                    start: 4,
                    end: 7,
                    word: "teh".into(),
                    with: "the".into(),
                };
                this.replace_misspelling(&replace, window, cx);
                assert_eq!(this.composer.read(cx).value(), "fix the bug");
                replace.with = "tea".into();
                this.replace_misspelling(&replace, window, cx);
                assert_eq!(this.composer.read(cx).value(), "fix the bug");
            })
        })
        .unwrap();
    }

    #[test]
    fn only_plain_words_are_checked() {
        let word = |text: &'static str, at| word_at(text, at).map(|range| &text[range]);
        assert_eq!(word("fix teh bug", 5), Some("teh"));
        assert_eq!(word("fix teh bug", 7), Some("teh"));
        assert_eq!(word("don\u{2019}t stop", 0), Some("don\u{2019}t"));
        assert_eq!(word("é wrng", 4), Some("wrng"));
        assert_eq!(word("see @src/teh.rs", 10), None);
        assert_eq!(word("/teh now", 2), None);
        assert_eq!(word("a teh_name", 4), None);
        assert_eq!(word("a  b", 2), None);
        assert_eq!(word("é", 1), None);
    }
}
