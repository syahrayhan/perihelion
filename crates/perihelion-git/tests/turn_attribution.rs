//! A turn's diff leaves out what a pull, merge or rebase brought in; restoring does not.

mod common;

use common::{TestRepo, run_git};
use perihelion_git::{
    DiffRange, changes_from_patch, create_checkpoint, diff_range, restore_checkpoint,
};

/// A repository cloned from a bare `origin`, and a second clone to push upstream work from.
struct Remote {
    work: TestRepo,
    other: TestRepo,
}

fn with_remote() -> Option<Remote> {
    let work = common::init_with_commit()?;
    work.write("shared.txt", "one\ntwo\nthree\nfour\nfive\nsix\nseven\n");
    work.commit_all("shared");
    let origin = work.root.with_extension("origin.git");
    let origin = origin.to_str().unwrap();
    work.git(&["init", "-q", "--bare", "-b", "main", origin]);
    work.git(&["remote", "add", "origin", origin]);
    work.git(&["push", "-q", "-u", "origin", "main"]);
    let other = common::init()?;
    other.git(&["remote", "add", "origin", origin]);
    other.git(&["pull", "-q", "origin", "main"]);
    Some(Remote { work, other })
}

impl Remote {
    fn upstream(&self, path: &str, text: &str) {
        self.other.write(path, text);
        self.other.commit_all(path);
        self.other.git(&["push", "-q", "origin", "main"]);
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.work.root.with_extension("origin.git"));
    }
}

fn shown(t: &TestRepo, range: DiffRange<'_>) -> Vec<String> {
    let patch = diff_range(&t.root, range, false).unwrap();
    changes_from_patch(&patch)
        .into_iter()
        .map(|change| change.path)
        .collect()
}

/// Runs `turn` between two checkpoints and returns what its diff shows, after checking that the
/// diff to the work tree and the one between the checkpoints agree.
fn turn(t: &TestRepo, turn: impl FnOnce()) -> (Vec<String>, String) {
    let start = create_checkpoint(&t.root, "run-1").unwrap();
    turn();
    let live = shown(t, DiffRange::Checkpoint(&start.id));
    let end = create_checkpoint(&t.root, "run-2").unwrap();
    assert_eq!(
        shown(t, DiffRange::Checkpoints(&start.id, &end.id)),
        live,
        "the ended turn reads as the running one"
    );
    (live, start.id)
}

#[test]
fn a_fast_forward_pull_is_not_the_turns_work() {
    let Some(repos) = with_remote() else { return };
    let t = &repos.work;
    repos.upstream("upstream.txt", "theirs\n");
    let (files, start) = turn(t, || {
        t.git(&["pull", "-q", "--ff-only"]);
        t.write("mine.txt", "mine\n");
    });
    assert_eq!(files, ["mine.txt"]);
    // Rewinding still takes the pulled file back out.
    restore_checkpoint(&t.root, &start).unwrap();
    assert!(!t.exists("upstream.txt"));
    assert!(!t.exists("mine.txt"));
}

#[test]
fn a_merge_keeps_only_the_agents_part() {
    let Some(repos) = with_remote() else { return };
    let t = &repos.work;
    t.write("local.txt", "before the turn\n");
    t.commit_all("local");
    repos.upstream("upstream.txt", "theirs\n");
    let (files, _) = turn(t, || {
        t.git(&["pull", "-q", "--no-rebase", "--no-edit"]);
        t.write("README.md", "edited\n");
    });
    assert_eq!(files, ["README.md"]);
}

#[test]
fn a_rebase_is_not_the_turns_work() {
    let Some(repos) = with_remote() else { return };
    let t = &repos.work;
    t.write("local.txt", "before the turn\n");
    t.commit_all("local");
    repos.upstream("upstream.txt", "theirs\n");
    let (files, _) = turn(t, || {
        t.git(&["pull", "-q", "--rebase"]);
    });
    assert_eq!(files, [] as [&str; 0]);
}

#[test]
fn a_conflict_the_agent_solved_is_its_work() {
    let Some(repos) = with_remote() else { return };
    let t = &repos.work;
    t.write("shared.txt", "ours\n");
    t.commit_all("ours");
    repos.upstream("upstream.txt", "theirs\n");
    repos.upstream("shared.txt", "theirs\n");
    let (files, _) = turn(t, || {
        t.git(&["fetch", "-q"]);
        let merged = std::process::Command::new("git")
            .arg("-C")
            .arg(&t.root)
            .args(["merge", "-q", "origin/main"])
            .output()
            .unwrap();
        assert!(!merged.status.success(), "the merge conflicts");
        t.write("shared.txt", "theirs\n");
        t.git(&["commit", "-q", "-am", "solved"]);
    });
    assert_eq!(files, ["shared.txt"]);
}

#[test]
fn a_turn_that_commits_and_then_pulls_keeps_its_commit() {
    let Some(repos) = with_remote() else { return };
    let t = &repos.work;
    repos.upstream("upstream.txt", "theirs\n");
    let (files, _) = turn(t, || {
        t.write("mine.txt", "mine\n");
        t.commit_all("mine");
        t.git(&["pull", "-q", "--rebase"]);
    });
    assert_eq!(files, ["mine.txt"]);
}

#[test]
fn work_pushed_and_fetched_back_stays_the_turns() {
    let Some(repos) = with_remote() else { return };
    let t = &repos.work;
    let (files, _) = turn(t, || {
        t.write("mine.txt", "mine\n");
        t.commit_all("mine");
        t.git(&["push", "-q", "origin", "main:side"]);
        run_git(&t.root, &["update-ref", "-d", "refs/remotes/origin/side"]);
        t.git(&["fetch", "-q"]);
    });
    assert_eq!(files, ["mine.txt"]);
}

#[test]
fn a_commit_the_host_squashed_stays_the_turns_work() {
    let Some(repos) = with_remote() else { return };
    let t = &repos.work;
    let (files, _) = turn(t, || {
        t.git(&["switch", "-q", "-c", "feature"]);
        t.write("mine.txt", "mine\n");
        t.commit_all("mine");
        t.git(&["push", "-q", "origin", "feature"]);
        repos.upstream("upstream.txt", "theirs\n");
        let other = &repos.other;
        other.git(&["fetch", "-q", "origin"]);
        other.git(&["merge", "-q", "--squash", "origin/feature"]);
        other.commit_all("mine, squashed");
        other.git(&["push", "-q", "origin", "main"]);
        t.git(&["switch", "-q", "main"]);
        t.git(&["pull", "-q", "--ff-only"]);
    });
    assert_eq!(files, ["mine.txt"]);
}

#[test]
fn a_commit_dated_before_the_turn_stays_its_work() {
    let Some(repos) = with_remote() else { return };
    let t = &repos.work;
    repos.upstream("upstream.txt", "theirs\n");
    let (files, _) = turn(t, || {
        t.git(&["pull", "-q", "--ff-only"]);
        t.write("mine.txt", "mine\n");
        t.git(&["add", "-A"]);
        let committed = std::process::Command::new("git")
            .args(["commit", "-qm", "mine"])
            .env("GIT_COMMITTER_DATE", "2001-01-01T00:00:00Z")
            .current_dir(&t.root)
            .status()
            .unwrap();
        assert!(committed.success());
    });
    assert_eq!(files, ["mine.txt"]);
}

#[test]
fn a_switch_in_the_checkpoints_second_is_not_taken_for_the_turns_start() {
    let Some(repos) = with_remote() else { return };
    let t = &repos.work;
    let start = create_checkpoint(&t.root, "run-1").unwrap();
    // Every reflog entry of the turn is dated in the checkpoint's own second.
    let second = format!(
        "@{} +0000",
        t.git(&["log", "-1", "--format=%ct", &start.id])
    );
    let at = |args: &[&str]| {
        let done = std::process::Command::new("git")
            .args(args)
            .env("GIT_COMMITTER_DATE", &second)
            .current_dir(&t.root)
            .status()
            .unwrap();
        assert!(done.success(), "git {args:?}");
    };
    at(&["switch", "-q", "-c", "feature"]);
    t.write("mine.txt", "mine\n");
    at(&["add", "-A"]);
    at(&["commit", "-qm", "mine"]);
    at(&["push", "-q", "origin", "feature"]);
    let other = &repos.other;
    other.git(&["fetch", "-q", "origin"]);
    other.git(&["merge", "-q", "--squash", "origin/feature"]);
    other.commit_all("mine, squashed");
    other.git(&["push", "-q", "origin", "main"]);
    at(&["switch", "-q", "main"]);
    at(&["pull", "-q", "--ff-only"]);
    assert_eq!(shown(t, DiffRange::Checkpoint(&start.id)), ["mine.txt"]);
}
