//! Codex's own marks in a reply, as words, or for the reply's view an artifact
//! template's as a card. Its file citations are already links when they arrive:
//! the `codex-acp` adapter rewrites them. Lines and spans of code stay as written.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasher as _, RandomState};
use std::sync::LazyLock;

use crate::callouts::{closes_fence, opens_fence};

const FOLLOW_UP: &str = ":codex-followup[";
const TEMPLATE: &str = "::artifact-template{";
/// How far the end of a follow-up's label, and of its attributes, is looked
/// for: an unclosed mark must not cost a scan of the whole reply.
const MOST_LABEL: usize = 500;
const MOST_ATTRIBUTES: usize = 8 * 1024;
/// What a template card's callout is named with before its kind.
pub const TEMPLATE_CALLOUT: &str = "perihelion-template-";
/// The info string of the block in a template card that stands for its button. Made anew by
/// each run, so that no text but this rewrite's can ask for one.
pub static TEMPLATE_BLOCK: LazyLock<String> = LazyLock::new(|| {
    let random = RandomState::new().hash_one(0);
    format!("{TEMPLATE_CALLOUT}{random:x}")
});
pub const TEMPLATE_KINDS: [(&str, &str); 10] = [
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

/// What "Use template" adds to the end of `draft` for the template `skill` of `kind`, as
/// T3 Code words it; `None` when the draft already ends with it.
pub fn template_prompt(kind: &str, skill: &str, draft: &str) -> Option<String> {
    let skill = format!("${skill}");
    let prompt = match kind {
        "document" => format!("Create a document using this {skill} about…"),
        "presentation" => format!("Create a presentation using the {skill} template about…"),
        "spreadsheet" => format!("Create a spreadsheet using this {skill} about…"),
        "site" => format!("Create a Site using this {skill} about…"),
        "google-docs" => format!("Create a Google Doc using this {skill} about…"),
        "google-slides" => format!("Create a Google Slides presentation using this {skill} about…"),
        "google-sheets" => format!("Create a Google Sheet using this {skill} about…"),
        "image" => format!("Create an image using this {skill} of…"),
        "email" => format!("Draft an email using this {skill} about…"),
        "slack" => format!("Draft a Slack message using this {skill} about…"),
        _ => return None,
    };
    let there = draft
        .trim_end()
        .strip_suffix(&prompt)
        .is_some_and(|before| before.is_empty() || before.ends_with(char::is_whitespace));
    let apart = draft.is_empty() || draft.ends_with(char::is_whitespace);
    (!there).then(|| format!("{}{prompt}", if apart { "" } else { " " }))
}

/// `text` with a follow-up mark as its label and an artifact template's mark
/// as its name and kind, as T3 Code shows them.
pub fn codex_marks(text: &str) -> Cow<'_, str> {
    marks(text, false)
}

/// [`codex_marks`], with `cards` giving each template's name and kind the marks of a card
/// around them: the same words, to a reader of the Markdown.
pub(crate) fn marks(text: &str, cards: bool) -> Cow<'_, str> {
    if !text.contains(FOLLOW_UP) && !text.contains(TEMPLATE) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut fence: Option<(char, usize)> = None;
    // Where the lines not yet looked through start: a code span can cross them.
    let (mut pending, mut at, mut quoted) = (0, 0, false);
    for line in text.split_inclusive('\n') {
        let (start, value) = (at, line.trim_end_matches(['\n', '\r']));
        at += line.len();
        let (mut apart, mut card) = (None, false);
        if let Some((mark, width)) = fence {
            if closes_fence(value, mark, width) {
                fence = None;
            }
            apart = Some(Cow::Borrowed(line));
        } else {
            fence = opens_fence(value);
            // An indented line goes on with a paragraph; else it is code.
            let indented = value.starts_with("    ") || value.starts_with('\t');
            if fence.is_some() || value.trim().is_empty() || (indented && pending == start) {
                apart = Some(Cow::Borrowed(line));
            } else if let Some(template) = template(value) {
                card = cards;
                let shown = match card {
                    true => template.card(),
                    false => template.words() + &line[value.len()..],
                };
                apart = Some(Cow::Owned(shown));
            }
        }
        match apart {
            Some(line) => {
                follow_ups(&text[pending..start], &mut out);
                // A card is a block of its own.
                if card && !out.is_empty() && !out.ends_with("\n\n") {
                    out.push('\n');
                }
                out.push_str(&line);
                pending = at;
            }
            None if starts_block(value, quoted) => {
                follow_ups(&text[pending..start], &mut out);
                pending = start;
            }
            None => {}
        }
        quoted = value.trim_start().starts_with('>');
    }
    follow_ups(&text[pending..], &mut out);
    if out == text {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(out)
    }
}

type Attributes<'a> = Vec<(&'a str, &'a str)>;

/// The attributes between the braces `text` starts inside of, and what comes
/// after the closing one. Else where it stops being a list of attributes, or
/// nothing when `text` ends before that.
fn attributes(mut text: &str) -> Result<(Attributes<'_>, &str), Option<&str>> {
    let mut found = Vec::new();
    loop {
        text = text.trim_start_matches([' ', '\t']);
        if let Some(rest) = text.strip_prefix('}') {
            return Ok((found, rest));
        }
        let end = text.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'));
        let (key, rest) = text.split_at(end.ok_or(None)?);
        let rest = rest.trim_start();
        let Some(rest) = rest.strip_prefix('=').filter(|_| !key.is_empty()) else {
            return Err(Some(rest).filter(|rest| !rest.is_empty()));
        };
        let rest = rest.trim_start();
        let (value, rest) = match rest.chars().next().ok_or(None)? {
            quote @ ('"' | '\'') => {
                let mut escaped = false;
                let end = rest[1..].find(|c| {
                    let ends = c == quote && !escaped;
                    escaped = c == '\\' && !escaped;
                    ends
                });
                let end = end.ok_or(None)?;
                (&rest[1..=end], &rest[end + 2..])
            }
            _ => {
                let end = rest.find([' ', '\t', '}']).ok_or(None)?;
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

struct Template<'a> {
    kind: &'a str,
    label: &'static str,
    name: &'a str,
    skill: &'a str,
}

impl Template<'_> {
    fn words(&self) -> String {
        format!("{} ({})", self.name, self.label)
    }

    fn card(&self) -> String {
        let (words, kind, skill) = (self.words(), self.kind, self.skill);
        let block = TEMPLATE_BLOCK.as_str();
        format!(
            "> [!{TEMPLATE_CALLOUT}{kind}]\n> {words}\n>\n> ```{block}\n> {kind} {skill}\n> ```\n\n"
        )
    }
}

/// Whether `path` is absolute here or on Windows.
fn absolute(path: &str) -> bool {
    let bytes = path.as_bytes();
    (path.starts_with('/') && !path.starts_with("//"))
        || (bytes.len() > 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'/' | b'\\'))
        || path.starts_with("\\\\")
        || path.starts_with("//")
}

/// A line that is one artifact template's mark.
fn template(line: &str) -> Option<Template<'_>> {
    let bare = line.trim_start_matches(' ');
    if line.len() - bare.len() > 3 {
        return None;
    }
    let (found, rest) = attributes(bare.strip_prefix(TEMPLATE)?).ok()?;
    // A name that opens a block of code or HTML would take what follows it into that.
    let name = value_of(&found, "display_name")
        .filter(|name| opens_fence(name).is_none() && !name.trim_start().starts_with('<'))?;
    let kind = value_of(&found, "artifact_kind")?;
    let (_, label) = TEMPLATE_KINDS.iter().find(|(known, _)| *known == kind)?;
    let gallery = found.iter().find(|(key, _)| *key == "gallery_kind");
    if gallery.is_some_and(|(_, value)| !matches!(*value, "imagegen" | "product-design")) {
        return None;
    }
    // It goes into the message box, so it is one word.
    let skill = value_of(&found, "skill_name").filter(|skill| {
        skill.starts_with("artifact-template-")
            && !skill.contains(|c: char| c.is_whitespace() || c == '`')
    })?;
    value_of(&found, "skill_directory").filter(|path| absolute(path))?;
    rest.trim().is_empty().then_some(Template {
        kind,
        label,
        name,
        skill,
    })
}

/// Whether `line` starts a heading, a list item, a table row or a quote, which
/// no code span reaches into.
fn starts_block(line: &str, quoted: bool) -> bool {
    let line = line.trim_start();
    let number = line.trim_start_matches(|c: char| c.is_ascii_digit());
    line.starts_with(['#', '|'])
        || (line.starts_with('>') && !quoted)
        || ["- ", "* ", "+ "].iter().any(|item| line.starts_with(item))
        || (number.len() < line.len() && (number.starts_with(". ") || number.starts_with(") ")))
}

/// Lines of one block onto `out`, each follow-up mark outside a code span as
/// its label.
fn follow_ups(block: &str, out: &mut String) {
    let bytes = block.as_bytes();
    let ticks_at = |at: usize| bytes[at..].iter().take_while(|&&byte| byte == b'`').count();
    // Where the runs of backticks start, by their length, so that the end of
    // each span is found without looking again.
    let mut runs: HashMap<usize, VecDeque<usize>> = HashMap::new();
    let mut at = 0;
    while let Some(found) = block[at..].find('`') {
        at += found;
        let width = ticks_at(at);
        runs.entry(width).or_default().push_back(at);
        at += width;
    }
    // How far is in `out`, and up to where the line has no marks.
    let (mut copied, mut at, mut dead) = (0, 0, 0);
    while let Some(found) = block[at..].find(['`', ':']) {
        at += found;
        if bytes[at] == b'`' {
            let slashes = bytes[..at].iter().rev().take_while(|&&byte| byte == b'\\');
            // An escaped backtick is text.
            let escaped = slashes.count() % 2;
            let (open, width) = (at + escaped, ticks_at(at) - escaped);
            let close = runs.get_mut(&width).and_then(|starts| {
                while starts.front().is_some_and(|&start| start <= open) {
                    starts.pop_front();
                }
                starts.front().copied()
            });
            at = close.unwrap_or(open) + width;
            continue;
        }
        if at < dead || !block[at..].starts_with(FOLLOW_UP) || block[..at].ends_with(['\\', ':']) {
            at += 1;
            continue;
        }
        match follow_up(&block[at + FOLLOW_UP.len()..]) {
            Read::Words(label, after) => {
                out.push_str(&block[copied..at]);
                out.push_str(label);
                at = block.len() - after.len();
                copied = at;
            }
            // A whole mark that says nothing: kept, and not looked into.
            Read::Kept(after) => at = block.len() - after.len(),
            Read::Not => at += 1,
            Read::Unclosed => {
                dead = block[at..].find('\n').map_or(block.len(), |end| at + end);
                at += 1;
            }
        }
    }
    out.push_str(&block[copied..]);
}

enum Read<'a> {
    /// The label, and what follows the mark.
    Words(&'a str, &'a str),
    /// A mark without a label or a prompt, or with broken attributes, and what
    /// follows it.
    Kept(&'a str),
    Not,
    /// Its label or attributes have no end within reach.
    Unclosed,
}

/// The mark `text` is inside of, from its label on.
fn follow_up(text: &str) -> Read<'_> {
    let mut depth = 0;
    let reach = &text.as_bytes()[..text.len().min(MOST_LABEL + 1)];
    let end = reach.iter().position(|byte| {
        match byte {
            b'[' => depth += 1,
            b'\n' => return true,
            b']' if depth == 0 => return true,
            b']' => depth -= 1,
            _ => {}
        }
        false
    });
    let Some(end) = end.filter(|&end| reach[end] == b']') else {
        return Read::Unclosed;
    };
    let label = &text[..end];
    let Some(body) = text[end + 1..].strip_prefix('{') else {
        return Read::Not;
    };
    let reach = &body[..body.floor_char_boundary(MOST_ATTRIBUTES)];
    // A mark is on one line.
    let reach = &reach[..reach.find('\n').unwrap_or(reach.len())];
    let after = |rest: &str| &body[reach.len() - rest.len()..];
    let (found, rest) = match attributes(reach) {
        Ok(read) => read,
        Err(Some(rest)) => return Read::Kept(after(rest)),
        Err(None) => return Read::Unclosed,
    };
    let after = after(rest);
    if value_of(&found, "prompt").is_some() && !label.trim().is_empty() {
        Read::Words(label, after)
    } else {
        Read::Kept(after)
    }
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
            codex_marks(":codex-followup[a]{bad attr} :codex-followup[b]{prompt=\"x\"}"),
            ":codex-followup[a]{bad attr} b"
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

    #[test]
    fn a_template_is_a_card_around_its_words_and_its_prompt_is_added_once() {
        let mark = "::artifact-template{artifact_kind=\"image\" display_name=\"Poster\" \
                    skill_name=\"artifact-template-poster\" skill_directory=\"C:/s\"}";
        let block = TEMPLATE_BLOCK.as_str();
        assert_eq!(
            marks(&format!("Here:\n{mark}\n> after"), true),
            format!(
                "Here:\n\n> [!perihelion-template-image]\n> Poster (Image template)\n>\n\
                 > ```{block}\n> image artifact-template-poster\n> ```\n\n> after"
            )
        );
        assert_eq!(codex_marks(mark), "Poster (Image template)");
        let code = format!("```\n{mark}\n```");
        assert_eq!(marks(&code, true), code);
        // A callout in code is no card, whatever else the reply has.
        let code = "```md\nintro\n> [!NOTE]\n> hi\n```\n";
        for cards in [true, false] {
            let shown = marks(&format!("{code}{mark}"), cards).into_owned();
            assert!(shown.starts_with(code), "{shown}");
        }
        for wrong in [
            mark.replace("Poster", "```"),
            mark.replace("Poster", "<pre>"),
            mark.replace("C:/s", "s"),
            mark.replace("artifact-template-poster", "artifact-template-a b"),
            mark.replace("image\" ", "image\" gallery_kind=\"x\" "),
        ] {
            assert_eq!(marks(&wrong, true), wrong);
        }
        let prompt = "Create an image using this $artifact-template-poster of…";
        let add = |draft: &str| template_prompt("image", "artifact-template-poster", draft);
        assert_eq!(add("").as_deref(), Some(prompt));
        assert_eq!(add("Hi"), Some(format!(" {prompt}")));
        assert_eq!(add("Hi\n").as_deref(), Some(prompt));
        assert_eq!(add(&format!("Hi {prompt}\n")), None);
        assert!(add(&format!("x{prompt}")).is_some());
    }

    #[test]
    fn a_code_span_over_lines_keeps_its_marks() {
        let mark = ":codex-followup[x]{prompt=y}";
        for kept in [
            format!("a `span\n{mark}\nends` here"),
            format!("a `span\n    {mark}`"),
            format!("> `quoted\n> {mark}`"),
            format!("`` ` {mark} ``"),
        ] {
            assert_eq!(codex_marks(&kept), kept);
        }
        for (text, read) in [
            (format!("one ` tick\n\n{mark} `"), "one ` tick\n\nx `"),
            (format!("- a ` tick\n- {mark} `"), "- a ` tick\n- x `"),
            (format!("\\` {mark} `"), "\\` x `"),
            (format!("`a` {mark}\n{mark}"), "`a` x\nx"),
        ] {
            assert_eq!(codex_marks(&text), read);
        }
    }

    #[test]
    fn a_hostile_reply_is_rewritten_in_no_time() {
        let many = (1 << 20) / FOLLOW_UP.len();
        let started = std::time::Instant::now();
        for hostile in [
            FOLLOW_UP.repeat(many),
            FOLLOW_UP.repeat(many) + &"]".repeat(many),
            ":codex-followup[[]".repeat(many),
            ":codex-followup[a]{x=\"".repeat(many),
            ":codex-followup[a]{x=\"\\\"".repeat(many),
            "`:codex-followup[\n".repeat(many),
        ] {
            assert_eq!(codex_marks(&hostile), hostile.as_str());
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "{:?}",
            started.elapsed()
        );
    }
}
