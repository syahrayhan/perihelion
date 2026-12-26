//! A `markdown` block of a reply, shown as its source or rendered.

use super::{Workspace, code_block, inline_media};
use crate::{math, motion::Button};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::clipboard::Clipboard;
use gpui_kit::component::text::{
    MarkdownExtensions, MarkdownNode, MarkdownParseContext, TextView, markdown_ast::Node,
};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    App, ElementId, Entity, IntoElement, ParentElement as _, SharedString, Styled as _, Window,
    base::Root, div,
};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};

const FENCE: &str = "perihelion-markdown-fence";

struct Fence {
    /// The block as written, fences and all.
    source: String,
    code: String,
}

pub(super) fn extend(extensions: MarkdownExtensions) -> MarkdownExtensions {
    extensions.block_parser(parse).block_renderer(FENCE, render)
}

fn is_markdown(info: &str) -> bool {
    let language = info.split_whitespace().next().unwrap_or_default();
    language.eq_ignore_ascii_case("markdown") || language.eq_ignore_ascii_case("md")
}

/// Only a block that has its end: a reply that is still writing one shows it
/// as any other code.
fn parse(node: &Node, cx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
    let Node::Code(code) = node else { return None };
    if !is_markdown(code.lang.as_deref()?) {
        return None;
    }
    let source = cx.node_source(node)?;
    if !inline_media::closed_fence(source, is_markdown) {
        return None;
    }
    let fence = Fence {
        source: source.to_owned(),
        code: code.value.clone(),
    };
    Some(
        MarkdownNode::new(FENCE, fence)
            .text(code.value.clone())
            .markdown(source)
            .accessibility_label("Markdown block"),
    )
}

/// `text` without the YAML front matter it starts with, which would show as a
/// rule and a heading.
fn without_front_matter(text: &str) -> &str {
    let mut lines = text.split_inclusive('\n');
    let is = |line: &str, mark: &str| line.trim_end() == mark;
    let Some(first) = lines.next().filter(|line| is(line, "---")) else {
        return text;
    };
    let mut end = first.len();
    for line in lines {
        end += line.len();
        if is(line, "---") || is(line, "...") {
            return &text[end..];
        }
    }
    text
}

/// A link of the nested view goes where one of the reply does; outside the main
/// window only to a web page.
fn link_click(window: &mut Window, cx: &mut App, view: TextView) -> TextView {
    let workspace = window
        .root::<Root>()
        .flatten()
        .and_then(|root| root.read(cx).view().clone().downcast::<Workspace>().ok());
    match workspace {
        Some(workspace) => {
            view.on_link_click(workspace.update(cx, |_, cx| Workspace::link_click(cx)))
        }
        None => view.on_link_click(|url, _, _, cx| {
            if perihelion_engine::is_web_link(url) {
                cx.open_url(url);
            }
        }),
    }
}

fn toggle(rendered: &Entity<bool>, shown: bool) -> Button {
    let (label, icon) = if shown {
        ("Show markdown source", IconName::CodeXml)
    } else {
        ("Show rendered markdown", IconName::Eye)
    };
    let rendered = rendered.clone();
    Button::new("markdown-view")
        .icon(icon)
        .ghost()
        .xsmall()
        .tooltip(label)
        .accessibility_label(label)
        .on_click(move |_, _, cx| {
            rendered.update(cx, |rendered, cx| {
                *rendered = !*rendered;
                cx.notify();
            })
        })
}

fn render(node: &MarkdownNode, window: &mut Window, cx: &mut App) -> gpui_kit::AnyElement {
    let Some(fence) = node.data::<Fence>() else {
        return div().child(node.as_text().to_owned()).into_any_element();
    };
    // Two blocks of the same words at the same place share their state.
    let mut hash = DefaultHasher::new();
    fence.source.hash(&mut hash);
    node.source_range().map(|range| range.start).hash(&mut hash);
    let key = hash.finish();
    let id = |what: &str| SharedString::from(format!("markdown-fence-{what}-{key}"));
    let rendered = window.use_keyed_state(ElementId::Name(id("shown")), cx, |_, _| false);
    if !*rendered.read(cx) {
        let view = TextView::markdown(id("source"), fence.source.clone());
        // As a plain view, or the block would be found again.
        let view = view.selectable(true).style(inline_media::fence_style(cx));
        let button = rendered.clone();
        return code_block::with_button(view, move || toggle(&button, false)).into_any_element();
    }
    let inner = math::shown(without_front_matter(&fence.code), cx).into_owned();
    let view = inline_media::reply_style(TextView::markdown(id("rendered"), inner), cx);
    let view = link_click(window, cx, view);
    let bar = h_flex()
        .w_full()
        .gap_1()
        .pl_3()
        .pr_1()
        .py_0p5()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(div().flex_1().child("markdown"))
        .child(toggle(&rendered, true))
        .child(
            Clipboard::new("copy")
                .value(fence.code.clone())
                .tooltip("Copy code")
                .accessibility_label("Copy code"),
        );
    v_flex()
        .w_full()
        .rounded(crate::theme::layout::radius_lg())
        .border_1()
        .border_color(cx.theme().border.opacity(0.7))
        .child(bar)
        .child(
            div()
                .border_t_1()
                .border_color(cx.theme().border.opacity(0.7))
                .p_3()
                .child(view),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::assistant_markdown;
    use gpui_kit::component::text::TextViewState;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, Context, Render, px};

    #[test]
    fn front_matter_is_left_out_of_the_rendered_view() {
        assert_eq!(without_front_matter("---\na: 1\n---\n# T"), "# T");
        assert_eq!(
            without_front_matter("---\nnever closed"),
            "---\nnever closed"
        );
        assert_eq!(without_front_matter("# T"), "# T");
        assert!(is_markdown("md title=a.md") && is_markdown("Markdown"));
        assert!(!is_markdown("mdx"));
    }

    #[gpui_kit::test]
    fn a_markdown_block_flips_between_source_and_rendered(cx: &mut gpui_kit::TestAppContext) {
        struct Reply(Entity<TextViewState>);
        impl Render for Reply {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div().w(px(400.)).child(assistant_markdown(&self.0, cx))
            }
        }
        cx.update(gpui_kit::init);
        let (_, view) = cx.add_window_view(|_, cx| {
            Reply(cx.new(|cx| TextViewState::markdown("```md\n# Title\n```", cx)))
        });
        view.run_until_parked();
        view.update(|window, app| {
            window.render_frame(app);
            assert!(window.try_find("markdown-view").is_some());
            window.click("markdown-view", app);
            window.render_frame(app);
            assert!(window.try_find("markdown-view").is_some(), "back to source");
        });
    }
}
