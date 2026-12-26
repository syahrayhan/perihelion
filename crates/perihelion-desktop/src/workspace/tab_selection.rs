//! Several tabs of the right panel selected at once, as in T3 Code: Shift-click
//! takes every tab from the one on show to the one clicked, Escape lets them go,
//! and the tab menu closes them or a drag moves them together.

use super::right_panel::Surface;
use super::*;

impl Workspace {
    /// The selected tabs, in the strip's order; empty without a selection.
    pub(super) fn selected_tabs(&self) -> Vec<Surface> {
        let (Some(open), Some(tabs), Some((thread, anchor, end))) =
            (&self.open, self.shown_tabs(), &self.right.selection)
        else {
            return Vec::new();
        };
        // Showing another tab ends a selection.
        if *thread != open.thread.id || tabs.active != Some(*anchor) {
            return Vec::new();
        }
        let place = |tab: &Surface| tabs.all.iter().position(|other| other == tab);
        match (place(anchor), place(end)) {
            (Some(from), Some(to)) => tabs.all[from.min(to)..=from.max(to)].to_vec(),
            _ => Vec::new(),
        }
    }

    /// Shift-click on `tab`. The tab on show stays on show and takes the keyboard.
    pub(super) fn select_tabs_to(
        &mut self,
        tab: Surface,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(open), Some(active)) = (&self.open, self.surface()) else {
            return;
        };
        self.right.selection = (tab != active).then(|| (open.thread.id.clone(), active, tab));
        self.focus_tab(active, window, cx);
        cx.notify();
    }

    /// Closes the selected tabs, if there are any.
    pub(super) fn close_selected_tabs(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let selected = self.selected_tabs();
        if selected.is_empty() {
            return false;
        }
        self.right.selection = None;
        self.close_surfaces(|tab| !selected.contains(&tab), window, cx);
        true
    }

    /// A tab dropped on `target`: the whole selection when it is part of one.
    pub(super) fn drop_tab(&mut self, moved: Surface, target: Surface, cx: &mut Context<Self>) {
        let selected = self.selected_tabs();
        let moving = if selected.contains(&moved) {
            selected
        } else {
            self.right.selection = None;
            vec![moved]
        };
        if let Some(tabs) = self.tabs_mut() {
            tabs.move_to(&moving, target);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{Modifiers, TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn shift_click_selects_a_range_that_closes_and_moves_as_one(cx: &mut TestAppContext) {
        use Surface::*;
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                for surface in [Files, Device(1), Subagents, Linked] {
                    view.open_surface(surface, window, cx);
                }
                view.open_surface(Device(1), window, cx);
            });
            window.render_frame(app);
            let shift = |window: &mut Window, app: &mut App, id: &'static str| {
                window.set_modifiers(Modifiers::shift());
                window.click(id, app);
                window.set_modifiers(Modifiers::none());
                window.render_frame(app);
            };
            let order = |app: &App| owner.read(app).shown_tabs().unwrap().all.clone();
            let selected = |app: &App| owner.read(app).selected_tabs();

            shift(window, app, "panel-tab-linked-items");
            assert_eq!(selected(app), [Device(1), Subagents, Linked]);
            assert_eq!(owner.read(app).surface(), Some(Device(1)));
            window.press("escape", app);
            window.render_frame(app);
            assert!(selected(app).is_empty());

            shift(window, app, "panel-tab-subagents");
            assert_eq!(selected(app), [Device(1), Subagents]);
            window.drag_to("panel-tab-subagents", "panel-tab-files", app);
            window.render_frame(app);
            assert_eq!(order(app), [Device(1), Subagents, Files, Linked]);
            assert_eq!(selected(app), [Device(1), Subagents]);

            owner.update(app, |view, cx| {
                let entity = cx.entity().downgrade();
                let rows = view.tab_entries(Subagents, &entity, cx);
                assert_eq!(crate::menus::outline(&rows)[0], "Close selected tabs");
                let rows = view.tab_entries(Files, &entity, cx);
                assert_eq!(crate::menus::outline(&rows)[0], "Close");
                view.close_tab(window, cx);
            });
            window.render_frame(app);
            assert_eq!(order(app), [Files, Linked]);

            // Showing another tab lets a selection go.
            shift(window, app, "panel-tab-linked-items");
            window.click("panel-tab-linked-items", app);
            window.render_frame(app);
            assert!(selected(app).is_empty());
        })
        .unwrap();
    }
}
