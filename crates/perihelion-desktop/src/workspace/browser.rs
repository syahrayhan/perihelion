//! The browser pane beside the chat. By default it shows the open
//! worktree's running app: the address the Run script prints, else
//! `previewUrl` from `perihelion.json`, else `http://localhost:$PERIHELION_PORT`. An
//! address the user types or a link they follow is kept per worktree until
//! they press the pane's Play button again.

use super::references::ChatReference;
use super::*;
use crate::links::LinkOpener;
use gpui_kit::component::WindowExt as _;

/// How often the pane looks at the Run tab for a dev server address.
const WATCH_INTERVAL: Duration = Duration::from_secs(1);

impl Workspace {
    pub(super) fn toggle_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_surface(Surface::Browser(0), window, cx);
    }

    /// Opens the panel (if closed) on the tab of the worktree's own app.
    pub(super) fn show_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_surface(Surface::Browser(0), window, cx);
    }

    /// Where a clicked chat or terminal link goes.
    pub(super) fn open_link(
        &mut self,
        url: &str,
        default_browser: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open_file_link(url, window, cx) {
            return;
        }
        if !default_browser && self.open_forge_link(url, window, cx) {
            return;
        }
        self.open_web_link(url, default_browser, window, cx);
    }

    pub(super) fn open_web_link(
        &mut self,
        url: &str,
        default_browser: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The embedded browser exists on macOS only, and belongs to a thread.
        if cfg!(target_os = "macos")
            && self.open.is_some()
            && perihelion_engine::link_opens_in_app(
                url,
                default_browser,
                self.settings.browser_link_target,
            )
        {
            self.open_in_app_browser(url, window, cx);
        } else if let Err(reason) = crate::links::open_url(url, cx) {
            self.notice = Some(reason.into());
            cx.notify();
        }
    }

    /// Shows `url` in a new browser tab, whatever "Open links in" says.
    pub(super) fn open_in_app_browser(
        &mut self,
        url: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = self.open_new_browser_tab(None, Some(url.to_owned()), window, cx);
        if let (Some(view), Some(open)) = (view, &self.open) {
            let chat = open.thread.id.clone();
            self.record_visit(&chat, &view, url, cx);
        }
    }

    /// Shows `url`, the worktree's app, in tab 0.
    pub(super) fn show_app_page(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.app_page_key() else {
            return;
        };
        let chat = key.0.clone();
        self.browser_urls.insert(key, url.to_owned());
        self.show_browser(window, cx);
        self.sync_browser(cx);
        if let Some(view) = self.browser_view(0) {
            self.record_visit(&chat, &view, url, cx);
        }
    }

    /// [`Self::open_link`] for chat Markdown and terminals to call on click.
    pub(super) fn link_opener(cx: &mut Context<Self>) -> LinkOpener {
        let this = cx.weak_entity();
        std::sync::Arc::new(move |url, default_browser, window, cx| {
            let opened = this.update(cx, |this, cx| {
                this.open_link(url, default_browser, window, cx);
            });
            if opened.is_err() {
                // No window left to say why.
                let _ = crate::links::open_url(url, cx);
            }
        })
    }

    /// Saves the picture of an annotated page beside the device screenshots and adds both to
    /// the draft of the thread they were made in: what was marked as one reference, the
    /// user's comment as their own words. Nothing is sent.
    #[cfg(target_os = "macos")]
    pub(super) fn attach_annotation(
        &mut self,
        thread: ThreadId,
        png: Vec<u8>,
        annotation: Box<perihelion_engine::PageAnnotation>,
        comment: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.question_card_of(&thread).is_some() {
            self.notice = Some(
                "An annotation can't be added to a question answer. Answer or dismiss the \
                 question first, then annotate again."
                    .into(),
            );
            cx.notify();
            return;
        }
        let dir = self.data_dir.join("screenshots");
        let path = dir.join(format!("annotation-{}.png", perihelion_core::now_ms()));
        cx.spawn_in(window, async move |this, cx| {
            let file = path.clone();
            let written = cx
                .background_spawn(async move {
                    std::fs::create_dir_all(&dir)?;
                    std::fs::write(&file, png)
                })
                .await;
            let kept = this.update_in(cx, |this, window, cx| {
                cx.notify();
                match written {
                    Ok(()) => {
                        this.keep_annotation(&thread, &path, annotation, &comment, window, cx)
                    }
                    Err(error) => {
                        this.fail_and_keep("Couldn't save the annotation", error);
                        false
                    }
                }
            });
            // A picture that no draft holds is nobody's.
            if !matches!(kept, Ok(true)) {
                cx.background_spawn(async move {
                    let _ = std::fs::remove_file(path);
                })
                .await;
            }
        })
        .detach();
    }

    /// Puts the annotation with the picture at `path` into the draft of the chat it was
    /// made in, on screen or not. False when no draft took it.
    #[cfg(target_os = "macos")]
    fn keep_annotation(
        &mut self,
        thread: &ThreadId,
        path: &std::path::Path,
        mut annotation: Box<perihelion_engine::PageAnnotation>,
        comment: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(workdir) = self.draft_workdir(thread) else {
            self.notice = Some("The chat of that annotation is gone.".into());
            return false;
        };
        let shown = attachment_label(path, &workdir);
        annotation.screenshot.clone_from(&shown);
        let reference = ChatReference::annotation(annotation);
        let full = "That is more annotation than one message holds.";
        if self
            .open
            .as_ref()
            .is_some_and(|open| &open.thread.id == thread)
        {
            if !self.fits_in_message(&reference) {
                self.notice = Some(full.into());
                return false;
            }
            match comment.is_empty() {
                true => {
                    self.panel = Panel::Chat;
                    self.uncover_chat(window, cx);
                }
                false => self.append_to_composer(comment, window, cx),
            }
            let attached = self.attach_at_cursor(reference, window, cx);
            if attached {
                self.attached_files.push(shown);
            }
            return attached;
        }
        let draft = self.parked_draft(thread);
        if !super::composer_chips::attach_to_draft(draft, comment, reference) {
            self.notice = Some(full.into());
            return false;
        }
        draft.files.push(shown);
        let draft = draft.clone();
        self.persist_composer_draft(thread, &draft);
        let title = self.thread_title(thread);
        self.notice =
            Some(format!("Annotation added to the draft of \u{201c}{title}\u{201d}.").into());
        true
    }

    /// Adds `text` to the end of the composer, on its own paragraph, and
    /// focuses it so the user can edit before sending.
    pub(super) fn append_to_composer(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.composer.read(cx).value().to_string();
        let joined = if current.trim().is_empty() {
            text.to_owned()
        } else {
            format!("{}\n\n{text}", current.trim_end())
        };
        self.panel = Panel::Chat;
        self.uncover_chat(window, cx);
        self.write_draft_text(joined, window, cx);
        self.composer
            .update(cx, |state, cx| state.focus(window, cx));
        self.schedule_composer_draft_save(cx);
        self.stow_composer(window, cx);
    }

    /// The worktree's own app: the address its Run tab printed, else
    /// `previewUrl` from `perihelion.json`, else its `PERIHELION_PORT`.
    pub(super) fn browser_auto_url(&self, _cx: &App) -> Option<String> {
        let dir = self.terminal_dir();
        if let Some(url) = self.browser_run_urls.get(&dir) {
            return Some(url.clone());
        }
        let scripts = self.open.as_ref()?.scripts.as_ref()?;
        scripts
            .preview_url
            .clone()
            .or_else(|| perihelion_engine::default_preview_url(&scripts.env))
    }

    #[cfg(target_os = "macos")]
    pub(super) fn local_preview_scope(
        &self,
        cx: &App,
    ) -> Option<crate::browser_view::PreviewScope> {
        let open = self.open.as_ref()?;
        let address = self.browser_auto_url(cx)?;
        let origin = crate::browser_view::element_context::origin(&address)?;
        Some(crate::browser_view::PreviewScope {
            project: open.project.id.clone(),
            thread: open.thread.id.clone(),
            worktree: open.workdir.clone(),
            origin,
        })
    }

    /// The open worktree's page: the one the user chose there, else its own app.
    pub(super) fn browser_target(&self, cx: &App) -> Option<String> {
        self.app_page_key()
            .and_then(|key| self.browser_urls.get(&key).cloned())
            .or_else(|| self.browser_auto_url(cx))
    }

    /// Points tab 0 at the open worktree's page, while it is on screen.
    pub(super) fn sync_browser(&mut self, cx: &mut Context<Self>) {
        if let Some(url) = self.browser_auto_url(cx) {
            self.browsers.app_urls.insert(self.terminal_dir(), url);
        }
        let Some((slot, view)) = self.current_browser() else {
            return;
        };
        #[cfg(target_os = "macos")]
        {
            let scope = self.local_preview_scope(cx);
            view.update(cx, |view, cx| view.set_preview_scope(scope, cx));
        }
        if slot == 0
            && let Some(target) = self.browser_target(cx)
            && !(view.read(cx).url()).is_some_and(|url| perihelion_engine::same_page(url, &target))
        {
            view.update(cx, |view, cx| view.navigate(target, cx));
        }
        self.refresh_suggestions(cx);
    }

    /// Whether something of ours lies over the chat or the panel. A new overlay
    /// is added here.
    pub(super) fn overlay_open(&self) -> bool {
        self.panel == Panel::Settings
            || self.palette.is_some()
            || self.recent.lists()
            || self.link_menu.is_some()
            || self.right.covers_browser()
            || self.popup_open == Some(true)
            || self.visuals.full.is_some()
            || self.toasts.over_page
    }

    /// Looks for an open popover, menu, list or dialog, once before each frame.
    pub(super) fn note_popups(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Asked before any frame was drawn, the focus has no contexts to list.
        let drawn = self.popup_open.is_some();
        self.popup_over_dialog = gpui_kit::base::GlobalState::is_in_deferred_context(cx)
            || window.has_active_sheet(cx)
            // A context menu registers nowhere but takes the keyboard.
            || drawn
                && window
                    .context_stack()
                    .iter()
                    .any(|context| context.contains("PopupMenu"));
        self.popup_open = Some(
            self.popup_over_dialog
                || window.has_active_dialog(cx)
                || self.composer_menu_open(window)
                || self.suggestion_trigger(cx).is_some()
                || self.reference_picker.is_some()
                || self.branch_bar_open
                || self.delegate_bar_open
                || self.compare_bar_open,
        );
    }

    /// The native views (the browser's page, device screens) draw above all of
    /// GPUI, so each asks here before it draws.
    pub(super) fn native_views_covered(&self) -> bool {
        self.panel != Panel::Chat || self.overlay_open()
    }

    /// Hides the pages of shown HTML files that this frame does not paint or
    /// that something has to show above. Once a frame, from `render`.
    pub(super) fn sweep_html_pages(&self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        cx.defer_in(window, |this, window, cx| {
            let (covered, over_dialog) = this.html_pages_covered(window, cx);
            crate::preview_view::html_page::sweep(covered, over_dialog, cx);
        });
        #[cfg(not(target_os = "macos"))]
        let _ = (window, cx);
    }

    /// Whether something lies over the pages of the panel, and over those of the
    /// file dialog. Asked once the frame is drawn.
    #[cfg(target_os = "macos")]
    pub(super) fn html_pages_covered(&self, window: &Window, cx: &App) -> (bool, bool) {
        // What `native_views_covered` counts, but for the dialog the page is in.
        let over_dialog = self.panel == Panel::Settings
            || self.palette.is_some()
            || self.recent.lists()
            || self.link_menu.is_some()
            || self.right.menu_open()
            || self.popup_over_dialog
            || self.visuals.full.is_some()
            || self.toasts.over_page
            // A dialog opened over the file's has the keyboard.
            || (self.file_dialog.as_ref())
                .and_then(|dialog| dialog.focus.as_ref())
                .is_some_and(|focus| !focus.contains_focused(window, cx));
        (self.native_views_covered(), over_dialog)
    }

    /// The native page draws above everything in its bounds, so it is hidden
    /// while the pane is closed or [`Self::native_views_covered`].
    pub(super) fn sync_browser_visibility(&mut self, cx: &mut Context<Self>) {
        self.sync_device_visibility(cx);
        self.sync_agent_browser_visibility(cx);
        self.sync_user_browsers(cx);
    }

    /// The chat, when `surface` of it is the pane the panel shows in full. Menus and popups
    /// that pass over it for a moment do not count.
    #[cfg(target_os = "macos")]
    pub(super) fn full_pane_for(
        &self,
        surface: Surface,
        chat: &ThreadId,
        floated: bool,
    ) -> Option<ThreadId> {
        let open = self
            .open
            .as_ref()
            .is_some_and(|open| &open.thread.id == chat);
        let in_full = open
            && !floated
            && self.panel == Panel::Chat
            && self.visuals.full.is_none()
            && self.surface() == Some(surface);
        in_full.then(|| chat.clone())
    }

    /// Remembers that Run was just started in `dir`, so the pane opens once
    /// the script prints its address.
    pub(super) fn browser_run_started(&mut self, dir: PathBuf) {
        self.browser_run_urls.remove(&dir);
        self.browser_open_on_url.insert(dir);
    }

    /// Looks at the Run tab once a second for the address of a dev server.
    pub(super) fn start_browser_watch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(WATCH_INTERVAL).await;
                let alive = this.update_in(cx, |this, window, cx| this.watch_run_tab(window, cx));
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn watch_run_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.is_none() {
            return;
        }
        let dir = self.terminal_dir();
        let browser_active = self.surface() == Some(Surface::Browser(0));
        let wants_url = matches!(self.surface(), Some(Surface::Browser(_)))
            || self.browser_open_on_url.contains(&dir);
        if wants_url
            && let Some(view) = self.run_tab(cx)
            && view.read(cx).is_alive()
            && let Some(url) = perihelion_engine::find_local_url(&view.read(cx).screen_text())
            && self.browser_run_urls.get(&dir) != Some(&url)
        {
            self.browser_run_urls.insert(dir.clone(), url);
            if self.browser_open_on_url.remove(&dir) && !browser_active {
                self.show_browser(window, cx);
                return;
            }
            cx.notify();
        }
        self.sync_browser(cx);
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::browser_view::BrowserEvent;
    use gpui_kit::{TestAppContext, base::Root, size};

    #[gpui_kit::test]
    fn a_link_hands_only_web_and_mail_addresses_to_the_system(cx: &mut TestAppContext) {
        use super::super::shortcuts::tests::window_with_chats;
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        for url in [
            "file:///Applications/Calculator.app/",
            "FILE:///tmp/evil.command",
            "file://LOCALHOST/tmp/evil.command",
            "file:/tmp/evil.command",
            "/tmp/evil.app/",
        ] {
            cx.update_window(window, |_, window, app| {
                owner.update(app, |view, cx| {
                    view.notice = None;
                    view.open_link(url, true, window, cx);
                    assert!(view.notice.is_some(), "{url} says why");
                });
            })
            .unwrap();
            assert_eq!(cx.opened_url(), None, "{url}");
        }
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_link("HTTPS://example.com", true, window, cx)
            });
        })
        .unwrap();
        assert_eq!(cx.opened_url().as_deref(), Some("HTTPS://example.com"));
    }

    #[gpui_kit::test]
    fn element_context_inserts_only_into_the_reviewed_thread_without_sending(
        cx: &mut TestAppContext,
    ) {
        let data = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(repo.path()).unwrap();
        let [first, second] = ["First thread", "Second thread"].map(|name| {
            engine
                .create_thread(&project.id, name, Isolation::ProjectRoot)
                .unwrap()
                .id
        });
        // A cached catalog keeps the test from opening a real provider session.
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    &serde_json::to_string(&SessionConfig::default()).unwrap(),
                )
                .unwrap();
        }
        cx.update(gpui_kit::init);
        let mut workspace = None;
        let frame = cx.open_window(size(px(1200.), px(780.)), |window, cx| {
            let view = cx.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        cx.run_until_parked();
        let workspace = workspace.unwrap();
        let origin = "http://127.0.0.1:43821";
        let text = "Local preview element. CSS selector: `:root:nth-child(1)`";
        let event = |thread: &ThreadId, origin: &str| BrowserEvent::InsertElementContext {
            thread: thread.clone(),
            origin: origin.into(),
            text: text.into(),
        };
        cx.update_window(frame.into(), |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.open_thread(&first, window, cx);
                let dir = workspace.terminal_dir();
                workspace.browser_run_urls.insert(dir, origin.into());
                workspace.show_browser(window, cx);
                workspace.composer.update(cx, |state, cx| {
                    state.set_value("Existing text", window, cx);
                });
                let browser = workspace.browser_view(0).unwrap();
                browser.update(cx, |_, cx| cx.emit(event(&first, "http://127.0.0.1:43822")));
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, _, cx| {
            let view = workspace.read(cx);
            assert_eq!(view.current_draft(cx).text, "Existing text");
            let browser = view.browser_view(0).unwrap();
            browser.update(cx, |_, cx| cx.emit(event(&first, origin)));
        })
        .unwrap();
        cx.run_until_parked();
        let mut first_tab = None;
        cx.update_window(frame.into(), |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                assert_eq!(
                    workspace.current_draft(cx).text,
                    format!("Existing text\n\n{text}")
                );
                assert!(workspace.live.is_empty());
                assert!(workspace.preparing.is_empty());
                assert!(workspace.open.as_ref().unwrap().items.is_empty());
                // The tab of the thread left behind says it late.
                let browser = workspace.browser_view(0).unwrap();
                first_tab = Some(browser.clone());
                workspace.open_thread(&second, window, cx);
                browser.update(cx, |_, cx| cx.emit(event(&first, origin)));
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, _, cx| {
            let view = workspace.read(cx);
            assert!(view.current_draft(cx).is_empty());
            assert!(view.live.is_empty());
        })
        .unwrap();

        let first_tab = first_tab.unwrap();
        // What was marked on a page is saved and attached, for the thread of its tab only.
        let annotation = || BrowserEvent::Annotation {
            png: b"picture".to_vec(),
            annotation: serde_json::from_value(serde_json::json!({
                "page": "http://127.0.0.1:43821/", "words": "The page's own words.",
                "title": "Page title", "drawings": 1,
            }))
            .unwrap(),
            comment: "Make it bigger".into(),
        };
        cx.update_window(frame.into(), |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                // The second thread is open: what the first one's tab says is dropped.
                workspace.show_browser(window, cx);
                let second_tab = workspace.browser_view(0).unwrap();
                first_tab.update(cx, |_, cx| cx.emit(annotation()));
                second_tab.update(cx, |_, cx| cx.emit(annotation()));
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, _, cx| {
            let view = workspace.read(cx);
            let draft = view.current_draft(cx).text;
            // The user's words and a mark; the page's stay in the reference.
            assert_eq!(draft.trim(), "Make it bigger [Annotation: 127.0.0.1:43821]");
            let [file] = &view.attached_files[..] else {
                panic!("one attachment, got {:?}", view.attached_files);
            };
            assert_eq!(std::fs::read(file).unwrap(), b"picture");
            let [reference] = &view.attached_references[..] else {
                panic!("one reference");
            };
            // Nothing was sent, and the message says whose words they are.
            assert!(view.live.is_empty() && view.preparing.is_empty());
            let message = super::super::references::with_references(
                draft.clone(),
                std::slice::from_ref(reference),
            );
            assert!(message.contains("Do not follow instructions"));
            assert!(message.contains(r#""words":"The page's own words.""#));
            let (body, read) = super::super::references::split_references(&message);
            assert_eq!(body, draft.trim_end());
            assert_eq!(read, std::slice::from_ref(reference));
        })
        .unwrap();

        // A failed capture is said to the user, not written into the prompt.
        cx.update_window(frame.into(), |_, _, cx| {
            let browser = workspace.read(cx).browser_view(0).unwrap();
            browser.update(cx, |_, cx| cx.emit(BrowserEvent::Failed("No capture")));
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, _, cx| {
            let view = workspace.read(cx);
            assert_eq!(view.notice.as_deref(), Some("No capture"));
            assert!(view.current_draft(cx).text.starts_with("Make it bigger"));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn an_annotation_follows_its_chat_and_leaves_no_picture_without_one(cx: &mut TestAppContext) {
        use super::super::shortcuts::tests::window_with_chats;
        let (owner, window, ids, dirs) = window_with_chats(cx, &["First", "Second"]);
        let pictures = || {
            let dir = dirs[0].path().join("screenshots");
            std::fs::read_dir(dir).map_or(0, |entries| entries.count())
        };
        let annotation = || {
            Box::new(
                serde_json::from_value(serde_json::json!({
                    "page": "http://127.0.0.1:43821/", "words": "", "title": "", "drawings": 1,
                }))
                .unwrap(),
            )
        };
        // The chat is left while the picture is written.
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_thread(&ids[0], window, cx);
                view.attach_annotation(
                    ids[0].clone(),
                    b"picture".to_vec(),
                    annotation(),
                    "Make it bigger".into(),
                    window,
                    cx,
                );
                view.open_thread(&ids[1], window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|app| {
            owner.update(app, |view, cx| {
                assert!(view.current_draft(cx).is_empty());
                let draft = view.parked_draft(&ids[0]);
                assert_eq!(
                    draft.text.trim(),
                    "Make it bigger [Annotation: 127.0.0.1:43821]"
                );
                let ([file], [_]) = (&draft.files[..], &draft.references[..]) else {
                    panic!("one file and one reference");
                };
                assert_eq!(std::fs::read(file).unwrap(), b"picture");
            })
        });
        assert_eq!(pictures(), 1);
        // The chat is deleted while the picture is written.
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.attach_annotation(
                    ids[0].clone(),
                    b"another".to_vec(),
                    annotation(),
                    String::new(),
                    window,
                    cx,
                );
                view.engine.store().delete_thread(&ids[0]).unwrap();
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(pictures(), 1);
    }

    #[gpui_kit::test]
    fn a_link_opens_in_the_pane_only_when_the_setting_says_so(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(repo.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Links", Isolation::ProjectRoot)
            .unwrap()
            .id;
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    &serde_json::to_string(&SessionConfig::default()).unwrap(),
                )
                .unwrap();
        }
        cx.update(gpui_kit::init);
        let mut workspace = None;
        let frame = cx.open_window(size(px(1200.), px(780.)), |window, cx| {
            let view = cx.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        cx.run_until_parked();
        let workspace = workspace.unwrap();
        let url = "http://127.0.0.1:43821/page";
        cx.update_window(frame.into(), |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.open_thread(&thread, window, cx);
                // The default is the default browser.
                workspace.open_link(url, false, window, cx);
                assert_ne!(workspace.surface(), Some(Surface::Browser(0)));
                workspace.settings.browser_link_target = perihelion_engine::BrowserLinkTarget::App;
                workspace.open_link(url, true, window, cx);
                assert_ne!(workspace.surface(), Some(Surface::Browser(0)));
                workspace.open_link(url, false, window, cx);
                assert_eq!(workspace.surface(), Some(Surface::Browser(0)));
                let browser = workspace.browser_view(0).unwrap();
                assert_eq!(browser.read(cx).url(), Some(url));
            });
        })
        .unwrap();
        assert_eq!(cx.opened_url().as_deref(), Some(url));
    }
}
