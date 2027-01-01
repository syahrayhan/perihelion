//! The right panel of a chat's own window: the chat's tabs, views made for that
//! window, and a width of its own. The main window shows no panel for the chat,
//! so each view is in one window at a time.
// shortcut: the views are read again when a turn ends and when a tab is opened,
// not after every tool call as in the main window. Submodules are offered in the
// diff of the main window only.

use super::item_tabs::Item as Linked;
use super::right_panel::{Surface, Tabs};
use super::*;
use crate::workspace::history_swipe::scrolls_sideways;
use crate::writer::Writer;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::menu::PopupMenuItem;
use perihelion_git::ItemRef;

/// Below this width the panel takes the whole window, above the message box.
const BESIDE_MIN_W: f32 = 820.;
/// What the chat keeps when the panel stands beside it.
const PANEL_W: f32 = 420.;

/// The surfaces a chat's window can open itself.
const OFFERED: [Surface; 5] = [
    Surface::Files,
    Surface::Terminal,
    Surface::Diff,
    Surface::PullRequest,
    Surface::Linked,
];

/// The views of one window's panel.
pub(super) struct PopoutPanel {
    columns: Entity<ResizableState>,
    explorer: Option<(Entity<FileExplorerView>, Subscription)>,
    review: Option<(PathBuf, Entity<ReviewView>, Subscription)>,
    pr: Option<(PathBuf, Entity<PrView>, Subscription)>,
    comments: PendingComments,
    pub(super) diff_box: Entity<CommentBox>,
    pub(super) file_box: Entity<CommentBox>,
    /// The tab whose view was read last, with its file.
    read: Option<(Surface, Option<PathBuf>)>,
    _comments: Subscription,
}

impl PopoutPanel {
    /// Its diff and file comment boxes.
    pub(super) fn boxes(&self) -> [Entity<CommentBox>; 2] {
        [self.diff_box.clone(), self.file_box.clone()]
    }

    /// The comments still being typed in this window.
    pub(super) fn typed(&self, cx: &App) -> Vec<crate::review_comment::ReviewComment> {
        [&self.diff_box, &self.file_box]
            .into_iter()
            .filter_map(|comment_box| comment_box.read(cx).draft(cx))
            .collect()
    }
}

/// Whether the window of a chat can show `tab`. The chats in tabs show again
/// when the chat returns to the main window, as in T3 Code.
fn shows_in_window(tab: Surface) -> bool {
    !matches!(
        tab,
        Surface::Thread(_) | Surface::Subagents | Surface::SideChat
    )
}

impl Workspace {
    /// Opens `surface` in the panel of the window of `id`, and raises it.
    pub(super) fn popped_show(&mut self, id: &ThreadId, surface: Surface, cx: &mut Context<Self>) {
        let surface = match surface {
            // The browser stays in the main window; its tab says so.
            Surface::Browser(0) => (self.right.tabs.get(id))
                .and_then(|tabs| {
                    let mut all = tabs.all.iter();
                    all.find(|tab| matches!(tab, Surface::Browser(_))).copied()
                })
                .unwrap_or(surface),
            _ => surface,
        };
        if !shows_in_window(surface) {
            return;
        }
        let tabs = self.right.tabs.entry(id.clone()).or_default();
        tabs.show(surface);
        if surface == Surface::Terminal {
            self.popped_hold_terminals(id);
            self.popped_new_terminal(id, true, cx);
        }
        if let Some(panel) = self.popped_panel_mut(id) {
            panel.read = None;
        }
        self.raise_popout(id, cx);
        cx.notify();
    }

    pub(super) fn popped_toggle(
        &mut self,
        id: &ThreadId,
        surface: Surface,
        cx: &mut Context<Self>,
    ) {
        let shown = self.popped_tab(id);
        if shown == Some(surface) {
            self.popped_toggle_panel(id, cx);
        } else {
            self.popped_show(id, surface, cx);
        }
    }

    pub(super) fn popped_toggle_panel(&mut self, id: &ThreadId, cx: &mut Context<Self>) {
        let tabs = self.right.tabs.entry(id.clone()).or_default();
        tabs.open = !tabs.open;
        if let Some(panel) = self.popped_panel_mut(id) {
            panel.read = None;
        }
        cx.notify();
    }

    pub(super) fn popped_toggle_size(&mut self, id: &ThreadId, cx: &mut Context<Self>) {
        if let Some(tabs) = self.right.tabs.get_mut(id).filter(|tabs| tabs.open) {
            tabs.maximized = !tabs.maximized;
            cx.notify();
        }
    }

    fn popped_panel_mut(&mut self, id: &ThreadId) -> Option<&mut PopoutPanel> {
        self.popouts.get_mut(id)?.panel.as_mut()
    }

    /// The tab on show in the window of `id`; none while its panel is closed.
    pub(super) fn popped_tab(&self, id: &ThreadId) -> Option<Surface> {
        let tabs = self.right.tabs.get(id).filter(|tabs| tabs.open)?;
        (tabs.active.filter(|tab| shows_in_window(*tab)))
            .or_else(|| tabs.all.iter().copied().find(|tab| shows_in_window(*tab)))
    }

    /// Closes the tab on show; `false` when the panel has none.
    pub(super) fn popped_close_shown(&mut self, id: &ThreadId, cx: &mut Context<Self>) -> bool {
        match self.popped_tab(id) {
            Some(surface) => {
                self.popped_close_tab(id, surface, cx);
                true
            }
            None if self.right.tabs.get(id).is_some_and(|tabs| tabs.open) => {
                self.popped_toggle_panel(id, cx);
                true
            }
            None => false,
        }
    }

    /// Closes a tab of the window of `id`. One holding text that would be lost
    /// stays, and the window says why.
    pub(super) fn popped_close_tab(
        &mut self,
        id: &ThreadId,
        surface: Surface,
        cx: &mut Context<Self>,
    ) {
        if let Some(why) = self.popped_holds(id, surface, cx) {
            return self.refuse_popped(id, why, cx);
        }
        let Some(tabs) = self.right.tabs.get_mut(id) else {
            return;
        };
        tabs.retain(|tab| tab != surface);
        match surface {
            Surface::File(file) => {
                if let (Some(file), Some((explorer, _))) = (
                    tabs.files.remove(&file),
                    (self.popouts.get(id))
                        .and_then(|popout| popout.panel.as_ref()?.explorer.as_ref()),
                ) {
                    let path = file.path;
                    explorer.update(cx, |files, cx| files.forget(&path, cx));
                }
            }
            Surface::Item(slot) => {
                if let Some(item) = tabs.items.remove(&slot) {
                    Self::retire_item(&mut self.right.kept, id, item, cx);
                }
            }
            Surface::Diff => {
                if let Some(panel) = self.popped_panel_mut(id)
                    && let Some((dir, view, _)) = panel.review.take()
                {
                    self.keep_review(dir, view, cx);
                }
            }
            Surface::PullRequest => {
                if let Some(panel) = self.popped_panel_mut(id)
                    && let Some((dir, view, _)) = panel.pr.take()
                {
                    self.keep_pr(dir, view, cx);
                }
            }
            Surface::Terminal => {
                if let Some(popout) = self.popouts.get_mut(id) {
                    popout.shells = None;
                }
            }
            _ => {}
        }
        cx.notify();
    }

    /// What `surface` holds that closing it would throw away.
    fn popped_holds(&self, id: &ThreadId, surface: Surface, cx: &App) -> Option<&'static str> {
        let tabs = self.right.tabs.get(id)?;
        let panel = self.popouts.get(id)?.panel.as_ref();
        match surface {
            Surface::File(file) => {
                let rel = tabs.files.get(&file)?.rel();
                let (explorer, _) = panel?.explorer.as_ref()?;
                (explorer.read(cx).is_unsaved(&rel, cx))
                    .then_some("Save the file before closing its tab.")
            }
            Surface::Item(slot) => (tabs.items.get(&slot)?.unsent(cx))
                .then_some("Send or clear what you typed there before closing its tab."),
            _ => None,
        }
    }

    fn keep_review(&mut self, dir: PathBuf, view: Entity<ReviewView>, cx: &App) {
        if view.read(cx).holds_state(cx) && !self.reviews.iter().any(|(at, _)| *at == dir) {
            self.reviews.push((dir, view));
        }
    }

    fn keep_pr(&mut self, dir: PathBuf, view: Entity<PrView>, cx: &App) {
        if view.read(cx).holds_state(cx) && !self.pull_requests.iter().any(|(at, _)| *at == dir) {
            self.pull_requests.push((dir, view));
        }
    }

    /// Gives back what a closing window held: typed comments go to the chat's
    /// draft, and views holding typed text wait for the main window.
    pub(super) fn release_popped_panel(
        &mut self,
        id: &ThreadId,
        panel: Option<PopoutPanel>,
        cx: &mut Context<Self>,
    ) {
        self.rehome_items(id, cx);
        let Some(panel) = panel else { return };
        let typed = panel.typed(cx);
        if !typed.is_empty() {
            self.drafts
                .entry(id.clone())
                .or_default()
                .boxes
                .extend(typed);
        }
        if let Some((dir, view, _)) = panel.review {
            self.keep_review(dir, view, cx);
        }
        if let Some((dir, view, _)) = panel.pr {
            self.keep_pr(dir, view, cx);
        }
    }

    /// Item views belong to the window that made them: those holding nothing are
    /// dropped, to be made again where the chat is shown next.
    pub(super) fn rehome_items(&mut self, id: &ThreadId, cx: &App) {
        if let Some(tabs) = self.right.tabs.get_mut(id) {
            for tab in tabs.items.values_mut() {
                tab.drop_idle_view(cx);
            }
        }
    }

    /// Shows `path` of the chat's folder in a tab of its window.
    pub(super) fn popped_open_file(
        &mut self,
        id: &ThreadId,
        path: &std::path::Path,
        kept: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(workdir) = self.draft_workdir(id) else {
            return;
        };
        let path = path.strip_prefix(&workdir).unwrap_or(path).to_path_buf();
        let explorer = (self.popouts.get(id))
            .and_then(|popout| popout.panel.as_ref()?.explorer.as_ref())
            .map(|(view, _)| view.clone());
        let tabs = self.right.tabs.entry(id.clone()).or_default();
        let file = tabs.file_tab(path, kept, |tab| {
            explorer
                .as_ref()
                .is_some_and(|view| view.read(cx).is_unsaved(&tab.rel(), cx))
        });
        self.popped_show(id, Surface::File(file), cx);
    }

    /// Shows a pull request or issue in a tab of the window of `id`.
    pub(super) fn popped_open_item(&mut self, id: &ThreadId, item: Linked, cx: &mut Context<Self>) {
        let tabs = self.right.tabs.entry(id.clone()).or_default();
        match tabs.item_tab_for(item) {
            Ok(slot) => self.popped_show(id, Surface::Item(slot), cx),
            Err(why) => self.refuse_popped(id, why, cx),
        }
    }

    /// A link clicked in the window of `id`: a file or a pull request opens in
    /// its panel, a web page in the system browser.
    pub(super) fn popped_link(&mut self, id: &ThreadId, url: &str, cx: &mut Context<Self>) {
        if let Some((path, _)) =
            (self.draft_workdir(id)).and_then(|workdir| file_links::file_in(&workdir, url))
        {
            return self.popped_open_file(id, &path, false, cx);
        }
        if self.settings.pull_request_links_open_in_app
            && let Some(item) = ItemRef::parse(url)
        {
            let item = match item.issue {
                true => Linked::Issue(IssueKey::Repository(item.repo, item.number)),
                false => Linked::Pull(item.repo, item.number),
            };
            return self.popped_open_item(id, item, cx);
        }
        if (perihelion_engine::is_web_link(url) || incoming::is_web_page(url))
            && let Err(reason) = crate::links::open_url(url, cx)
        {
            self.refuse_popped(id, reason, cx);
        }
    }

    /// Reads the window's views again after the chat's turn ended.
    pub(super) fn refresh_popped_panel(&mut self, id: &ThreadId, cx: &mut Context<Self>) {
        self.load_popped_details(id, cx);
        let Some(panel) = self.popped_panel_mut(id) else {
            return;
        };
        if let Some((_, review, _)) = &panel.review {
            review.update(cx, |view, cx| view.refresh(cx));
        }
        let explorer = panel.explorer.as_ref().map(|(view, _)| view.clone());
        if let Some(explorer) = explorer {
            explorer.update(cx, |view, cx| view.refresh(cx));
            self.read_popped_changes(id, explorer, cx);
        }
    }

    /// Shows in every window's pull request view how its chat's shipping stands.
    pub(super) fn refresh_popped_ship(&self, cx: &mut Context<Self>) {
        for popout in self.popouts.values() {
            if let Some((_, view, _)) = popout.panel.as_ref().and_then(|p| p.pr.as_ref()) {
                let state = self.ship_status_of(&popout.pane.thread);
                view.update(cx, |view, cx| view.set_ship(state, cx));
            }
        }
    }

    /// Marks the changed files in the window's file list, off the UI thread.
    fn read_popped_changes(
        &self,
        id: &ThreadId,
        explorer: Entity<FileExplorerView>,
        cx: &mut Context<Self>,
    ) {
        let (engine, id) = (self.engine.clone(), id.clone());
        cx.spawn(async move |_, cx| {
            let changes = cx
                .background_spawn(async move { engine.changes(&id).unwrap_or_default() })
                .await;
            explorer.update(cx, |view, cx| view.set_changes(changes, cx));
        })
        .detach();
    }

    fn new_popped_panel(
        &mut self,
        id: &ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> PopoutPanel {
        let comments: PendingComments = cx.new(|_| Vec::new());
        let diff_box = CommentBox::new(comments.clone(), window, cx);
        let file_box = CommentBox::new(comments.clone(), window, cx);
        let chat = id.clone();
        let watch = cx.observe(&comments, move |this, comments, cx| {
            let list = comments.read(cx).clone();
            let draft = this.parked_draft(&chat);
            if draft.comments != list {
                draft.comments = list;
                this.schedule_composer_draft_save(cx);
                cx.notify();
            }
        });
        // What was being typed in the main window before is typed on here.
        for typed in std::mem::take(&mut self.parked_draft(id).boxes) {
            let into = match typed.side {
                Some(_) => &diff_box,
                None => &file_box,
            };
            into.update(cx, |held, cx| held.set_draft(Some(typed), window, cx));
        }
        PopoutPanel {
            columns: cx.new(|_| ResizableState::default()),
            explorer: None,
            review: None,
            pr: None,
            comments,
            diff_box,
            file_box,
            read: None,
            _comments: watch,
        }
    }

    /// Makes or reads again the view of the tab the window just came to.
    fn ensure_popped_view(
        &mut self,
        id: &ThreadId,
        panel: &mut PopoutPanel,
        surface: Surface,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(thread) = self
            .popouts
            .get(id)
            .map(|popout| popout.pane.thread.clone())
        else {
            return;
        };
        let Ok(workdir) = self.engine.workdir(&thread) else {
            return;
        };
        let path = match surface {
            Surface::File(file) => (self.right.tabs.get(id))
                .and_then(|tabs| tabs.files.get(&file))
                .map(|tab| tab.path.clone()),
            _ => None,
        };
        let now = Some((surface, path));
        if panel.read == now {
            return;
        }
        panel.read = now;
        match surface {
            // A tab the chat already had when it left the main window.
            Surface::Terminal => self.popped_hold_terminals(id),
            Surface::Files | Surface::File(_) => {
                if panel.explorer.is_none() {
                    panel.explorer = Some(self.popped_explorer(id, workdir, panel, window, cx));
                }
                let rel = match surface {
                    Surface::File(file) => (self.right.tabs.get(id))
                        .and_then(|tabs| tabs.files.get(&file))
                        .map(|tab| tab.rel()),
                    _ => None,
                };
                if let Some((explorer, _)) = &panel.explorer {
                    explorer.update(cx, |view, cx| match rel {
                        Some(rel) => view.show(&rel, window, cx),
                        None => view.close_file(cx),
                    });
                }
            }
            Surface::Diff => match &panel.review {
                Some((_, view, _)) => view.update(cx, |view, cx| view.refresh(cx)),
                None => {
                    panel.review = Some(self.popped_review(id, &thread, workdir, panel, window, cx))
                }
            },
            Surface::PullRequest => match &panel.pr {
                Some((_, view, _)) => view.update(cx, |view, cx| view.refresh(cx)),
                None => panel.pr = Some(self.popped_pr(id, &thread, workdir, window, cx)),
            },
            Surface::Item(slot) => {
                let project = (self.projects.iter())
                    .find(|entry| entry.project.id == thread.project_id)
                    .map(|entry| entry.project.clone());
                if let Some(project) = project {
                    self.ensure_item_in(id.clone(), slot, (&workdir, &project), window, cx);
                }
            }
            _ => {}
        }
    }

    fn popped_explorer(
        &mut self,
        id: &ThreadId,
        workdir: PathBuf,
        panel: &PopoutPanel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<FileExplorerView>, Subscription) {
        let view = cx.new(|cx| FileExplorerView::new(workdir, Vec::new(), window, cx));
        view.update(cx, |view, cx| {
            view.set_pending_comments(panel.comments.clone(), panel.file_box.clone(), cx);
            view.set_prefs(self.settings.file_view, cx);
        });
        self.read_popped_changes(id, view.clone(), cx);
        let chat = id.clone();
        let subscription = cx.subscribe_in(
            &view,
            window,
            move |this, _, event: &FileExplorerEvent, window, cx| {
                match event {
                    FileExplorerEvent::Open { rel, kept } => {
                        this.popped_open_file(&chat, std::path::Path::new(rel), *kept, cx)
                    }
                    FileExplorerEvent::Arrived(rel) => {
                        if this.popped_tab(&chat) == Some(Surface::Files) {
                            this.popped_open_file(&chat, std::path::Path::new(rel), false, cx)
                        }
                    }
                    FileExplorerEvent::Edited(rel) => {
                        if let Some(tabs) = this.right.tabs.get_mut(&chat) {
                            tabs.keep_file(rel);
                        }
                    }
                    FileExplorerEvent::Renamed { root, from, to } => {
                        this.rename_file_tabs(root, from, to, window, cx)
                    }
                    FileExplorerEvent::MentionFile(path) => this.popped_mention(&chat, path, cx),
                    FileExplorerEvent::CopyMention(path) => cx
                        .write_to_clipboard(gpui_kit::ClipboardItem::new_string(mention_ref(path))),
                    FileExplorerEvent::OpenInBrowser(path) => {
                        if let Ok(url) = url::Url::from_file_path(path)
                            && let Err(reason) = crate::links::open_url(url.as_str(), cx)
                        {
                            this.refuse_popped(&chat, reason, cx);
                        }
                    }
                    FileExplorerEvent::PrefsChanged(prefs) => {
                        this.edit_settings(|settings| settings.file_view = *prefs, cx)
                    }
                    FileExplorerEvent::FileSaved(_) => this.refresh_popped_panel(&chat, cx),
                    FileExplorerEvent::Close => this.popped_close_tab(&chat, Surface::Files, cx),
                }
                cx.notify();
            },
        );
        (view, subscription)
    }

    /// Appends ` @path ` to the draft of `id`.
    pub(super) fn popped_mention(&mut self, id: &ThreadId, path: &str, cx: &mut Context<Self>) {
        let text = &mut self.parked_draft(id).text;
        if !text.is_empty() && !text.ends_with(char::is_whitespace) {
            text.push(' ');
        }
        text.push_str(&mention_ref(path));
        text.push(' ');
        self.schedule_composer_draft_save(cx);
        cx.notify();
    }

    fn popped_review(
        &mut self,
        id: &ThreadId,
        thread: &Thread,
        workdir: PathBuf,
        panel: &PopoutPanel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (PathBuf, Entity<ReviewView>, Subscription) {
        // A kept view with typed text comes along, unless the main window has it on show.
        let main = self.review.as_ref().map(|(view, _)| view.entity_id());
        let kept = self
            .reviews
            .iter()
            .position(|(dir, view)| *dir == workdir && Some(view.entity_id()) != main);
        let view = match kept {
            Some(at) => {
                let view = self.reviews.remove(at).1;
                view.update(cx, |view, cx| view.refresh(cx));
                view
            }
            None => {
                let view = cx.new(|cx| ReviewView::new(workdir.clone(), window, cx));
                let mode = diff_mode_for(self.settings.default_diff_layout);
                view.update(cx, |review, cx| {
                    review.set_view(self.settings.diff_view, cx);
                    review.set_diff_mode(mode, cx);
                    review.set_diff_options(
                        self.settings.diff_ignore_whitespace,
                        self.settings.diff_files_collapsed,
                        cx,
                    );
                });
                view
            }
        };
        let repositories = self.review_repositories_of(thread, &workdir, &[]);
        view.update(cx, |review, cx| {
            review.set_engine(self.engine.clone());
            review.set_thread(id.as_str(), cx);
            review.set_repositories(repositories, cx);
            review.set_pending_comments(panel.comments.clone(), panel.diff_box.clone(), cx);
            review.set_git_actions(self.settings.show_git_actions, cx);
            review.set_writer(Writer::new(&self.engine, id), window, cx);
        });
        let chat = id.clone();
        let subscription = cx.subscribe_in(
            &view,
            window,
            move |this, view, event: &ReviewEvent, _, cx| {
                match event {
                    ReviewEvent::OpenFile(path) => this.popped_open_file(&chat, path, false, cx),
                    &ReviewEvent::ViewChanged(change) => this.keep_diff_view(change, cx),
                    ReviewEvent::ChangesReverted => this.refresh_popped_panel(&chat, cx),
                    ReviewEvent::BranchCreated(branch) => this.note_branch_of(&chat, branch, cx),
                    // Comparisons are set up and picked in the main window.
                    ReviewEvent::ShowCandidate(_) | ReviewEvent::PickCandidate { .. } => {}
                    &ReviewEvent::ShowGitActions(shown) => {
                        this.show_git_actions(shown, cx);
                        view.update(cx, |view, cx| view.set_git_actions(shown, cx));
                    }
                }
                cx.notify();
            },
        );
        (workdir, view, subscription)
    }

    fn popped_pr(
        &mut self,
        id: &ThreadId,
        thread: &Thread,
        workdir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (PathBuf, Entity<PrView>, Subscription) {
        let layout = PrLayout::Panel;
        let main = self.pr_view.as_ref().map(|(view, _)| view.entity_id());
        let kept = self
            .pull_requests
            .iter()
            .position(|(dir, view)| *dir == workdir && Some(view.entity_id()) != main);
        let view = match kept {
            Some(at) => {
                let view = self.pull_requests.remove(at).1;
                view.update(cx, |view, cx| {
                    view.set_layout(layout, cx);
                    view.refresh(cx);
                });
                view
            }
            None => {
                let engine = self.engine.clone();
                let dir = workdir.clone();
                cx.new(|cx| PrView::new(engine, dir, layout, window, cx))
            }
        };
        let (auto_fix, auto_send) = (self.auto_fix_of(thread), self.auto_send_of(thread));
        let ship = self.ship_status_of(thread);
        view.update(cx, |view, cx| {
            view.set_auto_fix(auto_fix, cx);
            view.set_auto_send(auto_send, cx);
            view.set_ship(ship, cx);
            view.set_writer(Writer::new(&self.engine, id), cx);
            view.set_project(thread.project_id.clone());
        });
        let chat = id.clone();
        let subscription = cx.subscribe_in(&view, window, move |this, _, event, window, cx| {
            this.popped_pr_event(&chat, Surface::PullRequest, event, window, cx)
        });
        (workdir, view, subscription)
    }

    /// What a pull request view in the window of `id` asks for; `of` is its tab.
    pub(super) fn popped_pr_event(
        &mut self,
        id: &ThreadId,
        of: Surface,
        event: &PrViewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let chat = id.clone();
        let Ok(Some(thread)) = self.engine.store().get_thread(id) else {
            return;
        };
        let view = (self.popouts.get(id))
            .and_then(|popout| popout.panel.as_ref()?.pr.as_ref())
            .map(|(_, view, _)| view.clone());
        match event {
            PrViewEvent::Close => self.popped_close_tab(id, of, cx),
            PrViewEvent::CheckedOut(_) => self.refresh_popped_panel(id, cx),
            PrViewEvent::OpenPull(repo, number) => {
                self.popped_open_item(id, Linked::Pull(repo.clone(), *number), cx)
            }
            PrViewEvent::SetAutoFix(enabled) => self.set_auto_fix_of(&thread, view, *enabled, cx),
            PrViewEvent::SetAutoSendReview(enabled) => {
                self.set_auto_send_of(&thread, view, *enabled, cx)
            }
            PrViewEvent::AddToChat(text) => {
                let draft = &mut self.parked_draft(id).text;
                if !draft.trim().is_empty() {
                    draft.push_str("\n\n");
                }
                draft.push_str(text);
                self.schedule_composer_draft_save(cx);
            }
            PrViewEvent::LinkToThread { url, title } => {
                self.link_item(chat, url.clone(), title.clone(), cx)
            }
            PrViewEvent::Changed(_) | PrViewEvent::IssuesChanged => {
                self.refresh_popped_panel(id, cx)
            }
            // A turn starts from the main window, by the chat's id.
            PrViewEvent::FixChecks => {
                self.in_main(cx, move |this, window, cx| {
                    this.fix_checks_of(chat, view, window, cx)
                });
            }
            PrViewEvent::SendReview => {
                self.in_main(cx, move |this, window, cx| {
                    this.send_review_of(chat, view, window, cx)
                });
            }
            PrViewEvent::UpdateBranch => {
                self.in_main(cx, move |this, window, cx| {
                    this.update_from_base_of(&chat, window, cx)
                });
            }
            PrViewEvent::Ship(true) => self.confirm_ship_of(&thread, window, cx),
            PrViewEvent::Ship(false) => self.stop_shipping_of(&thread.id, cx),
            // New chats and the list pages belong to the main window.
            PrViewEvent::OpenThread(_)
            | PrViewEvent::StartFromIssue(_)
            | PrViewEvent::StartFromTrackerIssue { .. }
            | PrViewEvent::OpenPage => {
                let event = event.clone();
                self.in_main(cx, move |this, window, cx| {
                    window.activate_window();
                    this.popped_new_chat_event(&thread, &event, window, cx);
                });
            }
            PrViewEvent::IssueFiled(_) => {}
        }
        cx.notify();
    }

    fn popped_new_chat_event(
        &mut self,
        thread: &Thread,
        event: &PrViewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (engine, project) = (self.engine.clone(), thread.project_id.clone());
        match event {
            PrViewEvent::OpenThread(other) => {
                self.reload_projects();
                self.open_thread(other, window, cx);
            }
            PrViewEvent::StartFromIssue(issue) => {
                let issue = issue.clone();
                self.start_with_prompt(
                    move || engine.start_issue_thread(&project, &issue),
                    window,
                    cx,
                );
            }
            PrViewEvent::StartFromTrackerIssue { account, key } => {
                let (account, key) = (account.clone(), key.clone());
                self.start_with_prompt(
                    move || engine.start_tracker_thread(&project, &account, &key),
                    window,
                    cx,
                );
            }
            PrViewEvent::OpenPage => self.open_prs(window, cx),
            _ => {}
        }
    }

    /// Whether the panel stands over the chat in the window of `id`, which
    /// `window` is, and not beside it.
    pub(super) fn popped_panel_covers(&self, id: &ThreadId, window: &Window) -> bool {
        let tabs = self.right.tabs.get(id).filter(|tabs| tabs.open);
        let narrow = window.viewport_size().width < px(BESIDE_MIN_W);
        tabs.is_some_and(|tabs| tabs.maximized || narrow)
    }

    /// Whether the window of `id`, which `window` is, shows its message box:
    /// neither the panel nor a question stands in its place.
    pub(super) fn popped_box_shown(&self, id: &ThreadId, window: &Window) -> bool {
        !self.popped_panel_covers(id, window) && self.question_card_of(id).is_none()
    }

    /// The panel of the window of `id` beside `chat`, or over it in a narrow window.
    pub(super) fn render_popped_body(
        &mut self,
        id: &ThreadId,
        chat: AnyElement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !self.right.tabs.get(id).is_some_and(|tabs| tabs.open) {
            return chat;
        }
        let mut panel = match self.popouts.get_mut(id).and_then(|p| p.panel.take()) {
            Some(panel) => panel,
            None => self.new_popped_panel(id, window, cx),
        };
        // The draft may have lost or gained comments: sent, or added from outside.
        let held = (self.drafts.get(id)).map_or_else(Vec::new, |draft| draft.comments.clone());
        if *panel.comments.read(cx) != held {
            panel.comments.update(cx, |list, cx| {
                *list = held;
                cx.notify();
            });
        }
        let surface = self.popped_tab(id);
        if let Some(surface) = surface {
            self.ensure_popped_view(id, &mut panel, surface, window, cx);
        }
        let column = self.render_popped_column(id, &panel, surface, cx);
        let columns = panel.columns.clone();
        if let Some(popout) = self.popouts.get_mut(id) {
            popout.panel = Some(panel);
        }
        if self.popped_panel_covers(id, window) {
            return column;
        }
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(
                h_resizable("popout-columns")
                    .with_state(&columns)
                    .child(resizable_panel().child(v_flex().size_full().min_w_0().child(chat)))
                    .child(
                        resizable_panel()
                            .size(px(PANEL_W))
                            .size_range(px(280.)..px(4000.))
                            .child(column),
                    ),
            )
            .into_any_element()
    }

    fn render_popped_column(
        &mut self,
        id: &ThreadId,
        panel: &PopoutPanel,
        surface: Option<Surface>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let note = |text: &'static str, cx: &mut Context<Self>| {
            let back = id.clone();
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .p_4()
                .child(
                    div()
                        .id("popout-main-only")
                        .test_support()
                        .text_sm()
                        .text_center()
                        .text_color(cx.theme().muted_foreground)
                        .child(text),
                )
                .child(
                    Button::new("popout-main-return")
                        .outline()
                        .small()
                        .label("Return to main window")
                        .on_click(cx.listener(move |this, _, _, cx| this.return_popout(&back, cx))),
                )
                .into_any_element()
        };
        let view = |view: Option<AnyElement>| view.unwrap_or_else(|| div().into_any_element());
        let content = match surface {
            None => self.render_popped_launcher(id, cx),
            Some(Surface::Files | Surface::File(_)) => {
                view((panel.explorer.as_ref()).map(|(view, _)| view.clone().into_any_element()))
            }
            Some(Surface::Diff) => {
                view((panel.review.as_ref()).map(|(_, view, _)| view.clone().into_any_element()))
            }
            Some(Surface::PullRequest) => {
                view((panel.pr.as_ref()).map(|(_, view, _)| view.clone().into_any_element()))
            }
            Some(Surface::Item(slot)) => view(
                (self.right.tabs.get(id))
                    .and_then(|tabs| tabs.items.get(&slot))
                    .and_then(|tab| tab.shown_view()),
            ),
            Some(Surface::Linked) => self.render_linked_panel_of(id, cx),
            Some(Surface::Browser(_) | Surface::AgentBrowser(_)) => {
                note("Return to main window to view browser", cx)
            }
            Some(Surface::Device(_)) => note("Return to main window to view the device", cx),
            Some(Surface::Terminal) => self.render_popped_terminal(id, cx),
            Some(Surface::Thread(_) | Surface::Subagents | Surface::SideChat) => view(None),
        };
        let strip = self.render_popped_strip(id, surface, cx);
        v_flex()
            .id("popout-panel")
            .test_support()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .border_l_1()
            .border_color(cx.theme().border)
            .child(strip)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .child(content),
            )
            .into_any_element()
    }

    fn render_popped_launcher(&self, id: &ThreadId, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .children(OFFERED.map(|surface| {
                let chat = id.clone();
                Button::new(SharedString::from(format!("popout-open-{}", surface.id())))
                    .outline()
                    .small()
                    .icon(surface.icon())
                    .label(surface.label())
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.popped_show(&chat, surface, cx)),
                    )
            }))
            .into_any_element()
    }

    fn render_popped_strip(
        &self,
        id: &ThreadId,
        active: Option<Surface>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let empty = Tabs::default();
        let tabs = self.right.tabs.get(id).unwrap_or(&empty);
        let shown = tabs.all.iter().copied().filter(|tab| shows_in_window(*tab));
        let tabs: Vec<_> = shown
            .map(|tab| {
                let title: SharedString = match tab {
                    Surface::File(file) => (tabs.files.get(&file))
                        .and_then(|file| file.path.file_name())
                        .map_or_else(
                            || tab.label().into(),
                            |name| name.to_string_lossy().into_owned().into(),
                        ),
                    Surface::Item(slot) => (tabs.items.get(&slot))
                        .map_or_else(|| tab.label().into(), |item| item.title(cx).into()),
                    _ => tab.label().into(),
                };
                let (chat, close) = (id.clone(), id.clone());
                h_flex()
                    .flex_none()
                    .child(
                        Button::new(SharedString::from(format!("popout-tab-{}", tab.id())))
                            .ghost()
                            .xsmall()
                            .icon(tab.icon())
                            .label(title.clone())
                            .selected(active == Some(tab))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.popped_show(&chat, tab, cx)),
                            ),
                    )
                    .child(
                        Button::new(SharedString::from(format!("popout-close-{}", tab.id())))
                            .ghost()
                            .xsmall()
                            .icon(IconName::X)
                            .accessibility_label(format!("Close {title}"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.popped_close_tab(&close, tab, cx)
                            })),
                    )
            })
            .collect();
        let (owner, chat) = (cx.entity().downgrade(), id.clone());
        h_flex()
            .flex_none()
            .w_full()
            .min_w_0()
            .px_1()
            .py_1()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .id("popout-tabs")
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .overflow_x_scroll()
                    .on_scroll(scrolls_sideways)
                    .children(tabs),
            )
            .child(
                Button::new("popout-add-tab")
                    .ghost()
                    .xsmall()
                    .flex_none()
                    .icon(IconName::Plus)
                    .accessibility_label("Add panel surface")
                    .dropdown_menu(move |menu, _, _| {
                        OFFERED.into_iter().fold(menu, |menu, surface| {
                            let (owner, chat) = (owner.clone(), chat.clone());
                            menu.item(PopupMenuItem::new(surface.label()).on_click(
                                move |_, _, cx| {
                                    let _ = owner.update(cx, |this, cx| {
                                        this.popped_show(&chat, surface, cx)
                                    });
                                },
                            ))
                        })
                    }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests;
