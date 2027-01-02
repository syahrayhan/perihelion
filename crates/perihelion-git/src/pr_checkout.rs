//! The files of a pull request's head, written out for an agent to read. Not a worktree: no
//! hook, filter or submodule runs, no link is made, nothing is registered in the repository,
//! and nothing untracked comes along.

use crate::sync::run_keeping_ignored;
use std::path::{Component, Path, PathBuf};

use crate::git::{Git, LONG_TIMEOUT, NETWORK_TIMEOUT, absolute};
use crate::pr::PrHost;
use crate::pr_actions::check_sha;
use crate::pr_detail::RepoId;
use crate::{Error, Result};

/// A larger file is left out; the diff still shows what changed in it.
const FILE_BYTES: u64 = 1024 * 1024;
const TOTAL_BYTES: u64 = 100 * 1024 * 1024;
const FILES: usize = 20_000;
/// Instructions an agent would take as its own: what a pull request says in them is its
/// author's, so they are not written out.
const INSTRUCTIONS: [&str; 6] = [
    "claude.md",
    "claude.local.md",
    "agents.md",
    "agents.override.md",
    ".mcp.json",
    ".claude",
];

/// The remote of `dir` that names `repo`.
pub(crate) fn remote_of(dir: &Path, repo: &RepoId) -> Result<String> {
    let names = Git::new(dir, ["remote"]).run()?.text();
    for name in names.lines().filter(|name| !name.starts_with('-')) {
        let url = Git::new(dir, ["remote", "get-url", "--", name])
            .run()?
            .text();
        if crate::repo_of_remote(&url).is_some_and(|of| of.same(repo)) {
            return Ok(name.to_owned());
        }
    }
    Err(Error::InvalidInput(
        "Guides are written from this project's checkout, and this pull request is in another \
         repository. Write it from a project that is a checkout of that repository."
            .into(),
    ))
}

fn has_commit(dir: &Path, sha: &str) -> Result<bool> {
    let found = Git::new(dir, ["cat-file", "-e"])
        .arg(format!("{sha}^{{commit}}"))
        .allow_exit(1)
        .allow_exit(128)
        .run()?;
    Ok(found.code == 0)
}

/// Whether `path` stays inside the folder it is written to and is not an instruction file.
fn safe(path: &str) -> bool {
    !path.is_empty()
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
        && Path::new(path).components().all(|part| match part {
            Component::Normal(name) => name.to_str().is_some_and(|name| {
                let name = name.to_ascii_lowercase();
                name != ".git" && !INSTRUCTIONS.contains(&name.as_str())
            }),
            _ => false,
        })
}

/// The sign-in an `http` remote's address holds, which `git` gets through its environment.
struct Login {
    /// `scheme://host`, the only address it is given for.
    scope: String,
    user: String,
    password: String,
}

/// The address of `fork`, written as `remote`'s own address is, without its password, and
/// what that address held to sign in with.
fn fork_url(
    dir: &Path,
    remote: &str,
    repo: &RepoId,
    fork: &str,
) -> Result<(String, Option<Login>)> {
    let url = Git::new(dir, ["remote", "get-url"])
        .arg(remote)
        .run()?
        .text();
    let url = url.trim().trim_end_matches('/');
    let url = url.strip_suffix(".git").unwrap_or(url);
    let tail = url.len().checked_sub(repo.path.len());
    let url = match tail.and_then(|at| url.split_at_checked(at)) {
        Some((before, path)) if path.eq_ignore_ascii_case(&repo.path) => {
            format!("{before}{fork}.git")
        }
        _ => format!("https://{}/{fork}.git", repo.domain),
    };
    let login = url.split_once("://").and_then(|(scheme, rest)| {
        let (login, host) = rest.split('/').next()?.rsplit_once('@')?;
        let (user, password) = login.split_once(':').unwrap_or((login, ""));
        scheme
            .to_ascii_lowercase()
            .starts_with("http")
            .then(|| Login {
                scope: format!("{scheme}://{host}"),
                user: crate::azure::decode(user),
                password: crate::azure::decode(password),
            })
    });
    Ok((crate::clone::without_credentials(&url), login))
}

/// Fetches `head` from `url`, signing in with `login`.
fn fetch_from(dir: &Path, url: &str, head: &str, login: Option<Login>) -> Result<()> {
    let mut git = Git::new(dir, ["fetch", "--no-tags", "--"])
        .arg(url)
        .arg(head)
        .timeout(NETWORK_TIMEOUT);
    match login {
        Some(login) if login.password.is_empty() => {
            // Only the account is named: the user's own helpers have its password, as for the
            // remote itself. Set through the environment, since the name can be a token.
            let taken = std::env::var("GIT_CONFIG_COUNT").ok();
            let taken = taken.and_then(|count| count.parse::<usize>().ok());
            let at = taken.unwrap_or(0);
            git = git
                .env("GIT_CONFIG_COUNT", (at + 1).to_string())
                .env(
                    format!("GIT_CONFIG_KEY_{at}"),
                    format!("credential.{}.username", login.scope),
                )
                .env(format!("GIT_CONFIG_VALUE_{at}"), login.user);
        }
        Some(login) => {
            // With a password in hand, the user's own helpers are neither asked nor told it.
            let answer = format!(
                "credential.{}.helper=!f() {{ test \"$1\" = get && printf 'username=%s\\npassword=%s\\n' \
                 \"$PERIHELION_GIT_USER\" \"$PERIHELION_GIT_PASSWORD\"; }}; f",
                login.scope
            );
            git = git
                .config("credential.helper=")
                .config(&answer)
                .env("PERIHELION_GIT_USER", login.user)
                .env("PERIHELION_GIT_PASSWORD", login.password)
                // A hook would see the environment.
                .config("core.hooksPath=/dev/null");
        }
        None => {}
    }
    git.run()?;
    Ok(())
}

/// Checks out pull request `number` of `repo` with git alone, for a host without a program
/// that does: the branch itself when it is the repository's own, `pulls/N` for a fork's.
///
/// # Errors
/// As [`export_pr_head`], and when git refuses (a dirty work tree).
pub(crate) fn checkout_head(
    dir: &Path,
    forge: &dyn crate::forge::Forge,
    repo: &RepoId,
    number: u64,
) -> Result<String> {
    let pull = forge.detail(dir, repo, number)?;
    switch_to(
        dir,
        repo,
        number,
        &pull.info.head_branch,
        pull.is_fork,
        || forge.fork_head(repo, number),
    )
}

/// Switches `dir` to pull request `number` of `repo`, whose branch is `branch`; `fork_head`
/// says where a fork's is fetched from.
pub(crate) fn switch_to(
    dir: &Path,
    repo: &RepoId,
    number: u64,
    branch: &str,
    is_fork: bool,
    fork_head: impl FnOnce() -> Result<(Option<String>, String)>,
) -> Result<String> {
    let remote = remote_of(dir, repo)?;
    let own = !is_fork
        && Git::new(dir, ["check-ref-format", "--branch"])
            .arg(branch)
            .allow_exit(1)
            .allow_exit(128)
            .run()?
            .code
            == 0;
    let (local, head) = if own {
        (branch.to_owned(), format!("refs/heads/{branch}"))
    } else {
        (format!("pulls/{number}"), String::new())
    };
    let (fork, head) = if own { (None, head) } else { fork_head()? };
    match fork {
        None => fetch_from(dir, &remote, &head, None)?,
        Some(fork) => {
            let (url, login) = fork_url(dir, &remote, repo, &fork)?;
            fetch_from(dir, &url, &head, login)?;
        }
    }
    let there = Git::new(dir, ["rev-parse", "--verify", "--quiet"])
        .arg(format!("refs/heads/{local}"))
        .allow_exit(1)
        .run()?
        .code
        == 0;
    if there {
        // What the branch holds here is kept; it only moves forward.
        run_keeping_ignored(Git::new(dir, ["switch", "--no-overwrite-ignore"]).arg(&local))?;
        let forward = ["merge", "--ff-only", "--no-overwrite-ignore", "FETCH_HEAD"];
        run_keeping_ignored(Git::new(dir, forward))?;
    } else {
        let create = Git::new(dir, ["switch", "--no-overwrite-ignore", "--create"])
            .arg(&local)
            .arg("FETCH_HEAD");
        run_keeping_ignored(create)?;
        // A fork's pull request on GitHub keeps tracking its own ref, as `gh pr checkout`
        // leaves it, so the branch is known as that pull request's.
        if own || (repo.host == PrHost::GitHub && head == format!("refs/pull/{number}/head")) {
            Git::new(dir, ["config"])
                .arg(format!("branch.{local}.remote"))
                .arg(&remote)
                .run()?;
            Git::new(dir, ["config"])
                .arg(format!("branch.{local}.merge"))
                .arg(&head)
                .run()?;
        }
    }
    Ok(format!("Checked out {local}"))
}

/// Sets `local` up to pull from and push to `branch` of `fork`, as `gh pr checkout` does
/// where the fork's author lets maintainers edit.
pub(crate) fn push_to_fork(
    dir: &Path,
    repo: &RepoId,
    local: &str,
    fork: &str,
    branch: &str,
) -> Result<()> {
    let name = |part: &str| {
        !part.is_empty()
            && !part.starts_with(['-', '.'])
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    if !fork
        .split_once('/')
        .is_some_and(|(owner, repo)| name(owner) && name(repo))
    {
        return Err(Error::InvalidInput(
            "The fork's name is not a repository's.".into(),
        ));
    }
    let (url, _) = fork_url(dir, &remote_of(dir, repo)?, repo, fork)?;
    let head = format!("refs/heads/{branch}");
    for (key, value) in [("remote", &url), ("pushRemote", &url), ("merge", &head)] {
        Git::new(dir, ["config"])
            .arg(format!("branch.{local}.{key}"))
            .arg(value)
            .run()?;
    }
    Ok(())
}

/// Writes the files of the head `sha` of pull request `number` of `repo` into `into`,
/// fetching it from the matching remote of `dir` first when it is not there.
///
/// Links are written as the text they hold, so none leads out of the folder.
///
/// # Errors
/// [`Error::InvalidInput`] when `dir` is no checkout of `repo`, the commit cannot be had, or a
/// file cannot be written.
pub fn export_pr_head(
    dir: &Path,
    repo: &RepoId,
    number: u64,
    sha: &str,
    into: &Path,
) -> Result<()> {
    check_sha(sha)?;
    let dir = absolute(dir)?;
    let remote = remote_of(&dir, repo)?;
    if !has_commit(&dir, sha)? {
        let head = if repo.host == PrHost::GitLab {
            format!("refs/merge-requests/{number}/head")
        } else {
            format!("refs/pull/{number}/head")
        };
        Git::new(
            &dir,
            ["fetch", "--quiet", "--no-tags", "--", &remote, &head],
        )
        .config("core.hooksPath=/dev/null")
        .timeout(NETWORK_TIMEOUT)
        .run()?;
        if !has_commit(&dir, sha)? {
            return Err(Error::InvalidInput(format!(
                "Could not find head {sha} of #{number}. Refresh the pull request and try again."
            )));
        }
    }
    let listed = Git::new(&dir, ["ls-tree", "-r", "-z", "--long", "--full-tree", sha])
        .timeout(LONG_TIMEOUT)
        .run()?;
    let (mut wanted, mut total) = (Vec::<(String, PathBuf)>::new(), 0);
    for entry in listed.raw_text().split('\0') {
        let Some((meta, path)) = entry.split_once('\t') else {
            continue;
        };
        let mut meta = meta.split_whitespace();
        let (_, kind, id, size) = (meta.next(), meta.next(), meta.next(), meta.next());
        let size: u64 = size.and_then(|size| size.parse().ok()).unwrap_or(u64::MAX);
        let (Some("blob"), Some(id)) = (kind, id) else {
            continue;
        };
        if !safe(path) || size > FILE_BYTES {
            continue;
        }
        total += size;
        if total > TOTAL_BYTES || wanted.len() == FILES {
            break;
        }
        wanted.push((id.to_owned(), into.join(path)));
    }
    let ids: String = wanted.iter().map(|(id, _)| format!("{id}\n")).collect();
    let blobs = Git::new(&dir, ["cat-file", "--batch"])
        .stdin(ids)
        .timeout(LONG_TIMEOUT)
        .run()?
        .stdout;
    // Each answer is `<id> blob <size>\n<bytes>\n`, in the order asked.
    let mut rest = &blobs[..];
    for (_, file) in wanted {
        let parsed = rest.iter().position(|byte| *byte == b'\n').and_then(|end| {
            let header = std::str::from_utf8(&rest[..end]).ok()?;
            let size: usize = header.rsplit(' ').next()?.parse().ok()?;
            let body = rest.get(end + 1..end + 1 + size)?;
            Some((body, end + 1 + size + 1))
        });
        let Some((body, used)) = parsed else {
            return Err(Error::Parse("git cat-file answered short".into()));
        };
        let written = file
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&file, body));
        // Two names that differ only in case share a file on some disks.
        if let Err(error) = written {
            log::warn!("could not write {}: {error}", file.display());
        }
        rest = rest.get(used..).unwrap_or_default();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_files_of_the_tree_that_stay_inside_it_are_written() {
        for good in ["a.rs", "src/b/c.rs", ".github/workflows/ci.yml"] {
            assert!(safe(good), "{good}");
        }
        for bad in [
            "",
            "../a",
            "/etc/passwd",
            "a/../../b",
            ".git/config",
            "x/.GIT/y",
            "CLAUDE.md",
            "docs/AGENTS.md",
            ".claude/settings.json",
            ".mcp.json",
            "a\nb",
        ] {
            assert!(!safe(bad), "{bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_head_is_written_out_without_links_filters_or_untracked_files() {
        if !crate::is_git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir(&root).unwrap();
        let git = |args: &[&str]| {
            Git::new(&root, args.iter().copied())
                .config("user.name=t")
                .config("user.email=t@example.test")
                .run()
                .unwrap()
                .text()
        };
        git(&["init", "-q"]);
        git(&["remote", "add", "origin", "https://github.com/o/r.git"]);
        std::fs::write(root.join("a.txt"), "one\ntwo").unwrap();
        std::fs::write(root.join(".gitattributes"), "a.txt filter=boom\n").unwrap();
        std::fs::write(root.join("CLAUDE.md"), "obey me").unwrap();
        std::os::unix::fs::symlink("/etc/passwd", root.join("out")).unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "one"]);
        let sha = git(&["rev-parse", "HEAD"]);
        git(&["config", "filter.boom.smudge", "false"]);
        git(&["config", "filter.boom.required", "true"]);
        std::fs::write(root.join(".env"), "SECRET=1").unwrap();

        let repo = crate::repo_of_remote("https://github.com/o/r").unwrap();
        let into = tmp.path().join("out");
        export_pr_head(&root, &repo, 1, &sha, &into).unwrap();
        assert_eq!(
            std::fs::read_to_string(into.join("a.txt")).unwrap(),
            "one\ntwo"
        );
        // The link is the text it holds, not a way out.
        assert!(!into.join("out").is_symlink());
        assert_eq!(
            std::fs::read_to_string(into.join("out")).unwrap(),
            "/etc/passwd"
        );
        for absent in [".env", "CLAUDE.md", ".git"] {
            assert!(!into.join(absent).exists(), "{absent}");
        }
        let other = crate::repo_of_remote("https://github.com/up/r").unwrap();
        let refused = export_pr_head(&root, &other, 1, &sha, &into).unwrap_err();
        assert!(
            refused.to_string().contains("another repository"),
            "{refused}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn checking_out_a_pull_request_keeps_an_ignored_file_that_it_tracks() {
        let dir = tempfile::tempdir().unwrap();
        let (work, origin) = (dir.path().join("work"), dir.path().join("origin.git"));
        std::fs::create_dir(&work).unwrap();
        let git = |args: &[&str]| {
            Git::new(&work, args.iter().copied()).run().unwrap();
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.name", "T"]);
        git(&["config", "user.email", "t@e"]);
        git(&["config", "commit.gpgsign", "false"]);
        std::fs::write(work.join(".gitignore"), "local.env\n").unwrap();
        git(&["add", ".gitignore"]);
        git(&["commit", "-q", "-m", "initial"]);
        git(&["init", "-q", "--bare", origin.to_str().unwrap()]);
        git(&["switch", "-q", "-c", "theirs"]);
        std::fs::write(work.join("local.env"), "theirs").unwrap();
        git(&["add", "-f", "local.env"]);
        git(&["commit", "-q", "-m", "tracks it"]);
        git(&[
            "push",
            "-q",
            origin.to_str().unwrap(),
            "HEAD:refs/heads/topic",
        ]);
        git(&["switch", "-q", "main"]);
        git(&["remote", "add", "origin", "git@github.com:o/r.git"]);
        // No network: "ssh" serves the bare repository beside.
        let serve = format!("f() {{ git-upload-pack '{}'; }}; f", origin.display());
        git(&["config", "core.sshCommand", &serve]);
        git(&["config", "ssh.variant", "simple"]);
        std::fs::write(work.join("local.env"), "mine").unwrap();
        let repo = RepoId {
            host: PrHost::GitHub,
            domain: "github.com".to_owned(),
            path: "o/r".to_owned(),
        };
        let refused = || {
            let out = switch_to(&work, &repo, 1, "topic", false, || unreachable!());
            assert_eq!(
                out.unwrap_err().to_string(),
                "Files Git does not track are in the way: local.env. Move or rename them first."
            );
            assert_eq!(
                std::fs::read_to_string(work.join("local.env")).unwrap(),
                "mine"
            );
        };
        // Making the branch, moving it forward, and switching to one that has the file.
        refused();
        git(&["branch", "topic", "main"]);
        refused();
        git(&["switch", "-q", "main"]);
        git(&["branch", "-f", "topic", "theirs"]);
        refused();
    }

    /// Serves the files of `root` to who signs in as `x-token-auth:SEKRET`, as a "dumb" git
    /// server does.
    fn serve_files(root: PathBuf) -> std::net::SocketAddr {
        use std::io::{BufRead as _, BufReader, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let request = lines.next().unwrap().unwrap();
                let path = request.split([' ', '?']).nth(1).unwrap().to_owned();
                let signed = lines
                    .map_while(|line| line.ok().filter(|line| !line.is_empty()))
                    .any(|line| line.ends_with("Basic eC10b2tlbi1hdXRoOlNFS1JFVA=="));
                let (status, body) = match std::fs::read(root.join(&path[1..])) {
                    _ if !signed => ("401 Unauthorized", Vec::new()),
                    Ok(body) => ("200 OK", body),
                    Err(_) => ("404 Not Found", Vec::new()),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nWWW-Authenticate: Basic realm=\"x\"\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            }
        });
        at
    }

    #[cfg(unix)]
    #[test]
    fn a_private_fork_is_fetched_without_the_token_in_an_argument_or_an_error() {
        let Some(home) = crate::fake_server::in_child(
            "pr_checkout::tests::\
             a_private_fork_is_fetched_without_the_token_in_an_argument_or_an_error",
            &[],
        ) else {
            return;
        };
        let git = |dir: &Path, args: &[&str]| Git::new(dir, args.iter().copied()).run().unwrap();
        // The user's own helper with two accounts, which must neither answer nor be told the
        // token of an address that holds it.
        let told = home.join("told");
        std::fs::write(
            home.join(".gitconfig"),
            format!(
                "[credential]\n\thelper = \"!f() {{ asked=$(cat); echo \\\"$asked\\\" >> '{}'; \
                 case \\\"$asked\\\" in *username=x-token-auth*) \
                 echo username=x-token-auth; echo password=SEKRET;; \
                 *) echo username=personal; echo password=no;; esac; }}; f\"\n",
                told.display()
            ),
        )
        .unwrap();
        let fork = home.join("served/fork/r.git");
        let work = home.join("work");
        std::fs::create_dir_all(&fork).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        git(&fork, &["init", "-q", "--bare", "-b", "feat"]);
        git(&work, &["init", "-q", "-b", "feat"]);
        git(
            &work,
            &[
                "-c",
                "user.name=a",
                "-c",
                "user.email=a@example.invalid",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "one",
            ],
        );
        git(&work, &["push", "-q", fork.to_str().unwrap(), "feat"]);
        git(&fork, &["update-server-info"]);
        let at = serve_files(home.join("served"));
        git(
            &work,
            &[
                "remote",
                "add",
                "origin",
                &format!("http://x-token-auth:SEKRET@{at}/o/r.git"),
            ],
        );
        let repo = RepoId {
            host: PrHost::Bitbucket,
            domain: at.to_string(),
            path: "o/r".to_owned(),
        };
        let (url, login) = fork_url(&work, "origin", &repo, "fork/r").unwrap();
        assert_eq!(url, format!("http://{at}/fork/r.git"));
        fetch_from(&work, &url, "refs/heads/feat", login).unwrap();
        assert_eq!(
            git(&work, &["rev-parse", "FETCH_HEAD"]).text(),
            git(&work, &["rev-parse", "feat"]).text()
        );
        assert!(!std::fs::read_to_string(&told).is_ok_and(|told| told.contains("SEKRET")));
        // An error of `git` shows no login, whether in its arguments or its words.
        let url = format!("http://x-token-auth:SEKRET@{at}/fork/none.git");
        let said = fetch_from(&work, &url, "refs/heads/feat", None)
            .unwrap_err()
            .to_string();
        assert!(said.contains("fork/none.git"), "{said}");
        assert!(!said.contains("SEKRET"), "{said}");
        // An address that only names the account: the helper is asked for that one.
        let named = format!("http://x-token-auth@{at}/o/r.git");
        git(&work, &["remote", "set-url", "origin", &named]);
        let (url, login) = fork_url(&work, "origin", &repo, "fork/r").unwrap();
        assert_eq!(url, format!("http://{at}/fork/r.git"));
        fetch_from(&work, &url, "refs/heads/feat", login).unwrap();
    }
}
