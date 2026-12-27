//! **Command** and **Launch arguments** of Claude Code and Codex.
//!
//! Both talk through an ACP adapter, so neither goes on the command line that
//! is started. The adapter takes the program from a variable, Claude's flags
//! with each session and Codex's settings from `CODEX_CONFIG`.

use perihelion_acp::{AgentLaunch, AgentPreset, ClientOptions};
use serde_json::{Map, Value, json};

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::provider_instance::scope_provider;

/// The variable the adapter of `preset` reads the agent's program from, `None`
/// where what Perihelion starts is the agent itself.
pub(crate) fn program_variable(preset: &AgentPreset) -> Option<&'static str> {
    if preset.launch.program != "npx" {
        return None;
    }
    adapter_variable(&preset.id)
}

/// The variable the adapter of `provider` names the agent's program by.
pub(crate) fn adapter_variable(provider: &str) -> Option<&'static str> {
    match provider {
        "claude-code" => Some("CLAUDE_CODE_EXECUTABLE"),
        "codex" => Some("CODEX_PATH"),
        _ => None,
    }
}

/// `program` starts the adapter, or its package, instead of being the agent:
/// what Binary path meant for these agents before, and still means for these.
pub fn runs_packages(program: &str) -> bool {
    std::path::Path::new(program)
        .file_stem()
        .and_then(|name| name.to_str())
        .is_some_and(|name| matches!(name, "npx" | "bunx" | "claude-agent-acp" | "codex-acp"))
}

/// Holds the instances whose saved Command changed its meaning with the update
/// and that the user has not been told of. There once it was looked at.
const OLD_COMMANDS_KEY: &str = "command_names_agent";

impl Engine {
    /// Once: lists the Commands saved while they named the adapter.
    pub(crate) fn note_old_commands(&self) -> Result<()> {
        if self.inner.store.get_setting(OLD_COMMANDS_KEY)?.is_some() {
            return Ok(());
        }
        let changed: Vec<String> = (self.settings()?.provider_overrides.iter())
            .filter(|over| {
                adapter_variable(scope_provider(&over.provider_id)).is_some()
                    && (over.binary_path.as_deref().map(str::trim))
                        .is_some_and(|path| !path.is_empty() && !runs_packages(path))
            })
            .map(|over| over.provider_id.clone())
            .collect();
        let list = serde_json::json!(changed).to_string();
        Ok(self.inner.store.set_setting(OLD_COMMANDS_KEY, &list)?)
    }

    /// The instances to tell the user about, each one time.
    pub fn take_old_commands(&self) -> Result<Vec<String>> {
        let list = self.inner.store.get_setting(OLD_COMMANDS_KEY)?;
        let list: Vec<String> = list
            .and_then(|list| serde_json::from_str(&list).ok())
            .unwrap_or_default();
        if !list.is_empty() {
            self.inner.store.set_setting(OLD_COMMANDS_KEY, "[]")?;
        }
        Ok(list)
    }
}

/// The arguments typed in one field, quotes read as T3 Code's `cliArgs` does.
/// No shell sees them: nothing is expanded.
pub fn split_cli_args(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word: Option<String> = None;
    let mut quote: Option<char> = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(open) if c == open => quote = None,
            Some(open) => {
                let escaped = (open == '"' && c == '\\')
                    .then(|| chars.next_if(|next| matches!(next, '"' | '\\' | '$' | '`')))
                    .flatten();
                word.get_or_insert_default().push(escaped.unwrap_or(c));
            }
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            None if c.is_ascii_whitespace() || c == '\u{b}' => out.extend(word.take()),
            None => {
                // Elsewhere a backslash is itself, as in a Windows path.
                let escaped = (c == '\\')
                    .then(|| {
                        chars.next_if(|next| next.is_whitespace() || matches!(next, '"' | '\''))
                    })
                    .flatten();
                word.get_or_insert_default().push(escaped.unwrap_or(c));
            }
        }
    }
    out.extend(word);
    out
}

/// `args` as one field shows them: [`split_cli_args`] reads them back.
pub fn join_cli_args(args: &[String]) -> String {
    let shown = args.iter().map(|arg| {
        let plain = !arg.is_empty()
            && !arg.ends_with('\\')
            && !arg.contains(|c: char| c.is_whitespace() || matches!(c, '"' | '\''));
        if plain {
            arg.clone()
        } else if !arg.contains('\'') {
            format!("'{arg}'")
        } else {
            let mut quoted = String::from('"');
            for c in arg.chars() {
                if matches!(c, '"' | '\\') {
                    quoted.push('\\');
                }
                quoted.push(c);
            }
            quoted + "\""
        }
    });
    shown.collect::<Vec<_>>().join(" ")
}

fn unquoted(text: &str) -> &str {
    ['"', '\'']
        .iter()
        .find_map(|&q| text.strip_prefix(q)?.strip_suffix(q))
        .unwrap_or(text)
}

/// Claude Code's flags that add up, and the name each goes on by.
const LIST_FLAGS: [(&str, &str); 5] = [
    ("allowedTools", "allowedTools"),
    ("allowed-tools", "allowedTools"),
    ("disallowedTools", "disallowedTools"),
    ("disallowed-tools", "disallowedTools"),
    ("tools", "tools"),
];

/// Claude Code's flags, as the Agent SDK takes them: name to value, `null` for
/// a switch. And why the first that can't be given that way can't.
fn claude_flags(args: &[String]) -> (Map<String, Value>, Option<String>) {
    let mut flags = Map::new();
    let mut refused = None;
    let mut refuse = |why: String| {
        refused.get_or_insert(why);
    };
    let mut args = args.iter().map(|a| unquoted(a)).peekable();
    while let Some(arg) = args.next() {
        let Some(flag) = arg.strip_prefix("--").filter(|f| !f.is_empty()) else {
            refuse(format!(
                "Claude Code takes `--flag` or `--flag value` here, not `{arg}`."
            ));
            continue;
        };
        let (name, inline) = match flag.split_once('=') {
            Some((name, value)) => (name, Some(unquoted(value))),
            None => (flag, None),
        };
        let mut next = || args.next_if(|next| !next.starts_with("--"));
        if let Some((_, name)) = LIST_FLAGS.iter().find(|(flag, _)| *flag == name) {
            // One value holds the whole list: dropping part of it would allow
            // more than was written.
            let mut all: Vec<&str> = flags
                .get(*name)
                .and_then(Value::as_str)
                .into_iter()
                .collect();
            all.extend(inline);
            all.extend(std::iter::from_fn(&mut next));
            flags.insert((*name).to_owned(), all.join(",").into());
            continue;
        }
        let value = inline.or_else(next);
        if flags
            .insert(name.to_owned(), value.map_or(Value::Null, Into::into))
            .is_some()
        {
            refuse(format!("`--{name}` is there twice. Give it once."));
        }
    }
    (flags, refused)
}

/// Codex's arguments as settings of its configuration, and those that have
/// none, each with its value. Only `-c key=value`, `--enable` and `--disable`
/// have one.
fn codex_settings(args: &[String]) -> (Vec<(String, Value)>, Vec<String>) {
    let mut settings = Vec::new();
    let mut refused = Vec::new();
    let mut args = args.iter().map(|a| unquoted(a)).peekable();
    while let Some(arg) = args.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value)),
            _ => (arg, None),
        };
        let taken = matches!(flag, "-c" | "--config" | "--enable" | "--disable");
        let valued = taken || (inline.is_none() && flag.starts_with('-'));
        let next = (valued && inline.is_none())
            .then(|| args.next_if(|next| !next.starts_with('-')))
            .flatten();
        let written = match next {
            Some(next) => format!("{arg} {next}"),
            None => arg.to_owned(),
        };
        let Some(value) = inline.or(next).map(unquoted).filter(|_| taken) else {
            refused.push(written);
            continue;
        };
        settings.push(match flag {
            "-c" | "--config" => {
                let Some((key, value)) = value.split_once('=') else {
                    refused.push(written);
                    continue;
                };
                // As Codex reads it: TOML, or else the text itself.
                let value = toml::from_str::<toml::Table>(&format!("v = {value}"))
                    .ok()
                    .and_then(|mut table| table.remove("v"))
                    .and_then(|value| serde_json::to_value(value).ok())
                    .unwrap_or_else(|| unquoted(value).into());
                (key.trim().to_owned(), value)
            }
            _ => (format!("features.{value}"), (flag == "--enable").into()),
        });
    }
    (settings, refused)
}

/// What of `args`, saved earlier, `provider`'s agent is not given, for the
/// user to read.
pub fn args_not_passed(provider: &str, args: &[String]) -> Option<String> {
    match provider {
        "claude-code" => claude_flags(args)
            .1
            .map(|why| format!("Not all are passed. {why}")),
        "codex" => {
            let refused = codex_settings(args).1;
            (!refused.is_empty()).then(|| {
                format!(
                    "Not passed to Codex: `{}`. It takes `-c key=value`, `--enable name` and \
                     `--disable name`.",
                    refused.join("`, `")
                )
            })
        }
        _ => None,
    }
}

/// Why `args` can't be given to `provider`'s agent, before they are saved.
pub(crate) fn check(provider: &str, args: &[String]) -> Result<()> {
    match provider {
        "claude-code" => match claude_flags(args).1 {
            Some(why) => Err(Error::Invalid(why)),
            None => Ok(()),
        },
        "codex" => match codex_settings(args).1.first() {
            Some(arg) => Err(Error::Invalid(format!(
                "Codex can't be given `{arg}` here. It takes `-c key=value`, `--enable name` and \
                 `--disable name`."
            ))),
            None => Ok(()),
        },
        _ => Ok(()),
    }
}

/// Asks Claude's adapter for the SDK messages that tell what goes on beside a
/// prompt: that a turn ended, and what runs in the background.
pub(crate) fn hear_background(provider: &str, options: &mut ClientOptions) {
    if provider != "claude-code" {
        return;
    }
    let meta = options.session_meta.get_or_insert_with(|| json!({}));
    meta["claudeCode"]["emitRawSDKMessages"] = json!([
        {"type": "result"},
        {"type": "system", "subtype": "background_tasks_changed"}
    ]);
}

/// Hands `args` to the adapter. What can't be passed is logged and left out:
/// arguments saved by an earlier version must not stop the chat.
pub(crate) fn apply(
    provider: &str,
    args: &[String],
    launch: &mut AgentLaunch,
    options: &mut ClientOptions,
) {
    if args.is_empty() {
        return;
    }
    // Without the arguments: one may be a secret. Settings shows which.
    let skipped = || log::warn!("not all launch arguments of {provider} are passed to it");
    match provider {
        "claude-code" => {
            let (flags, refused) = claude_flags(args);
            if refused.is_some() {
                skipped();
            }
            let meta = options.session_meta.get_or_insert_with(|| json!({}));
            meta["claudeCode"]["options"]["extraArgs"] = Value::Object(flags);
        }
        "codex" => {
            let (settings, refused) = codex_settings(args);
            if !refused.is_empty() {
                skipped();
            }
            crate::skills::edit_json(launch, "CODEX_CONFIG", |config| {
                for (key, value) in settings {
                    config[key.as_str()] = value;
                }
            });
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
    }

    fn launch() -> AgentLaunch {
        AgentLaunch {
            name: "a".into(),
            program: "a".into(),
            args: Vec::new(),
            env: vec![("CODEX_CONFIG".into(), r#"{"model":"m"}"#.into())],
            env_remove: Vec::new(),
        }
    }

    #[test]
    fn a_command_names_the_agent_and_not_its_adapter() {
        let overridden = |id: &str, program: &str| {
            let mut preset = perihelion_acp::presets()
                .into_iter()
                .find(|p| p.id == id)
                .unwrap();
            let over = crate::ProviderOverride {
                provider_id: id.into(),
                binary_path: Some(program.into()),
                extra_args: vec!["--x".into()],
            };
            crate::engine::apply_override(&mut preset, Some(&over));
            preset
        };
        for (id, variable) in [
            ("claude-code", "CLAUDE_CODE_EXECUTABLE"),
            ("codex", "CODEX_PATH"),
        ] {
            let preset = overridden(id, "/opt/mine/agent");
            assert_eq!(preset.launch.program, "npx");
            assert_eq!(preset.cli, "/opt/mine/agent");
            assert_eq!(
                preset.launch.env,
                [(variable.to_owned(), "/opt/mine/agent".to_owned())]
            );
            assert!(!preset.launch.args.contains(&"--x".to_owned()));
            // What Binary path meant before for these two: another `npx`.
            let runner = overridden(id, "/opt/node/bin/npx");
            assert_eq!(runner.launch.program, "/opt/node/bin/npx");
            assert!(runner.launch.env.is_empty());
        }
        let opencode = overridden("opencode", "/opt/mine/opencode");
        assert_eq!(opencode.launch.program, "/opt/mine/opencode");
        assert_eq!(opencode.launch.args, ["acp", "--x"]);
    }

    #[test]
    fn a_saved_adapter_keeps_its_meaning_and_other_commands_are_told_of_once() {
        for adapter in [
            "/opt/homebrew/bin/claude-agent-acp",
            "codex-acp",
            "/opt/x/claude-agent-acp.js",
        ] {
            assert!(runs_packages(adapter), "{adapter}");
        }
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        for (provider, path) in [
            ("claude-code", "/opt/mine/claude"),
            ("codex", "/opt/homebrew/bin/codex-acp"),
            ("opencode", "/opt/mine/opencode"),
        ] {
            engine
                .set_provider_override(provider, Some(path.into()), Vec::new())
                .unwrap();
        }
        engine.note_old_commands().unwrap();
        assert_eq!(engine.take_old_commands().unwrap(), ["claude-code"]);
        assert!(engine.take_old_commands().unwrap().is_empty());
        // One saved after the update was saved with the new meaning.
        engine
            .set_provider_override("codex", Some("/opt/mine/codex".into()), Vec::new())
            .unwrap();
        engine.note_old_commands().unwrap();
        assert!(engine.take_old_commands().unwrap().is_empty());
    }

    #[test]
    fn quoted_arguments_keep_their_spaces_and_read_back() {
        let typed = r#"--append-system-prompt "be brief, \"always\"" -c 'a=b c' d\ e C:\x ''"#;
        let args = split_cli_args(typed);
        let expected = [
            "--append-system-prompt",
            r#"be brief, "always""#,
            "-c",
            "a=b c",
            "d e",
            r"C:\x",
            "",
        ];
        assert_eq!(args, expected);
        let odd: Vec<String> = [r"a\", "it's \"q\" \\ $x", "name=\"high\""]
            .map(str::to_owned)
            .into_iter()
            .chain(args)
            .collect();
        assert_eq!(split_cli_args(&join_cli_args(&odd)), odd);
    }

    #[test]
    fn claude_flags_go_with_the_session_beside_what_is_there() {
        let mut options = ClientOptions {
            session_meta: Some(json!({"claudeCode": {"options": {"settings": {"a": 1}}}})),
            ..Default::default()
        };
        let args = words("--chrome --model=opus --append-system-prompt 'short' --verbose");
        apply("claude-code", &args, &mut launch(), &mut options);
        assert_eq!(
            options.session_meta.unwrap()["claudeCode"]["options"],
            json!({
                "settings": {"a": 1},
                "extraArgs": {
                    "chrome": null,
                    "model": "opus",
                    "append-system-prompt": "short",
                    "verbose": null
                }
            })
        );
        assert!(check("claude-code", &words("-p")).is_err());
        assert!(check("claude-code", &words("opus")).is_err());
    }

    #[test]
    fn repeated_claude_flags_add_up_or_are_refused() {
        let (flags, refused) = claude_flags(&words(
            "--disallowedTools Bash --disallowed-tools=Write --disallowedTools Edit Read \
             --model a --model b",
        ));
        assert_eq!(flags["disallowedTools"], "Bash,Write,Edit,Read");
        assert_eq!(flags["model"], "b");
        assert!(refused.unwrap().contains("--model"));
        assert!(
            check(
                "claude-code",
                &words("--allowedTools Bash --allowedTools Read")
            )
            .is_ok()
        );
        for twice in ["--add-dir /a --add-dir /b", "--chrome --chrome"] {
            assert!(check("claude-code", &words(twice)).is_err(), "{twice}");
        }
    }

    #[test]
    fn codex_settings_go_into_its_configuration() {
        let mut launch = launch();
        let args = words(
            "-c features.image_generation=true --config=model_reasoning_effort=\"high\" \
             --enable web_search -c n=3 --disable=other -c name=plain",
        );
        apply("codex", &args, &mut launch, &mut ClientOptions::default());
        assert_eq!(
            serde_json::from_str::<Value>(&launch.env[0].1).unwrap(),
            json!({
                "model": "m",
                "features.image_generation": true,
                "model_reasoning_effort": "high",
                "features.web_search": true,
                "n": 3,
                "features.other": false,
                "name": "plain"
            })
        );
        for refused in ["--search", "-c", "-c nokey", "resume"] {
            assert!(check("codex", &words(refused)).is_err(), "{refused}");
        }
        assert!(check("opencode", &words("--anything at all")).is_ok());
    }

    #[test]
    fn an_unsupported_codex_argument_is_the_only_one_skipped() {
        let args = words("--model gpt -c a=1 --search -c nokey --enable web_search resume -c b=2");
        let mut launch = launch();
        apply("codex", &args, &mut launch, &mut ClientOptions::default());
        assert_eq!(
            serde_json::from_str::<Value>(&launch.env[0].1).unwrap(),
            json!({"model": "m", "a": 1, "b": 2, "features.web_search": true})
        );
        let told = args_not_passed("codex", &args).unwrap();
        for skipped in ["`--model gpt`", "`--search`", "`-c nokey`", "`resume`"] {
            assert!(told.contains(skipped), "{skipped}: {told}");
        }
        assert_eq!(args_not_passed("codex", &words("-c a=1")), None);
    }
}
