//! What the pointer stands on in the output, underlined: an address, or a file
//! that exists, which a click opens as one named in chat.

use std::ops::Range;
use std::path::{Component, Path, PathBuf};

use super::*;
use crate::workspace::tidy;
use perihelion_terminal::{PathLink, path_links_at};

pub(super) struct Hovered {
    /// The first row of its line and the line, which newer output changes.
    first: usize,
    text: String,
    /// The characters of the line it covers.
    range: Range<usize>,
    target: String,
}

/// `path` from `cwd` without `.` and `..`, unless it leads to a network folder.
/// By its text alone: asking the disk is what mounts one.
fn on_this_computer(cwd: &Path, path: &str) -> Option<PathBuf> {
    let path = path.trim();
    let slash = |at| matches!(path.as_bytes().get(at), Some(b'/' | b'\\'));
    if slash(0) && slash(1) {
        return None;
    }
    let path = tidy(&cwd.join(perihelion_engine::expand_home(path)));
    let first = path.components().find_map(|part| match part {
        Component::Normal(name) => Some(name),
        _ => None,
    });
    let network = first.is_some_and(|name| name.eq_ignore_ascii_case("net"));
    (!network).then_some(path)
}

/// What `link` names on disk as the opener takes it, if that is a file here.
/// A network path is never asked about.
fn file_target(cwd: &Path, link: &PathLink) -> Option<String> {
    let (path, line) = match link.path.starts_with("file://") {
        true => {
            let named = perihelion_engine::parse_file_link(&link.path)?;
            (named.path, named.line.map(|line| (line, named.column)))
        }
        false => (
            link.path.clone(),
            link.line.map(|line| (line, link.column.unwrap_or(1))),
        ),
    };
    let path = on_this_computer(cwd, &path)?;
    if !path.is_file() {
        return None;
    }
    // Read back as a link, where these have a meaning of their own.
    let mut target = path.to_str()?.replace('%', "%25").replace('#', "%23");
    // So has a colon before a number. Windows names have none but the drive's.
    if cfg!(unix) {
        target = target.replace(':', "%3A");
    }
    if let Some((line, column)) = line {
        target.push_str(&format!(":{line}:{column}"));
    }
    Some(target)
}

impl TerminalView {
    /// Looks at what is under the pointer; a file is asked about off the UI
    /// thread.
    pub(super) fn point_at(&mut self, pt: Option<GridPoint>, cx: &mut Context<Self>) {
        if self.pointed == pt {
            return;
        }
        self.pointed = pt;
        self.hover_task = Task::ready(());
        if self.hovered.take().is_some() {
            cx.notify();
        }
        let rows = &self.screen.rows;
        let Some(pt) = pt.filter(|pt| pt.row < rows.len()) else {
            return;
        };
        let (first, _, text) = logical_line(rows, pt.row);
        let Some(at) = grid_to_char_idx(rows, first, pt) else {
            return;
        };
        let url = (find_urls(&text).into_iter())
            .find(|(start, end, _)| (*start..*end).contains(&at))
            .map(|(start, end, url)| (start..end, url.to_owned()));
        if let Some((range, target)) = url {
            self.hovered = Some(Hovered {
                first,
                text,
                range,
                target,
            });
            cx.notify();
            return;
        }
        // Without an opener a path would be handed to the system.
        let links = path_links_at(&text, at);
        if links.is_empty() || self.link_opener.is_none() {
            return;
        }
        let cwd = self.cwd.clone();
        self.hover_task = cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    links.into_iter().find_map(|link| {
                        let target = file_target(&cwd, &link)?;
                        Some((link.start..link.end, target))
                    })
                })
                .await;
            let Some((range, target)) = found else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.hovered = Some(Hovered {
                    first,
                    text,
                    range,
                    target,
                });
                cx.notify();
            });
        });
    }

    /// The hovered link, unless the output under it has changed.
    fn still_hovered(&self) -> Option<&Hovered> {
        self.hovered.as_ref().filter(|it| {
            it.first < self.screen.rows.len()
                && logical_line(&self.screen.rows, it.first).2 == it.text
        })
    }

    /// What a click on `pt` follows: an address there, or the file pointed at.
    pub(super) fn link_at(&self, pt: GridPoint) -> Option<String> {
        url_at(&self.screen.rows, pt).or_else(|| {
            let hovered = self.still_hovered()?;
            let rows = &self.screen.rows;
            let (first, ..) = logical_line(rows, pt.row);
            let at = grid_to_char_idx(rows, first, pt)?;
            (first == hovered.first && hovered.range.contains(&at)).then(|| hovered.target.clone())
        })
    }

    pub(super) fn has_hovered_link(&self) -> bool {
        self.still_hovered().is_some()
    }

    /// The bytes of `text`, drawn for `row`, under the hovered link.
    pub(super) fn underlined(&self, row: usize, text: &str) -> Option<Range<usize>> {
        let hovered = self.still_hovered()?;
        let rows = &self.screen.rows;
        let (first, last, _) = logical_line(rows, hovered.first);
        if !(first..=last).contains(&row) {
            return None;
        }
        let length = |row: &Row| row.text().chars().count();
        let before: usize = rows[first..row].iter().map(length).sum();
        let from = hovered.range.start.saturating_sub(before);
        let to = hovered
            .range
            .end
            .saturating_sub(before)
            .min(length(&rows[row]));
        let byte = |chars| split_chars(text, chars).0.len();
        (from < to).then(|| byte(from)..byte(to))
    }
}

/// `runs` with a line under the bytes of `range`.
pub(super) fn underline(runs: Vec<TextRun>, range: Range<usize>) -> Vec<TextRun> {
    let mut out = Vec::with_capacity(runs.len() + 2);
    let mut start = 0;
    for run in runs {
        let end = start + run.len;
        let (from, to) = (range.start.clamp(start, end), range.end.clamp(start, end));
        let line = Some(UnderlineStyle {
            thickness: px(1.),
            color: Some(run.color),
            wavy: false,
        });
        for (len, under) in [(from - start, false), (to - from, true), (end - to, false)] {
            if len > 0 {
                let mut part = TextRun { len, ..run.clone() };
                if under {
                    part.underline = line;
                }
                out.push(part);
            }
        }
        start = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{Path, PathLink, file_target, on_this_computer};

    fn link(path: &str, line: Option<u32>) -> PathLink {
        PathLink {
            start: 0,
            end: 1,
            path: path.into(),
            line,
            column: None,
        }
    }

    #[test]
    fn only_files_on_this_computer_are_links() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub/a#1.rs"), "").unwrap();
        let shown = format!("{}/sub/a%231.rs", dir.path().display());
        let target = |path, line| file_target(dir.path(), &link(path, line));
        assert_eq!(target("sub/a#1.rs", Some(3)), Some(format!("{shown}:3:1")));
        assert_eq!(target("sub/a#1.rs", None), Some(shown));
        for path in ["sub", "sub/none.rs", "//host/share/a.rs", "/net/host/a.rs"] {
            assert_eq!(target(path, None), None, "{path}");
        }
        // A name that ends like a line number stays the name.
        #[cfg(unix)]
        {
            std::fs::write(dir.path().join("log:3"), "").unwrap();
            let opened = perihelion_engine::parse_file_link(&target("log:3", None).unwrap());
            let opened = opened.unwrap();
            assert!(opened.path.ends_with("/log:3"), "{}", opened.path);
            assert_eq!(opened.line, None);
        }
        // Network folders are refused before the disk is asked.
        let cwd = Path::new("/a/b");
        for path in [
            "/tmp/../net/h/a",
            "../../../../net/h/a",
            "/NET/h/a",
            "//host/share/a",
            " \\\\host\\share\\a",
            "\\/host/share/a",
        ] {
            assert_eq!(on_this_computer(cwd, path), None, "{path}");
        }
        assert_eq!(
            on_this_computer(cwd, "../net/a"),
            Some(Path::new("/a/net/a").to_path_buf())
        );
    }
}
