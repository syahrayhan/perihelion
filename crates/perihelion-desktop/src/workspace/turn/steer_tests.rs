//! Steer into the running turn, and what happens when the turn moves on first.

use super::prompt_tests::{AGENT, Fake};
use super::queue_tests::end_turn;
use super::*;
use gpui_kit::TestAppContext;
use perihelion_acp::SteerOutcome;
use perihelion_engine::{
    RunState, ScheduledTask, Steer, TaskDelivery, TaskDestination, TaskRun, delivery_of,
    joined_turn, local_now,
};

/// The fake agent, taking steers. `<log>.steer` holds its answer; without one
/// it gives none.
pub(super) fn takes_steers() -> String {
    AGENT.replace(
        r#""agentCapabilities":{"loadSession":true}}' ;;"#,
        r#""agentCapabilities":{"loadSession":true},"_meta":{"steering":{"supported":true}}}' ;;
*'"method":"_session/steering"'*) steer=$(cat "$0.steer" 2>/dev/null)
  [ "$steer" = die ] && exit 1
  [ -n "$steer" ] && reply "\"result\":{\"outcome\":\"$steer\"}" ;;"#,
    )
}

fn steerable(cx: &mut TestAppContext) -> Fake {
    Fake::with_agent(cx, &takes_steers())
}

/// Starts a turn that does not end by itself, with the fake agent picked.
fn working(fake: &Fake, cx: &mut TestAppContext) {
    fake.how("hang");
    fake.send(cx, TurnMessage::Typed("first".into()));
    fake.wait(cx, |_| fake.prompts().len() == 1);
    fake.act(cx, |ws, _, _| {
        let mine = |a: &AgentChoice| a.provider == fake.choice.provider;
        ws.agent_ix = ws.agents.iter().position(mine).unwrap();
        ws.interaction_mode = InteractionMode::Plan;
    });
}

fn answer(fake: &Fake, outcome: &str) {
    std::fs::write(fake.file_path("steer"), outcome).unwrap();
}

/// The agent's late answer to the steer of the follow-up `token`.
fn answered(
    ws: &mut Workspace,
    fake: &Fake,
    token: u64,
    outcome: SteerOutcome,
    cx: &mut Context<Workspace>,
) {
    let event = AgentEvent::Steered {
        session_id: "s1".into(),
        token,
        outcome,
    };
    ws.on_agent_event(&fake.key, 0, event, cx);
}

fn queued(ws: &Workspace, fake: &Fake) -> Vec<String> {
    let items = ws.queue.for_thread(&fake.thread);
    items.map(|item| item.draft.text.clone()).collect()
}

fn id_of(ws: &Workspace, fake: &Fake, text: &str) -> u64 {
    let mut items = ws.queue.for_thread(&fake.thread);
    items.find(|item| item.draft.text == text).unwrap().id
}

fn said(ws: &Workspace, fake: &Fake) -> Vec<Item> {
    let items = ws.engine.store().list_items(&fake.thread).unwrap();
    let users = items
        .into_iter()
        .filter(|i| i.kind == ItemKind::UserMessage);
    users.collect()
}

#[gpui_kit::test]
fn steer_joins_the_running_turn(cx: &mut TestAppContext) {
    let fake = steerable(cx);
    working(&fake, cx);
    answer(&fake, "injected");
    fake.act(cx, |ws, w, cx| {
        assert!(ws.joins_turn());
        ws.composer
            .update(cx, |state, cx| state.set_value("more", w, cx));
        ws.steer(w, cx);
    });
    fake.wait(cx, |ws| said(ws, &fake).len() == 2);
    let sent = fake.requests("_session/steering");
    assert!(
        sent[0].contains("more") && sent[0].contains("promptRequired"),
        "{sent:?}"
    );
    assert!(fake.requests("session/cancel").is_empty());
    let mut first = None;
    fake.act(cx, |ws, _, cx| {
        let users = said(ws, &fake);
        assert!(joined_turn(&users[1]) && !joined_turn(&users[0]));
        assert_eq!(users[0].run_id, users[1].run_id);
        assert_eq!(delivery_of(&users[1]).0, Some(Steer::Composer));
        let open = ws.open.as_ref().unwrap();
        assert!(open.running.is_some());
        assert!(open.items.iter().any(|item| item.id == users[1].id));
        assert!(!ws.queue.has(&fake.thread));
        end_turn(ws, &fake.key, cx);
        first = Some((users[0].id.clone(), users[1].id.clone()));
    });
    assert_eq!(fake.prompts().len(), 1);
    // The turn is rewound from the message that started it, with both.
    let (started, joined) = first.unwrap();
    fake.act(cx, |ws, _, _| {
        assert!(
            ws.engine
                .rewind_thread(&fake.thread, &joined, false)
                .is_err()
        );
        ws.engine
            .rewind_thread(&fake.thread, &started, false)
            .unwrap();
        let kept = ws.engine.thread_view(&fake.thread).unwrap().items;
        assert!(kept.iter().all(|item| item.id != joined), "{kept:?}");
    });
}

#[gpui_kit::test]
fn a_second_press_sends_once(cx: &mut TestAppContext) {
    let fake = steerable(cx);
    working(&fake, cx);
    fake.act(cx, |ws, w, cx| {
        ws.queue.push(fake.thread.clone(), "second".into());
        let id = id_of(ws, &fake, "second");
        ws.steer_queued(id, w, cx);
        ws.steer_queued(id, w, cx);
        // Held in the store until the answer: a restart neither loses it nor
        // sends it again.
        let kept = ws.engine.store().queued_messages(&fake.thread).unwrap();
        assert!(kept.len() == 1 && kept[0].maybe_sent, "{kept:?}");
    });
    fake.wait(cx, |_| !fake.requests("_session/steering").is_empty());
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert_eq!(fake.requests("_session/steering").len(), 1);
}

#[gpui_kit::test]
fn a_turn_that_ends_first_takes_the_message_as_the_next_one(cx: &mut TestAppContext) {
    let fake = steerable(cx);
    working(&fake, cx);
    let mut token = 0;
    fake.act(cx, |ws, w, cx| {
        ws.queue.push(fake.thread.clone(), "third".into());
        ws.queue.push(fake.thread.clone(), "second".into());
        token = id_of(ws, &fake, "second");
        ws.steer_queued(token, w, cx);
        end_turn(ws, &fake.key, cx);
    });
    // Held until the steer is answered, so that nothing overtakes it.
    assert_eq!(fake.prompts().len(), 1);
    fake.how("confirm");
    fake.act(cx, |ws, _, cx| {
        answered(ws, &fake, token, SteerOutcome::PromptRequired, cx);
    });
    fake.wait(cx, |ws| fake.prompts().len() == 3 && fake.idle(ws));
    assert!(fake.prompts()[1].contains("second"));
    assert!(fake.prompts()[2].contains("third"));
}

#[gpui_kit::test]
fn an_answer_after_the_turn_ended_is_recorded_in_it(cx: &mut TestAppContext) {
    let fake = steerable(cx);
    working(&fake, cx);
    fake.act(cx, |ws, w, cx| {
        ws.queue.push(fake.thread.clone(), "second".into());
        let token = id_of(ws, &fake, "second");
        ws.steer_queued(token, w, cx);
        end_turn(ws, &fake.key, cx);
        answered(ws, &fake, token, SteerOutcome::Injected, cx);
        let users = said(ws, &fake);
        assert_eq!(users.len(), 2);
        assert_eq!(users[0].run_id, users[1].run_id);
        assert!(!ws.queue.has(&fake.thread));
    });
    assert_eq!(fake.prompts().len(), 1);
}

#[gpui_kit::test]
fn stop_keeps_a_steer_that_did_not_get_in(cx: &mut TestAppContext) {
    let fake = steerable(cx);
    working(&fake, cx);
    fake.act(cx, |ws, w, cx| {
        ws.queue.push(fake.thread.clone(), "second".into());
        let token = id_of(ws, &fake, "second");
        ws.steer_queued(token, w, cx);
        ws.stop(cx);
        answered(ws, &fake, token, SteerOutcome::PromptRequired, cx);
        end_turn(ws, &fake.key, cx);
    });
    fake.act(cx, |ws, _, _| {
        assert_eq!(queued(ws, &fake), ["second"]);
        assert!(ws.queue.is_paused(&fake.thread));
    });
    assert_eq!(fake.prompts().len(), 1);
}

#[gpui_kit::test]
fn a_refused_steer_waits_at_the_front(cx: &mut TestAppContext) {
    let fake = steerable(cx);
    working(&fake, cx);
    answer(&fake, "failed");
    fake.act(cx, |ws, w, cx| {
        ws.queue.push(fake.thread.clone(), "later".into());
        ws.composer
            .update(cx, |state, cx| state.set_value("urgent", w, cx));
        ws.steer(w, cx);
    });
    fake.wait(cx, |ws| queued(ws, &fake) == ["urgent", "later"]);
    fake.act(cx, |ws, _, _| {
        assert!(ws.notice.as_deref().unwrap().contains("Couldn't steer"));
        assert_eq!(said(ws, &fake).len(), 1);
    });
    assert!(fake.requests("session/cancel").is_empty());
}

#[gpui_kit::test]
fn a_command_and_a_fresh_session_wait_for_the_turn(cx: &mut TestAppContext) {
    let fake = steerable(cx);
    working(&fake, cx);
    fake.act(cx, |ws, w, cx| {
        ws.queue.push(fake.thread.clone(), "plain".into());
        ws.queue.push(fake.thread.clone(), "/compact".into());
        ws.steer_queued(id_of(ws, &fake, "/compact"), w, cx);
        let fresh = ws.queue.push(fake.thread.clone(), "anew".into());
        ws.queue.mark_fresh(fresh);
        ws.steer_queued(fresh, w, cx);
        assert_eq!(queued(ws, &fake), ["anew", "/compact", "plain"]);
    });
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(fake.requests("_session/steering").is_empty());
    assert!(fake.requests("session/cancel").is_empty());
}

#[gpui_kit::test]
fn a_steer_does_not_cancel_an_open_request(cx: &mut TestAppContext) {
    // An agent without steering would be stopped, which answers the request.
    let fake = Fake::new(cx);
    working(&fake, cx);
    fake.wait(cx, |ws| ws.live[&fake.key].native.is_some());
    fake.act(cx, |ws, w, cx| {
        let asks = AgentEvent::PermissionRequest {
            request_id: "99".into(),
            session_id: "s1".into(),
            tool_call_id: "t1".into(),
            title: "Run a command".into(),
            options: vec![perihelion_acp::PermissionOption {
                id: "no".into(),
                label: "Reject".into(),
                kind: PermissionKind::RejectOnce,
            }],
        };
        let generation = ws.live[&fake.key].generation;
        ws.on_agent_event(&fake.key, generation, asks, cx);
        assert!(ws.live[&fake.key].permission().is_some());
        let id = ws.queue.push(fake.thread.clone(), "second".into());
        ws.steer_queued(id, w, cx);
    });
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(fake.requests("session/cancel").is_empty());
}

#[gpui_kit::test]
fn a_steer_without_an_answer_gives_the_message_back_paused(cx: &mut TestAppContext) {
    let fake = steerable(cx);
    working(&fake, cx);
    let mut token = 0;
    fake.act(cx, |ws, w, cx| {
        ws.queue.push(fake.thread.clone(), "third".into());
        ws.queue.push(fake.thread.clone(), "second".into());
        token = id_of(ws, &fake, "second");
        ws.steer_queued(token, w, cx);
        end_turn(ws, &fake.key, cx);
    });
    fake.how("confirm");
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(6));
    cx.run_until_parked();
    fake.act(cx, |ws, w, cx| {
        assert_eq!(queued(ws, &fake), ["second", "third"]);
        assert!(ws.queue.is_paused(&fake.thread));
        assert!(ws.notice.as_deref().unwrap().contains("may already have"));
        // Too late to count.
        answered(ws, &fake, token, SteerOutcome::Injected, cx);
        assert_eq!(said(ws, &fake).len(), 1);
        // Nothing that resumes the queue sends it by itself.
        ws.queue.resume(&fake.thread);
        ws.dispatch_queued(w, cx);
        assert_eq!(queued(ws, &fake), ["second", "third"]);
        assert!(ws.queue.is_paused(&fake.thread));
    });
    assert_eq!(fake.prompts().len(), 1);
    // The user's word does.
    fake.act(cx, |ws, w, cx| ws.resume_queue(w, cx));
    fake.wait(cx, |_| fake.prompts().len() >= 2);
    assert!(fake.prompts()[1].contains("second"));
}

#[gpui_kit::test]
fn an_agent_that_dies_with_a_steer_open_is_not_sent_it_again(cx: &mut TestAppContext) {
    let fake = steerable(cx);
    working(&fake, cx);
    answer(&fake, "die");
    fake.act(cx, |ws, w, cx| {
        ws.queue.push(fake.thread.clone(), "second".into());
        let id = id_of(ws, &fake, "second");
        ws.steer_queued(id, w, cx);
    });
    fake.wait(cx, |ws| fake.idle(ws) && ws.queue.has(&fake.thread));
    std::thread::sleep(std::time::Duration::from_millis(200));
    cx.run_until_parked();
    assert_eq!(fake.prompts().len(), 1);
    fake.workspace.read_with(cx, |ws, _| {
        let held = ws.queue.for_thread(&fake.thread).next().unwrap();
        assert!(held.maybe_sent && ws.queue.is_paused(&fake.thread));
    });
}

#[gpui_kit::test]
fn rewinding_a_steered_turn_gives_back_every_message(cx: &mut TestAppContext) {
    let fake = steerable(cx);
    working(&fake, cx);
    answer(&fake, "injected");
    fake.act(cx, |ws, w, cx| {
        ws.composer
            .update(cx, |state, cx| state.set_value("more", w, cx));
        ws.steer(w, cx);
    });
    fake.wait(cx, |ws| said(ws, &fake).len() == 2);
    fake.act(cx, |ws, w, cx| {
        end_turn(ws, &fake.key, cx);
        let started = said(ws, &fake)[0].id.clone();
        ws.rewind_to(&started, false, w, cx);
        let text = ws.composer.read(cx).value();
        assert!(text.contains("first") && text.ends_with("more"), "{text:?}");
    });
}

#[gpui_kit::test]
fn a_steer_dismisses_the_secret_the_turn_asks_for(cx: &mut TestAppContext) {
    let fake = steerable(cx);
    working(&fake, cx);
    answer(&fake, "injected");
    let mut launch = perihelion_engine::McpLaunch::default();
    fake.act(cx, |ws, w, cx| {
        ws.engine
            .set_builtin_mcp(Some(perihelion_acp::McpServerSpec {
                name: perihelion_engine::MCP_SERVER_NAME.to_owned(),
                command: "perihelion".to_owned(),
                ..Default::default()
            }));
        ws.engine.offer_html_render(&mut launch.servers);
        ws.engine.offer_secret_requests(&mut launch, &fake.thread);
        // The window opened before the tools were set up.
        ws.start_agent_browser(w, cx);
    });
    let env = launch.servers[0].env.iter().cloned().collect();
    let asked =
        crate::workspace::secret_cards::tests::over_the_bridge(&env, &fake.thread, "secretRef");
    fake.wait(cx, |ws| ws.open_secret_cards() == 1);
    fake.act(cx, |ws, w, cx| {
        ws.composer
            .update(cx, |state, cx| state.set_value("stop that", w, cx));
        ws.steer(w, cx);
        assert_eq!(ws.open_secret_cards(), 0);
    });
    fake.wait(cx, |_| asked.is_finished());
}

/// A "Steer or start" task on the working chat, claimed and sent by hand.
fn run_task(fake: &Fake, cx: &mut TestAppContext) -> String {
    let mut id = String::new();
    fake.act(cx, |ws, w, cx| {
        let thread = ws.engine.store().get_thread(&fake.thread).unwrap().unwrap();
        let task = ScheduledTask {
            name: "Check".into(),
            prompt: "check the build".into(),
            project_id: Some(thread.project_id),
            destination: TaskDestination::Continue,
            thread_id: Some(fake.thread.clone()),
            delivery: TaskDelivery::Steer,
            runtime_mode: RuntimeMode::FullAccess,
            ..ScheduledTask::default()
        };
        id = ws
            .engine
            .save_scheduled_task(task, &local_now())
            .unwrap()
            .id;
        let due = ws.engine.run_scheduled_task_now(&id, &local_now());
        ws.send_task_run(due.unwrap().expect("claimed during the turn"), w, cx);
    });
    id
}

fn run_of(ws: &Workspace, task: &str) -> TaskRun {
    ws.engine.scheduled_task(task).unwrap().unwrap().runs[0].clone()
}

#[gpui_kit::test]
fn a_scheduled_run_joins_the_running_turn(cx: &mut TestAppContext) {
    let fake = steerable(cx);
    working(&fake, cx);
    answer(&fake, "injected");
    let task = run_task(&fake, cx);
    fake.wait(cx, |ws| said(ws, &fake).len() == 2);
    assert!(fake.requests("_session/steering")[0].contains("check the build"));
    assert!(fake.requests("session/cancel").is_empty());
    fake.act(cx, |ws, _, cx| {
        let run = run_of(ws, &task);
        assert!(run.joined && run.state == RunState::Running, "{run:?}");
        assert_eq!(run.turn, Some(1));
        assert!(joined_turn(&said(ws, &fake)[1]));
        assert!(!ws.queue.has(&fake.thread));
        end_turn(ws, &fake.key, cx);
    });
    fake.wait(cx, |ws| run_of(ws, &task).state == RunState::Succeeded);
    assert_eq!(fake.prompts().len(), 1);
}

#[gpui_kit::test]
fn a_refused_scheduled_run_gets_a_turn_of_its_own(cx: &mut TestAppContext) {
    let fake = steerable(cx);
    working(&fake, cx);
    answer(&fake, "failed");
    let task = run_task(&fake, cx);
    fake.wait(cx, |ws| run_of(ws, &task).state == RunState::Queued);
    fake.act(cx, |ws, w, cx| {
        assert!(!ws.queue.has(&fake.thread));
        // The next tick claims it again: it is not steered a second time.
        let due = ws.engine.tick_scheduled_tasks(&local_now()).unwrap();
        for dispatch in due {
            ws.send_task_run(dispatch, w, cx);
        }
        assert_eq!(run_of(ws, &task).state, RunState::Queued);
    });
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert_eq!(fake.requests("_session/steering").len(), 1);
    fake.act(cx, |ws, _, _| assert_eq!(said(ws, &fake).len(), 1));
}

#[gpui_kit::test]
fn a_scheduled_run_waits_while_the_queue_is_paused(cx: &mut TestAppContext) {
    let fake = steerable(cx);
    working(&fake, cx);
    fake.wait(cx, |ws| ws.live[&fake.key].native.is_some());
    fake.act(cx, |ws, _, _| ws.queue.pause(fake.thread.clone()));
    let task = run_task(&fake, cx);
    cx.run_until_parked();
    fake.act(cx, |ws, _, _| {
        assert_eq!(run_of(ws, &task).state, RunState::Queued);
    });
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(fake.requests("_session/steering").is_empty());
}

/// The chat left Full access while the files of the follow-up were read, and
/// Kiro has not said yet that Autopilot is off.
#[gpui_kit::test]
fn a_steer_stays_back_while_kiro_may_act_unasked(cx: &mut TestAppContext) {
    let fake = steerable(cx);
    working(&fake, cx);
    let file = fake.folder.path().join("notes.txt");
    std::fs::write(&file, "notes").unwrap();
    fake.act(cx, |ws, w, cx| {
        let draft = ComposerDraft {
            text: "more".into(),
            files: vec![file.display().to_string()],
            ..ComposerDraft::default()
        };
        let id = ws.queue.push_draft(fake.thread.clone(), draft);
        ws.steer_queued(id, w, cx);
        assert!(ws.queue.is_steering(&fake.thread));
        // The saved mode alone: the switch's own request is not at stake here.
        ws.engine
            .set_chat_runtime_mode(&fake.thread, RuntimeMode::ApprovalRequired)
            .unwrap();
        ws.live.get_mut(&fake.key).unwrap().provider = "kiro".into();
    });
    fake.wait(cx, |ws| !ws.queue.is_steering(&fake.thread));
    fake.act(cx, |ws, _, _| assert_eq!(queued(ws, &fake), ["more"]));
    assert!(fake.requests("_session/steering").is_empty());
}
