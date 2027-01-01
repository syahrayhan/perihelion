//! Callouts in a reply: GitHub's alerts (`> [!NOTE]`) and the `★ Insight`
//! blocks Claude writes, which are rewritten into a quote of the same kind.

use std::borrow::Cow;

use crate::codex_marks::marks;

/// The marker name an `★ Insight` block is rewritten to. A reply that writes it
/// itself only gets the same box.
pub const INSIGHT_CALLOUT: &str = "perihelion-insight";

/// The names a quote can open with, as `[!name]`, to be drawn as a callout.
pub const CALLOUTS: [&str; 6] = [
    "note",
    "tip",
    "important",
    "warning",
    "caution",
    INSIGHT_CALLOUT,
];

/// A reply as its Markdown view is to get it: Codex's marks as words and its
/// templates as cards, then its insights as callouts.
pub fn reply_markdown(text: &str) -> Cow<'_, str> {
    // shortcut: beside an insight a template stays words, since a card does not nest in one.
    match marks(text, !text.contains("★ Insight")) {
        Cow::Borrowed(text) => insights(text),
        Cow::Owned(text) => Cow::Owned(insights(&text).into_owned()),
    }
}

/// `text` with its `★ Insight ───` blocks as quotes, which a `───` line or the
/// end of the text closes. Such a reply also keeps its lines as written, as
/// T3 Code shows it. Lines of a code block neither open nor close one.
fn insights(text: &str) -> Cow<'_, str> {
    if !text.contains("★ Insight") {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 64);
    let mut fence: Option<(char, usize)> = None;
    // The indentation of the open block.
    let mut open: Option<&str> = None;
    let mut found = false;
    let mut after_quote = false;
    for line in text.split_inclusive('\n') {
        let value = line.trim_end_matches(['\n', '\r']);
        let ending = &line[value.len()..];
        let code = match fence {
            Some((mark, width)) => {
                if closes_fence(value, mark, width) {
                    fence = None;
                }
                true
            }
            None => {
                fence = opens_fence(value);
                fence.is_some() || value.starts_with("    ") || value.starts_with('\t')
            }
        };
        // Two spaces at the end of a line break it there.
        let hard = if code || ending.is_empty() || value.trim().is_empty() {
            ""
        } else {
            "  "
        };
        match open {
            None => match (!code).then(|| rule(value, "★ Insight")).flatten() {
                Some(indent) => {
                    (open, found) = (Some(indent), true);
                    // Or it would go on an earlier quote.
                    if after_quote {
                        out.push_str(ending);
                    }
                    out.extend([indent, "> [!", INSIGHT_CALLOUT, "]", ending]);
                }
                None => out.extend([value, hard, ending]),
            },
            Some(indent) => {
                if !code && rule(value, "") == Some(indent) {
                    open = None;
                    out.push_str(ending);
                } else {
                    out.extend(["> ", value, hard, ending]);
                }
            }
        }
        after_quote = open.is_none() && value.trim_start().starts_with('>');
    }
    if found {
        Cow::Owned(out)
    } else {
        Cow::Borrowed(text)
    }
}

/// The indentation of a line that is `───`, after `title` when there is one,
/// with or without backticks around it.
fn rule<'a>(line: &'a str, title: &str) -> Option<&'a str> {
    let rest = line.trim_start_matches(' ');
    let indent = &line[..line.len() - rest.len()];
    let mut rest = rest.trim_end_matches([' ', '\t']);
    if indent.len() > 3 {
        return None;
    }
    if let Some(inner) = rest.strip_prefix('`') {
        rest = inner.strip_suffix('`')?;
    }
    if !title.is_empty() {
        rest = rest.strip_prefix(title)?;
        let after = rest.trim_start_matches([' ', '\t']);
        if after.len() == rest.len() {
            return None;
        }
        rest = after;
    }
    (rest.chars().count() >= 3 && rest.chars().all(|c| c == '─')).then_some(indent)
}

pub(crate) fn opens_fence(line: &str) -> Option<(char, usize)> {
    let line = line.trim_start();
    let mark = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let width = line.len() - line.trim_start_matches(mark).len();
    (width >= 3 && (mark == '~' || !line[width..].contains('`'))).then_some((mark, width))
}

pub(crate) fn closes_fence(line: &str, mark: char, width: usize) -> bool {
    let line = line.trim();
    line.len() >= width && line.chars().all(|c| c == mark)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_insight_becomes_a_callout_and_keeps_its_lines() {
        let text = "Done.\n\n`★ Insight ─────────`\nOne\n- two\n`─────────`\nAfter";
        assert_eq!(
            insights(text),
            "Done.  \n\n> [!perihelion-insight]\n> One  \n> - two  \n\nAfter"
        );
        // Still streaming: the end closes it, and the last line is as it came.
        assert_eq!(
            insights("★ Insight ───\nOne"),
            "> [!perihelion-insight]\n> One"
        );
        assert_eq!(
            insights("> said\n★ Insight ───\nOne"),
            "> said  \n\n> [!perihelion-insight]\n> One"
        );
        for plain in [
            "A ★ Insight ─── in a sentence",
            "★ Insight\nno rule",
            "```\n★ Insight ───\nin code\n```",
            "    ★ Insight ───",
            "★Insight ───",
        ] {
            assert!(matches!(insights(plain), Cow::Borrowed(_)), "{plain}");
        }
        // A rule in a code block of an insight does not end it.
        assert_eq!(
            insights("★ Insight ───\n```\n───\n```\nlast"),
            "> [!perihelion-insight]\n> ```\n> ───\n> ```\n> last"
        );
    }
}
