//! Rewinding a thread to before one of the user's messages.

use std::path::{Path, PathBuf};

use perihelion_core::{Item, ItemId, ItemKind, RunStatus, Thread, ThreadId, ThreadStatus, now_ms};
use perihelion_git::Checkpoint;

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::repos::{
    ThreadRepo, declared_submodules, is_own_worktree, repo_root, submodule_name, unlinked_worktrees,
};

/// The result of [`Engine::rewind_thread`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rewind {
    /// The text of the message rewound to, as it was sent, ready to edit.
    pub text: String,
    /// The messages steered into that turn, oldest first.
    pub steered: Vec<String>,
    /// Whether the app or an agent wrote one of these messages.
    pub by_app: bool,
    /// Runs taken out of the thread, the message's own run included.
    pub runs_removed: usize,
    /// Whether the work tree went back to how it was before the message.
    pub files_restored: bool,
    /// Repositories of a multi-repo chat that had no snapshot to go back to, or
    /// that the chat has no worktree of, so they keep their changes. Submodules
    /// that had none and differ from what was pinned then, too.
    pub left_alone: Vec<String>,
    /// Submodules whose folder was removed since, so nothing was put back into it.
    pub gone: Vec<String>,
    /// Repositories whose restore failed, with why: they may be partly back.
    pub failed: Vec<(String, String)>,
}

/// The label of the checkpoint taken before run `ordinal` of `thread_id`.
pub(crate) fn run_checkpoint_label(thread_id: &ThreadId, ordinal: u32) -> String {
    format!("run-{ordinal} {thread_id}")
}

/// Whether `label` is one of `thread_id`'s run checkpoints.
pub(crate) fn is_thread_checkpoint(label: &str, thread_id: &ThreadId) -> bool {
    label.starts_with("run-") && label.ends_with(&format!(" {thread_id}"))
}

/// Run checkpoints kept per chat; a rewind further back restores no files.
pub(crate) const CHECKPOINTS_PER_THREAD: usize = 50;
/// Checkpoints kept per repository across all chats, as a bound on growth.
pub(crate) const CHECKPOINTS_PER_REPO: usize = 1000;

/// Snapshots `dir` before run `ordinal` of `thread_id`.
fn checkpoint(dir: &Path, thread_id: &ThreadId, ordinal: u32) -> Option<String> {
    // A folder its repository doesn't track would snapshot the whole of that repository.
    if perihelion_git::untracking_parent(dir).is_some() {
        return None;
    }
    let label = run_checkpoint_label(thread_id, ordinal);
    if let Err(error) = perihelion_git::create_checkpoint(dir, &label) {
        return Some(format!("could not create checkpoint {label}: {error}"));
    }
    // Checkpoint refs are shared by every worktree of the repository, so
    // prune only this chat's own ones.
    let _ = perihelion_git::prune_checkpoints_where(dir, CHECKPOINTS_PER_THREAD, |c| {
        is_thread_checkpoint(&c.label, thread_id)
    });
    let _ = perihelion_git::prune_old_checkpoints(dir, CHECKPOINTS_PER_REPO);
    None
}

/// [`checkpoint`] for a submodule, which must be a repository of its own: one
/// whose `.git` is broken would snapshot the repository around it.
fn checkpoint_module(module: &ThreadRepo, thread: &Thread, ordinal: u32) -> Option<String> {
    let failed = if perihelion_git::is_checkout_root(&module.path) {
        checkpoint(&module.path, &thread.id, ordinal)?
    } else {
        let label = run_checkpoint_label(&thread.id, ordinal);
        format!("could not create checkpoint {label}: not a git repository")
    };
    Some(format!("{}: {failed}", module.name))
}

/// The newest snapshot `label` taken in `dir`. One that names no folder counts
/// only with `unmoved`.
pub(crate) fn find_checkpoint(
    dir: &Path,
    label: &str,
    unmoved: bool,
) -> Result<Option<Checkpoint>> {
    Ok(perihelion_git::list_checkpoints(dir)
        .map_err(|error| Error::Invalid(format!("could not read checkpoints: {error}")))?
        .into_iter()
        // One taken in another folder would overwrite this one with it.
        .filter(|c| c.label == label && c.taken_in(dir).unwrap_or(unmoved))
        .max_by_key(|c| c.created_at_ms))
}

/// What [`restore`] did.
struct Restored {
    /// The snapshot that was put back.
    id: String,
    /// The submodules it pins and the folder no longer has.
    gone: Vec<PathBuf>,
}

/// Puts `dir` back to its snapshot `label`; `None` when it has none.
fn restore(dir: &Path, label: &str, unmoved: bool) -> Result<Option<Restored>> {
    let Some(found) = find_checkpoint(dir, label, unmoved)? else {
        return Ok(None);
    };
    let gone = perihelion_git::restore_checkpoint(dir, &found.id).map_err(|error| {
        Error::Invalid(format!(
            "could not restore the files, and some may already be back: {error}"
        ))
    })?;
    Ok(Some(Restored { id: found.id, gone }))
}

impl Engine {
    /// Snapshots the chat's folder, every other repository it works in and the
    /// submodules of them, before run `ordinal`. Returns what could not be
    /// snapshotted.
    pub(crate) fn checkpoint_turn(
        &self,
        thread: &Thread,
        workdir: &Path,
        ordinal: u32,
    ) -> Vec<String> {
        let repos = self.thread_repos(thread).unwrap_or_else(|error| {
            log::warn!("couldn't read the chat's repositories: {error}");
            Vec::new()
        });
        let own = self.is_repo(thread).then_some((None, workdir));
        // In the order of a rewind, so that the limit on submodules leaves out the same ones.
        let dirs: Vec<_> = own
            .into_iter()
            .chain((repos.iter()).map(|repo| (Some(repo.name.as_str()), repo.path.as_path())))
            .collect();
        let modules = declared_submodules(&dirs);
        // At once: a project can hold many repositories.
        std::thread::scope(|scope| {
            let all: Vec<_> =
                (dirs.iter())
                    .map(|(_, dir)| scope.spawn(move || checkpoint(dir, &thread.id, ordinal)))
                    .chain(modules.iter().map(|found| {
                        scope.spawn(move || checkpoint_module(found, thread, ordinal))
                    }))
                    .collect();
            all.into_iter()
                .filter_map(|one| one.join().unwrap_or_default())
                .collect()
        })
    }

    /// Drops the chat's snapshots in its other repositories and in the
    /// submodules of all of them.
    pub(crate) fn forget_repo_checkpoints(&self, thread: &Thread) {
        let repos = self.thread_repos(thread).unwrap_or_default();
        let own = self.workdir(thread).ok().filter(|_| self.is_repo(thread));
        // In the order of `checkpoint_turn`, for the limit on submodules.
        let dirs: Vec<_> = (own.as_deref().into_iter())
            .chain(repos.iter().map(|repo| repo.path.as_path()))
            .map(|dir| (None, dir))
            .collect();
        let modules = declared_submodules(&dirs);
        // One that is broken would have Git prune the repository around it.
        let modules = (modules.iter())
            .map(|module| module.path.as_path())
            .filter(|dir| perihelion_git::is_checkout_root(dir));
        for dir in repos.iter().map(|repo| repo.path.as_path()).chain(modules) {
            let _ = perihelion_git::prune_checkpoints_where(dir, 0, |c| {
                is_thread_checkpoint(&c.label, &thread.id)
            });
        }
    }

    /// Takes the thread back to just before the user's message `item_id`:
    /// that message's run and every later run are marked rolled back, so they
    /// leave the transcript and no agent is told about them again. Every
    /// provider session of the thread forgets its native session, so the next
    /// turn starts a fresh one and hands over what is left.
    ///
    /// With `restore_files` the work tree also goes back to the checkpoint
    /// taken before that message, and so does every other repository the chat
    /// has a worktree of its own in; [`Rewind::left_alone`] names those that
    /// stay as they are and [`Rewind::failed`] those where it went wrong.
    ///
    /// Fails when the thread is busy or the item is not one of its user
    /// messages, and with `restore_files` when
    /// [`Engine::file_rewind_blocker`] names a reason. Nothing changes then.
    pub fn rewind_thread(
        &self,
        thread_id: &ThreadId,
        item_id: &ItemId,
        restore_files: bool,
    ) -> Result<Rewind> {
        self.refuse_subagent(thread_id)?;
        let _use = self.use_thread_folder(thread_id)?;
        let store = &self.inner.store;
        let thread = self.thread_of(thread_id)?;
        if matches!(
            thread.status,
            ThreadStatus::Running | ThreadStatus::NeedsApproval
        ) {
            return Err(Error::Invalid(format!(
                "thread {} is busy; stop the agent before rewinding",
                thread.id
            )));
        }
        let item = store
            .get_item(item_id)?
            .filter(|item| item.thread_id == thread.id && item.kind == ItemKind::UserMessage)
            .ok_or_else(|| Error::not_found("message", item_id))?;
        if crate::joined_turn(&item) {
            return Err(Error::Invalid(
                "rewind to the message that started this turn".to_owned(),
            ));
        }
        if item.run_id.is_none() || item.run_status == Some(RunStatus::RolledBack) {
            return Err(Error::Invalid(
                "only a message sent in this thread can be rewound to".to_owned(),
            ));
        }
        let ordinal = item.run_ordinal;
        let steered: Vec<Item> = (store.list_items(&thread.id)?.into_iter())
            .filter(|other| other.run_id == item.run_id && crate::joined_turn(other))
            .collect();
        let by_app = std::iter::once(&item).chain(&steered).any(crate::by_app);

        // Files first: when the restore fails, nothing else has changed.
        let mut files_restored = false;
        let mut left_alone = Vec::new();
        let mut failed = Vec::new();
        let mut removed = Vec::new();
        if restore_files {
            // Asked again: the folder may have changed since the dialog opened.
            if let Some(why) = self.file_rewind_blocker(thread_id, item_id)? {
                return Err(Error::Invalid(why.to_owned()));
            }
            let label = run_checkpoint_label(&thread.id, ordinal);
            let unmoved = self.keeps_its_folder(&thread)?;
            let workdir = self.workdir(&thread)?;
            let repos = self.thread_repos(&thread)?;
            left_alone.extend(unlinked_worktrees(&thread, &repos));
            let mine: Vec<_> = std::iter::once((None, workdir.as_path()))
                .chain(
                    (repos.iter())
                        .filter(|repo| is_own_worktree(&thread, repo))
                        .map(|repo| (Some(repo.name.as_str()), repo.path.as_path())),
                )
                .collect();
            // Listed before and after: a restore brings back the `.gitmodules` of then.
            let mut modules = declared_submodules(&mine);
            // What each folder held then: its snapshot, and the submodules it may have lost.
            let mut then: Vec<(PathBuf, String)> = Vec::new();
            let mut gone: Vec<(String, PathBuf)> = Vec::new();
            let mut lost = |of: Option<&str>, root: &Path, paths: Vec<PathBuf>| {
                gone.extend((paths.into_iter()).map(|path| (submodule_name(of, root, &path), path)))
            };
            let own = restore(&workdir, &label, unmoved)?;
            files_restored = own.is_some();
            if let Some(own) = own
                && let Some(root) = repo_root(&workdir)
            {
                lost(None, &root, own.gone);
                then.push((root, own.id));
            }
            // One that fails is named with why; the rest go on.
            for repo in &repos {
                // A checkout that is not the chat's own holds the user's work.
                if !is_own_worktree(&thread, repo) {
                    left_alone.push(repo.name.clone());
                    continue;
                }
                let done = self
                    .use_folder(&repo.path)
                    .and_then(|_use| restore(&repo.path, &label, false));
                match done {
                    Ok(Some(done)) => {
                        files_restored = true;
                        if let Some(root) = repo_root(&repo.path) {
                            lost(Some(&repo.name), &root, done.gone);
                            then.push((root, done.id));
                        }
                    }
                    Ok(None) => left_alone.push(repo.name.clone()),
                    Err(error) => {
                        log::warn!("couldn't rewind {}: {error}", repo.name);
                        failed.push((repo.name.clone(), error.to_string()));
                    }
                }
            }
            for found in declared_submodules(&mine) {
                if modules.iter().all(|module| module.path != found.path) {
                    modules.push(found);
                }
            }
            // A submodule before the ones inside it.
            modules.sort_by(|a, b| a.path.cmp(&b.path));
            for module in modules {
                if module.path.join(".git").symlink_metadata().is_err() {
                    continue;
                }
                let done = self.use_folder(&module.path).and_then(|_use| {
                    // A broken one would have Git restore the repository around it.
                    if !perihelion_git::is_checkout_root(&module.path) {
                        return Err(Error::Invalid("not a git repository".to_owned()));
                    }
                    restore(&module.path, &label, false)
                });
                match done {
                    Ok(Some(done)) => {
                        files_restored = true;
                        lost(Some(&module.name), &module.path, done.gone);
                        then.push((module.path, done.id));
                    }
                    // Quiet only when it is certainly as it was then.
                    Ok(None) => {
                        let within = (then.iter())
                            .filter(|(dir, _)| module.path.starts_with(dir) && module.path != *dir)
                            .max_by_key(|(dir, _)| dir.as_os_str().len());
                        let unchanged = within.is_some_and(|(dir, rev)| {
                            perihelion_git::is_at_pin(&module.path, dir, rev).unwrap_or(false)
                        });
                        if unchanged {
                            then.push((module.path, "HEAD".to_owned()));
                        } else {
                            left_alone.push(module.name);
                        }
                    }
                    Err(error) => {
                        log::warn!("couldn't rewind {}: {error}", module.name);
                        failed.push((module.name, error.to_string()));
                    }
                }
            }
            // Removed since: there is no folder to put their files back into.
            for (name, path) in gone {
                // A link in its place leads to some other repository.
                let lost = path.is_symlink() || path.join(".git").symlink_metadata().is_err();
                if lost {
                    // It may be here for want of a snapshot: a link in its place.
                    left_alone.retain(|other| *other != name);
                    removed.push(name);
                }
            }
        }

        self.drop_rewound_answer_files(&thread.id, ordinal)?;
        let now = now_ms();
        let mut runs_removed = 0;
        for run in store.list_runs(&thread.id)? {
            if run.ordinal >= ordinal && run.status != RunStatus::RolledBack {
                store.finish_run(
                    &run.id,
                    RunStatus::RolledBack,
                    run.finished_at.unwrap_or(now),
                )?;
                runs_removed += 1;
            }
        }
        for mut session in store.list_sessions(&thread.id)? {
            session.drop_native();
            session.last_completed_run_ordinal = session
                .last_completed_run_ordinal
                .min(ordinal.saturating_sub(1));
            store.upsert_session(&session)?;
        }
        Ok(Rewind {
            text: item.text,
            steered: steered.into_iter().map(|other| other.text).collect(),
            by_app,
            runs_removed,
            files_restored,
            left_alone,
            gone: removed,
            failed,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Engine, Isolation};

    #[test]
    fn every_repository_with_a_snapshot_goes_back() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = |name: &str| {
            let dir = tmp.path().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            perihelion_git::init_repository(&dir).unwrap();
            std::fs::write(dir.join("a.txt"), "before").unwrap();
            dir
        };
        let (app, api) = (repo("app"), repo("api"));
        let engine = Engine::in_memory(&tmp.path().join("data")).unwrap();
        let project = engine.add_project(&app).unwrap();
        engine.link_repo(&project.id, &api).unwrap();
        let thread = engine
            .create_thread(&project.id, "t", Isolation::ProjectRoot)
            .unwrap();
        let workdir = engine.workdir(&thread).unwrap();
        assert!(engine.checkpoint_turn(&thread, &workdir, 1).is_empty());
        // Added after the turn started: it has no snapshot from before it.
        let web = repo("web");
        engine.link_repo(&project.id, &web).unwrap();
        for dir in [&app, &api, &web] {
            std::fs::write(dir.join("a.txt"), "after").unwrap();
        }
        let label = run_checkpoint_label(&thread.id, 1);
        for dir in [&app, &api] {
            assert!(restore(dir, &label, false).unwrap().is_some());
            std::fs::write(dir.join("a.txt"), "after").unwrap();
        }
        assert!(restore(&web, &label, false).unwrap().is_none());
        engine.forget_repo_checkpoints(&thread);
        assert!(restore(&api, &label, false).unwrap().is_none());
    }

    #[test]
    fn the_limit_on_submodules_keeps_those_of_the_chats_own_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let ran = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .current_dir(dir)
                .output();
            assert!(ran.unwrap().status.success());
        };
        let repo = |name: &str, modules: usize| {
            let dir = tmp.path().join(name);
            let mut listed = String::new();
            for path in (0..modules).map(|n| format!("m{n}")) {
                std::fs::create_dir_all(dir.join(&path)).unwrap();
                git(&dir.join(&path), &["init", "-q"]);
                git(
                    &dir.join(&path),
                    &["commit", "-q", "--allow-empty", "-m", "one"],
                );
                listed.push_str(&format!("[submodule \"{path}\"]\n\tpath = {path}\n"));
            }
            std::fs::write(dir.join(".gitmodules"), listed).unwrap();
            git(&dir, &["init", "-q"]);
            git(&dir, &["add", "-A"]);
            // Else a repository of the project, not a submodule.
            git(&dir, &["submodule", "absorbgitdirs"]);
            dir
        };
        let (app, api) = (repo("app", 1), repo("api", 32));
        let engine = Engine::in_memory(&tmp.path().join("data")).unwrap();
        let project = engine.add_project(&app).unwrap();
        engine.link_repo(&project.id, &api).unwrap();
        let thread = engine
            .create_thread(&project.id, "t", Isolation::ProjectRoot)
            .unwrap();
        let workdir = engine.workdir(&thread).unwrap();
        assert!(engine.checkpoint_turn(&thread, &workdir, 1).is_empty());
        let taken = |dir: PathBuf| perihelion_git::list_checkpoints(&dir).unwrap().len();
        assert_eq!(taken(app.join("m0")), 1);
        let of_api = (0..32).map(|n| taken(api.join(format!("m{n}"))));
        assert_eq!(of_api.sum::<usize>(), 31);
        engine.forget_repo_checkpoints(&thread);
        assert_eq!(taken(app.join("m0")), 0);
    }

    #[test]
    fn a_later_turn_does_not_stand_in_for_the_one_that_ended() {
        let data = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let init = std::process::Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(["init", "-q"])
            .status()
            .unwrap();
        assert!(init.success());
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(repo.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "t", Isolation::ProjectRoot)
            .unwrap()
            .id;
        let checkpoint = |ordinal| {
            perihelion_git::create_checkpoint(repo.path(), &run_checkpoint_label(&thread, ordinal))
                .unwrap();
        };
        checkpoint(1);
        std::fs::write(repo.path().join("a.txt"), "turn one").unwrap();
        // The next turn started before anyone asked about the first.
        checkpoint(2);
        assert!(engine.last_turn_changed(&thread, 1).unwrap());
        assert!(!engine.last_turn_changed(&thread, 2).unwrap());
    }
}
