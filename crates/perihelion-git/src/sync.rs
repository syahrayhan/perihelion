//! Bringing a feature branch up to date with its base: merge the base in, list what
//! conflicts, and finish the merge once the conflicts are resolved.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use crate::git::{Git, NETWORK_TIMEOUT, absolute, head_branch, head_sha};
use crate::{Error, Result};

/// What merging the base branch in did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BaseMerge {
    /// The branch already had everything the base has.
    UpToDate,
    /// The base merged in cleanly; the new merge commit.
    Merged { commit: String },
    /// The merge stopped on conflicts in these files and is still in progress.
    Conflicts { files: Vec<String> },
}

/// No deadline short of this: killing git mid-checkout strands a half-updated tree.
const PULL_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// What [`pull`] did to the checked-out branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pulled {
    /// False when the branch already had everything its upstream has.
    pub moved: bool,
    pub branch: String,
    pub upstream: String,
}

/// Fast-forwards the checked-out branch to its upstream (`git pull --ff-only`, as
/// T3 Code): never a merge commit, a rebase or a stash, and git refuses before
/// it touches a file with uncommitted changes in the way.
///
/// # Errors
/// [`Error::Refused`] for a detached `HEAD`, no upstream, a diverged branch,
/// changes in the way or a remote that cannot be reached.
pub fn pull(dir: &Path) -> Result<Pulled> {
    let _asked = crate::git::Hooks::asked_for();
    let dir = absolute(dir)?;
    let Some(branch) = head_branch(&dir)? else {
        return Err(Error::Refused("Cannot pull from detached HEAD.".into()));
    };
    let config = |key: &str| -> Result<String> {
        Ok(Git::new(&dir, ["config", "--get"])
            .arg(format!("branch.{branch}.{key}"))
            .allow_exit(1)
            .run()?
            .text())
    };
    let (remote, merge) = (config("remote")?, config("merge")?);
    if remote.is_empty() || merge.is_empty() {
        return Err(Error::Refused(
            "Current branch has no upstream configured. Push with upstream first.".into(),
        ));
    }
    let merge_branch = merge.strip_prefix("refs/heads/").unwrap_or(&merge);
    let upstream = if remote == "." {
        merge_branch.to_owned()
    } else {
        format!("{remote}/{merge_branch}")
    };
    let before = head_sha(&dir)?;
    // Git replaces an ignored file with one the new commits track, and keeps no copy. Pull
    // has no flag against that, but its merge reads these options.
    let keep_ignored = format!("{} --no-overwrite-ignore", config("mergeoptions")?);
    // Through the environment: `-c` would split a branch name at its first `=`.
    let held = std::env::var("GIT_CONFIG_COUNT").ok();
    let at: usize = held.and_then(|count| count.parse().ok()).unwrap_or(0);
    let run = |args: &[&str]| {
        // With `merge.autoStash` a pull "succeeds" over changes it could not put back, and
        // with `pull.rebase` it refuses any change without it.
        Git::new(&dir, ["pull", "--ff-only", "--no-autostash", "--no-rebase"])
            .args(args)
            .env("GIT_CONFIG_COUNT", (at + 1).to_string())
            .env(
                format!("GIT_CONFIG_KEY_{at}"),
                format!("branch.{branch}.mergeoptions"),
            )
            .env(format!("GIT_CONFIG_VALUE_{at}"), keep_ignored.trim())
            .timeout(PULL_TIMEOUT)
            .run()
    };
    let mut pulled = run(&[]);
    // A full fetch can fail on another branch's lock: fetch only the upstream.
    if matches!(&pulled, Err(Error::Git { stderr, .. }) if stderr.contains("cannot lock ref"))
        && head_sha(&dir)? == before
        && head_branch(&dir)?.as_deref() == Some(branch.as_str())
    {
        pulled = run(&["--", &remote, &merge]);
    }
    match pulled {
        Ok(_) => Ok(Pulled {
            moved: head_sha(&dir)? != before,
            branch,
            upstream,
        }),
        Err(Error::Git { stderr, .. }) => Err(Error::Refused(pull_refusal(&stderr))),
        Err(error) => Err(error),
    }
}

/// Git lists the files in the way, one per indented line.
fn listed(stderr: &str) -> String {
    let files: Vec<_> = stderr
        .lines()
        .filter_map(|line| line.strip_prefix('\t'))
        .collect();
    files.join(", ")
}

/// Git's refusal to replace files it does not track, in words. `git status` does not show the
/// ignored ones, and discarding would delete what the refusal protects.
fn untracked_in_the_way(stderr: &str) -> Option<String> {
    (stderr.contains("untracked working tree files")).then(|| move_first(&listed(stderr)))
}

fn move_first(files: &str) -> String {
    format!("Files Git does not track are in the way: {files}. Move or rename them first.")
}

/// The ignored files here that a merge of `target` would write over. Git's own
/// `--no-overwrite-ignore` covers a fast-forward only. As there, one with the same
/// content counts too.
// shortcut: looks at the names the base has. Lost as with plain Git are a file at the new name
// of a folder that one side renamed, those in a submodule that becomes something else, and one whose
// name differs in the case of a letter beyond ASCII. Compare with the tree of
// `git merge-tree --write-tree` if that is reported.
fn ignored_in_the_way(dir: &Path, target: &str) -> Result<Vec<String>> {
    let root = Git::new(dir, ["rev-parse", "--show-toplevel"])
        .run()?
        .path();
    let args = ["diff", "--raw", "--no-renames", "--diff-filter=d", "-z"];
    let theirs = Git::new(&root, args)
        .arg(format!("HEAD...{target}"))
        .run()?;
    let (mut folders, mut files) = (BTreeSet::new(), Vec::new());
    let mut fields = theirs.stdout.split(|byte| *byte == 0);
    while let (Some(modes), Some(name)) = (fields.next(), fields.next()) {
        let Ok(name) = std::str::from_utf8(name) else {
            continue;
        };
        // What stands at the name, or where one of its folders has to be. A submodule
        // comes without its files, so a folder there is left as it is.
        let submodule = modes.split(|byte| *byte == b' ').nth(1) == Some(b"160000");
        let ends = name.match_indices('/').map(|(at, _)| at);
        for part in ends.chain([name.len()]).map(|end| &name[..end]) {
            match root.join(part).symlink_metadata() {
                Ok(found) if !found.is_dir() => files.push(part.to_owned()),
                Ok(_) if part == name && !submodule => drop(folders.insert(part.to_owned())),
                Ok(_) => continue,
                Err(_) => {}
            }
            break;
        }
    }
    // Most are tracked. Git tells of none when one is in a submodule.
    match crate::git::check_ignored(&root, &files, &[]) {
        Ok(ignored) => folders.extend(ignored),
        Err(_) => folders.extend(files),
    }
    // A name that differs only in case can be a tracked file's, which `check-ignore` misses.
    let args = ["ls-files", "--others", "--ignored", "--exclude-standard"];
    let (asked, mut lost) = (Vec::from_iter(folders), Vec::new());
    // No more at once than a command line holds.
    for some in asked.chunks(500) {
        let found = some
            .iter()
            .fold(Git::new(&root, args).arg("-z").arg("--"), |git, name| {
                git.arg(format!(":(icase,literal){name}"))
            })
            .env("GIT_LITERAL_PATHSPECS", "0")
            .run()?;
        lost.extend(
            (found.stdout.split(|byte| *byte == 0))
                .filter(|name| !name.is_empty())
                .map(|name| String::from_utf8_lossy(name).into_owned()),
        );
    }
    Ok(lost)
}

/// Runs a switch, checkout or fast-forward told not to overwrite ignored files, and says which
/// are in the way when Git refuses.
pub(crate) fn run_keeping_ignored(git: Git<'_>) -> Result<()> {
    match git.run() {
        Err(Error::Git {
            command,
            status,
            stderr,
        }) => Err(match untracked_in_the_way(&stderr) {
            Some(words) => Error::Refused(words),
            None => Error::Git {
                command,
                status,
                stderr,
            },
        }),
        done => done.map(drop),
    }
}

/// Why `git pull --ff-only` did not go through, in words.
fn pull_refusal(stderr: &str) -> String {
    let has = |part: &str| stderr.contains(part);
    if has("Not possible to fast-forward") || has("diverg") {
        "Branch has diverged from upstream. Rebase/merge first.".into()
    } else if let Some(words) = untracked_in_the_way(stderr) {
        words
    } else if has("would be overwritten") {
        format!(
            "Uncommitted changes are in the way: {}. Commit or discard them first.",
            listed(stderr)
        )
    } else if has("Authentication failed")
        || has("Permission denied (publickey")
        || has("could not read Username")
    {
        "Git could not authenticate with the remote. Check Git credentials or SSH access, then retry."
            .into()
    } else if has("Could not resolve host")
        || has("Failed to connect")
        || has("ssh: connect to host")
    {
        "Git could not reach the remote. Check the network connection and remote host, then retry."
            .into()
    } else {
        let line = stderr
            .lines()
            .find(|line| line.starts_with("fatal:") || line.starts_with("error:"));
        if let Some(line) = line {
            return line.to_owned();
        }
        // Without either, such as for a deleted upstream branch, git says it in plain
        // sentences between what the fetch reported.
        let said: Vec<&str> = (stderr.lines())
            .filter(|line| !line.starts_with(' ') && !line.starts_with("From "))
            .collect();
        match said.join(" ").trim() {
            "" => "git pull failed".to_owned(),
            said => said.to_owned(),
        }
    }
}

/// Whether a merge is in progress (`MERGE_HEAD` exists).
pub fn merge_in_progress(dir: &Path) -> Result<bool> {
    let dir = absolute(dir)?;
    let out = Git::new(&dir, ["rev-parse", "--quiet", "--verify", "MERGE_HEAD"])
        .allow_exit(1)
        .run()?;
    Ok(out.code == 0)
}

/// Files git still lists as unmerged.
pub fn conflicted_files(dir: &Path) -> Result<Vec<String>> {
    let dir = absolute(dir)?;
    let out = Git::new(&dir, ["diff", "--name-only", "--diff-filter=U"]).run()?;
    Ok(out
        .text()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect())
}

/// Files that still hold conflict markers (`<<<<<<<`, `=======`, `>>>>>>>`) compared with
/// `HEAD`, staged or not, so a file someone `git add`ed without resolving still counts.
pub fn files_with_conflict_markers(dir: &Path) -> Result<Vec<String>> {
    let dir = absolute(dir)?;
    if head_sha(&dir)?.is_none() {
        return Ok(Vec::new());
    }
    // Exit 2 means `--check` found problems; whitespace errors are reported too.
    let out = Git::new(&dir, ["diff", "--check", "HEAD"])
        .allow_exit(2)
        .run()?;
    let mut files: Vec<String> = Vec::new();
    for line in out.text().lines() {
        if !line.contains("leftover conflict marker") {
            continue;
        }
        // `path:line: leftover conflict marker`
        let Some((path, _)) = line.rsplit_once(": leftover conflict marker") else {
            continue;
        };
        let path = path.rsplit_once(':').map_or(path, |(path, _)| path);
        if !files.iter().any(|known| known == path) {
            files.push(path.to_owned());
        }
    }
    Ok(files)
}

/// The ref to merge for `base`: `origin/<base>` when the remote has it (after a fetch),
/// otherwise the local branch.
fn base_ref(dir: &Path, base: &str) -> Result<String> {
    let has_origin = Git::new(dir, ["remote", "get-url", "origin"])
        .allow_exit(2)
        .run()?
        .code
        == 0;
    if has_origin {
        Git::new(dir, ["fetch", "--quiet", "origin"])
            .timeout(NETWORK_TIMEOUT)
            .run()?;
        let remote = format!("refs/remotes/origin/{base}");
        let found = Git::new(dir, ["rev-parse", "--quiet", "--verify"])
            .arg(&remote)
            .allow_exit(1)
            .run()?;
        if found.code == 0 {
            return Ok(format!("origin/{base}"));
        }
    }
    let local = format!("refs/heads/{base}");
    let found = Git::new(dir, ["rev-parse", "--quiet", "--verify"])
        .arg(&local)
        .allow_exit(1)
        .run()?;
    if found.code == 0 {
        Ok(base.to_owned())
    } else {
        Err(Error::InvalidInput(format!("no branch named {base}")))
    }
}

/// Merges the base branch (`origin/<base>` when the remote has it) into the checked-out
/// branch. On conflicts the merge stays in progress, for someone to resolve and finish with
/// [`finish_merge`] (or `git merge --abort`). A merge already in progress reports its
/// conflicts without merging again.
///
/// # Errors
/// [`Error::InvalidInput`] for a bad base name, uncommitted changes to tracked files, or a
/// base branch that doesn't exist; git's error when the fetch or merge fails otherwise.
pub fn merge_base_in(dir: &Path, base: &str) -> Result<BaseMerge> {
    let _asked = crate::git::Hooks::asked_for();
    if base.is_empty() || base.starts_with('-') {
        return Err(Error::InvalidInput(format!(
            "invalid base branch: {base:?}"
        )));
    }
    let dir = absolute(dir)?;
    if merge_in_progress(&dir)? {
        let mut files = conflicted_files(&dir)?;
        for file in files_with_conflict_markers(&dir)? {
            if !files.contains(&file) {
                files.push(file);
            }
        }
        return Ok(BaseMerge::Conflicts { files });
    }
    let dirty = Git::new(&dir, ["status", "--porcelain", "--untracked-files=no"]).run()?;
    if !dirty.text().trim().is_empty() {
        return Err(Error::InvalidInput(
            "commit or stash the uncommitted changes before merging the base branch".to_owned(),
        ));
    }
    let target = base_ref(&dir, base)?;
    let in_the_way = ignored_in_the_way(&dir, &target)?;
    if !in_the_way.is_empty() {
        let (shown, more) = in_the_way.split_at(in_the_way.len().min(10));
        let more = match more.len() {
            0 => String::new(),
            more => format!(" and {more} more"),
        };
        return Err(Error::Refused(move_first(&(shown.join(", ") + &more))));
    }
    let before = head_sha(&dir)?;
    let merged = Git::new(&dir, ["merge", "--no-edit", "--no-ff", "--quiet"])
        .arg(&target)
        .allow_exit(1)
        .run()?;
    if merged.code != 0 {
        let files = conflicted_files(&dir)?;
        if files.is_empty() {
            if merge_in_progress(&dir)? {
                let _ = Git::new(&dir, ["merge", "--abort"]).run();
            }
            return Err(Error::Git {
                command: format!("merge {target}"),
                status: Some(merged.code),
                stderr: merged.raw_text(),
            });
        }
        return Ok(BaseMerge::Conflicts { files });
    }
    let after = head_sha(&dir)?;
    match after {
        Some(commit) if after != before => Ok(BaseMerge::Merged { commit }),
        _ => Ok(BaseMerge::UpToDate),
    }
}

/// Stages everything and commits the merge in progress with git's own message.
///
/// # Errors
/// [`Error::InvalidInput`] when no merge is in progress or a file still has conflicts or
/// conflict markers.
pub fn finish_merge(dir: &Path) -> Result<String> {
    let _asked = crate::git::Hooks::asked_for();
    let dir = absolute(dir)?;
    if !merge_in_progress(&dir)? {
        return Err(Error::InvalidInput("no merge in progress".to_owned()));
    }
    let mut left = conflicted_files(&dir)?;
    for file in files_with_conflict_markers(&dir)? {
        if !left.contains(&file) {
            left.push(file);
        }
    }
    if !left.is_empty() {
        return Err(Error::InvalidInput(format!(
            "conflicts are left in {}",
            left.join(", ")
        )));
    }
    Git::new(&dir, ["add", "-A"]).run()?;
    Git::new(&dir, ["commit", "--quiet", "--no-edit"]).run()?;
    head_sha(&dir)?.ok_or_else(|| Error::Parse("HEAD is missing after commit".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        Git::new(dir, args).run().unwrap();
    }

    fn write(dir: &Path, name: &str, text: &str) {
        std::fs::write(dir.join(name), text).unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", name]);
    }

    fn configure(dir: &Path) {
        for (key, value) in [
            ("user.name", "T"),
            ("user.email", "t@e"),
            ("commit.gpgsign", "false"),
        ] {
            git(dir, &["config", key, value]);
        }
    }

    /// A clone and its remote, which is one commit ahead of the clone.
    fn behind() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let (remote, clone) = (dir.path().join("remote"), dir.path().join("clone"));
        std::fs::create_dir(&remote).unwrap();
        git(&remote, &["init", "-q", "-b", "main"]);
        configure(&remote);
        write(&remote, "a.txt", "one");
        git(dir.path(), &["clone", "-q", "remote", "clone"]);
        configure(&clone);
        write(&remote, "a.txt", "two");
        (dir, remote, clone)
    }

    fn refusal(dir: &Path) -> String {
        match pull(dir) {
            Err(Error::Refused(why)) => why,
            other => panic!("not refused: {other:?}"),
        }
    }

    #[test]
    fn a_pull_fast_forwards_and_then_has_nothing_left() {
        let (_dir, _, clone) = behind();
        let pulled = pull(&clone).unwrap();
        assert_eq!(
            (
                pulled.moved,
                pulled.branch.as_str(),
                pulled.upstream.as_str()
            ),
            (true, "main", "origin/main")
        );
        assert_eq!(std::fs::read_to_string(clone.join("a.txt")).unwrap(), "two");
        assert!(!pull(&clone).unwrap().moved);
    }

    #[test]
    fn a_pull_loses_no_change_and_says_why_it_does_not_go() {
        let (_dir, _, clone) = behind();
        std::fs::write(clone.join("a.txt"), "mine").unwrap();
        assert!(refusal(&clone).contains("in the way: a.txt"));
        assert_eq!(
            std::fs::read_to_string(clone.join("a.txt")).unwrap(),
            "mine"
        );

        write(&clone, "b.txt", "own commit");
        let head = head_sha(&clone).unwrap();
        assert!(refusal(&clone).contains("diverged"));
        assert_eq!(head_sha(&clone).unwrap(), head);

        git(&clone, &["checkout", "-q", "-b", "loose"]);
        assert!(refusal(&clone).contains("no upstream"));
        git(&clone, &["checkout", "-q", "--detach"]);
        assert_eq!(refusal(&clone), "Cannot pull from detached HEAD.");
    }

    #[test]
    fn a_pull_never_stashes_what_is_in_the_way() {
        let (_dir, _, clone) = behind();
        git(&clone, &["config", "merge.autoStash", "true"]);
        std::fs::write(clone.join("a.txt"), "mine").unwrap();
        assert!(refusal(&clone).contains("in the way: a.txt"));
        assert_eq!(
            std::fs::read_to_string(clone.join("a.txt")).unwrap(),
            "mine"
        );
        // A change elsewhere stays, also for who rebases by habit.
        git(&clone, &["checkout", "-q", "--", "a.txt"]);
        git(&clone, &["config", "pull.rebase", "true"]);
        std::fs::write(clone.join("ours.txt"), "ours").unwrap();
        git(&clone, &["add", "ours.txt"]);
        assert!(pull(&clone).unwrap().moved);
        assert_eq!(
            std::fs::read_to_string(clone.join("ours.txt")).unwrap(),
            "ours"
        );
    }

    #[test]
    fn a_pull_keeps_an_ignored_file_that_the_new_commits_track() {
        let (_dir, remote, clone) = behind();
        write(&remote, "local.env", "theirs");
        std::fs::write(clone.join(".git/info/exclude"), "local.env\n").unwrap();
        std::fs::write(clone.join("local.env"), "mine").unwrap();
        // The branch's own merge options stay beside the one added.
        git(&clone, &["config", "branch.main.mergeOptions", "--no-stat"]);
        assert_eq!(
            refusal(&clone),
            "Files Git does not track are in the way: local.env. Move or rename them first."
        );
        assert_eq!(
            std::fs::read_to_string(clone.join("local.env")).unwrap(),
            "mine"
        );
    }

    #[test]
    fn a_pull_from_a_deleted_branch_says_so_in_gits_words() {
        let (_dir, remote, clone) = behind();
        git(&remote, &["branch", "-m", "trunk"]);
        let why = refusal(&clone);
        assert!(why.contains("refs/heads/main"), "{why}");
        assert!(why.contains("no such ref was fetched"), "{why}");
    }
}
