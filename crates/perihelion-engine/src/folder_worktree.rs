//! A new worktree for a project folder that is no repository itself, as in T3 Code: the chat
//! gets a folder laid out like the project's, with a worktree of each repository in it on the
//! chat's branch. Everything else is linked to the original, so nothing is copied.
//!
//! A project whose `perihelion.json` declares `worktreeLayout` makes that folder with its own
//! commands instead, and nothing is linked into it: see [`crate::layout`].
//!
//! Removing that folder removes the worktrees through Git, unlinks the links and drops the
//! folders they leave empty. A link's target is never touched, and a file that exists only in
//! the folder keeps all of it.

use std::path::{Component, Path, PathBuf};

use perihelion_core::{Project, ProjectId, ThreadId};

use crate::engine::{Engine, canonical};
use crate::error::{Error, Result};
use crate::repos::{LinkedRepo, linked_worktree_dir};
pub(crate) use perihelion_git::untracking_parent;

/// Where the work of a repository's new worktree starts.
#[derive(Clone, Debug, Default)]
pub(crate) struct RepoStart {
    /// The chat's base branch, which a repository starts from when it has it.
    pub(crate) branch: Option<String>,
    /// Start at the latest commit of the branch on `origin`.
    pub(crate) from_origin: bool,
}

/// Folders of a chat's folder that are looked at when it goes.
const MAX_ENTRIES: usize = 100_000;

/// A `.git` that leads nowhere, at the root of a chat's folder. Git stops there, so no command
/// run in the folder, ours or the agent's, acts on a repository above it.
const BOUNDARY: &str = "gitdir: .perihelion-not-a-repository\n";

pub(crate) fn is_boundary(path: &Path) -> bool {
    path.ends_with(".git")
        && !path.is_symlink()
        && std::fs::read(path).is_ok_and(|text| text == BOUNDARY.as_bytes())
}

/// Whether `dir` is the folder of a chat that has worktrees of several repositories in it.
pub fn is_folder_worktree_root(dir: &Path) -> bool {
    is_boundary(&dir.join(".git"))
}

/// Whether `dir` holds nothing but, at most, the boundary.
pub(crate) fn is_empty_folder(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .is_ok_and(|mut all| all.all(|entry| entry.is_ok_and(|entry| is_boundary(&entry.path()))))
}

/// Removes such a folder, the boundary with it. Anything else in it stays, and so does it.
pub(crate) fn remove_empty_folder(dir: &Path) -> std::io::Result<()> {
    if is_empty_folder(dir) && is_folder_worktree_root(dir) {
        std::fs::remove_file(dir.join(".git"))?;
    }
    std::fs::remove_dir(dir)
}

/// Writes the boundary; a `.git` that is there stays.
pub(crate) fn set_boundary(dir: &Path) -> std::io::Result<()> {
    use std::io::Write;
    match std::fs::File::create_new(dir.join(".git")) {
        Ok(mut file) => file.write_all(BOUNDARY.as_bytes()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

pub(crate) fn mark_key(dir: &Path) -> String {
    // Through the parent: a folder that is gone has no path of its own.
    let real = match (dir.parent(), dir.file_name()) {
        (Some(parent), Some(name)) => canonical(parent).join(name),
        _ => dir.to_path_buf(),
    };
    format!("folder_worktree.{}", real.display())
}

/// Whether `dir` is a `.git` of its own or in one of the folders above it.
fn in_git(dir: &Path) -> bool {
    dir.ancestors().any(|dir| {
        let found = dir.join(".git").symlink_metadata();
        !found.is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    })
}

/// Whether the project folder is no repository and no committed part of one, so that a
/// worktree of it is one of each repository in it.
pub(crate) fn is_plain_folder(root: &Path) -> bool {
    if !root.is_dir() || root.join(".git").symlink_metadata().is_ok() {
        return false;
    }
    match perihelion_git::Repo::discover(root) {
        Ok(_) => untracking_parent(root).is_some(),
        // Git not being there says nothing about a folder inside a repository.
        Err(perihelion_git::Error::NotARepository(_)) => true,
        Err(_) => !in_git(root),
    }
}

/// Unlinks a symbolic link, never what it leads to.
fn unlink(link: &Path) -> std::io::Result<()> {
    // Windows removes a link to a folder as a folder; elsewhere that fails for a link.
    std::fs::remove_file(link).or_else(|error| std::fs::remove_dir(link).map_err(|_| error))
}

fn link(original: &Path, link: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(original, link)
    }
    #[cfg(windows)]
    {
        if original.is_dir() {
            std::os::windows::fs::symlink_dir(original, link)
        } else {
            std::os::windows::fs::symlink_file(original, link)
        }
    }
}

/// Makes `target` stand in for `source`: every entry links to the original, except the
/// folders that lead to one of `repositories`, which are real so that a worktree can sit in
/// them. A repository itself gets no link: that would be the original.
pub(crate) fn link_folder(
    source: &Path,
    target: &Path,
    repositories: &[PathBuf],
) -> std::io::Result<()> {
    std::fs::create_dir_all(target)?;
    let real_target = target.canonicalize()?;
    for entry in std::fs::read_dir(source)? {
        let name = entry?.file_name();
        let from = source.join(&name);
        let to = target.join(&name);
        if name == ".git" || repositories.contains(&from) || to.symlink_metadata().is_ok() {
            continue;
        }
        if repositories.iter().any(|repo| repo.starts_with(&from)) {
            link_folder(&from, &to, repositories)?;
        // A link to a folder that holds this one would lead into itself.
        } else if !real_target.starts_with(canonical(&from)) || !from.is_dir() {
            link(&from, &to)?;
        }
    }
    Ok(())
}

/// Takes the links out of a chat's folder and drops the folders they leave empty. Files and
/// checkouts stay.
fn clear_links(dir: &Path, budget: &mut usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        let path = entry.path();
        // The entry's own type: a link is never followed.
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_symlink() {
            if let Err(error) = unlink(&path) {
                log::warn!("couldn't unlink {}: {error}", path.display());
            }
        } else if kind.is_dir() && path.join(".git").symlink_metadata().is_err() {
            clear_links(&path, budget);
        } else if entry.file_name() == ".DS_Store" {
            let _ = std::fs::remove_file(&path);
        }
    }
    // Only when empty; the boundary goes last, and only with the folder.
    let _ = remove_empty_folder(dir);
}

/// The checkouts in a chat's folder, or why it must stay: what is in it that is neither a
/// link nor a folder nor a checkout exists only there. Links are not followed. With `laid`,
/// what else is there is passed over: it stays, and so does its folder.
pub(crate) fn checkouts_in(
    dir: &Path,
    found: &mut Vec<PathBuf>,
    budget: &mut usize,
    laid: bool,
) -> Result<()> {
    let read = |error| Error::io(format!("reading {}", dir.display()), error);
    for entry in std::fs::read_dir(dir).map_err(read)? {
        let entry = entry.map_err(read)?;
        *budget = budget
            .checked_sub(1)
            .ok_or_else(|| Error::Invalid(format!("{} holds too much to check", dir.display())))?;
        let path = entry.path();
        let kind = entry.file_type().map_err(read)?;
        if kind.is_symlink() || entry.file_name() == ".DS_Store" || is_boundary(&path) {
            continue;
        }
        let git = path.join(".git").symlink_metadata();
        match git {
            Ok(git) if kind.is_dir() && git.is_file() => found.push(path),
            Err(_) if kind.is_dir() => checkouts_in(&path, found, budget, laid)?,
            _ if laid => {}
            _ => {
                return Err(Error::Invalid(format!(
                    "{} exists only in this chat's folder, so the folder stays.",
                    path.display()
                )));
            }
        }
    }
    Ok(())
}

/// Whether no part of `relative` below `main` is a link.
pub(crate) fn direct(main: &Path, relative: &Path) -> bool {
    let mut at = main.to_path_buf();
    relative.components().all(|part| {
        at.push(part);
        !at.is_symlink()
    })
}

impl Engine {
    /// Whether `dir` is a chat's folder made for a project of several repositories.
    pub(crate) fn folder_worktree_of(&self, dir: &Path) -> Option<ProjectId> {
        let found = self.store().get_setting(&mark_key(dir)).ok().flatten()?;
        Some(ProjectId::from(found))
    }

    /// Whether `dir` is such a folder, which is never a repository itself. Puts the boundary
    /// back should something have taken it.
    pub(crate) fn is_folder_worktree(&self, dir: &Path) -> bool {
        let is = self.folder_worktree_of(dir).is_some() && dir.is_dir();
        // Never through a link: it may lead to the project itself.
        if is
            && !dir.is_symlink()
            && let Err(error) = set_boundary(dir)
        {
            log::warn!("couldn't close {} to Git: {error}", dir.display());
        }
        is
    }

    pub(crate) fn forget_folder_worktree(&self, dir: &Path) {
        if let Err(error) = self.store().delete_setting(&mark_key(dir)) {
            log::warn!("couldn't forget the folder {}: {error}", dir.display());
        }
    }

    /// The place of `repo` inside the project folder, when it is in it.
    pub(crate) fn inside_project(&self, project: &Project, repo: &LinkedRepo) -> Option<PathBuf> {
        let root = canonical(Path::new(&project.root_path));
        let relative = canonical(Path::new(&repo.root_path))
            .strip_prefix(root)
            .ok()?
            .to_path_buf();
        relative
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
            .then_some(relative)
            .filter(|relative| !relative.as_os_str().is_empty())
    }

    /// Where the chat whose worktree is `main` has `repo`: at the same place inside a folder
    /// of several repositories, else beside `main`.
    pub(crate) fn repo_dir(
        &self,
        project_id: &ProjectId,
        main: &Path,
        repo: &LinkedRepo,
    ) -> PathBuf {
        self.folder_worktree_of(main)
            .and_then(|_| self.project_of(project_id).ok())
            .and_then(|project| self.inside_project(&project, repo))
            .map_or_else(
                || linked_worktree_dir(main, &repo.name),
                |relative| main.join(relative),
            )
    }

    /// [`Engine::repo_dir`] when a worktree of the chat's own is there: a link to the
    /// original is none.
    pub(crate) fn repo_checkout(
        &self,
        project_id: &ProjectId,
        main: &Path,
        repo: &LinkedRepo,
    ) -> Option<PathBuf> {
        let dir = self.repo_dir(project_id, main, repo);
        match dir.strip_prefix(main) {
            Ok(relative) => (direct(main, relative) && dir.join(".git").is_file()).then_some(dir),
            Err(_) => dir.is_dir().then_some(dir),
        }
    }

    /// Whether `dir` is a checkout inside a chat's folder of several repositories.
    pub(crate) fn inside_folder_worktree(&self, dir: &Path) -> bool {
        // Discovery goes two levels deep; a repository linked by hand may be deeper.
        dir.ancestors()
            .skip(1)
            .take(4)
            .any(|above| self.folder_worktree_of(above).is_some())
    }

    /// Whether the folder has a repository a worktree can be made of.
    pub(crate) fn has_repo_to_branch(&self, project: &Project) -> Result<bool> {
        Ok(self.linked_repos(&project.id)?.iter().any(|repo| {
            perihelion_git::Repo::discover(&repo.root_path)
                .and_then(|git| git.head_commit())
                .is_ok_and(|head| head.is_some())
        }))
    }

    /// Makes the folder of chat `id` at `dir`: links for everything, then a worktree of each
    /// repository of `repos` it takes, on `branch`. A failure takes back what was made.
    pub(crate) fn build_folder_worktree(
        &self,
        (project, repos): (&Project, &[LinkedRepo]),
        id: &ThreadId,
        (dir, branch): (&Path, &str),
        start: &RepoStart,
    ) -> Result<PathBuf> {
        self.leave_out_many_repos(project, id)?;
        // With a layout, the project's command makes every checkout.
        if crate::layout::layout_root(dir).is_some() && self.project_layout(project).is_some() {
            crate::threads::checkout_starts();
            let base = start.branch.as_deref();
            let made = self.lay_out_folder(project, id, (dir, branch), base, None)?;
            crate::threads::checkout_ends();
            return Ok(made);
        }
        let left_out = self.repos_left_out(id)?;
        if repos.iter().all(|repo| left_out.contains(&repo.root_path)) {
            return Err(Error::Invalid(
                "No repository is chosen for this worktree. Choose one under the composer.".into(),
            ));
        }
        let root = canonical(Path::new(&project.root_path));
        let inside: Vec<PathBuf> = repos
            .iter()
            .filter_map(|repo| Some(root.join(self.inside_project(project, repo)?)))
            .collect();
        // The branches this attempt makes: only those go should it fail.
        let fresh: Vec<&Path> = repos
            .iter()
            .map(|repo| Path::new(&repo.root_path))
            .filter(|root| perihelion_git::branch_exists(root, branch).is_ok_and(|there| !there))
            .collect();
        let made = |error| Error::io(format!("creating {}", dir.display()), error);
        crate::threads::checkout_starts();
        std::fs::create_dir_all(dir).map_err(made)?;
        let dir = canonical(dir);
        self.store()
            .set_setting(&mark_key(&dir), project.id.as_str())?;
        let built = set_boundary(&dir)
            .and_then(|()| link_folder(&root, &dir, &inside))
            .map_err(made)
            .and_then(|()| {
                match self.create_linked_worktrees((project, repos), id, &dir, branch, start) {
                    failed if failed.is_empty() => Ok(()),
                    failed => Err(Error::Invalid(failed.join(" "))),
                }
            });
        if let Err(error) = built {
            self.remove_linked_worktrees(&project.id, &dir);
            for root in fresh {
                // Fails while a worktree that could not go holds it.
                if perihelion_git::branch_exists(root, branch).unwrap_or(false)
                    && let Err(error) = perihelion_git::delete_branch(root, branch)
                {
                    log::warn!("the branch {branch} of {} stays: {error}", root.display());
                }
            }
            clear_links(&dir, &mut MAX_ENTRIES.clone());
            if !dir.exists() {
                self.forget_folder_worktree(&dir);
            }
            return Err(error);
        }
        if let Err(error) = self.workdir_port(&dir) {
            log::warn!("reserving ports for {}: {error}", dir.display());
        }
        crate::threads::checkout_ends();
        Ok(dir)
    }

    /// Drops git's note of each of `repos` that a worktree is there when its
    /// folder is not: one on `branch`, or one where the chat's folder `main` has
    /// the repository, whatever it was switched to. Returns whether any of them
    /// has the branch.
    pub(crate) fn forget_missing(
        &self,
        project_id: &ProjectId,
        main: &Path,
        repos: &[LinkedRepo],
        branch: &str,
    ) -> Result<bool> {
        let mut there = false;
        for repo in repos {
            let Ok(git) = perihelion_git::Repo::discover(&repo.root_path) else {
                continue;
            };
            there |= perihelion_git::branch_exists(git.root(), branch)?;
            let place = self.repo_dir(project_id, main, repo);
            for worktree in git.list_worktrees()? {
                let here = !worktree.locked && worktree.path == place;
                let on_it = worktree.branch.as_deref() == Some(branch);
                // Still on git's list although the folder is gone.
                if (here || on_it) && !worktree.path.exists() {
                    // Commits made on no branch would have nothing left to hold them.
                    if worktree.branch.is_none()
                        && perihelion_git::branch_holding(git.root(), &worktree.head)?.is_none()
                    {
                        perihelion_git::keep_branch(git.root(), branch, &worktree.head)?;
                    }
                    git.remove_worktree(&worktree.path, false)?;
                }
            }
        }
        Ok(there)
    }

    /// Makes a chat's folder again after it went, on the branches its repositories still have.
    pub(crate) fn restore_folder_worktree(
        &self,
        project: &Project,
        id: &ThreadId,
        (dir, branch): (&Path, &str),
    ) -> Result<()> {
        // Also a folder that is there and lost a checkout, whatever the file says now.
        let laid = crate::layout::layout_root(dir).is_some()
            && (dir.exists() || self.project_layout(project).is_some());
        if laid {
            return self.restore_laid_folder(project, id, (dir, branch));
        }
        let mut repos = self.linked_repos(&project.id)?;
        if !self.forget_missing(&project.id, dir, &repos, branch)? {
            return Err(Error::Invalid(format!(
                "Perihelion can't make this chat's worktree again: the branch {branch} is gone."
            )));
        }
        // A repository outside the project folder has its worktree beside, maybe still there.
        repos.retain(|repo| {
            self.inside_project(project, repo).is_some()
                || !linked_worktree_dir(dir, &repo.name).exists()
        });
        self.build_folder_worktree((project, &repos), id, (dir, branch), &RepoStart::default())?;
        Ok(())
    }

    /// Removes the chat's folder `main`: its worktrees through Git, its links, and the
    /// folders they leave empty. Nothing goes when something in it exists only there.
    pub(crate) fn remove_folder_worktree(&self, project_id: &ProjectId, main: &Path) -> Result<()> {
        if main.is_symlink() {
            return Err(Error::Invalid(format!(
                "{} is a link, not the folder Perihelion made.",
                main.display()
            )));
        }
        let laid = self.is_laid_folder(main);
        let mut found = Vec::new();
        checkouts_in(main, &mut found, &mut MAX_ENTRIES.clone(), laid)?;
        let project = self.project_of(project_id)?;
        let repos = self.linked_repos(&project.id)?;
        let mut going = Vec::new();
        for dir in found {
            let of = crate::layout::common_dir(&dir);
            let repo = repos
                .iter()
                .find(|repo| {
                    of.is_some() && crate::layout::common_dir(Path::new(&repo.root_path)) == of
                })
                .ok_or_else(|| {
                    Error::Invalid(format!(
                        "{} is a checkout of a repository this project does not list, so the \
                         folder stays.",
                        dir.display()
                    ))
                })?;
            // Unknown counts as work: never remove what cannot be looked at.
            if !perihelion_git::is_removable(&dir).is_ok_and(|yes| yes) {
                return Err(Error::Invalid(format!(
                    "{} is locked or holds work that exists only there.",
                    dir.display()
                )));
            }
            going.push((perihelion_git::Repo::discover(&repo.root_path)?, dir));
        }
        for (repo, dir) in going {
            self.remove_worktree_at(&repo, &dir, false)?;
        }
        match laid {
            // What is in it is the command's and the chat's: only what holds nothing goes.
            true => self.sweep_laid_folder(main),
            false => clear_links(main, &mut MAX_ENTRIES.clone()),
        }
        if !main.exists() {
            self.forget_folder_worktree(main);
        }
        Ok(())
    }

    /// Takes the links out of a folder an attempt left half made.
    pub(crate) fn clear_folder_worktree(&self, main: &Path) {
        if self.folder_worktree_of(main).is_none() {
            return;
        }
        match self.is_laid_folder(main) {
            true => self.sweep_laid_folder(main),
            false => clear_links(main, &mut MAX_ENTRIES.clone()),
        }
        if !main.exists() {
            self.forget_folder_worktree(main);
        }
    }

    /// Makes room for a worktree at `relative` inside the chat's folder `main`: a link on
    /// the way becomes a real folder linking its other entries. Returns the link taken away,
    /// to put back should no worktree come.
    ///
    /// # Errors
    /// When something that Perihelion did not link is in the way.
    pub(crate) fn open_linked_path(
        &self,
        project: &Project,
        main: &Path,
        relative: &Path,
    ) -> Result<Option<(PathBuf, PathBuf)>> {
        let mut source = canonical(Path::new(&project.root_path));
        let destination = source.join(relative);
        let mut target = main.to_path_buf();
        let mut taken = None;
        let parts: Vec<_> = relative.components().collect();
        for (index, part) in parts.iter().enumerate() {
            source.push(part);
            target.push(part);
            let last = index + 1 == parts.len();
            let Ok(to) = std::fs::read_link(&target) else {
                continue;
            };
            if to != source {
                return Err(Error::Invalid(format!(
                    "{} is a link Perihelion did not make, so no worktree can go there.",
                    target.display()
                )));
            }
            let failed = |error| Error::io(format!("preparing {}", target.display()), error);
            unlink(&target).map_err(failed)?;
            taken = taken.or_else(|| Some((source.clone(), target.clone())));
            if !last {
                link_folder(&source, &target, std::slice::from_ref(&destination))
                    .map_err(failed)?;
            }
        }
        Ok(taken)
    }

    /// Puts back a link [`Engine::open_linked_path`] took.
    pub(crate) fn relink(&self, (source, target): (PathBuf, PathBuf)) {
        // Git may or may not have left an empty folder where the link was.
        let _ = std::fs::remove_dir(&target);
        if target.symlink_metadata().is_err()
            && let Err(error) = link(&source, &target)
        {
            log::warn!("couldn't link {} again: {error}", target.display());
        }
    }
}

#[cfg(test)]
mod tests;
