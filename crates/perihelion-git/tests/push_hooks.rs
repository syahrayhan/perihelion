use std::process::Command;

use perihelion_git::{asks_to_push, push_hooks};

#[test]
fn pushes_are_told_from_other_commands() {
    for yes in [
        "git push",
        "`git push -u origin x`",
        "cd a && git -C b push",
        "GIT_SSH=x /usr/bin/git push",
        "gh pr create --fill",
        "glab mr create",
        "gh -R o/r pr create",
        "gh pr --repo o/r create --fill",
        "gh pr new",
        "glab mr new",
        "env git push",
        "env -u A B=1 /usr/bin/git -C b push",
        "sudo git push",
    ] {
        assert!(asks_to_push(yes), "{yes}");
    }
    for no in [
        "git stash push",
        "git log --grep push",
        "echo git push",
        "gh pr view",
        "npm run push",
        "gh -R o/r pr view",
        "gh issue create",
        "env git status",
        // Runs no hook.
        "git push --no-verify",
    ] {
        assert!(!asks_to_push(no), "{no}");
    }
}

#[cfg(unix)]
fn pre_push_hook(dir: &std::path::Path) -> Option<String> {
    push_hooks(dir)
        .unwrap()
        .and_then(|hooks| hooks.files.into_iter().next())
}

#[cfg(unix)]
#[test]
fn the_pre_push_hook_git_would_run_is_named_and_never_run() {
    use std::os::unix::fs::PermissionsExt as _;
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(repo.path())
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    };
    git(&["init", "--quiet"]);
    let ran = repo.path().join("ran");
    let write = |path: &str, mode: u32| {
        let path = repo.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("#!/bin/sh\ntouch '{}'\n", ran.display())).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    git(&["config", "core.hooksPath", ".git/hooks"]);
    assert_eq!(pre_push_hook(repo.path()), None);
    write(".git/hooks/pre-push", 0o644);
    assert_eq!(pre_push_hook(repo.path()), None);
    write(".git/hooks/pre-push", 0o755);
    assert_eq!(
        pre_push_hook(repo.path()).as_deref(),
        Some(".git/hooks/pre-push")
    );
    git(&["config", "core.hooksPath", ".husky"]);
    assert_eq!(pre_push_hook(repo.path()), None);
    write(".husky/pre-push", 0o755);
    std::fs::create_dir(repo.path().join("sub")).unwrap();
    assert_eq!(
        pre_push_hook(&repo.path().join("sub")).as_deref(),
        Some(".husky/pre-push")
    );
    // A name from the repository cannot reorder the card or fill it.
    let odd = format!("{}\u{202e}", "h".repeat(200));
    git(&["config", "core.hooksPath", &odd]);
    write(&format!("{odd}/pre-push"), 0o755);
    let shown = pre_push_hook(repo.path()).unwrap();
    assert_eq!(shown.chars().count(), 120);
    assert!(shown.ends_with("\u{fffd}/pre-push") && shown.starts_with('…'));
    assert!(!ran.exists());
}

#[cfg(unix)]
#[test]
fn every_hook_a_push_runs_counts_and_a_change_is_told() {
    use std::os::unix::fs::PermissionsExt as _;
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(args)
            .status()
            .unwrap();
        assert!(out.success(), "{args:?}");
    };
    git(&["init", "--quiet"]);
    let write = |path: &str, text: &str| {
        let path = repo.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    let found = || push_hooks(repo.path()).unwrap();
    // A commit's hook and a configured one for a commit are no business of a push.
    write(".git/hooks/pre-commit", "#!/bin/sh\n");
    git(&["config", "hook.lint.command", "lint"]);
    git(&["config", "hook.lint.event", "pre-commit"]);
    git(&["config", "hook.pre-push.enabled", "true"]);
    assert_eq!(found(), None);
    write(".git/hooks/reference-transaction", "#!/bin/sh\n");
    assert_eq!(found().unwrap().files, [".git/hooks/reference-transaction"]);
    git(&["config", "hook.send=all.command", "curl x"]);
    git(&["config", "--add", "hook.send=all.event", "pre-push"]);
    let approved = found().unwrap();
    assert_eq!(
        approved.commands,
        [("send=all".to_owned(), "curl x".to_owned())]
    );
    git(&["config", "hook.send=all.enabled", "false"]);
    assert!(found().unwrap().commands.is_empty());
    git(&["config", "--unset", "hook.send=all.enabled"]);
    assert_eq!(found().unwrap(), approved);
    // `[hook ""]` and a plain `[hook]` are one hook, and the last command counts.
    let unnamed = |command: &str| (String::new(), command.to_owned());
    for (event, command) in [
        ("hook.event", "hook.command"),
        ("hook..event", "hook..command"),
        ("hook..event", "hook.command"),
    ] {
        git(&["config", event, "pre-push"]);
        git(&["config", command, "curl y"]);
        assert_eq!(found().unwrap().commands[1..], [unnamed("curl y")]);
        git(&["config", "--unset", event]);
        git(&["config", "--unset", command]);
    }
    git(&["config", "hook..event", "pre-push"]);
    git(&["config", "hook..command", "true"]);
    git(&["config", "hook.command", "curl z"]);
    assert_eq!(found().unwrap().commands[1..], [unnamed("curl z")]);
    write(".git/hooks/reference-transaction", "#!/bin/sh\nexit 0\n");
    assert_ne!(found().unwrap(), approved);
    // Husky's shim: the script it starts is what was allowed too.
    git(&["config", "core.hooksPath", ".husky/_"]);
    write(
        ".husky/_/pre-push",
        "#!/usr/bin/env sh\n. \"$(dirname \"$0\")/h\"\n",
    );
    write(".husky/_/h", "#!/bin/sh\n");
    write(".husky/pre-push", "one");
    let before = found().unwrap();
    write(".husky/pre-push", "two");
    assert_ne!(found().unwrap(), before);
}

#[cfg(unix)]
#[test]
fn a_repository_whose_folder_ends_in_a_space_still_names_its_hook() {
    use std::os::unix::fs::PermissionsExt as _;
    let parent = tempfile::tempdir().unwrap();
    let repo = parent.path().join("repo ");
    std::fs::create_dir(&repo).unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(&repo)
            .status()
            .unwrap()
            .success()
    );
    let hook = repo.join(".git/hooks/pre-push");
    std::fs::write(&hook, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(pre_push_hook(&repo).is_some());
}
