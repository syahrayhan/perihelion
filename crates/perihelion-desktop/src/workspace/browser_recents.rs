//! What the browser pane's empty tab lists, and what it keeps of the addresses used.

use std::time::Instant;

use perihelion_engine::INCOGNITO_PROFILE;

use super::*;
use crate::browser_view::BrowserView;
use crate::browser_view::empty::Suggestions;

/// How often the servers are looked for while the pane shows no page.
const SERVERS_EVERY: Duration = Duration::from_secs(3);

#[derive(Default)]
pub(super) struct Recents {
    /// The chat the servers were read for.
    servers: (Option<ThreadId>, Vec<(String, u16)>),
    looked: Option<Instant>,
}

impl Workspace {
    /// The project of `chat`, when the profile of `view` keeps what it opens.
    fn history_project(
        &self,
        chat: &ThreadId,
        view: &Entity<BrowserView>,
        cx: &App,
    ) -> Option<ProjectId> {
        if view.read(cx).profile() == INCOGNITO_PROFILE {
            return None;
        }
        let thread = self.engine.store().get_thread(chat).ok()??;
        Some(thread.project_id)
    }

    pub(super) fn record_visit(
        &mut self,
        chat: &ThreadId,
        view: &Entity<BrowserView>,
        url: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.history_project(chat, view, cx) else {
            return;
        };
        if let Err(error) = self.engine.record_browser_visit(&project, url) {
            log::warn!("browser history: {error}");
        }
        self.refresh_suggestions(cx);
    }

    pub(super) fn record_title(
        &mut self,
        chat: &ThreadId,
        view: &Entity<BrowserView>,
        url: &str,
        title: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.history_project(chat, view, cx) else {
            return;
        };
        if let Err(error) = self.engine.set_browser_title(&project, url, title) {
            log::warn!("browser history: {error}");
        }
    }

    pub(super) fn forget_visit(&mut self, chat: &ThreadId, url: &str, cx: &mut Context<Self>) {
        let Ok(Some(thread)) = self.engine.store().get_thread(chat) else {
            return;
        };
        if let Err(error) = self.engine.remove_browser_history(&thread.project_id, url) {
            self.notice = Some(format!("Couldn't remove it from history: {error}").into());
        }
        self.refresh_suggestions(cx);
    }

    /// Fills the pane's empty tab; nothing is read while a page is on show.
    pub(super) fn refresh_suggestions(&mut self, cx: &mut Context<Self>) {
        let Some((_, view)) = self.current_browser() else {
            return;
        };
        if view.read(cx).shows_page() {
            return;
        }
        let Some(open) = &self.open else { return };
        let thread = open.thread.id.clone();
        let project = open.project.id.clone();
        if self
            .recents_tab
            .looked
            .is_none_or(|looked| looked.elapsed() >= SERVERS_EVERY)
            || self.recents_tab.servers.0.as_ref() != Some(&thread)
        {
            self.look_for_servers(thread.clone(), cx);
        }
        let servers = match &self.recents_tab.servers {
            (Some(of), servers) if *of == thread => servers.clone(),
            _ => Vec::new(),
        };
        let recents = self.engine.browser_history(&project);
        view.update(cx, |view, cx| {
            view.set_suggestions(Suggestions { recents, servers }, cx)
        });
    }

    fn look_for_servers(&mut self, thread: ThreadId, cx: &mut Context<Self>) {
        self.recents_tab.looked = Some(Instant::now());
        if self.recents_tab.servers.0.as_ref() != Some(&thread) {
            self.recents_tab.servers = (Some(thread.clone()), Vec::new());
        }
        let Some(open) = &self.open else { return };
        let (agents, terminals) = self.chat_processes(open, cx);
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    perihelion_engine::listening_servers(&agents, &terminals)
                })
                .await;
            // A system that cannot say shows no servers.
            let mut servers: Vec<(String, u16)> = found
                .unwrap_or_default()
                .into_iter()
                .map(|server| (server.name, server.port))
                .collect();
            servers.dedup_by_key(|(_, port)| *port);
            let _ = this.update(cx, |this, cx| {
                if this.recents_tab.servers.0.as_ref() == Some(&thread)
                    && this.recents_tab.servers.1 != servers
                {
                    this.recents_tab.servers.1 = servers;
                    this.refresh_suggestions(cx);
                }
            });
        })
        .detach();
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use crate::browser_view::BrowserEvent;
    use gpui_kit::test::TestWindowExt as _;

    #[gpui_kit::test]
    fn the_empty_tab_lists_what_was_opened_and_forgets_it(cx: &mut gpui_kit::TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let project = cx.read(|app| owner.read(app).open.as_ref().unwrap().project.id.clone());
        let url = "https://example.invalid/docs";
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                // Nothing names a page, so the pane is on its empty tab.
                this.show_browser(window, cx);
                this.browser_view(0)
                    .unwrap()
                    .update(cx, |_, cx| cx.emit(BrowserEvent::Visited(url.into())));
            });
        })
        .unwrap();
        cx.run_until_parked();
        let engine = cx.read(|app| owner.read(app).engine.clone());
        assert_eq!(engine.browser_history(&project)[0].url, url);
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.click("browser-forget-0", app);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(engine.browser_history(&project).is_empty());
    }
}
