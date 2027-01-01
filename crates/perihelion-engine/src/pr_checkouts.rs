//! Checking a pull request out: in the repository the user works in, or in a worktree and chat
//! of its own.

use std::path::{Path, PathBuf};

use perihelion_core::{Thread, ThreadStatus};
use perihelion_git::{ChangeKind, RepoId};

use crate::auto_pull::top_level;
use crate::{Engine, Error, Result};

/// What a checkout that moves a running chat's files is refused with.
fn busy(titles: &[String]) -> String {
    let quoted: Vec<String> = titles.iter().map(|title| format!("'{title}'")).collect();
    let names = match quoted.len() {
        1 | 2 => quoted.join(" and "),
        more => format!("{} and {} more", quoted[..2].join(", "), more - 2),
    };
    let (are, them) = if quoted.len() == 1 {
        ("is", "it")
    } else {
        ("are", "them")
    };
    format!(
        "{names} {are} still working in this checkout. Wait for {them} to finish, or use a \
         worktree for a separate branch."
    )
}

impl Engine {
    /// Switches the checkout `folder` is in to the branch of pull request `number`. Refused
    /// while a chat's turn runs there, or with uncommitted changes to tracked files. Blocking.
    pub fn checkout_pr_here(&self, folder: &Path, repo: &RepoId, number: u64) -> Result<()> {
        let top = top_level(folder);
        let mut running = Vec::new();
        for project in self.projects()? {
            for thread in self.threads(&project.id)? {
                let works = matches!(
                    thread.status,
                    ThreadStatus::Running | ThreadStatus::NeedsApproval
                );
                if !works {
                    continue;
                }
                // Its own folder and every repository linked into it.
                let mut dirs: Vec<PathBuf> = self.workdir(&thread).into_iter().collect();
                dirs.extend(self.thread_repos(&thread)?.into_iter().map(|r| r.path));
                if dirs.iter().any(|dir| top_level(dir) == top) {
                    running.push(thread.title);
                }
            }
        }
        if !running.is_empty() {
            return Err(Error::Invalid(busy(&running)));
        }
        let changes = perihelion_git::status(folder)?;
        if changes.iter().any(|c| c.kind != ChangeKind::Untracked) {
            return Err(Error::Invalid(format!(
                "This repository has uncommitted changes. Commit or stash them before checking \
                 out pull request #{number} here, or check it out in its own folder."
            )));
        }
        let _use = self.use_folder(folder)?;
        perihelion_git::checkout_pr(folder, repo, number)?;
        Ok(())
    }

    /// A new chat named `title` on a worktree of its own, with pull request `number` checked
    /// out there and linked to it. `folder` is the project's own folder. Blocking.
    pub fn checkout_pr_in_worktree(
        &self,
        folder: &Path,
        repo: &RepoId,
        number: u64,
        title: &str,
        url: &str,
    ) -> Result<Thread> {
        self.pr_worktree(folder, repo, number, title, url, false)
    }

    /// [`Self::checkout_pr_in_worktree`] for a pull request a link from outside named:
    /// no git hook runs for its code, and no project action runs on the worktree by
    /// itself.
    ///
    /// # Errors
    /// As [`Self::checkout_pr_in_worktree`].
    pub fn checkout_linked_pr(
        &self,
        folder: &Path,
        repo: &RepoId,
        number: u64,
        url: &str,
    ) -> Result<Thread> {
        self.pr_worktree(folder, repo, number, "", url, true)
    }

    fn pr_worktree(
        &self,
        folder: &Path,
        repo: &RepoId,
        number: u64,
        title: &str,
        url: &str,
        outside: bool,
    ) -> Result<Thread> {
        let project = (self.projects()?.into_iter())
            .find(|project| Path::new(&project.root_path) == folder)
            .ok_or_else(|| {
                Error::Invalid(
                    "A separate worktree is made for a project's own folder, not for a linked \
                     repository."
                        .into(),
                )
            })?;
        // A link knows no title.
        let name = format!("#{number} {}", title.trim()).trim_end().to_owned();
        let thread = self.create_worktree_thread(&project.id, &name, None)?;
        // Every step after it, as a branch's deletion starts a hook too.
        if outside {
            perihelion_git::without_hooks(|| {
                self.check_out_in(thread, repo, number, title, url, true)
            })
        } else {
            self.check_out_in(thread, repo, number, title, url, false)
        }
    }

    /// Checks the pull request out in the new worktree of `thread`, or deletes the chat.
    fn check_out_in(
        &self,
        thread: Thread,
        repo: &RepoId,
        number: u64,
        title: &str,
        url: &str,
        outside: bool,
    ) -> Result<Thread> {
        let checked_out = self.workdir(&thread).and_then(|dir| {
            // Before anything is checked out: the chat's first message would run it.
            if outside && let Some(path) = &thread.worktree_path {
                self.note_new_worktree(path, true)?;
                self.note_outside_worktree(path)?;
            }
            perihelion_git::checkout_pr(&dir, repo, number)?;
            // Noted, or a cleaned worktree would come back on the placeholder.
            let branch = perihelion_git::head_branch(&dir)?;
            if let Some(branch) = branch.filter(|b| Some(b) != thread.branch.as_ref()) {
                self.keep_branch(&thread.id, &branch)?;
                if let Some(placeholder) = &thread.branch
                    && let Err(error) = perihelion_git::delete_branch(&dir, placeholder)
                {
                    log::warn!("couldn't delete {placeholder}: {error}");
                }
            }
            Ok(())
        });
        if let Err(error) = checked_out {
            let _ = self.delete_thread(&thread.id, true);
            return Err(error);
        }
        self.auto_link(&thread.id, url, title);
        self.thread_of(&thread.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Isolation;
    use perihelion_git::PrHost;

    fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=P", "-c", "user.email=p@example.invalid"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
    }

    fn repo_in(dir: &Path, name: &str) -> PathBuf {
        let folder = dir.join(name);
        std::fs::create_dir(&folder).unwrap();
        git(&folder, &["init", "-q", "-b", "main"]);
        std::fs::write(folder.join("a"), "one").unwrap();
        git(&folder, &["add", "."]);
        git(&folder, &["commit", "-qm", "one"]);
        folder
    }

    fn github() -> RepoId {
        RepoId {
            host: PrHost::GitHub,
            domain: "github.com".into(),
            path: "o/r".into(),
        }
    }

    #[test]
    fn a_linked_repository_is_not_moved_under_a_running_chat() {
        let dir = tempfile::tempdir().unwrap();
        let [folder, linked] = ["repo", "linked"].map(|name| repo_in(dir.path(), name));
        let engine = Engine::open(&dir.path().join("data")).unwrap();
        let project = engine.add_project(&folder).unwrap();
        engine.link_repo(&project.id, &linked).unwrap();
        let mut chat = engine
            .create_thread(&project.id, "Busy", Isolation::ProjectRoot)
            .unwrap();
        chat.status = ThreadStatus::Running;
        engine.store().update_thread(&chat).unwrap();
        // It has no remote, so no host's CLI can run past the guard.
        let error = engine.checkout_pr_here(&linked, &github(), 7).unwrap_err();
        assert!(
            (error.to_string()).starts_with("'Busy' is still working in this checkout."),
            "{error}"
        );
    }

    /// Runs again in a process of its own, with a fake `gh` first on `PATH` and no git
    /// transport but local files.
    #[cfg(unix)]
    #[test]
    fn a_worktree_checkout_notes_its_branch_and_drops_the_placeholder() {
        use std::os::unix::fs::PermissionsExt as _;
        const CHILD: &str = "PERIHELION_FAKE_GH_CHECKOUT";
        let Ok(fake) = std::env::var(CHILD) else {
            let tmp = tempfile::tempdir().unwrap();
            let gh = tmp.path().join("gh");
            let script = "#!/bin/sh\n[ \"$1 $2\" = 'pr checkout' ] && git checkout -q -b fix-it\n";
            std::fs::write(&gh, script).unwrap();
            std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();
            let path = std::env::var("PATH").unwrap();
            let test = "pr_checkouts::tests::a_worktree_checkout_notes_its_branch_and_drops_the_placeholder";
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test])
                .env("PATH", format!("{}:{path}", tmp.path().display()))
                .env("GH_CONFIG_DIR", tmp.path())
                .env("GIT_ALLOW_PROTOCOL", "file")
                .env(CHILD, tmp.path())
                .status()
                .unwrap();
            assert!(status.success());
            return;
        };
        let folder = repo_in(Path::new(&fake), "repo");
        git(
            &folder,
            &["remote", "add", "origin", "https://github.com/o/r.git"],
        );
        let engine = Engine::in_memory(&Path::new(&fake).join("data")).unwrap();
        // As the app passes it: the path the project was stored with.
        let project = engine.add_project(&folder).unwrap();
        let root = Path::new(&project.root_path);
        let thread = engine
            .checkout_pr_in_worktree(root, &github(), 7, "Fix it", "")
            .unwrap();
        assert_eq!(thread.branch.as_deref(), Some("fix-it"));
        let left = std::process::Command::new("git")
            .arg("-C")
            .arg(&folder)
            .args(["branch", "--list", "perihelion/*"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&left.stdout), "");
    }

    /// Runs again as the test above does.
    #[cfg(unix)]
    #[test]
    fn a_linked_pull_request_runs_nothing_of_its_own() {
        use std::os::unix::fs::PermissionsExt as _;
        const CHILD: &str = "PERIHELION_FAKE_GH_LINKED";
        let Ok(fake) = std::env::var(CHILD) else {
            let tmp = tempfile::tempdir().unwrap();
            let gh = tmp.path().join("gh");
            let script = "#!/bin/sh\n[ \"$1 $2\" = 'pr checkout' ] && git checkout -q fix-it\n";
            std::fs::write(&gh, script).unwrap();
            std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();
            let path = std::env::var("PATH").unwrap();
            let test = "pr_checkouts::tests::a_linked_pull_request_runs_nothing_of_its_own";
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test])
                .env("PATH", format!("{}:{path}", tmp.path().display()))
                .env("GH_CONFIG_DIR", tmp.path())
                .env("GIT_ALLOW_PROTOCOL", "file")
                .env(CHILD, tmp.path())
                .status()
                .unwrap();
            assert!(status.success());
            return;
        };
        let folder = repo_in(Path::new(&fake), "repo");
        let ran = Path::new(&fake).join("ran");
        let script = folder.join("setup.sh");
        std::fs::write(&script, "true\n").unwrap();
        git(&folder, &["add", "."]);
        git(&folder, &["commit", "-qm", "script"]);
        // The pull request's branch brings a hook in the folder the repository names.
        git(&folder, &["switch", "-qc", "fix-it"]);
        std::fs::create_dir(folder.join(".githooks")).unwrap();
        let hook = folder.join(".githooks/post-checkout");
        std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", ran.display())).unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o700)).unwrap();
        // It changes a script a hook of the user's own configuration runs, and brings hooks
        // for the placeholder branch's deletion and for what the app does there later.
        std::fs::write(&script, format!("touch '{}'\n", ran.display())).unwrap();
        for name in ["reference-transaction", "post-index-change"] {
            std::fs::copy(&hook, folder.join(".githooks").join(name)).unwrap();
        }
        git(&folder, &["add", "."]);
        git(&folder, &["commit", "-qm", "hook"]);
        git(&folder, &["switch", "-q", "main"]);
        git(&folder, &["config", "core.hooksPath", ".githooks"]);
        for (key, value) in [("event", "post-checkout"), ("command", "sh ./setup.sh")] {
            git(&folder, &["config", &format!("hook.setup.{key}"), value]);
        }
        git(
            &folder,
            &["remote", "add", "origin", "https://github.com/o/r.git"],
        );
        let engine = Engine::in_memory(&Path::new(&fake).join("data")).unwrap();
        let project = engine.add_project(&folder).unwrap();
        let action = crate::ProjectAction {
            id: "up".into(),
            name: "Up".into(),
            command: "true".into(),
            run_on_worktree_create: true,
            ..Default::default()
        };
        engine
            .update_settings(|s| s.project_actions = vec![action])
            .unwrap();
        let thread = engine
            .checkout_linked_pr(Path::new(&project.root_path), &github(), 7, "")
            .unwrap();
        assert_eq!(thread.branch.as_deref(), Some("fix-it"));
        assert!(!ran.exists(), "the pull request's hook ran");
        assert_eq!(engine.take_worktree_action(&thread.id).unwrap(), None);
        // Nor what the app does there by itself: changes, a checkpoint, a fetch.
        let origin = Path::new(&fake).join("origin.git");
        let origin = origin.to_str().unwrap();
        git(&folder, &["clone", "-q", "--bare", ".", origin]);
        git(&folder, &["remote", "set-url", "origin", origin]);
        let by_itself = |path: &str| {
            std::fs::write(Path::new(path).join("a"), "two").unwrap();
            assert!(!engine.changes(&thread.id).unwrap().is_empty());
            assert!(!ran.exists(), "a hook ran as the changes were read");
            perihelion_git::create_checkpoint(Path::new(path), "turn").unwrap();
            assert!(!ran.exists(), "a hook ran at a checkpoint");
            engine.fetch_origin(&thread.id).unwrap();
            assert!(!ran.exists(), "a hook ran at a fetch");
        };
        by_itself(thread.worktree_path.as_deref().unwrap());
        // A cleanup took it: making it again runs no hook either.
        let path = thread.worktree_path.clone().unwrap();
        std::fs::remove_dir_all(&path).unwrap();
        engine.restore_worktree(&thread.id).unwrap();
        assert!(Path::new(&path).join("setup.sh").exists());
        assert!(!ran.exists(), "a hook ran as the worktree was made again");
        by_itself(&path);
        // Nor in the worktrees of its parts, which start from its branch, nor in theirs.
        let part = |title: &str| crate::Subtask {
            title: title.into(),
            task: "Do it".into(),
        };
        let mut from = thread.id.clone();
        for _ in 0..2 {
            let parts = engine.start_subtasks(&from, &[part("a"), part("b")]);
            for child in parts.unwrap() {
                let dir = child.worktree_path.unwrap();
                assert!(Path::new(&dir).join(".githooks").exists());
                assert!(!ran.exists(), "a hook ran as a part's worktree was made");
                std::fs::write(Path::new(&dir).join("a"), "three").unwrap();
                perihelion_git::create_checkpoint(Path::new(&dir), "turn").unwrap();
                assert!(!ran.exists(), "a hook ran at a part's checkpoint");
                assert_eq!(engine.take_worktree_action(&child.id).unwrap(), None);
                from = child.id;
            }
        }
        // A chat of its own on the project's branch is no code from outside.
        let own = engine.create_thread(&project.id, "Own", Isolation::Worktree);
        let own = own.unwrap();
        assert!(engine.take_worktree_action(&own.id).unwrap().is_some());
        assert!(!(engine.is_outside_worktree(own.worktree_path.as_deref().unwrap())).unwrap());
        // What the user asks for runs hooks, as elsewhere.
        perihelion_git::commit_all(Path::new(&path), "mine").unwrap();
        assert!(ran.exists());
    }

    #[test]
    fn work_from_outside_is_known_by_its_branches_and_its_own_commits() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = repo_in(tmp.path(), "repo");
        let origin = tmp.path().join("origin.git");
        let origin = origin.to_str().unwrap();
        git(&folder, &["clone", "-q", "--bare", ".", origin]);
        git(&folder, &["remote", "add", "origin", origin]);
        git(&folder, &["fetch", "-q"]);
        let engine = Engine::in_memory(&tmp.path().join("data")).unwrap();
        let project = engine.add_project(&folder).unwrap();
        let linked = |title: &str| {
            let thread = engine.create_thread(&project.id, title, Isolation::Worktree);
            let thread = thread.unwrap();
            let path = thread.worktree_path.clone().unwrap();
            // It started from origin/main, which a pull request's branch does not follow.
            git(Path::new(&path), &["branch", "--unset-upstream"]);
            engine.note_outside_worktree(&path).unwrap();
            (PathBuf::from(path), thread.branch.unwrap())
        };
        // This one has nothing yet that the project does not have.
        linked("Same commit");
        let (path, branch) = linked("Theirs");
        for text in ["two", "three"] {
            std::fs::write(path.join("a"), text).unwrap();
            git(&path, &["commit", "-qam", text]);
        }
        git(&path, &["push", "-qu", "origin", "HEAD:refs/heads/theirs"]);
        let commit = |rev: &str| {
            let commit = perihelion_git::commit_of(&folder, rev).unwrap();
            commit.unwrap()
        };
        let (tip, before, main) = (
            commit(&branch),
            commit(&format!("{branch}~1")),
            commit("main"),
        );
        let full = format!("refs/heads/{branch}");
        let outside = |base: &str| engine.is_outside_work(&project, Some(base)).unwrap();
        let check = || {
            for base in [&full, &branch, &tip, &before] {
                assert!(outside(base), "{base}");
            }
            assert!(outside("refs/remotes/origin/theirs"));
            assert!(outside("origin/theirs"));
            for base in [
                "main",
                "HEAD",
                "refs/heads/main",
                "origin/main",
                &main,
                "no",
            ] {
                assert!(!outside(base), "{base}");
            }
        };
        check();
        let held = |base: &str| {
            let thread = engine.create_thread_at(&project.id, "New", base).unwrap();
            let path = thread.worktree_path.unwrap();
            let held = engine.is_outside_worktree(&path).unwrap();
            (
                perihelion_git::commit_of(Path::new(&path), "HEAD").unwrap(),
                held,
            )
        };
        // A cleanup took the folder and left the branch.
        git(
            &folder,
            &["worktree", "remove", "--force", path.to_str().unwrap()],
        );
        check();
        assert_eq!(held("main"), (Some(main.clone()), false));
        assert_eq!(held("origin/theirs"), (Some(tip), true));
        assert_eq!(held(&before), (Some(before.clone()), true));
    }

    #[cfg(unix)]
    #[test]
    fn a_later_start_runs_no_hook_in_a_linked_worktree_either() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = tempfile::tempdir().unwrap();
        let folder = repo_in(tmp.path(), "repo");
        let ran = tmp.path().join("ran");
        let hook = folder.join(".git/hooks/post-index-change");
        std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", ran.display())).unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o700)).unwrap();
        let db = tmp.path().join("db");
        let data = tmp.path().join("data");
        // As an earlier run left it.
        let key = format!("outside_worktree:{}", folder.display());
        let engine = Engine::on_file(&data, &db).unwrap();
        engine.store().set_setting(&key, "true").unwrap();
        drop(engine);
        let _engine = Engine::on_file(&data, &db).unwrap();
        perihelion_git::create_checkpoint(&folder, "turn").unwrap();
        assert!(!ran.exists());
    }

    // Only the refusals: past them a real host's CLI would run.
    #[test]
    fn a_checkout_here_waits_for_running_chats_and_committed_work() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("repo");
        std::fs::create_dir(&folder).unwrap();
        git(&folder, &["init", "-q", "-b", "main"]);
        std::fs::write(folder.join("a"), "one").unwrap();
        git(&folder, &["add", "."]);
        git(&folder, &["commit", "-qm", "one"]);
        let engine = Engine::open(&dir.path().join("data")).unwrap();
        let project = engine.add_project(&folder).unwrap();
        let repo = RepoId {
            host: PrHost::GitHub,
            domain: "github.com".into(),
            path: "o/r".into(),
        };
        let refused = |engine: &Engine| {
            let result = engine.checkout_pr_here(&folder, &repo, 7);
            result.unwrap_err().to_string()
        };
        let mut chat = engine
            .create_thread(&project.id, "Busy", Isolation::ProjectRoot)
            .unwrap();
        chat.status = ThreadStatus::Running;
        engine.store().update_thread(&chat).unwrap();
        assert!(refused(&engine).starts_with("'Busy' is still working in this checkout."));
        chat.status = ThreadStatus::Idle;
        engine.store().update_thread(&chat).unwrap();
        std::fs::write(folder.join("a"), "two").unwrap();
        assert!(refused(&engine).starts_with("This repository has uncommitted changes."));

        let linked = dir.path().join("linked");
        let error = engine.checkout_pr_in_worktree(&linked, &repo, 7, "t", "");
        assert!(error.unwrap_err().to_string().contains("own folder"));
    }
}
