//! Where each agent looks for skills, as T3 Code lists them: Claude Code's
//! config folder, project and plugins, and the folders of Codex, Copilot, Pi
//! and fx.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::skills::{Skill, read_dir};

const COPILOT: &str = "registry-github-copilot-cli";

/// The variable that moves `provider`'s config folder, and the folder under the
/// home folder without it. `None` for an agent whose skills are not listed.
pub(crate) fn config_folder(provider: &str) -> Option<(&'static str, &'static str)> {
    Some(match provider {
        "claude-code" => ("CLAUDE_CONFIG_DIR", ".claude"),
        "codex" => ("CODEX_HOME", ".codex"),
        COPILOT => ("COPILOT_HOME", ".copilot"),
        "pi" => ("PI_CODING_AGENT_DIR", ".pi/agent"),
        // fx has one place only.
        "fx" => ("", ".fx"),
        _ => return None,
    })
}

/// The skills `provider` finds in `workdir`, first one of a name wins. `config`
/// is its config folder and `home` the user's.
pub(crate) fn find(provider: &str, config: &Path, home: &Path, workdir: &Path) -> Vec<Skill> {
    let mut skills = Vec::new();
    let project = |folders: &[&str], skills: &mut Vec<Skill>| {
        for folder in folders {
            read_dir(&workdir.join(folder), true, skills);
        }
    };
    let personal = |folder: PathBuf, skills: &mut Vec<Skill>| read_dir(&folder, false, skills);
    match provider {
        // Claude's config folder wins over the project.
        "claude-code" => {
            personal(config.join("skills"), &mut skills);
            project(&[".claude/skills"], &mut skills);
            plugins(config, workdir, &mut skills);
        }
        "codex" => {
            project(&[".agents/skills", ".codex/skills"], &mut skills);
            personal(config.join("skills"), &mut skills);
        }
        COPILOT => {
            project(
                &[".github/skills", ".claude/skills", ".agents/skills"],
                &mut skills,
            );
            personal(config.join("skills"), &mut skills);
            personal(home.join(".agents/skills"), &mut skills);
            for folder in strings(&json(&config.join("settings.json"))["skillDirectories"]) {
                personal(PathBuf::from(folder), &mut skills);
            }
        }
        "pi" => {
            project(&[".pi/skills", ".agents/skills"], &mut skills);
            personal(config.join("skills"), &mut skills);
            personal(home.join(".agents/skills"), &mut skills);
        }
        "fx" => fx(home, workdir, &mut skills),
        _ => {}
    }
    skills
}

/// fx's own order: its folder, the workspace's own folders, then those of
/// other agents, from the chat's folder up to the home folder.
fn fx(home: &Path, workdir: &Path, skills: &mut Vec<Skill>) {
    const OTHERS: [&str; 5] = [
        ".opencode/skills",
        ".codex/skills",
        ".claude/skills",
        ".agents/skills",
        ".claw/skills",
    ];
    read_dir(&home.join(".fx/skills"), false, skills);
    let workspaces = || workdir.ancestors().take_while(|folder| *folder != home);
    for folder in workspaces() {
        read_dir(&folder.join(".fx/skills"), true, skills);
        read_dir(&folder.join("skills"), true, skills);
    }
    for folder in workspaces() {
        for other in OTHERS {
            read_dir(&folder.join(other), true, skills);
        }
    }
    read_dir(&home.join(".config/opencode/skills"), false, skills);
    for other in &OTHERS[1..] {
        read_dir(&home.join(other), false, skills);
    }
}

/// A JSON file, `null` when it is missing, too big or not JSON.
fn json(file: &Path) -> Value {
    std::fs::metadata(file)
        .ok()
        .filter(|meta| meta.is_file() && meta.len() <= 4 * 1024 * 1024)
        .and_then(|_| std::fs::read(file).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null)
}

/// A string or a list of them.
fn strings(value: &Value) -> Vec<&str> {
    match value {
        Value::String(one) => vec![one],
        Value::Array(many) => many.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

/// The main checkout of a linked worktree, which plugin installs name.
fn main_checkout(workdir: &Path) -> Option<PathBuf> {
    let link = std::fs::read_to_string(workdir.join(".git")).ok()?;
    let git = Path::new(link.strip_prefix("gitdir:")?.trim());
    // `<main>/.git/worktrees/<name>`
    Some(git.ancestors().nth(3)?.to_path_buf())
}

/// The skills of the installed and enabled Claude plugins, as `plugin:skill`.
// shortcut: installed plugins only, not those of `--plugin-dir`, of claude.ai or
// adopted from the skills folder, and no managed settings; add when one is missed.
fn plugins(config: &Path, workdir: &Path, skills: &mut Vec<Skill>) {
    let mut enabled = std::collections::BTreeMap::new();
    for settings in [
        config.join("settings.json"),
        workdir.join(".claude/settings.json"),
        workdir.join(".claude/settings.local.json"),
    ] {
        if let Some(plugins) = json(&settings)["enabledPlugins"].as_object() {
            enabled.extend(plugins.clone());
        }
    }
    let installed = json(&config.join("plugins/installed_plugins.json"));
    let checkout = main_checkout(workdir);
    let here = |path: &str| {
        let path = Path::new(path);
        path == workdir || checkout.as_deref() == Some(path)
    };
    let Some(installed) = installed["plugins"].as_object() else {
        return;
    };
    for (key, records) in installed {
        if enabled.get(key) != Some(&Value::Bool(true)) {
            continue;
        }
        let install = records.as_array().into_iter().flatten().find_map(|record| {
            let applies = matches!(record["scope"].as_str(), Some("user" | "managed"))
                || record["projectPath"].as_str().is_some_and(here);
            record["installPath"]
                .as_str()
                .map(Path::new)
                .filter(|path| applies && path.is_dir())
        });
        let Some(install) = install else { continue };
        let manifest = json(&install.join(".claude-plugin/plugin.json"));
        let plugin = manifest["name"]
            .as_str()
            .unwrap_or_else(|| key.split('@').next().unwrap_or(key));
        let mut folders = vec![install.join("skills")];
        folders.extend(
            strings(&manifest["skills"])
                .into_iter()
                .map(Path::new)
                // A plugin names folders of its own only.
                .filter(|path| {
                    path.components().all(|c| {
                        matches!(
                            c,
                            std::path::Component::CurDir | std::path::Component::Normal(_)
                        )
                    })
                })
                .map(|path| install.join(path)),
        );
        let mut found = Vec::new();
        for folder in folders {
            read_dir(&folder, false, &mut found);
        }
        for mut skill in found {
            skill.name = format!("{plugin}:{}", skill.name);
            if !skills.iter().any(|known| known.name == skill.name) {
                skills.push(skill);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(root: &Path, folder: &str, name: &str) {
        let at = root.join(folder).join(name);
        std::fs::create_dir_all(&at).unwrap();
        let text = format!("---\nname: {name}\ndescription: in {folder}\n---\n");
        std::fs::write(at.join("SKILL.md"), text).unwrap();
    }

    fn names(skills: &[Skill]) -> Vec<&str> {
        skills.iter().map(|skill| skill.name.as_str()).collect()
    }

    fn write(file: PathBuf, value: Value) {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, value.to_string()).unwrap();
    }

    #[test]
    fn claude_lists_enabled_plugins_and_its_config_folder_wins_the_name() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (config, work) = (root.join("config"), root.join("work"));
        skill(&config, "skills", "same");
        skill(&work, ".claude/skills", "same");
        skill(&work, ".claude/skills", "own");
        skill(&root.join("review"), "skills", "go");
        skill(&root.join("review"), "extra", "more");
        skill(&root.join("off"), "skills", "hidden");
        skill(&root.join("other"), "skills", "elsewhere");
        write(
            root.join("review/.claude-plugin/plugin.json"),
            serde_json::json!({"name": "rev", "skills": ["./extra", "../off/skills"]}),
        );
        let at = |name: &str| root.join(name).to_string_lossy().into_owned();
        write(
            config.join("plugins/installed_plugins.json"),
            serde_json::json!({"version": 2, "plugins": {
                "review@m": [{"scope": "user", "installPath": at("review")}],
                "off@m": [{"scope": "user", "installPath": at("off")}],
                "other@m": [{"scope": "project", "projectPath": "/another",
                    "installPath": at("other")}],
            }}),
        );
        write(
            config.join("settings.json"),
            serde_json::json!({"enabledPlugins":
                {"review@m": true, "off@m": true, "other@m": true}}),
        );
        write(
            work.join(".claude/settings.json"),
            serde_json::json!({"enabledPlugins": {"off@m": false}}),
        );

        let skills = find("claude-code", &config, root, &work);
        assert_eq!(names(&skills), ["same", "own", "rev:go", "rev:more"]);
        assert_eq!(skills[0].description, "in skills");
        assert!(!skills[0].project);
    }

    #[test]
    fn copilot_pi_and_fx_read_their_own_folders() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let work = home.join("repo/nested");
        std::fs::create_dir_all(&work).unwrap();
        skill(&work, ".github/skills", "gh");
        skill(&work, ".pi/skills", "pi-project");
        skill(&home.join("repo"), "skills", "fx-parent");
        skill(&home, ".agents/skills", "shared");
        skill(&home, "config/skills", "mine");
        skill(&home, "more", "listed");
        skill(&home, ".fx/skills", "fx-own");
        let config = home.join("config");
        write(
            config.join("settings.json"),
            serde_json::json!({"skillDirectories": [home.join("more")]}),
        );
        let list = |provider: &str| {
            names(&find(provider, &config, &home, &work))
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        assert_eq!(list(COPILOT), ["gh", "mine", "shared", "listed"]);
        assert_eq!(list("pi"), ["pi-project", "mine", "shared"]);
        assert_eq!(list("fx"), ["fx-own", "fx-parent", "shared"]);
        assert!(list("gemini").is_empty());
    }
}
