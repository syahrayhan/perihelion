//! `delegate_task` and its siblings, as the app answers them for an agent.

mod common;

use common::Fixture;
use perihelion_core::{Thread, ThreadId};
use perihelion_engine::{
    AgentCatalog, AgentEffect, AgentEntry, AgentUsage, ChatProgress, Isolation, MAX_ACTIVE_TASKS,
    ProviderUsage, RuntimeMode, UsageAmount, UsageWindow,
};
use serde_json::{Value, json};

struct Setup {
    fx: Fixture,
    parent: Thread,
}

impl Setup {
    /// A parent chat whose turn is running.
    fn new() -> Self {
        let fx = Fixture::new();
        let mut settings = fx.engine.settings().unwrap();
        settings.agents_manage_chats = true;
        fx.engine.save_settings(&settings).unwrap();
        let parent = fx.thread("Parent", Isolation::ProjectRoot);
        fx.engine
            .begin_turn(&parent.id, &fx.a, "go", false)
            .unwrap();
        Self { fx, parent }
    }

    /// The same, with its database in a file, as the app has it.
    fn on_disk() -> Self {
        let mut fx = Fixture::new();
        fx.engine = perihelion_engine::Engine::open(&fx.data_dir).unwrap();
        fx.project_dir = fx._tmp.path().join("on-disk");
        fx.project = fx.engine.create_demo_project(&fx.project_dir).unwrap();
        let mut settings = fx.engine.settings().unwrap();
        settings.agents_manage_chats = true;
        fx.engine.save_settings(&settings).unwrap();
        let parent = fx.thread("Parent", Isolation::ProjectRoot);
        fx.engine
            .begin_turn(&parent.id, &fx.a, "go", false)
            .unwrap();
        Self { fx, parent }
    }

    fn catalog(&self) -> AgentCatalog {
        let entry = |choice: &perihelion_engine::AgentChoice| AgentEntry {
            id: choice.provider.clone(),
            provider: choice.provider.clone(),
            label: choice.label.clone(),
            available: true,
            models: Vec::new(),
            options: Vec::new(),
            usage: None,
        };
        AgentCatalog {
            agents: vec![entry(&self.fx.a), entry(&self.fx.b)],
            caller_options: Vec::new(),
            target_pick: None,
        }
    }

    fn tool_as(&self, caller: &ThreadId, tool: &str, args: Value) -> Result<Value, String> {
        self.fx
            .engine
            .agent_tool(caller, tool, &args, &self.catalog())
            .map(|answer| answer.reply)
    }

    fn tool(&self, tool: &str, args: Value) -> Result<Value, String> {
        self.tool_as(&self.parent.id, tool, args)
    }

    fn delegate(&self, task: &str) -> (String, ThreadId) {
        let reply = self.tool("delegate_task", json!({"task": task})).unwrap();
        (
            reply["taskId"].as_str().unwrap().to_owned(),
            ThreadId::from(reply["childThreadId"].as_str().unwrap().to_owned()),
        )
    }

    /// The app takes the child's queued message and runs it.
    fn run_child(&self, child: &ThreadId) {
        let request = self
            .fx
            .engine
            .pending_agent_requests()
            .unwrap()
            .into_iter()
            .find(|r| r.thread_id == *child)
            .expect("queued");
        assert_eq!(self.fx.engine.agent_request_refusal(&request), None);
        assert!(self.fx.engine.claim_agent_request(&request).unwrap());
        let thread = self.fx.engine.thread_view(child).unwrap().thread;
        self.fx.driver().turn(&thread, &self.fx.a, &request.text);
    }

    fn wakes(&self) -> Vec<perihelion_engine::AgentRequest> {
        self.fx.engine.settle_delegated_tasks().unwrap();
        let mut waiting = self.fx.engine.pending_agent_requests().unwrap();
        waiting.retain(|r| r.wake);
        waiting
    }
}

#[test]
fn a_finished_task_wakes_its_parent_once() {
    let setup = Setup::new();
    let (task, child) = setup.delegate("add tests for the parser");
    let view = setup.fx.engine.thread_view(&child).unwrap();
    assert_eq!(view.thread.parent_thread_id, Some(setup.parent.id.clone()));
    let status = setup.tool("task_status", json!({"taskId": task})).unwrap();
    assert_eq!(status["status"], "queued");
    assert_eq!(status["workState"], "working");
    assert!(setup.wakes().is_empty(), "not before it ends");

    setup.run_child(&child);
    let wakes = setup.wakes();
    assert_eq!(wakes.len(), 1);
    assert_eq!(wakes[0].thread_id, setup.parent.id);
    assert!(wakes[0].text.contains(&task), "{}", wakes[0].text);
    assert!(
        wakes[0].text.contains("data from another agent"),
        "{}",
        wakes[0].text
    );
    assert_eq!(setup.fx.engine.agent_request_refusal(&wakes[0]), None);
    assert!(setup.fx.engine.claim_agent_request(&wakes[0]).unwrap());
    assert!(setup.wakes().is_empty(), "only once");

    let status = setup.tool("task_status", json!({"taskId": task})).unwrap();
    assert_eq!(status["status"], "completed");
    assert!(status["summary"].as_str().unwrap().contains("agent_output"));
    let cancel = setup.tool("task_cancel", json!({"taskId": task})).unwrap();
    assert_eq!(cancel["status"], "completed", "it keeps its result");
}

#[test]
fn a_result_the_parent_read_does_not_wake_it() {
    let setup = Setup::new();
    let (task, child) = setup.delegate("look around");
    setup.run_child(&child);
    setup.tool("task_status", json!({"taskId": task})).unwrap();
    assert!(setup.wakes().is_empty());
}

#[test]
fn stop_on_the_parent_stops_its_children_and_their_children() {
    let setup = Setup::new();
    let (task, child) = setup.delegate("first part");
    setup
        .fx
        .engine
        .begin_turn(&child, &setup.fx.a, "go", false)
        .unwrap();
    let grandchild = setup
        .tool_as(&child, "delegate_task", json!({"task": "a part of it"}))
        .unwrap();
    let grandchild = ThreadId::from(grandchild["childThreadId"].as_str().unwrap().to_owned());

    assert!(
        setup
            .fx
            .engine
            .archive_thread(&setup.parent.id, false)
            .unwrap_err()
            .to_string()
            .contains("running delegated tasks")
    );
    let stopped = setup
        .fx
        .engine
        .stop_delegated_tasks(&setup.parent.id)
        .unwrap();
    assert_eq!(stopped, [grandchild.clone(), child.clone()]);
    assert!(setup.fx.engine.pending_agent_requests().unwrap().is_empty());
    // The stopped turn does nothing more; the next one reads the result.
    finish(&setup, &setup.parent.id);
    setup
        .fx
        .engine
        .begin_turn(&setup.parent.id, &setup.fx.a, "and now?", false)
        .unwrap();
    let status = setup.tool("task_status", json!({"taskId": task})).unwrap();
    assert_eq!(status["status"], "cancelled");
    assert!(setup.wakes().is_empty());
    setup
        .fx
        .engine
        .archive_thread(&setup.parent.id, false)
        .unwrap();
}

#[test]
fn a_child_is_never_looser_than_its_parent() {
    let setup = Setup::new();
    let engine = &setup.fx.engine;
    engine
        .set_chat_runtime_mode(&setup.parent.id, RuntimeMode::ApprovalRequired)
        .unwrap();
    for mode in ["auto-accept-edits", "auto", "full-access"] {
        let error = setup
            .tool("delegate_task", json!({"task": "t", "runtimeMode": mode}))
            .unwrap_err();
        assert!(error.contains("broader than parent mode"), "{error}");
    }
    let mode_pick = setup
        .tool(
            "delegate_task",
            json!({"task": "t", "target": {"options": [{"id": "mode", "value": "yolo"}]}}),
        )
        .unwrap_err();
    assert!(mode_pick.contains("agent's own mode"), "{mode_pick}");
    let (_, child) = setup.delegate("inherits");
    assert_eq!(
        engine.chat_runtime_mode(&child),
        RuntimeMode::ApprovalRequired
    );

    // The user raising the child later does not let the parent write to it.
    engine
        .set_chat_runtime_mode(&child, RuntimeMode::FullAccess)
        .unwrap();
    let request = engine
        .pending_agent_requests()
        .unwrap()
        .into_iter()
        .find(|r| r.thread_id == child)
        .unwrap();
    assert!(engine.agent_request_refusal(&request).is_some());
}

#[test]
fn a_call_after_the_run_ended_does_nothing() {
    let setup = Setup::new();
    let idle = setup.fx.thread("Idle", Isolation::ProjectRoot);
    let error = setup
        .tool_as(&idle.id, "delegate_task", json!({"task": "t"}))
        .unwrap_err();
    assert!(error.contains("turn has ended"), "{error}");
    assert!(setup.fx.engine.pending_agent_requests().unwrap().is_empty());
    assert_eq!(
        setup.fx.engine.threads(&setup.fx.project.id).unwrap().len(),
        2
    );
}

#[test]
fn a_retry_makes_one_child_and_the_switch_is_needed() {
    let setup = Setup::new();
    let ask = json!({"task": "t", "clientRequestId": "one"});
    let first = setup.tool("delegate_task", ask.clone()).unwrap();
    let again = setup.tool("delegate_task", ask.clone()).unwrap();
    assert_eq!(first["taskId"], again["taskId"]);
    assert_eq!(setup.fx.engine.pending_agent_requests().unwrap().len(), 1);

    let mut settings = setup.fx.engine.settings().unwrap();
    settings.agents_manage_chats = false;
    setup.fx.engine.save_settings(&settings).unwrap();
    let error = setup.tool("delegate_task", ask).unwrap_err();
    assert!(error.contains("turned off"), "{error}");
}

#[test]
fn delegation_ends_at_a_limit() {
    let setup = Setup::new();
    for index in 0..MAX_ACTIVE_TASKS {
        setup.delegate(&format!("part {index}"));
    }
    let error = setup
        .tool("delegate_task", json!({"task": "one more"}))
        .unwrap_err();
    assert!(error.contains("run at once"), "{error}");

    let setup = Setup::new();
    let mut caller = setup.parent.id.clone();
    for level in 0..3 {
        if level > 0 {
            setup
                .fx
                .engine
                .begin_turn(&caller, &setup.fx.a, "go", false)
                .unwrap();
        }
        let reply = setup
            .tool_as(&caller, "delegate_task", json!({"task": "deeper"}))
            .unwrap();
        caller = ThreadId::from(reply["childThreadId"].as_str().unwrap().to_owned());
    }
    setup
        .fx
        .engine
        .begin_turn(&caller, &setup.fx.a, "go", false)
        .unwrap();
    let error = setup
        .tool_as(&caller, "delegate_task", json!({"task": "too deep"}))
        .unwrap_err();
    assert!(error.contains("levels"), "{error}");
}

#[test]
fn a_cancelled_task_stops_its_chat_and_only_its_parent_may_ask() {
    let setup = Setup::new();
    let (task, child) = setup.delegate("long work");
    let other = setup.fx.thread("Other", Isolation::ProjectRoot);
    setup
        .fx
        .engine
        .begin_turn(&other.id, &setup.fx.a, "go", false)
        .unwrap();
    let error = setup
        .tool_as(&other.id, "task_cancel", json!({"taskId": task}))
        .unwrap_err();
    assert!(error.contains("belongs to thread"), "{error}");

    let answer = setup
        .fx
        .engine
        .agent_tool(
            &setup.parent.id,
            "task_cancel",
            &json!({"taskId": task}),
            &setup.catalog(),
        )
        .unwrap();
    assert_eq!(answer.reply["status"], "cancel_requested");
    assert!(matches!(&answer.effects[..], [AgentEffect::Stop(id)] if *id == child));
}

#[test]
fn auto_is_no_cover_for_an_agent_that_reviews_nothing() {
    let setup = Setup::new();
    let engine = &setup.fx.engine;
    engine
        .set_chat_runtime_mode(&setup.parent.id, RuntimeMode::Auto)
        .unwrap();
    let other = setup.fx.thread("Other", Isolation::ProjectRoot);
    engine
        .set_chat_runtime_mode(&other.id, RuntimeMode::Auto)
        .unwrap();
    let request = engine
        .request_turn(&other.id, "go", None, Some(&setup.parent.id))
        .unwrap();
    engine
        .upsert_custom_provider(perihelion_engine::CustomProviderConfig {
            id: "mine".into(),
            label: "Mine".into(),
            program: "/bin/sh".into(),
            args: Vec::new(),
            env: Vec::new(),
            default_model: "local-1".into(),
            enabled: true,
            registry: None,
        })
        .unwrap();
    assert_eq!(
        engine.agent_request_refusal_on(&request, &setup.fx.a.provider),
        None
    );
    let refused = engine
        .agent_request_refusal_on(&request, "mine")
        .expect("refused");
    assert!(refused.contains("allow everything"), "{refused}");
}

#[test]
fn a_chat_tool_never_writes_to_a_looser_chat() {
    let setup = Setup::new();
    let engine = &setup.fx.engine;
    let loose = setup.fx.thread("Loose", Isolation::ProjectRoot);
    engine
        .set_chat_runtime_mode(&loose.id, RuntimeMode::FullAccess)
        .unwrap();
    let id = loose.id.as_str();
    for (tool, args) in [
        ("interrupt_chat", json!({"chat_id": id})),
        ("organize_chat", json!({"chat_id": id, "action": "pin"})),
        (
            "rename_chat",
            json!({"chat_id": id, "action": "rename", "title": "x"}),
        ),
        (
            "configure_chat",
            json!({"chat_id": id, "modelSelection": {}}),
        ),
        ("chat_queue", json!({"chat_id": id, "action": "cancel"})),
        (
            "pending_request",
            json!({"chat_id": id, "action": "respond"}),
        ),
    ] {
        let error = setup.tool(tool, args).unwrap_err();
        assert!(error.contains("change it"), "{tool}: {error}");
    }
    // Reading it is fine.
    let read = setup
        .tool("configure_chat", json!({"chat_id": id}))
        .unwrap();
    assert_eq!(read["runtimeMode"], "full-access");
}

#[test]
fn a_chat_settles_at_the_end_of_its_own_turn() {
    let setup = Setup::new();
    let engine = &setup.fx.engine;
    let reply = setup
        .tool("organize_chat", json!({"action": "settle"}))
        .unwrap();
    assert_eq!(reply["settlesWhenTurnEnds"], true);
    assert!(!engine.close_finished_chats().unwrap(), "still running");
    let (_, child) = setup.delegate("work");
    setup.run_child(&child);
    // The turn of the parent in `Setup` never ends, so ask for a chat that ran.
    engine.begin_turn(&child, &setup.fx.a, "go", false).unwrap();
    setup
        .tool_as(&child, "organize_chat", json!({"action": "settle"}))
        .unwrap();
    let thread = engine.thread_view(&child).unwrap().thread;
    setup.fx.driver().turn(&thread, &setup.fx.a, "more");
    // A later turn was a queued message: the request is off.
    assert!(!engine.close_finished_chats().unwrap());
    let settings = engine.settings().unwrap();
    assert!(!settings.settle_marks.contains_key(child.as_str()));
}

#[test]
fn a_chat_archives_itself_once_its_turn_completes() {
    let setup = Setup::new();
    let engine = &setup.fx.engine;
    let reply = setup
        .tool("organize_chat", json!({"action": "archive"}))
        .unwrap();
    assert_eq!(reply["archivesWhenTurnEnds"], true);
    let run = engine
        .store()
        .latest_run(&setup.parent.id)
        .unwrap()
        .unwrap();
    engine
        .store()
        .finish_run(&run.id, perihelion_core::RunStatus::Completed, 1)
        .unwrap();
    // Not under a side chat that still works.
    let side = engine.create_side_chat(&setup.parent.id, "Side").unwrap();
    let set = |status| {
        let store = engine.store();
        store.modify_thread(&side.id, |side| side.status = status)
    };
    set(perihelion_core::ThreadStatus::Running).unwrap();
    assert!(!engine.close_finished_chats().unwrap());
    set(perihelion_core::ThreadStatus::Idle).unwrap();
    assert!(engine.close_finished_chats().unwrap());
    let thread = engine.thread_view(&setup.parent.id).unwrap().thread;
    assert_eq!(thread.status, perihelion_core::ThreadStatus::Archived);
}

#[test]
fn a_scheduled_task_is_never_looser_than_its_maker() {
    let setup = Setup::new();
    let engine = &setup.fx.engine;
    engine
        .set_chat_runtime_mode(&setup.parent.id, RuntimeMode::AutoAcceptEdits)
        .unwrap();
    let ask = json!({
        "prompt": "check the build",
        "schedule": {"type": "interval", "everyMs": 3_600_000},
        "clientRequestId": "one",
    });
    let made = setup.tool("schedule_task", ask.clone()).unwrap();
    assert_eq!(made["runtimeMode"], "auto-accept-edits");
    assert_eq!(made["boundThreadId"], setup.parent.id.as_str());
    let again = setup.tool("schedule_task", ask).unwrap();
    assert_eq!(made["scheduledTaskId"], again["scheduledTaskId"]);
    assert_eq!(engine.scheduled_tasks().unwrap().len(), 1);

    let id = made["scheduledTaskId"].clone();
    let paused = setup
        .tool(
            "schedule_task",
            json!({"scheduledTaskId": id, "enabled": false}),
        )
        .unwrap();
    assert_eq!(paused["enabled"], false);
    assert!(paused["nextRunAt"].is_null());

    engine
        .set_chat_runtime_mode(&setup.parent.id, RuntimeMode::ApprovalRequired)
        .unwrap();
    for (tool, args) in [
        (
            "schedule_task",
            json!({"scheduledTaskId": id, "enabled": true}),
        ),
        ("run_scheduled_task_now", json!({"scheduledTaskId": id})),
        ("delete_scheduled_task", json!({"scheduledTaskId": id})),
    ] {
        let error = setup.tool(tool, args).unwrap_err();
        assert!(error.contains("allows more"), "{tool}: {error}");
    }
}

#[test]
fn an_agents_schedule_starts_no_action_below_full_access() {
    let setup = Setup::new();
    let engine = &setup.fx.engine;
    let action = perihelion_engine::ProjectAction {
        id: "up".into(),
        name: "Up".into(),
        command: "true".into(),
        run_on_worktree_create: true,
        run_on_settle: true,
        ..Default::default()
    };
    engine
        .update_settings(|settings| settings.project_actions = vec![action])
        .unwrap();
    for (mode, runs) in [
        (RuntimeMode::ApprovalRequired, false),
        (RuntimeMode::FullAccess, true),
    ] {
        engine
            .set_chat_runtime_mode(&setup.parent.id, mode)
            .unwrap();
        let ask = json!({
            "prompt": "check the build",
            "schedule": {"type": "interval", "everyMs": 3_600_000},
            "bindToCurrentThread": false,
        });
        let task = setup.tool("schedule_task", ask).unwrap();
        let task = task["scheduledTaskId"].as_str().unwrap();
        let now = perihelion_engine::local_now();
        let due = engine.run_scheduled_task_now(task, &now).unwrap().unwrap();
        let chat = engine.prepare_task_run(&due).unwrap().thread;
        assert!(chat.worktree_path.is_some());
        let on_create = engine.take_worktree_action(&chat.id).unwrap();
        assert_eq!(on_create.is_some(), runs, "{mode:?}");
        assert_eq!(engine.settle_action(&chat).unwrap().is_some(), runs);
    }
}

#[test]
fn a_handoff_moves_the_chat_once_its_turn_ends() {
    let setup = Setup::new();
    let engine = &setup.fx.engine;
    assert_eq!(
        setup.tool("worktree_status", json!({})).unwrap()["attached"],
        false
    );
    // A name that only differs in case names the branch in its way.
    let root = engine
        .thread_view(&setup.parent.id)
        .unwrap()
        .project
        .root_path;
    let git = |dir: &str, args: &[&str]| {
        let run = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(run.status.success(), "{args:?}");
    };
    git(&root, &["config", "core.ignorecase", "true"]);
    git(&root, &["branch", "taken"]);
    for asked in ["Taken", "Taken/x"] {
        let refused = setup
            .tool("worktree_handoff", json!({"branch": asked}))
            .unwrap_err();
        assert!(refused.contains("existing branch 'taken'"), "{refused}");
    }
    let made = setup
        .tool("worktree_handoff", json!({"branch": "feature/x"}))
        .unwrap();
    assert_eq!(made["setupScript"]["status"], "skipped");
    let again = setup
        .tool("worktree_handoff", json!({"branch": "feature/y"}))
        .unwrap_err();
    assert!(again.contains("in progress"), "{again}");
    assert!(
        engine.apply_worktree_handoffs().unwrap().is_empty(),
        "running"
    );

    let run = engine
        .store()
        .latest_run(&setup.parent.id)
        .unwrap()
        .unwrap();
    engine
        .store()
        .finish_run(&run.id, perihelion_core::RunStatus::Completed, 1)
        .unwrap();
    let moved = engine.apply_worktree_handoffs().unwrap();
    assert_eq!(moved.len(), 1);
    assert_eq!(moved[0].thread.branch.as_deref(), Some("feature/x"));
    assert_eq!(
        moved[0].thread.worktree_path.as_deref(),
        made["worktreePath"].as_str()
    );
    let waiting = engine.pending_agent_requests().unwrap();
    assert_eq!(waiting.len(), 1);
    assert!(waiting[0].user, "it needs no leave to manage chats");
    assert!(waiting[0].text.contains("feature/x"));
    assert!(!engine.worktree_handoff_pending(&setup.parent.id));

    // The status tells what Git has checked out, which the chat's record may not.
    let dir = made["worktreePath"].as_str().unwrap();
    engine
        .begin_turn(&setup.parent.id, &setup.fx.a, "on", false)
        .unwrap();
    for (args, branch) in [
        (&["switch", "-q", "-c", "elsewhere"][..], json!("elsewhere")),
        (&["checkout", "-q", "--detach"][..], json!(null)),
    ] {
        git(dir, args);
        let status = setup.tool("worktree_status", json!({})).unwrap();
        assert_eq!(status["branch"], branch);
    }
}

#[test]
fn the_actions_of_a_worktree_an_agent_moves_to_need_full_access() {
    for (mode, runs) in [
        (RuntimeMode::FullAccess, true),
        (RuntimeMode::ApprovalRequired, false),
    ] {
        let setup = Setup::new();
        let engine = &setup.fx.engine;
        let action = perihelion_engine::ProjectAction {
            id: "up".into(),
            name: "Up".into(),
            command: "true".into(),
            run_on_worktree_create: true,
            run_on_settle: true,
            ..Default::default()
        };
        engine
            .update_settings(|s| s.project_actions = vec![action])
            .unwrap();
        let parent = &setup.parent.id;
        engine.set_chat_runtime_mode(parent, mode).unwrap();
        setup
            .tool("worktree_handoff", json!({"branch": "feature/x"}))
            .unwrap();
        finish(&setup, parent);
        let moved = engine.apply_worktree_handoffs().unwrap().remove(0).thread;
        let made = engine.take_worktree_action(parent).unwrap();
        assert_eq!(made.is_some(), runs, "{mode:?}");
        let settled = engine.settle_action(&moved).unwrap();
        assert_eq!(settled.is_some(), runs, "{mode:?}");
    }
}

#[test]
fn an_agent_shows_the_user_words_and_returns_data_when_asked() {
    let setup = Setup::new();
    let sent = setup
        .tool("send_to_user", json!({"message": "draft **one**"}))
        .unwrap();
    assert_eq!(sent["sentMessage"], "draft **one**");
    let view = setup.fx.engine.thread_view(&setup.parent.id).unwrap();
    assert!(view.items.iter().any(|item| item.text == "draft **one**"));
    let error = setup
        .tool("submit_output", json!({"json": "{}"}))
        .unwrap_err();
    assert!(error.contains("asked for no data"), "{error}");
}

/// A custom agent, which reviews nothing itself, so Auto allows it everything.
fn unreviewing(setup: &Setup) -> perihelion_engine::AgentChoice {
    setup
        .fx
        .engine
        .upsert_custom_provider(perihelion_engine::CustomProviderConfig {
            id: "mine".into(),
            label: "Mine".into(),
            program: "/bin/sh".into(),
            args: Vec::new(),
            env: Vec::new(),
            default_model: "local-1".into(),
            enabled: true,
            registry: None,
        })
        .unwrap();
    let mut mine = setup.fx.a.clone();
    mine.provider = "mine".into();
    mine
}

fn finish(setup: &Setup, chat: &ThreadId) {
    let store = setup.fx.engine.store();
    let run = store.latest_run(chat).unwrap().unwrap();
    store
        .finish_run(&run.id, perihelion_core::RunStatus::Completed, 1)
        .unwrap();
    store
        .modify_thread(chat, |t| t.status = perihelion_core::ThreadStatus::Idle)
        .unwrap();
}

/// Every path by which an agent causes a turn, against Auto with an agent that
/// reviews nothing.
#[test]
fn every_turn_an_agent_causes_asks_the_same_check() {
    let setup = Setup::new();
    let engine = &setup.fx.engine;
    let mine = unreviewing(&setup);
    let parent = &setup.parent.id;
    engine
        .set_chat_runtime_mode(parent, RuntimeMode::Auto)
        .unwrap();
    let other = setup.fx.thread("Other", Isolation::ProjectRoot);
    engine
        .set_chat_runtime_mode(&other.id, RuntimeMode::Auto)
        .unwrap();
    let refused = |request: &perihelion_engine::AgentRequest, path: &str| {
        let why = engine.agent_request_refusal_on(request, "mine");
        let why = why.unwrap_or_else(|| panic!("{path} ran"));
        assert!(why.contains("allow everything"), "{path}: {why}");
    };

    // A message to another chat.
    let message = engine
        .request_turn(&other.id, "go", None, Some(parent))
        .unwrap();
    refused(&message, "message");
    // A message the user sent from a terminal, then edited by an agent.
    let typed = engine
        .request_user_turn(&other.id, "mine", None, None)
        .unwrap();
    assert_eq!(engine.agent_request_refusal_on(&typed, "mine"), None);
    engine.edit_agent_request(typed, "theirs", parent).unwrap();
    let edited = engine.pending_agent_requests().unwrap();
    refused(
        edited.iter().find(|r| r.text == "theirs").unwrap(),
        "edited message",
    );
    // A message an agent wrote into the composer's queue asks this itself.
    assert!(
        engine
            .agent_turn_refusal(Some(parent), &other.id, "mine")
            .is_some()
    );
    // The chat changing its own agent.
    let mut catalog = setup.catalog();
    catalog.agents.push(AgentEntry {
        id: "mine".into(),
        provider: "mine".into(),
        label: "Mine".into(),
        available: true,
        models: Vec::new(),
        options: Vec::new(),
        usage: None,
    });
    for chat in [parent, &other.id] {
        let why = engine
            .agent_tool(
                parent,
                "configure_chat",
                &json!({"chat_id": chat.as_str(), "modelSelection": {"instanceId": "mine"}}),
                &catalog,
            )
            .unwrap_err();
        assert!(why.contains("allow everything"), "configure: {why}");
    }
    // A wake.
    engine.claim_agent_request(&message).unwrap();
    let (_, child) = setup.delegate("part");
    setup.run_child(&child);
    let wake = setup.wakes().remove(0);
    refused(&wake, "wake");
    assert_eq!(
        engine.agent_request_refusal_on(&wake, &setup.fx.a.provider),
        None,
        "the chat carries on with the agent it runs"
    );
    engine.claim_agent_request(&wake).unwrap();
    // A handoff continuation.
    setup
        .tool("worktree_handoff", json!({"branch": "feature/x"}))
        .unwrap();
    // A schedule an agent made, and a run of the user's that an agent asked for.
    let made = setup
        .tool(
            "schedule_task",
            json!({
                "prompt": "p",
                "bindToCurrentThread": false,
                "schedule": {"type": "interval", "everyMs": 3_600_000},
            }),
        )
        .unwrap();
    let users = engine
        .save_scheduled_task(
            perihelion_engine::ScheduledTask {
                name: "users".into(),
                prompt: "p".into(),
                project_id: Some(setup.fx.project.id.clone()),
                runtime_mode: RuntimeMode::Auto,
                ..Default::default()
            },
            &perihelion_engine::local_now(),
        )
        .unwrap();
    let mut claimed = Vec::new();
    for id in [made["scheduledTaskId"].as_str().unwrap(), users.id.as_str()] {
        let mut answer = engine
            .agent_tool(
                parent,
                "run_scheduled_task_now",
                &json!({"scheduledTaskId": id}),
                &setup.catalog(),
            )
            .unwrap();
        let Some(AgentEffect::RunTask(dispatch)) = answer.effects.pop() else {
            panic!("no run");
        };
        claimed.push(dispatch);
    }
    for dispatch in claimed {
        let chat = engine.prepare_task_run(&dispatch).unwrap().thread.id;
        let why = engine
            .begin_task_turn(&dispatch, &chat, &mine, "p", false, Default::default())
            .unwrap_err()
            .to_string();
        assert!(why.contains("allow everything"), "schedule: {why}");
    }
    finish(&setup, parent);
    engine.apply_worktree_handoffs().unwrap();
    let waiting = engine.pending_agent_requests().unwrap();
    let continuation = waiting.iter().find(|r| r.wake).unwrap();
    refused(continuation, "handoff continuation");
}

#[test]
fn a_cancelled_child_being_prepared_never_begins() {
    let setup = Setup::new();
    let engine = &setup.fx.engine;
    let claim = |child: &ThreadId| {
        let request = engine
            .pending_agent_requests()
            .unwrap()
            .into_iter()
            .find(|r| r.thread_id == *child)
            .unwrap();
        assert!(engine.claim_agent_request(&request).unwrap());
        request
    };
    let cancel = |task: &str| setup.tool("task_cancel", json!({"taskId": task})).unwrap();

    // Claimed, not begun.
    let (task, child) = setup.delegate("first");
    let request = claim(&child);
    cancel(&task);
    engine.requeue_agent_request(&request).unwrap();
    assert!(engine.pending_agent_requests().unwrap().is_empty());
    let why = engine
        .begin_turn(&child, &setup.fx.a, &request.text, false)
        .unwrap_err();
    assert!(why.to_string().contains("cancelled"), "{why}");
    assert!(engine.store().latest_run(&child).unwrap().is_none());
    // The user can still use the chat.
    engine
        .begin_turn(&child, &setup.fx.a, "hello", false)
        .unwrap();

    // Begun, not yet sent.
    let (task, child) = setup.delegate("second");
    let request = claim(&child);
    let plan = engine
        .begin_turn(&child, &setup.fx.a, &request.text, false)
        .unwrap();
    engine.end_stopped_turn(&plan).unwrap();
    cancel(&task);
    assert!(engine.end_stopped_turn(&plan).is_err());
    let run = engine.store().latest_run(&child).unwrap().unwrap();
    assert!(run.finished_at.is_some());
}

/// Runs `call`, and presses Stop on the parent while the worktree it makes is
/// being checked out.
fn stopped_mid_way<T: Send>(setup: &Setup, call: impl FnOnce() -> T + Send) -> T {
    let stop = || {
        let engine = &setup.fx.engine;
        engine.stop_delegated_tasks(&setup.parent.id).unwrap();
    };
    mid_checkout(setup, &setup.fx.project_dir, stop, call)
}

/// Runs `call`, and `meanwhile` while a worktree of `repo` that it makes is being
/// checked out.
fn mid_checkout<T: Send>(
    setup: &Setup,
    repo: &std::path::Path,
    meanwhile: impl FnOnce(),
    call: impl FnOnce() -> T + Send,
) -> T {
    use std::os::unix::fs::PermissionsExt as _;
    let fx = &setup.fx;
    let (at, go) = (fx._tmp.path().join("at"), fx._tmp.path().join("go"));
    let hook = repo.join(".git/hooks/post-checkout");
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\ntouch '{}'\nn=0\nwhile [ ! -e '{}' ] && [ $n -lt 400 ]; do sleep 0.05; n=$((n+1)); done\n",
            at.display(),
            go.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::thread::scope(|scope| {
        let call = scope.spawn(call);
        for _ in 0..400 {
            if at.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(at.exists(), "the hook did not run");
        meanwhile();
        std::fs::write(&go, "").unwrap();
        call.join().unwrap()
    })
}

#[test]
fn stop_while_delegating_leaves_no_child() {
    let setup = Setup::new();
    let engine = &setup.fx.engine;
    let chats = || engine.threads(&setup.fx.project.id).unwrap().len();
    let before = chats();
    let error = stopped_mid_way(&setup, || {
        setup.tool(
            "delegate_task",
            json!({"task": "t", "isolation": "worktree"}),
        )
    })
    .unwrap_err();
    assert!(error.contains("has ended"), "{error}");
    assert_eq!(chats(), before);
    assert!(engine.pending_agent_requests().unwrap().is_empty());
    assert!(engine.delegated_by(&setup.parent.id).unwrap().is_empty());
    // The stopped turn may do nothing more while it winds down.
    let late = setup.tool("delegate_task", json!({"task": "t"}));
    assert!(late.unwrap_err().contains("has ended"));
}

#[test]
fn a_parent_deleted_while_its_tasks_worktree_is_made_leaves_none() {
    for elsewhere in [false, true] {
        let setup = Setup::new();
        setup.share_chats(true);
        let engine = &setup.fx.engine;
        let project = match elsewhere {
            true => setup.other_project("there"),
            false => setup.fx.project.clone(),
        };
        let root = std::path::Path::new(&project.root_path);
        let listed = || {
            (
                common::git(root, &["worktree", "list"]).lines().count(),
                common::git(root, &["branch", "--list"]),
            )
        };
        let before = listed();
        let delete = || {
            engine.delete_thread(&setup.parent.id, false).unwrap();
        };
        let args = json!({"task": "t", "isolation": "worktree",
            "target": {"projectId": project.id.to_string()}});
        mid_checkout(&setup, root, delete, || setup.tool("delegate_task", args)).unwrap_err();
        assert_eq!(listed(), before, "elsewhere: {elsewhere}");
    }
}

#[test]
fn stop_while_handing_off_leaves_no_worktree() {
    let setup = Setup::new();
    let error = stopped_mid_way(&setup, || {
        setup.tool("worktree_handoff", json!({"branch": "feature/x"}))
    })
    .unwrap_err();
    assert!(error.contains("has ended"), "{error}");
    let engine = &setup.fx.engine;
    assert!(!engine.worktree_handoff_pending(&setup.parent.id));
    let out = std::process::Command::new("git")
        .args(["branch", "--list", "feature/x"])
        .current_dir(&setup.fx.project_dir)
        .output()
        .unwrap();
    assert!(out.stdout.is_empty(), "the branch is gone too");
}

#[test]
fn a_child_that_carries_on_wakes_its_parent_with_the_real_result() {
    let setup = Setup::new();
    let engine = &setup.fx.engine;
    let (task, child) = setup.delegate("move and work");
    let request = engine.pending_agent_requests().unwrap().remove(0);
    engine.claim_agent_request(&request).unwrap();
    engine
        .begin_turn(&child, &setup.fx.a, &request.text, false)
        .unwrap();
    setup
        .tool_as(&child, "worktree_handoff", json!({"branch": "feature/x"}))
        .unwrap();
    // A handoff's continuation is queued as a wake too, for the child itself.
    let woken = || {
        let mut wakes = setup.wakes();
        wakes.retain(|r| r.thread_id == setup.parent.id);
        wakes.len()
    };
    finish(&setup, &child);
    assert_eq!(woken(), 0, "it moves and carries on");
    engine.apply_worktree_handoffs().unwrap();
    assert_eq!(woken(), 0, "the continuation waits");
    // The app will send it on by itself, after a usage limit.
    let go_on = engine.pending_agent_requests().unwrap().remove(0);
    engine.claim_agent_request(&go_on).unwrap();
    engine
        .begin_turn(&child, &setup.fx.a, &go_on.text, false)
        .unwrap();
    finish(&setup, &child);
    engine.set_continuing(&child, true);
    assert_eq!(woken(), 0, "it resumes by itself");
    engine.set_continuing(&child, false);
    assert_eq!(woken(), 1);
    let status = setup.tool("task_status", json!({"taskId": task})).unwrap();
    assert_eq!(status["status"], "completed");
}

#[test]
fn schedules_and_tasks_stay_in_the_callers_project() {
    let setup = Setup::new();
    let engine = &setup.fx.engine;
    let elsewhere = setup
        .fx
        .engine
        .create_demo_project(&setup.fx._tmp.path().join("elsewhere"))
        .unwrap();
    let theirs = engine
        .save_scheduled_task(
            perihelion_engine::ScheduledTask {
                name: "theirs".into(),
                prompt: "secret words".into(),
                project_id: Some(elsewhere.id.clone()),
                runtime_mode: RuntimeMode::ApprovalRequired,
                ..Default::default()
            },
            &perihelion_engine::local_now(),
        )
        .unwrap();
    let schedule = json!({"type": "interval", "everyMs": 3_600_000});
    let listed = |args: Value| {
        let reply = setup.tool("list_scheduled_tasks", args).unwrap();
        reply["tasks"].as_array().unwrap().len()
    };
    assert_eq!(listed(json!({"projectId": elsewhere.id.to_string()})), 0);
    assert_eq!(listed(json!({"scheduledTaskId": theirs.id})), 0);
    for tool in [
        "schedule_task",
        "run_scheduled_task_now",
        "delete_scheduled_task",
    ] {
        let ask = |id: &str| {
            setup
                .tool(tool, json!({"scheduledTaskId": id, "enabled": false}))
                .unwrap_err()
        };
        assert_eq!(ask(&theirs.id), ask("no such task"), "{tool}");
    }
    let make = |project: &str| {
        let args = json!({"prompt": "p", "schedule": schedule, "projectId": project});
        setup.tool("schedule_task", args).unwrap_err()
    };
    assert_eq!(make(elsewhere.id.as_str()), make("no-such-project"));
    assert_eq!(engine.scheduled_tasks().unwrap().len(), 1);

    let mut settings = engine.settings().unwrap();
    settings.share_chats_with_agents = true;
    engine.save_settings(&settings).unwrap();
    assert_eq!(listed(json!({"projectId": elsewhere.id.to_string()})), 1);

    // Another project's delegated task reads like one that does not exist.
    settings.share_chats_with_agents = false;
    engine.save_settings(&settings).unwrap();
    let (task, _) = setup.delegate("mine");
    let stranger = engine
        .create_thread(&elsewhere.id, "Stranger", Isolation::ProjectRoot)
        .unwrap();
    engine
        .begin_turn(&stranger.id, &setup.fx.a, "go", false)
        .unwrap();
    let error = setup
        .tool_as(&stranger.id, "task_status", json!({"taskId": task}))
        .unwrap_err();
    assert!(error.contains("No delegated task"), "{error}");
}

#[test]
fn a_handoff_that_cannot_move_is_kept_and_holds_back_no_other() {
    let setup = Setup::on_disk();
    let engine = &setup.fx.engine;
    let other = setup.fx.thread("Other", Isolation::ProjectRoot);
    engine
        .begin_turn(&other.id, &setup.fx.a, "go", false)
        .unwrap();
    for (chat, branch) in [(&setup.parent.id, "feature/a"), (&other.id, "feature/b")] {
        setup
            .tool_as(chat, "worktree_handoff", json!({"branch": branch}))
            .unwrap();
        finish(&setup, chat);
    }
    let db =
        rusqlite::Connection::open(perihelion_engine::database_path(&setup.fx.data_dir)).unwrap();
    db.execute_batch(&format!(
        "CREATE TRIGGER stuck BEFORE UPDATE OF worktree_path ON threads \
         WHEN NEW.id = '{}' BEGIN SELECT RAISE(ABORT, 'stuck'); END",
        setup.parent.id
    ))
    .unwrap();
    let moved = engine.apply_worktree_handoffs().unwrap();
    assert_eq!(moved.len(), 1);
    assert_eq!(moved[0].thread.id, other.id);
    assert!(engine.worktree_handoff_pending(&setup.parent.id));
    db.execute_batch("DROP TRIGGER stuck").unwrap();
    let moved = engine.apply_worktree_handoffs().unwrap();
    assert_eq!(moved[0].thread.id, setup.parent.id);
    assert!(!engine.worktree_handoff_pending(&setup.parent.id));
}

#[test]
fn an_agent_does_not_archive_a_chat_at_work() {
    let setup = Setup::new();
    let engine = &setup.fx.engine;
    let busy = setup.fx.thread("Busy", Isolation::ProjectRoot);
    engine
        .begin_turn(&busy.id, &setup.fx.a, "go", false)
        .unwrap();
    let archive = json!({"chat_id": busy.id.as_str(), "action": "archive"});
    let error = setup.tool("organize_chat", archive.clone()).unwrap_err();
    assert!(error.contains("Stop the agent"), "{error}");
    finish(&setup, &busy.id);
    setup.tool("organize_chat", archive).unwrap();
}

#[test]
fn a_child_lost_when_the_app_closed_does_not_stay_queued() {
    let setup = Setup::on_disk();
    let engine = &setup.fx.engine;
    let (task, _) = setup.delegate("never starts");
    let request = engine.pending_agent_requests().unwrap().remove(0);
    engine.claim_agent_request(&request).unwrap();
    // The next start of the app.
    perihelion_engine::Engine::open(&setup.fx.data_dir).unwrap();
    let status = engine.chat_progress(&request.thread_id).unwrap();
    assert!(
        matches!(status, perihelion_engine::ChatProgress::Refused(_)),
        "{status:?}"
    );
    let wakes = setup.wakes();
    assert_eq!(wakes.len(), 1);
    assert!(wakes[0].text.contains(&task));
}

/// The message the app sends by itself to carry `chat` on.
fn carried_on(setup: &Setup, chat: &ThreadId) -> perihelion_engine::Result<()> {
    let context = perihelion_engine::UserMessageContext::default().carrying_on();
    setup
        .fx
        .engine
        .begin_turn_with_context(chat, &setup.fx.a, "Continue.", false, context)
        .map(drop)
}

#[test]
fn a_cancel_or_a_stop_ends_every_kind_of_plan() {
    for way in ["task_cancel", "stop on the parent", "stop on the chat"] {
        let setup = Setup::new();
        let engine = &setup.fx.engine;
        let (task, child) = setup.delegate("work");
        // A message the app took and has not begun, and one still queued.
        let request = engine.pending_agent_requests().unwrap().remove(0);
        engine.claim_agent_request(&request).unwrap();
        let queued = serde_json::to_string(&request).unwrap();
        engine.store().set_setting(&request.key, &queued).unwrap();
        // A resume after a usage limit, or a continue at launch.
        engine.set_continuing(&child, true);
        // A turn the closing of the app cut off.
        let cut = json!({
            "thread_id": child.to_string(), "run_id": "r", "request": "work",
            "provider": "claude", "model": "", "interrupted_at": 1,
        });
        engine
            .store()
            .set_setting(&format!("interrupted_turn:{child}"), &cut.to_string())
            .unwrap();
        assert_eq!(engine.interrupted_turns().unwrap().len(), 1);

        match way {
            "task_cancel" => {
                setup.tool("task_cancel", json!({"taskId": task})).unwrap();
            }
            "stop on the parent" => {
                engine.stop_delegated_tasks(&setup.parent.id).unwrap();
            }
            _ => {
                engine.stop_delegated_tasks(&child).unwrap();
            }
        }

        assert!(engine.pending_agent_requests().unwrap().is_empty(), "{way}");
        assert!(engine.interrupted_turns().unwrap().is_empty(), "{way}");
        assert_ne!(
            engine.chat_progress(&child).unwrap(),
            perihelion_engine::ChatProgress::Working,
            "{way}"
        );
        let why = carried_on(&setup, &child).unwrap_err().to_string();
        assert!(why.contains("did not carry it on"), "{way}: {why}");
        engine.requeue_agent_request(&request).unwrap();
        assert!(engine.pending_agent_requests().unwrap().is_empty(), "{way}");
        let why = engine
            .begin_turn(&child, &setup.fx.a, &request.text, false)
            .unwrap_err()
            .to_string();
        assert!(why.contains("cancelled"), "{way}: {why}");
        assert!(
            engine.store().latest_run(&child).unwrap().is_none(),
            "{way}"
        );
        // The user's own message still works.
        engine
            .begin_turn(&child, &setup.fx.a, "hello", false)
            .unwrap();
    }
}

#[test]
fn a_stopped_turn_is_not_planned_to_carry_on() {
    let setup = Setup::new();
    let engine = &setup.fx.engine;
    engine.stop_delegated_tasks(&setup.parent.id).unwrap();
    finish(&setup, &setup.parent.id);
    // The limit came in as the turn was being stopped.
    engine.set_continuing(&setup.parent.id, true);
    assert!(carried_on(&setup, &setup.parent.id).is_err());
}

#[test]
fn a_cancel_before_the_move_queues_no_continuation() {
    for way in ["task_cancel", "stop on the chat"] {
        let setup = Setup::new();
        let engine = &setup.fx.engine;
        let (task, child) = setup.delegate("move and work");
        let request = engine.pending_agent_requests().unwrap().remove(0);
        engine.claim_agent_request(&request).unwrap();
        engine
            .begin_turn(&child, &setup.fx.a, &request.text, false)
            .unwrap();
        setup
            .tool_as(&child, "worktree_handoff", json!({"branch": "feature/x"}))
            .unwrap();
        // The turn ended and the chat has not moved yet.
        finish(&setup, &child);
        if way == "task_cancel" {
            setup.tool("task_cancel", json!({"taskId": task})).unwrap();
        } else {
            engine.stop_delegated_tasks(&child).unwrap();
        }
        assert_eq!(engine.apply_worktree_handoffs().unwrap().len(), 1, "{way}");
        assert!(engine.pending_agent_requests().unwrap().is_empty(), "{way}");
        assert!(!engine.worktree_handoff_pending(&child), "{way}");
        // The user's own message later still works.
        engine
            .begin_turn(&child, &setup.fx.a, "hello", false)
            .unwrap();
    }
}

#[test]
fn an_archived_chat_no_longer_counts_as_working() {
    let setup = Setup::new();
    let engine = &setup.fx.engine;
    let (_, child) = setup.delegate("work");
    setup.run_child(&child);
    // It waits for a usage limit to lift.
    engine.set_continuing(&child, true);
    engine.archive_thread(&child, false).unwrap();
    assert_ne!(
        engine.chat_progress(&child).unwrap(),
        perihelion_engine::ChatProgress::Working
    );
    assert!(carried_on(&setup, &child).is_err());
}

#[test]
fn only_the_cancelled_request_is_refused_not_words_that_hold_it() {
    let setup = Setup::new();
    let engine = &setup.fx.engine;
    let cancelled = |task: &str| {
        let (id, child) = setup.delegate(task);
        let request = engine.pending_agent_requests().unwrap().remove(0);
        engine.claim_agent_request(&request).unwrap();
        setup.tool("task_cancel", json!({"taskId": id})).unwrap();
        (child, request.text)
    };

    let (child, text) = cancelled("fix it");
    let longer = format!("please {text} now");
    engine
        .begin_turn(&child, &setup.fx.a, &longer, false)
        .unwrap();

    // What the app put around it does not hide the request.
    let (child, text) = cancelled("fix that");
    let context = perihelion_engine::UserMessageContext::default().answering(text.clone());
    let sent = format!("Plan first.\n{text}");
    let why = engine
        .begin_turn_with_context(&child, &setup.fx.a, &sent, false, context)
        .unwrap_err()
        .to_string();
    assert!(why.contains("cancelled"), "{why}");
}

/// Perihelion begins to compact the idle `chat` by itself.
fn compacting(setup: &Setup, chat: &ThreadId) {
    let engine = &setup.fx.engine;
    let last = engine.store().latest_run(chat).unwrap().unwrap();
    let mut session = engine
        .store()
        .get_session(&last.session_id)
        .unwrap()
        .unwrap();
    session.native_session_id = Some("native".into());
    session.last_completed_run_ordinal = last.ordinal;
    engine.store().upsert_session(&session).unwrap();
    let context = perihelion_engine::UserMessageContext::default()
        .with_idle_compaction(perihelion_engine::IdleCompaction::OnReturn);
    engine
        .begin_turn_with_context(chat, &setup.fx.a, "/compact", true, context)
        .unwrap();
    assert_eq!(engine.chat_progress(chat).unwrap(), ChatProgress::Working);
}

#[test]
fn a_compaction_does_not_replace_what_the_chat_answered() {
    let setup = Setup::new();
    let engine = &setup.fx.engine;
    let (task, child) = setup.delegate("count");
    setup.run_child(&child);
    let task = json!({"taskId": task});
    let before = setup.tool("task_status", task.clone()).unwrap();
    assert_eq!(before["status"], "completed");
    assert!(before["summary"].is_string());

    // The user stops the compaction, which ends the chat's turn, not the task.
    compacting(&setup, &child);
    let store = engine.store();
    let run = store.latest_run(&child).unwrap().unwrap();
    store
        .finish_run(&run.id, perihelion_core::RunStatus::Interrupted, 1)
        .unwrap();
    store
        .modify_thread(&child, |t| t.status = perihelion_core::ThreadStatus::Idle)
        .unwrap();
    assert_eq!(setup.tool("task_status", task).unwrap(), before);
}

#[test]
fn what_waits_for_the_end_of_a_turn_knows_it_after_a_compaction() {
    for way in ["move", "archive"] {
        let setup = Setup::new();
        let engine = &setup.fx.engine;
        let parent = &setup.parent.id;
        let (tool, args) = match way {
            "move" => ("worktree_handoff", json!({"branch": "feature/x"})),
            _ => ("organize_chat", json!({"action": "archive"})),
        };
        setup.tool(tool, args).unwrap();
        finish(&setup, parent);
        compacting(&setup, parent);
        assert!(engine.apply_worktree_handoffs().unwrap().is_empty());
        assert!(!engine.close_finished_chats().unwrap());
        finish(&setup, parent);
        if way == "move" {
            assert_eq!(engine.apply_worktree_handoffs().unwrap().len(), 1);
            assert_eq!(engine.pending_agent_requests().unwrap().len(), 1);
        } else {
            assert!(engine.close_finished_chats().unwrap());
        }
    }
}

#[test]
fn a_queued_message_taken_back_ends_the_wait_for_it() {
    let setup = Setup::new();
    let engine = &setup.fx.engine;
    let (task, _child) = setup.delegate("count");
    let request = engine.pending_agent_requests().unwrap().remove(0);
    engine.cancel_agent_request(&request).unwrap();
    let status = setup.tool("task_status", json!({"taskId": task})).unwrap();
    assert_eq!(status["status"], "failed");
}

#[test]
fn a_follow_up_taken_back_leaves_the_task_before_it() {
    // The follow-up comes before the task begins, while it runs, and after it.
    for when in ["claimed", "running", "done"] {
        let setup = Setup::new();
        let engine = &setup.fx.engine;
        let (task, child) = setup.delegate("count");
        let first = engine.pending_agent_requests().unwrap().remove(0);
        engine.claim_agent_request(&first).unwrap();
        let begin = || {
            engine
                .begin_turn(&child, &setup.fx.a, &first.text, false)
                .unwrap();
        };
        if when != "claimed" {
            begin();
        }
        if when == "done" {
            finish(&setup, &child);
        }
        engine
            .request_turn(&child, "and more", None, Some(&setup.parent.id))
            .unwrap();
        let second = engine.pending_agent_requests().unwrap().remove(0);
        engine.cancel_agent_request(&second).unwrap();
        let status = || {
            let status = setup.tool("task_status", json!({"taskId": task})).unwrap();
            status["status"].as_str().unwrap().to_owned()
        };
        match when {
            "claimed" => {
                assert_eq!(status(), "queued");
                begin();
                finish(&setup, &child);
            }
            "running" => {
                assert_eq!(status(), "running");
                finish(&setup, &child);
            }
            _ => {}
        }
        assert_eq!(status(), "completed", "{when}");
    }
}

#[test]
fn a_request_put_back_is_not_refused_with_a_later_one_of_the_same_words() {
    let setup = Setup::new();
    let engine = &setup.fx.engine;
    let (task, child) = setup.delegate("fix it");
    let request = engine.pending_agent_requests().unwrap().remove(0);
    engine.claim_agent_request(&request).unwrap();
    engine.requeue_agent_request(&request).unwrap();
    setup.tool("task_cancel", json!({"taskId": task})).unwrap();
    engine
        .begin_turn(&child, &setup.fx.a, &request.text, false)
        .unwrap();
}

#[test]
fn a_message_the_app_is_about_to_begin_hides_what_was_before_it() {
    // The one before it could not start, or completed after it was queued.
    for before in ["failed", "completed"] {
        let setup = Setup::new();
        let engine = &setup.fx.engine;
        let (task, child) = setup.delegate("count");
        let first = engine.pending_agent_requests().unwrap().remove(0);
        engine.claim_agent_request(&first).unwrap();
        engine
            .request_turn(&child, "and more", None, Some(&setup.parent.id))
            .unwrap();
        if before == "failed" {
            engine.agent_turn_failed(&child, "no agent");
        } else {
            engine
                .begin_turn(&child, &setup.fx.a, &first.text, false)
                .unwrap();
            finish(&setup, &child);
        }
        let second = engine.pending_agent_requests().unwrap().remove(0);
        engine.claim_agent_request(&second).unwrap();
        assert!(setup.wakes().is_empty(), "{before}");
        engine
            .begin_turn(&child, &setup.fx.a, &second.text, false)
            .unwrap();
        assert!(setup.wakes().is_empty(), "{before}");
        finish(&setup, &child);
        let wakes = setup.wakes();
        assert_eq!(wakes.len(), 1, "{before}");
        assert!(wakes[0].text.contains("completed"), "{}", wakes[0].text);
        assert!(wakes[0].text.contains(&task));
    }
}

#[test]
fn a_failed_start_shows_though_the_message_behind_it_is_taken_back() {
    let setup = Setup::new();
    let engine = &setup.fx.engine;
    let (task, child) = setup.delegate("count");
    setup.run_child(&child);
    let ask = |text: &str| {
        engine
            .request_turn(&child, text, None, Some(&setup.parent.id))
            .unwrap()
    };
    let first = ask("more");
    engine.claim_agent_request(&first).unwrap();
    let second = ask("and more");
    engine.agent_turn_failed(&child, "no agent");
    engine.cancel_agent_request(&second).unwrap();
    let status = setup.tool("task_status", json!({"taskId": task})).unwrap();
    assert_eq!(status["status"], "failed");
}

#[test]
fn a_preview_is_checked_as_a_published_page_and_stored_nowhere() {
    let s = Setup::new();
    let look = |args| s.fx.engine.html_preview_page(&s.parent.id, &args);
    let preview = look(json!({"html": "<p>x</p>", "width": 90, "appearance": "light"})).unwrap();
    assert_eq!((preview.width, preview.dark), (240, Some(false)));
    let preview = look(json!({"html": "<p>x</p>"})).unwrap();
    assert_eq!((preview.width, preview.dark), (728, None));
    let tall = look(json!({"html": "<div style=\"height:100vh\"></div>"}));
    assert!(tall.unwrap_err().contains("viewport height unit"));
    assert!(look(json!({})).unwrap_err().contains("exactly one"));
    let items = s.fx.engine.thread_view(&s.parent.id).unwrap().items;
    assert!(items.iter().all(|item| !item.text.starts_with("Visual:")));
    let idle = s.fx.thread("Idle", Isolation::ProjectRoot);
    assert!(
        s.fx.engine
            .html_preview_page(&idle.id, &json!({"html": "<p>x</p>"}))
            .is_err()
    );
}

#[test]
fn only_a_chat_in_full_access_gives_a_scheduled_task_a_gate_script() {
    let setup = Setup::new();
    let engine = &setup.fx.engine;
    let mode = |mode| {
        engine
            .set_chat_runtime_mode(&setup.parent.id, mode)
            .unwrap()
    };
    let ask = json!({
        "prompt": "check the build",
        "schedule": {"type": "interval", "everyMs": 3_600_000},
        "gateScript": "true",
    });
    mode(RuntimeMode::Auto);
    let error = setup.tool("schedule_task", ask.clone()).unwrap_err();
    assert!(error.contains("Full access"), "{error}");
    assert!(engine.scheduled_tasks().unwrap().is_empty());

    mode(RuntimeMode::FullAccess);
    let made = setup.tool("schedule_task", ask).unwrap();
    assert_eq!(made["gateScript"], "true");
    let id = made["scheduledTaskId"].clone();
    // The chat and, by the user's hand, the task go narrower; the gate stays.
    mode(RuntimeMode::ApprovalRequired);
    let mut task = engine.scheduled_tasks().unwrap().remove(0);
    task.runtime_mode = RuntimeMode::ApprovalRequired;
    engine
        .save_scheduled_task(task, &perihelion_engine::local_now())
        .unwrap();
    for change in [
        json!({"scheduledTaskId": id, "title": "Other"}),
        json!({"scheduledTaskId": id, "gateScript": ""}),
        json!({"scheduledTaskId": id, "enabled": false, "prompt": "something else"}),
    ] {
        let error = setup.tool("schedule_task", change).unwrap_err();
        assert!(error.contains("Full access"), "{error}");
    }
    let paused = setup
        .tool(
            "schedule_task",
            json!({"scheduledTaskId": id, "enabled": false}),
        )
        .unwrap();
    assert_eq!(paused["gateScript"], "true");
    let error = setup
        .tool(
            "schedule_task",
            json!({"scheduledTaskId": id, "enabled": true}),
        )
        .unwrap_err();
    assert!(error.contains("Full access"), "{error}");

    mode(RuntimeMode::FullAccess);
    let mut task = engine.scheduled_tasks().unwrap().remove(0);
    task.runtime_mode = RuntimeMode::FullAccess;
    engine
        .save_scheduled_task(task, &perihelion_engine::local_now())
        .unwrap();
    let cleared = setup
        .tool(
            "schedule_task",
            json!({"scheduledTaskId": id, "gateScript": ""}),
        )
        .unwrap();
    assert!(cleared["gateScript"].is_null());
}

#[test]
fn a_bare_driver_is_the_account_in_use_and_an_instance_id_is_exact() {
    let setup = Setup::new();
    let entry = |id: &str| AgentEntry {
        id: id.into(),
        provider: "claude-code".into(),
        label: id.into(),
        available: true,
        models: Vec::new(),
        options: Vec::new(),
        usage: None,
    };
    // As the app lists them: the account in use before the own sign-in.
    let mut catalog = setup.catalog();
    catalog.agents = vec![entry("claude-code@work"), entry("claude-code")];
    for (target, expected) in [
        (json!({"driverKind": "claude-code"}), "claude-code@work"),
        (json!({"providerInstanceId": "claude-code"}), "claude-code"),
    ] {
        let reply = setup
            .fx
            .engine
            .agent_tool(
                &setup.parent.id,
                "delegate_task",
                &json!({"task": expected, "target": target}),
                &catalog,
            )
            .unwrap()
            .reply;
        let child = reply["childThreadId"].as_str().unwrap();
        let waiting = setup.fx.engine.pending_agent_requests().unwrap();
        let request = waiting.iter().find(|r| r.thread_id.as_str() == child);
        let request = request.unwrap();
        assert_eq!(request.agent.as_deref(), Some(expected));
        assert!(request.exact);
    }
}

impl Setup {
    fn share_chats(&self, on: bool) {
        let mut settings = self.fx.engine.settings().unwrap();
        settings.share_chats_with_agents = on;
        self.fx.engine.save_settings(&settings).unwrap();
    }

    fn other_project(&self, name: &str) -> perihelion_core::Project {
        self.fx
            .engine
            .create_demo_project(&self.fx._tmp.path().join(name))
            .unwrap()
    }

    fn delegate_into(&self, project: &perihelion_core::ProjectId) -> Result<ThreadId, String> {
        let args = json!({"task": "t", "target": {"projectId": project.to_string()}});
        let reply = self.tool("delegate_task", args)?;
        Ok(ThreadId::from(
            reply["childThreadId"].as_str().unwrap().to_owned(),
        ))
    }

    fn thread(&self, id: &ThreadId) -> Option<Thread> {
        self.fx.engine.store().get_thread(id).unwrap()
    }
}

#[test]
fn another_project_is_reached_only_while_chats_are_shared() {
    let setup = Setup::new();
    let there = setup.other_project("there");
    let refused = setup.delegate_into(&there.id).unwrap_err();
    assert!(
        refused.contains("Share chat history with agents"),
        "{refused}"
    );
    // Unshared, a project that exists reads like one that does not.
    let unknown = perihelion_core::ProjectId::from("no-such-project".to_owned());
    assert_eq!(setup.delegate_into(&unknown).unwrap_err(), refused);

    setup.share_chats(true);
    assert!(
        setup
            .delegate_into(&unknown)
            .unwrap_err()
            .contains("not found")
    );
    let child = setup
        .thread(&setup.delegate_into(&there.id).unwrap())
        .unwrap();
    assert_eq!(child.project_id, there.id);
    assert_eq!(child.parent_thread_id, Some(setup.parent.id.clone()));
    let folder = setup.fx.engine.workdir(&child).unwrap();
    assert_eq!(folder, std::path::Path::new(&there.root_path));
    // Its own project by name is the same as none.
    setup.share_chats(false);
    let own = setup.delegate_into(&setup.fx.project.id).unwrap();
    assert_eq!(setup.thread(&own).unwrap().project_id, setup.fx.project.id);
}

#[test]
fn a_task_elsewhere_takes_nothing_of_the_parents_folder() {
    let setup = Setup::new();
    setup.share_chats(true);
    let there = setup.other_project("there");
    let root = std::path::Path::new(&there.root_path);
    let git = |args: &[&str]| {
        let done = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(done.status.success(), "{args:?}");
        String::from_utf8_lossy(&done.stdout).trim().to_owned()
    };
    let default = git(&["rev-parse", "HEAD"]);
    git(&["switch", "-q", "-c", "topic"]);
    git(&["commit", "-q", "--allow-empty", "-m", "on a topic"]);

    // The parent works in a worktree of its own project, which means nothing there.
    let parent = setup.fx.thread("Worktree", Isolation::Worktree);
    setup
        .fx
        .engine
        .begin_turn(&parent.id, &setup.fx.a, "go", false)
        .unwrap();
    let ask = |isolation: &str, project: &str| {
        let args = json!({"task": "t", "isolation": isolation, "target": {"projectId": project}});
        let reply = setup.tool_as(&parent.id, "delegate_task", args).unwrap();
        let id = ThreadId::from(reply["childThreadId"].as_str().unwrap().to_owned());
        setup.thread(&id).unwrap()
    };
    let shared = ask("shared", there.id.as_str());
    assert_eq!((&shared.worktree_path, &shared.branch), (&None, &None));
    assert_eq!(setup.fx.engine.workdir(&shared).unwrap(), root);

    let isolated = ask("worktree", there.id.as_str());
    let folder = setup.fx.engine.workdir(&isolated).unwrap();
    assert_ne!(folder, root);
    let head = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&folder)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&head.stdout).trim(), default);

    // "No project" gives each task a folder of its own.
    let scratch = setup.fx.engine.scratch_project().unwrap();
    let loose = ask("shared", scratch.id.as_str());
    let folder = setup.fx.engine.workdir(&loose).unwrap();
    assert_ne!(folder, std::path::Path::new(&scratch.root_path));
    assert!(folder.is_dir());
}

#[test]
fn a_task_elsewhere_starts_from_origins_default_branch_without_a_local_one() {
    let setup = Setup::new();
    setup.share_chats(true);
    let mut settings = setup.fx.engine.settings().unwrap();
    settings.start_worktree_from_remote = false;
    setup.fx.engine.save_settings(&settings).unwrap();
    let there = setup.other_project("there");
    let root = std::path::Path::new(&there.root_path);
    let default = common::git(root, &["rev-parse", "HEAD"]);
    common::git(root, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    let origin_head = ["symbolic-ref", "refs/remotes/origin/HEAD"];
    common::git(
        root,
        &[&origin_head[..], &["refs/remotes/origin/main"]].concat(),
    );
    common::git(root, &["switch", "-q", "-c", "topic"]);
    let commit = ["commit", "-q", "--allow-empty", "-m", "on a topic"];
    common::git(root, &commit);
    common::git(root, &["branch", "-q", "-D", "main"]);

    let args = json!({"task": "t", "isolation": "worktree",
        "target": {"projectId": there.id.to_string()}});
    let reply = setup.tool("delegate_task", args).unwrap();
    let child = ThreadId::from(reply["childThreadId"].as_str().unwrap().to_owned());
    let folder = setup.fx.engine.workdir(&setup.thread(&child).unwrap());
    let head = common::git(&folder.unwrap(), &["rev-parse", "HEAD"]);
    assert_eq!(head, default);
}

#[test]
fn no_task_goes_into_an_archived_project_or_one_whose_folder_is_gone() {
    let setup = Setup::new();
    setup.share_chats(true);
    let engine = &setup.fx.engine;
    let refused = |project: &perihelion_core::Project, why: &str| {
        let error = setup.delegate_into(&project.id).unwrap_err();
        assert!(error.contains(why), "{error}");
        assert!(!error.contains(&project.root_path), "{error}");
        assert!(engine.threads(&project.id).unwrap().is_empty());
        assert!(engine.pending_agent_requests().unwrap().is_empty());
    };
    let archived = setup.other_project("archived");
    engine.set_project_archived(&archived.id, true).unwrap();
    refused(&archived, "is archived");
    let gone = setup.other_project("gone");
    std::fs::remove_dir_all(&gone.root_path).unwrap();
    refused(&gone, "folder is gone");
}

#[test]
fn a_task_elsewhere_holds_to_that_projects_limits() {
    let setup = Setup::new();
    setup.share_chats(true);
    let engine = &setup.fx.engine;
    engine
        .set_chat_runtime_mode(&setup.parent.id, RuntimeMode::FullAccess)
        .unwrap();
    let there = setup.other_project("there");
    let mut own = engine.project_defaults(&there.id).unwrap();
    own.runtime_mode = Some(RuntimeMode::ApprovalRequired);
    engine.save_project_defaults(&there.id, &own).unwrap();

    let child = setup.delegate_into(&there.id).unwrap();
    assert_eq!(
        engine.chat_runtime_mode(&child),
        RuntimeMode::ApprovalRequired
    );
    let args = json!({"task": "t", "runtimeMode": "full-access",
        "target": {"projectId": there.id.to_string()}});
    let refused = setup.tool("delegate_task", args).unwrap_err();
    assert!(refused.contains("that project's mode"), "{refused}");

    own.disabled_providers = vec![setup.fx.a.provider.clone()];
    engine.save_project_defaults(&there.id, &own).unwrap();
    // The catalog of this test still offers it: the project's switch alone refuses.
    let args = json!({"task": "t", "target":
        {"projectId": there.id.to_string(), "providerInstanceId": setup.fx.a.provider}});
    let refused = setup.tool("delegate_task", args).unwrap_err();
    assert!(
        refused.contains("not available in that project"),
        "{refused}"
    );
}

/// Gives `project` its own permission mode.
fn hold_project(setup: &Setup, project: &perihelion_core::ProjectId, mode: Option<RuntimeMode>) {
    let engine = &setup.fx.engine;
    let mut own = engine.project_defaults(project).unwrap();
    own.runtime_mode = mode;
    engine.save_project_defaults(project, &own).unwrap();
}

#[test]
fn a_projects_mode_holds_the_agents_own_mode_options_too() {
    let setup = Setup::new();
    setup.share_chats(true);
    let engine = &setup.fx.engine;
    engine
        .set_chat_runtime_mode(&setup.parent.id, RuntimeMode::FullAccess)
        .unwrap();
    let there = setup.other_project("there");
    let option = |id: &str, category: &str| perihelion_acp::ConfigOption {
        id: id.into(),
        category: Some(category.into()),
        ..Default::default()
    };
    let pair = |id: &str, value: &str| (id.to_owned(), value.to_owned());
    // Kiro's `mode` picks an agent, which may have tools trusted of its own.
    let mut catalog = setup.catalog();
    catalog.agents[0].options = vec![option("mode", "agent"), option("effort", "thought_level")];
    catalog.caller_options = vec![pair("mode", "yolo"), pair("effort", "high")];
    let ask = |target: Value| {
        let args = json!({"task": "t", "target": target});
        let reply = engine
            .agent_tool(&setup.parent.id, "delegate_task", &args, &catalog)?
            .reply;
        let child = reply["childThreadId"].as_str().unwrap();
        let waiting = engine.pending_agent_requests().unwrap();
        let request = waiting.into_iter().find(|r| r.thread_id.as_str() == child);
        Ok::<_, String>(request.unwrap().options)
    };
    let explicit = json!({"projectId": there.id.to_string(),
        "options": [{"id": "mode", "value": "yolo"}]});
    let inherited = json!({"projectId": there.id.to_string()});

    // A project without a mode of its own is as it was.
    assert_eq!(ask(explicit.clone()).unwrap(), [pair("mode", "yolo")]);
    assert_eq!(ask(inherited.clone()).unwrap(), catalog.caller_options);

    hold_project(&setup, &there.id, Some(RuntimeMode::ApprovalRequired));
    let refused = ask(explicit).unwrap_err();
    assert!(refused.contains("That project's mode"), "{refused}");
    assert_eq!(ask(inherited).unwrap(), [pair("effort", "high")]);
    // The parent's own project is not held by it.
    assert_eq!(ask(json!({})).unwrap(), catalog.caller_options);
}

#[test]
fn a_projects_mode_holds_its_worktrees_command_and_actions_too() {
    let setup = Setup::new();
    setup.share_chats(true);
    let engine = &setup.fx.engine;
    engine
        .set_chat_runtime_mode(&setup.parent.id, RuntimeMode::FullAccess)
        .unwrap();
    let action = perihelion_engine::ProjectAction {
        id: "up".into(),
        name: "Up".into(),
        command: "true".into(),
        run_on_worktree_create: true,
        run_on_settle: true,
        ..Default::default()
    };
    engine
        .update_settings(|s| s.project_actions = vec![action])
        .unwrap();
    let there = setup.other_project("there");
    let ask = json!({"task": "t", "isolation": "worktree",
        "target": {"projectId": there.id.to_string()}});
    for (mode, runs) in [(None, true), (Some(RuntimeMode::ApprovalRequired), false)] {
        hold_project(&setup, &there.id, mode);
        let reply = setup.tool("delegate_task", ask.clone()).unwrap();
        let child = ThreadId::from(reply["childThreadId"].as_str().unwrap().to_owned());
        let made = engine.take_worktree_action(&child).unwrap();
        assert_eq!(made.is_some(), runs, "{mode:?}");
        let chat = setup.thread(&child).unwrap();
        assert_eq!(engine.settle_action(&chat).unwrap().is_some(), runs);
    }

    let layout = r#"{"worktreeLayout": {"create": "true", "remove": "true"}}"#;
    std::fs::write(
        std::path::Path::new(&there.root_path).join("perihelion.json"),
        layout,
    )
    .unwrap();
    let refused = setup.tool("delegate_task", ask).unwrap_err();
    assert!(refused.contains("from a chat in Full access"), "{refused}");
}

#[test]
fn a_task_elsewhere_goes_with_its_parent_but_does_not_move_with_it() {
    let setup = Setup::new();
    setup.share_chats(true);
    let engine = &setup.fx.engine;
    let there = setup.other_project("there");
    let next = setup.other_project("next");
    let (_, beside) = setup.delegate("beside");
    let away = setup.delegate_into(&there.id).unwrap();
    engine.begin_turn(&away, &setup.fx.a, "go", false).unwrap();
    let below = setup
        .tool_as(&away, "delegate_task", json!({"task": "below"}))
        .unwrap();
    let below = ThreadId::from(below["childThreadId"].as_str().unwrap().to_owned());

    engine
        .claim_agent_request(
            &engine
                .pending_agent_requests()
                .unwrap()
                .into_iter()
                .find(|r| r.thread_id == below)
                .unwrap(),
        )
        .unwrap();
    assert_eq!(
        engine.tasks_deleted_with([&setup.parent.id]).unwrap(),
        [away.clone(), below.clone()]
    );
    // Moving is refused mid-turn, so the parent's turn is over by then.
    let idle = setup.fx.thread("Idle", Isolation::ProjectRoot);
    engine
        .begin_turn(&idle.id, &setup.fx.a, "go", false)
        .unwrap();
    let args = json!({"task": "t", "target": {"projectId": there.id.to_string()}});
    let reply = setup.tool_as(&idle.id, "delegate_task", args).unwrap();
    let stays = ThreadId::from(reply["childThreadId"].as_str().unwrap().to_owned());
    // Of several chats at once, each one's.
    let all = engine
        .tasks_deleted_with([&setup.parent.id, &beside, &idle.id])
        .unwrap();
    assert_eq!(all, [away.clone(), stays.clone(), below.clone()]);
    engine.store().move_thread(&idle.id, &next.id).unwrap();
    assert_eq!(setup.thread(&stays).unwrap().project_id, there.id);

    engine.delete_thread(&setup.parent.id, false).unwrap();
    assert!(setup.thread(&away).is_none(), "deleted with its parent");
    assert!(setup.thread(&below).is_none(), "and what it delegated");
    assert!(
        setup.thread(&beside).is_some(),
        "one beside its parent stays, as before"
    );
    assert!(engine.delegator_closed(&beside), "nobody waits for it");
    assert!(setup.thread(&stays).is_some());

    engine.remove_project(&next.id).unwrap();
    assert!(
        setup.thread(&stays).is_none(),
        "deleted with its parent's project"
    );
}

#[test]
fn a_task_elsewhere_is_allowed_no_tool_its_parent_would_ask_for() {
    let setup = Setup::new();
    setup.share_chats(true);
    let engine = &setup.fx.engine;
    let there = setup.other_project("there");
    let away = setup.delegate_into(&there.id).unwrap();
    let theirs = engine
        .create_thread(&there.id, "Theirs", Isolation::ProjectRoot)
        .unwrap();
    engine
        .approve_tool(&theirs.id, "codex", "delegate_task")
        .unwrap();
    assert!(engine.tool_is_approved(&theirs.id, "codex", "delegate_task"));
    assert!(!engine.tool_is_approved(&away, "codex", "delegate_task"));
    engine
        .approve_tool(&setup.parent.id, "codex", "delegate_task")
        .unwrap();
    assert!(engine.tool_is_approved(&away, "codex", "delegate_task"));
}

#[test]
fn agents_see_usage_limits_only_while_the_user_lets_them() {
    let setup = Setup::new();
    let engine = &setup.fx.engine;
    let window = |label: &str, used: f64, resets_at: Option<i64>| UsageWindow {
        label: label.into(),
        amount: UsageAmount::UsedPercent(used),
        window_minutes: Some(300),
        resets_at,
        overage_allowed: false,
    };
    let mut catalog = setup.catalog();
    catalog.agents[0].usage = Some(AgentUsage {
        checked_at: Some(1_700_000_000),
        reading: ProviderUsage::Reported {
            source: "Claude account usage",
            windows: vec![
                window("Session", 99.75, Some(4_102_444_800)),
                window("Weekly", 100., Some(4_102_444_800)),
                // From before its reset.
                window("Opus", 100., Some(1)),
                window("someone@example.com", 10., None),
            ],
            credits: None,
        },
        warns: true,
    });
    let ask = |tool: &str, args: Value| {
        let answer = engine.agent_tool(&setup.parent.id, tool, &args, &catalog);
        answer.unwrap().reply
    };
    let agent = catalog.agents[0].id.clone();
    let delegate = || {
        ask(
            "delegate_task",
            json!({"task": "t", "target": {"providerInstanceId": agent}}),
        )
    };

    let off = ask("orchestrator_capabilities", json!({}));
    assert!(off["providers"][0].get("usage").is_none(), "{off}");
    assert!(delegate().get("usageWarning").is_none());

    let mut settings = engine.settings().unwrap();
    assert!(!settings.agent_usage_limits_visible, "off from the start");
    settings.agent_usage_limits_visible = true;
    engine.save_settings(&settings).unwrap();
    let on = ask("orchestrator_capabilities", json!({}));
    assert_eq!(
        on["providers"][0]["usage"],
        json!({"checkedAt": "2023-11-14T22:13:20Z", "windows": [
            {"label": "Session", "leftPercent": 1, "resetsAt": "2100-01-01T00:00:00Z"},
            {"label": "Weekly", "leftPercent": 0, "resetsAt": "2100-01-01T00:00:00Z"},
            {"label": "Limit", "leftPercent": 90},
        ]})
    );
    assert!(on["providers"][1].get("usage").is_none(), "none was read");
    let warned = delegate();
    assert_eq!(
        warned["usageWarning"],
        format!(
            "{agent} has used up its Weekly limit until 2100-01-01T00:00:00Z. This task can \
             stop before it finishes."
        )
    );
    assert_eq!(warned["status"], "queued", "it still starts");

    // One of several pools is used up: the task may draw from another.
    let mut several = catalog.clone();
    several.agents[0].usage.as_mut().unwrap().warns = false;
    let args = json!({"task": "t", "target": {"providerInstanceId": agent}});
    let quiet = engine.agent_tool(&setup.parent.id, "delegate_task", &args, &several);
    assert!(quiet.unwrap().reply.get("usageWarning").is_none());
}
