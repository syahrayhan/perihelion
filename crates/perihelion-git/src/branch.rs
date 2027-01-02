//! Branch name helpers, plus listing, checkout and creation of branches.

use crate::sync::run_keeping_ignored;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::git::{Git, absolute};
use crate::{Error, Result};

/// Maximum length of a sanitized branch name.
const MAX_BRANCH_LEN: usize = 48;

/// Turns a free-form title into a safe branch name.
///
/// The result is lowercase ASCII made of `a-z`, `0-9` and single dashes, at most 48 characters,
/// never empty (falls back to `task`) and always valid per `git check-ref-format --branch`.
/// Every other character, including slashes and non-ASCII letters, acts as a separator.
pub fn sanitize_branch_name(title: &str) -> String {
    let mut out = String::new();
    let mut pending_dash = false;
    for c in title.chars() {
        if c.is_ascii_alphanumeric() {
            if pending_dash && !out.is_empty() {
                out.push('-');
            }
            pending_dash = false;
            out.push(c.to_ascii_lowercase());
        } else {
            pending_dash = true;
        }
    }
    out.truncate(MAX_BRANCH_LEN);
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        out.push_str("task");
    }
    out
}

/// Returns true for branches the app should warn about before committing (`main`, `master`,
/// `trunk`). A leading `refs/heads/` is ignored.
pub fn is_protected_branch(name: &str) -> bool {
    let name = name.strip_prefix("refs/heads/").unwrap_or(name);
    matches!(name, "main" | "master" | "trunk")
}

/// What to name the branch of a commit: the name written for it, else its subject, whose
/// slashes are words and not folders, so that "Fix apps/web crash" stays under `feature/`.
pub fn commit_branch_name(written: Option<String>, message: &str) -> String {
    written.unwrap_or_else(|| {
        let subject = message.lines().next().unwrap_or_default();
        subject.replace('/', "-")
    })
}

/// A name for a feature branch made of `wanted`, as T3 Code writes it: lower
/// case, at most 64 characters, under `feature/` unless it names a folder itself.
fn feature_name(wanted: &str) -> String {
    let mut out = String::new();
    for c in wanted.trim().to_lowercase().chars() {
        let c = match c {
            '\'' | '"' | '`' => continue,
            'a'..='z' | '0'..='9' | '_' | '/' => c,
            _ => '-',
        };
        if !(matches!(c, '-' | '/') && out.ends_with(c)) {
            out.push(c);
        }
    }
    let ends: &[char] = &['/', '_', '-'];
    let out: String = out.trim_matches(ends).chars().take(64).collect();
    let out = match out.trim_end_matches(ends) {
        "" => "update",
        out => out,
    };
    if out.contains('/') {
        out.to_owned()
    } else {
        format!("feature/{out}")
    }
}

/// Local and remote branch names, lower case as a case-blind file system has
/// them.
fn branch_names(dir: &Path) -> Result<Vec<String>> {
    let refs = Git::new(
        dir,
        [
            "for-each-ref",
            "--format=%(refname)",
            "refs/heads",
            "refs/remotes",
        ],
    )
    .run()?
    .text();
    Ok(refs
        .lines()
        .filter_map(|name| match name.strip_prefix("refs/heads/") {
            Some(local) => Some(local),
            None => Some(name.strip_prefix("refs/remotes/")?.split_once('/')?.1),
        })
        .map(str::to_lowercase)
        .collect())
}

/// Creates and checks out a new branch named after `wanted`, with `-2`, `-3` …
/// on each part that is taken, as T3 Code: a branch `feature` turns
/// `feature/x` into `feature-2/x`. Uncommitted changes come along untouched.
pub fn create_feature_branch(dir: &Path, wanted: &str) -> Result<String> {
    let dir = absolute(dir)?;
    let base = feature_name(wanted);
    let names = branch_names(&dir)?;
    let mut name = String::new();
    let mut parts = base.split('/').peekable();
    while let Some(part) = parts.next() {
        let leaf = parts.peek().is_none();
        let stem = format!("{name}{part}");
        // A folder only needs to be no branch; the branch itself no folder either.
        let free = |candidate: &str| {
            let under = format!("{candidate}/");
            !(leaf && is_protected_branch(candidate))
                && !names
                    .iter()
                    .any(|n| n == candidate || (leaf && n.starts_with(&under)))
        };
        name = std::iter::once(stem.clone())
            .chain((2..100).map(|suffix| format!("{stem}-{suffix}")))
            .find(|candidate| free(candidate))
            .ok_or_else(|| Error::InvalidInput(format!("`{base}` is taken")))?;
        if !leaf {
            name.push('/');
        }
    }
    create_branch(&dir, &name, None)?;
    Ok(name)
}

/// Deletes local branch `name`, merged or not: for a placeholder nothing worked on.
pub fn delete_branch(dir: &Path, name: &str) -> Result<()> {
    Git::new(&absolute(dir)?, ["branch", "-D", "--"])
        .arg(name)
        .run()?;
    Ok(())
}

/// Whether `branch` of the repository at `dir` is its default branch.
pub fn is_default_branch(dir: &Path, branch: &str) -> bool {
    crate::Repo::discover(dir)
        .and_then(|repo| repo.known_default_branch())
        .is_ok_and(|default| default.as_deref() == Some(branch))
}

/// One branch, local or remote-tracking, as shown in a branch picker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchInfo {
    /// Local branches: the plain name (`feature/x`). Remote ones: `origin/<name>`.
    pub name: String,
    /// True for the branch `HEAD` points at.
    pub is_current: bool,
    /// True for `refs/remotes/origin/*` branches that have no local branch of the same name.
    pub is_remote: bool,
    /// Short name of the configured upstream (`origin/feature/x`), local branches only.
    pub upstream: Option<String>,
    /// Commits on the local branch that its upstream lacks.
    pub ahead: u32,
    /// Commits on the upstream that the local branch lacks.
    pub behind: u32,
}

/// Lists local branches and `origin` remote-tracking branches (without `origin/HEAD`).
///
/// A remote branch is omitted when a local branch with the same short name exists.
pub fn list_branches(dir: &Path) -> Result<Vec<BranchInfo>> {
    let dir = absolute(dir)?;
    let out = Git::new(
        &dir,
        [
            "for-each-ref",
            "--format=%(refname)%00%(HEAD)%00%(upstream:short)%00%(upstream)",
            "refs/heads",
            "refs/remotes/origin",
        ],
    )
    .run()?;
    let text = out.raw_text();
    let mut locals = Vec::new();
    let mut remotes = Vec::new();
    for line in text.lines() {
        let mut f = line.split('\0');
        let (Some(refname), Some(head), Some(up_short), Some(up_full)) =
            (f.next(), f.next(), f.next(), f.next())
        else {
            return Err(Error::Parse(format!("for-each-ref line: {line:?}")));
        };
        if let Some(name) = refname.strip_prefix("refs/heads/") {
            let (ahead, behind) = if up_full.is_empty() {
                (0, 0)
            } else {
                ahead_behind(&dir, refname, up_full)
            };
            locals.push(BranchInfo {
                name: name.to_string(),
                is_current: head == "*",
                is_remote: false,
                upstream: (!up_short.is_empty()).then(|| up_short.to_string()),
                ahead,
                behind,
            });
        } else if let Some(name) = refname.strip_prefix("refs/remotes/origin/")
            && name != "HEAD"
        {
            remotes.push(name.to_string());
        }
    }
    for name in remotes {
        if locals.iter().any(|b| b.name == name) {
            continue;
        }
        locals.push(BranchInfo {
            name: format!("origin/{name}"),
            is_current: false,
            is_remote: true,
            upstream: None,
            ahead: 0,
            behind: 0,
        });
    }
    Ok(locals)
}

/// The names a branch can be compared with: every local branch and every remote-tracking one
/// (as `origin/main`), the newest commit first. Quicker than [`list_branches`], which also
/// counts how far each branch is from its upstream.
pub fn comparison_refs(dir: &Path) -> Result<Vec<String>> {
    let out = Git::new(
        &absolute(dir)?,
        [
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname)",
            "refs/heads",
            "refs/remotes",
        ],
    )
    .run()?;
    Ok(out
        .raw_text()
        .lines()
        .filter_map(|line| {
            line.strip_prefix("refs/heads/").or_else(|| {
                line.strip_prefix("refs/remotes/")
                    .filter(|name| !name.ends_with("/HEAD"))
            })
        })
        .map(str::to_owned)
        .collect())
}

/// `(ahead, behind)` of `local` against `upstream`; `(0, 0)` when git cannot tell (for example
/// the upstream branch was deleted).
fn ahead_behind(dir: &Path, local: &str, upstream: &str) -> (u32, u32) {
    let range = format!("{local}...{upstream}");
    let Ok(out) = Git::new(dir, ["rev-list", "--left-right", "--count"])
        .arg(range)
        .run()
    else {
        return (0, 0);
    };
    let text = out.text();
    let mut it = text.split_whitespace().map(|n| n.parse::<u32>());
    match (it.next(), it.next()) {
        (Some(Ok(a)), Some(Ok(b))) => (a, b),
        _ => (0, 0),
    }
}

/// Rejects empty values and values git would parse as an option.
pub(crate) fn check_ref_arg(value: &str, what: &str) -> Result<()> {
    if value.trim().is_empty() || value.starts_with('-') || value.contains('\0') {
        return Err(Error::InvalidInput(format!("invalid {what}: {value:?}")));
    }
    Ok(())
}

fn ref_exists(dir: &Path, full_ref: &str) -> Result<bool> {
    Ok(Git::new(dir, ["show-ref", "--verify", "--quiet"])
        .arg(full_ref)
        .allow_exit(1)
        .run()?
        .code
        == 0)
}

/// Switches to an existing branch.
///
/// Accepts a local name, `origin/<name>` or a bare name that only exists on `origin`; the
/// latter two create a local tracking branch (or reuse the local one that already exists).
///
/// # Errors
/// [`Error::InvalidInput`] for an empty name or one starting with `-`; [`Error::Git`] when
/// git refuses (unknown branch, conflicting local changes).
pub fn checkout_branch(dir: &Path, name: &str) -> Result<()> {
    check_ref_arg(name, "branch name")?;
    let dir = absolute(dir)?;
    let mut track: Option<String> = None;
    let mut target = name.to_string();
    if !ref_exists(&dir, &format!("refs/heads/{name}"))? {
        if let Some(short) = name.strip_prefix("origin/") {
            if ref_exists(&dir, &format!("refs/remotes/{name}"))? {
                if ref_exists(&dir, &format!("refs/heads/{short}"))? {
                    target = short.to_string();
                } else {
                    track = Some(name.to_string());
                }
            }
        } else if ref_exists(&dir, &format!("refs/remotes/origin/{name}"))? {
            track = Some(format!("origin/{name}"));
        }
    }
    let checkout = Git::new(&dir, ["checkout", "--quiet", "--no-overwrite-ignore"])
        .timeout(crate::git::LONG_TIMEOUT);
    run_keeping_ignored(match track {
        Some(remote) => checkout.arg("--track").arg(remote),
        None => checkout.arg(target).arg("--"),
    })
}

/// Creates a branch and switches to it (`git checkout -b <name> [<start_point>]`).
///
/// # Errors
/// [`Error::InvalidInput`] for names that are not valid branch names or a bad start point.
pub fn create_branch(dir: &Path, name: &str, start_point: Option<&str>) -> Result<()> {
    check_ref_arg(name, "branch name")?;
    let dir = absolute(dir)?;
    let valid = Git::new(&dir, ["check-ref-format"])
        .arg(format!("refs/heads/{name}"))
        .allow_exit(1)
        .run()?
        .code
        == 0;
    if !valid {
        return Err(Error::InvalidInput(format!(
            "invalid branch name: {name:?}"
        )));
    }
    let mut git = Git::new(&dir, ["checkout", "--quiet", "--no-overwrite-ignore", "-b"])
        .timeout(crate::git::LONG_TIMEOUT)
        .arg(name);
    if let Some(start) = start_point {
        check_ref_arg(start, "start point")?;
        git = git.arg(start);
    }
    run_keeping_ignored(git)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_feature_branch_keeps_the_work_and_takes_a_free_name() {
        assert_eq!(
            feature_name("Fix the 'login' bug!"),
            "feature/fix-the-login-bug"
        );
        assert_eq!(feature_name("fix/Login"), "fix/login");
        assert_eq!(feature_name("  ..  "), "feature/update");
        let named = |written: Option<&str>| {
            let written = written.map(str::to_owned);
            feature_name(&commit_branch_name(written, "Fix apps/web crash\n\nbody"))
        };
        assert_eq!(named(None), "feature/fix-apps-web-crash");
        assert_eq!(named(Some("fix/web-crash")), "fix/web-crash");

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.name", "T"],
            &["config", "user.email", "t@e"],
            &["config", "commit.gpgsign", "false"],
            &["commit", "-q", "--allow-empty", "-m", "initial"],
        ] {
            Git::new(path, args).run().unwrap();
        }
        std::fs::write(path.join("work.txt"), "kept").unwrap();
        assert!(is_default_branch(path, "main"));
        assert_eq!(
            create_feature_branch(path, "Add work").unwrap(),
            "feature/add-work"
        );
        assert!(!is_default_branch(path, "feature/add-work"));
        assert_eq!(
            create_feature_branch(path, "Add work").unwrap(),
            "feature/add-work-2"
        );
        // A branch of the folder's name keeps it from holding others.
        Git::new(path, ["branch", "Fix"]).run().unwrap();
        assert_eq!(
            create_feature_branch(path, "fix/login").unwrap(),
            "fix-2/login"
        );
        assert_eq!(
            std::fs::read_to_string(path.join("work.txt")).unwrap(),
            "kept"
        );
    }

    #[test]
    fn sanitize_basic_and_edge_cases() {
        assert_eq!(
            sanitize_branch_name("Fix the Login Bug!"),
            "fix-the-login-bug"
        );
        assert_eq!(
            sanitize_branch_name("feature/add--thing"),
            "feature-add-thing"
        );
        assert_eq!(
            sanitize_branch_name("  --Leading and trailing--  "),
            "leading-and-trailing"
        );
        assert_eq!(sanitize_branch_name("café au lait ☕"), "caf-au-lait");
        assert_eq!(sanitize_branch_name("日本語"), "task");
        assert_eq!(sanitize_branch_name(""), "task");
        assert_eq!(sanitize_branch_name("///"), "task");
        assert_eq!(sanitize_branch_name("a.lock"), "a-lock");
        assert_eq!(sanitize_branch_name("..hidden"), "hidden");
        assert_eq!(sanitize_branch_name("snake_case_name"), "snake-case-name");
    }

    #[test]
    fn sanitize_truncates_without_trailing_dash() {
        let long = "word ".repeat(40);
        let s = sanitize_branch_name(&long);
        assert!(s.len() <= 48);
        assert!(!s.ends_with('-') && !s.starts_with('-'));
        // A dash exactly at the cut position must be trimmed.
        let title = format!("{} tail", "a".repeat(47));
        let s = sanitize_branch_name(&title);
        assert_eq!(s, "a".repeat(47));
    }

    #[test]
    fn protected_branches() {
        assert!(is_protected_branch("main"));
        assert!(is_protected_branch("master"));
        assert!(is_protected_branch("trunk"));
        assert!(is_protected_branch("refs/heads/main"));
        assert!(!is_protected_branch("feature/main"));
        assert!(!is_protected_branch("Main"));
        assert!(!is_protected_branch(""));
    }

    #[test]
    fn a_checkout_keeps_an_ignored_file_that_the_other_branch_tracks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let git = |args: &[&str]| {
            Git::new(path, args.iter().copied()).run().unwrap();
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.name", "T"]);
        git(&["config", "user.email", "t@e"]);
        git(&["config", "commit.gpgsign", "false"]);
        std::fs::write(path.join(".gitignore"), "local.env\nbuilt\n").unwrap();
        git(&["add", ".gitignore"]);
        git(&["commit", "-q", "-m", "initial"]);
        git(&["switch", "-q", "-c", "topic"]);
        std::fs::write(path.join("local.env"), "theirs").unwrap();
        git(&["add", "-f", "local.env"]);
        git(&["commit", "-q", "-m", "tracks it"]);
        git(&["switch", "-q", "main"]);
        // A branch only the remote has.
        git(&["remote", "add", "origin", "nowhere"]);
        git(&["update-ref", "refs/remotes/origin/far", "topic"]);
        std::fs::write(path.join("local.env"), "mine").unwrap();
        std::fs::write(path.join("built"), "output").unwrap();

        for refused in [
            checkout_branch(path, "topic"),
            checkout_branch(path, "far"),
            create_branch(path, "next", Some("topic")),
        ] {
            assert_eq!(
                refused.unwrap_err().to_string(),
                "Files Git does not track are in the way: local.env. Move or rename them first."
            );
            assert_eq!(
                std::fs::read_to_string(path.join("local.env")).unwrap(),
                "mine"
            );
        }
        // Ignored files no commit tracks are in nobody's way.
        std::fs::remove_file(path.join("local.env")).unwrap();
        checkout_branch(path, "topic").unwrap();
        checkout_branch(path, "main").unwrap();
        create_branch(path, "next", Some("topic")).unwrap();
        assert_eq!(
            std::fs::read_to_string(path.join("built")).unwrap(),
            "output"
        );
    }
}
