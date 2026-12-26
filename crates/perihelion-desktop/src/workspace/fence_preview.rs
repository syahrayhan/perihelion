//! A `markdown` block of a reply, shown as its source or rendered. As source it
//! is a code block like any other, so selecting and finding work in it; only the
//! rendered view takes its place.

use super::{Workspace, inline_media};
use crate::{math, motion::Button};
use gpui_kit::assets::IconName;
use gpui_kit::base::text::CodeBlock;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::clipboard::Clipboard;
use gpui_kit::component::text::{
    MarkdownExtensions, MarkdownNode, MarkdownParseContext, RenderedText, TextView,
    markdown_ast::Node,
};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    App, Global, IntoElement, ParentElement as _, SharedString, Styled as _, Window, base::Root,
    div,
};
use perihelion_core::ThreadId;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

const FENCE: &str = "perihelion-markdown-fence";

struct Fence {
    code: String,
    key: u64,
    /// The chat of the reply, when not the open one.
    chat: Option<ThreadId>,
}

/// The Markdown blocks of the replies, each known by `key`. The parser reads
/// this off the UI thread.
#[derive(Default)]
struct Fences {
    /// Those shown rendered: where one starts in its view's text, and what is
    /// written there.
    rendered: HashMap<u64, (usize, SharedString)>,
    /// Those that have their end, which alone can be rendered.
    closed: HashSet<u64>,
    /// Counts the switches, so that views parse again after one.
    generation: u64,
}

fn lock(fences: &Mutex<Fences>) -> MutexGuard<'_, Fences> {
    fences.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct Switches {
    fences: Arc<Mutex<Fences>>,
    /// The extensions for a chat's replies, as of a `generation`.
    built: HashMap<Option<ThreadId>, (u64, MarkdownExtensions)>,
}

impl Global for Switches {}

/// Two blocks of the same words at the same place share their view.
fn key(code: &str, start: usize) -> u64 {
    let mut hash = DefaultHasher::new();
    (code, start).hash(&mut hash);
    hash.finish()
}

pub(super) fn extend(extensions: MarkdownExtensions) -> MarkdownExtensions {
    extensions.block_renderer(FENCE, render)
}

/// What `base` builds for the replies of `chat`, with the blocks that are shown
/// rendered; built again after one was switched.
pub(super) fn switched(
    chat: Option<&ThreadId>,
    cx: &mut App,
    base: impl FnOnce() -> MarkdownExtensions,
) -> MarkdownExtensions {
    let switches = cx.default_global::<Switches>();
    let generation = lock(&switches.fences).generation;
    let chat = chat.cloned();
    if let Some((built, extensions)) = switches.built.get(&chat)
        && *built == generation
    {
        return extensions.clone();
    }
    let (fences, of) = (switches.fences.clone(), chat.clone());
    let extensions = base()
        .block_parser(move |node, cx| parse(&fences, of.as_ref(), node, cx))
        .parser_revision(6 + generation);
    switches
        .built
        .insert(chat, (generation, extensions.clone()));
    extensions
}

fn is_markdown(info: &str) -> bool {
    let language = info.split_whitespace().next().unwrap_or_default();
    language.eq_ignore_ascii_case("markdown") || language.eq_ignore_ascii_case("md")
}

/// A block that is shown rendered takes the place of its code block. Only a
/// block that has its end can be: a reply that is still writing one shows it as
/// any other code.
fn parse(
    fences: &Mutex<Fences>,
    chat: Option<&ThreadId>,
    node: &Node,
    cx: &MarkdownParseContext<'_>,
) -> Option<MarkdownNode> {
    let Node::Code(code) = node else { return None };
    if !is_markdown(code.lang.as_deref()?) {
        return None;
    }
    let source = cx.node_source(node)?;
    if !inline_media::closed_fence(source, is_markdown) {
        return None;
    }
    let start = cx.offset() + code.position.as_ref()?.start.offset;
    let key = key(&code.value, start);
    let mut fences = lock(fences);
    fences.closed.insert(key);
    *fences.rendered.get_mut(&key)? = (start, source.to_owned().into());
    let fence = Fence {
        code: code.value.clone(),
        key,
        chat: chat.cloned(),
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

fn toggle(key: u64, shown: bool) -> Button {
    let (label, icon) = if shown {
        ("Show markdown source", IconName::CodeXml)
    } else {
        ("Show rendered markdown", IconName::Eye)
    };
    Button::new("markdown-view")
        .icon(icon)
        .ghost()
        .xsmall()
        .tooltip(label)
        .accessibility_label(label)
        .on_click(move |_, window, cx| {
            let fences = cx.default_global::<Switches>().fences.clone();
            let mut fences = lock(&fences);
            if fences.rendered.remove(&key).is_none() {
                fences.rendered.insert(key, Default::default());
            }
            fences.generation += 1;
            drop(fences);
            window.refresh();
        })
}

/// The button that shows `block` rendered, when it is a Markdown block that can
/// be.
pub(super) fn switch(block: &CodeBlock, cx: &App) -> Option<Button> {
    let start = block.span.as_ref()?.start;
    if !is_markdown(&block.lang()?) {
        return None;
    }
    let key = key(&block.code(), start);
    let fences = &cx.try_global::<Switches>()?.fences;
    lock(fences)
        .closed
        .contains(&key)
        .then(|| toggle(key, false))
}

/// Shows the source of the block `hit` lies in, a range of `rendered`: nothing
/// marks a word of a rendered block. True when there was one.
pub(super) fn show_source(rendered: &RenderedText, hit: &Range<usize>, cx: &mut App) -> bool {
    let fences = cx.default_global::<Switches>().fences.clone();
    let mut fences = lock(&fences);
    let before = fences.rendered.len();
    fences.rendered.retain(|_, (start, written)| {
        let span = *start..*start + written.len();
        !(rendered.source().get(span.clone()) == Some(written.as_ref())
            && (rendered.range_for_source(span))
                .is_some_and(|block| block.start < hit.end && hit.start < block.end))
    });
    let switched = fences.rendered.len() != before;
    fences.generation += u64::from(switched);
    switched
}

fn render(node: &MarkdownNode, window: &mut Window, cx: &mut App) -> gpui_kit::AnyElement {
    let Some(fence) = node.data::<Fence>() else {
        return div().child(node.as_text().to_owned()).into_any_element();
    };
    let id = SharedString::from(format!("markdown-fence-{}", fence.key));
    let inner = math::shown(without_front_matter(&fence.code), cx).into_owned();
    let view = inline_media::reply_style_of(TextView::markdown(id, inner), fence.chat.as_ref(), cx);
    // Or a selection over the reply would take these words twice.
    let view = link_click(window, cx, view).selectable(false);
    let bar = h_flex()
        .w_full()
        .gap_1()
        .pl_3()
        .pr_1()
        .py_0p5()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(div().flex_1().child("markdown"))
        .child(toggle(fence.key, true))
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
    use gpui_kit::base::{TestSupportExt as _, TextSelection};
    use gpui_kit::component::text::TextViewState;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AppContext as _, Context, Entity, InteractiveElement as _, Render, VisualTestContext,
        point, px,
    };
    use gpui_kit::{Modifiers, MouseButton};

    struct Reply(Entity<TextViewState>);
    impl Render for Reply {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .id("reply")
                .test_support()
                .w(px(400.))
                // An earlier message: a selection from it goes on into the reply.
                .child(TextView::markdown("earlier", "earlier").selectable(true))
                .child(assistant_markdown(&self.0, cx))
        }
    }

    fn reply<'a>(cx: &'a mut gpui_kit::TestAppContext, text: &str) -> &'a mut VisualTestContext {
        cx.update(gpui_kit::init);
        let (_, view) = cx.add_window_view(|window, cx| {
            let reply = cx.new(|cx| Reply(cx.new(|cx| TextViewState::markdown(text, cx))));
            Root::new(reply, window, cx)
        });
        view.run_until_parked();
        view
    }

    fn click(view: &mut VisualTestContext, id: &'static str) {
        view.update(|window, app| {
            window.render_frame(app);
            window.click(id, app);
        });
        view.run_until_parked();
    }

    fn copied(view: &mut VisualTestContext) -> String {
        view.update(|_, app| app.read_from_clipboard().unwrap().text().unwrap())
    }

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
        let view = reply(cx, "```md\n# Flipped\n```");
        let rendered = |view: &mut VisualTestContext| {
            view.update(|_, app| !lock(&app.global::<Switches>().fences).rendered.is_empty())
        };
        assert!(!rendered(view));
        click(view, "markdown-view");
        assert!(rendered(view), "parsed as rendered");
        click(view, "markdown-view");
        assert!(!rendered(view), "back to source");
    }

    #[gpui_kit::test]
    fn a_selection_over_a_markdown_block_takes_it_once(cx: &mut gpui_kit::TestAppContext) {
        let view = reply(cx, "before\n\n```md\n# Selected\n```\n\nafter");
        for shown in ["as source", "rendered"] {
            let bounds = view.update(|window, app| {
                window.render_frame(app);
                window.find("reply").bounds()
            });
            let by = point(px(1.), px(1.));
            let (from, to) = (bounds.origin + by, bounds.bottom_right() - by);
            let none = Modifiers::default();
            view.simulate_mouse_down(from, MouseButton::Left, none);
            for at in [from + by, to, to] {
                view.update(|window, app| window.draw(app).clear(app));
                view.simulate_mouse_move(at, MouseButton::Left, none);
            }
            view.simulate_mouse_up(to, MouseButton::Left, none);
            view.update(|window, app| window.draw(app).clear(app));
            let copied = view.update(|window, app| TextSelection::selected_text(window, app));
            assert_eq!(copied.matches("Selected").count(), 1, "{shown}: {copied:?}");
            let at = |word| copied.find(word).unwrap_or_else(|| panic!("{copied:?}"));
            assert!(at("earlier") < at("before"), "{shown}: {copied:?}");
            assert!(at("before") < at("Selected") && at("Selected") < at("after"));
            click(view, "markdown-view");
        }
    }

    #[gpui_kit::test]
    fn a_markdown_block_of_a_list_keeps_its_own_words(cx: &mut gpui_kit::TestAppContext) {
        let view = reply(cx, "1. one\n\n   ```md\n   # Listed\n\n   - a\n   ```\n");
        for shown in ["as source", "rendered"] {
            click(view, "copy");
            assert_eq!(copied(view), "# Listed\n\n- a", "{shown}");
            click(view, "markdown-view");
        }
    }

    #[gpui_kit::test]
    fn find_marks_a_markdown_block_and_shows_its_source(cx: &mut gpui_kit::TestAppContext) {
        use crate::workspace::shortcuts::tests::window_with_chats;
        use crate::workspace::{Item, ItemKind, ItemStatus, upsert};
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, _, app| {
            owner.update(app, |this, cx| {
                let open = this.open.as_mut().unwrap();
                let changed = upsert(
                    &mut open.items,
                    Item {
                        id: perihelion_core::ItemId::generate(),
                        thread_id: ids[0].clone(),
                        run_id: None,
                        run_ordinal: 0,
                        session_id: None,
                        kind: ItemKind::AssistantMessage,
                        text: "```md\n# The needle\n```".into(),
                        detail: None,
                        status: ItemStatus::Completed,
                        run_status: None,
                        created_at: 1,
                    },
                );
                open.transcript.changed(changed);
                cx.notify();
            });
        })
        .unwrap();
        let draw = |cx: &mut gpui_kit::TestAppContext| {
            for _ in 0..3 {
                cx.run_until_parked();
                cx.update_window(window, |_, window, app| window.render_frame(app))
                    .unwrap();
            }
        };
        let rendered = |cx: &mut gpui_kit::TestAppContext| {
            cx.read(|app| !lock(&app.global::<Switches>().fences).rendered.is_empty())
        };
        draw(cx);
        cx.update_window(window, |_, window, app| window.click("markdown-view", app))
            .unwrap();
        draw(cx);
        assert!(rendered(cx));
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                this.open_thread_find(window, cx);
                this.find_typed("needle", window, cx);
            });
        })
        .unwrap();
        draw(cx);
        assert!(!rendered(cx), "a match shows the source it is in");
    }
}
