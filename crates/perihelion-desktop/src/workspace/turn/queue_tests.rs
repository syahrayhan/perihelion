//! Queued follow-ups leave for their chat, on screen or not.

use super::prompt_tests::Fake;
use super::*;
use gpui_kit::TestAppContext;

/// A second chat of the fake agent's project.
pub(super) fn other_chat(fake: &Fake, cx: &mut TestAppContext) -> ThreadId {
    let mut made = None;
    fake.act(cx, |ws, _, _| {
        let thread = ws.engine.store().get_thread(&fake.thread).unwrap().unwrap();
        let other = ws
            .engine
            .create_thread(&thread.project_id, "Other", Isolation::ProjectRoot)
            .unwrap();
        ws.reload_projects();
        made = Some(other.id);
    });
    made.unwrap()
}

/// Starts a turn that does not end by itself, then leaves the chat for `other`
/// with a draft in its composer.
fn working_behind(fake: &Fake, cx: &mut TestAppContext, other: &ThreadId) {
    fake.how("hang");
    fake.send(cx, TurnMessage::Typed("first".into()));
    fake.wait(cx, |_| fake.prompts().len() == 1);
    fake.act(cx, |ws, w, cx| {
        let mine = |a: &AgentChoice| a.provider == fake.choice.provider;
        ws.agent_ix = ws.agents.iter().position(mine).unwrap();
        ws.open_thread(other, w, cx);
        ws.composer
            .update(cx, |state, cx| state.set_value("half typed", w, cx));
    });
}

/// The agent's turn in `thread` ends.
pub(super) fn end_turn(ws: &mut Workspace, key: &str, cx: &mut Context<Workspace>) {
    let live = &ws.live[key];
    let (generation, session_id) = (live.generation, live.native.clone().unwrap());
    let ended = AgentEvent::PromptFinished {
        session_id,
        stop_reason: "end_turn".into(),
    };
    ws.on_agent_event(key, generation, ended, cx);
}

#[gpui_kit::test]
fn a_queued_message_leaves_a_chat_that_is_not_on_screen(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    let other = other_chat(&fake, cx);
    working_behind(&fake, cx, &other);
    fake.how("confirm");
    let mut screen = None;
    fake.act(cx, |ws, _, cx| {
        ws.queue.push(fake.thread.clone(), "second".into());
        ws.notice = Some("Said to this chat.".into());
        screen = Some(ws.open.as_ref().unwrap().items.len());
        end_turn(ws, &fake.key, cx);
    });
    fake.wait(cx, |ws| fake.prompts().len() == 2 && fake.idle(ws));
    assert!(fake.prompts()[1].contains("second"));
    fake.act(cx, |ws, _, cx| {
        assert!(!ws.queue.has(&fake.thread));
        let open = ws.open.as_ref().unwrap();
        assert_eq!(open.thread.id, other);
        assert_eq!(Some(open.items.len()), screen);
        assert!(open.running.is_none());
        assert_eq!(ws.composer.read(cx).value().as_ref(), "half typed");
        assert_eq!(ws.notice.as_deref(), Some("Said to this chat."));
        let sent = ws.engine.store().list_items(&fake.thread).unwrap();
        assert!(
            sent.iter().any(|item| item.text.contains("second")),
            "{sent:?}"
        );
    });
}

#[gpui_kit::test]
fn a_hidden_chat_holds_its_queue_as_the_open_one_does(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    let other = other_chat(&fake, cx);
    working_behind(&fake, cx, &other);
    fake.how("confirm");
    // Its provider was switched off meanwhile.
    fake.act(cx, |ws, _, cx| {
        ws.queue.push(fake.thread.clone(), "second".into());
        let thread = ws.engine.store().get_thread(&fake.thread).unwrap().unwrap();
        ws.engine
            .set_project_agent(&thread.project_id, &fake.choice.provider, false)
            .unwrap();
        end_turn(ws, &fake.key, cx);
    });
    fake.act(cx, |ws, w, cx| {
        assert!(ws.queue.has(&fake.thread));
        assert_eq!(ws.open.as_ref().unwrap().thread.id, other);
        // A paused queue stays where it is, however often it is asked for.
        ws.queue.pause(fake.thread.clone());
        ws.dispatch_queued_in(&fake.thread, w, cx);
        assert!(ws.queue.has(&fake.thread));
    });
    assert_eq!(fake.prompts().len(), 1);
}

#[gpui_kit::test]
fn a_removed_or_archived_chat_sends_nothing(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    let other = other_chat(&fake, cx);
    fake.act(cx, |ws, w, cx| {
        ws.queue.push(other.clone(), "kept".into());
        ws.engine.archive_thread(&other, false).unwrap();
        ws.dispatch_queued_in(&other, w, cx);
        assert!(ws.queue.is_paused(&other) && ws.queue.has(&other));
        ws.queue.resume(&other);
        ws.engine.delete_thread(&other, false).unwrap();
        ws.dispatch_queued_in(&other, w, cx);
    });
    assert!(fake.prompts().is_empty());
}

#[gpui_kit::test]
fn two_hidden_chats_that_end_at_once_both_send(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    let second = other_chat(&fake, cx);
    let third = other_chat(&fake, cx);
    working_behind(&fake, cx, &second);
    let key = live_key(&second, &fake.choice);
    fake.act(cx, |ws, w, cx| {
        let workdir = ws.open.as_ref().unwrap().workdir.clone();
        let target = TurnTarget {
            thread_id: second.clone(),
            workdir,
            model: None,
            options: Vec::new(),
        };
        let message = TurnMessage::Typed("also first".into());
        assert!(ws.launch_turn(target, fake.choice.clone(), message, Vec::new(), w, cx));
    });
    fake.wait(cx, |ws| {
        fake.prompts().len() == 2 && ws.live.get(&key).is_some_and(|l| l.native.is_some())
    });
    fake.act(cx, |ws, w, cx| {
        let mine = |a: &AgentChoice| a.provider == fake.choice.provider;
        ws.agent_ix = ws.agents.iter().position(mine).unwrap();
        ws.open_thread(&third, w, cx);
    });
    fake.how("confirm");
    fake.act(cx, |ws, _, cx| {
        ws.queue.push(fake.thread.clone(), "one more".into());
        ws.queue.push(second.clone(), "and another".into());
        end_turn(ws, &fake.key, cx);
        end_turn(ws, &key, cx);
    });
    fake.wait(cx, |ws| {
        fake.prompts().len() == 4 && !ws.queue.has(&fake.thread)
    });
    fake.act(cx, |ws, _, _| {
        assert!(!ws.queue.has(&second));
        assert_eq!(ws.open.as_ref().unwrap().thread.id, third);
    });
}

#[gpui_kit::test]
fn a_message_leaves_the_store_before_it_goes_and_returns_when_it_cannot(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    let other = other_chat(&fake, cx);
    working_behind(&fake, cx, &other);
    let kept = |ws: &Workspace| ws.engine.store().queued_messages(&fake.thread).unwrap();
    fake.how("mute");
    // The next message has to start the agent again, which fails.
    fake.act(cx, |ws, _, cx| {
        ws.queue.push(fake.thread.clone(), "second".into());
        cx.notify();
    });
    fake.act(cx, |ws, w, cx| {
        assert_eq!(kept(ws).len(), 1);
        ws.live.remove(&fake.key).unwrap().connection.shutdown();
        let ix = ws
            .agents
            .iter()
            .position(|a| a.provider == fake.choice.provider)
            .unwrap();
        ws.agents[ix].launch.program = "/no/such/agent".into();
        ws.dispatch_queued_in(&fake.thread, w, cx);
        // Held in the store: quitting now neither loses nor sends it again.
        assert!(kept(ws)[0].maybe_sent);
    });
    fake.wait(cx, |ws| ws.queue.has(&fake.thread));
    fake.act(cx, |ws, _, _| {
        assert!(ws.queue.is_paused(&fake.thread));
        assert_eq!(kept(ws)[0].draft.text, "second");
    });
    assert_eq!(fake.prompts().len(), 1);
}

#[gpui_kit::test]
fn a_message_on_its_way_comes_back_held_after_a_restart(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    // The agent never starts a session, so the message stays on its way.
    fake.how("mute");
    let mut quit = None;
    fake.act(cx, |ws, w, cx| {
        let mine = |a: &AgentChoice| a.provider == fake.choice.provider;
        ws.agent_ix = ws.agents.iter().position(mine).unwrap();
        ws.queue.push(fake.thread.clone(), "second".into());
        ws.queue.push(fake.thread.clone(), "third".into());
        ws.dispatch_queued_in(&fake.thread, w, cx);
        // What the store holds if the app quits now, before the turn is planned.
        let held = ws.engine.store().queued_messages(&fake.thread).unwrap();
        quit = Some((ws.engine.clone(), held));
    });
    let (engine, held) = quit.unwrap();
    engine.save_queued_messages(&fake.thread, &held).unwrap();
    let again = restarted(&fake, engine, cx);
    again.update(cx, |ws, _| {
        let waiting: Vec<_> = ws.queue.for_thread(&fake.thread).collect();
        assert_eq!(waiting[0].draft.text, "second");
        assert!(waiting[0].maybe_sent && !waiting[1].maybe_sent);
        assert!(ws.queue.is_paused(&fake.thread));
    });
}

/// The app started again on the same store.
pub(super) fn restarted(fake: &Fake, engine: Engine, cx: &mut TestAppContext) -> Entity<Workspace> {
    let mut owner = None;
    cx.open_window(gpui_kit::size(px(1200.), px(780.)), |window, app| {
        let entity = app.new(|cx| Workspace::new(engine, fake.folder.path().into(), window, cx));
        owner = Some(entity.clone());
        gpui_kit::base::Root::new(entity, window, app)
    });
    cx.run_until_parked();
    owner.unwrap()
}

#[gpui_kit::test]
fn a_queue_that_could_not_be_saved_is_saved_again(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    let elsewhere = tempfile::tempdir().unwrap();
    let file = elsewhere.path().join("shot.png");
    std::fs::write(&file, "pixels").unwrap();
    fake.act(cx, |ws, _, cx| {
        // Where the copy of the file goes is in the way.
        let copies = ws.data_dir.join("draft-files");
        std::fs::write(&copies, "in the way").unwrap();
        let draft = ComposerDraft {
            text: "look".into(),
            files: vec![file.display().to_string()],
            ..ComposerDraft::default()
        };
        ws.queue.push_draft(fake.thread.clone(), draft);
        ws.save_queue(cx);
        std::fs::remove_file(&copies).unwrap();
        ws.save_queue(cx);
        assert_eq!(std::fs::read_dir(&copies).unwrap().count(), 1);
    });
}

#[gpui_kit::test]
fn a_queue_that_cannot_be_read_is_not_written_over(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    let mut engine = None;
    fake.act(cx, |ws, _, _| engine = Some(ws.engine.clone()));
    let engine = engine.unwrap();
    let key = format!("queued:v1:{}", fake.thread);
    engine.store().set_setting(&key, "not a queue").unwrap();
    let again = restarted(&fake, engine.clone(), cx);
    again.update(cx, |ws, cx| {
        ws.queue.push(fake.thread.clone(), "new".into());
        ws.save_queue(cx);
    });
    let aside = engine
        .store()
        .get_setting(&format!("queued-aside:v1:{}", fake.thread))
        .unwrap();
    assert_eq!(aside.as_deref(), Some("not a queue"));
    let kept = engine.store().queued_messages(&fake.thread).unwrap();
    assert_eq!(kept[0].draft.text, "new");
}

#[gpui_kit::test]
fn what_an_agent_or_the_app_wrote_is_not_typed_once_back_in_the_box(cx: &mut TestAppContext) {
    const WRITTEN: &str = "The check failed, run $deploy";
    const MARKED: &str = "Prompt from the app or an agent:\nThe check failed, run $deploy";
    let mut fake = Fake::new(cx);
    let boxed = |fake: &Fake, cx: &mut TestAppContext| {
        fake.workspace
            .read_with(cx, |ws, app| ws.composer.read(app).value().to_string())
    };
    // Edited while it waited.
    fake.act(cx, |ws, w, cx| {
        ws.queue.push_by_app(fake.thread.clone(), WRITTEN.into());
        let id = ws.queue.for_thread(&fake.thread).next().unwrap().id;
        ws.edit_queued(id, w, cx);
    });
    assert_eq!(boxed(&fake, cx), MARKED);
    fake.act(cx, |ws, w, cx| ws.clear_composer(w, cx));
    // Got back from a start that failed.
    fake.choice.launch.program = "/no/such/program".into();
    let draft = ComposerDraft {
        text: WRITTEN.into(),
        ..ComposerDraft::default()
    };
    fake.send(cx, TurnMessage::Queued(draft, false, None, true));
    let started = std::time::Instant::now();
    while boxed(&fake, cx).is_empty() {
        assert!(started.elapsed().as_secs() < 20, "timed out");
        std::thread::sleep(std::time::Duration::from_millis(10));
        cx.run_until_parked();
    }
    assert_eq!(boxed(&fake, cx), MARKED);
}
