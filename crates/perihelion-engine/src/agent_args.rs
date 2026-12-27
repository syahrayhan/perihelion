//! **Command** and **Launch arguments** of Claude Code and Codex.
//!
//! Both talk through an ACP adapter, so neither goes on the command line that
//! is started. The adapter takes the program from a variable, Claude's flags
//! with each session and Codex's settings from `CODEX_CONFIG`.

use perihelion_acp::{AgentLaunch, AgentPreset, ClientOptions};
use serde_json::{Map, Value, json};

use crate::error::{Error, Result};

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

/// `program` starts the adapter's package instead of being the agent: what
/// Binary path meant for these agents before.
pub fn runs_packages(program: &str) -> bool {
    std::path::Path::new(program)
        .file_stem()
        .is_some_and(|name| name == "npx" || name == "bunx")
}

fn unquoted(text: &str) -> &str {
    ['"', '\'']
        .iter()
        .find_map(|&q| text.strip_prefix(q)?.strip_suffix(q))
        .unwrap_or(text)
}

/// Claude Code's flags, as the Agent SDK takes them: name to value, `null` for
/// a switch.
fn claude_flags(args: &[String]) -> Result<Map<String, Value>> {
    let mut flags = Map::new();
    let mut args = args.iter().map(|a| unquoted(a)).peekable();
    while let Some(arg) = args.next() {
        let Some(flag) = arg.strip_prefix("--").filter(|f| !f.is_empty()) else {
            return Err(Error::Invalid(format!(
                "Claude Code takes `--flag` or `--flag value` here, not `{arg}`."
            )));
        };
        let (name, value) = match flag.split_once('=') {
            Some((name, value)) => (name, Some(unquoted(value))),
            None => (flag, args.next_if(|next| !next.starts_with("--"))),
        };
        flags.insert(name.to_owned(), value.map_or(Value::Null, Into::into));
    }
    Ok(flags)
}

/// Codex's arguments as settings of its configuration. Only `-c key=value`,
/// `--enable` and `--disable` have one.
fn codex_settings(args: &[String]) -> Result<Vec<(String, Value)>> {
    let refused = |arg: &str| {
        Error::Invalid(format!(
            "Codex can't be given `{arg}` here. It takes `-c key=value`, `--enable name` and \
             `--disable name`."
        ))
    };
    let mut settings = Vec::new();
    let mut args = args.iter().map(|a| unquoted(a));
    while let Some(arg) = args.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value)),
            _ => (arg, None),
        };
        if !matches!(flag, "-c" | "--config" | "--enable" | "--disable") {
            return Err(refused(arg));
        }
        let value = inline
            .or_else(|| args.next())
            .map(unquoted)
            .ok_or_else(|| refused(arg))?;
        settings.push(match flag {
            "-c" | "--config" => {
                let (key, value) = value.split_once('=').ok_or_else(|| refused(value))?;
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
    Ok(settings)
}

/// Why `args` can't be given to `provider`'s agent, before they are saved.
pub(crate) fn check(provider: &str, args: &[String]) -> Result<()> {
    match provider {
        "claude-code" => claude_flags(args).map(drop),
        "codex" => codex_settings(args).map(drop),
        _ => Ok(()),
    }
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
    let skipped = |error| log::warn!("launch arguments of {provider} are not passed: {error}");
    match provider {
        "claude-code" => match claude_flags(args) {
            Ok(flags) => {
                let meta = options.session_meta.get_or_insert_with(|| json!({}));
                meta["claudeCode"]["options"]["extraArgs"] = Value::Object(flags);
            }
            Err(error) => skipped(error),
        },
        "codex" => match codex_settings(args) {
            Ok(settings) => crate::skills::edit_json(launch, "CODEX_CONFIG", |config| {
                for (key, value) in settings {
                    config[key.as_str()] = value;
                }
            }),
            Err(error) => skipped(error),
        },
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
}
