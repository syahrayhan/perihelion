use std::process::Command;

use perihelion_core::Thread;

use super::*;
use crate::{Isolation, WorkspaceChoice};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    std::fs::write(dir.join("a.txt"), "a\n").unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-qm", "one"]);
}

struct Shop {
    tmp: tempfile::TempDir,
    engine: Engine,
    project: Project,
    root: PathBuf,
}

/// A plain folder holding `api`, `packages/web`, a file and a folder of files.
fn shop() -> Shop {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("shop");
    repo(&root.join("api"));
    repo(&root.join("packages/web"));
    std::fs::write(root.join("packages/notes.md"), "notes\n").unwrap();
    std::fs::create_dir_all(root.join("docs")).unwrap();
    std::fs::write(root.join("docs/plan.md"), "plan\n").unwrap();
    std::fs::write(root.join("todo.txt"), "todo\n").unwrap();
    let root = root.canonicalize().unwrap();
    let engine = Engine::open(&tmp.path().join("data")).unwrap();
    let project = engine.add_project(&root).unwrap();
    let found = engine.scan_repositories(&project.id).unwrap();
    engine.apply_discovered(&project.id, &found).unwrap();
    Shop {
        tmp,
        engine,
        project,
        root,
    }
}

impl Shop {
    fn chat(&self) -> (Thread, PathBuf) {
        let chat = self
            .engine
            .create_thread(&self.project.id, "t", Isolation::Worktree)
            .unwrap();
        let dir = self.engine.workdir(&chat).unwrap();
        (chat, dir)
    }

    fn worktrees(&self, repo: &str) -> usize {
        git(&self.root.join(repo), &["worktree", "list"])
            .lines()
            .count()
            - 1
    }

    /// Everything outside repositories and every repository is as it was.
    fn assert_originals(&self) {
        for file in ["todo.txt", "docs/plan.md", "packages/notes.md", "api/a.txt"] {
            assert!(self.root.join(file).is_file(), "{file}");
        }
        assert!(self.root.join("packages/web/a.txt").is_file());
    }
}

#[test]
fn every_repository_gets_a_worktree_and_the_rest_is_linked() {
    let shop = shop();
    let (chat, dir) = shop.chat();
    let branch = chat.branch.clone().unwrap();
    for repo in ["api", "packages/web"] {
        let at = dir.join(repo);
        assert!(at.join(".git").is_file(), "{repo}");
        assert_eq!(git(&at, &["branch", "--show-current"]), branch);
    }
    assert!(dir.join("todo.txt").is_symlink());
    assert!(dir.join("docs").is_symlink());
    // The folder leading to a repository is real, with its other entries linked.
    assert!(!dir.join("packages").is_symlink());
    assert!(dir.join("packages/notes.md").is_symlink());
    let paths: Vec<_> = shop.engine.thread_repos(&chat).unwrap();
    assert!(
        paths.iter().all(|repo| repo.path.starts_with(&dir)),
        "{paths:?}"
    );

    // A second chat beside it works in the same folder.
    let beside = shop.engine.create_thread_beside(&chat.id, "b").unwrap();
    assert_eq!(shop.engine.workdir(&beside).unwrap(), dir);
    shop.engine.delete_thread(&beside.id, true).unwrap();
    assert!(dir.join("api/a.txt").is_file());

    let kept = shop.engine.delete_thread(&chat.id, true).unwrap();
    assert!(kept.is_empty(), "{kept:?}");
    assert!(!dir.exists());
    assert_eq!(
        (shop.worktrees("api"), shop.worktrees("packages/web")),
        (0, 0)
    );
    shop.assert_originals();
}

#[test]
fn removing_never_touches_what_a_link_leads_to() {
    let shop = shop();
    let (chat, dir) = shop.chat();
    // A link the agent made to a folder outside, and one to a repository itself.
    let outside = shop.tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("keep.txt"), "keep\n").unwrap();
    link(&outside, &dir.join("out")).unwrap();
    link(&shop.root.join("api"), &dir.join("packages/api-again")).unwrap();
    shop.engine.archive_thread(&chat.id, true).unwrap();
    assert!(!dir.exists());
    assert_eq!(
        std::fs::read_to_string(outside.join("keep.txt")).unwrap(),
        "keep\n"
    );
    shop.assert_originals();
}

#[test]
fn a_folder_holding_work_stays_whole() {
    let shop = shop();
    let (chat, dir) = shop.chat();
    let held = |what: &str| {
        let error = shop.engine.archive_thread(&chat.id, true).unwrap_err();
        assert!(dir.join("todo.txt").is_symlink(), "{what}");
        assert!(dir.join("api/.git").is_file(), "{what}");
        assert!(dir.join("packages/web/.git").is_file(), "{what}: {error}");
    };
    // Uncommitted work in one repository.
    std::fs::write(dir.join("packages/web/new.txt"), "new\n").unwrap();
    held("uncommitted");
    std::fs::remove_file(dir.join("packages/web/new.txt")).unwrap();
    // A commit no branch has.
    git(&dir.join("api"), &["checkout", "-q", "--detach"]);
    git(
        &dir.join("api"),
        &["commit", "-q", "--allow-empty", "-m", "loose"],
    );
    held("unpushed");
    git(
        &dir.join("api"),
        &["checkout", "-q", chat.branch.as_deref().unwrap()],
    );
    // A file that exists only in the chat's folder.
    std::fs::write(dir.join("packages/scratch.txt"), "mine\n").unwrap();
    held("a file of its own");
    std::fs::remove_file(dir.join("packages/scratch.txt")).unwrap();
    // A repository the agent made there.
    repo(&dir.join("made-here"));
    held("a repository of its own");
    std::fs::remove_dir_all(dir.join("made-here")).unwrap();
    // Deleting the chat keeps it and says so.
    std::fs::write(dir.join("scratch.txt"), "mine\n").unwrap();
    shop.engine.delete_thread(&chat.id, true).unwrap();
    assert!(dir.join("scratch.txt").is_file());
    shop.assert_originals();
}

#[test]
fn a_repository_added_later_takes_the_place_of_its_link() {
    let shop = shop();
    let (chat, dir) = shop.chat();
    repo(&shop.root.join("tools/cli"));
    // It was linked as part of a folder that held no repository.
    std::fs::create_dir_all(dir.join("tools")).unwrap();
    std::fs::remove_dir(dir.join("tools")).unwrap();
    link(&shop.root.join("tools"), &dir.join("tools")).unwrap();
    let found = shop.engine.scan_repositories(&shop.project.id).unwrap();
    shop.engine
        .apply_discovered(&shop.project.id, &found)
        .unwrap();
    // Until the chat takes it, it is no worktree of the chat's.
    let chat_repos = shop.engine.thread_repos(&chat).unwrap();
    assert!(
        chat_repos.iter().all(|repo| repo.name != "cli"),
        "{chat_repos:?}"
    );
    let root = shop.root.join("tools/cli");
    shop.engine
        .set_thread_repo(&chat.id, root.to_str().unwrap(), true, &[])
        .unwrap();
    assert!(!dir.join("tools").is_symlink());
    assert!(dir.join("tools/cli/.git").is_file());
    assert!(root.join(".git").is_dir());
    shop.engine.delete_thread(&chat.id, true).unwrap();
    assert!(!dir.exists());
    assert!(root.join("a.txt").is_file());
}

#[test]
fn a_waiting_chat_gets_the_folder_at_its_first_message_from_each_base() {
    let shop = shop();
    git(&shop.root.join("api"), &["switch", "-qc", "side"]);
    let chat = shop
        .engine
        .create_unstarted_thread(&shop.project.id, "t", Isolation::Worktree, false, None)
        .unwrap();
    assert!(matches!(
        shop.engine.workspace_choice(&chat.id).unwrap(),
        WorkspaceChoice::NewWorktree { .. }
    ));
    let made = shop
        .engine
        .make_workspace(&chat.id, &Default::default())
        .unwrap()
        .unwrap();
    let dir = shop.engine.workdir(&made.thread).unwrap();
    // Not from what is checked out, but from the default branch.
    let head = |dir: &Path| git(dir, &["rev-parse", "HEAD"]);
    git(
        &shop.root.join("api"),
        &["commit", "-q", "--allow-empty", "-m", "side"],
    );
    let main = git(&shop.root.join("api"), &["rev-parse", "main"]);
    assert_eq!(head(&dir.join("api")), main);
}

#[test]
fn a_folder_its_repository_does_not_track_is_refused_with_that_root() {
    let tmp = tempfile::tempdir().unwrap();
    let parent = tmp.path().join("parent");
    repo(&parent);
    let folder = parent.join("untracked");
    std::fs::create_dir_all(&folder).unwrap();
    let engine = Engine::in_memory(&tmp.path().join("data")).unwrap();
    let project = engine.add_project(&folder).unwrap();
    let error = engine
        .create_thread(&project.id, "t", Isolation::Worktree)
        .unwrap_err()
        .to_string();
    let parent = parent.canonicalize().unwrap();
    assert!(error.contains(&parent.display().to_string()), "{error}");
    assert_eq!(git(&parent, &["worktree", "list"]).lines().count(), 1);
    // Once committed, it is a part of the repository.
    std::fs::write(folder.join("x"), "x\n").unwrap();
    git(&parent, &["add", "-A"]);
    git(&parent, &["commit", "-qm", "two"]);
    assert!(untracking_parent(&folder).is_none());
    engine
        .create_thread(&project.id, "t", Isolation::Worktree)
        .unwrap();
}

/// As in T3 Code: the chat of a monorepo package works at the worktree's root.
#[test]
fn a_tracked_package_gets_the_repository_and_works_at_its_root() {
    let tmp = tempfile::tempdir().unwrap();
    let parent = tmp.path().join("mono");
    repo(&parent);
    let package = parent.join("packages/app");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(package.join("x"), "x\n").unwrap();
    git(&parent, &["add", "-A"]);
    git(&parent, &["commit", "-qm", "two"]);
    let engine = Engine::in_memory(&tmp.path().join("data")).unwrap();
    let project = engine.add_project(&package).unwrap();
    let chat = engine
        .create_thread(&project.id, "t", Isolation::Worktree)
        .unwrap();
    let dir = engine.workdir(&chat).unwrap();
    assert!(dir.join("a.txt").is_file() && dir.join("packages/app/x").is_file());
    assert!(dir.join(".git").is_file());
}

/// Fails the worktree of `repo` once git has made it and its branch.
#[cfg(unix)]
fn refuse_checkout(repo: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let hook = repo.join(".git/hooks/post-checkout");
    std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
#[test]
fn a_failed_attempt_leaves_no_branch_of_its_own() {
    let shop = shop();
    refuse_checkout(&shop.root.join("packages/web"));
    let branches = |repo: &str| {
        git(
            &shop.root.join(repo),
            &["branch", "--format=%(refname:short)"],
        )
    };

    let made = shop
        .engine
        .create_thread(&shop.project.id, "t", Isolation::Worktree);

    assert!(made.is_err(), "{made:?}");
    for repo in ["api", "packages/web"] {
        assert_eq!(branches(repo), "main", "{repo}");
        assert_eq!(shop.worktrees(repo), 0, "{repo}");
    }
}

#[test]
fn a_folder_that_is_gone_is_made_again_on_its_branches() {
    let shop = shop();
    let (chat, dir) = shop.chat();
    let branch = chat.branch.clone().unwrap();
    std::fs::write(dir.join("api/mine.txt"), "mine\n").unwrap();
    git(&dir.join("api"), &["add", "-A"]);
    git(&dir.join("api"), &["commit", "-qm", "mine"]);
    // As a cleanup leaves it: the folder and the note of it are gone.
    std::fs::remove_dir_all(&dir).unwrap();
    shop.engine.forget_folder_worktree(&dir);
    assert!(shop.engine.restorable_worktree(&chat.id));

    shop.engine.restore_worktree(&chat.id).unwrap();

    assert!(dir.join("api/mine.txt").is_file());
    for repo in ["api", "packages/web"] {
        assert_eq!(git(&dir.join(repo), &["branch", "--show-current"]), branch);
    }
    assert!(dir.join("todo.txt").is_symlink());
    assert!(shop.engine.folder_worktree_of(&dir).is_some());
    shop.assert_originals();
}

#[test]
fn deleting_a_chat_with_work_in_one_repository_keeps_them_all() {
    let shop = shop();
    let (chat, dir) = shop.chat();
    std::fs::write(dir.join("packages/web/mine.txt"), "mine\n").unwrap();

    let kept = shop.engine.delete_thread(&chat.id, true).unwrap();

    assert!(!kept.is_empty());
    assert!(dir.join("packages/web/mine.txt").is_file());
    assert!(dir.join("api/a.txt").is_file());
    assert_eq!(
        (shop.worktrees("api"), shop.worktrees("packages/web")),
        (1, 1)
    );
}

#[cfg(unix)]
#[test]
fn the_boundary_is_never_written_through_a_link_to_the_project() {
    let shop = shop();
    let (_, dir) = shop.chat();
    std::fs::remove_dir_all(&dir).unwrap();
    link(&shop.root, &dir).unwrap();

    // Still the chat's folder, so still never a repository.
    assert!(shop.engine.is_folder_worktree(&dir));

    assert!(!shop.root.join(".git").exists());
}

#[test]
fn an_emptied_folder_is_cleaned_up_with_its_boundary() {
    let shop = shop();
    let (chat, dir) = shop.chat();
    for repo in ["api", "packages/web"] {
        let at = dir.join(repo);
        git(
            &shop.root.join(repo),
            &["worktree", "remove", at.to_str().unwrap()],
        );
    }
    for link in ["docs", "todo.txt", "packages/notes.md"] {
        unlink(&dir.join(link)).unwrap();
    }
    std::fs::remove_dir(dir.join("packages")).unwrap();
    assert!(is_folder_worktree_root(&dir));
    shop.engine.archive_thread(&chat.id, false).unwrap();

    let later = perihelion_core::now_ms() + 100 * 24 * 60 * 60 * 1000;
    let report = shop.engine.prune_unused_worktrees(&[], later).unwrap();

    assert!(!dir.exists(), "{report:?}");
    assert!(shop.engine.folder_worktree_of(&dir).is_none());
}
