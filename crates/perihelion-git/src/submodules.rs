//! What lies below a worktree besides its own files. A linked worktree keeps
//! the repositories of its submodules in its own git folder, so removing it
//! removes them too: they may go only when everything in them is elsewhere.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use crate::error::{Error, Result};
use crate::git::Git;
use crate::safety::{
    UNFINISHED, WALK_LIMIT, git_dir, hidden, no_local_work, status, walk_for_repositories,
};

const ANOTHER: &str = "It holds another git repository.";
/// Submodules of one listing at most, as in T3 Code.
const DECLARED_MAX: usize = 32;

/// Why what lies below the worktree at `dir` keeps it: another repository, or
/// a submodule holding something that exists only there. `None` when its
/// filled submodules, if any, can go with it. An error means nothing is known.
pub fn held_below(dir: &Path) -> Result<Option<&'static str>> {
    let mut checkouts = Vec::new();
    if walk_for_repositories(dir, WALK_LIMIT, &mut checkouts)? {
        return Ok(Some(ANOTHER));
    }
    let modules = git_dir(dir)?.join("modules");
    let repositories = module_git_dirs(&modules)?;
    // Each `.git` file below must name one of those, and nothing else.
    let mut checked_out = HashMap::new();
    for folder in &checkouts {
        let Some(named) = named_git_dir(folder)? else {
            return Ok(Some(ANOTHER));
        };
        if !repositories.contains(&named) || checked_out.insert(named, folder).is_some() {
            return Ok(Some(ANOTHER));
        }
    }
    for repository in &repositories {
        let checkout = checked_out.get(repository).map(|folder| folder.as_path());
        if let Some(reason) = only_here(repository, checkout)? {
            return Ok(Some(reason));
        }
    }
    // Git looks at nothing in the folder of a submodule that is not filled.
    for folder in std::iter::once(dir).chain(checkouts.iter().map(PathBuf::as_path)) {
        for slot in gitlinks(folder)? {
            if slot.join(".git").symlink_metadata().is_err()
                && slot.symlink_metadata().is_ok_and(|meta| meta.is_dir())
                && std::fs::read_dir(&slot)?.next().is_some()
            {
                return Ok(Some("A folder where a submodule belongs holds files."));
            }
        }
    }
    Ok(None)
}

/// The filled submodules below the checkout at `dir`, nested ones too, that differ from what
/// their repository pins: they hold changes of their own, or are on another commit.
pub fn modified_submodules(dir: &Path) -> Result<Vec<PathBuf>> {
    let slots: Vec<PathBuf> = gitlinks(dir)?
        .into_iter()
        .filter(|slot| slot.join(".git").symlink_metadata().is_ok())
        .collect();
    if slots.is_empty() {
        return Ok(Vec::new());
    }
    // `status` of the crate compares trees, which a submodule with changes of its own matches.
    let changed = Git::new(
        dir,
        [
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            "--ignore-submodules=none",
            "--no-relative",
            "HEAD",
        ],
    )
    .run()?
    .raw_text();
    let mut found = Vec::new();
    for slot in slots {
        let listed = slot.strip_prefix(dir).ok().and_then(Path::to_str);
        if listed.is_some_and(|path| changed.split('\0').any(|changed| changed == path)) {
            let below = modified_submodules(&slot)?;
            found.push(slot);
            found.extend(below);
        }
    }
    Ok(found)
}

/// The filled submodules that the checkouts at `roots` declare in `.gitmodules`, nested ones
/// too and after their parent, each with the index of its root. Only a folder inside the
/// repository that declares it counts, and each folder once: the file is text from the
/// repository. Runs `git` only where there is a `.gitmodules` file, once per file.
pub fn declared_submodules(roots: &[PathBuf]) -> Vec<(usize, PathBuf)> {
    let mut seen: HashSet<PathBuf> = roots.iter().filter_map(|r| r.canonicalize().ok()).collect();
    let mut found = Vec::new();
    for (at, root) in roots.iter().enumerate() {
        let mut folders = vec![root.clone()];
        while let Some(folder) = folders.pop() {
            for slot in declared_in(&folder) {
                // One never initialized is an empty folder.
                if found.len() >= DECLARED_MAX || slot.join(".git").symlink_metadata().is_err() {
                    continue;
                }
                // A committed symlink on the way must not lead out of the repository.
                let (Ok(real), Ok(within)) = (slot.canonicalize(), folder.canonicalize()) else {
                    continue;
                };
                if real.starts_with(within) && seen.insert(real) {
                    folders.push(slot.clone());
                    found.push((at, slot));
                }
            }
        }
    }
    found
}

/// The submodule folders `.gitmodules` in `folder` names that stay inside it by their name.
fn declared_in(folder: &Path) -> Vec<PathBuf> {
    let file = folder.join(".gitmodules");
    // Never a link: it could have any file read.
    if !file.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
        return Vec::new();
    }
    let listed = Git::new(folder, ["config", "-z", "--file", ".gitmodules"])
        .args(&["--get-regexp", r"^submodule\..*\.path$"])
        .allow_exit(1)
        .run();
    let listed = match listed {
        Ok(listed) => listed.raw_text(),
        Err(error) => {
            log::warn!("couldn't read {}: {error}", file.display());
            return Vec::new();
        }
    };
    listed
        .split('\0')
        .filter_map(|entry| Some(Path::new(entry.split_once('\n')?.1)))
        .filter(|path| {
            let mut parts = path.components().peekable();
            parts.peek().is_some() && parts.all(|part| matches!(part, Component::Normal(_)))
        })
        .map(|path| folder.join(path))
        .collect()
}

/// Whether `dir` is the top folder of a repository of its own. Git walks past a `.git` that is
/// empty, and would then act on the repository around the folder.
pub fn is_checkout_root(dir: &Path) -> bool {
    let Ok(repo) = crate::Repo::discover(dir) else {
        return false;
    };
    matches!(
        (repo.root().canonicalize(), dir.canonicalize()),
        (Ok(root), Ok(dir)) if root == dir
    )
}

/// Whether the submodule at `dir` has no changes of its own and is at the commit that `rev` of
/// the repository at `within` pins: then it is as it was at `rev`.
pub fn is_at_pin(dir: &Path, within: &Path, rev: &str) -> Result<bool> {
    let Ok(path) = dir.strip_prefix(within) else {
        return Ok(false);
    };
    let pinned = Git::new(within, ["rev-parse", "--verify", "--quiet"])
        .arg(format!("{rev}:{}", path.to_string_lossy()))
        .allow_exit(1)
        .run()?
        .text();
    // Its own submodules are judged by themselves.
    Ok(
        crate::git::head_sha(dir)?.is_some_and(|head| head == pinned)
            && status(dir, &["--untracked-files=all", "--ignore-submodules=all"])?.is_empty(),
    )
}

/// The filled submodules of the checkout at `dir`, nested ones too.
pub(crate) fn submodule_checkouts(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for slot in gitlinks(dir)? {
        if slot.join(".git").symlink_metadata().is_ok() {
            found.extend(submodule_checkouts(&slot)?);
            found.push(slot);
        }
    }
    Ok(found)
}

/// Empties the filled submodules of the worktree at `dir` and drops their
/// repositories, so that `git worktree remove` takes it without `--force`.
/// `git submodule deinit` is not used: it unregisters them in the config every
/// worktree shares, the main checkout's too.
///
/// # Errors
/// When anything below exists only there, or git has the worktree locked.
pub(crate) fn clear_submodules(dir: &Path) -> Result<()> {
    let git = git_dir(dir)?;
    let modules = git.join("modules");
    if !modules.try_exists()? {
        return Ok(());
    }
    // The same checks again, right before anything goes.
    if git.join("locked").try_exists()? || !no_local_work(dir)? {
        return Err(Error::InvalidInput(format!(
            "{} holds work that exists only there, or is locked",
            dir.display()
        )));
    }
    for slot in gitlinks(dir)? {
        if slot.join(".git").symlink_metadata().is_ok() {
            // An empty folder is how git has a submodule that is not filled.
            std::fs::remove_dir_all(&slot)?;
            std::fs::create_dir(&slot)?;
        }
    }
    std::fs::remove_dir_all(&modules)?;
    Ok(())
}

/// Where `dir`'s index expects submodules.
fn gitlinks(dir: &Path) -> Result<Vec<PathBuf>> {
    gitlinks_in(dir, &Git::new(dir, ["ls-files", "-s", "-z"]).run()?.stdout)
}

/// The submodule folders in the output of `ls-files -s -z`.
pub(crate) fn gitlinks_in(dir: &Path, listed: &[u8]) -> Result<Vec<PathBuf>> {
    listed
        .split(|byte| *byte == 0)
        // `160000 <oid> <stage>\t<path>` is a submodule.
        .filter(|entry| entry.starts_with(b"160000 "))
        .map(|entry| {
            let entry = std::str::from_utf8(entry)
                .map_err(|_| Error::Parse("a submodule path is not UTF-8".to_owned()))?;
            let (_, path) = entry
                .split_once('\t')
                .ok_or_else(|| Error::Parse(format!("not an index entry: {entry:?}")))?;
            Ok(dir.join(path))
        })
        .collect()
}

/// The repositories below `modules`, the nested ones of each included. A name
/// with a slash puts one a folder deeper.
fn module_git_dirs(modules: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut folders = match modules.canonicalize() {
        Ok(modules) => vec![modules],
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(found),
        Err(error) => return Err(error.into()),
    };
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder)? {
            let entry = entry?;
            let path = entry.path();
            if !entry.file_type()?.is_dir() {
                return Err(Error::Parse(format!(
                    "{} is not a submodule's repository",
                    path.display()
                )));
            }
            if path.join("HEAD").try_exists()? {
                if path.join("modules").try_exists()? {
                    folders.push(path.join("modules"));
                }
                found.push(path);
            } else {
                folders.push(path);
            }
        }
    }
    Ok(found)
}

/// The git folder the `.git` file in `folder` names.
fn named_git_dir(folder: &Path) -> Result<Option<PathBuf>> {
    let text = std::fs::read_to_string(folder.join(".git"))?;
    let Some(path) = text.trim().strip_prefix("gitdir: ") else {
        return Ok(None);
    };
    Ok(folder.join(path).canonicalize().ok())
}

/// What the submodule repository at `repository`, checked out at `checkout` if
/// it is, holds that exists nowhere else.
fn only_here(repository: &Path, checkout: Option<&Path>) -> Result<Option<&'static str>> {
    for name in UNFINISHED {
        if repository.join(name).try_exists()? {
            return Ok(Some("A merge or rebase is not finished in a submodule."));
        }
    }
    let others = repository.join("worktrees");
    if others.try_exists()? && std::fs::read_dir(others)?.next().is_some() {
        return Ok(Some("A submodule has worktrees of its own."));
    }
    // Without a checkout `core.worktree` can name a folder that is gone.
    let git = |args: &[&str]| {
        Git::new(repository, ["--git-dir=.", "--work-tree=."])
            .args(args)
            .allow_exit(1)
            .run()
    };
    if git(&["rev-parse", "--verify", "--quiet", "refs/stash"])?.code == 0 {
        return Ok(Some("A submodule has a stash."));
    }
    if !repository.join("logs/HEAD").try_exists()? {
        return Ok(Some("A submodule keeps no record of its earlier commits."));
    }
    // The reflog too: a commit `git submodule update` left behind, or one of a
    // deleted branch, is in no ref, and its objects go with the repository.
    // `--`: in the git folder `HEAD` is also a file.
    let ahead = git(&[
        "rev-list",
        "--count",
        // The snapshots for rewinding are the app's own.
        "--exclude=refs/perihelion/*",
        "--exclude=refs/tempa/*",
        "--all",
        "--reflog",
        "HEAD",
        "--not",
        "--remotes",
        "--",
    ])?;
    if ahead.code != 0 || ahead.text() != "0" {
        return Ok(Some("A submodule has commits that are on no remote."));
    }
    let changed = match checkout {
        Some(dir) => {
            if hidden(dir)? {
                return Ok(Some(
                    "A submodule has files marked assume-unchanged or skip-worktree.",
                ));
            }
            !status(dir, &["--untracked-files=all"])?.is_empty()
        }
        // What is staged is in its index alone.
        None => git(&["diff-index", "--cached", "--quiet", "HEAD", "--"])?.code != 0,
    };
    Ok(changed.then_some("A submodule has uncommitted changes."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Repo, init_submodules, is_removable, worktree_safety};

    fn git(dir: &Path, args: &[&str]) {
        Git::new(dir, args)
            .config("user.name=t")
            .config("user.email=t@example.com")
            .config("protocol.file.allow=always")
            .run()
            .unwrap();
    }

    fn repo(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("file"), "a").unwrap();
        std::fs::write(dir.join(".gitignore"), "*.log\n").unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", "init"]);
    }

    fn add(into: &Path, from: &Path, name: &str) {
        git(
            into,
            &["submodule", "add", "-q", from.to_str().unwrap(), name],
        );
        git(into, &["commit", "-q", "-m", "submodule"]);
    }

    /// A repository with `libs/mid`, which holds `leaf`.
    fn project(tmp: &Path) -> PathBuf {
        let (leaf, mid, root) = (tmp.join("leaf"), tmp.join("mid"), tmp.join("root"));
        repo(&leaf);
        repo(&mid);
        add(&mid, &leaf, "leaf");
        repo(&root);
        add(&root, &mid, "libs/mid");
        git(&root, &["submodule", "update", "-q", "--init"]);
        root
    }

    fn worktree(root: &Path, name: &str) -> PathBuf {
        let dir = root.parent().unwrap().join(name);
        let repo = Repo::discover(root).unwrap();
        repo.create_worktree(&dir, name, None).unwrap();
        init_submodules(&dir, true).unwrap();
        dir
    }

    #[test]
    fn filled_submodules_go_with_their_worktree_and_stay_registered() {
        let tmp = tempfile::tempdir().unwrap();
        let root = project(tmp.path());
        let dir = worktree(&root, "clean");
        assert!(dir.join("libs/mid/leaf/file").exists());
        // The app's own snapshots are no commits of the user's.
        crate::create_checkpoint(&dir.join("libs/mid"), "run-1 t").unwrap();
        assert_eq!(held_below(&dir).unwrap(), None);
        assert!(is_removable(&dir).unwrap());
        Repo::discover(&root)
            .unwrap()
            .remove_worktree(&dir, false)
            .unwrap();
        assert!(!dir.exists());
        // The main checkout's submodule is untouched.
        git(&root, &["config", "--get", "submodule.libs/mid.url"]);
        assert!(root.join("libs/mid/file").exists());
    }

    /// A name, and what is done in the worktree.
    type Case = (&'static str, fn(&Path));

    #[test]
    fn a_submodule_holding_the_only_copy_of_anything_keeps_the_worktree() {
        let tmp = tempfile::tempdir().unwrap();
        let root = project(tmp.path());
        let cases: [Case; 12] = [
            ("untracked", |dir| {
                std::fs::write(dir.join("libs/mid/leaf/note"), "n").unwrap();
            }),
            ("branch", |dir| {
                let mid = dir.join("libs/mid");
                git(&mid, &["checkout", "-q", "-b", "work"]);
                git(&mid, &["commit", "-q", "--allow-empty", "-m", "only here"]);
                git(&mid, &["checkout", "-q", "--detach", "origin/main"]);
            }),
            ("left behind", |dir| {
                let mid = dir.join("libs/mid");
                git(&mid, &["commit", "-q", "--allow-empty", "-m", "only here"]);
                git(dir, &["submodule", "update", "-q"]);
            }),
            ("no reflog", |dir| {
                let mid = dir.join("libs/mid");
                git(&mid, &["config", "core.logAllRefUpdates", "false"]);
                git(&mid, &["reflog", "delete", "--rewrite", "HEAD@{0}"]);
                let logs = git_dir(&mid).unwrap().join("logs");
                std::fs::remove_dir_all(logs).unwrap();
                git(&mid, &["commit", "-q", "--allow-empty", "-m", "only here"]);
                git(dir, &["submodule", "update", "-q"]);
            }),
            ("deleted branch", |dir| {
                let leaf = dir.join("libs/mid/leaf");
                git(&leaf, &["checkout", "-q", "-b", "work"]);
                git(&leaf, &["commit", "-q", "--allow-empty", "-m", "only here"]);
                git(&leaf, &["checkout", "-q", "--detach", "origin/main"]);
                git(&leaf, &["branch", "-q", "-D", "work"]);
            }),
            ("tag", |dir| {
                let leaf = dir.join("libs/mid/leaf");
                git(&leaf, &["commit", "-q", "--allow-empty", "-m", "only here"]);
                git(&leaf, &["tag", "kept"]);
                git(&leaf, &["checkout", "-q", "--detach", "origin/main"]);
            }),
            ("stash", |dir| {
                let mid = dir.join("libs/mid");
                std::fs::write(mid.join("file"), "changed").unwrap();
                git(&mid, &["stash", "push", "-q"]);
            }),
            ("hidden", |dir| {
                let mid = dir.join("libs/mid");
                git(&mid, &["update-index", "--assume-unchanged", "file"]);
                std::fs::write(mid.join("file"), "changed").unwrap();
            }),
            ("not filled", |dir| {
                let leaf = dir.join("libs/mid/leaf");
                git(
                    &dir.join("libs/mid"),
                    &["submodule", "deinit", "-q", "leaf"],
                );
                std::fs::write(leaf.join("note"), "n").unwrap();
            }),
            ("inactive", |dir| {
                let mid = dir.join("libs/mid");
                let leaf = mid.join("leaf");
                git(&leaf, &["checkout", "-q", "-b", "work"]);
                git(&leaf, &["commit", "-q", "--allow-empty", "-m", "only here"]);
                git(&leaf, &["checkout", "-q", "--detach", "origin/main"]);
                git(&mid, &["submodule", "deinit", "-q", "-f", "leaf"]);
            }),
            ("nested repository", |dir| {
                repo(&dir.join("libs/mid/scratch.log"));
            }),
            ("extra worktree", |dir| {
                let other = dir.parent().unwrap().join("elsewhere");
                let mid = dir.join("libs/mid");
                git(
                    &mid,
                    &["worktree", "add", "-q", "--detach", other.to_str().unwrap()],
                );
            }),
        ];
        let repo = Repo::discover(&root).unwrap();
        for (name, change) in cases {
            let dir = worktree(&root, &name.replace(' ', "-"));
            change(&dir);
            assert!(!is_removable(&dir).unwrap(), "{name}");
            assert!(repo.remove_worktree(&dir, false).is_err(), "{name}");
            assert!(dir.join("libs/mid/file").exists(), "{name}");
        }
    }

    #[test]
    fn only_folders_inside_the_repository_are_submodules_of_it() {
        let tmp = tempfile::tempdir().unwrap();
        let root = project(tmp.path()).canonicalize().unwrap();
        git(
            &root,
            &["submodule", "update", "-q", "--init", "--recursive"],
        );
        let (mid, leaf) = (root.join("libs/mid"), root.join("libs/mid/leaf"));
        let roots = std::slice::from_ref(&root);
        let found = vec![(0, mid.clone()), (0, leaf.clone())];
        assert_eq!(declared_submodules(roots), found);

        // A repository beside this one, named in every way that leads out of it.
        let outside = tmp.path().join("outside");
        repo(&outside);
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        std::fs::create_dir(root.join("plain")).unwrap();
        let mut listed = std::fs::read_to_string(root.join(".gitmodules")).unwrap();
        let absolute = outside.to_str().unwrap();
        for (n, path) in ["../outside", absolute, "link", "plain", "libs/mid/", "."]
            .iter()
            .enumerate()
        {
            listed.push_str(&format!("[submodule \"n{n}\"]\n\tpath = {path}\n"));
        }
        std::fs::write(root.join(".gitmodules"), listed).unwrap();
        assert_eq!(declared_submodules(roots), found);
        // A folder that is a root itself is not listed a second time.
        assert_eq!(declared_submodules(&[root.clone(), mid]), [(1, leaf)]);
        // A committed link must not have a file outside read.
        let elsewhere = tmp.path().join("listed");
        std::fs::rename(root.join(".gitmodules"), &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, root.join(".gitmodules")).unwrap();
        assert_eq!(declared_submodules(std::slice::from_ref(&root)), []);
        assert!(!is_checkout_root(&outside.join("missing")));
    }

    #[test]
    fn a_submodule_with_a_broken_git_file_stops_no_snapshot() {
        let tmp = tempfile::tempdir().unwrap();
        let root = project(tmp.path());
        let mid = root.join("libs/mid");
        for broken in [Some("gitdir: /nonexistent\n"), None] {
            std::fs::remove_file(mid.join(".git"))
                .or_else(|_| std::fs::remove_dir(mid.join(".git")))
                .unwrap();
            match broken {
                Some(text) => std::fs::write(mid.join(".git"), text).unwrap(),
                None => std::fs::create_dir(mid.join(".git")).unwrap(),
            }
            std::fs::write(root.join("file"), "changed").unwrap();
            let checkpoint = crate::create_checkpoint(&root, &format!("{broken:?}")).unwrap();
            let pin = format!("{}:libs/mid", checkpoint.id);
            let pinned = Git::new(&root, ["rev-parse", &pin]).run().unwrap().text();
            let staged = Git::new(&root, ["rev-parse", ":libs/mid"]).run().unwrap();
            assert_eq!(pinned, staged.text());
            std::fs::write(root.join("file"), "later").unwrap();
            assert_eq!(
                crate::restore_checkpoint(&root, &checkpoint.id).unwrap(),
                Vec::<PathBuf>::new()
            );
            assert_eq!(
                std::fs::read_to_string(root.join("file")).unwrap(),
                "changed"
            );
            assert!(!is_checkout_root(&mid));
        }
    }

    #[test]
    fn a_broken_submodule_in_a_submodule_stops_no_snapshot() {
        let tmp = tempfile::tempdir().unwrap();
        let root = project(tmp.path());
        let mid = root.join("libs/mid");
        git(
            &root,
            &["submodule", "update", "-q", "--init", "--recursive"],
        );
        std::fs::write(mid.join("leaf/.git"), "gitdir: /nonexistent\n").unwrap();
        std::fs::write(root.join("file"), "changed").unwrap();
        for moved in [false, true] {
            if moved {
                git(&mid, &["commit", "-q", "--allow-empty", "-m", "moved"]);
            }
            let head = Git::new(&mid, ["rev-parse", "HEAD"]).run().unwrap().text();
            // A repository can ask for the look inside by name.
            for ignore in ["dirty", "none", "untracked"] {
                let key = "submodule.libs/mid.ignore";
                git(&root, &["config", "--replace-all", key, ignore]);
                let key = "submodule.leaf.ignore";
                git(&mid, &["config", "--replace-all", key, ignore]);
                let checkpoint = crate::create_checkpoint(&root, ignore).unwrap();
                let at = |path: &str| format!("{}:{path}", checkpoint.id);
                let pinned = Git::new(&root, ["rev-parse", &at("libs/mid")]).run();
                assert_eq!(pinned.unwrap().text(), head, "{ignore:?}");
                let file = Git::new(&root, ["show", &at("file")]).run();
                assert_eq!(file.unwrap().text(), "changed");
            }
        }
    }

    #[test]
    fn a_submodule_amid_a_rebase_or_without_a_commit_stops_no_snapshot() {
        let tmp = tempfile::tempdir().unwrap();
        let root = project(tmp.path());
        let mid = root.join("libs/mid");
        git(&mid, &["checkout", "-q", "-b", "other"]);
        std::fs::write(mid.join("file"), "other").unwrap();
        git(&mid, &["commit", "-q", "-am", "other"]);
        git(&mid, &["checkout", "-q", "main"]);
        std::fs::write(mid.join("file"), "main").unwrap();
        git(&mid, &["commit", "-q", "-am", "main"]);
        assert!(
            Git::new(&mid, ["rebase", "-q", "other"])
                .config("user.name=t")
                .config("user.email=t@example.com")
                .run()
                .is_err()
        );
        crate::create_checkpoint(&mid, "rebase").unwrap();
        crate::create_checkpoint(&root, "rebase").unwrap();

        std::fs::remove_file(mid.join(".git")).unwrap();
        git(&mid, &["init", "-q"]);
        crate::create_checkpoint(&mid, "unborn").unwrap();
        crate::create_checkpoint(&root, "unborn").unwrap();
    }

    #[test]
    fn ignored_files_of_a_submodule_count_as_the_worktrees() {
        let tmp = tempfile::tempdir().unwrap();
        let root = project(tmp.path());
        let dir = worktree(&root, "logs");
        assert!(!worktree_safety(&dir, "main").unwrap().ignored);
        std::fs::write(dir.join("libs/mid/leaf/run.log"), "x").unwrap();
        assert!(worktree_safety(&dir, "main").unwrap().ignored);
    }
}
