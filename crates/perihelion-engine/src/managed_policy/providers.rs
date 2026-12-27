//! `limits.providers.instances`: what an administrator sets on every instance
//! of an agent, its accounts included, as T3 Code's policy does.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use perihelion_acp::isolation_vars;
use serde::Deserialize;

use crate::provider_instance::{HOME_VARS, scope_provider};
use crate::settings::{AppSettings, ProviderOverride};

/// The agents T3 Code's policy names, and what Perihelion calls them. Grok
/// Build's old name is accepted and pins nothing, as there.
const DRIVERS: [(&str, &str); 14] = [
    ("claudeAgent", "claude-code"),
    ("claude-code", "claude-code"),
    ("codex", "codex"),
    ("antigravity", "antigravity"),
    ("cursor", "cursor"),
    ("fx", "fx"),
    ("gemini", "gemini"),
    ("kiro", "kiro"),
    ("muse", "muse"),
    ("opencode", "opencode"),
    ("pi", "pi"),
    ("githubCopilot", "registry-github-copilot-cli"),
    ("acpRegistry", "acpRegistry"),
    ("grok", "grok"),
];

/// By the driver the policy names.
pub type Pins = BTreeMap<String, Pin>;

/// What the policy sets on one agent. `locked`: these win over the user's;
/// otherwise they only fill what the user left empty.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Pin {
    pub(crate) locked: bool,
    #[serde(default)]
    environment: Vec<PinnedVar>,
    #[serde(default)]
    binary_path: Option<String>,
    #[serde(default)]
    launch_args: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct PinnedVar {
    name: String,
    value: String,
}

/// `text` as a shell would split it, with single and double quotes; `None` for
/// a quote left open.
fn split_args(text: &str) -> Option<Vec<String>> {
    let (mut out, mut word, mut quote) = (Vec::new(), None::<String>, None::<char>);
    for c in text.chars() {
        match quote {
            Some(open) if c == open => quote = None,
            Some(_) => word.get_or_insert_default().push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            None if c.is_whitespace() => out.extend(word.take()),
            None => word.get_or_insert_default().push(c),
        }
    }
    out.extend(word);
    quote.is_none().then_some(out)
}

/// What is wrong with `pins`.
pub(super) fn check(pins: &Pins) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for (driver, pin) in pins {
        let Some((_, provider)) = DRIVERS.iter().find(|(name, _)| name == driver) else {
            return Err(format!("sets up {driver}, which is not a known agent"));
        };
        if !seen.insert(*provider) {
            return Err(format!("sets up {driver} under two names"));
        }
        if *provider == "acpRegistry" && (pin.binary_path.is_some() || pin.launch_args.is_some()) {
            return Err("gives agents you add one program or arguments for all".into());
        }
        let mut names = BTreeSet::new();
        if !pin.environment.iter().all(|var| {
            !var.name.is_empty()
                && !var.name.contains(['=', '\0'])
                && !var.value.contains('\0')
                && names.insert(var.name.as_str())
        }) {
            return Err(format!("has a variable for {driver} that can't be set"));
        }
        if pin
            .binary_path
            .as_deref()
            .is_some_and(|p| p.trim().is_empty())
            || pin
                .launch_args
                .as_deref()
                .is_some_and(|args| split_args(args).is_none_or(|args| args.is_empty()))
        {
            return Err(format!("has an empty or unreadable value for {driver}"));
        }
        let own_only: Vec<&str> = (pin.environment.iter())
            .map(|var| var.name.as_str())
            .filter(|name| moves_login(provider, name))
            .collect();
        if !own_only.is_empty() {
            log::warn!(
                "the managed policy's {} for {driver} holds for the own sign-in only, not for \
                 accounts",
                own_only.join(" and ")
            );
        }
    }
    Ok(())
}

/// Whether `name` says which login or folder `provider` uses.
fn moves_login(provider: &str, name: &str) -> bool {
    HOME_VARS.contains(&name)
        || name == "CLAUDE_SECURESTORAGE_CONFIG_DIR"
        || isolation_vars(provider).any(|var| var == name)
}

/// A policy moves the own sign-in only: on a named account such a variable
/// would run, and sign out, another login.
fn held_back(scope: &str, name: &str) -> bool {
    let provider = scope_provider(scope);
    scope != provider && moves_login(provider, name)
}

fn pin_of<'a>(pins: &'a Pins, scope: &str) -> Option<&'a Pin> {
    let provider = scope_provider(scope);
    if provider == "demo" {
        return None;
    }
    let of = |wanted: &str| {
        let mut names = DRIVERS.iter().filter(|(_, id)| *id == wanted);
        names.find_map(|(name, _)| pins.get(*name))
    };
    of(provider).or_else(|| {
        // Every agent the user added is `acpRegistry`.
        let added = !DRIVERS.iter().any(|(_, id)| *id == provider)
            || provider == "registry-github-copilot-cli";
        added.then(|| of("acpRegistry")).flatten()
    })
}

impl AppSettings {
    /// The program and arguments `scope` starts with: the user's own, with
    /// what the managed policy sets.
    pub fn launch_of(&self, scope: &str) -> Option<Cow<'_, ProviderOverride>> {
        let own = self.override_of(scope);
        let Some(pin) = pin_of(&self.pins, scope)
            .filter(|pin| pin.binary_path.is_some() || pin.launch_args.is_some())
        else {
            return own.map(Cow::Borrowed);
        };
        let mut over = own.cloned().unwrap_or_else(|| ProviderOverride {
            provider_id: scope.to_owned(),
            binary_path: None,
            extra_args: Vec::new(),
        });
        let empty = over
            .binary_path
            .as_deref()
            .is_none_or(|path| path.trim().is_empty());
        if pin.binary_path.is_some() && (pin.locked || empty) {
            over.binary_path.clone_from(&pin.binary_path);
        }
        if let Some(args) = pin.launch_args.as_deref().and_then(split_args)
            && (pin.locked || over.extra_args.is_empty())
        {
            over.extra_args = args;
        }
        Some(Cow::Owned(over))
    }

    /// Adds the policy's variables for `scope` to `vars`, which hold what the
    /// agent would get without them.
    pub(crate) fn pin_env(&self, scope: &str, vars: &mut Vec<(String, String)>) {
        let Some(pin) = pin_of(&self.pins, scope) else {
            return;
        };
        for var in &pin.environment {
            if held_back(scope, &var.name) {
                continue;
            }
            if pin.locked || !vars.iter().any(|(name, _)| *name == var.name) {
                vars.retain(|(name, _)| *name != var.name);
                vars.push((var.name.clone(), var.value.clone()));
            }
        }
    }

    /// The value the policy gives `name` for `scope`.
    pub(crate) fn pinned_var(&self, scope: &str, name: &str) -> Option<&str> {
        let var = pin_of(&self.pins, scope)?
            .environment
            .iter()
            .find(|var| var.name == name && !held_back(scope, name))?;
        Some(&var.value)
    }

    /// Whether the policy fixes the program and the arguments of `scope`.
    pub fn pinned_launch(&self, scope: &str) -> (bool, bool) {
        match pin_of(&self.pins, scope).filter(|pin| pin.locked) {
            Some(pin) => (pin.binary_path.is_some(), pin.launch_args.is_some()),
            None => (false, false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pins(json: &str) -> Pins {
        serde_json::from_str(json).unwrap()
    }

    fn settings(json: &str, own_path: Option<&str>) -> AppSettings {
        AppSettings {
            pins: pins(json),
            provider_overrides: vec![ProviderOverride {
                provider_id: "claude-code".into(),
                binary_path: own_path.map(str::to_owned),
                extra_args: vec!["--mine".into()],
            }],
            ..AppSettings::default()
        }
    }

    fn launch(settings: &AppSettings, scope: &str) -> (Option<String>, Vec<String>) {
        let over = settings.launch_of(scope).unwrap();
        (over.binary_path.clone(), over.extra_args.clone())
    }

    fn vars(settings: &AppSettings, scope: &str) -> Vec<(String, String)> {
        let mut vars = vec![("A".to_owned(), "mine".to_owned())];
        settings.pin_env(scope, &mut vars);
        vars
    }

    const PIN: &str = r#"{"claudeAgent": {"locked": true, "binaryPath": "/opt/claude",
        "launchArgs": "--flag 'two words'",
        "environment": [{"name": "A", "value": "pinned"}, {"name": "B", "value": "1"}]}}"#;

    #[test]
    fn a_locked_pin_wins_on_every_instance_and_an_unlocked_one_fills() {
        let pair = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        let locked = settings(PIN, Some("/mine/claude"));
        for scope in ["claude-code", "claude-code@work"] {
            let (path, args) = launch(&locked, scope);
            assert_eq!(path.as_deref(), Some("/opt/claude"));
            assert_eq!(args, ["--flag", "two words"]);
            assert_eq!(vars(&locked, scope), [pair("A", "pinned"), pair("B", "1")]);
        }
        assert_eq!(locked.pinned_launch("claude-code"), (true, true));
        assert!(locked.launch_of("codex").is_none());

        let filled = settings(&PIN.replace("true", "false"), Some("/mine/claude"));
        let (path, args) = launch(&filled, "claude-code");
        assert_eq!(path.as_deref(), Some("/mine/claude"));
        assert_eq!(args, ["--mine"]);
        assert_eq!(
            vars(&filled, "claude-code"),
            [pair("A", "mine"), pair("B", "1")]
        );
        assert_eq!(filled.pinned_launch("claude-code"), (false, false));

        // Under a cap on modes the user's own are not there to win.
        let capped = AppSettings {
            managed_launch: true,
            ..filled
        };
        let (path, args) = launch(&capped, "claude-code");
        assert_eq!(path.as_deref(), Some("/opt/claude"));
        assert_eq!(args, ["--flag", "two words"]);
    }

    #[test]
    fn a_pin_names_an_agent_and_says_something_readable() {
        let bad = [
            r#"{"claude": {"locked": true}}"#,
            r#"{"claudeAgent": {"locked": true}, "claude-code": {"locked": true}}"#,
            r#"{"acpRegistry": {"locked": true, "binaryPath": "/x"}}"#,
            r#"{"codex": {"locked": true, "launchArgs": "'open"}}"#,
            r#"{"codex": {"locked": true, "binaryPath": " "}}"#,
            r#"{"codex": {"locked": true, "environment": [{"name": "A=B", "value": ""}]}}"#,
        ];
        for json in bad {
            assert!(check(&pins(json)).is_err(), "{json}");
        }
        assert!(check(&pins(PIN)).is_ok());
        assert!(serde_json::from_str::<Pins>(r#"{"codex": {}}"#).is_err());

        let added = settings(
            r#"{"acpRegistry": {"locked": true, "environment": [{"name": "B", "value": "1"}]}}"#,
            None,
        );
        assert_eq!(vars(&added, "custom-mine").len(), 2);
        assert_eq!(vars(&added, "claude-code").len(), 1);
    }
}
