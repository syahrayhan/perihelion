//! `thread_group`, `environment_preferences_update`, the default model of
//! `project_update` and the outside clients' `thread_force_stop`.

mod common;

use common::Fixture;
use perihelion_core::{Thread, ThreadId};
use perihelion_engine::{
    AgentCatalog, AgentEntry, ClientTier, Isolation, OutsideStep, RuntimeMode,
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

    fn call_with(&self, agents: Vec<AgentEntry>, tool: &str, args: Value) -> Result<Value, String> {
        let catalog = AgentCatalog {
            agents,
            caller_options: Vec::new(),
            target_pick: None,
        };
        self.fx
            .engine
            .agent_tool(&self.chat.id, tool, &args, &catalog)
            .map(|answer| answer.reply)
    }

    fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
        self.call_with(Vec::new(), tool, args)
    }
}

#[test]
fn a_chat_joins_and_leaves_a_group_only_while_groups_are_on() {
    let s = Setup::new();
    let group = |chat: &ThreadId, id: &str, name: &str| {
        s.call(
            "thread_group",
            json!({"chat_id": chat.as_str(), "action": "group", "group": {"id": id, "name": name}}),
        )
    };
    let own = s.chat.id.clone();
    let off = group(&own, "ship", "Ship").unwrap_err();
    assert!(off.contains("Thread groups is off"), "{off}");
    s.fx.engine
        .update_settings(|settings| settings.thread_groups_enabled = true)
        .unwrap();

    assert!(group(&own, "not an id!", "Ship").is_err());
    assert_eq!(
        group(&own, "ship", " Ship ").unwrap()["group"]["name"],
        "Ship"
    );
    let other = s.fx.thread("Other", Isolation::ProjectRoot).id;
    // Joining keeps the group's name; a member's own call renames it.
    assert_eq!(
        group(&other, "ship", "Mine").unwrap()["group"]["name"],
        "Ship"
    );
    group(&other, "ship", "Shipping").unwrap();
    let held = s.fx.engine.thread_groups().unwrap();
    assert_eq!((held.len(), held[0].name.as_str()), (1, "Shipping"));
    let moved = group(&other, "later", "Later").unwrap_err();
    assert!(moved.contains("ungroup first"), "{moved}");
    s.call(
        "thread_group",
        json!({"chat_id": other.as_str(), "action": "ungroup"}),
    )
    .unwrap();
    assert_eq!(s.fx.engine.thread_groups().unwrap()[0].members, [own]);

    // A chat that may do more than the caller is left alone.
    s.fx.engine
        .set_chat_runtime_mode(&s.chat.id, RuntimeMode::Auto)
        .unwrap();
    s.fx.engine
        .set_chat_runtime_mode(&other, RuntimeMode::FullAccess)
        .unwrap();
    assert!(group(&other, "ship", "Shipping").is_err());
}

#[test]
fn an_agent_changes_the_preferences_perihelion_has_and_nothing_else() {
    let s = Setup::new();
    let before = s.fx.engine.settings().unwrap();
    for bad in [
        json!({"enableProviderUpdateChecks": false, "runtimeMode": "full-access"}),
        json!({"enableProviderUpdateChecks": false, "defaultThreadEnvMode": "cloud"}),
    ] {
        assert!(s.call("environment_preferences_update", bad).is_err());
    }
    assert_eq!(s.fx.engine.settings().unwrap(), before);
    let now = s
        .call(
            "environment_preferences_update",
            json!({"defaultThreadEnvMode": "local", "enableProviderUpdateChecks": false}),
        )
        .unwrap();
    assert_eq!(now["defaultThreadEnvMode"], "local");
    assert_eq!(now["enableProviderUpdateChecks"], false);
    assert_eq!(
        now["newWorktreesStartFromOrigin"],
        before.start_worktree_from_remote
    );
    let cleared = s
        .call(
            "environment_preferences_update",
            json!({"defaultThreadEnvMode": ""}),
        )
        .unwrap();
    assert_eq!(cleared["defaultThreadEnvMode"], Value::Null);

    s.fx.engine
        .set_chat_runtime_mode(&s.chat.id, RuntimeMode::Auto)
        .unwrap();
    let refused = s.call(
        "environment_preferences_update",
        json!({"enableProviderUpdateChecks": true}),
    );
    assert!(refused.unwrap_err().contains("full-access"));
}

#[test]
fn a_project_default_model_needs_a_verified_account_and_one_of_its_models() {
    let s = Setup::new();
    let account =
        s.fx.engine
            .add_provider_account("codex", "Fixture")
            .unwrap();
    let id = format!("codex@{}", account.id);
    let update_with = |available: bool, model: Value| {
        let agent = AgentEntry {
            id: id.clone(),
            provider: "codex".into(),
            label: "Codex".into(),
            available,
            models: vec![("model-a".into(), "A".into())],
            options: Vec::new(),
            usage: None,
        };
        let args = json!({"projectId": s.fx.project.id.as_str(), "title": "Renamed",
            "defaultModelSelection": model});
        s.call_with(vec![agent], "project_update", args)
    };
    let update = |model: Value| update_with(true, model);
    let chosen = json!({"instanceId": id, "model": "model-a"});
    let unverified = update(chosen.clone()).unwrap_err();
    assert!(unverified.contains("verified"), "{unverified}");
    s.fx.engine
        .record_supported_account_status("codex", &account.id, true)
        .unwrap();
    assert!(update(json!({"instanceId": id, "model": "model-z"})).is_err());
    // A refused model changes nothing.
    let project = s.fx.engine.projects().unwrap().remove(0);
    assert_ne!(project.name, "Renamed");
    let gone = update_with(false, chosen.clone()).unwrap_err();
    assert!(gone.contains("is not available"), "{gone}");
    let mut own = s.fx.engine.project_defaults(&project.id).unwrap();
    own.disabled_providers = vec!["codex".into()];
    s.fx.engine
        .save_project_defaults(&project.id, &own)
        .unwrap();
    let off = update(chosen.clone()).unwrap_err();
    assert!(off.contains("turned off for that project"), "{off}");
    own.disabled_providers.clear();
    s.fx.engine
        .save_project_defaults(&project.id, &own)
        .unwrap();

    assert_eq!(
        update(chosen.clone()).unwrap()["defaultModelSelection"],
        chosen
    );
    assert_eq!(
        update(Value::Null).unwrap()["defaultModelSelection"],
        Value::Null
    );
}

#[test]
fn an_outside_client_force_stops_only_the_latest_run_it_names() {
    let s = Setup::new();
    let engine = &s.fx.engine;
    let run = engine.thread_view(&s.chat.id).unwrap().thread.id;
    let step = |token: &str, run_id: &str, allowed: bool| {
        let args = json!({"chat_id": s.chat.id.as_str(), "run_id": run_id});
        engine.outside_step(token, "thread_force_stop", &args, allowed)
    };
    let refusal = |step: OutsideStep| match step {
        OutsideStep::Answer(Err(refusal)) => refusal,
        _ => panic!("refused"),
    };
    let (_, reader) = engine
        .add_outside_client("Reader", ClientTier::ReadOnly)
        .unwrap();
    let (_, watched) = engine
        .add_outside_client("Watched", ClientTier::Supervised)
        .unwrap();
    let (_, full) = engine
        .add_outside_client("Full", ClientTier::FullAccess)
        .unwrap();
    let status = engine.outside_step(
        &reader,
        "chat_status",
        &json!({"chat_id": s.chat.id.as_str()}),
        false,
    );
    let OutsideStep::Answer(Ok(status)) = status else {
        panic!("a status");
    };
    let latest = status["run_id"].as_str().unwrap().to_owned();
    assert_ne!(latest, run.to_string());

    assert!(refusal(step(&reader, &latest, false)).contains("only read"));
    assert!(refusal(step(&full, "", false)).contains("run_id is required"));
    assert!(refusal(step(&full, "an-older-run", false)).contains("A new turn started"));
    // Above a supervised client's limit.
    assert!(refusal(step(&watched, &latest, false)).contains("above the Supervised limit"));
    engine
        .set_chat_runtime_mode(&s.chat.id, RuntimeMode::ApprovalRequired)
        .unwrap();
    assert!(matches!(
        step(&watched, &latest, false),
        OutsideStep::Ask { message: None, .. }
    ));
    for (token, allowed) in [(&watched, true), (&full, false)] {
        assert!(matches!(
            step(token, &latest, allowed),
            OutsideStep::ForceStop { chat, run } if chat == s.chat.id && run.to_string() == latest
        ));
    }

    // A delegated task is cancelled by the chat that delegated it.
    engine
        .set_chat_runtime_mode(&s.chat.id, RuntimeMode::FullAccess)
        .unwrap();
    let agent = AgentEntry {
        id: s.fx.a.provider.clone(),
        provider: s.fx.a.provider.clone(),
        label: s.fx.a.label.clone(),
        available: true,
        models: Vec::new(),
        options: Vec::new(),
        usage: None,
    };
    let task = s
        .call_with(vec![agent], "delegate_task", json!({"task": "add tests"}))
        .unwrap();
    let child = json!({"chat_id": task["childThreadId"], "run_id": latest});
    let refused = refusal(engine.outside_step(&full, "thread_force_stop", &child, false));
    assert!(refused.contains("task_cancel"), "{refused}");
}
