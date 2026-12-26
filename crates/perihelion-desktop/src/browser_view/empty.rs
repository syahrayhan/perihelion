//! The empty tab, as T3 Code's: the addresses used before and the servers this chat runs.

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, button::ButtonVariants as _, h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, Context, IntoElement as _, ParentElement as _, SharedString, Styled as _,
    assets::IconName, div, px,
};
use perihelion_engine::HistoryEntry;

use super::{BrowserEvent, BrowserView};
use crate::motion::Button;

/// Recent addresses shown, as T3 Code.
const SHOWN: usize = 8;

/// What the pane offers while it shows no page.
#[derive(Clone, Default, PartialEq)]
pub(crate) struct Suggestions {
    /// Newest first.
    pub(crate) recents: Vec<HistoryEntry>,
    /// A process name and the port it listens on.
    pub(crate) servers: Vec<(String, u16)>,
}

/// An address as the list names it: without its scheme, and without a bare `/`.
fn label(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    match rest.find(['/', '?', '#']) {
        Some(at) if &rest[at..] == "/" => rest[..at].to_owned(),
        _ => rest.to_owned(),
    }
}

impl BrowserView {
    pub(crate) fn set_suggestions(&mut self, suggestions: Suggestions, cx: &mut Context<Self>) {
        if self.suggestions != suggestions {
            self.suggestions = suggestions;
            cx.notify();
        }
    }

    /// Opens an address the user picked or typed.
    pub(super) fn visit(&mut self, url: String, cx: &mut Context<Self>) {
        self.declined = 0;
        self.navigate(url.clone(), cx);
        cx.emit(BrowserEvent::Navigated(url.clone()));
        if self.agent.is_none() {
            cx.emit(BrowserEvent::Visited(url));
        }
    }

    pub(super) fn render_suggestions(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Suggestions { recents, servers } = &self.suggestions;
        if recents.is_empty() && servers.is_empty() {
            return None;
        }
        let muted = cx.theme().muted_foreground;
        let heading = |text: &'static str| {
            div()
                .text_xs()
                .text_color(muted)
                .child(text)
                .into_any_element()
        };
        let row = |id: SharedString, title: String, detail: String| {
            let name = SharedString::from(format!("{title}, {detail}"));
            Button::new(id)
                .ghost()
                .small()
                .flex_1()
                .min_w_0()
                .h_auto()
                .accessibility_label(name)
                .child(
                    v_flex()
                        .w_full()
                        .min_w_0()
                        .py_1()
                        .items_start()
                        .child(div().w_full().truncate().text_sm().child(title))
                        .child(
                            div()
                                .w_full()
                                .truncate()
                                .text_xs()
                                .text_color(muted)
                                .child(detail),
                        ),
                )
        };
        let now = perihelion_core::now_ms() as u64;
        let mut list = v_flex().w_full().max_w(px(420.)).gap_1().text_left();
        if !recents.is_empty() {
            list = list.child(heading("Recently used"));
        }
        for (index, entry) in recents.iter().take(SHOWN).enumerate() {
            let label = label(&entry.url);
            let age = crate::review_view::relative_age(now, entry.visited_ms as u64);
            let (title, detail) = match &entry.title {
                Some(title) => (title.clone(), format!("{label} · {age}")),
                None => (label.clone(), age),
            };
            let (open, forget) = (entry.url.clone(), entry.url.clone());
            list = list.child(
                h_flex()
                    .gap_1()
                    .child(
                        row(format!("browser-recent-{index}").into(), title, detail).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.visit(open.clone(), cx);
                            }),
                        ),
                    )
                    .child(
                        Button::new(SharedString::from(format!("browser-forget-{index}")))
                            .ghost()
                            .xsmall()
                            .icon(IconName::X)
                            .accessibility_label(format!("Remove {label} from history"))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(BrowserEvent::Forget(forget.clone()));
                            })),
                    ),
            );
        }
        if !servers.is_empty() {
            list = list.child(heading("Local servers"));
            for (name, port) in servers {
                let (port, name) = (*port, name.clone());
                let title = if name.is_empty() {
                    "Listening".to_owned()
                } else {
                    name
                };
                list = list.child(
                    h_flex().child(
                        row(
                            format!("browser-server-{port}").into(),
                            title,
                            format!("localhost:{port}"),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.visit(format!("http://localhost:{port}"), cx);
                        })),
                    ),
                );
            }
            list = list.child(heading(
                "Select a live local server to open it in this browser tab.",
            ));
        }
        Some(list.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_named_without_its_scheme() {
        assert_eq!(label("https://example.com/"), "example.com");
        assert_eq!(label("http://localhost:3000/a?b#c"), "localhost:3000/a?b#c");
        assert_eq!(label("https://example.com/?q=1"), "example.com/?q=1");
    }
}
