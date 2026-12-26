//! Sound of a browser tab of the right panel: the speaker on the tab and "Mute
//! tab" in its menu, as in T3 Code.

use super::right_panel::Surface;
use super::*;
use crate::browser_view::BrowserView;
use crate::menus::Entry;

impl Workspace {
    fn tab_page(&self, tab: Surface) -> Option<&Entity<BrowserView>> {
        match tab {
            Surface::Browser => self.browser.as_ref().map(|(view, _)| view),
            Surface::AgentBrowser(slot) => {
                let thread = self.open.as_ref()?.thread.id.clone();
                self.agent_browsers.view(&(thread, slot))
            }
            _ => None,
        }
    }

    /// "Mute tab" or "Unmute tab" for a tab that shows a page.
    pub(super) fn mute_entry(&self, tab: Surface, cx: &App) -> Option<Entry> {
        if !matches!(tab, Surface::Browser | Surface::AgentBrowser(_)) {
            return None;
        }
        let page = self.tab_page(tab);
        let muted = page.is_some_and(|page| page.read(cx).muted());
        let entry = Entry::new(if muted { "Unmute tab" } else { "Mute tab" });
        Some(
            match page.filter(|page| page.read(cx).can_mute()).cloned() {
                Some(page) => entry.run(move |_, cx| {
                    page.update(cx, |page, cx| page.set_muted(!muted, cx));
                }),
                None => entry.disabled(true),
            },
        )
    }

    /// The speaker of a tab whose page plays sound, which mutes and unmutes it.
    pub(super) fn tab_speaker(
        &self,
        tab: Surface,
        title: &str,
        cx: &mut Context<Self>,
    ) -> Option<Button> {
        let page = self.tab_page(tab)?.clone();
        if !page.read(cx).playing_sound() {
            return None;
        }
        let muted = page.read(cx).muted();
        let (icon, word) = if muted {
            (IconName::VolumeOff, "Unmute")
        } else {
            (IconName::Volume2, "Mute")
        };
        Some(
            Button::new(SharedString::from(format!("panel-tab-mute-{}", tab.id())))
                .ghost()
                .xsmall()
                .flex_none()
                .size(px(16.))
                .icon(Icon::new(icon).size(px(12.)))
                .accessibility_label(format!("{word} {title}"))
                .tooltip(format!("{word} tab"))
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.stop_propagation();
                    page.update(cx, |page, cx| page.set_muted(!muted, cx));
                })),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn a_tab_that_plays_sound_is_muted_from_its_speaker_and_its_menu(cx: &mut TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_surface(Surface::Browser, window, cx)
            });
            window.render_frame(app);
            assert!(window.try_find("panel-tab-mute-browser").is_none());
            let page = owner.read(app).browser.as_ref().unwrap().0.clone();
            let outline = |app: &mut App| {
                owner.update(app, |view, cx| {
                    let entity = cx.entity().downgrade();
                    crate::menus::outline(&view.tab_entries(Surface::Browser, &entity, cx))
                })
            };
            assert!(outline(app).contains(&"Mute tab (off)".to_owned()));

            page.update(app, |page, cx| page.pretend_sound(true, cx));
            window.render_frame(app);
            assert!(outline(app).contains(&"Mute tab".to_owned()));
            window.click("panel-tab-mute-browser", app);
            window.render_frame(app);
            assert!(page.read(app).muted());
            assert!(outline(app).contains(&"Unmute tab".to_owned()));
            window.click("panel-tab-mute-browser", app);
            assert!(!page.read(app).muted());
        })
        .unwrap();
    }
}
