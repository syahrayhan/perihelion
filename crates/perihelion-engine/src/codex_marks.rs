//! Codex's own marks in a reply, as words. Its file citations are already
//! links when they arrive: the `codex-acp` adapter rewrites them. Lines and
//! spans of code stay as written.

use std::borrow::Cow;

use crate::callouts::{closes_fence, opens_fence};

const FOLLOW_UP: &str = ":codex-followup[";
const TEMPLATE: &str = "::artifact-template{";
const TEMPLATE_KINDS: [(&str, &str); 10] = [
    ("document", "Document template"),
    ("presentation", "Presentation template"),
    ("spreadsheet", "Spreadsheet template"),
    ("site", "Site template"),
    ("google-docs", "Google Doc template"),
    ("google-slides", "Google Slides template"),
    ("google-sheets", "Google Sheet template"),
    ("image", "Image template"),
    ("email", "Email template"),
    ("slack", "Slack template"),
];

/// `text` with a follow-up mark as its label and an artifact template's mark
/// as its name and kind, as T3 Code shows them.
pub fn codex_marks(text: &str) -> Cow<'_, str> {
    if !text.contains(FOLLOW_UP) && !text.contains(TEMPLATE) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut fence: Option<(char, usize)> = None;
    for line in text.split_inclusive('\n') {
        let value = line.trim_end_matches(['\n', '\r']);
        if let Some((mark, width)) = fence {
            if closes_fence(value, mark, width) {
                fence = None;
            }
            out.push_str(line);
            continue;
        }
        fence = opens_fence(value);
        if fence.is_some() || value.starts_with("    ") || value.starts_with('\t') {
            out.push_str(line);
        } else if let Some(named) = template(value) {
            out.push_str(&named);
            out.push_str(&line[value.len()..]);
        } else {
            follow_ups(line, &mut out);
        }
    }
    if out == text {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(out)
    }
}

/// The attributes between the braces `text` starts inside of, and what comes
/// after the closing one.
fn attributes(mut text: &str) -> Option<(Vec<(&str, &str)>, &str)> {
    let mut found = Vec::new();
    loop {
        text = text.trim_start_matches([' ', '\t']);
        if let Some(rest) = text.strip_prefix('}') {
            return Some((found, rest));
        }
        let end = text.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))?;
        let (key, rest) = text.split_at(end);
        if key.is_empty() {
            return None;
        }
        let rest = rest.trim_start().strip_prefix('=')?.trim_start();
        let (value, rest) = match rest.chars().next()? {
            quote @ ('"' | '\'') => {
                let mut escaped = false;
                let end = rest[1..].find(|c| {
                    let ends = c == quote && !escaped;
                    escaped = c == '\\' && !escaped;
                    ends
                })?;
                (&rest[1..=end], &rest[end + 2..])
            }
            _ => {
                let end = rest.find([' ', '\t', '}'])?;
                rest.split_at(end)
            }
        };
        found.push((key, value));
        text = rest;
    }
}

fn value_of<'a>(attributes: &[(&str, &'a str)], key: &str) -> Option<&'a str> {
    let (_, value) = attributes.iter().find(|(name, _)| *name == key)?;
    Some(value.trim()).filter(|value| !value.is_empty())
}

/// A line that is one artifact template's mark, as its name and kind.
fn template(line: &str) -> Option<String> {
    let bare = line.trim_start_matches(' ');
    if line.len() - bare.len() > 3 {
        return None;
    }
    let (found, rest) = attributes(bare.strip_prefix(TEMPLATE)?)?;
    let name = value_of(&found, "display_name")?;
    let kind = value_of(&found, "artifact_kind")?;
    let (_, label) = TEMPLATE_KINDS.iter().find(|(known, _)| *known == kind)?;
    let skill = value_of(&found, "skill_name")?.starts_with("artifact-template-");
    value_of(&found, "skill_directory")?;
    (skill && rest.trim().is_empty()).then(|| format!("{name} ({label})"))
}

/// `line` onto `out`, each follow-up mark outside a code span as its label.
fn follow_ups(line: &str, out: &mut String) {
    let mut rest = line;
    let mut ticks = 0;
    while let Some(at) = rest.find(FOLLOW_UP) {
        let before = &rest[..at];
        ticks += before.matches('`').count();
        out.push_str(before);
        rest = &rest[at..];
        let read = (ticks % 2 == 0 && !before.ends_with(['\\', ':']))
            .then(|| follow_up(&rest[FOLLOW_UP.len()..]))
            .flatten();
        match read {
            Some((label, after)) => {
                out.push_str(label);
                rest = after;
            }
            None => {
                out.push(':');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
}

/// The label and what follows the mark, when it has a label and a prompt.
fn follow_up(text: &str) -> Option<(&str, &str)> {
    let mut depth = 0;
    let end = text.find(|c| {
        match c {
            '[' => depth += 1,
            ']' if depth == 0 => return true,
            ']' => depth -= 1,
            _ => {}
        }
        false
    })?;
    let label = &text[..end];
    let (found, rest) = attributes(text[end + 1..].strip_prefix('{')?)?;
    value_of(&found, "prompt")?;
    (!label.trim().is_empty()).then_some((label, rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_marks_read_as_words_outside_code() {
        assert_eq!(
            codex_marks("Next: :codex-followup[Add [more] tests]{prompt=\"Add } tests\"} or not"),
            "Next: Add [more] tests or not"
        );
        assert_eq!(
            codex_marks(
                "::artifact-template{artifact_kind=\"document\" display_name=\"Brief\" \
                 skill_name=\"artifact-template-brief\" skill_directory=\"/s\"}\n"
            ),
            "Brief (Document template)\n"
        );
        for kept in [
            "`:codex-followup[a]{prompt=b}`",
            "```\n:codex-followup[a]{prompt=b}\n```",
            ":codex-followup[a]{}",
            ":codex-followup[a]{prompt=",
            "::artifact-template{artifact_kind=\"poem\" display_name=\"x\"}",
        ] {
            assert!(matches!(codex_marks(kept), Cow::Borrowed(_)), "{kept}");
        }
    }
}
