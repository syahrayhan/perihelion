//! Which files of a turn's diff are the turn's own work. What a pull, merge or rebase brought
//! in is left out, as in T3 Code; a file that both changed stays, whole.
//!
//! Only what is shown is narrowed: restoring a checkpoint puts back every file.

use std::collections::HashSet;
use std::path::Path;

use crate::Result;
use crate::git::Git;

/// Contains-queries take this many commits at a time.
const COMMITS_PER_QUERY: usize = 256;

/// The repository-relative paths the turn authored between the checkpoint `from` and `to` (a
/// later checkpoint, or the work tree's snapshot), whose `HEAD` was `end_head`. `None` when
/// `HEAD` never moved: every changed file is the turn's.
///
/// They are what was uncommitted at either end, what the commits left behind changed, and what
/// the commits made here since the turn started changed. A merge counts only for what differs
/// from merging by itself, so a solved conflict stays and a clean pull does not.
///
/// # Errors
/// A git error; before Git 2.36, which has no remerge diffs, a moved `HEAD` always is one.
// shortcut: with an older Git a pull's files show as the turn's; T3 Code falls back to
// combined diffs there.
pub(crate) fn authored_paths(
    root: &Path,
    from: &str,
    to: &str,
    end_head: Option<&str>,
) -> Result<Option<HashSet<String>>> {
    let start = git(root, &["log", "-1", "--format=%ct %P", from])
        .run()?
        .text();
    let mut start = start.split(' ');
    let (Some(since), Some(start_head), Some(end_head)) = (start.next(), start.next(), end_head)
    else {
        return Ok(None);
    };
    if start_head.is_empty() || start_head == end_head {
        return Ok(None);
    }

    let mut paths = HashSet::new();
    for (a, b) in [(start_head, from), (end_head, to)] {
        let args = ["diff", "--name-only", "-z", "--no-renames", a, b];
        collect(git(root, &args), &mut paths)?;
    }
    let left_behind = format!("{end_head}..{start_head}");
    collect(commit_paths(root).arg(left_behind), &mut paths)?;

    let range = format!("{start_head}..{end_head}");
    let max_age = format!("--max-age={since}");
    let recent: HashSet<String> = lines(git(root, &["rev-list", &max_age, &range]))?
        .into_iter()
        .collect();
    // Without readable reflogs every recent commit stays the turn's.
    let imported = if recent.is_empty() {
        HashSet::new()
    } else {
        imported_commits(root, &recent, since, start_head).unwrap_or_default()
    };
    let made = made_here_since(root, since, start_head)?;
    let own: HashSet<&str> = recent
        .iter()
        .filter(|commit| !imported.contains(*commit))
        .chain(&made)
        .map(String::as_str)
        .collect();
    if !own.is_empty() {
        let log = commit_paths(root)
            .args(&["--no-walk=unsorted", "--stdin"])
            .stdin(format!("{}\n", Vec::from_iter(own).join("\n")));
        collect(log, &mut paths)?;
    }
    Ok(Some(paths))
}

/// The commits `HEAD`'s reflog shows as made here since the turn started, in the range or not:
/// one the host squashed is gone from it, and a commit can carry a date older than itself. The
/// reflog is in the order things happened, whatever its dates say.
// shortcut: only the dates place the start in it, so an old `GIT_COMMITTER_DATE` exported for a
// whole turn can end the walk early. Record the reflog's length in the checkpoint if it matters.
fn made_here_since(root: &Path, since: &str, start_head: &str) -> Result<Vec<String>> {
    let args = [
        "log",
        "--walk-reflogs",
        "--date=unix",
        "--format=%H %gd %gs",
        "HEAD",
    ];
    let since: u64 = since.parse().unwrap_or(u64::MAX);
    let (mut made, mut dated) = (Vec::new(), Vec::new());
    // How many of `made` are newer than the oldest entry found that the turn may have started at.
    let mut started = None;
    for line in lines(git(root, &args))? {
        let mut parts = line.splitn(3, ' ');
        let (Some(commit), Some(entry)) = (parts.next(), parts.next()) else {
            continue;
        };
        let date: Option<u64> = entry
            .strip_prefix("HEAD@{")
            .and_then(|entry| entry.strip_suffix('}'))
            .and_then(|date| date.parse().ok());
        let date = date.unwrap_or_default();
        // Dates have one-second resolution: a switch back in the checkpoint's own second looks
        // the same as the start, so the walk goes on until the log is older than the turn.
        if commit == start_head && date <= since {
            started = Some(made.len());
        }
        if date < since && started.is_some() {
            break;
        }
        if !only_moves(parts.next().unwrap_or_default()) {
            made.push(commit.to_owned());
            if date >= since {
                dated.push(commit.to_owned());
            }
        }
    }
    Ok(match started {
        Some(len) => {
            made.truncate(len);
            made
        }
        // The start is not in the log, so only the dates can tell.
        None => dated,
    })
}

/// The `candidates` that a fetch delivered since the turn started and no reflog shows this
/// repository creating.
fn imported_commits(
    root: &Path,
    candidates: &HashSet<String>,
    since: &str,
    start_head: &str,
) -> Result<HashSet<String>> {
    let remote = refs_containing(root, candidates, "refs/remotes")?;
    if remote.is_empty() {
        return Ok(HashSet::new());
    }
    // A push records commits this repository already had.
    let mut input: Vec<String> = reflogs(root, &[], &remote, since)?
        .into_iter()
        .filter(|entry| entry.fetched && entry.subject != "update by push")
        .map(|entry| entry.commit)
        .collect();
    if input.is_empty() {
        return Ok(HashSet::new());
    }
    input.push(format!("^{start_head}"));
    let max_age = format!("--max-age={since}");
    let fetched: HashSet<String> = lines(
        git(root, &["rev-list", &max_age, "--stdin"]).stdin(format!("{}\n", input.join("\n"))),
    )?
    .into_iter()
    .filter(|commit| candidates.contains(commit))
    .collect();
    if fetched.is_empty() {
        return Ok(fetched);
    }
    // Fetching another branch can deliver a commit that was made here and pushed. Every work
    // tree's `HEAD` reflog is read, since a detached one may have moved off the commit it made.
    let local = refs_containing(root, &fetched, "refs/heads")?;
    let made_here: HashSet<String> = reflogs(root, &["--exclude=refs/*", "--all"], &local, since)?
        .into_iter()
        .filter(|entry| !entry.fetched && !only_moves(&entry.subject))
        .map(|entry| entry.commit)
        .collect();
    Ok(fetched.difference(&made_here).cloned().collect())
}

/// The refs under `namespace` that contain any of `commits`.
fn refs_containing(root: &Path, commits: &HashSet<String>, namespace: &str) -> Result<Vec<String>> {
    let input: Vec<&str> = commits.iter().map(String::as_str).collect();
    let with_parents = lines(
        git(
            root,
            &["rev-list", "--no-walk=unsorted", "--parents", "--stdin"],
        )
        .stdin(format!("{}\n", input.join("\n"))),
    )?;
    // Only the oldest of them are asked about: a ref with a later one has those too.
    let oldest: Vec<&str> = with_parents
        .iter()
        .filter_map(|line| {
            let mut ids = line.split(' ');
            let commit = ids.next()?;
            (!ids.any(|parent| commits.contains(parent))).then_some(commit)
        })
        .collect();
    let mut refs = HashSet::new();
    for chunk in oldest.chunks(COMMITS_PER_QUERY) {
        let mut query = git(root, &["for-each-ref", "--format=%(refname)"]);
        for commit in chunk {
            query = query.args(&["--contains", commit]);
        }
        refs.extend(lines(query.arg(namespace))?);
    }
    Ok(refs.into_iter().collect())
}

struct ReflogEntry {
    commit: String,
    /// Recorded by a remote-tracking ref.
    fetched: bool,
    subject: String,
}

fn reflogs(root: &Path, extra: &[&str], refs: &[String], since: &str) -> Result<Vec<ReflogEntry>> {
    let max_age = format!("--max-age={since}");
    let log = git(root, &["log", "--walk-reflogs"]).args(extra).args(&[
        &max_age,
        "--format=%H %gD %gs",
        // A listed ref may be pruned before this walk reads it.
        "--ignore-missing",
        "--stdin",
    ]);
    Ok(lines(log.stdin(format!("{}\n", refs.join("\n"))))?
        .iter()
        .filter_map(|line| {
            let mut parts = line.splitn(3, ' ');
            Some(ReflogEntry {
                commit: parts.next()?.to_owned(),
                fetched: parts.next()?.starts_with("refs/remotes/"),
                subject: parts.next().unwrap_or_default().to_owned(),
            })
        })
        .collect())
}

/// Whether a reflog subject only points a ref at a commit that exists. Anything else counts as
/// making one, so an unknown subject keeps its commit with the turn.
fn only_moves(subject: &str) -> bool {
    let subject = subject.to_ascii_lowercase();
    let word = subject
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .next()
        .unwrap_or_default();
    let rebase_step = subject.split_once(':').is_some_and(|(head, rest)| {
        rest.starts_with(' ')
            && ["(start)", "(finish)", "(abort)", "(reset)"]
                .iter()
                .any(|step| head.ends_with(step))
    });
    let fast_forward = matches!(word, "merge" | "pull" | "rebase" | "cherry")
        && subject
            .strip_suffix(": fast-forward")
            .is_some_and(|before| !before.contains(['(', ')']));
    subject.is_empty()
        || matches!(word, "checkout" | "reset" | "branch" | "clone" | "fetch")
        || rebase_step
        || fast_forward
}

fn git<'a>(root: &'a Path, args: &[&str]) -> Git<'a> {
    Git::new(root, args)
        .config("diff.relative=false")
        // Signature checks print into the output.
        .config("log.showSignature=false")
}

/// `git log` listing what each commit changed; a merge, only what it did beyond merging.
fn commit_paths(root: &Path) -> Git<'_> {
    git(
        root,
        &[
            "log",
            "--format=",
            "--diff-merges=remerge",
            "--name-only",
            "-z",
            "--no-renames",
            "--ignore-submodules=none",
            "--no-ext-diff",
        ],
    )
}

fn collect(git: Git<'_>, paths: &mut HashSet<String>) -> Result<()> {
    let out = git.run()?.raw_text();
    paths.extend(
        out.split('\0')
            .map(|path| path.trim_start_matches('\n'))
            .filter(|path| !path.is_empty())
            .map(str::to_owned),
    );
    Ok(())
}

fn lines(git: Git<'_>) -> Result<Vec<String>> {
    Ok(git
        .run()?
        .raw_text()
        .lines()
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reflog_subjects_that_only_move_a_ref_are_told_from_ones_that_commit() {
        for moves in [
            "",
            "checkout: moving from main to other",
            "reset: moving to HEAD~1",
            "clone: from /tmp/x",
            "pull --rebase (start): checkout 1a2b",
            "rebase (finish): returning to refs/heads/main",
            "pull: Fast-forward",
            "merge origin/main: Fast-forward",
        ] {
            assert!(only_moves(moves), "{moves}");
        }
        for makes in [
            "commit: fix",
            "commit (merge): Merge branch",
            "pull: Merge made by the 'ort' strategy.",
            "rebase (pick): fix",
            "cherry-pick: fix",
            "am: fix",
        ] {
            assert!(!only_moves(makes), "{makes}");
        }
    }
}
