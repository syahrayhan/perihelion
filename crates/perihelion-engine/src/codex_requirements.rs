//! The permission modes Codex may run in, as an administrator's `requirements.toml` or
//! device management allows them, as in T3 Code. Only sandbox requirements are read.
//! Requirements Codex gets from its account are not on this computer, so not seen.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use perihelion_core::ThreadId;
use serde_json::Value;

use crate::engine::Engine;
use crate::settings::RuntimeMode;

/// Characters of a requirements file that are read.
const MAX_BYTES: u64 = 1 << 20;
const PLIST: &str = "com.openai.codex.plist";

/// The sandbox each mode runs in, as Codex names it.
fn sandbox(mode: RuntimeMode) -> &'static str {
    match mode {
        RuntimeMode::ApprovalRequired => "read-only",
        RuntimeMode::AutoAcceptEdits | RuntimeMode::Auto => "workspace-write",
        RuntimeMode::FullAccess => "danger-full-access",
    }
}

/// The files of this computer that can restrict Codex: its requirements, and the preference
/// files device management writes.
fn sources() -> (PathBuf, Vec<PathBuf>) {
    let file = if cfg!(windows) {
        let data = std::env::var_os("ProgramData").unwrap_or_else(|| r"C:\ProgramData".into());
        PathBuf::from(data).join(r"OpenAI\Codex\requirements.toml")
    } else {
        "/etc/codex/requirements.toml".into()
    };
    let mut plists = Vec::new();
    if cfg!(target_os = "macos") {
        let all = Path::new("/Library/Managed Preferences");
        plists.push(all.join(PLIST));
        if let Some(user) = std::env::var_os("USER") {
            plists.push(all.join(user).join(PLIST));
        }
    }
    (file, plists)
}

/// The sandboxes `text`, a requirements file, allows; `None` when it names none. `Err` when
/// it cannot be read as one.
fn sandboxes(text: &str) -> Result<Option<Vec<String>>, ()> {
    let table: toml::Table = text.parse().map_err(|_| ())?;
    let Some(value) = table.get("allowed_sandbox_modes") else {
        return Ok(None);
    };
    value
        .as_array()
        .ok_or(())?
        .iter()
        .map(|mode| mode.as_str().map(str::to_owned).ok_or(()))
        .collect::<Result<_, _>>()
        .map(Some)
}

/// The text of `file`, `None` when there is none.
fn read(file: &Path) -> Result<Option<String>, ()> {
    match std::fs::metadata(file) {
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Ok(None)
        }
        Ok(found) if found.is_file() && found.len() <= MAX_BYTES => {
            std::fs::read_to_string(file).map(Some).map_err(|_| ())
        }
        _ => Err(()),
    }
}

/// The requirements a preference file of device management holds, in base64.
fn managed(plist: &Path) -> Result<Option<String>, ()> {
    if !plist.try_exists().map_err(|_| ())? {
        return Ok(None);
    }
    let out = Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-", "--"])
        .arg(plist)
        .output()
        .map_err(|_| ())?;
    let settings: Value = serde_json::from_slice(&out.stdout).map_err(|_| ())?;
    match settings.get("requirements_toml_base64") {
        None => Ok(None),
        Some(value) => {
            let bytes = base64_decode(value.as_str().ok_or(())?).ok_or(())?;
            String::from_utf8(bytes).map(Some).map_err(|_| ())
        }
    }
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let (mut bytes, mut held, mut bits) = (Vec::new(), 0u32, 0);
    for c in text
        .bytes()
        .filter(|c| !c.is_ascii_whitespace() && *c != b'=')
    {
        let six = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        held = (held << 6) | u32::from(six);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((held >> bits) as u8);
        }
    }
    Some(bytes)
}

/// The modes `file` and `plists` leave to Codex; `None` for every one. Each source can only
/// take modes away, and one that cannot be read leaves Supervised alone.
fn allowed(file: &Path, plists: &[PathBuf]) -> Option<Vec<RuntimeMode>> {
    let texts = std::iter::once(read(file)).chain(plists.iter().map(|plist| managed(plist)));
    let mut modes = RuntimeMode::ALL.to_vec();
    for text in texts {
        let restricted = text.and_then(|text| text.map_or(Ok(None), |text| sandboxes(&text)));
        match restricted {
            Ok(None) => {}
            Ok(Some(allowed)) => {
                modes.retain(|mode| allowed.iter().any(|name| name == sandbox(*mode)));
            }
            Err(()) => return Some(vec![RuntimeMode::ApprovalRequired]),
        }
    }
    // Requirements that leave nothing, alone or together, still ruled modes out.
    if modes.is_empty() {
        modes.push(RuntimeMode::ApprovalRequired);
    }
    (modes.len() < RuntimeMode::ALL.len()).then_some(modes)
}

impl Engine {
    /// The modes `provider` offers: those it has, less what Codex's requirements rule out.
    /// Those are read once: a changed file holds from the next start.
    pub fn allowed_runtime_modes(&self, provider: &str) -> Vec<RuntimeMode> {
        // What these agents have no such mode for, as in T3 Code.
        let lacks: &[RuntimeMode] = match provider {
            "kiro" => &[RuntimeMode::AutoAcceptEdits, RuntimeMode::Auto],
            "pi" => &[RuntimeMode::Auto],
            "fx" | "muse" => &[RuntimeMode::AutoAcceptEdits],
            _ => &[],
        };
        let mut read = self
            .inner
            .codex_modes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let codex = (provider == "codex").then(|| {
            read.get_or_insert_with(|| {
                let (file, plists) = sources();
                allowed(&file, &plists)
            })
            .clone()
        });
        let mut modes = codex.flatten().unwrap_or_else(|| RuntimeMode::ALL.to_vec());
        modes.retain(|mode| !lacks.contains(mode));
        modes
    }

    /// `mode` as `provider` can run it: one it lacks runs as Supervised, never looser.
    pub fn provider_runtime_mode(&self, provider: &str, mode: RuntimeMode) -> RuntimeMode {
        if self.allowed_runtime_modes(provider).contains(&mode) {
            mode
        } else {
            RuntimeMode::ApprovalRequired
        }
    }

    /// The mode `chat` runs in with `provider`.
    pub fn agent_runtime_mode(&self, chat: &ThreadId, provider: &str) -> RuntimeMode {
        self.provider_runtime_mode(provider, self.stored_runtime_mode(chat))
    }

    /// Stands in for this computer's Codex requirements, for tests.
    #[doc(hidden)]
    pub fn set_codex_modes(&self, modes: Vec<RuntimeMode>) {
        *self
            .inner
            .codex_modes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Some(modes));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use RuntimeMode::{ApprovalRequired, Auto, AutoAcceptEdits};

    #[test]
    fn requirements_only_take_modes_away_and_an_unreadable_file_leaves_supervised() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("requirements.toml");
        let modes = |text: &str| {
            std::fs::write(&file, text).unwrap();
            allowed(&file, &[])
        };
        assert_eq!(allowed(&file, &[]), None);
        assert_eq!(modes("other = 1"), None);
        assert_eq!(
            modes("allowed_sandbox_modes = [\"read-only\", \"workspace-write\"]"),
            Some(vec![ApprovalRequired, AutoAcceptEdits, Auto])
        );
        assert_eq!(
            modes("allowed_sandbox_modes = [\"workspace-write\"]"),
            Some(vec![AutoAcceptEdits, Auto])
        );
        assert_eq!(
            modes("allowed_sandbox_modes = []"),
            Some(vec![ApprovalRequired])
        );
        assert_eq!(modes("not toml ["), Some(vec![ApprovalRequired]));
        assert_eq!(
            modes("allowed_sandbox_modes = \"read-only\""),
            Some(vec![ApprovalRequired])
        );
        assert_eq!(base64_decode("YWI9\nMQ==").as_deref(), Some(&b"ab=1"[..]));
        assert_eq!(base64_decode("!"), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn device_management_restricts_codex_too() {
        let folder = tempfile::tempdir().unwrap();
        let plist = folder.path().join(PLIST);
        // `allowed_sandbox_modes = ["read-only"]`.
        std::fs::write(
            &plist,
            r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>
<key>requirements_toml_base64</key>
<string>YWxsb3dlZF9zYW5kYm94X21vZGVzID0gWyJyZWFkLW9ubHkiXQ==</string>
</dict></plist>"#,
        )
        .unwrap();
        let none = folder.path().join("none.toml");
        let plists = [plist];
        assert_eq!(allowed(&none, &plists), Some(vec![ApprovalRequired]));
        // Two that allow nothing in common leave no more than one would.
        let other = folder.path().join("other.toml");
        std::fs::write(&other, "allowed_sandbox_modes = [\"workspace-write\"]").unwrap();
        assert_eq!(allowed(&other, &plists), Some(vec![ApprovalRequired]));
    }

    #[test]
    fn only_codex_is_restricted() {
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(folder.path()).unwrap();
        engine.set_codex_modes(vec![ApprovalRequired]);
        let full = RuntimeMode::FullAccess;
        assert_eq!(
            engine.provider_runtime_mode("codex", full),
            ApprovalRequired
        );
        assert_eq!(engine.provider_runtime_mode("claude-code", full), full);
    }
}
