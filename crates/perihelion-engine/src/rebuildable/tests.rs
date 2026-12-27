use std::process::Command;

use super::*;

fn git(dir: &Path, args: &[&str]) {
    let done = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(done.status.success(), "{args:?}: {done:?}");
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn repository(ignore: &str) -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap().join("repo");
    fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q"]);
    write(&root.join(".gitignore"), ignore);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "one"]);
    (tmp, root)
}

fn tag(folder: &Path) {
    write(
        &folder.join(CACHE_TAG),
        "Signature: 8a477f597d28d172789f06886806bc55\n",
    );
}

/// The names found, relative to `root`.
fn found(root: &Path, keep: KeepWhen) -> Vec<Vec<String>> {
    folders(root, keep)
        .into_iter()
        .map(|group| {
            group
                .iter()
                .map(|folder| {
                    folder
                        .strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect()
        })
        .collect()
}

#[test]
fn only_ignored_packages_and_tagged_caches_named_by_a_rule_may_go() {
    let (_tmp, root) = repository(
        "node_modules/\ntarget/\n.env\nbuild/\nvendor/*\nclone/\nkept/\n!kept/\nlone/*.log\n",
    );
    write(&root.join("node_modules/a/index.js"), "x");
    write(&root.join("web/node_modules/b.js"), "x");
    tag(&root.join("target"));
    write(&root.join("target/debug/app"), "x");
    // Untagged, so it may be handmade.
    write(&root.join("build/out"), "x");
    // A rule for its contents only.
    tag(&root.join("vendor"));
    write(&root.join("vendor/lib"), "x");
    // Everything inside happens to be ignored, the folder itself is not.
    tag(&root.join("lone"));
    write(&root.join("lone/a.log"), "x");
    // A repository inside.
    tag(&root.join("clone"));
    fs::create_dir_all(root.join("clone/inner")).unwrap();
    git(&root.join("clone/inner"), &["init", "-q"]);
    write(&root.join(".env"), "SECRET=1");

    assert_eq!(
        found(&root, KeepWhen::UncommittedChanges),
        [
            vec!["node_modules".to_owned(), "web/node_modules".to_owned()],
            vec!["target".to_owned()],
        ]
    );
    assert_eq!(
        found(&root, KeepWhen::AnyLocalFiles),
        [vec![
            "node_modules".to_owned(),
            "web/node_modules".to_owned()
        ]]
    );
    // A tag that is not the signature does not count.
    write(&root.join("target/CACHEDIR.TAG"), "Signature: nope");
    assert_eq!(found(&root, KeepWhen::UncommittedChanges).len(), 1);
}

#[test]
fn a_folder_with_a_tracked_file_in_head_stays() {
    let (_tmp, root) = repository("cache/\n");
    tag(&root.join("cache"));
    write(&root.join("cache/tracked"), "x");
    git(&root, &["add", "-f", "cache/tracked"]);
    git(&root, &["commit", "-qm", "two"]);
    git(&root, &["rm", "-q", "--cached", "cache/tracked"]);
    assert!(found(&root, KeepWhen::UncommittedChanges).is_empty());
}

#[cfg(unix)]
#[test]
fn deleting_follows_no_link_and_keeps_the_rest_of_the_worktree() {
    use std::os::unix::fs::symlink;
    let (tmp, root) = repository("node_modules/\ntarget/\n.env\nlinked/\n");
    let outside = tmp.path().join("outside");
    write(&outside.join("node_modules/precious"), "x");
    write(&root.join(".env"), "SECRET=1");
    write(&root.join("node_modules/a/index.js"), "x");
    symlink(&outside, root.join("node_modules/out")).unwrap();
    // A linked folder is not listed as one.
    symlink(&outside, root.join("linked")).unwrap();
    tag(&root.join("target"));
    write(&root.join("target/debug/app"), "x");

    let (chosen, bytes) = worth(&root, KeepWhen::UncommittedChanges, 1);
    assert_eq!(chosen, [root.join("node_modules"), root.join("target")]);
    assert!(bytes > 0);
    assert!(
        remove(std::slice::from_ref(&root), &chosen)
            .failed
            .is_none()
    );
    assert!(!root.join("node_modules").exists() && !root.join("target").exists());
    assert!(outside.join("node_modules/precious").exists());
    assert!(root.join(".env").exists() && root.join(".gitignore").exists());
}

#[cfg(unix)]
#[test]
fn a_folder_swapped_for_a_link_or_holding_a_clone_is_left_as_it_was() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let (first, second) = (root.join("first"), root.join("second"));
    write(&first.join("a"), "x");
    write(&root.join("elsewhere/precious"), "x");
    symlink(root.join("elsewhere"), &second).unwrap();
    let roots = std::slice::from_ref(&root);
    assert!(remove(roots, &[first.clone(), second]).failed.is_some());
    assert!(first.join("a").exists() && root.join("elsewhere/precious").exists());
    assert!(!cut_short(&first));

    fs::create_dir_all(first.join("cloned")).unwrap();
    git(&first.join("cloned"), &["init", "-q"]);
    assert!(remove(roots, std::slice::from_ref(&first)).failed.is_some());
    assert!(first.join("a").exists() && first.join("cloned/.git").is_dir());
    assert!(!cut_short(&first));
}

#[test]
fn small_folders_stay_unless_a_delete_was_cut_short() {
    let (_tmp, root) = repository("node_modules/\n");
    write(&root.join("node_modules/a"), "x");
    assert!(
        worth(&root, KeepWhen::UncommittedChanges, MIN_BYTES)
            .0
            .is_empty()
    );
    write(&root.join("node_modules/.removing-old/b"), "x");
    let (chosen, _) = worth(&root, KeepWhen::UncommittedChanges, MIN_BYTES);
    assert_eq!(chosen, [root.join("node_modules")]);
}

#[cfg(unix)]
#[test]
fn a_disk_mounted_at_or_above_an_ignored_folder_is_left_alone() {
    let (_tmp, root) = repository("node_modules/\ntarget/\n");
    write(&root.join("node_modules/a"), "x");
    write(&root.join("web/node_modules/b"), "x");
    tag(&root.join("target"));
    // Another disk mounted at `node_modules`, and one at `web`.
    let device = |path: &Path| {
        let other = [root.join("node_modules"), root.join("web")];
        Ok(u64::from(other.iter().any(|mount| path.starts_with(mount))))
    };
    assert_eq!(
        folders_on(&root, KeepWhen::UncommittedChanges, &device),
        [vec![root.join("target")]]
    );
    // Mounted after the folders were found: nothing moves.
    for mounted in ["node_modules", "web/node_modules"] {
        let chosen = [root.join("target"), root.join(mounted)];
        let roots = std::slice::from_ref(&root);
        assert!(remove_on(roots, &chosen, &device).failed.is_some());
        assert!(root.join(mounted).exists() && root.join("target").exists());
    }
}

#[test]
fn what_pnpm_cloned_from_a_store_on_this_disk_counts_nothing() {
    let (tmp, root) = repository("node_modules/\n");
    let modules = root.join("node_modules");
    let store = tmp.path().canonicalize().unwrap().join("store");
    fs::create_dir_all(&store).unwrap();
    write(&modules.join(".pnpm/a/index.js"), &"x".repeat(1 << 20));
    write(&modules.join("own/index.js"), "x");
    let all = freed(&modules);
    assert!(all > 1 << 20);
    let manifest = |text: String| write(&modules.join(".modules.yaml"), &text);
    let rest = || all - (1 << 20) / 2;

    let path = store.to_string_lossy();
    manifest(serde_json::json!({"storeDir": path, "virtualStoreDir": ".pnpm"}).to_string());
    assert!(freed(&modules) < rest());
    assert!(
        worth(&root, KeepWhen::UncommittedChanges, 1 << 19)
            .0
            .is_empty()
    );
    // The YAML of older versions, without the default folder.
    manifest(format!("layoutVersion: 5\nstoreDir: '{path}'\n"));
    assert!(freed(&modules) < rest());
    // A store that is named but not on one line is taken to be shared.
    for store in [format!(">-\n  {path}"), format!("\n  {path}")] {
        manifest(format!("storeDir: {store}\nvirtualStoreDir: .pnpm\n"));
        assert!(freed(&modules) < rest(), "{store}");
    }
    manifest(format!("storeDir: '{path}'\n"));
    // A store on another disk is copied from, so it all counts.
    let device = |path: &Path| Ok(u64::from(path.starts_with(&store)));
    assert_eq!(shared_store(&modules, &device), None);
    // Broken, missing a store, or a network path: it all counts.
    for text in ["{", "virtualStoreDir: .pnpm", "storeDir: //host/share"] {
        manifest(text.to_owned());
        assert!(freed(&modules) >= all, "{text}");
    }
}
