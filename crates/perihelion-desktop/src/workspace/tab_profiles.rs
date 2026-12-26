//! "Open browser in a profile" in the panel's launcher and its "+" menu, as in
//! T3 Code. The browser itself opens the default profile.

use super::right_panel::Surface;
use super::*;
use crate::menus::{self, Entry};

const LABEL: &str = "Open browser in a profile";

impl Workspace {
    /// The row with a submenu of profiles; `None` where there is nothing to choose.
    pub(super) fn profile_entry(&self, cx: &Context<Self>) -> Option<Entry> {
        // Elsewhere the pane has no page of its own to give a profile.
        let profiles = self.settings.browser_profile_list();
        if !cfg!(target_os = "macos") || self.open.is_none() || profiles.len() < 2 {
            return None;
        }
        let owner = cx.entity().downgrade();
        let rows = profiles.into_iter().map(|profile| {
            let owner = owner.clone();
            Entry::new(profile.name).run(move |window, cx| {
                let _ = owner.update(cx, |this, cx| {
                    this.open_browser_in_profile(profile.id.clone(), window, cx)
                });
            })
        });
        Some(
            Entry::new(LABEL)
                .icon(IconName::User)
                .children(rows.collect()),
        )
    }

    /// The launcher's arrow beside "Browser".
    pub(super) fn profile_chevron(&self, cx: &Context<Self>) -> Option<Button> {
        let rows = self.profile_entry(cx)?.children;
        let open = cx.listener(move |this, event: &gpui_kit::ClickEvent, window, cx| {
            cx.stop_propagation();
            let rows = rows.clone();
            this.open_panel_menu(
                false,
                event.position(),
                window,
                cx,
                move |menu, window, cx| menus::fill(menu, &rows, window, cx),
            );
        });
        Some(
            Button::new("surface-browser-profiles")
                .ghost()
                .xsmall()
                .icon(IconName::ChevronDown)
                .accessibility_label(LABEL)
                .tooltip(LABEL)
                .on_click(open),
        )
    }

    fn open_browser_in_profile(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.open_surface(Surface::Browser, window, cx);
        if let Some((view, _)) = &self.browser {
            view.update(cx, |view, cx| view.choose_profile(id, cx));
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn the_launcher_and_the_add_menu_open_the_browser_in_a_profile(cx: &mut TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, window, app| {
            let (work, rows) = owner.update(app, |view, cx| {
                let work = view.settings.add_browser_profile("Work").unwrap();
                view.toggle_right_panel(window, cx);
                (work, view.profile_entry(cx).unwrap().children)
            });
            window.render_frame(app);
            window.click("surface-browser-profiles", app);
            window.render_frame(app);
            assert!(owner.read(app).right.covers_browser(), "its menu is open");
            assert_eq!(owner.read(app).surface(), None, "the row was not clicked");

            let row = rows.iter().find(|row| row.label == "Work").unwrap();
            row.run.as_ref().unwrap()(window, app);
            window.render_frame(app);
            assert_eq!(owner.read(app).surface(), Some(Surface::Browser));
            let page = owner.read(app).browser.as_ref().unwrap().0.clone();
            assert_eq!(page.read(app).profile(), work);

            // A new Browser tab takes the default profile again.
            owner.update(app, |view, cx| {
                view.close_surface(Surface::Browser, window, cx);
                view.toggle_right_panel(window, cx);
            });
            window.render_frame(app);
            window.click("surface-browser", app);
            window.render_frame(app);
            assert_eq!(page.read(app).profile(), perihelion_engine::DEFAULT_PROFILE);
        })
        .unwrap();
    }
}
