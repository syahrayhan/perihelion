//! The project tools, as the app answers them for an agent.

mod common;

use std::sync::atomic::AtomicBool;

use common::Fixture;
use perihelion_core::Thread;
use perihelion_engine::{
    AgentCatalog, AgentEffect, Isolation, RuntimeMode, Schedule, ScheduledTask, SecretAsk,
    TaskDestination,
};
use serde_json::{Value, json};

struct Setup {
    fx: Fixture,
    chat: Thread,
}

impl Setup {
    /// A full-access chat whose turn is running.
    fn new() -> Self {
        let fx = Fixture::new();
        let mut settings = fx.engine.settings().unwrap();
        settings.agents_manage_chats = true;
        fx.engine.save_settings(&settings).unwrap();
        let chat = fx.thread("Parent", Isolation::ProjectRoot);
        fx.engine
            .set_chat_runtime_mode(&chat.id, RuntimeMode::FullAccess)
            .unwrap();
        fx.engine.begin_turn(&chat.id, &fx.a, "go", false).unwrap();
        Self { fx, chat }
    }

    fn call(&self, tool: &str, args: Value) -> Result<(Value, Vec<AgentEffect>), String> {
        let catalog = AgentCatalog {
            agents: Vec::new(),
            caller_options: Vec::new(),
            target_pick: None,
        };
        self.fx
            .engine
            .agent_tool(&self.chat.id, tool, &args, &catalog)
            .map(|answer| (answer.reply, answer.effects))
    }

    fn create(&self, args: Value) -> String {
        let (reply, _) = self.call("project_create", args).unwrap();
        reply["projectId"].as_str().unwrap().to_owned()
    }
}

#[test]
fn a_project_is_added_changed_and_removed_but_its_folder_stays() {
    let s = Setup::new();
    let folder = s.fx._tmp.path().join("other");
    let args =
        json!({"title": "Other", "workspaceRoot": folder, "createWorkspaceRootIfMissing": true});
    let id = s.create(args.clone());
    let twice = s.call("project_create", args).unwrap_err();
    assert!(twice.contains("already uses"), "{twice}");
    let (listed, _) = s.call("project_list", json!({"limit": 1})).unwrap();
    assert_eq!(listed["nextCursor"], 1);

    let change = json!({"projectId": id, "title": "Renamed", "pinned": true, "autoPull": true,
        "defaultThreadEnvMode": "local", "projectIcon": {"kind": "monogram", "text": "ab"}});
    let (reply, _) = s.call("project_update", change).unwrap();
    assert_eq!(reply["title"], "Renamed");
    assert_eq!(reply["pinned"], true);
    assert_eq!(reply["autoPull"], true);
    assert_eq!(reply["defaultThreadEnvMode"], "local");
    assert_eq!(reply["projectIcon"]["text"], "ab");
    // A bad value changes nothing.
    let bad = json!({"projectId": id, "title": "No", "defaultThreadEnvMode": "cloud"});
    assert!(s.call("project_update", bad).is_err());
    let (read, _) = s.call("project_read", json!({"projectId": id})).unwrap();
    assert_eq!(read["title"], "Renamed");

    let (_, effects) = s.call("project_delete", json!({"projectId": id})).unwrap();
    assert!(matches!(
        effects[..],
        [AgentEffect::RemoveProject(_), AgentEffect::Notice(_)]
    ));
    let own = s.call(
        "project_delete",
        json!({"projectId": s.fx.project.id.as_str()}),
    );
    assert!(own.unwrap_err().contains("This chat is in that project"));
    assert!(folder.is_dir());
}

#[test]
fn a_project_with_chats_needs_force() {
    let s = Setup::new();
    let folder = s.fx._tmp.path().join("busy");
    let id = s.create(
        json!({"title": "Busy", "workspaceRoot": folder, "createWorkspaceRootIfMissing": true}),
    );
    let project = s.fx.engine.projects().unwrap();
    let project = project.iter().find(|p| p.id.as_str() == id).unwrap();
    let chat =
        s.fx.engine
            .create_thread(&project.id, "Chat", Isolation::ProjectRoot)
            .unwrap();
    let task = ScheduledTask {
        name: "Check".into(),
        prompt: "Check it.".into(),
        schedule: Schedule::Every { minutes: 30 },
        destination: TaskDestination::Continue,
        thread_id: Some(chat.id.clone()),
        ..ScheduledTask::default()
    };
    s.fx.engine
        .save_scheduled_task(task, &jiff::ZonedDateTime::now())
        .unwrap();
    let mut elsewhere = s.fx.thread("Elsewhere", Isolation::ProjectRoot).id;
    // As `delegate_task` records one the chat started in another project.
    for n in 0..2 {
        let task = json!({"id": format!("t{n}"), "parent": chat.id, "child": elsewhere,
            "title": "Task", "agent": "codex", "model": null, "own_project": true});
        s.fx.engine
            .store()
            .set_setting(&format!("delegated_task:t{n}"), &task.to_string())
            .unwrap();
        elsewhere = s.fx.thread("Elsewhere too", Isolation::ProjectRoot).id;
    }
    // An archived chat's task goes too.
    s.fx.engine.archive_thread(&chat.id, false).unwrap();
    let refused = s.call("project_delete", json!({"projectId": id}));
    assert!(refused.unwrap_err().contains("is not empty"));
    let (_, effects) = s
        .call("project_delete", json!({"projectId": id, "force": true}))
        .unwrap();
    let said = effects.iter().find_map(|effect| match effect {
        AgentEffect::Notice(said) => Some(said),
        _ => None,
    });
    let said = said.unwrap();
    assert!(
        said.contains("with 1 chat and 1 scheduled task"),
        "{said:?}"
    );
    assert!(
        said.contains("2 tasks its chats started in other projects are deleted too."),
        "{said:?}"
    );
}

#[test]
fn only_a_full_access_chat_that_does_not_plan_changes_projects() {
    let s = Setup::new();
    s.fx.engine
        .set_chat_runtime_mode(&s.chat.id, RuntimeMode::Auto)
        .unwrap();
    for (tool, args) in [
        ("project_create", json!({"title": "New"})),
        (
            "project_update",
            json!({"projectId": s.fx.project.id.as_str(), "title": "x"}),
        ),
        (
            "project_delete",
            json!({"projectId": s.fx.project.id.as_str()}),
        ),
    ] {
        let refused = s.call(tool, args).unwrap_err();
        assert!(refused.contains("full-access"), "{tool}: {refused}");
    }
    let clone = s.fx.engine.clone_for_agent(
        &s.chat.id,
        &json!({"remoteUrl": "/x", "destinationPath": "/y"}),
        &AtomicBool::new(false),
    );
    assert!(clone.unwrap_err().contains("full-access"));
    // Reading needs no more than the switch.
    assert!(s.call("project_list", json!({})).is_ok());
}

#[test]
fn a_clone_takes_no_secret_in_its_address_and_adds_no_project() {
    let s = Setup::new();
    let clone = |url: &str, to: &std::path::Path| {
        s.fx.engine.clone_for_agent(
            &s.chat.id,
            &json!({"remoteUrl": url, "destinationPath": to}),
            &AtomicBool::new(false),
        )
    };
    // A folder's name may end in a space.
    let to = s.fx._tmp.path().join("copy ");
    for url in [
        "https://me:t0ken@host.invalid/o/r",
        "https://t0ken@host.invalid/o/r",
    ] {
        let refused = clone(url, &to).unwrap_err();
        assert!(refused.contains("password or token"), "{refused}");
        assert!(!refused.contains("t0ken"));
    }
    assert!(clone("ext::sh -c id", &to).is_err());
    let before = s.fx.engine.projects().unwrap().len();
    // A repository on this machine: no network.
    let done = clone(&s.fx.project_dir.to_string_lossy(), &to).unwrap();
    assert!(to.join(".git").is_dir());
    assert_eq!(done["cwd"], to.to_string_lossy().as_ref());
    assert_eq!(s.fx.engine.projects().unwrap().len(), before);
}

#[test]
fn an_agent_adds_an_mcp_server_and_its_secret_shows_only_as_stored() {
    let s = Setup::new();
    let file = s.fx.engine.write_secret_file("k3y").unwrap();
    let server = json!({"command": "docs-server", "args": ["--stdio"],
        "env": {"KEY": {"secretFile": file}, "MODE": "fast"}});
    let (reply, effects) = s
        .call(
            "mcp_server_update",
            json!({"name": "docs", "server": server}),
        )
        .unwrap();
    assert_eq!(
        reply["servers"]["docs"]["env"]["KEY"],
        json!({"stored": true})
    );
    assert_eq!(reply["servers"]["docs"]["env"]["MODE"], "fast");
    assert!(!reply.to_string().contains("k3y"));
    let told = matches!(&effects[0], AgentEffect::Notice(said) if said.contains("docs-server"));
    assert!(told, "{effects:?}");
    // Good for one save, and only a file of request_secret is read.
    assert!(!file.exists());
    let other = s.fx._tmp.path().join("other");
    std::fs::write(&other, "x").unwrap();
    let server = json!({"command": "docs-server", "env": {"KEY": {"secretFile": other}}});
    let refused = s.call(
        "mcp_server_update",
        json!({"name": "docs", "server": server}),
    );
    assert!(refused.unwrap_err().contains("request_secret"));
    // The stored one is kept, but not for another command.
    let keep = json!({"KEY": {"stored": true}});
    let same = json!({"command": "docs-server", "args": ["--stdio"], "env": keep});
    s.call("mcp_server_update", json!({"name": "docs", "server": same}))
        .unwrap();
    let moved = json!({"command": "another", "env": keep});
    assert!(
        s.call(
            "mcp_server_update",
            json!({"name": "docs", "server": moved})
        )
        .is_err()
    );
    let project = s.fx.project.id.as_str();
    let off = json!({"projectId": project, "name": "docs", "server": {"enabled": false}});
    let (reply, _) = s.call("mcp_server_update", off).unwrap();
    assert_eq!(reply["servers"]["docs"], json!({"enabled": false}));
    s.call("mcp_server_update", json!({"name": "docs", "server": null}))
        .unwrap();
    let (reply, _) = s.call("mcp_servers_read", json!({})).unwrap();
    assert_eq!(reply["servers"], json!({}));
    s.fx.engine
        .set_chat_runtime_mode(&s.chat.id, RuntimeMode::Auto)
        .unwrap();
    let server = json!({"name": "docs", "server": {"command": "x"}});
    assert!(
        s.call("mcp_server_update", server)
            .unwrap_err()
            .contains("full-access")
    );
}

#[test]
fn a_secret_ref_gives_a_tool_the_value_once_and_the_agent_never() {
    let s = Setup::new();
    let ask = SecretAsk::parse(&json!({"label": "Key", "reason": "For the server"})).unwrap();
    let saved = |chat| {
        s.fx.engine
            .save_secret_answer(chat, &ask, &["k3y-value".to_owned()])
            .unwrap()
    };
    let answer = saved(&s.chat.id);
    assert_eq!(answer["status"], "saved");
    assert!(!answer.to_string().contains("k3y-value"), "{answer}");
    let secret_ref = answer["secretRef"].as_str().unwrap();
    let add = |name: &str, secret_ref: &str| {
        let env = json!({"KEY": {"secretRef": secret_ref, "prefix": "Bearer "}});
        let server = json!({"command": "docs-server", "env": env});
        s.call("mcp_server_update", json!({"name": name, "server": server}))
    };
    let (reply, effects) = add("docs", secret_ref).unwrap();
    assert_eq!(
        reply["servers"]["docs"]["env"]["KEY"],
        json!({"stored": true})
    );
    assert!(!format!("{reply}{effects:?}").contains("k3y-value"));
    let again = add("more", secret_ref).unwrap_err();
    assert!(again.contains("already used"), "{again}");

    // Another chat's ref is not this one's.
    let other = s.fx.thread("Other", Isolation::ProjectRoot);
    let theirs = saved(&other.id);
    let refused = add("more", theirs["secretRef"].as_str().unwrap()).unwrap_err();
    assert!(refused.contains("does not exist"), "{refused}");
    assert!(
        add("more", "secret-ref:nothing")
            .unwrap_err()
            .contains("not valid")
    );
    let settings = serde_json::to_string(&s.fx.engine.settings().unwrap()).unwrap();
    assert!(!settings.contains("k3y-value"));
}

#[test]
fn the_space_a_folder_name_ends_in_is_kept() {
    let s = Setup::new();
    let spaced = s.fx._tmp.path().join("spaced ");
    let other = s.fx._tmp.path().join("moved ");
    std::fs::create_dir(&spaced).unwrap();
    std::fs::create_dir(&other).unwrap();
    let args = json!({"title": "Spaced", "workspaceRoot": spaced,
        "createWorkspaceRootIfMissing": true});
    let id = s.create(args);
    let change = json!({"projectId": id, "workspaceRoot": other});
    let (moved, _) = s.call("project_update", change).unwrap();
    assert!(
        moved["workspaceRoot"]
            .as_str()
            .unwrap()
            .ends_with("/moved ")
    );
    let (read, _) = s.call("project_list", json!({})).unwrap();
    assert!(!read.to_string().contains("/spaced\""), "{read}");
    assert!(!s.fx._tmp.path().join("spaced").exists());
    assert!(!s.fx._tmp.path().join("moved").exists());
    // Blank is still no folder.
    for blank in ["", "  "] {
        let args = json!({"title": "Blank", "workspaceRoot": blank});
        assert!(s.call("project_create", args).is_err());
    }
}
