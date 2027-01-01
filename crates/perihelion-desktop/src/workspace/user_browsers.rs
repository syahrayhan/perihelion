//! The user's own browser tabs, as many per chat as T3 Code gives: each has a
//! view of its own. Tab 0 follows the worktree's app. Agents have no way to
//! them: theirs are the ones in `agent_browser`.

use super::agent_browser::Float;
use super::right_panel::Surface;
use super::*;
use crate::browser_view::{BrowserEvent, BrowserView};

/// The most browser tabs one chat can have.
pub(super) const MAX_BROWSER_TABS: u8 = 8;
/// The most web views the tabs of all chats hold at once.
const MAX_WEB_VIEWS: usize = 24;

/// A chat and the slot of one of its tabs.
type Key = (ThreadId, u8);

struct Page {
    view: Entity<BrowserView>,
    /// The tab whose page opened this one, shown again when it closes.
    opener: Option<u8>,
    /// When it was last on screen.
    used: u64,
    _events: Subscription,
}

#[derive(Default)]
pub(super) struct UserBrowsers {
    pages: HashMap<Key, Page>,
    clock: u64,
    /// The last app address of each folder, for a chat that is away.
    pub(super) app_urls: HashMap<PathBuf, String>,
}

impl UserBrowsers {
    pub(super) fn view(&self, key: &Key) -> Option<&Entity<BrowserView>> {
        self.pages.get(key).map(|page| &page.view)
    }

    pub(super) fn opener(&self, key: &Key) -> Option<u8> {
        self.pages.get(key)?.opener
    }

    /// Ends a closed tab's view, a recording with it.
    pub(super) fn close(&mut self, key: &Key, cx: &mut App) {
        if let Some(page) = self.pages.remove(key) {
            page.view.update(cx, |view, cx| view.unload(cx));
        }
        // Its slot may go to another tab, which opened nothing.
        for (other, page) in &mut self.pages {
            if other.0 == key.0 && page.opener == Some(key.1) {
                page.opener = None;
            }
        }
    }

    pub(super) fn drop_chats(&mut self, gone: impl Fn(&ThreadId) -> bool) {
        self.pages.retain(|(chat, _), _| !gone(chat));
    }
}

/// Which of the `live` web views give theirs up to keep within `limit`: those
/// unused longest, never one that is `kept`.
fn to_unload(mut live: Vec<(u64, bool, Key)>, limit: usize) -> Vec<Key> {
    let over = live.len().saturating_sub(limit);
    live.retain(|(_, kept, _)| !kept);
    live.sort_by_key(|(used, ..)| *used);
    live.into_iter().take(over).map(|(.., key)| key).collect()
}

impl Workspace {
    /// The view of the open chat's tab in `slot`, once it was made.
    pub(super) fn browser_view(&self, slot: u8) -> Option<Entity<BrowserView>> {
        let chat = self.open.as_ref()?.thread.id.clone();
        let page = self.browsers.pages.get(&(chat, slot))?;
        Some(page.view.clone())
    }

    /// The tab on screen: the panel's, else the one floating over the chat.
    pub(super) fn current_browser(&self) -> Option<(u8, Entity<BrowserView>)> {
        let slot = match self.surface() {
            Some(Surface::Browser(slot)) => slot,
            _ => self.floating_pane()?,
        };
        Some((slot, self.browser_view(slot)?))
    }

    /// The browser tab the open chat's panel has first, or has on show.
    pub(super) fn first_browser_tab(&self) -> Option<Surface> {
        let chat = &self.open.as_ref()?.thread.id;
        let tabs = self.right.tabs.get(chat)?;
        let mut all = tabs.active.iter().chain(&tabs.all).copied();
        all.find(|tab| matches!(tab, Surface::Browser(_)))
    }

    /// The view of the open chat's tab in `slot`, made if there is none.
    pub(super) fn ensure_browser(
        &mut self,
        slot: u8,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<BrowserView>> {
        let chat = self.open.as_ref()?.thread.id.clone();
        Some(self.make_browser(chat, slot, window, cx))
    }

    pub(super) fn make_browser(
        &mut self,
        chat: ThreadId,
        slot: u8,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<BrowserView> {
        let key = (chat, slot);
        if let Some(page) = self.browsers.pages.get(&key) {
            return page.view.clone();
        }
        let view = cx.new(|cx| BrowserView::new(window, cx));
        view.update(cx, |view, cx| {
            view.apply_settings(&self.settings, cx);
            // It keeps the profile it opened in, whatever the default becomes.
            view.choose_profile(view.profile().to_owned(), cx);
            #[cfg(target_os = "macos")]
            view.set_recording_folder(self.data_dir.join("screenshots"));
        });
        #[cfg(target_os = "macos")]
        crate::browser_view::trust::load(self.engine.certificate_approvals());
        let chat = key.0.clone();
        let events = cx.subscribe_in(&view, window, move |this, view, event, window, cx| {
            this.on_browser_event((&chat, slot), view, event, window, cx);
        });
        let page = Page {
            view: view.clone(),
            opener: None,
            used: self.browsers.clock,
            _events: events,
        };
        self.browsers.pages.insert(key, page);
        view
    }

    /// The slot for one more browser tab of `chat`, or a word that there is none.
    pub(super) fn new_browser_slot(
        &mut self,
        chat: &ThreadId,
        cx: &mut Context<Self>,
    ) -> Option<u8> {
        let tabs = self.right.tabs.get(chat);
        let free = (0..MAX_BROWSER_TABS)
            .find(|slot| !tabs.is_some_and(|tabs| tabs.all.contains(&Surface::Browser(*slot))));
        if free.is_none() {
            self.notice = Some(
                format!("A thread can have {MAX_BROWSER_TABS} browser tabs. Close one first.")
                    .into(),
            );
            cx.notify();
        }
        free
    }

    /// One more browser tab in the open chat, on show, in `profile` and at `url`
    /// when given.
    pub(super) fn open_new_browser_tab(
        &mut self,
        profile: Option<String>,
        url: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<BrowserView>> {
        let chat = self.open.as_ref()?.thread.id.clone();
        let slot = self.new_browser_slot(&chat, cx)?;
        let view = self.make_browser(chat.clone(), slot, window, cx);
        if let Some(profile) = profile {
            view.update(cx, |view, cx| view.choose_profile(profile, cx));
        }
        if let Some(url) = url {
            self.keep_app_page_of(&chat, slot, &url, cx);
            view.update(cx, |view, cx| view.navigate(url, cx));
        }
        self.open_surface(Surface::Browser(slot), window, cx);
        Some(view)
    }

    /// Where the open chat's choice of page for its worktree is kept.
    pub(super) fn app_page_key(&self) -> Option<(ThreadId, PathBuf)> {
        let chat = self.open.as_ref()?.thread.id.clone();
        Some((chat, self.terminal_dir()))
    }

    /// The folder whose app tab 0 of `chat` follows.
    fn app_dir(&self, chat: &ThreadId) -> Option<PathBuf> {
        match &self.open {
            Some(open) if &open.thread.id == chat => Some(self.terminal_dir()),
            _ => self.engine.workdir_of(chat).ok(),
        }
    }

    /// A chat's page is made in a worktree: the page the user chose goes along.
    pub(super) fn move_browser_choice(
        &mut self,
        chat: &ThreadId,
        from: &std::path::Path,
        to: &std::path::Path,
    ) {
        if let Some(url) = self.browser_urls.remove(&(chat.clone(), from.to_owned())) {
            self.browser_urls.insert((chat.clone(), to.to_owned()), url);
        }
    }

    /// A tab of the same page, profile, zoom and viewport, right after `slot`.
    pub(super) fn duplicate_browser_tab(
        &mut self,
        slot: u8,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            return;
        };
        let Some(source) = self.browser_view(slot) else {
            return;
        };
        let source = source.read(cx);
        let Some(url) = source.url().map(str::to_owned) else {
            return;
        };
        let (profile, look) = (source.profile().to_owned(), source.look());
        let Some(new) = self.new_browser_slot(&chat, cx) else {
            return;
        };
        let view = self.make_browser(chat.clone(), new, window, cx);
        self.keep_app_page_of(&chat, new, &url, cx);
        view.update(cx, |view, cx| {
            view.choose_profile(profile, cx);
            view.copy_look(look);
            view.navigate(url, cx);
        });
        if let Some(tabs) = self.right.tabs.get_mut(&chat)
            && let Some(at) = (tabs.all.iter()).position(|tab| *tab == Surface::Browser(slot))
        {
            tabs.all.insert(at + 1, Surface::Browser(new));
        }
        self.open_surface(Surface::Browser(new), window, cx);
    }

    /// Brings back a closed tab: its address, in its profile.
    pub(super) fn reopen_browser_tab(
        &mut self,
        slot: u8,
        url: Option<String>,
        profile: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            return;
        };
        let taken = self.panel_has(&chat, Surface::Browser(slot));
        let slot = match taken {
            true => match self.new_browser_slot(&chat, cx) {
                Some(slot) => slot,
                None => return,
            },
            false => slot,
        };
        let view = self.make_browser(chat.clone(), slot, window, cx);
        view.update(cx, |view, cx| view.choose_profile(profile, cx));
        if let Some(url) = url {
            self.keep_app_page_of(&chat, slot, &url, cx);
            view.update(cx, |view, cx| view.navigate(url, cx));
        }
        self.open_surface(Surface::Browser(slot), window, cx);
    }

    /// The tab a click in the page of `opener` asked for, in the same profile.
    fn open_page_tab(
        &mut self,
        (chat, opener): (&ThreadId, u8),
        url: &str,
        background: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(page) = self.browsers.pages.get(&(chat.clone(), opener)) else {
            return;
        };
        let profile = page.view.read(cx).profile().to_owned();
        let Some(slot) = self.new_browser_slot(chat, cx) else {
            return;
        };
        let view = self.make_browser(chat.clone(), slot, window, cx);
        self.keep_app_page_of(chat, slot, url, cx);
        view.update(cx, |view, cx| {
            view.choose_profile(profile, cx);
            view.navigate(url.to_owned(), cx);
        });
        if let Some(page) = self.browsers.pages.get_mut(&(chat.clone(), slot)) {
            page.opener = Some(opener);
        }
        let surface = Surface::Browser(slot);
        let open = self
            .open
            .as_ref()
            .is_some_and(|open| &open.thread.id == chat);
        if open && !background {
            self.open_surface(surface, window, cx);
        } else {
            self.add_panel_tab(chat, surface, false, window, cx);
        }
    }

    /// Tab 0 follows the worktree's app, so an address it is given has to be kept
    /// as the choice there, or showing the tab would lead it away.
    pub(super) fn keep_app_page_of(
        &mut self,
        chat: &ThreadId,
        slot: u8,
        url: &str,
        cx: &mut Context<Self>,
    ) {
        if slot == 0 {
            self.keep_app_page(chat, url, cx);
        }
    }

    /// Keeps the page tab 0 of `chat` came to as its choice for the worktree. The app's
    /// own page is no choice.
    fn keep_app_page(&mut self, chat: &ThreadId, url: &str, cx: &mut Context<Self>) {
        let open = self
            .open
            .as_ref()
            .is_some_and(|open| &open.thread.id == chat);
        let Some(dir) = self.app_dir(chat) else {
            return;
        };
        let auto = match open {
            true => self.browser_auto_url(cx),
            false => (self.browser_run_urls.get(&dir))
                .or_else(|| self.browsers.app_urls.get(&dir))
                .cloned(),
        };
        let key = (chat.clone(), dir);
        if auto.is_some_and(|auto| perihelion_engine::same_page(&auto, url)) {
            self.browser_urls.remove(&key);
        } else {
            self.browser_urls.insert(key, url.to_owned());
        }
    }

    /// What any of the user's tabs tells.
    fn on_browser_event(
        &mut self,
        (chat, slot): (&ThreadId, u8),
        view: &Entity<BrowserView>,
        event: &BrowserEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = self
            .open
            .as_ref()
            .is_some_and(|open| &open.thread.id == chat);
        let surface = Surface::Browser(slot);
        // A page nobody sees asks nothing.
        let on_screen = open && self.current_browser().is_some_and(|(on, _)| on == slot);
        match event {
            BrowserEvent::Close if open => self.close_surface(surface, window, cx),
            BrowserEvent::Navigated(url) if slot == 0 => self.keep_app_page(chat, url, cx),
            BrowserEvent::SendToChat(text) if open => self.append_to_composer(text, window, cx),
            BrowserEvent::Visited(url) => self.record_visit(chat, view, url, cx),
            BrowserEvent::Titled { url, title } => self.record_title(chat, view, url, title, cx),
            BrowserEvent::Forget(url) => self.forget_visit(chat, url, cx),
            BrowserEvent::External(url) if on_screen => {
                self.ask_to_open_external(view, url, window, cx)
            }
            #[cfg(target_os = "macos")]
            BrowserEvent::Certificate(ask) if on_screen => {
                self.ask_about_certificate(view, ask, window, cx)
            }
            BrowserEvent::Refused(reason) => self.notice = Some(reason.clone().into()),
            BrowserEvent::LeaveAsked => self.ask_to_leave_page(view, on_screen, window, cx),
            BrowserEvent::SiteAsked { serial, question } => {
                self.ask_for_site(view, (*serial, question), on_screen, window, cx)
            }
            BrowserEvent::SystemBlocked(message) if on_screen => {
                self.tell_system_blocked(message, window, cx)
            }
            #[cfg(target_os = "macos")]
            BrowserEvent::Failed(message) => self.notice = Some((*message).into()),
            #[cfg(target_os = "macos")]
            BrowserEvent::InsertElementContext {
                thread,
                origin,
                text,
            } => {
                if open
                    && self.surface() == Some(surface)
                    && self
                        .local_preview_scope(cx)
                        .is_some_and(|scope| scope.thread == *thread && scope.origin == *origin)
                {
                    self.append_to_composer(text, window, cx);
                }
            }
            #[cfg(target_os = "macos")]
            BrowserEvent::Annotation {
                png,
                annotation,
                comment,
            } if open && self.surface() == Some(surface) => {
                let annotation = annotation.clone();
                let comment = comment.clone();
                self.attach_annotation(chat.clone(), png.clone(), annotation, comment, window, cx);
            }
            #[cfg(target_os = "macos")]
            BrowserEvent::RecordingStarted(written) => {
                self.recording_started(written.clone(), cx);
            }
            #[cfg(target_os = "macos")]
            BrowserEvent::RecordingEnded(why) => {
                self.keep_line(super::toasts::Kind::Warning, *why);
            }
            BrowserEvent::Home if open && slot == 0 => {
                if let Some(key) = self.app_page_key() {
                    self.browser_urls.remove(&key);
                }
                self.sync_browser(cx);
            }
            BrowserEvent::Home if open => {
                if let Some(url) = self.browser_auto_url(cx) {
                    view.update(cx, |view, cx| view.navigate(url, cx));
                }
            }
            BrowserEvent::NewTab { url, background } => {
                self.open_page_tab((chat, slot), url, *background, window, cx)
            }
            _ => {}
        }
        cx.notify();
    }

    /// Tells every tab whether it is on screen, and where.
    pub(super) fn sync_user_browsers(&mut self, cx: &mut Context<Self>) {
        let open = self.open.as_ref().map(|open| open.thread.id.clone());
        let surface = self.surface();
        let uncovered = !self.native_views_covered();
        let float_uncovered = !self.float_covered();
        #[cfg(target_os = "macos")]
        let scope = self.local_preview_scope(cx);
        self.browsers.clock += 1;
        let now = self.browsers.clock;
        let pages: Vec<(Key, Entity<BrowserView>)> = self
            .browsers
            .pages
            .iter()
            .map(|(key, page)| (key.clone(), page.view.clone()))
            .collect();
        for (key, view) in pages {
            let (chat, slot) = (&key.0, key.1);
            let floated = self.agent_browsers.floating(chat) == Some(Float::Pane(slot));
            let shown = open.as_ref() == Some(chat)
                && match floated {
                    true => float_uncovered,
                    false => uncovered && surface == Some(Surface::Browser(slot)),
                };
            #[cfg(target_os = "macos")]
            let full = self.full_pane_for(Surface::Browser(slot), chat, floated);
            view.update(cx, |view, cx| {
                view.apply_settings(&self.settings, cx);
                #[cfg(target_os = "macos")]
                view.follow_screen(full, cx);
                #[cfg(target_os = "macos")]
                if open.as_ref() == Some(chat) {
                    view.set_preview_scope(scope.clone(), cx);
                }
                view.set_floating(floated, cx);
                view.set_shown(shown, cx);
            });
            if shown && let Some(page) = self.browsers.pages.get_mut(&key) {
                page.used = now;
            }
        }
        self.unload_idle_browsers(cx);
    }

    fn unload_idle_browsers(&mut self, cx: &mut Context<Self>) {
        let held = (self.browsers.pages.values())
            .filter(|page| page.view.read(cx).has_web_view())
            .count();
        // Runs for every frame, so the pages are asked about only when over.
        if held <= MAX_WEB_VIEWS {
            return;
        }
        let live: Vec<(u64, bool, Key)> = self
            .browsers
            .pages
            .iter()
            .filter_map(|(key, page)| {
                let view = page.view.read(cx);
                let kept = view.is_shown() || view.busy(cx);
                view.has_web_view().then(|| (page.used, kept, key.clone()))
            })
            .collect();
        for key in to_unload(live, MAX_WEB_VIEWS) {
            if let Some(page) = self.browsers.pages.get(&key) {
                page.view.update(cx, |view, cx| view.unload(cx));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{AnyWindowHandle, TestAppContext};
    use perihelion_engine::DEFAULT_PROFILE;

    fn on<R>(
        cx: &mut TestAppContext,
        (owner, window): (&Entity<Workspace>, AnyWindowHandle),
        f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) -> R,
    ) -> R {
        let result = cx
            .update_window(window, |_, window, app| {
                owner.update(app, |this, cx| f(this, window, cx))
            })
            .unwrap();
        cx.run_until_parked();
        result
    }

    fn browser_tabs(this: &Workspace) -> Vec<u8> {
        let tabs = &this.right.tabs[&this.open.as_ref().unwrap().thread.id];
        let slot = |tab: &Surface| match tab {
            Surface::Browser(slot) => Some(*slot),
            _ => None,
        };
        tabs.all.iter().filter_map(slot).collect()
    }

    fn emit(cx: &mut TestAppContext, view: &Entity<BrowserView>, event: BrowserEvent) {
        cx.update(|app| view.update(app, |_, cx| cx.emit(event)));
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn each_tab_of_each_chat_keeps_its_own_page_and_profile(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let at = (&owner, window);
        let (work, first) = on(cx, at, |this, window, cx| {
            let work = this.settings.add_browser_profile("Work").unwrap();
            this.open_thread(&ids[0], window, cx);
            let url = Some("https://one.invalid/".into());
            let view = this.open_new_browser_tab(Some(work.clone()), url, window, cx);
            (work, view.unwrap())
        });
        // A link opens a tab of its own, in the default profile.
        let second = on(cx, at, |this, window, cx| {
            this.open_in_app_browser("https://link.invalid/", window, cx);
            assert_eq!(browser_tabs(this), [0, 1]);
            this.browser_view(1).unwrap()
        });
        // Another chat has its own, opened by the shortcut.
        let other = on(cx, at, |this, window, cx| {
            this.open_thread(&ids[1], window, cx);
            assert!(this.browser_view(0).is_none());
            this.toggle_browser(window, cx);
            this.browser_view(0).unwrap()
        });
        let shown = |cx: &mut TestAppContext, view: &Entity<BrowserView>| {
            cx.read(|app| {
                let view = view.read(app);
                (view.url().map(str::to_owned), view.profile().to_owned())
            })
        };
        assert_eq!(shown(cx, &other).1, DEFAULT_PROFILE);
        on(cx, at, |this, window, cx| {
            this.open_thread(&ids[0], window, cx);
            assert_eq!(this.surface(), Some(Surface::Browser(1)));
        });
        let one = (Some("https://one.invalid/".to_owned()), work.clone());
        assert_eq!(shown(cx, &first), one);
        let link = (
            Some("https://link.invalid/".to_owned()),
            DEFAULT_PROFILE.to_owned(),
        );
        assert_eq!(shown(cx, &second), link);

        // A closed tab comes back with its address and profile.
        let back = on(cx, at, |this, window, cx| {
            this.close_surface(Surface::Browser(0), window, cx);
            assert_eq!(browser_tabs(this), [1]);
            window.dispatch_action(Box::new(ReopenClosedPanel), cx);
            this.open.as_ref().unwrap().thread.id.clone()
        });
        assert_eq!(back, ids[0]);
        let view = on(cx, at, |this, _, _| this.browser_view(0).unwrap());
        assert_eq!(shown(cx, &view), one);
    }

    #[gpui_kit::test]
    fn a_tab_in_the_place_of_a_closed_first_one_shows_its_own_page(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let at = (&owner, window);
        let open = |cx: &mut TestAppContext, url: &str, profile: Option<&str>| {
            on(cx, at, |this, window, cx| {
                let profile = profile.map(str::to_owned);
                (this.open_new_browser_tab(profile, Some(url.into()), window, cx)).unwrap()
            })
        };
        let shown = |cx: &mut TestAppContext| {
            on(cx, at, |this, window, cx| {
                this.open_surface(Surface::Browser(0), window, cx);
                this.sync_browser(cx);
                let view = this.browser_view(0).unwrap();
                view.read(cx).url().map(str::to_owned)
            })
        };
        let close = |cx: &mut TestAppContext| {
            on(cx, at, |this, window, cx| {
                this.close_surface(Surface::Browser(0), window, cx)
            })
        };
        on(cx, at, |this, window, cx| {
            this.open_thread(&ids[0], window, cx);
            // The worktree's app, which an empty first tab shows.
            let dir = this.terminal_dir();
            let app = "http://127.0.0.1:4000/".to_owned();
            this.browser_run_urls.insert(dir, app);
        });
        open(cx, "https://zero.invalid/", Some("incognito"));
        let one = open(cx, "https://one.invalid/", None);

        close(cx);
        on(cx, at, |this, window, cx| {
            this.duplicate_browser_tab(1, window, cx)
        });
        assert_eq!(shown(cx).as_deref(), Some("https://one.invalid/"));

        for background in [false, true] {
            close(cx);
            let url = "https://link.invalid/".into();
            emit(cx, &one, BrowserEvent::NewTab { url, background });
            assert_eq!(shown(cx).as_deref(), Some("https://link.invalid/"));
        }

        // The same while another chat is open.
        close(cx);
        on(cx, at, |this, window, cx| {
            this.open_thread(&ids[1], window, cx)
        });
        let url = "https://away.invalid/".into();
        emit(
            cx,
            &one,
            BrowserEvent::NewTab {
                url,
                background: true,
            },
        );
        on(cx, at, |this, window, cx| {
            this.open_thread(&ids[0], window, cx)
        });
        assert_eq!(shown(cx).as_deref(), Some("https://away.invalid/"));

        // Nothing of a closed tab is left for a new one.
        close(cx);
        on(cx, at, |this, window, cx| {
            this.open_new_browser_tab(None, None, window, cx).unwrap();
        });
        assert_eq!(shown(cx).as_deref(), Some("http://127.0.0.1:4000/"));
    }

    #[gpui_kit::test]
    fn the_apps_own_page_is_no_choice_in_a_chat_that_is_away_either(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let at = (&owner, window);
        let app = "http://127.0.0.1:4000/";
        let first = on(cx, at, |this, window, cx| {
            this.open_thread(&ids[0], window, cx);
            let dir = this.terminal_dir();
            this.browser_run_urls.insert(dir, app.into());
            let view = this.open_new_browser_tab(None, None, window, cx).unwrap();
            this.open_thread(&ids[1], window, cx);
            view
        });
        emit(cx, &first, BrowserEvent::Navigated(app.into()));
        on(cx, at, |this, _, _| assert!(this.browser_urls.is_empty()));
        emit(
            cx,
            &first,
            BrowserEvent::Navigated("https://x.invalid/".into()),
        );
        on(cx, at, |this, _, _| assert_eq!(this.browser_urls.len(), 1));
    }

    #[gpui_kit::test]
    fn a_pages_click_opens_a_tab_that_gives_way_to_it_and_duplicates(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let at = (&owner, window);
        let first = on(cx, at, |this, window, cx| {
            this.open_thread(&ids[0], window, cx);
            let work = this.settings.add_browser_profile("Work").unwrap();
            let url = Some("https://a.invalid/".into());
            let view = this.open_new_browser_tab(Some(work), url, window, cx);
            this.open_surface(Surface::Files, window, cx);
            this.open_surface(Surface::Browser(0), window, cx);
            view.unwrap()
        });
        let ask = |url: &str, background| BrowserEvent::NewTab {
            url: url.into(),
            background,
        };
        emit(cx, &first, ask("https://b.invalid/", true));
        on(cx, at, |this, _, cx| {
            assert_eq!(this.surface(), Some(Surface::Browser(0)), "stays in front");
            assert_eq!(browser_tabs(this), [0, 1]);
            let new = this.browser_view(1).unwrap();
            let profile = first.read(cx).profile();
            assert_eq!(new.read(cx).profile(), profile);
        });
        emit(cx, &first, ask("https://c.invalid/", false));
        on(cx, at, |this, window, cx| {
            assert_eq!(this.surface(), Some(Surface::Browser(2)));
            // The files tab is its neighbour, the tab that opened it is shown.
            this.close_surface(Surface::Browser(2), window, cx);
            assert_eq!(this.surface(), Some(Surface::Browser(0)));

            let rows = this.tab_entries(Surface::Browser(0), &cx.entity().downgrade(), cx);
            assert_eq!(crate::menus::outline(&rows)[0], "Duplicate");
            this.duplicate_browser_tab(0, window, cx);
            let tabs = &this.right.tabs[&ids[0]].all;
            let at = tabs.iter().position(|tab| *tab == Surface::Browser(0));
            assert_eq!(tabs[at.unwrap() + 1], Surface::Browser(2));
            let copy = this.browser_view(2).unwrap();
            let copy = copy.read(cx);
            assert_eq!(copy.url(), Some("https://a.invalid/"));
            assert_eq!(copy.profile(), first.read(cx).profile());

            // No more than the bound, with a word about it.
            while this.right.tabs[&ids[0]]
                .all
                .iter()
                .filter(|tab| matches!(tab, Surface::Browser(_)))
                .count()
                < usize::from(MAX_BROWSER_TABS)
            {
                this.open_new_browser_tab(None, None, window, cx).unwrap();
            }
            assert!(this.open_new_browser_tab(None, None, window, cx).is_none());
            assert!(this.notice.as_ref().unwrap().contains("browser tabs"));
        });
        emit(cx, &first, ask("https://d.invalid/", false));
        on(cx, at, |this, _, _| {
            assert_eq!(browser_tabs(this).len(), 8, "a page adds none past it")
        });
        // Deleting the chat takes its views along.
        on(cx, at, |this, _, cx| {
            this.drop_right_panels(|chat| *chat == ids[0], cx);
            assert!(this.browsers.pages.is_empty());
        });
    }

    #[gpui_kit::test]
    fn a_page_asks_only_from_the_tab_on_screen_and_never_over_another_question(
        cx: &mut TestAppContext,
    ) {
        use gpui_kit::component::WindowExt as _;
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let at = (&owner, window);
        let (first, second) = on(cx, at, |this, window, cx| {
            this.open_thread(&ids[0], window, cx);
            let first = this.open_new_browser_tab(None, None, window, cx).unwrap();
            let second = this.open_new_browser_tab(None, None, window, cx).unwrap();
            (first, second)
        });
        let dialog = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, window, app| {
                let open = window.has_active_dialog(app);
                window.close_all_dialogs(app);
                open
            })
            .unwrap()
        };
        // The hidden tab asks nothing.
        emit(cx, &first, BrowserEvent::LeaveAsked);
        assert!(!dialog(cx));
        let question = "https://a.invalid wants to use your camera".to_owned();
        let ask = BrowserEvent::SiteAsked {
            serial: 1,
            question,
        };
        emit(cx, &first, ask.clone());
        assert!(!dialog(cx));
        emit(cx, &second, BrowserEvent::LeaveAsked);
        assert!(dialog(cx));
        cx.run_until_parked();
        emit(cx, &second, ask);
        assert!(dialog(cx));
    }

    #[gpui_kit::test]
    fn the_app_is_no_choice_however_it_was_opened_and_a_chosen_page_moves_to_the_worktree(
        cx: &mut TestAppContext,
    ) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let at = (&owner, window);
        let old = "http://127.0.0.1:4000/";
        let new = "http://127.0.0.1:4001/";
        let shown = |cx: &mut TestAppContext| {
            on(cx, at, |this, _, cx| {
                this.sync_browser(cx);
                let view = this.browser_view(0).unwrap();
                view.read(cx).url().map(str::to_owned)
            })
        };
        on(cx, at, |this, window, cx| {
            this.open_thread(&ids[0], window, cx);
            let dir = this.terminal_dir();
            this.browser_run_urls.insert(dir, old.into());
            this.open_new_browser_tab(None, None, window, cx).unwrap();
            this.sync_browser(cx);
            this.duplicate_browser_tab(0, window, cx);
            this.close_surface(Surface::Browser(0), window, cx);
            window.dispatch_action(Box::new(ReopenClosedPanel), cx);
        });
        on(cx, at, |this, window, cx| {
            assert!(this.browser_urls.is_empty(), "{:?}", this.browser_urls);
            let dir = this.terminal_dir();
            this.browser_run_urls.insert(dir, new.into());
            this.open_surface(Surface::Browser(0), window, cx);
        });
        assert_eq!(shown(cx).as_deref(), Some(new));

        // Away, the app's last address is remembered when Run printed none.
        let dir = on(cx, at, |this, window, cx| {
            let dir = this.terminal_dir();
            this.browser_run_urls.remove(&dir);
            this.open_thread(&ids[1], window, cx);
            dir
        });
        let view = on(cx, at, |this, _, _| {
            // Both chats share the folder; it was last known at this address.
            this.browsers.app_urls.insert(dir, new.into());
            this.browsers.view(&(ids[0].clone(), 0)).unwrap().clone()
        });
        emit(cx, &view, BrowserEvent::Navigated(new.into()));
        on(cx, at, |this, window, cx| {
            assert!(this.browser_urls.is_empty(), "{:?}", this.browser_urls);
            // A page the user chose goes to the worktree made for the first message.
            this.open_thread(&ids[0], window, cx);
            let root = this.terminal_dir();
            let link = "https://link.invalid/";
            this.open_in_app_browser(link, window, cx);
            this.browser_urls
                .insert((ids[0].clone(), root.clone()), link.into());
            let worktree = root.join("worktree");
            this.move_browser_choice(&ids[0], &root, &worktree);
            assert_eq!(this.browser_urls[&(ids[0].clone(), worktree)], link);
            assert_eq!(this.browser_urls.len(), 1);
        });
    }

    #[test]
    fn the_web_views_unused_longest_go_first_and_busy_ones_stay() {
        let key = |slot| (ThreadId("chat".into()), slot);
        let live = vec![(3, false, key(0)), (1, true, key(1)), (2, false, key(2))];
        assert_eq!(to_unload(live.clone(), 3), []);
        assert_eq!(to_unload(live.clone(), 2), [key(2)]);
        assert_eq!(to_unload(live, 0), [key(2), key(0)]);
    }
}
