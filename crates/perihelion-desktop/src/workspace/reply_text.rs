//! The words of a reply as they are drawn and copied, worked out once per text,
//! not once per frame.

use std::borrow::Cow;
use std::cell::RefCell;

use gpui_kit::{App, Global};

use crate::math::Seen;

#[derive(Default)]
struct ReplyTexts {
    markdown: RefCell<Seen>,
    words: RefCell<Seen>,
}

impl Global for ReplyTexts {}

/// `perihelion_engine::reply_markdown` of `text`.
pub(super) fn markdown<'a>(text: &'a str, cx: &mut App) -> Cow<'a, str> {
    let seen = &cx.default_global::<ReplyTexts>().markdown;
    kept(seen, text, perihelion_engine::reply_markdown)
}

/// `perihelion_engine::codex_marks` of `text`.
pub(super) fn words<'a>(text: &'a str, cx: &mut App) -> Cow<'a, str> {
    let seen = &cx.default_global::<ReplyTexts>().words;
    kept(seen, text, perihelion_engine::codex_marks)
}

fn kept<'a>(
    seen: &RefCell<Seen>,
    text: &'a str,
    rewrite: fn(&str) -> Cow<'_, str>,
) -> Cow<'a, str> {
    match seen.borrow_mut().of(text, rewrite) {
        Some(changed) => Cow::Owned(changed.to_string()),
        None => Cow::Borrowed(text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn an_unchanged_reply_is_rewritten_once() {
        static RUNS: AtomicUsize = AtomicUsize::new(0);
        fn count(text: &str) -> Cow<'_, str> {
            RUNS.fetch_add(1, Ordering::Relaxed);
            Cow::Owned(text.to_uppercase())
        }
        let seen = RefCell::new(Seen::default());
        assert_eq!(kept(&seen, "a", count), "A");
        assert_eq!(kept(&seen, "a", count), "A");
        assert_eq!(RUNS.load(Ordering::Relaxed), 1);
    }
}
