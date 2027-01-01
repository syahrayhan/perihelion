//! Pull requests and issues beside the chat, a tab each, as in T3 Code. Each tab has a view
//! of its own, so what is done there is done to its item in its repository. The chat's own
//! pull request keeps the "Pull request" tab. Only the tab on show reads from the host.

use gpui_kit::component::{WindowExt as _, button::ButtonVariant};
use perihelion_git::{ItemRef, RepoId};

use super::right_panel::{Surface, Tabs};
use super::*;
use crate::menus::Entry;
use crate::pr_view::{IssueKey, ItemState, PrView};
use crate::writer::Writer;

/// The most pull request and issue tabs one chat can have.
pub(super) const MAX_ITEM_TABS: usize = 12;

/// What a tab holds.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Item {
    Pull(RepoId, u64),
    Issue(IssueKey),
}

impl Item {
    fn is(&self, other: &Item) -> bool {
        match (self, other) {
            (Self::Pull(a, m), Self::Pull(b, n))
            | (Self::Issue(IssueKey::Repository(a, m)), Self::Issue(IssueKey::Repository(b, n))) => {
                m == n && a.same(b)
            }
            _ => self == other,
        }
    }

    /// `#12`, or the key of a Linear or Jira issue.
    pub(super) fn reference(&self) -> String {
        match self {
            Self::Pull(_, number) | Self::Issue(IssueKey::Repository(_, number)) => {
                format!("#{number}")
            }
            Self::Issue(IssueKey::Tracker(_, key)) => key.clone(),
        }
    }

    /// The address, where the item itself says it; a tracker's issue has it once read.
    fn url(&self) -> Option<String> {
        match self {
            Self::Pull(repo, number) => Some(ItemRef::url(repo, *number, false)),
            Self::Issue(IssueKey::Repository(repo, number)) => {
                Some(ItemRef::url(repo, *number, true))
            }
            Self::Issue(IssueKey::Tracker(..)) => None,
        }
    }
}

/// The view behind a tab, made when the tab is first on show.
struct ItemView {
    view: Entity<PrView>,
    _events: Subscription,
}

pub(super) struct ItemTab {
    item: Item,
    view: Option<ItemView>,
}

/// The view of a closed tab whose change is still on its way to the host. Dropping it would
/// cancel the change.
pub(super) struct KeptItem {
    chat: ThreadId,
    item: Item,
    // Still subscribed: a checkout that ends now has a chat to list.
    of: ItemView,
}

impl ItemTab {
    /// `#12 Title`, once the title is read.
    pub(super) fn title(&self, cx: &App) -> String {
        let reference = self.item.reference();
        let head = (self.view.as_ref()).and_then(|of| of.view.read(cx).item_head());
        match head {
            Some(head) => format!("{reference} {}", head.title),
            None => reference,
        }
    }

    pub(super) fn shown_view(&self) -> Option<AnyElement> {
        let of = self.view.as_ref()?;
        Some(of.view.clone().into_any_element())
    }

    /// Whether text typed there was not sent.
    pub(super) fn unsent(&self, cx: &App) -> bool {
        (self.view.as_ref()).is_some_and(|of| of.view.read(cx).has_unsaved_text(cx))
    }

    /// Lets go of a view that holds nothing, to be made again.
    pub(super) fn drop_idle_view(&mut self, cx: &App) {
        if (self.view.as_ref()).is_some_and(|of| !of.view.read(cx).holds_state(cx)) {
            self.view = None;
        }
    }
}

impl Tabs {
    /// The tab that holds `item`, made if there is none. `Err` says why there
    /// is no room for one.
    pub(super) fn item_tab_for(&mut self, item: Item) -> std::result::Result<u32, String> {
        if let Some((slot, _)) = self.items.iter().find(|(_, tab)| tab.item.is(&item)) {
            return Ok(*slot);
        }
        if self.items.len() >= MAX_ITEM_TABS {
            return Err(format!(
                "Can't open {}. A thread holds {MAX_ITEM_TABS} pull request and issue tabs; \
                 close one first.",
                item.reference()
            ));
        }
        self.next_item += 1;
        self.items
            .insert(self.next_item, ItemTab { item, view: None });
        Ok(self.next_item)
    }
}

impl Workspace {
    fn item_tab(&self, slot: u32) -> Option<&ItemTab> {
        let chat = &self.open.as_ref()?.thread.id;
        self.right.tabs.get(chat)?.items.get(&slot)
    }

    /// The open chat's tab that holds `item`.
    pub(super) fn item_slot(&self, item: &Item) -> Option<u32> {
        let chat = &self.open.as_ref()?.thread.id;
        let tabs = self.right.tabs.get(chat)?;
        let found = tabs.items.iter().find(|(_, tab)| tab.item.is(item));
        found.map(|(slot, _)| *slot)
    }

    /// Shows `item` beside the open chat, in the tab it has or in a new one.
    pub(super) fn open_item(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(chat) = self.popped_open_chat() {
            return self.popped_open_item(&chat, item, cx);
        }
        let Some(tabs) = self.tabs_mut() else { return };
        match tabs.item_tab_for(item) {
            Ok(slot) => self.open_surface(Surface::Item(slot), window, cx),
            Err(why) => {
                self.error_line(why);
                cx.notify();
            }
        }
    }

    /// Before each frame, so that every change of what is on screen counts: only the item tab
    /// on show reads from the host, it reads again when it comes back, and the open chat's
    /// views follow it to another folder.
    pub(super) fn settle_items(&self, cx: &mut Context<Self>) {
        let on_show = match (self.surface(), &self.open) {
            (Some(Surface::Item(slot)), Some(open)) => Some((&open.thread.id, slot)),
            _ => None,
        };
        for (chat, tabs) in &self.right.tabs {
            let open = self.open.as_ref().filter(|open| open.thread.id == *chat);
            for (slot, tab) in &tabs.items {
                let Some(of) = &tab.view else { continue };
                let shown = on_show == Some((chat, *slot))
                    || self.popped(chat) && self.popped_tab(chat) == Some(Surface::Item(*slot));
                of.view.update(cx, |view, cx| {
                    let moved =
                        open.is_some_and(|open| view.follow(&open.workdir, &open.project, cx));
                    let back = view.set_paused(!shown);
                    if shown && (moved || back) {
                        view.reread(cx);
                    }
                });
            }
        }
        for kept in &self.right.kept {
            kept.of.view.update(cx, |view, _| {
                view.set_paused(true);
            });
        }
    }

    /// Makes the view of the tab on show, or reads its item again.
    pub(super) fn ensure_item(&mut self, slot: u32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let (chat, folder) = (open.thread.id.clone(), open.workdir.clone());
        let project = open.project.clone();
        self.ensure_item_in(chat, slot, (&folder, &project), window, cx);
    }

    /// [`Self::ensure_item`] for a tab of `chat`, which works in `folder`.
    pub(super) fn ensure_item_in(
        &mut self,
        chat: ThreadId,
        slot: u32,
        (folder, project): (&std::path::Path, &Project),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = (self.right.tabs.get(&chat)).and_then(|tabs| tabs.items.get(&slot)) else {
            return;
        };
        if let Some(of) = &tab.view {
            return of.view.update(cx, |view, cx| {
                view.follow(folder, project, cx);
                view.reread(cx);
            });
        }
        let item = tab.item.clone();
        let kept = self
            .right
            .kept
            .iter()
            .position(|kept| kept.chat == chat && kept.item.is(&item));
        let kept = kept.map(|at| self.right.kept.remove(at).of.view);
        let fresh = kept.is_none();
        let view = kept.unwrap_or_else(|| {
            let engine = self.engine.clone();
            let folder = folder.to_path_buf();
            cx.new(|cx| PrView::new(engine, folder, PrLayout::Page, window, cx))
        });
        let writer = Writer::new(&self.engine, &chat);
        view.update(cx, |view, cx| {
            view.set_paused(false);
            view.set_writer(writer, cx);
            view.follow(folder, project, cx);
            if !fresh {
                return view.reread(cx);
            }
            match item {
                Item::Pull(repo, number) => view.show_of(Some(repo), number, cx),
                Item::Issue(IssueKey::Repository(repo, number)) => {
                    view.show_issue(Some(repo), number, window, cx)
                }
                Item::Issue(IssueKey::Tracker(account, key)) => {
                    view.show_tracker_issue(account, key, window, cx)
                }
            }
        });
        let of_chat = chat.clone();
        let events = cx.subscribe_in(&view, window, move |this, _, event, window, cx| {
            let chat = &of_chat;
            if this.popped(chat) {
                return this.popped_pr_event(chat, Surface::Item(slot), event, window, cx);
            }
            let here = this
                .open
                .as_ref()
                .is_some_and(|open| open.thread.id == *chat);
            match event {
                // The chat a checkout made is listed wherever the reader is by now, and
                // shown only to one who is still where they asked for it.
                PrViewEvent::OpenThread(_) if !here || this.page() != Panel::Chat => {
                    this.reload_projects();
                    cx.notify();
                }
                // Any other late answer about another chat's tab changes nothing on screen.
                _ if here => this.pr_event(Surface::Item(slot), event, window, cx),
                _ => {}
            }
        });
        let tab = (self.right.tabs.get_mut(&chat)).and_then(|tabs| tabs.items.get_mut(&slot));
        if let Some(tab) = tab {
            tab.view = Some(ItemView {
                view,
                _events: events,
            });
        }
    }

    pub(super) fn item_view(&self, slot: u32) -> Option<AnyElement> {
        let of = self.item_tab(slot)?.view.as_ref()?;
        Some(of.view.clone().into_any_element())
    }

    /// The view of every item tab of every chat.
    pub(super) fn item_tab_views(&self) -> impl Iterator<Item = &Entity<PrView>> {
        let tabs = self.right.tabs.values();
        let held = tabs.flat_map(|tabs| tabs.items.values());
        held.filter_map(|tab| tab.view.as_ref()).map(|of| &of.view)
    }

    /// [`Self::item_tab_views`] and those of closed tabs still writing.
    pub(super) fn item_views(&self) -> impl Iterator<Item = &Entity<PrView>> {
        let kept = self.right.kept.iter();
        self.item_tab_views().chain(kept.map(|kept| &kept.of.view))
    }

    /// `#12 Title`, once the title is read.
    pub(super) fn item_title(&self, slot: u32, cx: &App) -> Option<SharedString> {
        let tab = self.item_tab(slot)?;
        let reference = tab.item.reference();
        let head = tab
            .view
            .as_ref()
            .and_then(|of| of.view.read(cx).item_head());
        Some(match head {
            Some(head) => format!("{reference} {}", head.title).into(),
            None => reference.into(),
        })
    }

    /// The icon, its colour and the state in words of an item's tab.
    pub(super) fn item_mark(
        &self,
        slot: u32,
        cx: &App,
    ) -> Option<(IconName, gpui_kit::Hsla, Option<&'static str>)> {
        let tab = self.item_tab(slot)?;
        let head = tab
            .view
            .as_ref()
            .and_then(|of| of.view.read(cx).item_head());
        let muted = cx.theme().muted_foreground;
        Some(match head.map(|head| head.state) {
            Some(ItemState::Pull(state)) => {
                let (icon, color) = crate::pr_view::state_mark(state, cx);
                (icon, color, Some(super::tab_state::state_words(state)))
            }
            Some(ItemState::Issue { closed: true }) => {
                (IconName::CircleCheck, cx.theme().magenta, Some("closed"))
            }
            Some(ItemState::Issue { closed: false }) => (
                IconName::CircleDot,
                crate::theme::palette(cx).added,
                Some("open"),
            ),
            None if matches!(tab.item, Item::Pull(..)) => (IconName::GitPullRequest, muted, None),
            None => (IconName::CircleDot, muted, None),
        })
    }

    /// The number and address of the pull request in the tab, for the keys about it.
    pub(super) fn item_pull_link(&self, slot: u32) -> Option<(u64, String)> {
        match &self.item_tab(slot)?.item {
            Item::Pull(repo, number) => Some((*number, ItemRef::url(repo, *number, false))),
            Item::Issue(_) => None,
        }
    }

    /// The rows an item's tab adds to its menu.
    pub(super) fn item_entries(&self, slot: u32, owner: &WeakEntity<Self>, cx: &App) -> Vec<Entry> {
        let Some(tab) = self.item_tab(slot) else {
            return Vec::new();
        };
        let item = tab.item.clone();
        let read = tab
            .view
            .as_ref()
            .and_then(|of| of.view.read(cx).item_head());
        let url = item.url().or_else(|| read.map(|head| head.url));
        let none = url.is_none();
        let url = url.unwrap_or_default();
        let open = url.clone();
        let mut rows = vec![
            Entry::copy("Copy link", url).disabled(none),
            Entry::new("Open in browser")
                .run(move |window, cx| {
                    if let Err(reason) = crate::links::open_url(&open, cx) {
                        window.push_notification(reason, cx);
                    }
                })
                .disabled(none),
        ];
        if let Item::Issue(key) = item {
            let owner = owner.clone();
            rows.push(
                Entry::new("Open on the Issues page").run(move |window, cx| {
                    let _ = owner.update(cx, |this, cx| {
                        let Some(source) = this.open_source() else {
                            return;
                        };
                        let key = key.clone();
                        this.show_list_page(PageKind::Issues, window, cx)
                            .update(cx, |page, cx| page.show_issue_of(source, key, window, cx));
                    });
                }),
            );
        }
        rows
    }

    /// Asks before tabs whose half written text would be lost are closed; whether it did.
    pub(super) fn ask_before_closing(
        &mut self,
        keep: &impl Fn(Surface) -> bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(chat) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            return false;
        };
        let Some(tabs) = self.right.tabs.get(&chat) else {
            return false;
        };
        let closing: Vec<Surface> = tabs.all.iter().copied().filter(|tab| !keep(*tab)).collect();
        let typed = closing.iter().any(|tab| {
            let Surface::Item(slot) = tab else {
                return false;
            };
            let of = tabs.items.get(slot).and_then(|tab| tab.view.as_ref());
            of.is_some_and(|of| of.view.read(cx).has_unsaved_text(cx))
        });
        if !typed {
            return false;
        }
        let owner = cx.entity().downgrade();
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let (owner, chat, closing) = (owner.clone(), chat.clone(), closing.clone());
            alert
                .title("Close the tab?")
                .description("The text you typed there will be lost.")
                .confirm()
                .ok_text("Close tab")
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, window, cx| {
                    let _ = owner.update(cx, |this, cx| {
                        let open = this.open.as_ref().map(|open| &open.thread.id);
                        if open == Some(&chat) {
                            let closing = closing.clone();
                            this.close_surfaces_now(move |tab| !closing.contains(&tab), window, cx);
                        }
                    });
                    true
                })
        });
        true
    }

    /// Takes what `tab`, just closed in `chat`, leaves behind: a view still writing lives on,
    /// and the item can be reopened.
    pub(super) fn retire_item(
        kept: &mut Vec<KeptItem>,
        chat: &ThreadId,
        tab: ItemTab,
        cx: &App,
    ) -> Item {
        let item = tab.item;
        kept.retain(|kept| kept.of.view.read(cx).is_writing(cx));
        if let Some(of) = tab.view
            && of.view.read(cx).is_writing(cx)
        {
            kept.push(KeptItem {
                chat: chat.clone(),
                item: item.clone(),
                of,
            });
        }
        item
    }
}

#[cfg(test)]
mod tests {
    use super::super::right_panel::Surface;
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{AnyWindowHandle, TestAppContext};

    fn repo() -> RepoId {
        perihelion_git::repo_of_remote("https://github.com/o/r").unwrap()
    }

    fn pull(number: u64) -> Item {
        Item::Pull(repo(), number)
    }

    fn update<T>(
        owner: &Entity<Workspace>,
        window: AnyWindowHandle,
        cx: &mut TestAppContext,
        run: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) -> T,
    ) -> T {
        let done = cx
            .update_window(window, |_, window, app| {
                owner.update(app, |view, cx| run(view, window, cx))
            })
            .unwrap();
        cx.run_until_parked();
        done
    }

    fn tabs(view: &mut Workspace) -> Vec<Surface> {
        view.tabs_mut().unwrap().all.clone()
    }

    fn view_of(view: &Workspace, item: &Item) -> Entity<PrView> {
        let slot = view.item_slot(item).unwrap();
        view.item_tab(slot)
            .unwrap()
            .view
            .as_ref()
            .unwrap()
            .view
            .clone()
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn each_item_is_a_tab_that_acts_and_reads_for_itself_only(cx: &mut TestAppContext) {
        let name = "workspace::item_tabs::tests::\
                    each_item_is_a_tab_that_acts_and_reads_for_itself_only";
        let Some(fake) = crate::pr_view::tests::fork_clone(name) else {
            return;
        };
        let (owner, window, ids, dirs) = window_with_chats(cx, &["One"]);
        for args in [
            &["init", "-q"][..],
            &["remote", "add", "origin", "https://github.com/o/r.git"],
        ] {
            let done = std::process::Command::new("git")
                .args(args)
                .current_dir(dirs[1].path())
                .status()
                .unwrap();
            assert!(done.success());
        }
        let calls = || std::fs::read_to_string(fake.join("calls")).unwrap_or_default();
        let issue = |number| Item::Issue(IssueKey::Repository(repo(), number));

        update(&owner, window, cx, |view, window, cx| {
            view.open_thread(&ids[0], window, cx);
            view.open_item(pull(7), window, cx);
            view.open_item(pull(8), window, cx);
            view.open_item(issue(5), window, cx);
        });
        update(&owner, window, cx, |view, window, cx| {
            assert_eq!(tabs(view).len(), 3);
            // One that is open shows its tab.
            view.open_item(pull(7), window, cx);
            assert_eq!(tabs(view).len(), 3);
            assert_eq!(view.surface(), Some(tabs(view)[0]));
        });

        // A tab that is not on show asks the host for nothing.
        std::fs::write(fake.join("calls"), "").unwrap();
        update(&owner, window, cx, |view, _, cx| {
            view_of(view, &pull(8)).update(cx, |view, cx| view.refresh(cx));
        });
        assert_eq!(calls(), "");
        update(&owner, window, cx, |view, window, cx| {
            view.open_item(pull(8), window, cx);
        });
        assert!(calls().contains("pr view 8"), "{}", calls());
        assert!(!calls().contains("pr view 7"), "{}", calls());

        // What one tab does is done to its own item.
        std::fs::write(fake.join("calls"), "").unwrap();
        update(&owner, window, cx, |view, window, cx| {
            view.open_item(pull(7), window, cx);
        });
        update(&owner, window, cx, |view, _, cx| {
            crate::pr_view::tests::close_shown(&view_of(view, &pull(7)), repo(), 7, cx);
        });
        update(&owner, window, cx, |view, window, cx| {
            view.open_item(issue(5), window, cx);
        });
        update(&owner, window, cx, |view, _, cx| {
            view_of(view, &issue(5)).update(cx, |view, cx| {
                view.change_issue(Some(perihelion_git::IssueAction::Close), cx)
            });
        });
        let said = calls();
        assert!(said.contains("pr close 7 -R github.com/o/r"), "{said}");
        assert!(said.contains("PATCH repos/o/r/issues/5"), "{said}");
        assert!(!said.contains("pr close 8"), "{said}");
        assert_eq!(said.matches("PATCH").count(), 1, "{said}");
    }

    #[gpui_kit::test]
    fn the_chats_own_pull_request_keeps_its_tab_and_a_chat_holds_twelve(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        update(&owner, window, cx, |view, window, cx| {
            view.open_thread(&ids[0], window, cx);
            view.open.as_mut().unwrap().current_pr = Some(perihelion_git::PullRequestInfo {
                host: perihelion_git::PrHost::GitHub,
                number: 7,
                url: "https://github.com/o/r/pull/7".into(),
                title: String::new(),
                state: "OPEN".into(),
                is_draft: false,
                head_branch: String::new(),
                base_branch: String::new(),
                head_sha: String::new(),
                ended_at: String::new(),
            });
            let item = |url: &str| ItemRef::parse(url).unwrap();
            view.show_pr(item("https://github.com/o/r/pull/7"), window, cx);
            assert_eq!(tabs(view), [Surface::PullRequest]);
            view.show_pr(item("https://github.com/o/r/pull/8"), window, cx);
            assert_eq!(tabs(view), [Surface::PullRequest, Surface::Item(1)]);
            // A row of a stack leads to the chat's own tab as well.
            let row = PrViewEvent::OpenPull(repo(), 7);
            view.pr_event(Surface::Item(1), &row, window, cx);
            assert_eq!(tabs(view), [Surface::PullRequest, Surface::Item(1)]);
            assert_eq!(view.surface(), Some(Surface::PullRequest));
            // The same number in another repository is another pull request.
            view.show_pr(item("https://github.com/o/other/pull/8"), window, cx);
            assert_eq!(tabs(view).len(), 3);
            for number in 20..40 {
                view.open_item(pull(number), window, cx);
            }
            assert_eq!(view.tabs_mut().unwrap().items.len(), MAX_ITEM_TABS);
            assert!(view.item_slot(&pull(30)).is_none());
        });
    }

    #[gpui_kit::test]
    fn closing_asks_about_a_comment_and_reopening_brings_the_item_back(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let key = || Item::Issue(IssueKey::Repository(repo(), 3));
        update(&owner, window, cx, |view, window, cx| {
            view.open_thread(&ids[0], window, cx);
            view.open_item(key(), window, cx);
        });
        update(&owner, window, cx, |view, window, cx| {
            let tab = view.surface().unwrap();
            let pr = view_of(view, &key());
            crate::pr_view::tests::type_issue_comment(&pr, "half", window, cx);
            view.close_surface(tab, window, cx);
            assert_eq!(tabs(view), [tab]);
        });
        cx.update_window(window, |_, window, app| {
            assert!(window.has_active_dialog(app));
            window.close_dialog(app);
        })
        .unwrap();
        update(&owner, window, cx, |view, window, cx| {
            let tab = view.surface().unwrap();
            let pr = view_of(view, &key());
            crate::pr_view::tests::type_issue_comment(&pr, "", window, cx);
            view.close_surface(tab, window, cx);
            assert!(tabs(view).is_empty());
            view.reopen_closed_panel(window, cx);
            assert!(view.item_slot(&key()).is_some());
        });
    }

    #[gpui_kit::test]
    fn an_issue_tabs_menu_opens_it_on_the_issues_page(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        update(&owner, window, cx, |view, window, cx| {
            view.open_thread(&ids[0], window, cx);
            view.open_item(Item::Issue(IssueKey::Repository(repo(), 3)), window, cx);
        });
        update(&owner, window, cx, |view, window, cx| {
            let tab = view.surface().unwrap();
            let rows = view.tab_entries(tab, &cx.entity().downgrade(), cx);
            let labels: Vec<&str> = rows.iter().take(3).map(|row| row.label.as_ref()).collect();
            assert_eq!(
                labels,
                ["Copy link", "Open in browser", "Open on the Issues page"]
            );
            let run = rows[2].run.clone().unwrap();
            let owner = cx.entity();
            window.defer(cx, move |window, cx| {
                run(window, cx);
                assert!(owner.read(cx).panel == Panel::Issues);
            });
        });
    }

    fn git(dir: &std::path::Path, args: &[&str]) {
        let done = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap();
        assert!(done.success());
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn a_tab_that_keeps_its_text_checks_out_where_the_chat_is_now(cx: &mut TestAppContext) {
        let name = "workspace::item_tabs::tests::\
                    a_tab_that_keeps_its_text_checks_out_where_the_chat_is_now";
        let Some(fake) = crate::pr_view::tests::fork_clone(name) else {
            return;
        };
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let moved = tempfile::tempdir().unwrap();
        git(moved.path(), &["init", "-q"]);
        git(
            moved.path(),
            &["remote", "add", "origin", "https://github.com/o/r.git"],
        );
        update(&owner, window, cx, |view, window, cx| {
            view.open_thread(&ids[0], window, cx);
            view.open_item(pull(7), window, cx);
        });
        update(&owner, window, cx, |view, window, cx| {
            let tab = view_of(view, &pull(7));
            tab.update(cx, |tab, cx| tab.type_title("half", window, cx));
            // The chat moves, as when it gets a worktree.
            view.open.as_mut().unwrap().workdir = moved.path().to_path_buf();
            cx.notify();
        });
        update(&owner, window, cx, |view, _, cx| {
            view_of(view, &pull(7)).update(cx, |tab, cx| tab.checkout(repo(), 7, None, cx));
        });
        let ran_in = std::fs::read_to_string(fake.join("checked_out_in")).unwrap();
        assert_eq!(
            std::path::Path::new(ran_in.trim()),
            moved.path().canonicalize().unwrap()
        );
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn a_chat_in_its_own_folder_can_still_make_a_worktree_for_a_pull_request(
        cx: &mut TestAppContext,
    ) {
        let name = "workspace::item_tabs::tests::\
                    a_chat_in_its_own_folder_can_still_make_a_worktree_for_a_pull_request";
        let Some(fake) = crate::pr_view::tests::fork_clone(name) else {
            return;
        };
        let (owner, window, ids, dirs) = window_with_chats(cx, &["One"]);
        committed(dirs[1].path());
        let own = tempfile::tempdir().unwrap();
        update(&owner, window, cx, |view, window, cx| {
            view.open_thread(&ids[0], window, cx);
            view.open.as_mut().unwrap().workdir = own.path().to_path_buf();
            view.open_item(pull(7), window, cx);
        });
        update(&owner, window, cx, |view, _, cx| {
            let made = Some((
                "Fix".to_string(),
                "https://github.com/o/r/pull/7".to_string(),
            ));
            view_of(view, &pull(7)).update(cx, |tab, cx| tab.checkout(repo(), 7, made, cx));
        });
        let ran_in = std::fs::read_to_string(fake.join("checked_out_in")).unwrap();
        assert_ne!(
            std::path::Path::new(ran_in.trim()),
            dirs[1].path().canonicalize().unwrap()
        );
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn a_worktree_is_made_in_the_project_the_chat_was_moved_to(cx: &mut TestAppContext) {
        let name = "workspace::item_tabs::tests::\
                    a_worktree_is_made_in_the_project_the_chat_was_moved_to";
        if crate::pr_view::tests::fork_clone(name).is_none() {
            return;
        }
        let (owner, window, ids, dirs) = window_with_chats(cx, &["One"]);
        committed(dirs[1].path());
        let folder = tempfile::tempdir().unwrap();
        committed(folder.path());
        update(&owner, window, cx, |view, window, cx| {
            view.open_thread(&ids[0], window, cx);
            view.open_item(pull(7), window, cx);
        });
        let other = update(&owner, window, cx, |view, window, cx| {
            let other = view.engine.add_project(folder.path()).unwrap().id;
            view.reload_projects();
            view.move_chat(&ids[0], Some(other.clone()), window, cx);
            other
        });
        update(&owner, window, cx, |view, _, cx| {
            let made = Some((
                "Fix".to_string(),
                "https://github.com/o/r/pull/7".to_string(),
            ));
            view_of(view, &pull(7)).update(cx, |tab, cx| tab.checkout(repo(), 7, made, cx));
        });
        owner.read_with(cx, |view, _| {
            for project in view.engine.projects().unwrap() {
                let chats = view.engine.threads(&project.id).unwrap();
                let here = project.id == other;
                assert_eq!(chats.len(), if here { 2 } else { 0 }, "{chats:?}");
            }
        });
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn the_text_of_a_tab_closed_for_good_does_not_hold_back_the_window(cx: &mut TestAppContext) {
        let name = "workspace::item_tabs::tests::\
                    the_text_of_a_tab_closed_for_good_does_not_hold_back_the_window";
        if crate::pr_view::tests::fork_clone(name).is_none() {
            return;
        }
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let issue = Item::Issue(IssueKey::Repository(repo(), 5));
        update(&owner, window, cx, |view, window, cx| {
            view.open_thread(&ids[0], window, cx);
            view.open_item(issue.clone(), window, cx);
        });
        update(&owner, window, cx, |view, window, cx| {
            let tab = view_of(view, &issue);
            crate::pr_view::tests::type_issue_comment(&tab, "half", window, cx);
            let close = Some(perihelion_git::IssueAction::Close);
            tab.update(cx, |tab, cx| tab.change_issue(close, cx));
            view.close_surfaces_now(|_| false, window, cx);
            assert_eq!(view.item_views().count(), 1);
        });
        update(&owner, window, cx, |view, window, cx| {
            assert!(view.may_close(window, cx));
        });
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn a_tab_reads_again_when_the_chat_comes_back_from_the_board(cx: &mut TestAppContext) {
        let name = "workspace::item_tabs::tests::\
                    a_tab_reads_again_when_the_chat_comes_back_from_the_board";
        let Some(fake) = crate::pr_view::tests::fork_clone(name) else {
            return;
        };
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let calls = || std::fs::read_to_string(fake.join("calls")).unwrap_or_default();
        update(&owner, window, cx, |view, window, cx| {
            view.open_thread(&ids[0], window, cx);
            view.open_item(pull(7), window, cx);
        });
        update(&owner, window, cx, |view, _, cx| view.toggle_board(cx));
        std::fs::write(fake.join("calls"), "").unwrap();
        update(&owner, window, cx, |view, _, cx| {
            view_of(view, &pull(7)).update(cx, |view, cx| view.refresh(cx));
        });
        assert_eq!(calls(), "", "a tab off screen asks the host for nothing");

        update(&owner, window, cx, |view, _, cx| view.toggle_board(cx));
        assert!(calls().contains("pr view 7"), "{}", calls());

        // Frames after that ask for nothing more.
        std::fs::write(fake.join("calls"), "").unwrap();
        update(&owner, window, cx, |_, _, cx| cx.notify());
        assert_eq!(calls(), "");
    }

    /// A repository of o/r with a commit, which a worktree needs.
    fn committed(dir: &std::path::Path) {
        git(dir, &["init", "-q"]);
        git(
            dir,
            &["remote", "add", "origin", "https://github.com/o/r.git"],
        );
        git(
            dir,
            &[
                "-c",
                "user.name=T",
                "-c",
                "user.email=t@example.com",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "one",
            ],
        );
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn a_worktree_that_is_ready_after_the_tab_and_chat_are_left_is_listed(cx: &mut TestAppContext) {
        let name = "workspace::item_tabs::tests::\
                    a_worktree_that_is_ready_after_the_tab_and_chat_are_left_is_listed";
        if crate::pr_view::tests::fork_clone(name).is_none() {
            return;
        }
        let (owner, window, ids, dirs) = window_with_chats(cx, &["One", "Two"]);
        committed(dirs[1].path());
        let listed = |view: &Workspace| {
            view.projects
                .iter()
                .map(|entry| entry.threads.len())
                .sum::<usize>()
        };
        update(&owner, window, cx, |view, window, cx| {
            view.open_thread(&ids[0], window, cx);
            view.open_item(pull(7), window, cx);
        });
        update(&owner, window, cx, |view, window, cx| {
            let made = Some((
                "Fix".to_string(),
                "https://github.com/o/r/pull/7".to_string(),
            ));
            view_of(view, &pull(7)).update(cx, |tab, cx| tab.checkout(repo(), 7, made, cx));
            // Closed and left before the worktree is made.
            view.close_surfaces_now(|_| false, window, cx);
            view.open_thread(&ids[1], window, cx);
        });
        update(&owner, window, cx, |view, _, _| {
            assert_eq!(listed(view), 3);
            assert_eq!(view.open.as_ref().unwrap().thread.id, ids[1]);
        });
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn deleting_a_chat_does_not_cancel_the_change_its_tab_asked_for(cx: &mut TestAppContext) {
        let name = "workspace::item_tabs::tests::\
                    deleting_a_chat_does_not_cancel_the_change_its_tab_asked_for";
        let Some(fake) = crate::pr_view::tests::fork_clone(name) else {
            return;
        };
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let calls = || std::fs::read_to_string(fake.join("calls")).unwrap_or_default();
        let issue = Item::Issue(IssueKey::Repository(repo(), 5));
        update(&owner, window, cx, |view, window, cx| {
            view.open_thread(&ids[0], window, cx);
            view.open_item(issue.clone(), window, cx);
        });
        std::fs::write(fake.join("calls"), "").unwrap();
        update(&owner, window, cx, |view, _, cx| {
            let close = Some(perihelion_git::IssueAction::Close);
            view_of(view, &issue).update(cx, |tab, cx| tab.change_issue(close, cx));
            view.drop_right_panels(|chat| *chat == ids[0], cx);
        });
        assert!(calls().contains("PATCH"), "{}", calls());
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn a_stack_row_leads_to_the_other_layers_tab_and_keeps_this_one(cx: &mut TestAppContext) {
        let name = "workspace::item_tabs::tests::\
                    a_stack_row_leads_to_the_other_layers_tab_and_keeps_this_one";
        if crate::pr_view::tests::fork_clone(name).is_none() {
            return;
        }
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        update(&owner, window, cx, |view, window, cx| {
            view.open_thread(&ids[0], window, cx);
            view.open_item(pull(7), window, cx);
            view.open_item(pull(8), window, cx);
        });
        update(&owner, window, cx, |view, window, cx| {
            view.open_item(pull(7), window, cx);
        });
        let row = |number, cx: &mut TestAppContext| {
            update(&owner, window, cx, |view, _, cx| {
                let from = view.surface().unwrap();
                let Surface::Item(slot) = from else {
                    panic!("an item tab is on show");
                };
                let tab = view.item_tab(slot).unwrap();
                let tab = tab.view.as_ref().unwrap().view.clone();
                tab.update(cx, |tab, cx| tab.open_layer(repo(), number, cx));
            });
        };
        row(8, cx);
        update(&owner, window, cx, |view, _, cx| {
            assert_eq!(tabs(view).len(), 2);
            assert_eq!(view.surface(), Some(tabs(view)[1]));
            let seven = view_of(view, &pull(7));
            assert_eq!(seven.read(cx).numbered().unwrap().1, 7);
        });
        row(9, cx);
        update(&owner, window, cx, |view, _, cx| {
            assert_eq!(tabs(view).len(), 3);
            assert_eq!(view.surface(), Some(tabs(view)[2]));
            let eight = view_of(view, &pull(8));
            assert_eq!(eight.read(cx).numbered().unwrap().1, 8);
        });
    }
}
