//! Merging the base branch into a feature branch.

mod common;

use perihelion_git::{
    BaseMerge, Error, conflicted_files, files_with_conflict_markers, finish_merge, merge_base_in,
    merge_in_progress,
};

/// A repository on `feature`, branched from `main`, where both changed `README.md` when
/// `clash` is set.
fn diverged(clash: bool) -> Option<common::TestRepo> {
    let t = common::init_with_commit()?;
    t.git(&["checkout", "-q", "-b", "feature"]);
    t.write("feature.txt", "feature\n");
    if clash {
        t.write("README.md", "feature side\n");
    }
    t.commit_all("feature work");
    t.git(&["checkout", "-q", "main"]);
    t.write("main.txt", "main\n");
    if clash {
        t.write("README.md", "main side\n");
    }
    t.commit_all("main work");
    t.git(&["checkout", "-q", "feature"]);
    Some(t)
}

#[test]
fn a_clean_base_merges_in() {
    let Some(t) = diverged(false) else { return };
    match merge_base_in(&t.root, "main").unwrap() {
        BaseMerge::Merged { commit } => assert_eq!(commit, t.git(&["rev-parse", "HEAD"])),
        other => panic!("{other:?}"),
    }
    assert!(t.exists("main.txt"));
    assert!(!merge_in_progress(&t.root).unwrap());
    assert_eq!(merge_base_in(&t.root, "main").unwrap(), BaseMerge::UpToDate);
}

#[test]
fn conflicts_stay_for_the_agent_and_block_finishing() {
    let Some(t) = diverged(true) else { return };
    let conflicts = BaseMerge::Conflicts {
        files: vec!["README.md".to_owned()],
    };
    assert_eq!(merge_base_in(&t.root, "main").unwrap(), conflicts);
    assert!(merge_in_progress(&t.root).unwrap());
    assert_eq!(conflicted_files(&t.root).unwrap(), ["README.md"]);
    // Asking again reports the same merge instead of starting another.
    assert_eq!(merge_base_in(&t.root, "main").unwrap(), conflicts);
    assert!(matches!(finish_merge(&t.root), Err(Error::InvalidInput(_))));

    // Staging the file with its markers still left in doesn't count as resolved.
    t.git(&["add", "README.md"]);
    assert!(conflicted_files(&t.root).unwrap().is_empty());
    assert_eq!(files_with_conflict_markers(&t.root).unwrap(), ["README.md"]);
    assert!(matches!(finish_merge(&t.root), Err(Error::InvalidInput(_))));

    t.write("README.md", "both sides\n");
    let commit = finish_merge(&t.root).unwrap();
    assert_eq!(commit, t.git(&["rev-parse", "HEAD"]));
    assert!(!merge_in_progress(&t.root).unwrap());
    assert_eq!(t.git(&["rev-list", "--count", "HEAD^@"]), "3");
}

#[test]
fn a_merge_keeps_an_ignored_file_that_the_base_tracks() {
    let Some(t) = diverged(false) else { return };
    // The base changes a file this branch stopped tracking, and adds one it ignores.
    t.git(&["checkout", "-q", "main"]);
    t.write("new.env", "theirs\n");
    t.write("README.md", "theirs\n");
    t.commit_all("more main work");
    t.git(&["checkout", "-q", "feature"]);
    t.git(&["rm", "-q", "--cached", "README.md"]);
    t.write(".gitignore", "README.md\nnew.env\nbuilt\n");
    t.commit_all("stop tracking");
    for name in ["README.md", "new.env", "built"] {
        t.write(name, "mine\n");
    }
    let refused = merge_base_in(&t.root, "main").unwrap_err().to_string();
    assert_eq!(
        refused,
        "Files Git does not track are in the way: README.md, new.env. Move or rename them first."
    );
    for name in ["README.md", "new.env", "built"] {
        let kept = std::fs::read_to_string(t.root.join(name)).unwrap();
        assert_eq!(kept, "mine\n", "{name}");
    }
    assert!(!merge_in_progress(&t.root).unwrap());
}

#[test]
fn a_merge_keeps_ignored_files_where_the_base_swaps_files_and_folders() {
    let Some(t) = diverged(false) else { return };
    t.git(&["checkout", "-q", "main"]);
    t.write("built", "a file\n");
    t.write("cache/f", "in a folder\n");
    t.commit_all("a file and a folder");
    t.git(&["checkout", "-q", "feature"]);
    t.write(".gitignore", "built\ncache\n");
    t.commit_all("ignores them");
    t.write("built/x", "mine\n");
    t.write("cache", "mine\n");
    let refused = || merge_base_in(&t.root, "main").unwrap_err().to_string();
    assert_eq!(
        refused(),
        "Files Git does not track are in the way: built/x, cache. Move or rename them first."
    );
    assert!(t.exists("built/x") && t.root.join("cache").is_file());
    for file in 0..20 {
        t.write(&format!("built/{file}"), "mine\n");
    }
    assert!(refused().contains(" and 12 more. Move"), "{}", refused());
}

#[cfg(unix)]
#[test]
fn a_merge_goes_through_where_git_tracks_what_it_replaces() {
    let Some(t) = common::init_with_commit() else {
        return;
    };
    t.write("shared/f", "shared\n");
    std::os::unix::fs::symlink("shared", t.root.join("docs")).unwrap();
    t.write(".gitignore", "*.env\n");
    t.write("Local.env", "tracked all the same\n");
    t.git(&["add", "-f", "Local.env"]);
    t.commit_all("a link and an ignored name");
    t.git(&["checkout", "-q", "-b", "feature"]);
    t.write("feature.txt", "feature\n");
    t.commit_all("feature work");
    t.git(&["checkout", "-q", "main"]);
    std::fs::remove_file(t.root.join("docs")).unwrap();
    t.write("docs/f", "a folder now\n");
    t.git(&["mv", "-f", "Local.env", "local.env"]);
    t.commit_all("a folder for the link, another case for the name");
    t.git(&["checkout", "-q", "feature"]);
    let merged = merge_base_in(&t.root, "main").unwrap();
    assert!(matches!(merged, BaseMerge::Merged { .. }), "{merged:?}");
    assert!(!t.root.join("docs").is_symlink() && t.exists("docs/f"));
}

#[test]
fn a_merge_leaves_the_ignored_files_in_a_folder_that_becomes_a_submodule() {
    let Some(t) = diverged(false) else { return };
    t.write(".gitignore", "built\n");
    t.write("lib/a.c", "a\n");
    t.commit_all("a folder");
    t.git(&["checkout", "-q", "main"]);
    t.git(&["merge", "-q", "feature"]);
    t.git(&["rm", "-q", "-r", "lib"]);
    let commit = t.git(&["rev-parse", "HEAD"]);
    let link = format!("160000,{commit},lib");
    t.git(&["update-index", "--add", "--cacheinfo", &link]);
    t.git(&["commit", "-q", "-m", "a submodule"]);
    t.git(&["checkout", "-q", "feature"]);
    t.write("lib/built/o", "mine\n");
    let merged = merge_base_in(&t.root, "main").unwrap();
    assert!(matches!(merged, BaseMerge::Merged { .. }), "{merged:?}");
    assert!(t.exists("lib/built/o"));
}

#[test]
fn a_merge_keeps_an_ignored_file_among_much_else_that_changes() {
    let Some(t) = diverged(false) else { return };
    t.git(&["checkout", "-q", "main"]);
    for folder in 0..501 {
        t.write(&format!("a{folder}/f"), "in a folder\n");
    }
    t.write(".gitignore", "*.env\n");
    t.commit_all("folders");
    // A submodule that becomes a folder: Git tells of no name when one is in there.
    let commit = t.git(&["rev-parse", "HEAD"]);
    let link = format!("160000,{commit},lib");
    t.git(&["update-index", "--add", "--cacheinfo", &link]);
    t.git(&["commit", "-q", "-m", "a submodule"]);
    t.git(&["checkout", "-q", "feature"]);
    t.git(&["merge", "-q", "main"]);
    t.git(&["checkout", "-q", "main"]);
    t.git(&["rm", "-q", "-r", "--cached", "."]);
    for folder in 0..501 {
        std::fs::remove_dir_all(t.root.join(format!("a{folder}"))).unwrap();
        t.write(&format!("a{folder}"), "a file\n");
    }
    let _ = std::fs::remove_dir_all(t.root.join("lib"));
    t.write("lib/x.env", "theirs\n");
    t.write("new.env", "theirs\n");
    t.git(&["add", "-f", "."]);
    t.git(&["commit", "-q", "-m", "files for the folders"]);
    t.git(&["checkout", "-q", "feature"]);
    t.git(&["init", "-q", "lib"]);
    t.write("lib/x.env", "mine\n");
    t.write("new.env", "mine\n");
    let refused = merge_base_in(&t.root, "main").unwrap_err().to_string();
    assert!(refused.contains("in the way: new.env."), "{refused}");
    assert_eq!(
        std::fs::read_to_string(t.root.join("new.env")).unwrap(),
        "mine\n"
    );
}

#[test]
fn uncommitted_work_and_bad_names_are_refused() {
    let Some(t) = diverged(false) else { return };
    assert!(matches!(
        merge_base_in(&t.root, "--force"),
        Err(Error::InvalidInput(_))
    ));
    assert!(matches!(
        merge_base_in(&t.root, "nope"),
        Err(Error::InvalidInput(_))
    ));
    t.write("feature.txt", "changed\n");
    assert!(matches!(
        merge_base_in(&t.root, "main"),
        Err(Error::InvalidInput(_))
    ));
    assert!(matches!(finish_merge(&t.root), Err(Error::InvalidInput(_))));
}

#[cfg(unix)]
#[test]
fn a_fetch_in_the_background_opens_no_password_dialog() {
    use std::os::unix::fs::PermissionsExt as _;
    let Some(t) = common::init_with_commit() else {
        return;
    };
    let seen = t.path("seen");
    let helper = t.path("helper.sh");
    let script = format!(
        "#!/bin/sh\nprintf '%s|%s|%s' \"${{GIT_ASKPASS-unset}}\" \"${{SSH_ASKPASS-unset}}\" \
         \"$SSH_ASKPASS_REQUIRE\" > '{}'\nexit 1\n",
        seen.display()
    );
    std::fs::write(&helper, script).unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
    t.git(&["config", "protocol.ext.allow", "always"]);
    let url = format!("ext::{}", helper.display());
    t.git(&["remote", "add", "origin", &url]);
    assert!(perihelion_git::fetch_origin(&t.root).is_err());
    assert_eq!(std::fs::read_to_string(&seen).unwrap(), "||never");

    // One the user asked for keeps whatever can ask them.
    std::fs::remove_file(&seen).unwrap();
    assert!(perihelion_git::fetch_origin_asking(&t.root).is_err());
    let kept = |name: &str| std::env::var(name).unwrap_or_else(|_| "unset".to_owned());
    let asking = std::fs::read_to_string(&seen).unwrap();
    assert!(asking.ends_with(&format!(
        "|{}|{}",
        kept("SSH_ASKPASS"),
        std::env::var("SSH_ASKPASS_REQUIRE").unwrap_or_default()
    )));
    assert_ne!(asking, "||never");
}
