//! The folders a user gives a second Claude or Codex, and the Codex account
//! folder that keeps one sign-in beside chats shared with another.
//!
//! Perihelion never deletes a folder chosen here: see
//! [`ProviderAccount::has_own_folders`].

use std::io;
use std::path::{Component, Path, PathBuf};

use crate::accounts::ProviderAccount;
use crate::error::{Error, Result};

/// What the user typed. Both are optional.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccountFolders {
    /// Claude's or Codex's config folder, instead of one Perihelion makes.
    pub config: String,
    /// Codex only: holds this sign-in, while everything else is read from and
    /// written to the config folder.
    pub account: String,
}

impl AccountFolders {
    pub fn is_empty(&self) -> bool {
        self.config.trim().is_empty() && self.account.trim().is_empty()
    }
}

/// What a new folder is checked against.
pub(crate) struct Known<'a> {
    pub data_dir: &'a Path,
    pub home: &'a Path,
    /// Where each terminal login lives, which only its own instance takes over.
    pub own: Vec<(&'static str, PathBuf)>,
    /// Every account, with the folder Perihelion made or was given for it.
    pub accounts: Vec<(&'a ProviderAccount, PathBuf)>,
}

/// `path` with its existing part resolved, so two spellings of one folder match.
fn real_path(path: &Path) -> PathBuf {
    let mut missing = Vec::new();
    let mut at = path;
    loop {
        if let Ok(real) = std::fs::canonicalize(at) {
            return missing
                .iter()
                .rev()
                .fold(real, |path, name| path.join(name));
        }
        match (at.parent(), at.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name);
                at = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// A typed folder as a path, `None` when nothing was typed.
fn typed_path(typed: &str, home: &Path) -> Result<Option<PathBuf>> {
    let typed = typed.trim();
    if typed.is_empty() {
        return Ok(None);
    }
    let path = match typed.strip_prefix('~') {
        Some("") => home.to_path_buf(),
        Some(rest) => match rest.strip_prefix(['/', std::path::MAIN_SEPARATOR]) {
            Some(rest) => home.join(rest),
            None => PathBuf::from(typed),
        },
        None => PathBuf::from(typed),
    };
    if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
        return Err(Error::Invalid(format!(
            "`{typed}` is not a full path. Start the folder with `/` or `~`, without `..`."
        )));
    }
    Ok(Some(real_path(&path)))
}

/// The folders of a new `provider` account as `typed`: the config folder and the
/// account folder. Both `None` when the user gave none. Nothing is made yet.
pub(crate) fn resolve(
    provider: &str,
    typed: &AccountFolders,
    known: &Known<'_>,
) -> Result<(Option<PathBuf>, Option<PathBuf>)> {
    if typed.is_empty() {
        return Ok((None, None));
    }
    if !crate::accounts::supported_named_provider(provider) {
        return Err(Error::Invalid(
            "Only Claude Code and Codex take a folder of their own.".into(),
        ));
    }
    let account = typed_path(&typed.account, known.home)?;
    if account.is_some() && provider != "codex" {
        return Err(Error::Invalid("Only Codex has an account folder.".into()));
    }
    let own = |wanted: &str| {
        known
            .own
            .iter()
            .find(|(id, _)| *id == wanted)
            .map(|(_, home)| real_path(home))
    };
    // With an account folder alone, the chats of the terminal's Codex are shared.
    let config = match typed_path(&typed.config, known.home)? {
        Some(config) => config,
        None => own(provider).ok_or_else(|| Error::Invalid("Give a config folder.".into()))?,
    };
    let data = real_path(known.data_dir);
    for folder in std::iter::once(&config).chain(&account) {
        if folder.starts_with(&data) || data.starts_with(folder) {
            return Err(Error::Invalid(format!(
                "{} holds Perihelion's own data. Pick another folder.",
                folder.display()
            )));
        }
    }
    let taken = |folder: &Path| {
        Error::Invalid(format!(
            "Another provider already runs on {}. Pick a folder of its own.",
            folder.display()
        ))
    };
    // (provider, the folder it signs in to, the folder it keeps chats in)
    let others: Vec<(&str, PathBuf, PathBuf)> = known
        .own
        .iter()
        .map(|(id, home)| (*id, real_path(home), real_path(home)))
        .chain(known.accounts.iter().map(|(other, home)| {
            let home = real_path(home);
            let chats = other.config_dir.as_deref().map_or(home.clone(), real_path);
            (other.provider_id.as_str(), home, chats)
        }))
        .collect();
    let signs_in_to = account.as_ref().unwrap_or(&config);
    if others.iter().any(|(_, home, _)| home == signs_in_to) && account.is_some() {
        return Err(taken(signs_in_to));
    }
    match &account {
        Some(account) => {
            if account.starts_with(&config) || config.starts_with(account) {
                return Err(Error::Invalid(
                    "The account folder must be outside the config folder.".into(),
                ));
            }
            if others.iter().any(|(_, _, chats)| chats == account) {
                return Err(taken(account));
            }
            // Only Codex accounts share their chats, and never another's sign-in folder.
            if others.iter().any(|(id, home, chats)| {
                (chats == &config && *id != "codex") || (home == &config && home != chats)
            }) {
                return Err(taken(&config));
            }
        }
        None => {
            if others
                .iter()
                .any(|(_, home, chats)| home == &config || chats == &config)
            {
                return Err(taken(&config));
            }
        }
    }
    Ok((Some(config), account))
}

/// Makes `folder`, private to the user, unless it is there.
pub(crate) fn make_folder(folder: &Path) -> Result<()> {
    perihelion_acp::prepare_profile("claude-code", folder, perihelion_acp::AuthMode::OfficialCli)
        .map_err(|e| Error::io(format!("creating {}", folder.display()), e))
}

/// What Codex writes per sign-in.
fn is_private(name: &str) -> bool {
    matches!(name, "auth.json" | "auth.lock" | "models_cache.json")
        || name
            .strip_prefix("models_cache.")
            .and_then(|rest| rest.strip_suffix(".json"))
            .is_some_and(|originator| !originator.is_empty() && !originator.contains('.'))
}

/// A database, which Codex opens in place through `CODEX_SQLITE_HOME`.
fn is_database(name: &str) -> bool {
    ["", "-wal", "-shm", "-journal"]
        .iter()
        .any(|end| name.ends_with(&format!(".sqlite{end}")))
}

const SHARED_FOLDERS: [&str; 11] = [
    "sessions",
    "archived_sessions",
    "sqlite",
    "shell_snapshots",
    "worktrees",
    "skills",
    "plugins",
    "cache",
    "logs",
    "mcp-oauth-locks",
    "thread-writer-locks",
];
/// Each folder keeps its own.
const LOCAL: [&str; 4] = ["log", "memories", "tmp", ".DS_Store"];
/// Codex may make these itself first. An empty one gives way to the link.
const REPLACEABLE: [&str; 3] = [
    "mcp-oauth-locks",
    "thread-writer-locks",
    ".sqlite-maintenance.lock",
];

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn symlink(target: &Path, link: &Path) -> io::Result<()> {
    if target.is_dir() {
        std::os::windows::fs::symlink_dir(target, link)
    } else {
        std::os::windows::fs::symlink_file(target, link)
    }
}

/// Makes `account` a Codex home that keeps its own sign-in and reads the rest
/// from `config`, as T3 Code's account folder does: everything in `config` is
/// linked into it, except the sign-in, the databases and the logs. Run again
/// before each use, so what Codex added since is shared too.
pub(crate) fn link_shared_home(config: &Path, account: &Path) -> Result<()> {
    let failed = |path: &Path, e: io::Error| Error::io(format!("linking {}", path.display()), e);
    make_folder(config)?;
    make_folder(account)?;
    if real_path(config) == real_path(account) {
        return Err(Error::Invalid(
            "The account folder must differ from the config folder.".into(),
        ));
    }
    let auth = account.join("auth.json");
    if auth.is_symlink() {
        return Err(Error::Invalid(format!(
            "{} is a link. The sign-in must be a real file of the account folder.",
            auth.display()
        )));
    }
    let names = |folder: &Path| -> Result<Vec<String>> {
        std::fs::read_dir(folder)
            .map_err(|e| failed(folder, e))?
            .map(|entry| {
                Ok(entry
                    .map_err(|e| failed(folder, e))?
                    .file_name()
                    .to_string_lossy()
                    .into_owned())
            })
            .collect()
    };
    for name in SHARED_FOLDERS {
        make_folder(&config.join(name))?;
    }
    for name in names(account)? {
        let link = account.join(&name);
        if ((name != "auth.json" && is_private(&name)) || is_database(&name)) && link.is_symlink() {
            std::fs::remove_file(&link).map_err(|e| failed(&link, e))?;
        }
    }
    for name in names(config)? {
        if is_private(&name) || is_database(&name) || LOCAL.contains(&name.as_str()) {
            continue;
        }
        let (link, target) = (account.join(&name), config.join(&name));
        match std::fs::symlink_metadata(&link) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(failed(&link, e)),
            Ok(meta) if meta.is_symlink() => {
                if std::fs::read_link(&link).is_ok_and(|to| to == target) {
                    continue;
                }
                std::fs::remove_file(&link).map_err(|e| failed(&link, e))?;
            }
            Ok(_) if REPLACEABLE.contains(&name.as_str()) => {
                // A folder with a lock in it may guard a live writer: it stays.
                if std::fs::remove_dir(&link)
                    .or_else(|_| std::fs::remove_file(&link))
                    .is_err()
                {
                    continue;
                }
            }
            Ok(_) => {
                return Err(Error::Invalid(format!(
                    "{} is there already and is not a link to the config folder. \
                     Use an account folder that holds only a sign-in.",
                    link.display()
                )));
            }
        }
        symlink(&target, &link).map_err(|e| failed(&link, e))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for name in ["data", "home/.codex", "home/.claude"] {
            std::fs::create_dir_all(root.join(name)).unwrap();
        }
        Fixture { _dir: dir, root }
    }

    fn folders(config: &str, account: &str) -> AccountFolders {
        AccountFolders {
            config: config.into(),
            account: account.into(),
        }
    }

    #[test]
    fn a_folder_is_resolved_and_never_one_that_is_taken() {
        let f = fixture();
        let (data, home) = (f.root.join("data"), f.root.join("home"));
        let other = ProviderAccount {
            id: "a".into(),
            provider_id: "codex".into(),
            config_dir: Some(home.join(".codex")),
            account_dir: Some(home.join("work")),
            ..Default::default()
        };
        let known = Known {
            data_dir: &data,
            home: &home,
            own: vec![
                ("claude-code", home.join(".claude")),
                ("codex", home.join(".codex")),
            ],
            accounts: vec![(&other, home.join("work"))],
        };
        let resolved = |provider: &str, config: &str, account: &str| {
            resolve(provider, &folders(config, account), &known)
        };

        assert_eq!(resolved("claude-code", "  ", "").unwrap(), (None, None));
        assert_eq!(
            resolved("claude-code", "~/.claude_personal", "").unwrap(),
            (Some(home.join(".claude_personal")), None)
        );
        // Two Codex sign-ins share the terminal's chats.
        assert_eq!(
            resolved("codex", "", "~/personal").unwrap(),
            (Some(home.join(".codex")), Some(home.join("personal")))
        );
        assert_eq!(
            resolved("codex", "~/.codex", "~/personal").unwrap(),
            (Some(home.join(".codex")), Some(home.join("personal")))
        );
        for (provider, config, account) in [
            ("claude-code", "relative/folder", ""),
            ("claude-code", "~/../elsewhere", ""),
            // Perihelion's data folder, inside it, and around it.
            ("claude-code", data.to_str().unwrap(), ""),
            ("claude-code", data.join("x").to_str().unwrap(), ""),
            ("claude-code", f.root.to_str().unwrap(), ""),
            // Another instance's.
            ("claude-code", "~/.claude", ""),
            ("claude-code", "~/.codex", ""),
            ("claude-code", "~/work", ""),
            ("codex", "~/.codex", ""),
            ("codex", "", "~/work"),
            ("codex", "~/work", "~/personal"),
            ("codex", "~/.claude", "~/personal"),
            ("codex", "~/.codex", "~/.codex/inside"),
            // Not for these.
            ("claude-code", "~/x", "~/y"),
            ("antigravity", "~/x", ""),
        ] {
            assert!(
                resolved(provider, config, account).is_err(),
                "{provider} {config:?} {account:?}"
            );
        }
        // Nothing is made by asking.
        assert!(!home.join("personal").exists());
    }

    #[cfg(unix)]
    #[test]
    fn an_account_folder_shares_everything_but_its_sign_in() {
        let f = fixture();
        let (config, account) = (f.root.join("home/.codex"), f.root.join("home/personal"));
        std::fs::write(config.join("config.toml"), "model = \"m\"\n").unwrap();
        std::fs::write(config.join("auth.json"), "work").unwrap();
        std::fs::write(config.join("state.sqlite"), "").unwrap();
        std::fs::create_dir_all(config.join("log")).unwrap();
        std::fs::create_dir_all(account.join("thread-writer-locks")).unwrap();
        std::fs::write(account.join("auth.json"), "personal").unwrap();

        link_shared_home(&config, &account).unwrap();
        // Run again after Codex added something: it is shared too.
        std::fs::write(config.join("history.jsonl"), "").unwrap();
        link_shared_home(&config, &account).unwrap();

        for name in [
            "config.toml",
            "sessions",
            "history.jsonl",
            "thread-writer-locks",
        ] {
            assert_eq!(
                std::fs::read_link(account.join(name)).unwrap(),
                config.join(name),
                "{name}"
            );
        }
        for name in ["state.sqlite", "log"] {
            assert!(!account.join(name).exists(), "{name}");
        }
        assert_eq!(
            std::fs::read_to_string(account.join("auth.json")).unwrap(),
            "personal"
        );

        // A whole Codex home copied into it is said, and left alone.
        let copied = f.root.join("home/copied");
        std::fs::create_dir_all(&copied).unwrap();
        std::fs::write(copied.join("config.toml"), "mine").unwrap();
        assert!(link_shared_home(&config, &copied).is_err());
        assert_eq!(
            std::fs::read_to_string(copied.join("config.toml")).unwrap(),
            "mine"
        );
    }
}
