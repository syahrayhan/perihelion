//! The thread details card of a chat's own window: the card's rows, read for
//! that window's chat. Changes, the pull request and linked items open in the
//! window; what the main window's card does itself (switching branch, pushing,
//! pulling) brings the chat there.
// shortcut: no rows for the run script, the project's actions, linked
// repositories, side chats, spotlight or account limits. Those work from the
// main window's open chat.

use super::details_rows::listed_item_shown;
use super::render::details_card::{next_git_step, row};
use super::right_panel::Surface;
use super::*;
use gpui_kit::base::TestSupportExt as _;
use perihelion_engine::Server;

const CARD_W: f32 = 280.;

/// What the card of a window shows, as last read.
#[derive(Default)]
pub(super) struct Details {
    repository: Option<bool>,
    changes: Vec<FileChange>,
    branches: Vec<BranchInfo>,
    pr: Option<PullRequestInfo>,
    checks: Vec<perihelion_git::PrCheck>,
    sessions: Vec<ProviderSession>,
    used: bool,
    pub(super) servers: Vec<Server>,
    pub(super) more_servers: usize,
}

impl Workspace {
    fn popped_details(&self, id: &ThreadId) -> Option<&Details> {
        self.popouts.get(id)?.details.as_ref()
    }

    pub(super) fn popped_toggle_details(&mut self, id: &ThreadId, cx: &mut Context<Self>) {
        let Some(popout) = self.popouts.get_mut(id) else {
            return;
        };
        if popout.details.take().is_none() {
            popout.details = Some(Details::default());
            self.load_popped_details(id, cx);
        }
        cx.notify();
    }

    /// Reads what the open card of the window of `id` shows, off the UI thread.
    pub(super) fn load_popped_details(&mut self, id: &ThreadId, cx: &mut Context<Self>) {
        if self.popped_details(id).is_none() {
            return;
        }
        let (Some(thread), Some(workdir)) = (self.popped_thread(id), self.draft_workdir(id)) else {
            return;
        };
        let (agents, terminals) = self.processes_of(id, &workdir, cx);
        let (engine, chat) = (self.engine.clone(), id.clone());
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    let pr = engine.current_pr(&thread.id).unwrap_or_default();
                    let checks = match &pr {
                        Some(_) => perihelion_git::pr_checks(&workdir).unwrap_or_default(),
                        None => Vec::new(),
                    };
                    let view = engine.thread_view(&thread.id).ok();
                    Details {
                        repository: Some(perihelion_git::Repo::discover(&workdir).is_ok()),
                        changes: engine.changes(&thread.id).unwrap_or_default(),
                        branches: engine.branches(&thread.id).unwrap_or_default(),
                        pr,
                        checks,
                        used: view.as_ref().is_some_and(|view| !view.items.is_empty()),
                        sessions: view.map(|view| view.sessions).unwrap_or_default(),
                        servers: perihelion_engine::listening_servers(&agents, &terminals)
                            .unwrap_or_default(),
                        more_servers: 0,
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(held) = (this.popouts.get_mut(&chat)).and_then(|p| p.details.as_mut()) {
                    let more_servers = held.more_servers;
                    *held = Details {
                        more_servers,
                        ..found
                    };
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Opens the chat of a window in the main window, which carries out what
    /// its card does with that window's open chat.
    fn show_popped_in_main(&mut self, id: &ThreadId, cx: &mut Context<Self>) {
        let chat = id.clone();
        self.in_main(cx, move |this, window, cx| {
            window.activate_window();
            this.open_thread(&chat, window, cx);
        });
    }

    pub(super) fn render_popped_details(
        &self,
        id: &ThreadId,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let details = self.popped_details(id)?;
        let thread = self.popped_thread(id)?;
        let workdir = self.draft_workdir(id)?;
        let show = |item: &str| {
            item == "git" && self.settings.show_git_actions
                || item != "git" && listed_item_shown(&self.settings.hidden_details, item)
        };
        let mut place: Vec<AnyElement> = Vec::new();
        if show("workspace") {
            let (icon, label) = match thread.worktree_path {
                Some(_) => (IconName::FolderGit2, "Worktree"),
                None => (IconName::Folder, "Local checkout"),
            };
            let folder = workdir.clone();
            place.push(
                row("popout-folder", icon, label, cx)
                    .w_full()
                    .tooltip(format!("{}\n{REVEAL_LABEL}", folder.display()))
                    .on_click(move |_, _, cx| cx.reveal_path(&folder))
                    .into_any_element(),
            );
        }
        if show("open-in") {
            let editors = open_in::installed();
            let preferred = self.settings.preferred_editor.as_deref();
            let editor = (editors.iter())
                .find(|(editor, _)| Some(editor.label) == preferred)
                .or(editors.first());
            if let Some((editor, _)) = editor {
                let (label, folder) = (editor.label, workdir.clone());
                place.push(
                    row(
                        "popout-open-in",
                        IconName::SquareArrowOutUpRight,
                        "Open in editor",
                        cx,
                    )
                    .w_full()
                    .tooltip(format!("Open {} in {label}", folder.display()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_folder_in_editor(label, folder.clone(), cx)
                    }))
                    .into_any_element(),
                );
            }
        }
        let git = self.popped_git_rows(id, &thread, details, &show, cx);
        let linked: Vec<AnyElement> = (show("linked"))
            .then(|| {
                let chat = id.clone();
                row("popout-linked", IconName::Link, "Linked items", cx)
                    .w_full()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.popped_show(&chat, Surface::Linked, cx)
                    }))
                    .into_any_element()
            })
            .into_iter()
            .collect();
        let servers = match show("servers") {
            true => self.server_list(&details.servers, details.more_servers, Some(id), cx),
            false => Vec::new(),
        };
        let lineage = match show("lineage") {
            true => self.lineage_rows_of(id, true, cx),
            false => Vec::new(),
        };
        let agent = self.popped_pick(&thread).map(|(choice, pick)| {
            let model = pick.model.unwrap_or_else(|| choice.model.clone());
            choice.with_model(model)
        });
        let usage = self.usage_rows_of(agent.as_ref(), &details.sessions, cx);
        let machine = self.machine_load_rows(cx);
        let sections = [place, git, linked, servers, lineage, usage, machine];
        let card = v_flex()
            .id("popout-details")
            .test_support()
            .occlude()
            .w(px(CARD_W))
            .max_h_full()
            .overflow_y_scroll()
            .rounded(px(16.))
            .border_1()
            .border_color(cx.theme().border)
            .bg(theme::palette(cx).surface)
            .shadow_lg()
            .children(
                (sections.into_iter().filter(|rows| !rows.is_empty()))
                    .enumerate()
                    .map(|(nth, rows)| {
                        v_flex()
                            .px_2()
                            .pt_2()
                            .pb_2p5()
                            .when(nth > 0, |section| {
                                section
                                    .border_t_1()
                                    .border_color(cx.theme().border.opacity(0.65))
                            })
                            .children(rows)
                    }),
            );
        Some(
            div()
                .absolute()
                .top(px(48.))
                .bottom(px(12.))
                .right(px(12.))
                .w(px(CARD_W))
                .child(card)
                .into_any_element(),
        )
    }

    fn popped_git_rows(
        &self,
        id: &ThreadId,
        thread: &Thread,
        details: &Details,
        show: &dyn Fn(&str) -> bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        let current = details.branches.iter().find(|branch| branch.is_current);
        if show("branch") {
            if let Some(branch) = current {
                let chat = id.clone();
                rows.push(
                    row("popout-branch", IconName::GitBranch, &branch.name, cx)
                        .w_full()
                        .tooltip("Switch branch in the main window")
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.show_popped_in_main(&chat, cx)),
                        )
                        .into_any_element(),
                );
            }
            if let Some(pr) = &details.pr {
                let (chat, url) = (id.clone(), pr.url.clone());
                let badge = pr_badge(pr.number, &details.checks);
                rows.push(
                    row("popout-pr", IconName::GitPullRequest, &badge, cx)
                        .w_full()
                        .tooltip(pr.title.clone())
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.popped_link(&chat, &url, cx)),
                        )
                        .into_any_element(),
                );
            }
        }
        let Some(current) = current else {
            return rows;
        };
        if show("git") {
            let dirty = !details.changes.is_empty();
            let has_pr = details.pr.as_ref().is_some_and(|pr| pr.state == "OPEN");
            let unpushed = current.ahead > 0 || current.upstream.is_none();
            let behind = current.behind > 0;
            let step = next_git_step(dirty, unpushed, behind, has_pr)
                .filter(|_| dirty || behind || details.used);
            let chat = id.clone();
            rows.push(
                row(
                    "popout-git",
                    IconName::GitCommitHorizontal,
                    step.unwrap_or("Up to date"),
                    cx,
                )
                .w_full()
                .disabled(step.is_none() || self.thread_busy(&thread.id))
                .tooltip("Open the chat in the main window to do this")
                .on_click(cx.listener(move |this, _, _, cx| this.show_popped_in_main(&chat, cx)))
                .into_any_element(),
            );
        }
        if show("changes") && details.repository == Some(true) {
            let (additions, deletions) = details.changes.iter().fold((0, 0), |(a, d), change| {
                (
                    a + u64::from(change.additions),
                    d + u64::from(change.deletions),
                )
            });
            let chat = id.clone();
            rows.push(
                row("popout-changes", IconName::FileDiff, "Changes", cx)
                    .w_full()
                    .child(crate::change_tree::diff_stat(additions, deletions, cx))
                    .on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.popped_show(&chat, Surface::Diff, cx)
                        }),
                    )
                    .into_any_element(),
            );
        }
        rows
    }
}
