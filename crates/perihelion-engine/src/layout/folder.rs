//! The layout of a project folder that holds several repositories: what T3 Code
//! calls laying a thread folder out. `PERIHELION_WORKTREE_PROJECT_PATH` is a
//! plain folder there, and each repository's worktree lies in it where the
//! repository lies in the project.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use perihelion_core::{Project, ThreadId};

use super::{Plan, beside, born, layout_root, left};
use crate::engine::{Engine, canonical};
use crate::error::{Error, Result};
use crate::folder_worktree::{direct, link_folder, mark_key, remove_empty_folder, set_boundary};
use crate::repos::LinkedRepo;

/// Where the repositories with a checkout in the chat's folder `main` are noted.
fn repos_key(main: &Path) -> String {
    format!("layout_repos.{}", mark_key(main))
}

/// Takes away what a failed `create` put beside the checkouts of a folder that
/// was empty before it ran. A folder with a repository in it stays.
pub(super) fn take_back(root: &Path, checkouts: &[(PathBuf, PathBuf)]) {
    // Also what stands where a checkout should, reached through no link.
    let places = checkouts.iter().map(|(_, dir)| dir).filter(|dir| {
        dir.symlink_metadata().is_ok()
            && (dir.parent())
                .and_then(|parent| parent.strip_prefix(root).ok())
                .is_some_and(|below| direct(root, below))
    });
    let mut made = beside(root, checkouts).unwrap_or_default();
    made.extend(places.cloned());
    for path in made {
        let folder = std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir());
        let gone = match folder {
            // Links in it are removed, not followed.
            true if perihelion_git::holds_repository(&path).is_ok_and(|holds| !holds) => {
                std::fs::remove_dir_all(&path)
            }
            true => continue,
            false => std::fs::remove_file(&path),
        };
        if let Err(error) = gone {
            log::warn!("kept {}: {error}", path.display());
        }
    }
    sweep(root, checkouts, &Default::default());
    let _ = std::fs::remove_dir(root);
}

/// Deletes `branch` where a failed `create` made it and no commit would go.
pub(super) fn delete_fresh(repos: &[&Path], branch: &str) {
    perihelion_git::cancellable(Arc::default(), || {
        for repo in repos {
            // Fails while a worktree that could not go holds it.
            let default = perihelion_git::Repo::discover(repo)
                .and_then(|git| git.default_branch())
                .unwrap_or_default();
            if perihelion_git::branch_is_safe(repo, branch, &default).unwrap_or(false)
                && let Err(error) = perihelion_git::delete_branch(repo, branch)
            {
                log::warn!("the branch {branch} of {} stays: {error}", repo.display());
            }
        }
    });
}

/// Takes out of a laid-out folder what holds nothing: what Finder puts there,
/// empty folders, and the links the command made that are as it left them.
fn sweep(root: &Path, checkouts: &[(PathBuf, PathBuf)], made: &left::Left) {
    for path in beside(root, checkouts).unwrap_or_default() {
        match left::state(&path) {
            Some(state @ left::Made::Link(_))
                if made.get(&left::name(root, &path)) == Some(&state) =>
            {
                let _ = std::fs::remove_file(&path);
            }
            Some(left::Made::Folder) if left::is_empty(&path) => {
                let _ = std::fs::remove_file(path.join(".DS_Store"));
                let _ = std::fs::remove_dir(&path);
            }
            _ if left::is_finders(&path) => {
                let _ = std::fs::remove_file(&path);
            }
            _ => {}
        }
    }
    // The folders that led to the checkouts, deepest first; each only when empty.
    let above: BTreeSet<&Path> = checkouts
        .iter()
        .flat_map(|(_, dir)| dir.ancestors().skip(1))
        .filter(|dir| *dir != root && dir.starts_with(root))
        .collect();
    for dir in above.into_iter().rev() {
        let _ = remove_empty_folder(dir);
    }
}

impl Engine {
    /// Whether `dir` is the project's folder in a chat folder that a layout
    /// fills, for a project of several repositories.
    pub(crate) fn is_laid_folder(&self, dir: &Path) -> bool {
        layout_root(dir).is_some() && self.folder_worktree_of(dir).is_some()
    }

    /// The places a checkout of the laid-out folder `main` may be.
    fn folder_places(&self, project: &Project, main: &Path) -> Result<Vec<(PathBuf, PathBuf)>> {
        let repos = self.linked_repos(&project.id)?;
        Ok(repos
            .iter()
            .map(|repo| {
                let at = self.repo_dir(&project.id, main, repo);
                (PathBuf::from(&repo.root_path), at)
            })
            .collect())
    }

    /// [`sweep`] for the chat's folder `main`.
    pub(crate) fn sweep_laid_folder(&self, main: &Path) {
        let Some(root) = layout_root(main) else {
            return;
        };
        let places = (self.folder_worktree_of(main))
            .and_then(|id| self.project_of(&id).ok())
            .and_then(|project| self.folder_places(&project, main).ok());
        let (Some(places), Ok(made)) = (places, self.layout_left(root)) else {
            return;
        };
        sweep(root, &places, &made);
        // Also a project folder no repository lies in.
        let _ = remove_empty_folder(main);
        // Only when empty.
        let _ = std::fs::remove_dir(root);
    }

    fn layout_repos(&self, main: &Path) -> Result<Option<Vec<String>>> {
        let text = self.store().get_setting(&repos_key(main))?;
        Ok(text.and_then(|text| serde_json::from_str(&text).ok()))
    }

    fn set_layout_repos(&self, main: &Path, repos: &[String]) -> Result<()> {
        let text = serde_json::to_string(repos).unwrap_or_default();
        Ok(self.store().set_setting(&repos_key(main), &text)?)
    }

    /// Notes a repository added to a laid-out folder, so that it comes back,
    /// or one dropped from the chat.
    pub(crate) fn note_layout_repo(&self, main: &Path, repo: &str, has: bool) -> Result<()> {
        let Some(mut repos) = self.layout_repos(main)? else {
            return Ok(());
        };
        repos.retain(|known| known != repo);
        if has {
            repos.push(repo.to_owned());
        }
        self.set_layout_repos(main, &repos)
    }

    /// Notes the links made below `opened`, a link until a repository's
    /// checkout had to go below it, as Perihelion's own.
    pub(crate) fn note_opened_link(
        &self,
        project: &Project,
        main: &Path,
        opened: &Path,
    ) -> Result<()> {
        match layout_root(main) {
            Some(root) => self.note_layout_links(root, opened, &self.folder_places(project, main)?),
            None => Ok(()),
        }
    }

    /// Whether a checkout the chat `id` had in the laid-out folder `main` is
    /// gone. Cheap enough for the UI thread.
    pub(crate) fn lost_layout_checkout(
        &self,
        project: &perihelion_core::ProjectId,
        id: &ThreadId,
        main: &Path,
    ) -> bool {
        if !self.is_laid_folder(main) {
            return false;
        }
        let (Ok(Some(had)), Ok(repos), Ok(left_out)) = (
            self.layout_repos(main),
            self.linked_repos(project),
            self.repos_left_out(id),
        ) else {
            return false;
        };
        repos.iter().any(|repo| {
            had.contains(&repo.root_path)
                && !left_out.contains(&repo.root_path)
                && Path::new(&repo.root_path).join(".git").exists()
                && self.repo_checkout(project, main, repo).is_none()
                // No restore brings back one without a commit.
                && born(Path::new(&repo.root_path))
        })
    }

    /// Has the project's `create` command make the worktrees of the folder of
    /// chat `id` at `dir`, on `branch`. Without `only` it gets the repositories
    /// the chat takes and has to make each; `only`, those of a restore, may
    /// come back in part. One it checks out without being asked is the chat's
    /// too, as in T3 Code. Blocking.
    pub(crate) fn lay_out_folder(
        &self,
        project: &Project,
        id: &ThreadId,
        (dir, branch): (&Path, &str),
        base: Option<&str>,
        only: Option<&[LinkedRepo]>,
    ) -> Result<PathBuf> {
        // Refused before anything is made.
        self.approved_layout(project)?;
        let (root, leaf) = layout_root(dir)
            .zip(dir.file_name())
            .ok_or_else(|| Error::Invalid(format!("{} has no layout folder", dir.display())))?;
        std::fs::create_dir_all(root)
            .map_err(|e| Error::io(format!("creating {}", root.display()), e))?;
        let dir = canonical(root).join(leaf);
        self.store()
            .set_setting(&mark_key(&dir), project.id.as_str())?;

        let mut left_out = self.repos_left_out(id)?;
        let mut repos = self.linked_repos(&project.id)?;
        repos.retain(|repo| born(Path::new(&repo.root_path)));
        let chosen: Vec<String> = repos
            .iter()
            .filter(|repo| match only {
                Some(only) => only.contains(repo),
                None => !left_out.contains(&repo.root_path),
            })
            .map(|repo| repo.root_path.clone())
            .collect();
        let plan = Plan {
            checkouts: repos
                .iter()
                .map(|repo| {
                    let at = self.repo_dir(&project.id, &dir, repo);
                    (PathBuf::from(&repo.root_path), at)
                })
                .collect(),
            required: repos
                .iter()
                .map(|repo| only.is_none() && chosen.contains(&repo.root_path))
                .collect(),
            repositories: chosen,
            folder: true,
        };
        if let Err(error) = self.run_create(project, &plan, (&dir, branch), base) {
            let _ = std::fs::remove_dir(root);
            if !dir.exists() {
                self.forget_folder_worktree(&dir);
            }
            return Err(error);
        }
        if let Err(error) = set_boundary(&dir) {
            log::warn!("couldn't close {} to Git: {error}", dir.display());
        }
        let has: Vec<String> = repos
            .iter()
            .filter(|repo| self.repo_checkout(&project.id, &dir, repo).is_some())
            .map(|repo| repo.root_path.clone())
            .collect();
        let before = left_out.len();
        left_out.retain(|repo| !has.contains(repo));
        if left_out.len() != before {
            self.save_left_out(id, &left_out)?;
        }
        // A restore writes the record itself, once everything is back.
        if only.is_none() {
            self.set_layout_repos(&dir, &has)?;
        }
        if let Err(error) = self.workdir_port(&dir) {
            log::warn!("reserving ports for {}: {error}", dir.display());
        }
        Ok(dir)
    }

    /// Makes what is missing of a laid-out folder again, as T3 Code does: the
    /// project's command first, and a plain checkout of whatever it does not
    /// bring back, also when it may no longer run.
    pub(crate) fn restore_laid_folder(
        &self,
        project: &Project,
        id: &ThreadId,
        (dir, branch): (&Path, &str),
    ) -> Result<()> {
        let left_out = self.repos_left_out(id)?;
        let mut had = self.layout_repos(dir)?;
        let mut repos = self.linked_repos(&project.id)?;
        // A found repository whose place a clone took is no longer the chat's,
        // as in T3 Code; one linked by hand blocks below.
        let cloned: Vec<String> = repos
            .iter()
            .filter(|repo| {
                let at = self.repo_dir(&project.id, dir, repo);
                repo.discovered && at.join(".git").is_dir()
            })
            .map(|repo| repo.root_path.clone())
            .collect();
        if let Some(had) = &mut had {
            had.retain(|repo| !cloned.contains(repo));
        }
        repos.retain(|repo| {
            !left_out.contains(&repo.root_path)
                && !cloned.contains(&repo.root_path)
                && had.as_ref().is_none_or(|had| had.contains(&repo.root_path))
                && born(Path::new(&repo.root_path))
        });
        if !self.forget_missing(&project.id, dir, &repos, branch)? && !repos.is_empty() {
            return Err(Error::Invalid(format!(
                "Perihelion can't make this chat's worktree again: the branch {branch} is gone."
            )));
        }
        self.store()
            .set_setting(&mark_key(dir), project.id.as_str())?;
        crate::threads::checkout_starts();
        match self.approved_layout(project) {
            Ok(Some(_)) => {
                let place = (dir, branch);
                if let Err(error) =
                    self.lay_out_folder(project, id, place, None, Some(repos.as_slice()))
                {
                    log::warn!("restoring the layout of {}: {error}", dir.display());
                }
            }
            Ok(None) | Err(Error::LayoutNotAllowed) => {}
            Err(error) => return Err(error),
        }
        let failed = |error| Error::io(format!("creating {}", dir.display()), error);
        let gone = std::fs::symlink_metadata(dir).is_err();
        std::fs::create_dir_all(dir).map_err(failed)?;
        if dir.is_symlink() {
            return Err(Error::Invalid(format!("{} is a link.", dir.display())));
        }
        self.store()
            .set_setting(&mark_key(dir), project.id.as_str())?;
        set_boundary(dir).map_err(failed)?;
        if gone {
            let root = canonical(Path::new(&project.root_path));
            let inside: Vec<PathBuf> = self
                .linked_repos(&project.id)?
                .iter()
                .filter_map(|repo| Some(root.join(self.inside_project(project, repo)?)))
                .collect();
            let linked = link_folder(&root, dir, &inside).map_err(failed);
            // Also those a failure halfway left.
            if let Some(chat_folder) = layout_root(dir) {
                let places = self.folder_places(project, dir)?;
                self.note_layout_links(chat_folder, dir, &places)?;
            }
            linked?;
        }
        let mut missing = Vec::new();
        for repo in &repos {
            if self.repo_checkout(&project.id, dir, repo).is_some() {
                continue;
            }
            let at = self.repo_dir(&project.id, dir, repo);
            if at.join(".git").symlink_metadata().is_err() {
                missing.push(repo.clone());
            } else if !(repo.discovered && at.join(".git").is_dir()) {
                // Resuming there would work on what is not the chat's.
                return Err(Error::Invalid(format!(
                    "Perihelion can't make this chat's worktree again: {} is in the way. Move it \
                     away, then send again.",
                    at.display()
                )));
            }
        }
        let place = (project, missing.as_slice());
        let failed = self.create_linked_worktrees(place, id, dir, branch, &Default::default());
        if !failed.is_empty() {
            return Err(Error::Invalid(failed.join(" ")));
        }
        // Never fewer than before; the command may have taken more.
        let mut has = had.unwrap_or_default();
        let left_out = self.repos_left_out(id)?;
        for repo in self.linked_repos(&project.id)? {
            if !left_out.contains(&repo.root_path)
                && !has.contains(&repo.root_path)
                && self.repo_checkout(&project.id, dir, &repo).is_some()
            {
                has.push(repo.root_path);
            }
        }
        crate::threads::checkout_ends();
        self.set_layout_repos(dir, &has)
    }
}

#[cfg(test)]
mod tests;
