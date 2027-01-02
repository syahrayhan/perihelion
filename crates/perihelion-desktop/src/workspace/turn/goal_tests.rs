//! `/goal` passed on to the agent, and goals over a restart.

use super::prompt_tests::Fake;
use super::*;
use crate::workspace::checks::Goal;
use gpui_kit::TestAppContext;
use perihelion_engine::GOAL_PREFIX;

fn announce_goals(fake: &Fake, cx: &mut TestAppContext) {
    fake.act(cx, |ws, _, _| {
        let mine = |a: &AgentChoice| a.provider == fake.choice.provider;
        ws.agent_ix = ws.agents.iter().position(mine).unwrap();
        let goal = perihelion_acp::AgentCommand {
            name: "goal".into(),
            description: String::new(),
        };
        ws.remember_commands(&fake.thread, &fake.key, &[goal]);
    });
}

#[gpui_kit::test]
fn a_goal_goes_to_the_agent_that_announces_it(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    announce_goals(&fake, cx);
    fake.act(cx, |ws, w, cx| ws.start_goal("ship it", w, cx));
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
    // The words as typed: no check script is asked for.
    assert!(fake.prompts()[0].contains("\"/goal ship it\""));
    fake.act(cx, |ws, w, cx| {
        let goal = &ws.goals[&fake.thread];
        assert_eq!(goal.agent.as_deref(), Some(fake.choice.provider.as_str()));
        // Claude Code and its like have no pause.
        ws.start_goal("pause", w, cx);
        assert!(!ws.goals[&fake.thread].paused);
        ws.start_goal("clear", w, cx);
        assert!(!ws.goals.contains_key(&fake.thread));
    });
    fake.wait(cx, |ws| fake.prompts().len() == 2 && fake.idle(ws));
    assert!(fake.prompts()[1].contains("\"/goal clear\""));
}

#[gpui_kit::test]
fn a_new_goal_interrupts_the_turn_unless_follow_ups_queue(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    announce_goals(&fake, cx);
    fake.how("hang");
    fake.send(cx, TurnMessage::Typed("first".into()));
    fake.wait(cx, |ws| ws.live[&fake.key].native.is_some());
    fake.act(cx, |ws, w, cx| {
        ws.settings.queue_follow_ups = true;
        ws.start_goal("later", w, cx);
        assert!(!ws.live[&fake.key].stop_requested);
        ws.settings.queue_follow_ups = false;
        ws.start_goal("now", w, cx);
        assert!(ws.live[&fake.key].stop_requested);
        let queued: Vec<_> = ws.queue.for_thread(&fake.thread).collect();
        assert_eq!(queued[0].draft.text, "/goal now");
    });
}

#[gpui_kit::test]
fn goals_outlive_a_restart(cx: &mut TestAppContext) {
    let data = tempfile::tempdir().unwrap();
    let code = tempfile::tempdir().unwrap();
    let engine = Engine::open(data.path()).unwrap();
    let project = engine.add_project(code.path()).unwrap();
    let [own, held, gone] = ["A", "B", "C"].map(|title| {
        let chat = engine.create_thread(&project.id, title, Isolation::ProjectRoot);
        chat.unwrap().id
    });
    drop(engine);
    cx.update(|app| {
        gpui_kit::init(app);
        crate::workspace::init(app);
    });
    let goal = |agent: Option<&str>| Goal {
        text: "ship it".into(),
        round: 2,
        paused: false,
        agent: agent.map(str::to_owned),
    };
    let first = open(cx, data.path());
    first.update(cx, |ws, cx| {
        ws.goals.insert(own.clone(), goal(None));
        ws.goals.insert(held.clone(), goal(Some("codex")));
        ws.goals.insert(gone.clone(), goal(None));
        cx.notify();
    });
    first.update(cx, |ws, cx| {
        ws.goals.remove(&gone);
        cx.notify();
    });
    let again = open(cx, data.path());
    again.update(cx, |ws, _| {
        assert!(ws.goals[&own].paused, "waits for /goal resume");
        assert_eq!(ws.goals[&own].round, 2);
        assert!(!ws.goals[&held].paused);
        assert!(!ws.goals.contains_key(&gone));
        ws.engine.delete_thread(&held, false).unwrap();
        let kept = ws.engine.store().settings_with_prefix(GOAL_PREFIX).unwrap();
        assert_eq!(kept.len(), 1, "{kept:?}");
    });
}

fn open(cx: &mut TestAppContext, data: &std::path::Path) -> Entity<Workspace> {
    let engine = Engine::open(data).unwrap();
    let mut owner = None;
    cx.open_window(gpui_kit::size(px(1200.), px(780.)), |window, app| {
        let entity = app.new(|cx| Workspace::new(engine, data.into(), window, cx));
        owner = Some(entity.clone());
        gpui_kit::base::Root::new(entity, window, app)
    });
    cx.run_until_parked();
    owner.unwrap()
}

#[gpui_kit::test]
fn a_planned_resume_is_planned_again_after_a_restart(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    fake.how("limit");
    fake.send(cx, TurnMessage::Typed("first".into()));
    fake.wait(cx, |ws| {
        ws.resumes.contains_key(&fake.thread) && fake.idle(ws)
    });
    let other = {
        let mut made = None;
        fake.act(cx, |ws, _, cx| {
            // Its time passed while the app was closed.
            ws.resumes.get_mut(&fake.thread).unwrap().at = Some(1);
            made = Some(ws.engine.clone());
            cx.notify();
        });
        made.unwrap()
    };
    let again = |cx: &mut TestAppContext| {
        let mut owner = None;
        cx.open_window(gpui_kit::size(px(1200.), px(780.)), |window, app| {
            let entity =
                app.new(|cx| Workspace::new(other.clone(), fake.folder.path().into(), window, cx));
            owner = Some(entity.clone());
            gpui_kit::base::Root::new(entity, window, app)
        });
        cx.run_until_parked();
        owner.unwrap()
    };
    let started = perihelion_core::now_ms();
    again(cx).update(cx, |ws, _| {
        let resume = &ws.resumes[&fake.thread];
        assert!(resume.at.unwrap() > started, "not at once");
        assert!(!resume.fired);
        assert!(ws.last_runs.contains_key(&fake.thread));
        ws.resumes.clear();
    });
    assert_eq!(fake.prompts().len(), 1);
    // The user went on: the chat no longer stands at the limit.
    fake.how("say");
    fake.send(cx, TurnMessage::Typed("second".into()));
    fake.wait(cx, |ws| fake.prompts().len() == 2 && fake.idle(ws));
    again(cx).update(cx, |ws, _| assert!(ws.resumes.is_empty()));
}

#[gpui_kit::test]
fn stopping_an_agents_goal_leaves_the_composer_alone(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    announce_goals(&fake, cx);
    fake.act(cx, |ws, w, cx| ws.start_goal("ship it", w, cx));
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
    fake.act(cx, |ws, w, cx| {
        ws.composer
            .update(cx, |state, cx| state.set_value("half typed", w, cx));
        ws.attached_files.push("notes.txt".into());
        // Another follow-up the user had paused stays where it is.
        ws.queue.push(fake.thread.clone(), "waiting".into());
        ws.queue.pause(fake.thread.clone());
        // What "Stop goal" does.
        ws.start_goal("clear", w, cx);
        assert_eq!(ws.composer.read(cx).value().as_ref(), "half typed");
        assert_eq!(ws.attached_files, ["notes.txt"]);
    });
    fake.wait(cx, |ws| fake.prompts().len() == 2 && fake.idle(ws));
    let sent = &fake.prompts()[1];
    assert!(sent.contains("\"/goal clear\""), "{sent}");
    assert!(!sent.contains("notes.txt"), "{sent}");
    fake.act(cx, |ws, _, _| {
        assert!(ws.queue.is_paused(&fake.thread));
        assert_eq!(ws.queue.len_for(&fake.thread), 1);
    });
}

#[gpui_kit::test]
fn a_goal_says_the_name_a_mark_stood_for(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    announce_goals(&fake, cx);
    fake.act(cx, |ws, w, cx| {
        ws.attached_references = vec![
            serde_json::from_value(serde_json::json!({
                "source": "elsewhere", "title": "Login", "messages": [], "mark": "[Thread: Login]",
            }))
            .unwrap(),
        ];
        ws.run_slash(SlashCommand::Goal, "finish [Thread: Login]", w, cx);
        assert_eq!(ws.goals[&fake.thread].text, "finish Login");
    });
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
    assert!(fake.prompts()[0].contains("\"/goal finish Login\""));
}

/// `/goal pause` and `clear` reach the agent that works on the goal, whatever
/// is picked for the next message.
#[gpui_kit::test]
fn a_goal_is_cleared_by_the_agent_that_holds_it(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    announce_goals(&fake, cx);
    fake.how("hang");
    fake.act(cx, |ws, w, cx| {
        ws.settings.queue_follow_ups = true;
        ws.start_goal("ship it", w, cx);
    });
    fake.wait(cx, |_| fake.prompts().len() == 1);
    let (other, _) = super::send_tests::add_other(&fake, cx);
    fake.act(cx, |ws, w, cx| {
        ws.reload_agents();
        let theirs = ws.agents.iter().position(|a| a.provider == other).unwrap();
        ws.select_agent(theirs, cx);
        ws.start_goal("clear", w, cx);
        assert!(!ws.goals.contains_key(&fake.thread));
        let item = ws.queue.for_thread(&fake.thread).next().unwrap();
        assert_eq!(item.draft.text, "/goal clear");
        let pick = item.pick.as_ref().unwrap();
        assert_eq!(pick.agent_id, fake.choice.provider_scope());
    });
}
