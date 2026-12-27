//! Text from an agent that speaks ACP: one short session of its own in an
//! empty folder, every permission request refused and every question
//! dismissed, and the session deleted where the agent can.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use perihelion_acp::{
    AgentConnection, AgentEvent, AgentLaunch, ClientOptions, PermissionDecision, PermissionKind,
    PermissionOption, SessionConfig,
};
use serde_json::Value;

use super::prompts::{self, Prompt};
use super::run::{RunDir, brief, said};

/// Characters of an answer that are accepted.
const OUTPUT_CHARS: usize = 128_000;
/// How long deleting the session may take.
const DELETE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the agent gets to close before its session files are removed.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
const ONLY_INPUT: &str = "Use only the input below. Do not use tools, read or write files, run commands, or ask questions.\nReturn only the requested JSON object.\n\n";

/// What an agent needs beyond its launch.
pub(super) struct Acp {
    pub launch: AgentLaunch,
    /// Antigravity's profile folder: tool work fails the run, and the files of
    /// the session are removed afterwards.
    pub antigravity: Option<PathBuf>,
}

pub(super) fn run(
    agent: Acp,
    root: &Path,
    model: &str,
    prompt: &Prompt,
    timeout: Duration,
) -> Result<Value, String> {
    let ends = Instant::now() + timeout;
    let Acp {
        mut launch,
        antigravity,
    } = agent;
    let name = launch.name.clone();
    if antigravity.as_deref().is_some_and(has_hooks_or_servers) {
        return Err("Antigravity text generation is unavailable for profiles with global hooks or MCP configuration. Select another system model.".to_owned());
    }
    let dir = RunDir::new(root)?;
    let cwd = dir.empty()?;
    // OpenCode asks about nearly nothing unless told to.
    if launch_is_opencode(&launch) {
        crate::opencode_rules::make_opencode_ask(&mut launch, &cwd).map_err(|e| e.to_string())?;
    }
    let hidden = launch.clone();
    let options = ClientOptions {
        allow_fs_read: false,
        asks_first: true,
        ..ClientOptions::default()
    };
    let (connection, events) =
        AgentConnection::spawn(launch, cwd.clone(), options).map_err(|e| {
            format!(
                "{name} failed: {}",
                said(&e.to_string(), &hidden, &Value::Null)
            )
        })?;
    let mut session = None;
    let answered = converse(
        &connection,
        &events,
        &cwd,
        (&name, &hidden),
        antigravity.is_some(),
        model,
        prompt,
        ends,
        &mut session,
    );
    if let Some(session) = &session {
        connection.delete_session(session, DELETE_TIMEOUT);
    }
    let process = connection.weak_process();
    connection.shutdown();
    if let (Some(profile), Some(session)) = (antigravity, &session) {
        process.stop_and_wait(CLOSE_TIMEOUT);
        remove_antigravity_session(&profile, session);
    }
    let text = answered?;
    let text = text.trim();
    if text.is_empty() {
        return Err(format!("{name} returned no text."));
    }
    prompts::answer(text, prompt.fields)
        .ok_or_else(|| format!("{name} returned invalid structured output."))
}

fn launch_is_opencode(launch: &AgentLaunch) -> bool {
    Path::new(&launch.program)
        .file_stem()
        .is_some_and(|stem| stem == "opencode")
}

#[allow(clippy::too_many_arguments)]
fn converse(
    connection: &AgentConnection,
    events: &async_channel::Receiver<AgentEvent>,
    cwd: &Path,
    (name, hidden): (&str, &AgentLaunch),
    no_tools: bool,
    model: &str,
    prompt: &Prompt,
    ends: Instant,
    session: &mut Option<String>,
) -> Result<String, String> {
    let failed = |why: &str| format!("{name} failed: {}", said(why, hidden, &Value::Null));
    connection
        .new_session(cwd.to_path_buf())
        .map_err(|e| failed(&e.to_string()))?;
    let mut config = SessionConfig::default();
    let mut text = String::new();
    let mut problem = String::new();
    // Set while the agent has not answered about the model.
    let mut choosing = false;
    let send = |session: &str| {
        connection
            .prompt(session, &format!("{ONLY_INPUT}{}", prompt.text))
            .map_err(|e| failed(&e.to_string()))
    };
    loop {
        if perihelion_git::cancelled() {
            return Err("Cancelled.".to_owned());
        }
        if Instant::now() >= ends {
            return Err(format!("{name} took too long to respond."));
        }
        let event = match events.try_recv() {
            Ok(event) => event,
            Err(async_channel::TryRecvError::Empty) => {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            Err(async_channel::TryRecvError::Closed) => {
                return Err(failed("the agent exited"));
            }
        };
        match event {
            AgentEvent::SessionConfig { config: told, .. } => config = told,
            AgentEvent::SessionStarted { session_id } => {
                *session = Some(session_id.clone());
                choosing = choose_model(connection, &session_id, &config, model)
                    .map_err(|e| failed(&e.to_string()))?;
                if !choosing {
                    send(&session_id)?;
                }
            }
            AgentEvent::ConfigOptionAnswered { ok, .. } if choosing => {
                choosing = false;
                if !ok {
                    return Err(failed(&format!("it did not switch to {model}")));
                }
                if let Some(session) = session.as_deref() {
                    send(session)?;
                }
            }
            AgentEvent::MessageChunk {
                session_id,
                text: chunk,
            } if Some(&session_id) == session.as_ref() => {
                if text.len() + chunk.len() > OUTPUT_CHARS {
                    return Err(format!("{name} returned too much text."));
                }
                text.push_str(&chunk);
            }
            AgentEvent::ToolCall { .. } if no_tools => {
                return Err(failed("it attempted tool work during text generation"));
            }
            AgentEvent::PermissionRequest {
                request_id,
                options,
                ..
            } => {
                let refused = refusal(&options);
                let _ = connection.respond_permission(&request_id, refused);
                if no_tools {
                    return Err(failed("it asked to use a tool"));
                }
            }
            AgentEvent::Question { request_id, .. } => {
                let _ = connection.respond_question(&request_id, None);
            }
            AgentEvent::AuthRequired { .. } => {
                return Err(failed("sign in to it first, under Settings → Providers"));
            }
            AgentEvent::Error { message } => {
                // A refused `session/new` starts nothing: waiting is pointless.
                if session.is_none() {
                    return Err(failed(&message));
                }
                problem = message;
            }
            AgentEvent::PromptFinished { stop_reason, .. } => {
                return match stop_reason.as_str() {
                    "end_turn" => Ok(std::mem::take(&mut text)),
                    "error" => Err(failed(&brief(&problem))),
                    other => Err(failed(&format!("it stopped with {other}"))),
                };
            }
            _ => {}
        }
    }
}

/// The agent's own way to say no, or a dismissal when it offers none.
fn refusal(options: &[PermissionOption]) -> PermissionDecision {
    [PermissionKind::RejectOnce, PermissionKind::RejectAlways]
        .iter()
        .find_map(|wanted| options.iter().find(|option| option.kind == *wanted))
        .map_or(PermissionDecision::Cancelled, |option| {
            PermissionDecision::Selected(option.id.clone())
        })
}

/// Asks for `model`, where the session is not already on it. True while the
/// answer is still out.
fn choose_model(
    connection: &AgentConnection,
    session: &str,
    config: &SessionConfig,
    model: &str,
) -> perihelion_acp::Result<bool> {
    if model.is_empty() || model == "default" {
        return Ok(false);
    }
    let option = config
        .config_options
        .iter()
        .find(|o| o.id == "model" || o.category.as_deref() == Some("model"));
    match option {
        Some(option) if option.current_value == model => Ok(false),
        Some(option) => {
            connection.set_config_option(session, &option.id, model)?;
            Ok(true)
        }
        None if config.current_model_id.as_deref() == Some(model)
            || !config.available_models.iter().any(|m| m.id == model) =>
        {
            Ok(false)
        }
        None => {
            connection.set_model(session, model)?;
            Ok(true)
        }
    }
}

/// Whether the profile has hooks or MCP servers of its own, which would run
/// beside the request. A file that can't be read counts as having some.
fn has_hooks_or_servers(profile: &Path) -> bool {
    [("hooks.json", "hooks"), ("mcp_config.json", "mcpServers")]
        .iter()
        .any(|(file, key)| {
            let path = profile.join("config").join(file);
            match std::fs::read(&path) {
                Err(e) => e.kind() != std::io::ErrorKind::NotFound,
                Ok(bytes) if bytes.trim_ascii().is_empty() => false,
                Ok(bytes) => serde_json::from_slice::<Value>(&bytes)
                    .ok()
                    .map(|value| value.get(key).cloned().unwrap_or(value))
                    .and_then(|value| value.as_object().map(|map| !map.is_empty()))
                    .unwrap_or(true),
            }
        })
}

/// The files Antigravity keeps of one session. The id is the one this run was
/// just given, and it must be a bare name.
fn remove_antigravity_session(profile: &Path, session: &str) {
    if uuid::Uuid::try_parse(session).is_err() {
        return;
    }
    let data = profile.join("antigravity-acp");
    let base = data.join("conversations").join(session);
    for suffix in ["db", "db-wal", "db-shm", "db-journal", "meta"] {
        let _ = std::fs::remove_file(base.with_extension(suffix));
    }
    let _ = std::fs::remove_dir_all(data.join("brain").join(session));
    let _ = std::fs::remove_file(data.join("annotations").join(format!("{session}.pbtxt")));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_permission_is_never_granted() {
        let option = |id: &str, kind| PermissionOption {
            id: id.to_owned(),
            label: id.to_owned(),
            kind,
        };
        let yes = option("yes", PermissionKind::AllowOnce);
        let never = option("never", PermissionKind::RejectAlways);
        let no = option("no", PermissionKind::RejectOnce);
        assert_eq!(
            refusal(std::slice::from_ref(&yes)),
            PermissionDecision::Cancelled
        );
        assert_eq!(
            refusal(&[yes.clone(), never.clone()]),
            PermissionDecision::Selected("never".to_owned())
        );
        assert_eq!(
            refusal(&[yes, never, no]),
            PermissionDecision::Selected("no".to_owned())
        );
    }

    #[test]
    fn a_profile_with_hooks_or_servers_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        assert!(!has_hooks_or_servers(dir.path()));
        std::fs::create_dir(&config).unwrap();
        for (body, has) in [
            ("", false),
            ("{}", false),
            (r#"{"mcpServers":{}}"#, false),
            (r#"{"mcpServers":{"a":{"command":"a"}}}"#, true),
            (r#"{"a":{"command":"a"}}"#, true),
            ("not json", true),
        ] {
            std::fs::write(config.join("mcp_config.json"), body).unwrap();
            assert_eq!(has_hooks_or_servers(dir.path()), has, "{body:?}");
        }
    }

    #[test]
    fn only_the_files_of_the_session_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let conversations = dir.path().join("antigravity-acp/conversations");
        std::fs::create_dir_all(&conversations).unwrap();
        let ours = uuid::Uuid::now_v7().to_string();
        for name in [format!("{ours}.db"), "other.db".to_owned()] {
            std::fs::write(conversations.join(name), "x").unwrap();
        }
        remove_antigravity_session(dir.path(), "../conversations/other");
        remove_antigravity_session(dir.path(), &ours);
        assert!(!conversations.join(format!("{ours}.db")).exists());
        assert!(conversations.join("other.db").exists());
    }
}
