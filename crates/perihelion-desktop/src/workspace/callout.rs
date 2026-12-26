//! The boxes of GitHub's alerts and of `★ Insight` blocks in a reply.

use crate::theme;
use gpui_kit::assets::IconName;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::text::MarkdownExtensions;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::{App, Div, Hsla, ParentElement as _, Styled as _, px};
use perihelion_engine::CALLOUTS;

/// Teaches a Markdown view to draw the quotes that open with `[!name]`.
pub(super) fn extend(extensions: MarkdownExtensions) -> MarkdownExtensions {
    CALLOUTS.into_iter().fold(extensions, |extensions, name| {
        extensions.block_surface(name, move |_, cx| callout(name, cx))
    })
}

fn callout(name: &str, cx: &App) -> Div {
    let palette = theme::palette(cx);
    let (label, icon, color): (_, _, Hsla) = match name {
        "note" => ("Note", IconName::Info, cx.theme().blue),
        "tip" => ("Tip", IconName::Lightbulb, palette.added),
        "important" => (
            "Important",
            IconName::MessageSquareWarning,
            cx.theme().magenta,
        ),
        "warning" => ("Warning", IconName::TriangleAlert, palette.warning),
        "caution" => ("Caution", IconName::OctagonAlert, palette.removed),
        _ => ("Insight", IconName::Star, palette.info),
    };
    v_flex()
        .my_1()
        .pl_3()
        .border_l_2()
        .border_color(color)
        .child(
            h_flex()
                .gap_1p5()
                .font_medium()
                .text_color(color)
                .child(Icon::new(icon).with_size(px(14.)))
                .child(label),
        )
}

#[cfg(test)]
mod tests {
    use crate::workspace::assistant_markdown;
    use gpui_kit::component::text::TextViewState;
    use gpui_kit::{
        AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
        Window, div, px,
    };

    #[gpui_kit::test]
    fn alerts_and_insights_are_drawn_as_callouts(cx: &mut gpui_kit::TestAppContext) {
        struct Reply(Entity<TextViewState>);
        impl Render for Reply {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div().w(px(400.)).child(assistant_markdown(&self.0, cx))
            }
        }
        cx.update(gpui_kit::init);
        let source = "> [!WARNING]\n> mind this\n\n★ Insight ───\nwhy\n───";
        let text = perihelion_engine::reply_markdown(source).into_owned();
        let (reply, view) =
            cx.add_window_view(|_, cx| Reply(cx.new(|cx| TextViewState::markdown(&text, cx))));
        view.run_until_parked();
        view.update(|_, app| {
            let shown = reply.read(app).0.read(app).rendered_text();
            let shown = shown.as_str();
            assert!(
                shown.contains("mind this") && shown.contains("why"),
                "{shown:?}"
            );
            assert!(!shown.contains("[!"), "{shown:?}");
        });
    }
}
