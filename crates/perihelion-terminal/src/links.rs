//! The words of a line of output that may name a file, as T3 Code reads them.
//! Whether one does is for the caller to check on disk, so this errs towards
//! offering.

/// One reading of what a line says at a place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathLink {
    /// The characters of the line it covers, the position included.
    pub start: usize,
    /// One past the last of them.
    pub end: usize,
    /// The path as written, or a whole `file://` address.
    pub path: String,
    /// The line it points at.
    pub line: Option<u32>,
    /// The column in that line.
    pub column: Option<u32>,
}

/// A word longer than this is no link.
const LONGEST: usize = 4096;
/// How many `=` and `]` of one word start a reading of their own.
const MOST_PARTS: usize = 8;

/// The readings of what stands at character `at` of `line`, the longest first.
pub fn path_links_at(line: &str, at: usize) -> Vec<PathLink> {
    let chars: Vec<char> = line.chars().collect();
    let Some(&under) = chars.get(at) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    // Between quotes a path may hold spaces.
    for quote in ['"', '\'', '`'] {
        let open = chars[..at].iter().rposition(|&c| c == quote);
        let close = chars[at..].iter().position(|&c| c == quote);
        if let (Some(open), Some(close)) = (open, close.map(|i| at + i))
            && under != quote
            // Not an apostrophe inside a word.
            && (open == 0 || !chars[open - 1].is_alphanumeric())
        {
            found.extend(read(&chars, open + 1, close, true));
        }
    }
    let breaks = |c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '<' | '>' | '|');
    if !breaks(under) {
        let start = chars[..at]
            .iter()
            .rposition(|&c| breaks(c))
            .map_or(0, |i| i + 1);
        let end = chars[at..]
            .iter()
            .position(|&c| breaks(c))
            .map_or(chars.len(), |i| at + i);
        found.extend(read(&chars, start, end, false));
        // `--out=dir/file` and `[ERROR]src/a.ts`.
        let parts = (start..at).filter(|&i| matches!(chars[i], '=' | ']'));
        for i in parts.take(MOST_PARTS) {
            found.extend(read(&chars, i + 1, end, false));
        }
    }
    found.retain(|link| (link.start..link.end).contains(&at));
    found
}

// Runs on the UI thread, so it stays linear in a word of `LONGEST` at most.
fn read(chars: &[char], mut start: usize, mut end: usize, quoted: bool) -> Option<PathLink> {
    if end - start > LONGEST {
        return None;
    }
    // Brackets around it go; route folders such as `(home)/` stay.
    let routes = [')', ']', '}'].map(|close| {
        let pairs = chars[start..end].windows(2);
        let last = pairs.enumerate().rfind(|(_, pair)| *pair == [close, '/']);
        last.map(|(i, _)| start + i)
    });
    while start < end {
        let kind = match chars[start] {
            '(' => 0,
            '[' => 1,
            '{' => 2,
            _ => break,
        };
        if routes[kind].is_some_and(|at| at >= start) {
            break;
        }
        start += 1;
    }
    // Closers over openers, counted once and kept up as they drop.
    let mut unopened = [('(', ')'), ('[', ']'), ('{', '}')].map(|(open, close)| {
        let each = chars[start..end].iter();
        each.map(|&c| i32::from(c == close) - i32::from(c == open))
            .sum::<i32>()
    });
    while start < end {
        let drop = match chars[end - 1] {
            '.' | ',' | ':' | ';' | '!' | '?' => true,
            last => [')', ']', '}']
                .iter()
                .position(|&close| close == last)
                .is_some_and(|kind| {
                    let extra = unopened[kind] > 0;
                    unopened[kind] -= i32::from(extra);
                    extra
                }),
        };
        if !drop {
            break;
        }
        end -= 1;
    }
    let word: String = chars[start..end].iter().collect();
    if word.contains("://") {
        return word.starts_with("file://").then_some(PathLink {
            start,
            end,
            path: word,
            line: None,
            column: None,
        });
    }
    let (mut path_end, mut link_end, mut line, mut column) = (end, end, None, None);
    let paren = (start..end)
        .rev()
        .find(|&i| chars[i] == '(')
        .and_then(|open| Some((open, parenthesised(&chars[open..])?)));
    if let Some((open, (row, col, length))) = paren {
        (path_end, link_end, line, column) = (open, open + length, Some(row), col);
    } else if let Some((before, row)) = trailing_number(chars, start, end) {
        (path_end, line) = (before, Some(row));
        if let Some((before, first)) = trailing_number(chars, start, before) {
            (path_end, line, column) = (before, Some(first), Some(row));
        }
    } else if let Some((row, length)) = in_words(&chars[end..]) {
        (link_end, line) = (end + length, Some(row));
    }
    let path: String = chars[start..path_end].iter().collect();
    let extension = path
        .rsplit_once('.')
        .is_some_and(|(_, ext)| ext.starts_with(char::is_alphabetic));
    let named = path.contains(['/', '\\']) || (extension && (quoted || line.is_some()));
    named.then_some(PathLink {
        start,
        end: link_end,
        path,
        line,
        column,
    })
}

/// The digits at the start of `chars` and how many there are.
fn number(chars: &[char]) -> Option<(u32, usize)> {
    let length = chars.iter().take_while(|c| c.is_ascii_digit()).count();
    let text: String = chars[..length].iter().collect();
    Some((text.parse().ok()?, length))
}

/// `:12` at the end of `chars[start..end]`: where it starts and the number.
fn trailing_number(chars: &[char], start: usize, end: usize) -> Option<(usize, u32)> {
    let colon = (start..end).rev().find(|&i| chars[i] == ':')?;
    let (value, length) = number(&chars[colon + 1..end])?;
    (colon + 1 + length == end).then_some((colon, value))
}

/// `(3)`, `(3,7)` or `(3:7)`: line, column and length.
fn parenthesised(chars: &[char]) -> Option<(u32, Option<u32>, usize)> {
    let (line, length) = number(chars.get(1..)?)?;
    let mut at = 1 + length;
    let mut column = None;
    if matches!(chars.get(at), Some(',' | ':')) {
        at += 1 + usize::from(chars.get(at + 1) == Some(&' '));
        let (value, length) = number(chars.get(at..)?)?;
        (column, at) = (Some(value), at + length);
    }
    (chars.get(at) == Some(&')')).then_some((line, column, at + 1))
}

/// `, line 3`, ` on line 3` or `: line 3` after a path: the line and length.
fn in_words(chars: &[char]) -> Option<(u32, usize)> {
    let mut at = usize::from(matches!(chars.first(), Some('"' | '\'' | '`')));
    at += usize::from(matches!(chars.get(at), Some(',' | ':')));
    let after = |at: usize, word: &str| {
        let length = word.chars().count();
        (chars.get(at..at + length))
            .is_some_and(|part| part.iter().copied().eq(word.chars()))
            .then_some(at + length)
    };
    at = after(at, " on").unwrap_or(at);
    at = after(at, " line ")?;
    let (line, length) = number(chars.get(at..)?)?;
    Some((line, at + length))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first reading at the first character of `needle`.
    fn first(line: &str, needle: &str) -> Option<(String, Option<u32>, Option<u32>)> {
        let at = line[..line.find(needle).unwrap()].chars().count();
        path_links_at(line, at)
            .into_iter()
            .next()
            .map(|link| (link.path, link.line, link.column))
    }

    #[test]
    fn a_long_run_of_brackets_costs_little() {
        let started = std::time::Instant::now();
        for mark in [")", "]", "=", "[", "(", "}"] {
            let line = mark.repeat(100_000);
            assert!(path_links_at(&line, 50_000).is_empty(), "{mark}");
            // As long as a link may be.
            assert!(path_links_at(&line[..LONGEST], LONGEST - 1).is_empty());
        }
        let parts = "=".repeat(2000) + &"a/".repeat(1000);
        assert!(path_links_at(&parts, 3000).len() <= MOST_PARTS + 1);
        // Counted once per bracket this took seconds for one line.
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn paths_are_read_with_their_places() {
        let read = |path: &str, line, column| Some((path.to_owned(), line, column));
        let cases = [
            (
                "error in src/a.rs:3:4: bad",
                "src",
                read("src/a.rs", Some(3), Some(4)),
            ),
            (
                "(see ./docs/x.md).",
                "docs",
                read("./docs/x.md", None, None),
            ),
            (
                "src/a.ts(3, 7): error",
                "a.ts",
                read("src/a.ts", Some(3), Some(7)),
            ),
            ("main.py, line 12", "main", read("main.py", Some(12), None)),
            ("Cargo.toml:5", "Cargo", read("Cargo.toml", Some(5), None)),
            (
                "--config=conf/a.yml",
                "conf",
                read("--config=conf/a.yml", None, None),
            ),
            (
                "open \"my notes/a b.txt\" now",
                "b.txt",
                read("my notes/a b.txt", None, None),
            ),
            (
                "app/(home)/[id]/page.tsx",
                "home",
                read("app/(home)/[id]/page.tsx", None, None),
            ),
            (
                "file:///tmp/a.txt",
                "tmp",
                read("file:///tmp/a.txt", None, None),
            ),
            ("https://example.com/x", "example", None),
            ("just a sentence.", "sentence", None),
            ("version 1.2.3", "1.2", None),
        ];
        for (line, needle, wanted) in cases {
            assert_eq!(first(line, needle), wanted, "{line}");
        }
        // After `=` the path alone is a reading too.
        let at = "--config=".len();
        let readings = path_links_at("--config=conf/a.yml", at);
        assert_eq!(readings[1].path, "conf/a.yml");
        assert!(path_links_at("a/b", 9).is_empty());
    }
}
