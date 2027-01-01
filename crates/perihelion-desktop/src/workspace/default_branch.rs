//! Git steps of the details card that look at the branch first: Pull, and the
//! question before a step on the default branch.

use super::git::GitChat;
use super::*;
use crate::default_branch::{self, Step};

impl Workspace {
    /// Keeps the branch the review made on the chat it belongs to.
    pub(super) fn note_new_branch(&mut self, branch: &str, cx: &mut Context<Self>) {
        if let Some(id) = self.open.as_ref().map(|open| open.thread.id.clone()) {
            self.note_branch_of(&id, branch, cx);
        }
    }

    /// [`Self::note_new_branch`] for the chat `id`.
    pub(super) fn note_branch_of(&mut self, id: &ThreadId, branch: &str, cx: &mut Context<Self>) {
        let Some(workdir) = self.draft_workdir(id) else {
            return;
        };
        let engine = self.engine.clone();
        let id = id.clone();
        let branch = branch.to_owned();
        cx.spawn(async move |this, cx| {
            let kept = cx
                .background_spawn(async move {
                    // The review can show another repository of the project.
                    let here = perihelion_git::head_branch(&workdir).ok().flatten();
                    if here.as_deref() == Some(branch.as_str()) {
                        engine.keep_branch(&id, &branch)
                    } else {
                        Ok(())
                    }
                    .map(|()| id)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match kept {
                    Ok(id) => {
                        if this.open.as_ref().is_some_and(|open| open.thread.id == id) {
                            this.reload_open_thread();
                        }
                        this.reload_popouts();
                        this.reload_projects();
                    }
                    Err(error) => this.fail("Couldn't note the new branch", error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Fast-forwards the chat's branch to its upstream.
    pub(super) fn pull_branch_of(&mut self, chat: GitChat, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        let thread_id = chat.id;
        let workdir = chat.workdir;
        let named = match self.shows(&thread_id) {
            true => self.main_repository_prefix(),
            false => String::new(),
        };
        let revision = self.revision;
        if !self.claim_folder(&workdir, cx) {
            return;
        }
        let busy = self.git_busy.clone();
        self.progress("Pulling latest changes...");
        cx.notify();
        let id = thread_id.clone();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { engine.pull(&id) }).await;
            release_git(&busy, &workdir, cx);
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(pulled) if pulled.moved => this.succeed(format!(
                        "{named}Pulled. Updated {} from {}",
                        pulled.branch, pulled.upstream
                    )),
                    Ok(pulled) => this.succeed(format!(
                        "{named}Already up to date. {} is already synchronized.",
                        pulled.branch
                    )),
                    Err(error) => {
                        this.git_failed(&thread_id, &format!("{named}Pull failed"), error)
                    }
                }
                this.load_popped_details(&thread_id, cx);
                if this.revision == revision {
                    this.refresh_side_data(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// [`Self::publish_step`], after asking when `branch` is the default one,
    /// in `window`.
    pub(super) fn publish_asking(
        &mut self,
        chat: GitChat,
        branch: String,
        commit: bool,
        open_pr: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let step = Step {
            commits: commit && chat.dirty,
            pushes: true,
            pr: open_pr,
        };
        let has_changes = chat.dirty;
        let workdir = chat.workdir.clone();
        let revision = self.revision;
        cx.spawn_in(window, async move |this, cx| {
            let question = cx
                .background_spawn(
                    async move { default_branch::question(&workdir, step, has_changes) },
                )
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if !this.git_chat_stands(&chat.id, revision) {
                    return;
                }
                let Some(question) = question else {
                    this.publish_step(chat, branch, commit, open_pr, false, cx);
                    return;
                };
                let owner = cx.entity().downgrade();
                let branch = question.branch.clone();
                default_branch::ask(window, cx, question, move |feature, _, cx| {
                    let branch = branch.clone();
                    let _ = owner.update(cx, |this, cx| {
                        if !this.git_chat_stands(&chat.id, revision) {
                            return;
                        }
                        if feature {
                            this.publish_step(chat.clone(), branch, commit, open_pr, true, cx);
                        } else {
                            this.publish_step(chat.clone(), branch, commit, open_pr, false, cx);
                        }
                    });
                });
            });
        })
        .detach();
    }
}
