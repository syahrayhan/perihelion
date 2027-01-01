use super::prompt_tests::Fake;
use super::*;
use crate::workspace::sign_out::signs_out;
use gpui_kit::component::WindowExt as _;

#[gpui_kit::test]
fn logout_in_an_antigravity_chat_asks_and_then_signs_out(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::new(cx);
    let mut choice = fake.choice.clone();
    let mut token = std::path::PathBuf::new();
    fake.act(cx, |ws, w, cx| {
        let account = ws
            .engine
            .add_provider_account("antigravity", "Work")
            .unwrap();
        let dir = ws.engine.provider_account_dir(&account).unwrap();
        token = dir.join("antigravity-acp").join("acp_token.json");
        std::fs::create_dir_all(token.parent().unwrap()).unwrap();
        std::fs::write(&token, "{}").unwrap();
        choice.provider = "antigravity".into();
        choice.account = Some(account);
        ws.agents = vec![choice.clone()];
        ws.agent_ix = 0;
        ws.composer
            .update(cx, |composer, cx| composer.set_value("/logout", w, cx));
        ws.submit(w, cx);
    });
    cx.run_until_parked();
    fake.act(cx, |ws, w, cx| {
        assert!(w.has_active_dialog(cx), "signed out without asking");
        assert!(token.exists());
        // An agent's or the app's own words never sign out.
        let sent = TurnMessage::App("/logout".into());
        assert!(signs_out(&choice, &sent));
        ws.sign_out_of(choice.clone(), cx);
    });
    cx.run_until_parked();
    fake.act(cx, |ws, _, cx| {
        assert!(!token.exists());
        assert!(ws.composer.read(cx).value().is_empty());
        let notice = ws.notice.as_ref().unwrap();
        assert!(notice.starts_with("Signed out of "), "{notice}");
    });
    assert!(fake.prompts().is_empty());
}

/// A chat whose picked agent is an Antigravity account that could never start:
/// what got past the check would stop there, and no real agent would run.
fn antigravity(cx: &mut gpui_kit::TestAppContext, how: &str) -> (Fake, AgentChoice) {
    let fake = Fake::new(cx);
    fake.how(how);
    let mut choice = fake.choice.clone();
    fake.act(cx, |ws, _, _| {
        let account = ws
            .engine
            .add_provider_account("antigravity", "Work")
            .unwrap();
        choice.provider = "antigravity".into();
        choice.account = Some(account);
        choice.enabled = false;
    });
    (fake, choice)
}

fn pick(fake: &Fake, cx: &mut gpui_kit::TestAppContext, choice: &AgentChoice) {
    fake.act(cx, |ws, _, _| {
        ws.agents = vec![choice.clone()];
        ws.agent_ix = 0;
        assert!(!ws.agents[0].enabled);
    });
}

fn asks(cx: &mut gpui_kit::TestAppContext, window: gpui_kit::AnyWindowHandle) -> bool {
    cx.run_until_parked();
    cx.update_window(window, |_, w, app| w.has_active_dialog(app))
        .unwrap()
}

fn write(fake: &Fake, cx: &mut gpui_kit::TestAppContext, text: &str) {
    let text = text.to_owned();
    fake.act(cx, |ws, w, cx| {
        ws.composer
            .update(cx, |composer, cx| composer.set_value(text, w, cx));
        ws.submit(w, cx);
    });
}

#[gpui_kit::test]
fn nothing_but_the_users_message_signs_out(cx: &mut gpui_kit::TestAppContext) {
    let (fake, choice) = antigravity(cx, "");
    pick(&fake, cx, &choice);
    let dispatch = perihelion_engine::TaskDispatch {
        task: perihelion_engine::ScheduledTask {
            prompt: "/logout".into(),
            ..Default::default()
        },
        run_id: "run".into(),
    };
    let queued = ComposerDraft {
        text: "/logout".into(),
        ..ComposerDraft::default()
    };
    for message in [
        TurnMessage::Task(Box::new(dispatch)),
        TurnMessage::App("/logout".into()),
        TurnMessage::Request {
            text: "/logout".into(),
            asked: "/logout".into(),
            fresh: false,
            by_app: false,
            news: false,
        },
        TurnMessage::Queued(queued, false, None, true),
    ] {
        let target = TurnTarget {
            thread_id: fake.thread.clone(),
            workdir: fake.folder.path().into(),
            model: None,
            options: Vec::new(),
        };
        fake.act(cx, |ws, w, cx| {
            ws.notice = None;
            assert!(!ws.launch_turn(target, choice.clone(), message, Vec::new(), w, cx));
            // The run and the chat say why.
            let said = ws.notice.clone().unwrap_or_default();
            assert!(said.contains("only you can sign out"), "{said}");
        });
        assert!(!asks(cx, fake.frame));
    }
    // The user's own, queued earlier, is asked about and leaves the queue.
    let mine = ComposerDraft {
        text: "/logout".into(),
        ..ComposerDraft::default()
    };
    let target = TurnTarget {
        thread_id: fake.thread.clone(),
        workdir: fake.folder.path().into(),
        model: None,
        options: Vec::new(),
    };
    fake.act(cx, |ws, w, cx| {
        let message = TurnMessage::Queued(mine, false, None, false);
        assert!(ws.launch_turn(target, choice.clone(), message, Vec::new(), w, cx));
    });
    assert!(asks(cx, fake.frame));
    assert!(fake.prompts().is_empty());
}

#[gpui_kit::test]
fn an_agents_logout_is_refused_and_left_to_the_user(cx: &mut gpui_kit::TestAppContext) {
    let (fake, choice) = antigravity(cx, "");
    pick(&fake, cx, &choice);
    let request = fake.workspace.read_with(cx, |ws, _| {
        ws.engine
            .request_turn(&fake.thread, "/logout", None, None)
            .unwrap()
    });
    fake.act(cx, |ws, w, cx| {
        let hint = Some((choice.provider_scope(), String::new()));
        ws.run_agent_request(request, hint, w, cx);
        let said = ws.notice.clone().unwrap_or_default();
        assert!(said.contains("only you can sign out"), "{said}");
        // Refused, not put back to be tried again.
        assert!(ws.engine.pending_agent_requests().unwrap().is_empty());
    });
    assert!(!asks(cx, fake.frame));
}

#[gpui_kit::test]
fn a_workflow_that_says_logout_asks_while_a_reply_runs(cx: &mut gpui_kit::TestAppContext) {
    let (fake, choice) = antigravity(cx, "hang");
    fake.send(cx, TurnMessage::Typed("work".into()));
    fake.wait(cx, |_| fake.prompts().len() == 1);
    pick(&fake, cx, &choice);
    fake.act(cx, |ws, _, _| {
        ws.settings
            .workflows
            .push(perihelion_engine::WorkflowConfig {
                id: "leave".into(),
                name: "Leave".into(),
                trigger: "/leave".into(),
                prompt: "/logout".into(),
                enabled: true,
                schedule: None,
                project_id: None,
            });
    });
    write(&fake, cx, "/leave");
    assert!(asks(cx, fake.frame));
    // The Steer button, likewise.
    fake.act(cx, |ws, w, cx| {
        ws.composer
            .update(cx, |composer, cx| composer.set_value("/logout", w, cx));
        ws.steer(w, cx);
        assert!(ws.composer.read(cx).value().is_empty());
    });
    fake.act(cx, |ws, _, _| {
        assert!(!ws.queue.has(&fake.thread), "left waiting for the agent");
    });
    assert_eq!(fake.prompts().len(), 1);
}

#[gpui_kit::test]
fn a_popped_out_chat_is_asked_in_its_own_window(cx: &mut gpui_kit::TestAppContext) {
    let (fake, choice) = antigravity(cx, "");
    pick(&fake, cx, &choice);
    let before = cx.windows();
    fake.act(cx, |ws, _, cx| {
        ws.settings.thread_popout_windows = true;
        ws.pop_out(&fake.thread, cx);
    });
    let popped = cx
        .windows()
        .into_iter()
        .find(|window| !before.contains(window))
        .unwrap();
    fake.act(cx, |ws, w, cx| {
        ws.popout_typed(&fake.thread, "/logout".into(), cx);
        ws.send_popped(&fake.thread, false, w, cx);
    });
    assert!(asks(cx, popped));
    assert!(!asks(cx, fake.frame));
    assert!(fake.prompts().is_empty());
}

#[gpui_kit::test]
fn a_side_tab_asks_while_its_chat_works(cx: &mut gpui_kit::TestAppContext) {
    let (fake, mut choice) = antigravity(cx, "hang");
    // Listed as usable, so that the side chat finds it; turning it off still
    // keeps it from starting.
    choice.available = true;
    choice.needs_account = false;
    fake.send(cx, TurnMessage::Typed("work".into()));
    fake.wait(cx, |_| fake.prompts().len() == 1);
    pick(&fake, cx, &choice);
    fake.act(cx, |ws, w, cx| {
        ws.keep_chat_pick(
            fake.thread.clone(),
            ChatModelChoice {
                agent_id: choice.provider_scope(),
                model: None,
                options: Default::default(),
            },
        );
        assert!(ws.thread_busy(&fake.thread));
        assert!(ws.say_in_side_chat(&fake.thread, TurnMessage::Said("/logout".into()), w, cx));
        assert!(!ws.queue.has(&fake.thread), "left waiting for the agent");
    });
    assert!(asks(cx, fake.frame));
    assert_eq!(fake.prompts().len(), 1);
}

#[gpui_kit::test]
fn the_question_counts_the_other_chats_that_are_working(cx: &mut gpui_kit::TestAppContext) {
    let (fake, choice) = antigravity(cx, "hang");
    fake.send(cx, TurnMessage::Typed("work".into()));
    fake.wait(cx, |_| fake.prompts().len() == 1);
    fake.act(cx, |ws, _, _| {
        let other = ThreadId::generate();
        let alone = ws.sign_out_warning(&choice, &fake.thread);
        assert!(!alone.contains("working now"), "{alone}");
        // The running session, taken for the account's in another chat.
        let mut live = ws.live.remove(&fake.key).unwrap();
        live.thread_id = other.clone();
        ws.live
            .insert(format!("{other}:{}", choice.provider_scope()), live);
        let said = ws.sign_out_warning(&choice, &fake.thread);
        assert!(said.contains("1 other chat"), "{said}");
        // Work its agent waits for shows the chat as working without a turn.
        for live in ws.live.values_mut() {
            live.recorder = None;
        }
        assert_eq!(ws.sign_out_warning(&choice, &fake.thread), alone);
        for live in ws.live.values_mut() {
            live.beside.awaited = true;
        }
        assert_eq!(ws.sign_out_warning(&choice, &fake.thread), said);
    });
}

#[gpui_kit::test]
fn a_queued_logout_never_joins_the_running_turn(cx: &mut gpui_kit::TestAppContext) {
    let fake = Fake::with_agent(cx, &super::steer_tests::takes_steers());
    fake.how("hang");
    fake.send(cx, TurnMessage::Typed("work".into()));
    fake.wait(cx, |_| fake.prompts().len() == 1);
    let mut choice = fake.choice.clone();
    fake.act(cx, |ws, w, cx| {
        let account = ws.engine.add_provider_account("antigravity", "Work");
        choice.provider = "antigravity".into();
        choice.account = Some(account.unwrap());
        choice.enabled = false;
        // The running fake, taken for that account's agent.
        let mut live = ws.live.remove(&fake.key).unwrap();
        live.provider = choice.provider.clone();
        let key = live_key(&fake.thread, &choice);
        ws.live.insert(key.clone(), live);
        ws.open.as_mut().unwrap().running = Some(key);
        (ws.agents, ws.agent_ix) = (vec![choice.clone()], 0);
        assert!(ws.joins_turn());
        let id = ws.queue.push(fake.thread.clone(), "/logout".into());
        ws.send_now(id, perihelion_engine::Steer::Queued, w, cx);
        assert!(ws.queue.has(&fake.thread));
    });
    cx.run_until_parked();
    assert!(fake.requests("_session/steering").is_empty());
    assert!(fake.requests("session/cancel").is_empty());
}

#[gpui_kit::test]
fn logout_is_for_one_chat(cx: &mut gpui_kit::TestAppContext) {
    use crate::workspace::{multi_model::ModelPick, sign_out::ONE_CHAT};
    let (fake, mut choice) = antigravity(cx, "");
    choice.enabled = true;
    let chats = |ws: &Workspace| -> usize { ws.projects.iter().map(|p| p.threads.len()).sum() };
    let mut before = 0;
    fake.act(cx, |ws, w, cx| {
        (ws.agents, ws.agent_ix) = (vec![choice.clone(), fake.choice.clone()], 0);
        ws.open.as_mut().unwrap().repository = Some(true);
        before = chats(ws);
        let pick = ModelPick {
            scope: choice.provider_scope(),
            model: "m1".into(),
            label: "m1".into(),
        };
        ws.multi_models
            .insert(fake.thread.clone(), vec![pick.clone(), pick]);
        let draft = ComposerDraft {
            text: "/logout".into(),
            ..ComposerDraft::default()
        };
        ws.send_to_models(None, draft, w, cx);
    });
    cx.run_until_parked();
    fake.act(cx, |ws, w, cx| {
        let said = ws.notice.take().unwrap_or_default();
        assert!(said.contains("/logout is for one chat"), "{said}");
        assert_eq!(chats(ws), before);
        // Nor as the task of a comparison.
        ws.compare_picks = [&choice, &fake.choice].map(|a| a.id.clone()).into();
        ws.compare_input
            .update(cx, |input, cx| input.set_value("/logout", w, cx));
        ws.run_comparison_from_input(w, cx);
        assert_eq!(ws.notice.as_deref(), Some(ONE_CHAT));
    });
    cx.run_until_parked();
    assert!(!asks(cx, fake.frame));
    fake.act(cx, |ws, _, _| assert_eq!(chats(ws), before));
    assert!(fake.prompts().is_empty());
}
