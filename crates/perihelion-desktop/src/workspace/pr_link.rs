//! A link with `pr=`: the chat that pull request is linked to, or, when the user says yes, a
//! checkout of it in a worktree and chat of its own.

use std::path::PathBuf;

use perihelion_engine::{LinkedPrompt, repo_link_name};
use perihelion_git::{ItemRef, origin_repo, page_repo};

use super::palette_extras::LinkAsk;
use super::*;

impl Workspace {
    pub(super) fn open_linked_pr(
        &mut self,
        pr: ItemRef,
        prompt: Option<LinkedPrompt>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(thread) = self.chat_of_pr(&pr) {
            self.open_thread_inner(&thread, false, window, cx);
            if let Some(prompt) = prompt {
                self.fill_linked_prompt(&thread, prompt, window, cx);
            }
            return;
        }
        let folders = self.recent_folders();
        cx.spawn_in(window, async move |this, cx| {
            let repo = pr.repo.clone();
            let found = cx
                .background_spawn(async move {
                    folders.into_iter().find(|(_, folder)| {
                        origin_repo(folder).is_some_and(|origin| origin.same(&repo))
                            || (page_repo(folder).ok().flatten())
                                .is_some_and(|page| page.same(&repo))
                    })
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match found {
                    Some((project, folder)) => {
                        this.ask_to_check_out(project, folder, pr, prompt, window, cx)
                    }
                    None => {
                        // The chat of no project is told which pull request was meant.
                        let url = ItemRef::url(&pr.repo, pr.number, false);
                        let prompt = Some(match prompt {
                            Some(said) => LinkedPrompt {
                                text: format!("{}\n\n{url}", said.text),
                                ..said
                            },
                            None => LinkedPrompt {
                                text: url,
                                hidden: 0,
                            },
                        });
                        let ask = LinkAsk {
                            prompt,
                            ..LinkAsk::default()
                        };
                        this.ask_without_project(repo_link_name(&pr.repo), ask, window, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The chat last worked in of those `pr` is linked to.
    fn chat_of_pr(&self, pr: &ItemRef) -> Option<ThreadId> {
        let linked = |url: &str| {
            ItemRef::parse(url)
                .is_some_and(|item| item.number == pr.number && item.repo.same(&pr.repo))
        };
        (self.projects.iter())
            .filter(|entry| !entry.meta.archived)
            .flat_map(|entry| &entry.threads)
            .filter(|thread| {
                (self.engine.row_links(&thread.id))
                    .is_some_and(|links| links.pulls.iter().any(|(item, _)| linked(&item.url)))
            })
            .max_by_key(|thread| thread.updated_at)
            .map(|thread| thread.id.clone())
    }

    /// Checking out runs the project's setup script on the pull request's code, so a link
    /// alone never does it.
    fn ask_to_check_out(
        &mut self,
        project: ProjectId,
        folder: PathBuf,
        pr: ItemRef,
        prompt: Option<LinkedPrompt>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.asking_to_add.upgrade().is_some() {
            self.notice =
                Some("Answer the question about the first link, then open this one again.".into());
            return;
        }
        let asking = std::rc::Rc::new(());
        self.asking_to_add = std::rc::Rc::downgrade(&asking);
        let named = format!("{}#{}", repo_link_name(&pr.repo), pr.number);
        let into = (self.projects.iter())
            .find(|entry| entry.project.id == project)
            .map(|entry| entry.project.name.clone())
            .unwrap_or_default();
        let owner = cx.entity().downgrade();
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let _ = &asking;
            let (owner, folder, pr, prompt) =
                (owner.clone(), folder.clone(), pr.clone(), prompt.clone());
            alert
                .title(format!("Check out {named}?"))
                .description(format!(
                    "This puts the pull request's code in a new worktree of {into} and runs \
                     the project's setup script on it."
                ))
                .confirm()
                .ok_text("Check out")
                .on_ok(move |_, window, cx| {
                    let _ = owner.update(cx, |this, cx| {
                        this.check_out_linked_pr(
                            folder.clone(),
                            pr.clone(),
                            prompt.clone(),
                            window,
                            cx,
                        )
                    });
                    true
                })
        });
    }

    fn check_out_linked_pr(
        &mut self,
        folder: PathBuf,
        pr: ItemRef,
        prompt: Option<LinkedPrompt>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.claim_folder(&folder, cx) {
            return;
        }
        self.notice = Some(format!("Checking out #{}...", pr.number).into());
        let engine = self.engine.clone();
        let busy = self.git_busy.clone();
        cx.spawn_in(window, async move |this, cx| {
            let claimed = folder.clone();
            let made = cx
                .background_spawn(async move {
                    let url = ItemRef::url(&pr.repo, pr.number, false);
                    let thread =
                        engine.checkout_pr_in_worktree(&folder, &pr.repo, pr.number, "", &url)?;
                    let scripts = engine.worktree_scripts(&thread);
                    Ok::<_, perihelion_engine::Error>((thread, scripts.ok()))
                })
                .await;
            crate::review_view::release_git(&busy, &claimed, cx);
            let _ = this.update_in(cx, |this, window, cx| {
                match made {
                    Ok((thread, scripts)) => {
                        this.notice = None;
                        this.reload_projects();
                        this.open_thread_inner(&thread.id, false, window, cx);
                        if let Some(prompt) = prompt {
                            this.fill_linked_prompt(&thread.id, prompt, window, cx);
                        }
                        if let Some(scripts) = scripts {
                            this.start_setup(&scripts, window, cx);
                        }
                    }
                    Err(error) => this.fail("Couldn't check out the pull request", error),
                }
                cx.notify();
            });
        })
        .detach();
    }
}
