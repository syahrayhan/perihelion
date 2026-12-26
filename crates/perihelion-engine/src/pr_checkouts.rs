//! Checking a pull request out: in the repository the user works in, or in a worktree and chat
//! of its own.

use std::path::Path;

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
                if works && (self.workdir(&thread)).is_ok_and(|dir| top_level(&dir) == top) {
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
        let project = (self.projects()?.into_iter())
            .find(|project| Path::new(&project.root_path) == folder)
            .ok_or_else(|| {
                Error::Invalid(
                    "A separate worktree is made for a project's own folder, not for a linked \
                     repository."
                        .into(),
                )
            })?;
        let name = format!("#{number} {}", title.trim());
        let thread = self.create_worktree_thread(&project.id, &name, None)?;
        let checked_out = self.workdir(&thread).and_then(|dir| {
            perihelion_git::checkout_pr(&dir, repo, number)?;
            Ok(())
        });
        if let Err(error) = checked_out {
            let _ = self.delete_thread(&thread.id, true);
            return Err(error);
        }
        self.auto_link(&thread.id, url, title);
        Ok(thread)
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
