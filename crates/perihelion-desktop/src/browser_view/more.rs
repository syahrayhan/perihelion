//! The pane's "more" menu, for what has no button of its own.

use gpui_kit::component::{
    Sizable as _,
    button::ButtonVariants as _,
    menu::{DropdownMenu as _, PopupMenuItem},
};
#[cfg(test)]
use gpui_kit::px;
use gpui_kit::{Context, IntoElement, assets::IconName};

use super::{BrowserView, Phase};
use crate::motion::Button;

impl BrowserView {
    /// Loads the page again without what the browser kept of it.
    fn hard_reload(&mut self, cx: &mut Context<Self>) {
        // A page that is not on show has nothing kept that "Reload" would use.
        if self.phase != Phase::Showing || self.failure.is_some() {
            return self.reload(cx);
        }
        self.user_moved();
        self.reset_element_pick(cx);
        self.pause_visual_review();
        self.errors.clear();
        #[cfg(target_os = "macos")]
        if let Some(page) = &self.page {
            use wry::WebViewExtMacOS as _;
            self.asks.leaving();
            // SAFETY: on the main thread, where the view lives.
            unsafe {
                page.read(cx).raw().webview().reloadFromOrigin();
            }
            self.loading = true;
        }
        cx.notify();
    }

    pub(super) fn more_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        let none = self.url.is_none();
        Button::new("browser-more")
            .ghost()
            .xsmall()
            .icon(IconName::Ellipsis)
            .accessibility_label("More")
            .dropdown_menu(move |menu, _, _| {
                let view = view.clone();
                menu.item(PopupMenuItem::new("Hard reload").disabled(none).on_click(
                    move |_, _, cx| {
                        let _ = view.update(cx, |view, cx| view.hard_reload(cx));
                    },
                ))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, TestAppContext, base::Root, size};

    #[gpui_kit::test]
    fn the_more_menu_reloads_past_the_cache(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let mut owner = None;
        let frame = cx.open_window(size(px(700.), px(500.)), |window, app| {
            let view = app.new(|cx| BrowserView::new(window, cx));
            owner = Some(view.clone());
            Root::new(view, window, app)
        });
        let view = owner.unwrap();
        cx.update_window(frame.into(), |_, window, app| {
            view.update(app, |view, cx| {
                view.navigate("https://a.invalid/".into(), cx);
                view.errors.push("old".into());
            });
            window.render_frame(app);
            window.click("browser-more", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            window.render_frame(app);
            let mut menu = window.within("popup-menu");
            assert!(menu.find_by_label("Hard reload").visible());
            menu.click(0usize, app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.read(|app| assert!(view.read(app).errors.is_empty()));
    }
}
