//! Multi-repo projects: linking another repository to a project from its
//! menu, and unlinking it again.

use perihelion_engine::LinkedRepo;

use perihelion_engine::ThreadRepo;

use super::*;

impl Workspace {
    /// "Link another repository…": asks for a folder and links the git
    /// repository it is in. Chats made from now on get a worktree of it.
    pub(super) fn link_repo(
        &mut self,
        project_id: &ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Link".into()),
        });
        let engine = self.engine.clone();
        let project_id = project_id.clone();
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let result = cx
                .background_spawn(async move { engine.link_repo(&project_id, &path) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(repo) => {
                        this.notice = Some(
                            format!(
                                "Linked {}. New worktree chats get their own worktree of it.",
                                repo.name
                            )
                            .into(),
                        );
                        this.reload_projects();
                    }
                    Err(error) => this.fail("Couldn't link the repository", error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Unlinks a repository. Worktrees chats already have of it stay.
    pub(super) fn unlink_repo(
        &mut self,
        project_id: &ProjectId,
        repo: &LinkedRepo,
        cx: &mut Context<Self>,
    ) {
        match self.engine.unlink_repo(project_id, &repo.root_path) {
            Ok(()) => {
                self.notice = Some(format!("Unlinked {}.", repo.name).into());
                self.reload_projects();
            }
            Err(error) => self.fail("Couldn't unlink the repository", error),
        }
        cx.notify();
    }

    /// What leads a notice about a git step in the chat's own checkout: the
    /// project's name when the chat has other repositories too, else nothing.
    /// Read before the step starts: another chat may be open when it ends.
    pub(super) fn main_repository_prefix(&self) -> String {
        match self.review_repositories().first() {
            Some((name, path)) if self.open.as_ref().is_some_and(|open| open.workdir == *path) => {
                format!("{name}: ")
            }
            _ => String::new(),
        }
    }

    /// Lists submodules found with changes in the review panel, which can switch to them.
    pub(super) fn add_submodules(&mut self, found: Vec<ThreadRepo>, cx: &mut Context<Self>) {
        let Some(open) = &mut self.open else { return };
        let known = open.submodules.len();
        for repo in found {
            if open.submodules.iter().all(|(_, path)| *path != repo.path) {
                open.submodules.push((repo.name.into(), repo.path));
            }
        }
        if open.submodules.len() == known {
            return;
        }
        let workdir = open.workdir.clone();
        let repositories = self.review_repositories();
        for (at, review) in &self.reviews {
            if *at == workdir {
                review.update(cx, |review, cx| {
                    review.set_repositories(repositories.clone(), cx)
                });
            }
        }
    }

    /// The repositories the review panel can switch between for the open
    /// chat: its own checkout first, then the linked ones and the modified
    /// submodules.
    pub(super) fn review_repositories(&self) -> Vec<(SharedString, PathBuf)> {
        let Some(open) = &self.open else {
            return Vec::new();
        };
        self.review_repositories_of(&open.thread, &open.workdir, &open.submodules)
    }

    /// [`Self::review_repositories`] for `thread`, which works in `workdir`.
    pub(super) fn review_repositories_of(
        &self,
        thread: &Thread,
        workdir: &std::path::Path,
        submodules: &[(SharedString, PathBuf)],
    ) -> Vec<(SharedString, PathBuf)> {
        let repos = self.engine.thread_repos(thread).unwrap_or_default();
        if repos.is_empty() && submodules.is_empty() {
            return Vec::new();
        }
        let main = self
            .projects
            .iter()
            .find(|entry| entry.project.id == thread.project_id)
            .map(|entry| entry.project.name.clone())
            .unwrap_or_else(|| "This project".to_owned());
        // A plain project folder is not a repository to review.
        let own = workdir
            .ancestors()
            .find(|dir| dir.join(".git").exists())
            .is_some_and(|dir| !perihelion_engine::is_folder_worktree_root(dir));
        own.then(|| (SharedString::from(main), workdir.to_path_buf()))
            .into_iter()
            .chain(
                repos
                    .into_iter()
                    .map(|repo| (SharedString::from(repo.name), repo.path)),
            )
            .chain(submodules.to_vec())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, base::Root, px, size, test::TestWindowExt as _};
    use std::process::Command;

    fn publish(ws: &mut Workspace, cx: &mut Context<Workspace>) {
        let chat = super::super::git::GitChat::of(ws.open.as_ref().unwrap());
        ws.publish_step(chat, "work".into(), false, false, false, cx);
    }

    fn git(dir: &std::path::Path, args: &[&str]) {
        let out = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    #[gpui_kit::test]
    fn a_git_result_names_the_repository_it_started_in(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let [app_dir, api_dir, other_dir, remote] = ["app", "api", "other", "remote"].map(|name| {
            let dir = tmp.path().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            let bare = if name == "remote" {
                "--bare"
            } else {
                "--quiet"
            };
            git(&dir, &["init", bare, "-b", "main"]);
            if name != "remote" {
                git(&dir, &["commit", "-q", "--allow-empty", "-m", "first"]);
            }
            dir.canonicalize().unwrap()
        });
        // Publishing from `main` is refused.
        git(&app_dir, &["checkout", "-q", "-b", "work"]);
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(&app_dir).unwrap();
        engine.link_repo(&project.id, &api_dir).unwrap();
        let other = engine.add_project(&other_dir).unwrap();
        let chat = |project: &ProjectId| {
            engine
                .create_thread(project, "t", Isolation::ProjectRoot)
                .unwrap()
                .id
        };
        let (here, elsewhere) = (chat(&project.id), chat(&other.id));
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        let mut owner = None;
        let frame = cx.open_window(size(px(1200.), px(780.)), |window, app| {
            let entity = app.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            owner = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = owner.unwrap();
        cx.run_until_parked();
        // Starts a step in `here` and leaves for the other chat before it ends.
        let mut told = |step: &dyn Fn(&mut Workspace, &mut Context<Workspace>)| {
            cx.update_window(frame.into(), |_, window, app| {
                view.update(app, |ws, cx| {
                    ws.open_thread(&here, window, cx);
                    step(ws, cx);
                    ws.open_thread(&elsewhere, window, cx);
                });
            })
            .unwrap();
            cx.run_until_parked();
            cx.read(|app| view.read(app).notice.as_ref().unwrap().to_string())
        };
        // No remote yet.
        let failed = told(&|ws, cx| ws.push_branch(cx));
        assert!(failed.starts_with("app: Couldn't push"), "{failed}");
        let failed = told(&|ws, cx| publish(ws, cx));
        assert!(failed.starts_with("app: Couldn't finish"), "{failed}");
        git(
            &app_dir,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        let pushed = told(&|ws, cx| publish(ws, cx));
        assert_eq!(pushed, "app: Pushed.");
        let pushed = told(&|ws, cx| ws.push_branch(cx));
        assert!(pushed.starts_with("app: Pushed."), "{pushed}");

        // While a publish from the card runs, its Cancel sets what stops it.
        let cancel = std::sync::Arc::<std::sync::atomic::AtomicBool>::default();
        cx.update_window(frame.into(), |_, window, app| {
            view.update(app, |ws, cx| {
                ws.open_thread(&here, window, cx);
                ws.show_git_actions(true, cx);
                ws.publishing.insert(here.clone(), cancel.clone());
                cx.notify();
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            window.render_frame(app);
            window.click("toggle-details", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, app| {
            window.render_frame(app);
            window.click("git-cancel", app);
        })
        .unwrap();
        assert!(cancel.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[gpui_kit::test]
    fn a_submodule_the_turn_changed_can_be_reviewed(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let [app_dir, lib] = ["app", "lib"].map(|name| {
            let dir = tmp.path().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            git(&dir, &["init", "-q", "-b", "main"]);
            git(&dir, &["commit", "-q", "--allow-empty", "-m", "first"]);
            dir.canonicalize().unwrap()
        });
        let add = ["-c", "protocol.file.allow=always", "submodule", "add", "-q"];
        git(
            &app_dir,
            &[&add[..], &[lib.to_str().unwrap(), "lib"]].concat(),
        );
        git(&app_dir, &["commit", "-q", "-m", "submodule"]);
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(&app_dir).unwrap();
        let chat = engine
            .create_thread(&project.id, "t", Isolation::ProjectRoot)
            .unwrap()
            .id;
        engine.checkpoint_agent_turn(&chat, 1);
        let session = perihelion_core::ProviderSession {
            id: perihelion_core::ProviderSessionId::generate(),
            thread_id: chat.clone(),
            provider: "claude-code".into(),
            account_id: None,
            model: "opus".into(),
            native_session_id: None,
            last_completed_run_ordinal: 1,
            context_window: None,
            used_tokens: None,
            cost_micros: None,
            native_cost_micros: None,
            cost_currency: None,
            created_at: 1,
        };
        engine.store().upsert_session(&session).unwrap();
        let run = perihelion_core::Run {
            id: perihelion_core::RunId::generate(),
            thread_id: chat.clone(),
            ordinal: 1,
            session_id: session.id,
            status: perihelion_core::RunStatus::Completed,
            started_at: 1,
            finished_at: Some(2),
        };
        engine.store().insert_run(&run).unwrap();
        // Committed on both sides: nothing differs from `HEAD`, only from before the turn.
        let module = app_dir.join("lib");
        std::fs::write(module.join("new.txt"), "new").unwrap();
        git(&module, &["add", "-A"]);
        git(&module, &["commit", "-q", "-m", "turn"]);
        git(&app_dir, &["commit", "-q", "-am", "turn"]);
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        let mut owner = None;
        let frame = cx.open_window(size(px(1200.), px(780.)), |window, app| {
            let entity = app.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            owner = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = owner.unwrap();
        cx.update_window(frame.into(), |_, window, app| {
            view.update(app, |ws, cx| ws.open_thread(&chat, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        cx.read(|app| {
            let repositories = view.read(app).review_repositories();
            assert!(
                repositories
                    .iter()
                    .any(|(name, at)| name == "lib" && *at == module),
                "{repositories:?}"
            );
        });
    }
}
