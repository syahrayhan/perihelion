//! The button under a table of a reply: copy it as T3 Code does.

use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::time::Duration;

use super::*;
use crate::menus::{self, Entry};
use gpui_kit::base::text::TableData;
use gpui_kit::{ClipboardItem, Task};

const TABLE_STYLE: &str = "border-collapse:collapse";
const CELL_STYLE: &str = "border:1px solid #d0d7de;padding:6px 12px;vertical-align:top";
const HEADER_STYLE: &str = "background-color:#f6f8fa;color:#1f2328;font-weight:600";

/// How long the button shows that it copied.
const COPIED: Duration = Duration::from_millis(1200);

/// The rows of `table`, the header first, each cell on one line.
fn grid(table: &TableData) -> Vec<Vec<String>> {
    let rows: Vec<&Vec<String>> = std::iter::once(&table.headers).chain(&table.rows).collect();
    let columns = rows.iter().map(|row| row.len()).max().unwrap_or(0);
    rows.into_iter()
        .map(|row| {
            (0..columns)
                .map(|at| {
                    let cell = row.get(at).map(String::as_str).unwrap_or_default();
                    cell.split([' ', '\t', '\n', '\r'])
                        .filter(|word| !word.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect()
        })
        .collect()
}

/// The alignment of each column, from the delimiter row of the kit's Markdown.
fn aligns(table: &TableData) -> Vec<&'static str> {
    let row = table.markdown.lines().nth(1).unwrap_or_default();
    row.trim_matches(['|', ' '])
        .split('|')
        .map(|mark| match mark.trim() {
            ":-:" => "center",
            "--:" => "right",
            _ => "",
        })
        .collect()
}

fn markdown(table: &TableData) -> String {
    let mut lines: Vec<String> = table.markdown.lines().map(str::to_owned).collect();
    if let Some(delimiter) = lines.get_mut(1) {
        let marks: Vec<&str> = aligns(table)
            .into_iter()
            .map(|align| match align {
                "center" => ":---:",
                "right" => "---:",
                _ => "---",
            })
            .collect();
        *delimiter = format!("| {} |", marks.join(" | "));
    }
    lines.join("\n")
}

/// As in T3 Code, a field that starts a formula is copied as it is.
fn csv(table: &TableData) -> String {
    let field = |value: &String| {
        if value.contains([',', '"', '\n', '\u{2028}', '\u{2029}']) || value != value.trim() {
            format!("\"{}\"", value.replace('"', "\"\""))
        } else {
            value.clone()
        }
    };
    grid(table)
        .iter()
        .map(|row| row.iter().map(field).collect::<Vec<_>>().join(","))
        .collect::<Vec<_>>()
        .join("\n")
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// A bare `<table>` with its own styles, so that mail and documents paste a table.
fn html(table: &TableData) -> String {
    let (grid, aligns) = (grid(table), aligns(table));
    let row = |cells: &[String], head: bool| {
        let cells: String = cells
            .iter()
            .enumerate()
            .map(|(at, text)| {
                let align = aligns.get(at).copied().unwrap_or_default();
                let (tag, style, align) = if head {
                    let align = if align.is_empty() { "left" } else { align };
                    ("th", format!("{CELL_STYLE};{HEADER_STYLE}"), align)
                } else {
                    ("td", CELL_STYLE.to_owned(), align)
                };
                let align = match align {
                    "" => String::new(),
                    align => format!(";text-align:{align}"),
                };
                format!("<{tag} style=\"{style}{align}\">{}</{tag}>", escape(text))
            })
            .collect();
        format!("    <tr>{cells}</tr>")
    };
    let Some((head, body)) = grid.split_first() else {
        return String::new();
    };
    let mut lines = vec![
        format!("<table dir=\"ltr\" style=\"{TABLE_STYLE}\">"),
        "  <thead>".into(),
        row(head, true),
        "  </thead>".into(),
    ];
    if !body.is_empty() {
        lines.push("  <tbody>".into());
        lines.extend(body.iter().map(|cells| row(cells, false)));
        lines.push("  </tbody>".into());
    }
    lines.push("</table>".into());
    lines.join("\n")
}

/// The columns `text` takes in a chat's fixed-width font: two for CJK and emoji.
fn width(text: &str) -> usize {
    let (mut width, mut joined, mut last) = (0, false, 0);
    for c in text.chars() {
        let now = match c {
            '\u{200d}' => {
                joined = true;
                continue;
            }
            // Turns the symbol before it into an emoji.
            '\u{fe0f}' | '\u{20e3}' => {
                width += 2usize.saturating_sub(last);
                last = 2;
                continue;
            }
            // Marks and skin tones, drawn onto the character before them.
            '\u{300}'..='\u{36f}' | '\u{1f3fb}'..='\u{1f3ff}' | '\u{fe00}'..='\u{fe0e}' => continue,
            _ if joined => {
                joined = false;
                continue;
            }
            // A flag is two of these.
            '\u{1f1e6}'..='\u{1f1ff}' => 1,
            '\u{1100}'..='\u{115f}'
            | '\u{2e80}'..='\u{3029}'
            | '\u{302e}'..='\u{3098}'
            | '\u{309b}'..='\u{a4cf}'
            | '\u{ac00}'..='\u{d7a3}'
            | '\u{f900}'..='\u{faff}'
            | '\u{fe30}'..='\u{fe4f}'
            | '\u{ff00}'..='\u{ff60}'
            | '\u{ffe0}'..='\u{ffe6}'
            | '\u{16fe0}'..='\u{191d2}'
            | '\u{1aff0}'..='\u{1b2fb}'
            | '\u{20000}'..='\u{3fffd}'
            | '\u{231a}'..='\u{231b}'
            | '\u{23e9}'..='\u{23ec}'
            | '\u{23f0}'
            | '\u{23f3}'
            | '\u{2614}'..='\u{2615}'
            | '\u{2648}'..='\u{2653}'
            | '\u{26a1}'
            | '\u{26bd}'..='\u{26be}'
            | '\u{2705}'
            | '\u{270a}'..='\u{270b}'
            | '\u{2728}'
            | '\u{274c}'
            | '\u{274e}'
            | '\u{2753}'..='\u{2757}'
            | '\u{2795}'..='\u{2797}'
            | '\u{2b50}'
            | '\u{2b55}'
            | '\u{1f300}'..='\u{1f64f}'
            | '\u{1f680}'..='\u{1f6ff}'
            | '\u{1f900}'..='\u{1f9ff}'
            | '\u{1fa70}'..='\u{1faff}' => 2,
            _ => 1,
        };
        width += now;
        last = now;
    }
    width
}

/// Columns padded with spaces in a code block, for apps that draw no tables:
/// the text for them, and the same as HTML for those that take it.
fn for_chat(table: &TableData) -> (String, String) {
    let (grid, aligns) = (grid(table), aligns(table));
    let columns = grid.first().map_or(0, Vec::len);
    let widths: Vec<usize> = (0..columns)
        .map(|at| {
            grid.iter()
                .map(|row| width(&row[at]))
                .max()
                .unwrap_or(0)
                .max(1)
        })
        .collect();
    let line = |cells: &[String]| {
        let padded: Vec<String> = (cells.iter().zip(&widths).enumerate())
            .map(|(at, (text, column))| {
                let gap = column - width(text);
                let before = match aligns.get(at).copied() {
                    Some("right") => gap,
                    Some("center") => gap / 2,
                    _ => 0,
                };
                format!("{}{text}{}", " ".repeat(before), " ".repeat(gap - before))
            })
            .collect();
        padded.join("  ").trim_end().to_owned()
    };
    let Some((head, body)) = grid.split_first() else {
        return (String::new(), String::new());
    };
    let rule: Vec<String> = widths.iter().map(|column| "-".repeat(*column)).collect();
    let aligned = [line(head), rule.join("  ")]
        .into_iter()
        .chain(body.iter().map(|cells| line(cells)))
        .collect::<Vec<_>>()
        .join("\n");
    // Longer than any run of backticks inside, so that the block stays whole.
    let inside = aligned.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat((inside + 1).max(3));
    (
        format!("{fence}\n{aligned}\n{fence}"),
        format!("<meta charset=\"utf-8\"><pre>{}</pre>", escape(&aligned)),
    )
}

/// Shows on the button, for a moment, whether the copy happened.
fn mark(copied: &Entity<Option<(bool, Task<()>)>>, done: bool, cx: &mut App) {
    copied.update(cx, |copied, cx| {
        let clear = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED).await;
            this.update(cx, |copied, cx| {
                *copied = None;
                cx.notify();
            })
            .ok();
        });
        *copied = Some((done, clear));
        cx.notify();
    });
}

/// The row under a table. The kit keeps its ids apart for each table.
pub(super) fn actions(table: &TableData, window: &mut Window, cx: &mut App) -> gpui_kit::Div {
    // The kit's ids for the table are not set yet here, so the text tells tables apart.
    let mut hasher = DefaultHasher::new();
    table.markdown.hash(&mut hasher);
    let key = SharedString::from(format!("table-copied-{}", hasher.finish()));
    let copied = window.use_keyed_state(key, cx, |_, _| None::<(bool, Task<()>)>);
    let (label, icon) = match copied.read(cx) {
        Some((true, _)) => ("Copied", IconName::Check),
        Some((false, _)) => ("Couldn't copy the picture", IconName::CircleX),
        None => ("Copy table", IconName::Copy),
    };
    let table = table.clone();
    let button = Button::new("copy-table")
        .icon(icon)
        .ghost()
        .xsmall()
        .tooltip(label)
        .accessibility_label(label)
        .dropdown_menu(move |menu, window, cx| {
            let entry = |label, text: String, html: Option<String>| {
                let copied = copied.clone();
                Entry::new(label).run(move |_, cx| {
                    match &html {
                        Some(html) => crate::file_clipboard::copy_rich(&text, html, cx),
                        None => cx.write_to_clipboard(ClipboardItem::new_string(text.clone())),
                    }
                    mark(&copied, true, cx);
                })
            };
            let markup = html(&table);
            // Plain targets get the markup, rich ones a real table.
            let rich = format!("<meta charset=\"utf-8\">{markup}");
            let (chat, chat_html) = for_chat(&table);
            #[cfg_attr(not(target_os = "macos"), expect(unused_mut))]
            let mut entries = vec![
                entry("Copy as Markdown", markdown(&table), None),
                entry("Copy as CSV", csv(&table), None),
                entry("Copy as HTML", markup, Some(rich)),
                entry("Copy for chat apps", chat, Some(chat_html)),
            ];
            #[cfg(target_os = "macos")]
            {
                let (table, copied) = (html(&table), copied.clone());
                entries.push(Entry::new("Copy as PNG").run(move |window, cx| {
                    let dark = cx.theme().is_dark();
                    let css = visuals::root_css(dark, cx);
                    let (table, copied) = (table.clone(), copied.clone());
                    window
                        .spawn(cx, async move |cx| {
                            let done = table_png::copy(table, css, dark, cx).await;
                            let _ = cx.update(|_, cx| mark(&copied, done, cx));
                        })
                        .detach();
                }));
            }
            menus::fill(menu, &entries, window, cx)
        });
    h_flex().justify_end().child(button)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> TableData {
        let row = |cells: &[&str]| cells.iter().map(|cell| cell.to_string()).collect();
        TableData {
            headers: row(&["Name", "Note", "Count"]),
            rows: vec![row(&["=1+1", "a, \"b\" <c>", "7"]), row(&["漢字"])],
            markdown: "| Name | Note | Count |\n| :-- | :-: | --: |\n| =1+1 | a, \"b\" <c> | 7 |"
                .into(),
            span: None,
        }
    }

    #[test]
    fn a_table_copies_as_markdown_csv_and_html() {
        assert!(markdown(&table()).contains("\n| --- | :---: | ---: |\n"));
        assert_eq!(
            csv(&table()),
            "Name,Note,Count\n=1+1,\"a, \"\"b\"\" <c>\",7\n漢字,,"
        );
        let html = html(&table());
        assert!(html.starts_with("<table dir=\"ltr\""), "{html}");
        assert!(html.contains("a, &quot;b&quot; &lt;c&gt;</td>"), "{html}");
        assert!(html.contains(";text-align:right\">7</td>"), "{html}");
        assert!(html.contains("font-weight:600;text-align:left\">Name</th>"));
    }

    #[test]
    fn a_table_for_chat_apps_lines_up_wide_characters() {
        let (text, html) = for_chat(&table());
        assert_eq!(
            text,
            "```\nName     Note     Count\n----  ----------  -----\n\
             =1+1  a, \"b\" <c>      7\n漢字\n```"
        );
        assert!(html.contains("<pre>Name"), "{html}");
        assert_eq!(
            (width("e\u{301}"), width("👨\u{200d}👩"), width("🇮🇩")),
            (1, 2, 2)
        );
    }
}
