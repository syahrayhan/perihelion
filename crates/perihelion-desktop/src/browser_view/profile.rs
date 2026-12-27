//! Which profile the pane's page uses, and choosing another.

use std::collections::HashMap;
use std::time::Duration;

use gpui_kit::component::{ActiveTheme as _, Sizable as _, button::ButtonVariants as _, v_flex};
use gpui_kit::{
    AnyElement, App, Context, Global, InteractiveElement as _, IntoElement as _,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Task, Window,
    assets::IconName, div, px,
};
use perihelion_engine::{AppSettings, BrowserProfile, DEFAULT_PROFILE};

use super::BrowserView;
use crate::motion::Button;

#[derive(Default)]
pub(super) struct Profiles {
    /// Every profile, as the settings list them.
    list: Vec<BrowserProfile>,
    /// The page's one; empty until the settings are applied.
    current: String,
    /// The one picked in the toolbar, over the default.
    chosen: Option<String>,
    picking: bool,
}

impl Profiles {
    pub(super) fn current(&self) -> &str {
        match self.current.as_str() {
            "" => DEFAULT_PROFILE,
            current => current,
        }
    }

    fn name(&self) -> &str {
        self.list
            .iter()
            .find(|profile| profile.id == self.current())
            .map_or("Default", |profile| profile.name.as_str())
    }
}

/// How long a cleared profile is left without a page: its store has to go first, and a page
/// made at once keeps it, with the certificates WebKit trusted in it. 0.3 s was enough.
const STORE_GONE: Duration = Duration::from_secs(1);

/// Cleared profiles whose store is still going: no view makes a page in one.
#[derive(Default)]
pub(crate) struct StoresGoing(HashMap<String, Task<()>>);

impl Global for StoresGoing {}

/// Starts the wait after `id`'s data was deleted. Clearing a profile's cookies is to end the
/// trust in its certificates. WebKit keeps that for as long as a page holds the profile's
/// store, an agent's page too, so every view drops its page and none is made for a moment.
/// The default profile's store never goes: there the trust lasts until the app quits.
pub(crate) fn profile_cleared(id: &str, cx: &mut App) {
    cx.default_global::<super::asks::Consent>().forget(id);
    if id == DEFAULT_PROFILE {
        // Tells the views: one may hold a camera that was just forgotten.
        cx.default_global::<StoresGoing>();
        return;
    }
    let gone = cx.spawn({
        let id = id.to_owned();
        async move |cx| {
            cx.background_executor().timer(STORE_GONE).await;
            cx.update(|cx| cx.default_global::<StoresGoing>().0.remove(&id));
        }
    });
    cx.default_global::<StoresGoing>()
        .0
        .insert(id.to_owned(), gone);
}

impl BrowserView {
    /// Whether this view's profile is one whose store is still going.
    pub(super) fn store_going(&self, cx: &App) -> bool {
        cx.try_global::<StoresGoing>()
            .is_some_and(|going| going.0.contains_key(self.profiles.current()))
    }

    /// Drops the page of a profile being cleared, and makes an agent's anew after the wait:
    /// its tab may not be drawn, which is when a page is otherwise made.
    pub(super) fn stores_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The default's store stays, so its page is dropped for its grant alone.
        if self.store_going(cx) || self.outlived_grant(cx) {
            self.use_profile(self.profiles.current().to_owned(), cx);
            // The address is loaded again, which an agent's request waits for.
            self.loading = self.agent.is_some() && self.url.is_some();
        } else if self.agent.is_some() {
            #[cfg(target_os = "macos")]
            {
                self.ensure_page(window, cx);
                self.sync_page(cx);
                self.sync_hidden(cx);
            }
            #[cfg(not(target_os = "macos"))]
            let _ = window;
        }
        cx.notify();
    }

    pub(crate) fn profile(&self) -> &str {
        self.profiles.current()
    }

    /// A page keeps the profile it opened in; a removed one is left at once. Without a page,
    /// the default applies unless one was picked here.
    pub(super) fn follow_profiles(&mut self, settings: &AppSettings, cx: &mut Context<Self>) {
        let list = settings.browser_profile_list();
        if self.profiles.list != list {
            self.profiles.list = list;
            cx.notify();
        }
        let exists = |id: &str| self.profiles.list.iter().any(|profile| profile.id == id);
        if self
            .profiles
            .chosen
            .as_deref()
            .is_some_and(|id| !exists(id))
        {
            self.profiles.chosen = None;
        }
        let current = self.profiles.current().to_owned();
        let wanted = match &self.profiles.chosen {
            Some(chosen) => chosen.clone(),
            None if self.has_page() && exists(&current) => current.clone(),
            None => settings.browser_default_profile_id().to_owned(),
        };
        if wanted != current {
            self.use_profile(wanted, cx);
        } else {
            self.profiles.current = current;
        }
    }

    fn has_page(&self) -> bool {
        #[cfg(target_os = "macos")]
        return self.page.is_some();
        #[cfg(not(target_os = "macos"))]
        false
    }

    /// A web view's store is fixed when it is made, so the next render makes a new one.
    fn use_profile(&mut self, id: String, cx: &mut Context<Self>) {
        self.reset_element_pick(cx);
        self.pause_visual_review();
        self.drop_page(cx);
        self.profiles.current = id;
        self.page_error = None;
        self.failure = None;
        // An agent that waits for its page goes on waiting for the new one.
        self.loading = self.agent.is_some() && self.url.is_some();
        self.errors.clear();
        cx.notify();
    }

    /// Ends the web view and what hangs on it; the next render makes a new one.
    pub(super) fn drop_page(&mut self, cx: &mut Context<Self>) {
        self.asks.drop_all();
        self._departure = gpui_kit::Task::ready(());
        #[cfg(target_os = "macos")]
        {
            self.stop_recording(cx);
            self.mirror_dressed.set(false);
            self.page = None;
            self.panel_guard = None;
            self.navigation_guard = None;
            self.window_guard = None;
            self.requested = None;
            self.find = None;
        }
        self.forget_audio(cx);
    }

    pub(crate) fn choose_profile(&mut self, id: String, cx: &mut Context<Self>) {
        self.profiles.picking = false;
        self.profiles.chosen = Some(id.clone());
        if id != self.profiles.current() {
            self.use_profile(id, cx);
        }
        cx.notify();
    }

    /// Named once it is not Default, as T3 Code badges a tab outside the default profile.
    pub(super) fn profile_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let name = self.profiles.name().to_owned();
        let button = Button::new("browser-profile")
            .ghost()
            .xsmall()
            .icon(IconName::User)
            .accessibility_label(SharedString::from(format!("Browser profile: {name}")))
            .toggled(self.profiles.picking)
            .on_click(cx.listener(|this, _, _, cx| {
                this.profiles.picking = !this.profiles.picking;
                cx.notify();
            }));
        match self.profiles.current() {
            DEFAULT_PROFILE => button,
            _ => button.label(name),
        }
        .into_any_element()
    }

    /// The list sits in the pane, not in a menu: the native page draws over menus.
    pub(super) fn render_profile_list(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.profiles.picking {
            return None;
        }
        let current = self.profiles.current().to_owned();
        Some(
            v_flex()
                .id("browser-profile-list")
                .max_h(px(220.))
                .overflow_y_scroll()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .px_3()
                        .py_1()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("Open browser in a profile"),
                )
                .children(self.profiles.list.iter().map(|profile| {
                    let id = profile.id.clone();
                    Button::new(SharedString::from(format!("browser-profile-{id}")))
                        .ghost()
                        .xsmall()
                        .w_full()
                        .flex_none()
                        .toggled(id == current)
                        .label(profile.name.clone())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.choose_profile(id.clone(), cx);
                        }))
                }))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, Entity, TestAppContext, WindowHandle, base::Root, size};

    #[gpui_kit::test]
    fn the_pane_follows_the_default_profile_and_leaves_a_removed_one(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let mut owner = None;
        let frame = cx.open_window(size(px(700.), px(500.)), |window, app| {
            let view = app.new(|cx| BrowserView::new(window, cx));
            owner = Some(view.clone());
            Root::new(view, window, app)
        });
        let view = owner.unwrap();
        let mut settings = AppSettings::default();
        let work = settings.add_browser_profile("Work").unwrap();
        let play = settings.add_browser_profile("Play").unwrap();
        cx.update_window(frame.into(), |_, window, app| {
            view.update(app, |view, cx| view.apply_settings(&settings, cx));
            assert_eq!(view.read(app).profiles.current(), DEFAULT_PROFILE);
            settings.browser_default_profile = work.clone();
            view.update(app, |view, cx| view.apply_settings(&settings, cx));
            assert_eq!(view.read(app).profiles.current(), work);

            window.render_frame(app);
            window.click("browser-profile", app);
            window.render_frame(app);
            window.click(SharedString::from(format!("browser-profile-{play}")), app);
            assert_eq!(view.read(app).profiles.current(), play);
            // A pick stays over the default until its profile is removed.
            view.update(app, |view, cx| view.apply_settings(&settings, cx));
            assert_eq!(view.read(app).profiles.current(), play);
            settings.remove_browser_profile(&play);
            view.update(app, |view, cx| view.apply_settings(&settings, cx));
            assert_eq!(view.read(app).profiles.current(), work);
        })
        .unwrap();
    }

    /// A window that draws no tab, as an agent's tab off screen is not drawn.
    struct Nothing;

    impl gpui_kit::Render for Nothing {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui_kit::IntoElement {
            div()
        }
    }

    #[gpui_kit::test]
    fn a_cleared_profile_has_no_page_in_any_view_for_a_moment(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let mut settings = AppSettings::default();
        let work = settings.add_browser_profile("Work").unwrap();
        settings.browser_default_profile = work.clone();
        let open = |cx: &mut TestAppContext, settings: &AppSettings| {
            let mut owner = None;
            let frame = cx.open_window(size(px(700.), px(500.)), |window, app| {
                let view = app.new(|cx| BrowserView::new(window, cx));
                view.update(app, |view, cx| {
                    view.for_agent();
                    view.apply_settings(settings, cx);
                });
                owner = Some(view.clone());
                Root::new(app.new(|_| Nothing), window, app)
            });
            (owner.unwrap(), frame)
        };
        let load = |cx: &mut TestAppContext,
                    (view, frame): &(Entity<BrowserView>, WindowHandle<Root>)| {
            cx.update_window((*frame).into(), |_, window, app| {
                view.update(app, |view, cx| {
                    view.agent_load("https://a.invalid/".into(), window, cx)
                });
            })
            .unwrap();
            cx.run_until_parked();
        };
        let held = |cx: &mut TestAppContext,
                    (view, _): &(Entity<BrowserView>, WindowHandle<Root>)| {
            cx.read(|app| {
                let view = view.read(app);
                (
                    view.store_going(app),
                    view.loading(),
                    view.page_error.is_some(),
                )
            })
        };
        let old = open(cx, &settings);
        cx.update(|app| profile_cleared(DEFAULT_PROFILE, app));
        assert!(!held(cx, &old).0, "the default's store never goes");
        cx.update(|app| profile_cleared(&work, app));
        cx.run_until_parked();
        // A tab opened during the wait waits too, and neither says it has loaded.
        let new = open(cx, &settings);
        for tab in [&old, &new] {
            load(cx, tab);
            assert_eq!(held(cx, tab), (true, true, false));
        }
        cx.executor().advance_clock(STORE_GONE);
        cx.run_until_parked();
        // The page is asked for without the tab being drawn; a test window can give none.
        for tab in [&old, &new] {
            let (going, _, tried) = held(cx, tab);
            assert!(!going && tried);
        }
    }
}
