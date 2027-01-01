//! What the latest turn changed, per repository, of a chat that works in several or whose
//! submodules it changed.

use std::path::PathBuf;

use perihelion_core::{RunStatus, ThreadId};
use perihelion_git::{DiffRange, FileChange, changes_from_patch, diff_range};

use crate::engine::{Engine, is_git_repo};
use crate::error::Result;
use crate::repos::declared_submodules;
use crate::rewind::{find_checkpoint, run_checkpoint_label};

/// One repository the latest turn changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoTurnChanges {
    /// The project's name for its own repository, else the linked one's. A submodule is
    /// named by its path, under the linked repository's name.
    pub name: String,
    pub submodule: bool,
    /// Where the chat works in it.
    pub root: PathBuf,
    /// Paths are relative to the repository.
    pub changes: Vec<FileChange>,
}

impl Engine {
    /// `None` for a chat with one repository whose submodules did not change, and when the
    /// latest turn has no snapshot to compare with. The turn is the latest, so it ends at the
    /// work trees. Runs `git` in each repository, so call it off the UI thread.
    pub fn repo_turn_changes(&self, thread_id: &ThreadId) -> Result<Option<Vec<RepoTurnChanges>>> {
        let thread = self.thread_of(thread_id)?;
        let linked = self.thread_repos(&thread)?;
        let own = self.workdir(&thread)?;
        let own_repo = !self.is_folder_worktree(&own) && is_git_repo(&own);
        let modules = {
            let dirs: Vec<_> = (own_repo.then_some((None, own.as_path())).into_iter())
                .chain((linked.iter()).map(|repo| (Some(repo.name.as_str()), repo.path.as_path())))
                .collect();
            declared_submodules(&dirs)
        };
        if linked.is_empty() && modules.is_empty() {
            return Ok(None);
        }
        let runs = self.store().list_runs(&thread.id)?;
        let ran = runs
            .iter()
            .filter(|run| run.status != RunStatus::RolledBack);
        let Some(ordinal) = ran.map(|run| run.ordinal).max() else {
            return Ok(None);
        };
        let label = run_checkpoint_label(&thread.id, ordinal);
        let mut compared = false;
        // shortcut: one repository after another; run them at once if a project with many is slow.
        let mut compare = |name: String, root: PathBuf, unmoved, submodule| {
            let patch = find_checkpoint(&root, &label, unmoved).and_then(|checkpoint| {
                let Some(checkpoint) = checkpoint else {
                    return Ok(None);
                };
                let range = DiffRange::Checkpoint(&checkpoint.id);
                Ok(Some(diff_range(&root, range, false)?))
            });
            match patch {
                Ok(Some(patch)) => {
                    compared = true;
                    let changes = changes_from_patch(&patch);
                    (!changes.is_empty()).then_some(RepoTurnChanges {
                        name,
                        submodule,
                        root,
                        changes,
                    })
                }
                Ok(None) => None,
                Err(error) => {
                    log::warn!("couldn't read what the turn changed in {name}: {error}");
                    None
                }
            }
        };
        let modules: Vec<_> = modules
            .into_iter()
            .filter(|module| perihelion_git::is_checkout_root(&module.path))
            .filter_map(|module| compare(module.name, module.path, false, true))
            .collect();
        if linked.is_empty() && modules.is_empty() {
            return Ok(None);
        }
        let mut found = Vec::new();
        if own_repo {
            let name = self.project_of(&thread.project_id)?.name;
            found.extend(compare(name, own, self.keeps_its_folder(&thread)?, false));
        }
        for repo in linked {
            found.extend(compare(repo.name, repo.path, false, false));
        }
        found.extend(modules);
        Ok(compared.then_some(found))
    }
}

#[cfg(test)]
mod tests {
    use perihelion_core::{ProviderSession, ProviderSessionId, Run, RunId};

    use super::*;
    use crate::Isolation;

    #[test]
    fn a_turns_changes_are_grouped_by_repository() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = |name: &str| {
            let dir = tmp.path().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            perihelion_git::init_repository(&dir).unwrap();
            std::fs::write(dir.join("a.txt"), "before\n").unwrap();
            dir
        };
        let (app, api, web) = (repo("app"), repo("api"), repo("web"));
        let engine = Engine::in_memory(&tmp.path().join("data")).unwrap();
        let project = engine.add_project(&app).unwrap();
        let thread = engine
            .create_thread(&project.id, "t", Isolation::ProjectRoot)
            .unwrap();
        assert_eq!(engine.repo_turn_changes(&thread.id).unwrap(), None);
        engine.link_repo(&project.id, &api).unwrap();
        engine.link_repo(&project.id, &web).unwrap();
        let workdir = engine.workdir(&thread).unwrap();
        assert!(engine.checkpoint_turn(&thread, &workdir, 1).is_empty());
        let session = ProviderSession {
            id: ProviderSessionId::generate(),
            thread_id: thread.id.clone(),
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
        engine
            .store()
            .insert_run(&Run {
                id: RunId::generate(),
                thread_id: thread.id.clone(),
                ordinal: 1,
                session_id: session.id,
                status: RunStatus::Completed,
                started_at: 1,
                finished_at: Some(2),
            })
            .unwrap();
        std::fs::write(api.join("a.txt"), "after\n").unwrap();
        std::fs::write(app.join("new.txt"), "new\n").unwrap();
        let found = engine.repo_turn_changes(&thread.id).unwrap().unwrap();
        let shown: Vec<_> = found
            .iter()
            .map(|repo| (repo.name.as_str(), repo.changes[0].path.as_str()))
            .collect();
        assert_eq!(shown, [("app", "new.txt"), ("api", "a.txt")]);
    }
}
