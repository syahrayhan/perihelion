//! What a reader sees of a Markdown message, for "Find in thread" to count in.

use std::panic::{AssertUnwindSafe, catch_unwind};

use markdown::mdast::Node;

use crate::callouts::{CALLOUTS, reply_markdown};
use crate::codex_marks::{TEMPLATE_BLOCK, TEMPLATE_CALLOUT};
use crate::markdown_depth::shallow;

/// The text of `source` without its marks, one line per block. Images and
/// formulas are drawn rather than read, so they are left out. A source the
/// parser can't handle is given as it is.
pub fn visible_markdown(source: &str) -> String {
    let rewritten = reply_markdown(source);
    let source = shallow(&rewritten);
    let tree = catch_unwind(AssertUnwindSafe(|| {
        markdown::to_mdast(&source, &markdown::ParseOptions::gfm()).ok()
    }));
    let Ok(Some(mut tree)) = tree else {
        return source.into_owned();
    };
    for block in tree.children_mut().into_iter().flatten() {
        drop_callout_marker(block);
    }
    let mut out = String::with_capacity(source.len());
    walk(&tree, &mut out);
    out
}

/// A callout's `[!name]` line is drawn as its label, which is not searched.
fn drop_callout_marker(block: &mut Node) {
    let Node::Blockquote(quote) = block else {
        return;
    };
    let Some(Node::Paragraph(paragraph)) = quote.children.first_mut() else {
        return;
    };
    let Some(Node::Text(text)) = paragraph.children.first_mut() else {
        return;
    };
    let (line, rest) = text.value.split_once('\n').unwrap_or((&text.value, ""));
    let name = line
        .strip_prefix("[!")
        .and_then(|name| name.strip_suffix(']'));
    let callout = |name: &str| {
        CALLOUTS.iter().any(|one| name.eq_ignore_ascii_case(one))
            || name.starts_with(TEMPLATE_CALLOUT)
    };
    if !name.is_some_and(callout) {
        return;
    }
    text.value = rest.to_owned();
    if text.value.is_empty() {
        paragraph.children.remove(0);
        if matches!(paragraph.children.first(), Some(Node::Break(_))) {
            paragraph.children.remove(0);
        }
        if paragraph.children.is_empty() {
            quote.children.remove(0);
        }
    }
}

fn walk(node: &Node, out: &mut String) {
    match node {
        Node::Text(text) => out.push_str(&text.value),
        Node::InlineCode(code) => out.push_str(&code.value),
        // A template card's button, which is drawn rather than read.
        Node::Code(code) if code.lang.as_deref() == Some(TEMPLATE_BLOCK.as_str()) => return,
        Node::Code(code) => out.push_str(&code.value),
        Node::Break(_) => out.push('\n'),
        Node::Html(html) => push_html(&html.value, out),
        _ => {}
    }
    for child in node.children().into_iter().flatten() {
        walk(child, out);
    }
    match node {
        Node::TableCell(_) => out.push(' '),
        Node::Paragraph(_) | Node::Heading(_) | Node::Code(_) | Node::TableRow(_) => out.push('\n'),
        _ => {}
    }
}

/// The words raw HTML shows: a whole block of it, or one tag within a line.
fn push_html(mut html: &str, out: &mut String) {
    let mut words = String::new();
    while let Some(open) = html.find('<') {
        words.push_str(&html[..open]);
        html = &html[open..];
        // A comment and what a script or a style holds are never shown.
        let end = [
            ("<!--", "-->"),
            ("<script", "</script>"),
            ("<style", "</style>"),
        ]
        .into_iter()
        .find(|(start, _)| starts_with_ignoring_case(html, start))
        .map_or(">", |(_, end)| end);
        let Some(len) = (html.char_indices())
            .find(|&(at, _)| starts_with_ignoring_case(&html[at..], end))
            .map(|(at, _)| at + end.len())
        else {
            html = "";
            break;
        };
        // These part the words on either side.
        let tag = &html[1..len];
        let name = tag
            .trim_start_matches('/')
            .split(|c: char| !c.is_ascii_alphanumeric())
            .next()
            .unwrap_or_default();
        let parts = ["br", "div", "p", "li", "td", "th", "tr", "summary"];
        if parts.iter().any(|part| name.eq_ignore_ascii_case(part)) {
            words.push('\n');
        }
        html = &html[len..];
    }
    words.push_str(html);
    for (entity, shown) in [
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#39;", "'"),
        ("&nbsp;", " "),
        ("&amp;", "&"),
    ] {
        words = words.replace(entity, shown);
    }
    out.push_str(&words);
}

fn starts_with_ignoring_case(text: &str, start: &str) -> bool {
    (text.as_bytes().get(..start.len()))
        .is_some_and(|head| head.eq_ignore_ascii_case(start.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_and_addresses_are_not_part_of_what_a_reader_sees() {
        let seen = visible_markdown(
            "## A **bold** [link](https://example.com/bold)\n\n- `code`\n\n| a | b |\n|---|---|\n| c | d |",
        );
        assert_eq!(seen, "A bold link\ncode\na b \nc d \n");
    }

    #[test]
    fn a_callouts_marker_is_its_label_and_not_counted() {
        assert_eq!(visible_markdown("> [!NOTE]\n> mind this"), "mind this\n");
        assert_eq!(visible_markdown("★ Insight ───\nwhy\n───"), "why\n");
        assert_eq!(visible_markdown("> [!OTHER]\n> no"), "[!OTHER]\nno\n");
    }

    #[test]
    fn raw_html_counts_the_words_it_draws() {
        for (source, matches) in [
            ("<div>fox</div>", 1),
            (
                "<details>\n<summary>fox</summary>\nfox and fox\n</details>",
                3,
            ),
            ("<details>\n<summary>fox</summary>\n\nfox\n\n</details>", 2),
            ("a <b>fo</b>x <!-- fox --> c", 1),
            ("<SCRIPT>fox</SCRIPT>\n\n<style>fox</style>", 0),
            ("<p>f &amp; fox</p>\n<img src=fox.png alt=fox>", 1),
            ("<ul><li>fo</li><li>x</li></ul>", 0),
            ("<div>ünd fox <unclosed", 1),
        ] {
            let found = perihelion_core::find_ranges(&visible_markdown(source), "fox");
            assert_eq!(found.len(), matches, "{source}");
        }
    }
}
