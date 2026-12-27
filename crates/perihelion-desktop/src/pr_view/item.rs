//! What a view tells the tab beside a chat that holds one pull request or issue.

use std::path::{Path, PathBuf};

use gpui_kit::{App, Context, SharedString};
use perihelion_git::{PrState, RepoId};

use super::list::ListTab;
use super::{Load, PrTarget, PrView};

/// The state a tab's icon shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ItemState {
    Pull(PrState),
    Issue { closed: bool },
}

/// The title, address and state of what is on screen, once read.
pub(crate) struct ItemHead {
    pub(crate) title: SharedString,
    pub(crate) url: String,
    pub(crate) state: ItemState,
}

impl PrView {
    /// Keeps a view in a tab of its own off the chat's branch: Ship it, Auto-fix, Auto-send
    /// and Update branch belong to the chat's "Pull request" tab. `project_root` is the
    /// project's own folder.
    pub(crate) fn detach_from_chat(&mut self, project_root: PathBuf) {
        self.detached = Some(project_root);
    }

    /// Where what is done in this view is done.
    pub(crate) fn folder(&self) -> &Path {
        &self.worktree
    }

    /// The chat moved: what is done from here on is done in `folder`. Waits while a change is
    /// on its way. Whether it moved, and so wants a read again.
    pub(crate) fn follow(&mut self, folder: &Path, cx: &App) -> bool {
        if self.worktree == folder || self.is_writing(cx) {
            return false;
        }
        self.worktree = folder.to_path_buf();
        // What was read of the old folder, and a press armed there.
        self.branch = None;
        self.form_repo = None;
        self.confirm.disarm();
        true
    }

    /// While `paused`, nothing is read from the host. Whether reading just came back.
    pub(crate) fn set_paused(&mut self, paused: bool) -> bool {
        std::mem::replace(&mut self.paused, paused) && !paused
    }

    /// Reads what is on screen again, as when its tab comes back.
    pub(crate) fn reread(&mut self, cx: &mut Context<Self>) {
        match self.tab {
            ListTab::PullRequests => self.refresh(cx),
            ListTab::Issues => self.refresh_issue(cx),
        }
    }

    /// The pull request on screen; a row of its stack leads to another one.
    pub(crate) fn numbered(&self) -> Option<(&RepoId, u64)> {
        match (self.tab, self.target) {
            (ListTab::PullRequests, PrTarget::Number(number)) => {
                Some((self.repository.as_ref()?, number))
            }
            _ => None,
        }
    }

    pub(crate) fn item_head(&self) -> Option<ItemHead> {
        if self.tab == ListTab::PullRequests {
            let Load::Ready(detail) = &self.detail else {
                return None;
            };
            return Some(ItemHead {
                title: detail.info.title.clone().into(),
                url: detail.info.url.clone(),
                state: ItemState::Pull(detail.state),
            });
        }
        let (title, url, closed) = match &self.tracked.shown {
            Some((account, key)) => {
                let panes = &self.tracked.panes;
                let detail = panes.iter().find(|pane| pane.is(account, key))?;
                let info = &detail.detail.as_ref()?.info;
                (&info.title, &info.url, info.closed)
            }
            None => {
                let detail = self.issue.as_ref()?.detail.as_ref()?;
                (&detail.info.title, &detail.info.url, detail.closed)
            }
        };
        Some(ItemHead {
            title: title.clone().into(),
            url: url.clone(),
            state: ItemState::Issue { closed },
        })
    }

    /// Whether a change asked of the host is still on its way, so the view must live on.
    pub(crate) fn is_writing(&self, cx: &App) -> bool {
        self.busy(cx)
            || self.issue_panes().any(|pane| pane.busy)
            || self.tracked.panes.iter().any(|pane| pane.busy)
    }
}
