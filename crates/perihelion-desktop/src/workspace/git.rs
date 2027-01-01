//! Git actions on the open thread: branches, push, fetch and pull requests.

use super::*;
use perihelion_engine::Background;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The chat a git step of the details card acts on: the open one, or that of a
/// window of its own.
#[derive(Clone)]
pub(super) struct GitChat {
    pub(super) id: ThreadId,
    pub(super) title: String,
    pub(super) project: ProjectId,
    pub(super) workdir: PathBuf,
    pub(super) worktree: Option<String>,
    /// It has changes to commit.
    pub(super) dirty: bool,
}

impl GitChat {
    pub(super) fn of(open: &OpenThread) -> Self {
        Self {
            id: open.thread.id.clone(),
            title: open.thread.title.clone(),
            project: open.project.id.clone(),
            workdir: open.workdir.clone(),
            worktree: open.worktree().map(str::to_owned),
            dirty: !open.changes.is_empty(),
        }
    }
}

impl Workspace {
    /// Whether the card that asked for a step of `id` still shows that chat.
    pub(super) fn git_chat_stands(&self, id: &ThreadId, revision: usize) -> bool {
        self.popped(id) || self.revision == revision
    }

    /// Says a failed git step of `id`, also in its window.
    pub(super) fn git_failed(
        &mut self,
        id: &ThreadId,
        context: &str,
        error: impl std::fmt::Display,
    ) {
        self.fail_and_keep(context, error);
        if let Some(popout) = self.popouts.get_mut(id) {
            popout.error = self.notice.clone();
        }
    }

    /// The auto-fetch interval in effect.
    fn auto_fetch_secs(&self) -> u64 {
        Background::of(&self.settings).git_fetch_secs.into()
    }

    /// Fetches origin on the `auto_fetch_secs` interval while the current
    /// thread stays open, the first time right away with `at_once`; a newer
    /// `revision` or another call ends the loop.
    pub(super) fn start_auto_fetch(&mut self, at_once: bool, cx: &mut Context<Self>) {
        self._auto_fetch = gpui_kit::Task::ready(());
        let secs = self.auto_fetch_secs();
        let Some(open) = &self.open else { return };
        if secs == 0 {
            return;
        }
        let thread_id = open.thread.id.clone();
        let revision = self.revision;
        let engine = self.engine.clone();
        self._auto_fetch = cx.spawn(async move |this, cx| {
            let mut wait = if at_once { 0 } else { secs };
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(wait))
                    .await;
                wait = secs;
                let Ok(Some((background, host_power))) = this.update(cx, |this, cx| {
                    (this.revision == revision).then(|| (this.background_work(cx), this.host_power))
                }) else {
                    break;
                };
                let Some(background) = background else {
                    continue;
                };
                let (engine, id) = (engine.clone(), thread_id.clone());
                let fetched = cx
                    .background_spawn(async move {
                        let allowed = background.allows(host_power());
                        // Best effort: offline or remote-less repos just skip
                        // the round.
                        if allowed {
                            let _ = engine.fetch_origin(&id);
                        }
                        allowed
                    })
                    .await;
                if !fetched {
                    continue;
                }
                let refreshed = this.update(cx, |this, cx| {
                    if this.revision == revision {
                        this.refresh_side_data(cx);
                    }
                });
                if refreshed.is_err() {
                    break;
                }
            }
        });
    }

    /// Takes `workdir` for a step that rewrites its files, or says why it cannot. Free it
    /// with [`release_git`].
    pub(super) fn claim_folder(
        &mut self,
        workdir: &std::path::Path,
        cx: &mut Context<Self>,
    ) -> bool {
        let taken = self.git_busy.update(cx, |busy, cx| {
            cx.notify();
            busy.insert(workdir.to_path_buf())
        });
        if !taken {
            self.notice = Some(ANOTHER_GIT_STEP.into());
            cx.notify();
        }
        taken
    }

    pub(super) fn checkout(&mut self, branch: String, cx: &mut Context<Self>) {
        if let Some(chat) = self.open.as_ref().map(GitChat::of) {
            self.checkout_of(chat, branch, cx);
        }
    }

    pub(super) fn checkout_of(&mut self, chat: GitChat, branch: String, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        let thread_id = chat.id;
        let workdir = chat.workdir;
        let revision = self.revision;
        if !self.claim_folder(&workdir, cx) {
            return;
        }
        let busy = self.git_busy.clone();
        self.progress(format!("Switching to {branch}…"));
        cx.notify();
        let id = thread_id.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(
                    async move { engine.checkout_branch(&id, &branch).map(|_| branch) },
                )
                .await;
            release_git(&busy, &workdir, cx);
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(branch) => {
                        this.succeed(format!("Switched to {branch}."));
                        if this.revision == revision && this.shows(&thread_id) {
                            this.reload_open_thread();
                            // Listing the branches waits for the pull request.
                            if let Some(open) = &mut this.open {
                                open.mark_current(
                                    branch.strip_prefix("origin/").unwrap_or(&branch),
                                );
                            }
                            this.refresh_side_data(cx);
                        }
                        this.reload_popouts();
                        this.reload_projects();
                        this.load_popped_details(&thread_id, cx);
                    }
                    Err(error) => this.git_failed(&thread_id, "Couldn't switch branch", error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn push_branch(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let engine = self.engine.clone();
        let thread_id = open.thread.id.clone();
        let named = self.main_repository_prefix();
        self.progress("Pushing…");
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { engine.push_branch(&thread_id) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(output) => {
                        let line = output.lines().find(|line| !line.trim().is_empty());
                        let told = match line {
                            Some(line) => format!("Pushed. {}", line.trim()),
                            None => "Pushed.".into(),
                        };
                        this.succeed(format!("{named}{told}"));
                        this.refresh_side_data(cx);
                    }
                    Err(error) => this.fail_and_keep(&format!("{named}Couldn't push"), error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Opens the new-branch bar, or closes it.
    pub(super) fn toggle_branch_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.branch_bar_open = !self.branch_bar_open;
        if self.branch_bar_open {
            self.branch_input
                .update(cx, |state, cx| state.set_value("", window, cx));
            self.branch_input
                .update(cx, |state, cx| state.focus(window, cx));
        }
        cx.notify();
    }

    pub(super) fn create_branch_from_input(&mut self, cx: &mut Context<Self>) {
        let name = self.branch_input.read(cx).value().trim().to_string();
        let Some(open) = &self.open else { return };
        if name.is_empty() {
            return;
        }
        let engine = self.engine.clone();
        let thread_id = open.thread.id.clone();
        let revision = self.revision;
        self.branch_bar_open = false;
        self.progress(format!("Creating {name}…"));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    engine.create_branch(&thread_id, &name, None).map(|_| name)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(name) => {
                        this.succeed(format!("Created and switched to {name}."));
                        if this.revision == revision {
                            this.reload_open_thread();
                            if let Some(open) = &mut this.open {
                                open.mark_current(&name);
                            }
                            this.refresh_side_data(cx);
                        }
                        this.reload_projects();
                    }
                    Err(error) => this.fail_and_keep("Couldn't create the branch", error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn fetch_origin_of(&mut self, thread_id: ThreadId, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        let revision = self.revision;
        self.progress("Fetching origin…");
        cx.notify();
        let id = thread_id.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { engine.fetch_origin_asking(&id) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(()) => {
                        this.succeed("Fetched origin.");
                        if this.revision == revision {
                            this.refresh_side_data(cx);
                        }
                    }
                    Err(error) => this.git_failed(&thread_id, "Couldn't fetch", error),
                }
                this.load_popped_details(&thread_id, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Whether the open chat can start a git step: nothing may be writing to
    /// its folder, and one step runs at a time.
    pub(super) fn git_step_blocked(&self, open: &OpenThread, cx: &App) -> bool {
        self.git_chat_blocked(&GitChat::of(open), cx)
    }

    /// [`Self::git_step_blocked`] of `chat`.
    pub(super) fn git_chat_blocked(&self, chat: &GitChat, cx: &App) -> bool {
        self.preparing.contains(&chat.id)
            || self.publishing.contains_key(&chat.id)
            || self.git_busy.read(cx).contains(&chat.workdir)
            || self.projects.iter().any(|entry| {
                entry.project.id == chat.project
                    && entry.threads.iter().any(|thread| {
                        thread.worktree_path.as_deref() == chat.worktree.as_deref()
                            && matches!(
                                thread.status,
                                ThreadStatus::Running | ThreadStatus::NeedsApproval
                            )
                    })
            })
    }

    /// Pushes `branch`, after a commit of what is there with `commit`, and
    /// opens a pull request with `open_pr`. Both are named after the chat. With
    /// `new_branch` on a feature branch made for the commit.
    pub(super) fn publish_step(
        &mut self,
        chat: GitChat,
        branch: String,
        commit: bool,
        open_pr: bool,
        new_branch: bool,
        cx: &mut Context<Self>,
    ) {
        if self.git_chat_blocked(&chat, cx) {
            return;
        }
        let engine = self.engine.clone();
        let thread_id = chat.id;
        let title = chat.title;
        let open_workdir = chat.workdir;
        let revision = self.revision;
        let repository = match self.shows(&thread_id) {
            true => self.main_repository_prefix(),
            false => String::new(),
        };
        let cancel: Arc<AtomicBool> = Arc::default();
        self.publishing.insert(thread_id.clone(), cancel.clone());
        self.git_busy.update(cx, |busy, cx| {
            cx.notify();
            busy.insert(open_workdir.clone())
        });
        self.progress("Publishing the branch…");
        cx.notify();
        let saves = commit.then(|| save_pending(&open_workdir, cx));
        let (busy, claimed) = (self.git_busy.clone(), open_workdir);
        cx.spawn(async move |this, cx| {
            let id = thread_id.clone();
            let saved = match saves {
                Some(saves) => saves.await,
                None => Ok(()),
            };
            let result = match saved {
                Err(error) => Err(perihelion_engine::Error::Invalid(error)),
                Ok(()) => {
                    let cancel = cancel.clone();
                    cx.background_spawn(async move {
                        let named = |wanted: bool| wanted.then_some(title.as_str());
                        perihelion_git::cancellable(cancel, || {
                            if new_branch {
                                engine.publish_on_new_branch(&id, &branch, &title, open_pr)
                            } else {
                                engine.publish(&id, &branch, named(commit), named(open_pr))
                            }
                        })
                    })
                    .await
                }
            };
            // Freed even when this window is gone.
            release_git(&busy, &claimed, cx);
            let _ = this.update(cx, |this, cx| {
                this.publishing.remove(&thread_id);
                match result {
                    Ok(Some(url)) => {
                        this.succeed(format!("{repository}Pull request created: {url}"));
                        if this.settings.open_pr_in_browser {
                            let _ = crate::links::open_url(&url, cx);
                        }
                    }
                    Ok(None) => this.succeed(format!("{repository}Pushed.")),
                    // The user's own stop is not a failure.
                    Err(error) if cancel.load(Ordering::Relaxed) => {
                        this.warn_line(format!("{repository}{error}"))
                    }
                    Err(error) => {
                        let what = format!("{repository}Couldn't finish the git step");
                        this.git_failed(&thread_id, &what, error)
                    }
                }
                // An earlier step may have worked even if a later one failed.
                if this.revision == revision {
                    this.refresh_side_data(cx);
                }
                this.load_popped_details(&thread_id, cx);
                cx.notify();
            });
        })
        .detach();
    }
}

impl Workspace {
    /// Stops the publish of `thread`, while there is one.
    pub(super) fn stop_publish_button(&self, thread: &ThreadId) -> Option<Button> {
        let cancel = self.publishing.get(thread)?.clone();
        Some(
            Button::new("git-cancel")
                .ghost()
                .small()
                .label("Cancel")
                .accessibility_label("Cancel the git step")
                .tooltip("Stop the running action; finished commits are kept")
                .on_click(move |_, _, _| cancel.store(true, Ordering::Relaxed)),
        )
    }
}

/// Whether the branch has a pull request that can still take its commits.
pub(super) fn has_open_pr(open: &OpenThread) -> bool {
    open.current_pr
        .as_ref()
        .is_some_and(|pr| pr.state == "OPEN")
}
