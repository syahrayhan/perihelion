//! Submodules in a turn's changes and in a rewind with files.

mod common;

use std::path::{Path, PathBuf};

use common::{Fixture, demo_choices, git, of_kind};
use perihelion_core::{ItemId, ItemKind, Thread};
use perihelion_engine::{Engine, Isolation, RepoTurnChanges};

fn as_test(dir: &Path, args: &[&str]) -> String {
    let set = [
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@t",
        "-c",
        "protocol.file.allow=always",
    ];
    git(dir, &[&set[..], args].concat())
}

/// A repository at `dir` with `a.txt` committed.
fn repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    std::fs::write(dir.join("a.txt"), "committed\n").unwrap();
    git(dir, &["add", "a.txt"]);
    as_test(dir, &["commit", "-qm", "one"]);
}

fn add_submodule(into: &Path, from: &Path, name: &str) {
    as_test(
        into,
        &["submodule", "add", "-q", from.to_str().unwrap(), name],
    );
    as_test(into, &["commit", "-qm", "submodule"]);
}

/// A chat on its own worktree of a project with `libs/mid`, which holds `leaf`, after one turn
/// of the mock agent: the fixture, the chat, its message and its folder.
fn turn() -> (Fixture, Thread, ItemId, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let [leaf, mid, app] = ["leaf", "mid", "app"].map(|name| tmp.path().join(name));
    [&leaf, &mid, &app].into_iter().for_each(|dir| repo(dir));
    add_submodule(&mid, &leaf, "leaf");
    add_submodule(&app, &mid, "libs/mid");
    let data_dir = tmp.path().join("data");
    let engine = Engine::in_memory(&data_dir).unwrap();
    let project = engine.add_project(&app).unwrap();
    let (a, b) = demo_choices(&engine);
    let fx = Fixture {
        _tmp: tmp,
        data_dir,
        engine,
        project,
        project_dir: app,
        a,
        b,
    };
    let chat = fx.thread("Submodules", Isolation::Worktree);
    let workdir = fx.engine.workdir(&chat).unwrap();
    // The test's local remotes are refused to the app's own checkout of them.
    as_test(
        &workdir,
        &["submodule", "update", "-q", "--init", "--recursive"],
    );
    fx.driver().turn(&chat, &fx.a, "please edit the readme");
    let view = fx.engine.thread_view(&chat.id).unwrap();
    let message = of_kind(&view.items, ItemKind::UserMessage)[0].id.clone();
    (fx, chat, message, workdir)
}

fn read(path: PathBuf) -> String {
    std::fs::read_to_string(path).unwrap()
}

fn changed(fx: &Fixture, chat: &Thread) -> Vec<(String, bool, Vec<String>)> {
    let found = fx.engine.repo_turn_changes(&chat.id).unwrap();
    (found.into_iter().flatten())
        .map(|repo: RepoTurnChanges| {
            let paths = repo.changes.into_iter().map(|change| change.path).collect();
            (repo.name, repo.submodule, paths)
        })
        .collect()
}

#[test]
fn a_submodule_is_listed_and_rewound_like_a_repository() {
    let (fx, chat, message, workdir) = turn();
    // The mock agent's own file is not a submodule's: the chat looks as one repository.
    assert_eq!(fx.engine.repo_turn_changes(&chat.id).unwrap(), None);
    let (mid, leaf) = (workdir.join("libs/mid"), workdir.join("libs/mid/leaf"));
    let head = git(&leaf, &["rev-parse", "HEAD"]);
    let index =
        |dir: &Path| std::fs::read(dir.join(git(dir, &["rev-parse", "--git-path", "index"])));
    let staged = index(&mid).unwrap();

    std::fs::write(mid.join("a.txt"), "by the agent\n").unwrap();
    std::fs::write(leaf.join("new.txt"), "new\n").unwrap();
    let found = changed(&fx, &chat);
    assert_eq!(found.len(), 3, "{found:?}");
    assert!(!found[0].1, "{found:?}");
    assert_eq!(
        found[1..],
        [
            ("libs/mid".into(), true, vec!["a.txt".into()]),
            ("libs/mid/leaf".into(), true, vec!["new.txt".into()]),
        ]
    );
    assert_eq!(index(&mid).unwrap(), staged, "the submodule's index");

    // A commit in the submodule moves the pin, which the parent shows.
    as_test(&mid, &["commit", "-qam", "by the agent"]);
    let found = changed(&fx, &chat);
    assert!(found[0].2.contains(&"libs/mid".to_owned()), "{found:?}");
    let pinned = git(&mid, &["rev-parse", "HEAD"]);

    let rewind = fx.engine.rewind_thread(&chat.id, &message, true).unwrap();
    assert!(rewind.files_restored);
    assert_eq!(rewind.left_alone, Vec::<String>::new());
    assert_eq!(rewind.failed, []);
    assert_eq!(read(mid.join("a.txt")), "committed\n");
    assert!(!leaf.join("new.txt").exists());
    // HEAD stays, as a repository's does.
    assert_eq!(git(&mid, &["rev-parse", "HEAD"]), pinned);
    assert_eq!(git(&leaf, &["rev-parse", "HEAD"]), head);
}

#[test]
fn a_submodule_without_a_snapshot_is_named_only_when_it_may_have_changed() {
    let (fx, chat, message, workdir) = turn();
    let (mid, leaf) = (workdir.join("libs/mid"), workdir.join("libs/mid/leaf"));
    // As a chat from before submodules had snapshots.
    for dir in [&mid, &leaf] {
        for reference in git(
            dir,
            &["for-each-ref", "--format=%(refname)", "refs/perihelion/"],
        )
        .lines()
        {
            git(dir, &["update-ref", "-d", reference]);
        }
    }
    // One the turn adds has none either.
    let other = fx.project_dir.parent().unwrap().join("leaf");
    as_test(
        &workdir,
        &["submodule", "add", "-q", other.to_str().unwrap(), "added"],
    );
    std::fs::write(leaf.join("a.txt"), "by the agent\n").unwrap();

    let rewind = fx.engine.rewind_thread(&chat.id, &message, true).unwrap();
    assert_eq!(rewind.left_alone, ["added", "libs/mid/leaf"]);
    assert_eq!(read(leaf.join("a.txt")), "by the agent\n");
    assert!(workdir.join("added/a.txt").is_file());
}

#[test]
fn a_submodule_the_turn_removed_is_named() {
    let (fx, chat, message, workdir) = turn();
    std::fs::remove_dir_all(workdir.join("libs/mid")).unwrap();
    let rewind = fx.engine.rewind_thread(&chat.id, &message, true).unwrap();
    assert_eq!(rewind.gone, ["libs/mid"]);
    assert_eq!(rewind.left_alone, Vec::<String>::new());
    assert_eq!(rewind.failed, []);
}

#[test]
fn a_turn_that_changed_only_a_submodule_counts_as_one_that_changed() {
    let (fx, chat, _, workdir) = turn();
    fx.engine.checkpoint_agent_turn(&chat.id, 2);
    assert!(!fx.engine.last_turn_changed(&chat.id, 2).unwrap());
    std::fs::write(workdir.join("libs/mid/leaf/new.txt"), "new\n").unwrap();
    assert!(fx.engine.last_turn_changed(&chat.id, 2).unwrap());
}

#[test]
fn a_submodule_no_longer_tracked_or_replaced_by_a_link_is_told_rightly() {
    let (fx, chat, message, workdir) = turn();
    let (mid, leaf) = (workdir.join("libs/mid"), workdir.join("libs/mid/leaf"));
    git(&mid, &["rm", "-q", "--cached", "leaf"]);
    std::fs::write(mid.join(".gitignore"), "leaf\n").unwrap();
    std::fs::write(leaf.join("a.txt"), "by the agent\n").unwrap();
    let rewind = fx.engine.rewind_thread(&chat.id, &message, true).unwrap();
    assert_eq!(read(leaf.join("a.txt")), "committed\n");
    assert_eq!(rewind.left_alone, Vec::<String>::new());

    let (fx, chat, message, workdir) = turn();
    let mid = workdir.join("libs/mid");
    let other = fx.project_dir.parent().unwrap().join("leaf");
    std::fs::remove_dir_all(&mid).unwrap();
    std::os::unix::fs::symlink(&other, &mid).unwrap();
    std::fs::write(other.join("a.txt"), "the user's\n").unwrap();
    let rewind = fx.engine.rewind_thread(&chat.id, &message, true).unwrap();
    assert_eq!(rewind.gone, ["libs/mid"]);
    assert_eq!(rewind.left_alone, Vec::<String>::new());
    assert_eq!(read(other.join("a.txt")), "the user's\n");

    // One inside the project, which the rewind finds as well.
    let (fx, chat, message, workdir) = turn();
    let mid = workdir.join("libs/mid");
    std::fs::remove_dir_all(&mid).unwrap();
    repo(&workdir.join("other"));
    std::os::unix::fs::symlink(workdir.join("other"), &mid).unwrap();
    let rewind = fx.engine.rewind_thread(&chat.id, &message, true).unwrap();
    assert_eq!(rewind.gone, ["libs/mid"]);
}

#[test]
fn a_broken_submodule_inside_another_stops_neither_snapshot_nor_rewind() {
    let (fx, chat, message, workdir) = turn();
    let (mid, leaf) = (workdir.join("libs/mid"), workdir.join("libs/mid/leaf"));
    std::fs::write(leaf.join(".git"), "gitdir: /nonexistent\n").unwrap();
    std::fs::write(workdir.join("a.txt"), "by the agent\n").unwrap();
    std::fs::write(mid.join("a.txt"), "by the agent\n").unwrap();
    fx.engine.checkpoint_agent_turn(&chat.id, 2);
    let found = fx.engine.checkpoints(&chat.id).unwrap();
    assert!(found.iter().any(|c| c.label.starts_with("run-2 ")));

    let rewind = fx.engine.rewind_thread(&chat.id, &message, true).unwrap();
    assert_eq!(read(workdir.join("a.txt")), "committed\n");
    assert_eq!(read(mid.join("a.txt")), "committed\n");
    let failed: Vec<_> = rewind.failed.iter().map(|(name, _)| name).collect();
    assert_eq!(failed, ["libs/mid/leaf"]);
    assert_eq!(rewind.left_alone, Vec::<String>::new());
}

#[test]
fn a_broken_submodule_costs_only_its_own_snapshot() {
    let (fx, chat, _, workdir) = turn();
    let mid = workdir.join("libs/mid");
    std::fs::write(mid.join(".git"), "gitdir: /nonexistent\n").unwrap();
    std::fs::write(workdir.join("a.txt"), "before turn two\n").unwrap();
    fx.engine.checkpoint_agent_turn(&chat.id, 2);
    let refs = git(
        &workdir,
        &[
            "for-each-ref",
            "--format=%(contents:subject)",
            "refs/perihelion/",
        ],
    );
    assert!(refs.contains("run-2 "), "{refs}");
    let found = fx.engine.checkpoints(&chat.id).unwrap();
    assert!(found.iter().any(|c| c.label.starts_with("run-2 ")));
    // Git would walk from an empty `.git` to the repository around it.
    std::fs::remove_file(mid.join(".git")).unwrap();
    std::fs::create_dir(mid.join(".git")).unwrap();
    let before = found.len();
    fx.engine.checkpoint_agent_turn(&chat.id, 3);
    assert_eq!(fx.engine.checkpoints(&chat.id).unwrap().len(), before + 1);
    // And it is said, by name.
    let warnings = fx
        .driver()
        .turn(&chat, &fx.a, "please edit the readme")
        .plan
        .warnings;
    assert!(
        (warnings.iter()).any(|w| w.starts_with("libs/mid: could not create checkpoint ")),
        "{warnings:?}"
    );
}

#[test]
fn a_deleted_chat_takes_its_submodule_snapshots() {
    let (fx, chat, _, workdir) = turn();
    let mid = workdir.join("libs/mid");
    let refs = || git(&mid, &["for-each-ref", "refs/perihelion/"]);
    assert_ne!(refs(), "");
    std::fs::remove_dir_all(workdir.join("libs/mid/leaf")).unwrap();
    fx.engine.delete_thread(&chat.id, false).unwrap();
    assert_eq!(refs(), "");
}
