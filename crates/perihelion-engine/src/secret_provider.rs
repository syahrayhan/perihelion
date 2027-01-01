//! 1Password as a secret provider: a credential field may hold a reference like
//! `op://vault/item/field` instead of the value. The `op` program reads it when
//! the value is needed.
//!
//! Who can read a value: this process, which keeps what it read in memory until
//! Refresh or exit, and whatever the value is then handed to (an agent's
//! environment, a request). It is never written to the database, a file or a
//! log; the reference, which is no secret, is what Settings keeps. A reference
//! is never passed on as if it were the value: without a provider it fails.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::settings::AppSettings;
use crate::text_generation::{brief, run};

const PREFIX: &str = "op://";
/// T3 Code's limit on one read; an unlock prompt counts.
const READ_TIMEOUT: Duration = Duration::from_secs(45);
/// How long quitting waits for the running reads to end.
const QUIT_WAIT: Duration = Duration::from_secs(3);
const VALUE_BYTES: u64 = 64 * 1024;
const TEXT_LIMIT: usize = 500;

/// The 1Password account references are read from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretProvider {
    pub name: String,
    /// The account shorthand, sign-in address or ID from `op account list`.
    pub account: String,
}

/// The `op` program and what it has read. Values: never print this.
#[derive(Default)]
pub(crate) struct OnePassword {
    /// `None` runs nothing: the in-memory engine of tests.
    program: Option<PathBuf>,
    read: HashMap<(String, String), String>,
    /// Set when the app quits: running reads end and none starts.
    quitting: Arc<AtomicBool>,
    running: Arc<AtomicUsize>,
}

impl OnePassword {
    pub(crate) fn real() -> Self {
        Self {
            program: Some("op".into()),
            ..Self::default()
        }
    }
}

impl AppSettings {
    /// The account a reference without a name reads from: the first, until that
    /// one is removed or replaced, and then no other in its place.
    pub fn unnamed_secret_provider(&self) -> Option<&SecretProvider> {
        match &self.unnamed_secret_account {
            Some(account) => self.secret_providers().find(|p| p.account == *account),
            None => self.secret_provider.as_ref(),
        }
    }

    /// The 1Password accounts, the one added first first.
    pub fn secret_providers(&self) -> impl Iterator<Item = &SecretProvider> {
        self.secret_provider
            .iter()
            .chain(&self.extra_secret_providers)
    }
}

/// The account `value` names, as in `op://Work@vault/item/field`, and what
/// follows: `vault/item/field`. `None` when it is no reference.
pub fn split_secret_reference(value: &str) -> Option<(Option<&str>, &str)> {
    let rest = value.strip_prefix(PREFIX)?;
    let first = rest.split('/').next().unwrap_or_default();
    Some(match first.split_once('@') {
        Some((name, _)) => {
            let path = &rest[name.len() + 1..];
            // A whole reference pasted after the name the picker put there.
            (Some(name), path.strip_prefix(PREFIX).unwrap_or(path))
        }
        None => (None, rest),
    })
}

/// Whether a credential field holds a reference and not a value.
pub fn is_secret_reference(value: &str) -> bool {
    value.starts_with(PREFIX)
}

fn check_reference(reference: &str) -> Result<()> {
    let parts = reference.strip_prefix(PREFIX).unwrap_or_default();
    let parts: Vec<&str> = parts.split('/').collect();
    let fine = (3..=4).contains(&parts.len())
        && parts.iter().all(|part| !part.is_empty())
        && reference.len() <= TEXT_LIMIT
        && !reference.chars().any(char::is_control);
    fine.then_some(()).ok_or_else(|| {
        Error::Invalid(format!(
            "Use a 1Password reference like {PREFIX}vault/item/field."
        ))
    })
}

impl Engine {
    fn onepassword(&self) -> std::sync::MutexGuard<'_, OnePassword> {
        self.inner
            .onepassword
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `program` as `op`, for tests.
    pub fn set_onepassword_program(&self, program: PathBuf) {
        let mut op = self.onepassword();
        op.program = Some(program);
        op.read.clear();
    }

    /// Adds a 1Password account, or changes the one of the same name.
    pub fn set_secret_provider(&self, provider: SecretProvider) -> Result<AppSettings> {
        let name = provider.name.trim().to_owned();
        let account = provider.account.trim().to_owned();
        let fine = |text: &str| {
            !text.is_empty() && text.len() <= TEXT_LIMIT && !text.chars().any(char::is_control)
        };
        // A reference spells the name before an `@`, ahead of the vault.
        if !fine(&name) || name.contains(['@', '/']) || !fine(&account) || account.starts_with('-')
        {
            return Err(Error::Invalid(
                "Enter a name without @ or / and the 1Password account.".into(),
            ));
        }
        self.save_secret_providers(|providers| {
            let new = SecretProvider { name, account };
            match providers.iter_mut().find(|old| old.name == new.name) {
                Some(old) => *old = new,
                None => providers.push(new),
            }
        })
    }

    /// Removes the account called `name`. 1Password is not touched.
    pub fn remove_secret_provider(&self, name: &str) -> Result<AppSettings> {
        self.save_secret_providers(|providers| providers.retain(|old| old.name != name))
    }

    fn save_secret_providers(
        &self,
        change: impl FnOnce(&mut Vec<SecretProvider>),
    ) -> Result<AppSettings> {
        let saved = self.update_settings(|s| {
            let mut providers: Vec<SecretProvider> = s.secret_providers().cloned().collect();
            let before = (providers.first().cloned(), providers.len());
            change(&mut providers);
            // References without a name stay with their account. The only one,
            // saved anew under its name, is the same account put right.
            if let (Some(first), count) = before
                && s.unnamed_secret_account.is_none()
                && providers.first().is_none_or(|p| p.account != first.account)
                && (count > 1 || providers.is_empty())
            {
                s.unnamed_secret_account = Some(first.account);
            }
            let mut providers = providers.into_iter();
            s.secret_provider = providers.next();
            s.extra_secret_providers = providers.collect();
        })?;
        self.refresh_secret_references();
        Ok(saved)
    }

    /// Forgets what was read, so the next use reads it again.
    pub fn refresh_secret_references(&self) {
        self.onepassword().read.clear();
    }

    /// Ends every running `op`. Call it when the app quits.
    pub fn stop_secret_reads(&self) {
        let (quitting, running) = {
            let op = self.onepassword();
            (op.quitting.clone(), op.running.clone())
        };
        quitting.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + QUIT_WAIT;
        while running.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Reads `reference` now to see that it works, and keeps nothing. Blocks.
    pub fn check_secret_reference(&self, reference: &str) -> Result<()> {
        self.read_secret_reference(reference.trim()).map(|_| ())
    }

    /// The value `value` stands for: itself, or what its reference names.
    /// Blocks for a reference not read yet.
    pub(crate) fn resolve_secret(&self, value: String) -> Result<String> {
        if !is_secret_reference(&value) {
            return Ok(value);
        }
        let account = self.provider_for_reference(&value)?.account;
        let key = (account, value);
        if let Some(read) = self.onepassword().read.get(&key) {
            return Ok(read.clone());
        }
        let read = self.read_secret_reference(&key.1)?;
        self.onepassword().read.insert(key, read.clone());
        Ok(read)
    }

    /// What a value typed in a secret card stands for. A reference is read
    /// anew, so that a try after unlocking 1Password works.
    pub(crate) fn card_value(&self, typed: &str) -> Result<String> {
        if !is_secret_reference(typed) {
            return Ok(typed.to_owned());
        }
        let provider = self.provider_for_reference(typed)?;
        self.read_secret_reference(typed).map_err(|error| {
            log::warn!("a card's 1Password reference was not read: {error}");
            Error::Invalid(format!(
                "Could not read the secret from the secret provider \"{}\". Unlock it and try \
                 again, or enter the value.",
                provider.name
            ))
        })
    }

    fn provider_for_reference(&self, reference: &str) -> Result<SecretProvider> {
        let named = split_secret_reference(reference).and_then(|(name, _)| name);
        let settings = self.settings()?;
        let found = match named {
            Some(name) => settings.secret_providers().find(|p| p.name == name),
            None => settings.unnamed_secret_provider(),
        };
        found.cloned().ok_or_else(|| {
            Error::Invalid(match named {
                Some(name) => format!(
                    "There is no 1Password account called {name}. Add it in Settings → Secrets."
                ),
                None if settings.secret_providers().next().is_some() => "The 1Password \
                    account this reference was read from is gone. Pick an account beside the field."
                    .into(),
                None => "This value is a 1Password reference. Add 1Password in Settings → Secrets."
                    .into(),
            })
        })
    }

    fn read_secret_reference(&self, reference: &str) -> Result<String> {
        let path = split_secret_reference(reference).map_or("", |(_, path)| path);
        let plain = format!("{PREFIX}{path}");
        check_reference(&plain)?;
        let account = self.provider_for_reference(reference)?.account;
        let (program, quitting, running) = {
            let op = self.onepassword();
            (op.program.clone(), op.quitting.clone(), op.running.clone())
        };
        let program =
            program.ok_or_else(|| Error::Invalid("The 1Password CLI is not set up.".into()))?;
        let mut command = Command::new(program);
        // The reference names a secret and is none; the value never is an argument.
        command
            .args(["read", "--no-newline", "--account", &account, "--", &plain])
            .env("PATH", perihelion_acp::login_path());
        running.fetch_add(1, Ordering::SeqCst);
        let out = perihelion_git::cancellable(quitting, || {
            run(
                "The 1Password CLI (op)",
                &mut command,
                None,
                READ_TIMEOUT,
                VALUE_BYTES,
            )
        });
        running.fetch_sub(1, Ordering::SeqCst);
        let out = out.map_err(Error::Invalid)?;
        if !out.status.success() {
            return Err(Error::Invalid(format!(
                "1Password couldn't read {reference}: {}",
                brief(&String::from_utf8_lossy(&out.stderr))
            )));
        }
        String::from_utf8(out.stdout)
            .ok()
            .filter(|value| !value.is_empty() && !value.contains('\0'))
            .ok_or_else(|| Error::Invalid(format!("1Password returned no text for {reference}.")))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::Path;

    use super::*;
    use crate::EnvVar;

    const VALUE: &str = "value-from-the-vault";

    /// A fake `op`: says its arguments to a file and prints the value, or fails
    /// for a reference holding `locked`.
    fn fake_op(dir: &Path) -> PathBuf {
        let program = dir.join("op");
        let script = format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\ncase \"$*\" in *locked*) echo 'vault is locked' >&2; exit 1;; esac\nprintf '%s' '{VALUE}'\n",
            dir.join("asked").display()
        );
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        program
    }

    #[test]
    fn a_reference_is_read_when_needed_and_only_the_reference_is_saved() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("db.sqlite");
        let engine = Engine::on_file(&dir.path().join("data"), &db).unwrap();
        engine.set_onepassword_program(fake_op(dir.path()));
        let row = |value: &str| EnvVar {
            name: "KEY".into(),
            value: value.into(),
            ..EnvVar::default()
        };
        engine
            .set_provider_env("codex", vec![row("op://v/item/field")])
            .unwrap();

        // No provider: it fails, and the reference is not passed on as a value.
        let error = engine.provider_env("codex").unwrap_err().to_string();
        assert!(error.contains("Settings → Secrets"), "{error}");
        engine
            .set_secret_provider(SecretProvider {
                name: "Work".into(),
                account: "my.1password.com".into(),
            })
            .unwrap();
        let env = engine.provider_env("codex").unwrap();
        assert_eq!(env, [("KEY".to_owned(), VALUE.to_owned())]);
        // Read once, kept until Refresh.
        engine.provider_env("codex").unwrap();
        let asked = || std::fs::read_to_string(dir.path().join("asked")).unwrap();
        assert_eq!(
            asked(),
            "read --no-newline --account my.1password.com -- op://v/item/field\n"
        );
        engine.refresh_secret_references();
        engine.provider_env("codex").unwrap();
        assert_eq!(asked().lines().count(), 2);

        let locked = engine.check_secret_reference("op://v/locked/field");
        assert!(locked.unwrap_err().to_string().contains("vault is locked"));
        assert!(engine.check_secret_reference("op://v/item").is_err());
        assert!(
            engine
                .set_secret_provider(SecretProvider {
                    name: "x".into(),
                    account: "--reveal".into(),
                })
                .is_err()
        );

        let settings = serde_json::to_string(&engine.settings().unwrap()).unwrap();
        assert!(!settings.contains(VALUE));
        for entry in std::fs::read_dir(dir.path()).unwrap().flatten() {
            let name = entry.file_name();
            if entry.path().is_file() && name != "op" {
                let bytes = std::fs::read(entry.path()).unwrap();
                assert!(!bytes.windows(VALUE.len()).any(|w| w == VALUE.as_bytes()));
            }
        }
    }

    #[test]
    fn a_reference_names_its_account_and_the_first_one_needs_no_name() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        engine.set_onepassword_program(fake_op(dir.path()));
        let provider = |name: &str, account: &str| SecretProvider {
            name: name.into(),
            account: account.into(),
        };
        engine
            .set_secret_provider(provider("Work", "work.example"))
            .unwrap();
        engine
            .set_secret_provider(provider("Home", "home.example"))
            .unwrap();
        assert!(engine.set_secret_provider(provider("a@b", "x")).is_err());
        for reference in [
            "op://v/item/field",
            "op://Home@v/item/field",
            "op://Home@op://v/item/two",
        ] {
            engine.check_secret_reference(reference).unwrap();
        }
        let asked = std::fs::read_to_string(dir.path().join("asked")).unwrap();
        assert_eq!(
            asked.lines().collect::<Vec<_>>(),
            [
                "read --no-newline --account work.example -- op://v/item/field",
                "read --no-newline --account home.example -- op://v/item/field",
                "read --no-newline --account home.example -- op://v/item/two",
            ]
        );
        engine.remove_secret_provider("Home").unwrap();
        let gone = engine.check_secret_reference("op://Home@v/item/field");
        assert!(gone.unwrap_err().to_string().contains("called Home"));
        engine.remove_secret_provider("Work").unwrap();
        assert_eq!(engine.settings().unwrap().secret_providers().count(), 0);
    }

    #[test]
    fn a_reference_without_a_name_never_moves_to_another_account() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        engine.set_onepassword_program(fake_op(dir.path()));
        let add = |name: &str, account: &str| {
            let (name, account) = (name.into(), account.into());
            engine
                .set_secret_provider(SecretProvider { name, account })
                .unwrap();
        };
        let read = || engine.check_secret_reference("op://v/item/field");
        let refused = || read().unwrap_err().to_string().contains("Pick an account");
        // The only account, put right, keeps them.
        add("Work", "wrok.example");
        add("Work", "work.example");
        add("Home", "home.example");
        read().unwrap();
        engine.remove_secret_provider("Work").unwrap();
        assert!(refused());
        // Another one under the old name is another account.
        add("Work", "other.example");
        assert!(refused());
        // The account itself, back again, is theirs.
        add("Old", "work.example");
        read().unwrap();
        let asked = std::fs::read_to_string(dir.path().join("asked")).unwrap();
        assert!(
            asked
                .lines()
                .all(|line| line.contains("--account work.example")),
            "{asked}"
        );
        // Replacing it while others remain refuses them too.
        engine
            .update_settings(|s| s.unnamed_secret_account = None)
            .unwrap();
        add("Home", "new.example");
        assert!(refused());
        // So does removing it while the same account stays under another name.
        engine
            .update_settings(|s| {
                s.unnamed_secret_account = None;
                s.secret_provider = None;
                s.extra_secret_providers.clear();
            })
            .unwrap();
        add("Work", "work.example");
        add("Home", "home.example");
        add("Office", "work.example");
        engine.remove_secret_provider("Work").unwrap();
        read().unwrap();
        let asked = std::fs::read_to_string(dir.path().join("asked")).unwrap();
        let last = asked.lines().last().unwrap();
        assert!(last.contains("--account work.example"), "{last}");
    }

    #[test]
    fn quitting_ends_a_running_read_and_starts_none() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let program = dir.path().join("op");
        let started = dir.path().join("pid");
        let script = format!(
            "#!/bin/sh\necho $$ >> '{}'\nexec sleep 30\n",
            started.display()
        );
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        engine.set_onepassword_program(program);
        engine
            .set_secret_provider(SecretProvider {
                name: "Work".into(),
                account: "my".into(),
            })
            .unwrap();
        let reading = engine.clone();
        let read = std::thread::spawn(move || reading.check_secret_reference("op://v/item/field"));
        let pid = loop {
            let pid = std::fs::read_to_string(&started).unwrap_or_default();
            if pid.ends_with('\n') {
                break pid.trim().to_owned();
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let quit = Instant::now();
        engine.stop_secret_reads();
        assert!(quit.elapsed() < QUIT_WAIT);
        assert!(read.join().unwrap().is_err());
        let alive = Command::new("kill").args(["-0", &pid]).output().unwrap();
        assert!(!alive.status.success(), "op is still running");
        assert!(engine.check_secret_reference("op://v/item/field").is_err());
        assert_eq!(
            std::fs::read_to_string(&started).unwrap().lines().count(),
            1
        );
    }
}
