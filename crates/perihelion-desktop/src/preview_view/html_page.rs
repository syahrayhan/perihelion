//! An HTML file of the file viewer shown as a page, in a web view closed off as
//! a visual's is (`browser_view::visual_page`). What it may load is
//! [`PageFolder`]'s to say.
//!
//! A native view draws above GPUI and stays where it was last put, so after
//! every frame [`sweep`] hides each page that the frame did not paint, or that
//! something has to show above.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, Global, InteractiveElement as _,
    IntoElement as _, ParentElement as _, StatefulInteractiveElement as _, Styled as _, Task,
    WeakEntity, Window, canvas, div,
};
use gpui_webview::{WebView, WebViewHandle};
use objc2::rc::Retained;
use perihelion_engine::{PageEvent, PageFolder};

use super::PreviewView;
use crate::browser_view::file_page::{self, TopGuard};
use crate::browser_view::visual_page::{self, Hardened, VisualMessage};
use crate::theme::Palette;

/// The page of one reading of the file.
pub(super) struct HtmlPage {
    revision: u64,
    /// `None` when it can't be shown; the static view shows instead.
    shown: Option<Shown>,
}

struct Shown {
    view: Entity<WebView>,
    /// Set by every frame that paints the page.
    painted: Rc<Cell<bool>>,
    /// A web link the user clicked in the page, waiting for their yes.
    link: Option<String>,
    _top: Retained<TopGuard>,
    _held: Hardened,
    _heard: Task<()>,
}

/// The question that is open keeps its address until it is answered, so no later link
/// takes its place under the user's click.
fn ask(open: &mut Option<String>, link: String) {
    open.get_or_insert(link);
}

#[derive(Default)]
struct Pages(Vec<(WeakEntity<WebView>, Rc<Cell<bool>>, bool)>);

impl Global for Pages {}

/// Shows the pages the last frame painted and hides the rest. `covered` is for
/// the pages of the panel, `dialog_covered` for those of a dialog.
pub(crate) fn sweep(covered: bool, dialog_covered: bool, cx: &mut App) {
    if !cx.has_global::<Pages>() {
        return;
    }
    let pages = std::mem::take(&mut cx.global_mut::<Pages>().0);
    let mut live = Vec::with_capacity(pages.len());
    for (view, painted, dialog) in pages {
        let Some(page) = view.upgrade() else {
            continue;
        };
        let under = if dialog { dialog_covered } else { covered };
        let show = painted.replace(false) && !under;
        page.update(cx, |page, cx| {
            if page.visible() != show {
                if show {
                    page.show()
                } else {
                    page.hide()
                }
                cx.notify();
            }
        });
        live.push((view, painted, dialog));
    }
    cx.global_mut::<Pages>().0 = live;
}

impl PreviewView {
    /// The page in place of the static view, or `None` where it can't be shown.
    pub(super) fn html_page(
        &mut self,
        palette: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !matches!(self.content, super::Content::Html(_)) {
            self.page = None;
            return None;
        }
        let folder = self.folder.clone()?;
        if self.page.as_ref().map(|page| page.revision) != Some(self.revision) {
            // The old page ends before the new one starts.
            self.page = None;
            self.page = Some(HtmlPage {
                revision: self.revision,
                shown: self
                    .start_page(folder, window, cx)
                    .map_err(|error| log::warn!("showing an HTML file: {error}"))
                    .ok(),
            });
        }
        let shown = self.page.as_ref()?.shown.as_ref()?;
        let zoom = f64::from(crate::zoom::factor());
        if (shown.view.read(cx).zoom() - zoom).abs() > 0.001 {
            let _ = shown.view.read(cx).set_zoom(zoom);
        }
        let painted = shown.painted.clone();
        Some(
            v_flex()
                .id("preview-html-page")
                .size_full()
                .children(shown.link.clone().map(|link| {
                    h_flex()
                        .gap_2()
                        .px_3()
                        .py_1()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(
                            // Whole: what is shown is what opens.
                            div()
                                .id("preview-html-link-address")
                                .flex_1()
                                .min_w_0()
                                .max_h_24()
                                .overflow_y_scroll()
                                .text_xs()
                                .text_color(palette.text_secondary)
                                .child(format!("Open {link}?")),
                        )
                        .child(
                            Button::new("preview-html-link-open")
                                .primary()
                                .xsmall()
                                .label("Open link")
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.answer_link(true, cx)),
                                ),
                        )
                        .child(
                            Button::new("preview-html-link-dismiss")
                                .ghost()
                                .xsmall()
                                .label("Dismiss")
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.answer_link(false, cx)),
                                ),
                        )
                }))
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .child(shown.view.clone())
                        .child(
                            canvas(move |_, _, _| painted.set(true), |_, _, _, _| {})
                                .absolute()
                                .size_full(),
                        ),
                )
                .into_any_element(),
        )
    }

    fn start_page(
        &mut self,
        folder: PageFolder,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Shown, String> {
        let (messages, heard) = async_channel::bounded(16);
        let address = folder.url();
        let crashed = messages.clone();
        let builder = file_page::builder(folder, move || {
            let _ = crashed.try_send(VisualMessage::Crashed);
        });
        let view = WebView::build(builder, window, cx).map_err(|error| error.to_string())?;
        let top = file_page::guard(view.handle().raw(), move |link| {
            let _ = messages.try_send(VisualMessage::Page(PageEvent::Link(link)));
        })
        .ok_or("the page's navigation can't be held")?;
        let held = visual_page::harden(
            view.handle(),
            WebViewHandle::raw,
            cx.theme().is_dark(),
            move |page| page.load_url(&address),
        )?;
        let view = cx.new(|_| view);
        let painted = Rc::new(Cell::new(false));
        cx.default_global::<Pages>()
            .0
            .push((view.downgrade(), painted.clone(), self.in_dialog));
        let _heard = cx.spawn(async move |this, cx| {
            while let Ok(message) = heard.recv().await {
                let told = this.update(cx, |this, cx| {
                    let Some(page) = this.page.as_mut() else {
                        return;
                    };
                    match message {
                        VisualMessage::Page(PageEvent::Link(link)) => {
                            if let Some(shown) = page.shown.as_mut() {
                                ask(&mut shown.link, link);
                            }
                        }
                        VisualMessage::Crashed => {
                            page.shown = None;
                            this.status = Some("The page stopped working.".into());
                        }
                        VisualMessage::Page(_) => return,
                    }
                    cx.notify();
                });
                if told.is_err() {
                    break;
                }
            }
        });
        Ok(Shown {
            view,
            painted,
            link: None,
            _top: top,
            _held: held,
            _heard,
        })
    }

    fn answer_link(&mut self, open: bool, cx: &mut Context<Self>) {
        let link = (self.page.as_mut())
            .and_then(|page| page.shown.as_mut())
            .and_then(|shown| shown.link.take());
        if let Some(link) = link.filter(|_| open)
            && let Err(reason) = crate::links::open_url(&link, cx)
        {
            self.status = Some(reason);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_open_question_keeps_its_address() {
        let mut open = None;
        ask(&mut open, "https://example.com/a".into());
        ask(&mut open, "https://elsewhere.example/b".into());
        assert_eq!(open.as_deref(), Some("https://example.com/a"));
    }
}
