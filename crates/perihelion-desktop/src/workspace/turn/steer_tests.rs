//! Steer into the running turn, and what happens when the turn moves on first.

use super::prompt_tests::{AGENT, Fake};
use super::queue_tests::end_turn;
use super::*;
use crate::workspace::drafts::ComposerDraft;
use gpui_kit::{TestAppContext, test::TestWindowExt as _};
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

/// [`working`] with an agent that runs a skill only as a turn of its own.
fn working_with_skill(fake: &Fake, cx: &mut TestAppContext) {
    working(fake, cx);
    fake.act(cx, |ws, _, _| {
        ws.live.get_mut(&fake.key).unwrap().provider = "codex".into();
        let names = vec!["deploy".to_owned()];
        ws.queue.skills.names.insert(fake.thread.clone(), names);
    });
}

#[gpui_kit::test]
fn a_queued_skill_stops_the_turn_only_on_the_users_word(cx: &mut TestAppContext) {
    let fake = steerable(cx);
    working_with_skill(&fake, cx);
    answer(&fake, "injected");
    fake.act(cx, |ws, w, cx| {
        ws.queue
            .push(fake.thread.clone(), "ship it with $deploy".into());
        ws.queue.push(fake.thread.clone(), "later".into());
        let skill = id_of(ws, &fake, "ship it with $deploy");
        ws.steer_queued(skill, w, cx);
        assert!(ws.skill_question(&fake.thread, cx).is_some());
        assert_eq!(queued(ws, &fake), ["ship it with $deploy", "later"]);
        assert!(!ws.queue.is_steering(&fake.thread));
    });
    assert!(fake.requests("_session/steering").is_empty());
    assert!(fake.requests("session/cancel").is_empty());
    fake.how("slow");
    // The card is a button like any other: the press is what stops the turn.
    cx.update_window(fake.frame, |_, w, app| w.click("queued-skill-stop", app))
        .unwrap();
    // Once the agent has read the cancellation, the next turns end by themselves.
    fake.wait(cx, |_| fake.requests("session/cancel").len() == 1);
    std::thread::sleep(std::time::Duration::from_millis(300));
    // "confirm" also lets the next turns enter plan mode.
    fake.how("confirm");
    fake.wait(cx, |ws| said(ws, &fake).len() == 3);
    fake.act(cx, |ws, _, _| {
        let words: Vec<String> = said(ws, &fake).into_iter().map(|i| i.text).collect();
        // The skill went first, and what waited behind it still followed.
        assert!(words[1].ends_with("ship it with $deploy"), "{words:?}");
        assert!(words[2].ends_with("later"), "{words:?}");
    });
}

#[gpui_kit::test]
fn a_skill_waits_behind_what_was_queued_before_it(cx: &mut TestAppContext) {
    let fake = steerable(cx);
    working_with_skill(&fake, cx);
    fake.act(cx, |ws, w, cx| {
        ws.queue.push(fake.thread.clone(), "first in line".into());
        ws.queue.push(fake.thread.clone(), "$deploy".into());
        let skill = id_of(ws, &fake, "$deploy");
        // The first press puts it first in line, the second asks.
        ws.steer_queued(skill, w, cx);
        assert!(ws.skill_question(&fake.thread, cx).is_none());
        assert_eq!(queued(ws, &fake), ["$deploy", "first in line"]);
        let notice = ws.notice.clone().unwrap();
        assert!(notice.contains("when the turn ends"), "{notice}");
        ws.steer_queued(skill, w, cx);
        assert!(ws.skill_question(&fake.thread, cx).is_some());
        // The composer's Steer runs it next, without stopping anything.
        ws.composer
            .update(cx, |state, cx| state.set_value("$deploy now", w, cx));
        ws.steer(w, cx);
        assert_eq!(queued(ws, &fake)[0], "$deploy now");
        assert!(ws.skill_question(&fake.thread, cx).is_none());
    });
    assert!(fake.requests("_session/steering").is_empty());
    assert!(fake.requests("session/cancel").is_empty());
}

#[gpui_kit::test]
fn a_skill_added_while_the_turn_runs_does_not_join_it(cx: &mut TestAppContext) {
    let fake = steerable(cx);
    working(&fake, cx);
    fake.act(cx, |ws, w, cx| {
        // Codex's skills, with the fake agent still behind the session.
        let ix = ws.agent_ix;
        ws.agents[ix].provider = "codex".into();
        let key = live_key(&fake.thread, &ws.agents[ix]);
        let mut live = ws.live.remove(&fake.key).unwrap();
        live.provider = "codex".into();
        ws.live.insert(key.clone(), live);
        let open = ws.open.as_mut().unwrap();
        open.running = Some(key);
        let skill = open.workdir.join(".agents/skills/fresh");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: fresh\ndescription: New\n---\nDo it.",
        )
        .unwrap();
        // What typing `$` does.
        ws.composer
            .update(cx, |state, cx| state.set_value("now $fresh", w, cx));
        ws.load_skills(None, cx);
    });
    fake.wait(cx, |ws| !ws.skills_loading(None));
    fake.act(cx, |ws, w, cx| {
        ws.steer(w, cx);
        assert_eq!(queued(ws, &fake), ["now $fresh"]);
        assert!(!ws.queue.is_steering(&fake.thread));
    });
    assert!(fake.requests("_session/steering").is_empty());
}

#[gpui_kit::test]
fn a_skill_question_lapses_with_its_turn(cx: &mut TestAppContext) {
    let fake = steerable(cx);
    working_with_skill(&fake, cx);
    fake.act(cx, |ws, w, cx| {
        ws.queue.push(fake.thread.clone(), "$deploy".into());
        let skill = id_of(ws, &fake, "$deploy");
        ws.steer_queued(skill, w, cx);
        assert!(ws.skill_question(&fake.thread, cx).is_some());
        ws.live.get_mut(&fake.key).unwrap().stop_requested = true;
        assert!(ws.skill_question(&fake.thread, cx).is_none());
    });
}

#[gpui_kit::test]
fn an_agent_sends_a_queued_skill_only_with_the_turn_it_saw(cx: &mut TestAppContext) {
    let fake = steerable(cx);
    working_with_skill(&fake, cx);
    fake.act(cx, |ws, w, cx| {
        ws.queue.push(fake.thread.clone(), "$deploy".into());
        let id = format!("user-{}", id_of(ws, &fake, "$deploy"));
        let mut ask = |ws: &mut Workspace, args: serde_json::Value| {
            ws.agent_queue(&fake.thread, &fake.thread, &args, w, cx)
        };
        let listed = ask(ws, serde_json::json!({"action": "list"})).unwrap();
        let mut send = serde_json::json!({"action": "promote_to_steer", "queuedRunId": id});
        let refused = ask(ws, send.clone()).unwrap_err();
        assert!(refused.contains("Skills can't join"), "{refused}");
        send["targetRunId"] = listed["targetRunId"].clone();
        send["restartForSkillAttemptId"] = serde_json::json!("another");
        let stale = ask(ws, send.clone()).unwrap_err();
        assert!(stale.contains("changed"), "{stale}");
        assert!(!ws.live[&fake.key].stop_requested);
        send["restartForSkillAttemptId"] = listed["restartForSkillAttemptId"].clone();
        ask(ws, send).unwrap();
        assert!(ws.live[&fake.key].stop_requested);
    });
}

#[gpui_kit::test]
fn a_turn_that_news_started_is_marked_as_an_update(cx: &mut TestAppContext) {
    let fake = steerable(cx);
    fake.send(
        cx,
        TurnMessage::Request {
            text: "a task finished".into(),
            asked: "a task finished".into(),
            fresh: false,
            by_app: true,
            news: true,
        },
    );
    fake.wait(cx, |ws| !said(ws, &fake).is_empty());
    fake.act(cx, |ws, _, _| {
        assert!(perihelion_engine::is_update(&said(ws, &fake)[0]));
    });
}

/// As in T3 Code: another agent's message never joins the turn. An agent that
/// T3 can restart is stopped for it; the others go on, and it follows.
#[gpui_kit::test]
fn a_steer_after_another_agent_was_picked_never_joins_the_turn(cx: &mut TestAppContext) {
    for (provider, stops) in [
        ("claude-code", false),
        ("muse", false),
        ("pi", false),
        ("registry-x", false),
        ("other", true),
    ] {
        let fake = steerable(cx);
        working(&fake, cx);
        answer(&fake, "injected");
        let (other, _) = super::send_tests::add_other(&fake, cx);
        fake.act(cx, |ws, w, cx| {
            ws.reload_agents();
            ws.live.get_mut(&fake.key).unwrap().provider = provider.to_owned();
            let theirs = ws.agents.iter().position(|a| a.provider == other).unwrap();
            ws.select_agent(theirs, cx);
            assert!(!ws.joins_turn());
            assert_eq!(ws.steer_waits(), !stops);
            ws.composer
                .update(cx, |state, cx| state.set_value("theirs", w, cx));
            ws.steer(w, cx);
            assert_eq!(queued(ws, &fake), ["theirs"]);
            assert_eq!(ws.live[&fake.key].stop_requested, stops, "{provider}");
        });
        cx.run_until_parked();
        assert!(fake.requests("_session/steering").is_empty(), "{provider}");
    }
}

/// The same agent takes it: its new model counts from the next turn.
#[gpui_kit::test]
fn a_steer_after_another_model_was_picked_joins_the_turn(cx: &mut TestAppContext) {
    let fake = steerable(cx);
    working(&fake, cx);
    answer(&fake, "injected");
    fake.act(cx, |ws, w, cx| {
        ws.select_model("another".into(), cx);
        ws.composer
            .update(cx, |state, cx| state.set_value("also", w, cx));
        ws.steer(w, cx);
        assert!(!ws.live[&fake.key].stop_requested);
    });
    fake.wait(cx, |_| fake.requests("_session/steering").len() == 1);
}

/// An unattended run joins only a turn that has the chat's model and options.
#[gpui_kit::test]
fn a_scheduled_run_waits_when_another_model_or_option_was_picked(cx: &mut TestAppContext) {
    for effort in [false, true] {
        let fake = steerable(cx);
        working(&fake, cx);
        answer(&fake, "injected");
        fake.act(cx, |ws, _, cx| {
            if effort {
                ws.select_option("effort".into(), "low".into(), cx);
            } else {
                ws.select_model("another".into(), cx);
            }
        });
        let task = run_task(&fake, cx);
        std::thread::sleep(std::time::Duration::from_millis(200));
        cx.run_until_parked();
        assert!(fake.requests("_session/steering").is_empty(), "{effort}");
        fake.act(cx, |ws, _, _| {
            assert_eq!(run_of(ws, &task).state, RunState::Queued);
        });
    }
}

/// A chat a task or an agent made has no pick of its own until somebody picks.
#[gpui_kit::test]
fn a_scheduled_run_joins_a_turn_off_screen_in_a_chat_without_a_pick(cx: &mut TestAppContext) {
    let fake = steerable(cx);
    working(&fake, cx);
    answer(&fake, "injected");
    fake.act(cx, |ws, _, _| {
        ws.open = None;
        ws.thread_models.remove(&fake.thread);
        let key = crate::workspace::turn::chat_pick_key(&fake.thread);
        ws.engine.store().set_setting(&key, "").unwrap();
        assert!(ws.saved_chat_pick(&fake.thread).is_none());
    });
    let task = run_task(&fake, cx);
    fake.wait(cx, |ws| {
        run_of(ws, &task).joined && fake.requests("_session/steering").len() == 1
    });
}

/// The button of a waiting follow-up goes by the follow-up's own agent.
#[gpui_kit::test]
fn a_queued_rows_button_says_what_its_own_pick_does(cx: &mut TestAppContext) {
    let fake = steerable(cx);
    working(&fake, cx);
    let (other, _) = super::send_tests::add_other(&fake, cx);
    let mut ids = (0, 0);
    fake.act(cx, |ws, _, cx| {
        ws.reload_agents();
        let of = |ws: &Workspace, id: &str| ws.agents.iter().position(|a| a.provider == id);
        ws.agent_ix = of(ws, &fake.choice.provider).unwrap();
        let mine = ws.queue_typed(
            fake.thread.clone(),
            ComposerDraft {
                text: "mine".into(),
                ..Default::default()
            },
        );
        ws.select_agent(of(ws, &other).unwrap(), cx);
        let theirs = ws.queue_typed(
            fake.thread.clone(),
            ComposerDraft {
                text: "theirs".into(),
                ..Default::default()
            },
        );
        ids = (mine, theirs);
    });
    let label = |cx: &mut TestAppContext, id: u64| {
        cx.update_window(fake.frame, |_, window, app| {
            window.render_frame(app);
            window
                .find(("queued-steer", id as usize))
                .label()
                .map(str::to_owned)
        })
        .unwrap()
    };
    // The composer holds the other agent, then the fake one: neither counts.
    assert_eq!(
        label(cx, ids.0).as_deref(),
        Some("Send into the running turn")
    );
    fake.act(cx, |ws, _, cx| {
        let mine = |a: &AgentChoice| a.provider == fake.choice.provider;
        ws.select_agent(ws.agents.iter().position(mine).unwrap(), cx);
    });
    assert_eq!(
        label(cx, ids.1).as_deref(),
        Some("Stop the agent and send this now")
    );
}
