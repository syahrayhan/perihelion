//! The folders of chats without a project, which the inactive and settled
//! rules take too, and the folders no chat and no repository knows, which are
//! listed and never deleted.

use super::*;
use crate::engine::worktree_dirs;

const CHANGED: &str = "It changed during the cleanup.";

/// The folders right below `root`; a link is none of them.
fn real_dirs(root: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect();
    dirs.sort();
    dirs
}

impl Engine {
    /// Adds the folders of chats without a project that are due to
    /// `candidates`, and lists the orphans in `report`.
    pub(super) fn plan_folders(
        &self,
        settings: &AppSettings,
        in_use: &[PathBuf],
        now: TimestampMs,
        candidates: &mut Vec<CleanupCandidate>,
        report: &mut CleanupReport,
    ) -> Result<()> {
        let facts = self.cleanup_facts()?;
        let in_use: Vec<PathBuf> = in_use.iter().map(|path| canonical(path)).collect();
        let scratch = self.scratch_root();
        for dir in real_dirs(&scratch) {
            let group = Group { dirs: vec![dir] };
            let chats = using(&group, &facts);
            if chats.is_empty() {
                continue;
            }
            let sides = sides(&group, &facts);
            let Some(rule) = self.aged(settings, &settings.cleanup, chats, sides, now) else {
                continue;
            };
            match self.scratch_guard(settings, &group, &facts, &in_use, now) {
                Ok(()) => candidates.push(CleanupCandidate {
                    thread_title: title(&group, &facts),
                    rule,
                    dirs: group.dirs,
                    scope: CleanupScope::Rules,
                    merged_head: None,
                    frees: Vec::new(),
                    scratch: true,
                }),
                Err(reason) => report.add(kept(&group, &facts, reason)),
            }
        }
        let mut roots = vec![self.data_dir().join("worktrees")];
        // A location that can't be used now is not looked through.
        roots.extend(self.worktrees_root().ok());
        let mut found: Vec<PathBuf> = roots.iter().flat_map(|root| worktree_dirs(root)).collect();
        found.extend(real_dirs(&scratch));
        found.sort_by_key(|dir| canonical(dir));
        found.dedup_by_key(|dir| canonical(dir));
        for dir in found {
            let real = canonical(&dir);
            // Nothing works in it, holds it or lies in it, and git lists
            // nothing there.
            let known = facts.threads.keys().any(|path| path.starts_with(&real))
                || real
                    .ancestors()
                    .any(|path| facts.threads.contains_key(path))
                || facts.owners.keys().any(|path| path.starts_with(&real))
                || (facts.roots.iter())
                    .filter(|root| **root != scratch)
                    .any(|root| real.starts_with(root) || root.starts_with(&real))
                || self.folder_worktree_of(&dir).is_some()
                || self.inside_folder_worktree(&dir);
            if !known && now - modified(&dir) >= GRACE_MS {
                report.add(CleanupEntry {
                    path: dir,
                    thread_title: None,
                    outcome: CleanupOutcome::Kept,
                    reason: "No chat and no repository knows this folder.".to_owned(),
                    bytes: 0,
                });
            }
        }
        Ok(())
    }

    /// What keeps a folder of chats without a project. Nothing brings its
    /// files back.
    fn scratch_guard(
        &self,
        settings: &AppSettings,
        group: &Group,
        facts: &Facts,
        in_use: &[PathBuf],
        now: TimestampMs,
    ) -> Verdict {
        self.busy(group, facts, in_use, now)?;
        let dir = &group.dirs[0];
        let unchecked = |error: String| format!("Couldn't check it: {error}");
        let real = canonical(dir);
        if (facts.threads.keys()).any(|path| *path != real && path.starts_with(&real)) {
            return Err("Another chat works in a folder inside it.".to_owned());
        }
        if perihelion_git::holds_repository(dir).map_err(|e| unchecked(e.to_string()))? {
            return Err("It holds a Git repository.".to_owned());
        }
        let chats = using(group, facts);
        let tasks = self
            .scheduled_tasks()
            .map_err(|e| unchecked(e.to_string()))?;
        // Each run of a task works on what the earlier ones left.
        if tasks.iter().any(|task| {
            task.enabled
                && (task.thread_id.as_ref()).is_some_and(|id| {
                    (chats.iter().chain(sides(group, facts))).any(|chat| chat.id == *id)
                })
        }) {
            return Err("Its chat has a scheduled task.".to_owned());
        }
        // Every file here is untracked: only that choice deletes those.
        if settings.cleanup.keep_when != KeepWhen::EditedTrackedFiles {
            for entry in std::fs::read_dir(dir).map_err(|e| unchecked(e.to_string()))? {
                let name = entry.map_err(|e| unchecked(e.to_string()))?.file_name();
                if name != "node_modules" {
                    return Err(format!("It has local files ({}).", name.to_string_lossy()));
                }
            }
        }
        Ok(())
    }

    /// Removes a folder of chats without a project if it still may go. The
    /// caller holds the claim on it.
    pub(super) fn remove_scratch(
        &self,
        candidate: &CleanupCandidate,
        settings: &AppSettings,
        facts: &Facts,
        in_use: &[PathBuf],
        now: TimestampMs,
        report: &mut CleanupReport,
    ) {
        let group = Group {
            dirs: candidate.dirs.clone(),
        };
        let dir = &group.dirs[0];
        let bytes = dir_size(dir);
        let chats = using(&group, facts);
        // Again under the claim: the folder may have been swapped since.
        let sides = sides(&group, facts);
        if (self.aged(settings, &settings.cleanup, chats, sides, now)).is_none()
            || !real_dirs(&self.scratch_root()).contains(dir)
        {
            return report.add(kept(&group, facts, CHANGED.to_owned()));
        }
        if let Err(reason) = self.scratch_guard(settings, &group, facts, in_use, now) {
            return report.add(kept(&group, facts, reason));
        }
        let mut entry = kept(&group, facts, candidate.rule.to_owned());
        match std::fs::remove_dir_all(dir) {
            Ok(()) => {
                entry.outcome = CleanupOutcome::Removed;
                entry.bytes = bytes;
            }
            Err(error) => {
                entry.outcome = CleanupOutcome::Failed;
                entry.reason = error.to_string();
            }
        }
        report.add(entry);
        self.save_report(report, now);
    }

    /// The folder of a chat without a project that is gone, to be made again.
    pub(super) fn missing_scratch(&self, thread_id: &ThreadId) -> Option<PathBuf> {
        let dir = self.workdir_of(thread_id).ok()?;
        (dir.parent() == Some(self.scratch_root().as_path()) && !dir.exists()).then_some(dir)
    }
}
