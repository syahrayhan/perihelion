//! What T3 Code's rich text composer does to plain Markdown: lists, quotes and
//! code blocks carry on over a new line, Tab nests them, and the text is styled
//! where it is written.

use std::ops::Range;

/// A change to the message: `range` becomes `text`, then `selection` is chosen.
#[derive(Debug, PartialEq, Eq)]
pub struct ComposerEdit {
    pub range: Range<usize>,
    pub text: String,
    pub selection: Range<usize>,
}

fn replace(range: Range<usize>, text: String) -> ComposerEdit {
    let cursor = range.start + text.len();
    ComposerEdit {
        range,
        text,
        selection: cursor..cursor,
    }
}

fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |ix| ix + 1)
}

fn line_end(text: &str, at: usize) -> usize {
    text[at..].find('\n').map_or(text.len(), |ix| at + ix)
}

/// The run of backticks or tildes with which `line` opens a code block. As in
/// T3 Code, it starts the line, and a backtick after the backticks makes it
/// code within a line.
fn opening(line: &str) -> Option<&str> {
    let mark = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let info = line.trim_start_matches(mark);
    let run = &line[..line.len() - info.len()];
    (run.len() >= 3 && !(mark == '`' && info.contains('`'))).then_some(run)
}

/// Whether `line` closes the block that `fence` opened.
fn closes(line: &str, fence: &str) -> bool {
    let body = line.trim_end();
    body.len() >= fence.len() && body.chars().all(|c| fence.starts_with(c))
}

/// The fence still open after `line`, `open` being the one before it.
fn after_line<'a>(open: Option<&'a str>, line: &'a str) -> Option<&'a str> {
    match open {
        Some(fence) => (!closes(line, fence)).then_some(fence),
        None => opening(line),
    }
}

/// The fence of the block that the line starting at `start` is inside.
fn fenced(text: &str, start: usize) -> Option<&str> {
    text[..start].lines().fold(None, after_line)
}

/// Whether Enter at `cursor` stays in the message: in a code block, or on the
/// line that opens or closes one.
pub fn enter_stays_in_code(text: &str, cursor: usize) -> bool {
    let start = line_start(text, cursor);
    fenced(text, start).is_some() || opening(&text[start..line_end(text, cursor)]).is_some()
}

/// The list or quote mark a line starts with.
struct Mark<'a> {
    indent: &'a str,
    /// The line's length up to its words.
    len: usize,
    /// The mark of the line after it.
    next: String,
}

fn mark(line: &str) -> Option<Mark<'_>> {
    let body = line.trim_start_matches([' ', '\t']);
    let indent = &line[..line.len() - body.len()];
    let done = |len: usize, next: String| {
        Some(Mark {
            indent,
            len: indent.len() + len,
            next,
        })
    };
    if body.starts_with('>') {
        let quote = body.len() - body.trim_start_matches(['>', ' ']).len();
        return done(quote, body[..quote].to_owned());
    }
    if let Some(bullet) = ["- ", "* ", "+ "].iter().find(|m| body.starts_with(**m)) {
        let task = ["[ ] ", "[x] ", "[X] "]
            .iter()
            .any(|box_| body[bullet.len()..].starts_with(box_));
        return match task {
            true => done(bullet.len() + 4, format!("{bullet}[ ] ")),
            false => done(bullet.len(), (*bullet).to_owned()),
        };
    }
    let digits = body.len() - body.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let after = body[digits..]
        .get(..2)
        .filter(|a| matches!(*a, ". " | ") "))?;
    let number: u64 = body[..digits].parse().ok()?;
    done(digits + 2, format!("{}{after}", number.saturating_add(1)))
}

/// What a new line at `selection` does, or `None` for a plain line break.
pub fn new_line(text: &str, selection: Range<usize>) -> Option<ComposerEdit> {
    let cursor = selection.start;
    let start = line_start(text, cursor);
    let line = &text[start..line_end(text, cursor)];
    let indent = &line[..line.len() - line.trim_start_matches([' ', '\t']).len()];
    let indent = &indent[..indent.len().min(cursor - start)];
    let inside = fenced(text, start);
    if inside.is_some() || opening(line).is_some() {
        // Two blank lines at the end of a block leave it.
        if let Some(fence) = inside
            && selection.is_empty()
            && line.trim().is_empty()
            && start > 0
        {
            let before = line_start(text, start - 1);
            if text[before..start - 1].trim().is_empty() && fenced(text, before).is_some() {
                let end = line_end(text, cursor);
                if end == text.len() {
                    return Some(replace(before..end, format!("{fence}\n")));
                }
                // A block closed further down has more code to come.
                let next_end = line_end(text, end + 1);
                let next = &text[end + 1..next_end];
                if closes(next, fence) {
                    return Some(replace(before..next_end, format!("{next}\n")));
                }
            }
        }
        return Some(replace(selection, format!("\n{indent}")));
    }
    let found = mark(line)?;
    if cursor - start < found.len {
        return None;
    }
    if selection.is_empty() && line[found.len..].trim().is_empty() {
        // An empty item steps out one level, then out of the list.
        let end = start + line.len();
        let rest = &line[found.indent.len().min(2)..];
        return Some(match found.indent.is_empty() {
            true => replace(start..end, String::new()),
            false => replace(start..end, rest.to_owned()),
        });
    }
    Some(replace(
        selection,
        format!("\n{}{}", found.indent, found.next),
    ))
}

/// Tab and Shift+Tab: nests or unnests the chosen lines of a list, quote or
/// code block. `None` anywhere else.
pub fn indent(text: &str, selection: Range<usize>, out: bool) -> Option<ComposerEdit> {
    let start = line_start(text, selection.start);
    // A selection that ends where a line begins leaves that line alone.
    let last = match selection.end > selection.start && text[..selection.end].ends_with('\n') {
        true => selection.end - 1,
        false => selection.end,
    };
    let end = line_end(text, last);
    let code = fenced(text, start).is_some();
    let block = &text[start..end];
    if !code && !block.split('\n').any(|line| mark(line).is_some()) {
        return None;
    }
    // Where each line's change is, in the old text, and how much it adds.
    let mut changes: Vec<(usize, isize)> = Vec::new();
    let mut at = start;
    let mut fence = fenced(text, start);
    let lines: Vec<String> = block
        .split('\n')
        .map(|line| {
            // A code block among the chosen list lines keeps its text.
            let inside = !code && (fence.is_some() || opening(line).is_some());
            fence = after_line(fence, line);
            if inside {
                at += line.len() + 1;
                return line.to_owned();
            }
            let quote = !code && line.starts_with('>');
            let unit = if quote { "> " } else { "  " };
            let new = if !out {
                format!("{unit}{line}")
            } else if let Some(rest) = line.strip_prefix(unit).or_else(|| line.strip_prefix('\t')) {
                rest.to_owned()
            } else {
                let short = if quote { ">" } else { " " };
                line.strip_prefix(short).unwrap_or(line).to_owned()
            };
            changes.push((at, new.len() as isize - line.len() as isize));
            at += line.len() + 1;
            new
        })
        .collect();
    let moved = |offset: usize| {
        let mut by = 0isize;
        for (line, change) in &changes {
            if offset >= *line {
                // A removal never moves the cursor before its line.
                by += (*change).max(-((offset - *line) as isize));
            }
        }
        offset.saturating_add_signed(by)
    };
    let selection = moved(selection.start)..moved(selection.end);
    Some(ComposerEdit {
        range: start..end,
        text: lines.join("\n"),
        selection,
    })
}

/// A Markdown style one of the formatting keys turns on and off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormatMark {
    Bold,
    Italic,
    Strike,
    Code,
}

impl FormatMark {
    /// What T3 Code writes first, then what else says the same.
    fn marks(self) -> &'static [&'static str] {
        match self {
            Self::Bold => &["**", "__"],
            Self::Italic => &["*", "_"],
            Self::Strike => &["~~"],
            Self::Code => &["`"],
        }
    }
}

/// Whether a run of `run` mark characters holds `mark`: `**` is bold and not italic.
fn holds(run: usize, mark: &str) -> bool {
    match mark {
        "*" | "_" => run % 2 == 1,
        _ => run >= mark.len(),
    }
}

/// How many of `c` stand directly before and after `words`.
fn runs(text: &str, words: &Range<usize>, c: char) -> (usize, usize) {
    let before = text[..words.start].chars().rev().take_while(|x| *x == c);
    let after = text[words.end..].chars().take_while(|x| *x == c);
    (before.count(), after.count())
}

/// Selected words of one line, with the marks of a format around them.
struct Part {
    /// The words, without the marks and the outer spaces.
    words: Range<usize>,
    /// The mark characters before and after them.
    left: usize,
    right: usize,
    /// The mark of the format they already have.
    has: Option<&'static str>,
}

impl Part {
    fn outer(&self) -> Range<usize> {
        self.words.start - self.left..self.words.end + self.right
    }
}

/// The part of `selected` text of a line that `format` can mark: marks selected along
/// with the words count as the words' own.
fn part(text: &str, selected: Range<usize>, format: FormatMark) -> Option<Part> {
    let of = |mark: &'static str| {
        let c = mark.chars().next()?;
        let slice = &text[selected.clone()];
        let bare = slice.trim_matches(|x: char| x == c || x.is_whitespace());
        let lead = slice.len()
            - slice
                .trim_start_matches(|x: char| x == c || x.is_whitespace())
                .len();
        let words = selected.start + lead..selected.start + lead + bare.len();
        if bare.is_empty() {
            return None;
        }
        let (left, right) = runs(text, &words, c);
        let has = (holds(left, mark) && holds(right, mark)).then_some(mark);
        Some(Part {
            words,
            left,
            right,
            has,
        })
    };
    let mut all = format.marks().iter().filter_map(|mark| of(mark));
    let first = all.next()?;
    Some(match first.has {
        Some(_) => first,
        None => all.find(|part| part.has.is_some()).unwrap_or(first),
    })
}

/// The backticks that keep `content` one code span: longer than any run in it, with a
/// space where it starts or ends with one.
// shortcut: the key does not take a padded span off again, when that is wanted `part`
// must read the padding.
fn code_marks(content: &str) -> (String, String) {
    let longest = content.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest + 1);
    match content.starts_with('`') || content.ends_with('`') {
        true => (format!("{fence} "), format!(" {fence}")),
        false => (fence.clone(), fence),
    }
}

/// The words of each selected line, after its list or quote mark.
fn parts(text: &str, selection: &Range<usize>, format: FormatMark) -> Vec<Part> {
    let mut found = Vec::new();
    let mut start = line_start(text, selection.start);
    while start < selection.end {
        let end = line_end(text, start);
        let body = start + mark(&text[start..end]).map_or(0, |mark| mark.len);
        let (from, to) = (body.max(selection.start), end.min(selection.end));
        if from < to {
            found.extend(part(text, from..to, format));
        }
        start = end + 1;
    }
    found
}

/// A formatting key, as in T3 Code: the selection gets the mark of `format`, or loses it
/// when all of it has it. With nothing selected the pair is written around the cursor.
pub fn toggle_format(text: &str, selection: Range<usize>, format: FormatMark) -> ComposerEdit {
    let written = format.marks()[0];
    let parts = parts(text, &selection, format);
    let (Some(first), Some(last)) = (parts.first(), parts.last()) else {
        let at = selection.start;
        let edit = |range: Range<usize>, with: String, cursor: usize| ComposerEdit {
            range,
            text: with,
            selection: cursor..cursor,
        };
        let pair = format.marks().iter().find(|mark| {
            let (left, right) = runs(text, &(at..at), mark.chars().next().unwrap_or_default());
            holds(left, mark) && holds(right, mark)
        });
        if let Some(mark) = pair {
            return edit(
                at - mark.len()..at + mark.len(),
                String::new(),
                at - mark.len(),
            );
        }
        // Just inside the closing mark: typing is to go on after it.
        let line = &text[line_start(text, at)..at];
        if let Some(mark) = format
            .marks()
            .iter()
            .find(|mark| text[at..].starts_with(**mark) && line.matches(**mark).count() % 2 == 1)
        {
            return edit(at..at, String::new(), at + mark.len());
        }
        return edit(at..at, format!("{written}{written}"), at + written.len());
    };
    let remove = parts.iter().all(|part| part.has.is_some());
    let range = first.outer().start..last.outer().end;
    let mut out = String::new();
    let (mut at, mut from, mut to) = (range.start, 0, 0);
    for (ix, part) in parts.iter().enumerate() {
        let outer = part.outer();
        let width = part.has.filter(|_| remove).map_or(0, |mark| match format {
            // A code span can open with several backticks: all of them go.
            FormatMark::Code => part.left.min(part.right),
            _ => mark.len(),
        });
        let (open, close) = match (part.has, format) {
            (Some(_), _) => Default::default(),
            (None, FormatMark::Code) => code_marks(&text[outer.clone()]),
            (None, _) => (written.to_owned(), written.to_owned()),
        };
        out.push_str(&text[at..outer.start]);
        out.push_str(&open);
        out.push_str(&text[outer.start..part.words.start - width]);
        if ix == 0 {
            from = out.len();
        }
        out.push_str(&text[part.words.clone()]);
        to = out.len();
        out.push_str(&text[part.words.end + width..outer.end]);
        out.push_str(&close);
        at = outer.end;
    }
    ComposerEdit {
        selection: range.start + from..range.start + to,
        range,
        text: out,
    }
}

/// A character typed over a selection that wraps it instead, as in T3 Code.
pub fn surround(text: &str, selection: Range<usize>, typed: char) -> Option<ComposerEdit> {
    let close = match typed {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        '<' => '>',
        '\u{201c}' => '\u{201d}',
        '\u{ab}' => '\u{bb}',
        '\'' | '"' | '`' | '*' | '_' => typed,
        _ => return None,
    };
    let inner = text
        .get(selection.clone())
        .filter(|words| !words.is_empty())?;
    let from = selection.start + typed.len_utf8();
    Some(ComposerEdit {
        text: format!("{typed}{inner}{close}"),
        selection: from..from + inner.len(),
        range: selection,
    })
}

/// How a stretch of the message is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// The Markdown marks themselves, which stay readable but quiet, and quieter
    /// with the cursor outside the piece they belong to: from the first byte to the second.
    Mark(usize, usize),
    Heading,
    Quote,
    Code,
    Strong,
    Emphasis,
    Strike,
}

/// The stretches of `text` to style, in order and never overlapping.
pub fn styles(text: &str) -> Vec<(Range<usize>, Style)> {
    let mut found = Vec::new();
    let mut code = None;
    let mut at = 0;
    for line in text.split('\n') {
        let (start, end) = (at, at + line.len());
        at = end + 1;
        let open = after_line(code, line);
        if code.is_some() != open.is_some() {
            code = open;
            found.push((start..end, Style::Mark(start, end)));
        } else if code.is_some() {
            found.push((start..end, Style::Code));
        } else {
            let hashes = line.len() - line.trim_start_matches('#').len();
            if (1..=6).contains(&hashes) && line[hashes..].starts_with(' ') {
                found.push((start..start + hashes, Style::Mark(start, end)));
                found.push((start + hashes..end, Style::Heading));
            } else if line.trim() == "---" {
                found.push((start..end, Style::Mark(start, end)));
            } else {
                let mark = mark(line);
                let quote = line.trim_start().starts_with('>');
                let from = mark.map_or(0, |mark| mark.len);
                if from > 0 {
                    // A list or quote mark gives the line its shape, so it stays as it is.
                    found.push((start..start + from, Style::Mark(0, usize::MAX)));
                }
                if quote {
                    found.push((start + from..end, Style::Quote));
                } else {
                    inline(&line[from..], start + from, &mut found);
                }
            }
        }
    }
    found.retain(|(range, _)| !range.is_empty());
    found
}

/// The lengths of a link `[words](address)` that opens `rest`: of the words, and of
/// the address. Each search stops at the next bracket, so a line reads once.
fn link(rest: &str) -> Option<(usize, usize)> {
    let inside = rest.strip_prefix('[')?;
    let words = inside.find(['[', ']'])?;
    let address = inside[words..].strip_prefix("](")?;
    let len = address.find(['(', ')', ' ', '['])?;
    (len > 0 && address[len..].starts_with(')')).then_some((words, len))
}

/// `code`, **strong**, *emphasis*, ~~struck~~ words and links within one line.
fn inline(line: &str, offset: usize, found: &mut Vec<(Range<usize>, Style)>) {
    const MARKS: [(&str, Style); 6] = [
        ("`", Style::Code),
        ("**", Style::Strong),
        ("__", Style::Strong),
        ("~~", Style::Strike),
        ("*", Style::Emphasis),
        ("_", Style::Emphasis),
    ];
    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    let mut at = 0;
    while at < line.len() {
        let rest = &line[at..];
        let next = rest.chars().next().map_or(1, char::len_utf8);
        if let Some((words, address)) = link(rest) {
            let (from, to) = (offset + at, offset + at + words + address + 4);
            found.push((from..from + 1, Style::Mark(from, to)));
            found.push((from + 1 + words..to, Style::Mark(from, to)));
            at += words + address + 4;
            continue;
        }
        let span = MARKS.iter().find_map(|(mark, style)| {
            let inside = rest.strip_prefix(mark)?;
            // An underscore inside a word is part of the word.
            if mark.starts_with('_') && word(line[..at].chars().next_back()) {
                return None;
            }
            let close = inside.find(mark)?;
            let words = &inside[..close];
            let tight =
                *style == Style::Code || (words.trim() == words && !words.starts_with(&mark[..1]));
            (close > 0 && tight).then_some((mark.len(), close, *style))
        });
        let Some((mark, len, style)) = span else {
            // A run of marks that opened nothing is plain text as a whole.
            let run = rest.len() - rest.trim_start_matches(['*', '_', '~', '`']).len();
            at += run.max(next);
            continue;
        };
        let open = offset + at;
        let end = open + 2 * mark + len;
        found.push((open..open + mark, Style::Mark(open, end)));
        found.push((open + mark..open + mark + len, style));
        found.push((open + mark + len..end, Style::Mark(open, end)));
        at += 2 * mark + len;
    }
}

#[cfg(test)]
mod format_tests {
    use super::*;

    /// `[` and `]` mark the selection, `|` the cursor.
    fn marked(text: &str) -> (String, Range<usize>) {
        if let Some(at) = text.find('|') {
            return (text.replace('|', ""), at..at);
        }
        let from = text.find('[').unwrap();
        let to = text.find(']').unwrap() - 1;
        (text.replace(['[', ']'], ""), from..to)
    }

    fn applied(text: &str, edit: ComposerEdit) -> String {
        let mut out = text.to_owned();
        out.replace_range(edit.range.clone(), &edit.text);
        if edit.selection.is_empty() {
            out.insert(edit.selection.start, '|');
        } else {
            out.insert(edit.selection.end, ']');
            out.insert(edit.selection.start, '[');
        }
        out
    }

    #[test]
    fn a_formatting_key_wraps_and_unwraps_the_selection() {
        use FormatMark::*;
        for (before, format, after) in [
            ("a [word] b", Bold, "a **[word]** b"),
            ("a **[word]** b", Bold, "a [word] b"),
            ("a [**word**] b", Bold, "a [word] b"),
            ("a __[word]__ b", Bold, "a [word] b"),
            // Bold is not italic, and both can be on.
            ("**[word]**", Italic, "***[word]***"),
            ("***[word]***", Italic, "**[word]**"),
            ("***[word]***", Bold, "*[word]*"),
            ("_[word]_", Italic, "[word]"),
            ("x[ y ]z", Strike, "x ~~[y]~~ z"),
            ("[é]", Code, "`[é]`"),
            // A backtick inside needs a longer fence, which the key takes off whole.
            ("x [a`b] y", Code, "x ``[a`b]`` y"),
            ("x ``[a`b]`` y", Code, "x [a`b] y"),
            ("``[word]``", Code, "[word]"),
            ("[a `b`]", Code, "`` [a `b]` ``"),
            // Each line on its own, after its list mark.
            ("[- one\n- two]", Bold, "- **[one**\n- **two]**"),
            ("- **[one**\n- **two]**", Bold, "- [one\n- two]"),
            ("**[one**\ntwo]", Bold, "**[one**\n**two]**"),
            // Nothing selected.
            ("a |", Bold, "a **|**"),
            ("a **|**", Bold, "a |"),
            ("**bold|** x", Bold, "**bold**| x"),
            ("|", Code, "`|`"),
        ] {
            let (text, selection) = marked(before);
            let edit = toggle_format(&text, selection, format);
            assert_eq!(applied(&text, edit), after, "{before} {format:?}");
        }
    }

    #[test]
    fn an_opening_character_wraps_the_selection() {
        let (text, selection) = marked("see [this] now");
        for (typed, after) in [
            ('(', "see ([this]) now"),
            ('\u{ab}', "see \u{ab}[this]\u{bb} now"),
            ('*', "see *[this]* now"),
        ] {
            let edit = surround(&text, selection.clone(), typed).unwrap();
            assert_eq!(applied(&text, edit), after);
        }
        assert_eq!(surround(&text, selection, ')'), None);
        assert_eq!(surround(&text, 4..4, '('), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The text with `|` where the cursor or the selection ends are.
    fn marked(with: &str) -> (String, Range<usize>) {
        let start = with.find('|').unwrap();
        let end = with.rfind('|').unwrap();
        (with.replace('|', ""), start..end - usize::from(end > start))
    }

    fn applied(text: &str, edit: ComposerEdit) -> String {
        let mut text = text.to_owned();
        text.replace_range(edit.range, &edit.text);
        let Range { start, end } = edit.selection;
        if end > start {
            text.insert(end, '|');
        }
        text.insert(start, '|');
        text
    }

    fn enter(with: &str) -> Option<String> {
        let (text, selection) = marked(with);
        new_line(&text, selection).map(|edit| applied(&text, edit))
    }

    fn tab(with: &str, out: bool) -> Option<String> {
        let (text, selection) = marked(with);
        indent(&text, selection, out).map(|edit| applied(&text, edit))
    }

    #[test]
    fn a_new_line_carries_on_lists_and_quotes() {
        assert_eq!(enter("- one|").as_deref(), Some("- one\n- |"));
        assert_eq!(enter("  * one| two").as_deref(), Some("  * one\n  * | two"));
        assert_eq!(enter("9. nine|").as_deref(), Some("9. nine\n10. |"));
        assert_eq!(enter("- [x] done|").as_deref(), Some("- [x] done\n- [ ] |"));
        assert_eq!(enter("> said|").as_deref(), Some("> said\n> |"));
        // An empty item steps out.
        assert_eq!(enter("- one\n- |").as_deref(), Some("- one\n|"));
        assert_eq!(enter("  - |").as_deref(), Some("- |"));
        assert_eq!(enter("> |").as_deref(), Some("|"));
        assert_eq!(enter("plain|"), None);
        assert_eq!(enter("|- one"), None);
        assert_eq!(enter("1.5 is|"), None);
    }

    #[test]
    fn code_keeps_its_indent_and_closes_after_two_blank_lines() {
        assert_eq!(enter("```rust|").as_deref(), Some("```rust\n|"));
        assert_eq!(enter("```\n  a|").as_deref(), Some("```\n  a\n  |"));
        assert_eq!(enter("```\n- a|").as_deref(), Some("```\n- a\n|"));
        assert_eq!(enter("```\na\n```|").as_deref(), Some("```\na\n```\n|"));
        assert_eq!(enter("```\na\n\n|").as_deref(), Some("```\na\n```\n|"));
        let (text, at) = marked("```\na\n```\nb|");
        assert!(!enter_stays_in_code(&text, at.start));
        assert!(enter_stays_in_code("```\né", 6));
    }

    #[test]
    fn inline_backticks_are_not_a_fence() {
        let text = "```npm test``` fails, why?";
        assert!(!enter_stays_in_code(text, text.len()));
        assert_eq!(enter("```npm test``` fails|"), None);
        // A line with words after the backticks closes nothing.
        assert!(enter_stays_in_code("```\n``` not yet", 13));
        assert!(!enter_stays_in_code("~~~\n```\n~~~\nout", 15));
        // Neither do they open a block further in, as in T3 Code.
        assert!(!enter_stays_in_code("- a\n  ```", 9));
    }

    #[test]
    fn only_the_end_of_a_block_is_left() {
        assert_eq!(
            enter("```\na\n\n|\nb\n```").as_deref(),
            Some("```\na\n\n\n|\nb\n```")
        );
        assert_eq!(enter("```\na\n\n|\n```").as_deref(), Some("```\na\n```\n|"));
        assert_eq!(
            enter("```\na\n\n|\n```\nmore").as_deref(),
            Some("```\na\n```\n|\nmore")
        );
        assert_eq!(enter("~~~\na\n\n|").as_deref(), Some("~~~\na\n~~~\n|"));
    }

    #[test]
    fn tab_nests_lists_quotes_and_code() {
        assert_eq!(tab("- a|", false).as_deref(), Some("  - a|"));
        assert_eq!(tab("  - a|", true).as_deref(), Some("- a|"));
        assert_eq!(tab("> a|", false).as_deref(), Some("> > a|"));
        assert_eq!(tab("> > a|", true).as_deref(), Some("> a|"));
        assert_eq!(
            tab("```\n|a\nb|", false).as_deref(),
            Some("```\n  |a\n  b|")
        );
        assert_eq!(tab("```\n  |a", true).as_deref(), Some("```\n|a"));
        assert_eq!(tab("- a|\n", true).as_deref(), Some("- a|\n"));
        assert_eq!(tab("plain|", false), None);
        // Fenced code among chosen list lines is left as it is.
        let (text, _) = marked("- a\n```\n  b\n```\n- c|");
        for (out, wanted) in [(false, "  - a\n```\n  b\n```\n  - c"), (true, &text[..])] {
            let edit = indent(&text, 0..text.len(), out).unwrap();
            assert_eq!(edit.text, wanted);
        }
    }

    #[test]
    fn styles_cover_the_words_and_quiet_the_marks() {
        let text = "# Title\n- **é** and `a_b` or snake_case_name, 2 * 3 * 4\n```\n*x*\n```";
        let spans: Vec<(&str, Style)> = styles(text)
            .into_iter()
            .map(|(range, style)| (&text[range], style))
            .collect();
        use Style::*;
        let at = |piece: &str| {
            let from = text.find(piece).unwrap();
            Mark(from, from + piece.len())
        };
        assert_eq!(
            spans,
            [
                ("#", at("# Title")),
                (" Title", Heading),
                ("- ", Mark(0, usize::MAX)),
                ("**", at("**é**")),
                ("é", Strong),
                ("**", at("**é**")),
                ("`", at("`a_b`")),
                ("a_b", Code),
                ("`", at("`a_b`")),
                ("```", at("```")),
                ("*x*", Code),
                ("```", Mark(text.len() - 3, text.len())),
            ]
        );
        assert!(styles("** not ** and `open").is_empty());
    }

    #[test]
    fn a_link_keeps_its_words_and_quiets_its_address() {
        let text = "see [the docs](https://a.dev/x) [Thread: One] [a](b c) [[[";
        let spans: Vec<&str> = styles(text)
            .into_iter()
            .map(|(range, _)| &text[range])
            .collect();
        assert_eq!(spans, ["[", "](https://a.dev/x)"]);
    }
}
