//! Side chats end to end, against the fake agent.

use super::prompt_tests::{AGENT, Fake};
use super::*;
use crate::workspace::right_panel::Surface;
use crate::workspace::tab_state::TabActivity;
use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;

/// The fake agent answering "Done.", picked in the composer, and one turn of
/// the chat: side chats start after the first message.
fn started(cx: &mut TestAppContext) -> Fake {
    start(cx, AGENT)
}

fn start(cx: &mut TestAppContext, script: &str) -> Fake {
    let fake = Fake::with_agent(cx, script);
    cx.update(crate::workspace::init);
    fake.how("say");
    fake.act(cx, |ws, w, cx| {
        ws.agent_ix = (ws.agents.iter())
            .position(|a| a.provider == fake.choice.provider)
            .unwrap();
        ws.composer
            .update(cx, |state, cx| state.set_value("first task", w, cx));
        ws.submit(w, cx);
    });
    fake.wait(cx, |ws| fake.idle(ws) && fake.prompts().len() == 1);
    fake
}

fn sides(fake: &Fake, cx: &mut TestAppContext) -> Vec<Thread> {
    fake.workspace
        .read_with(cx, |ws, _| ws.engine.side_chats(&fake.thread).unwrap())
}

/// The id of the side chat whose tab is on screen.
fn shown(fake: &Fake, cx: &mut TestAppContext) -> ThreadId {
    fake.workspace.read_with(cx, |ws, _| match ws.surface() {
        Some(Surface::Thread(slot)) => ws.tab_thread(slot).unwrap().clone(),
        other => panic!("no side chat tab: {}", other.is_some()),
    })
}

fn draw(fake: &Fake, cx: &mut TestAppContext) {
    cx.update_window(fake.frame, |_, w, app| w.render_frame(app))
        .unwrap();
}

fn click(fake: &Fake, cx: &mut TestAppContext, id: &'static str) {
    draw(fake, cx);
    cx.update_window(fake.frame, |_, w, app| w.click(id, app))
        .unwrap();
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_side_question_is_asked_in_a_tab_of_its_own_and_its_answer_comes_back(cx: &mut TestAppContext) {
    let fake = started(cx);
    fake.act(cx, |ws, w, cx| {
        ws.run_slash(SlashCommand::Btw, "why?", w, cx)
    });
    let side = shown(&fake, cx);
    fake.wait(cx, |ws| !ws.thread_busy(&side) && fake.prompts().len() == 2);

    // The parent stays open, on screen, without a word of it.
    assert_eq!(fake.open_thread_id(cx), fake.thread);
    let asked = fake.prompts().pop().unwrap();
    assert!(
        asked.contains("side chat beside the main thread"),
        "{asked}"
    );
    assert!(
        asked.contains("first task"),
        "the parent's context: {asked}"
    );
    fake.workspace.read_with(cx, |ws, _| {
        let said: Vec<_> = (ws.tab_panes[&side].items.iter())
            .filter(|item| item.run_id.is_some() && item.kind != ItemKind::HandoffMarker)
            .map(|item| item.text.as_str())
            .collect();
        assert_eq!(said, ["why?", "Done."]);
        let parent = ws.engine.store().list_items(&fake.thread).unwrap();
        assert!(parent.iter().all(|item| item.text != "why?"));
    });

    // A second message goes from the tab's own box.
    fake.act(cx, |ws, w, cx| {
        let input = ws.side_boxes[&side].input.clone();
        input.update(cx, |state, cx| {
            state.set_value("and then?", w, cx);
            state.focus(w, cx);
        });
    });
    draw(&fake, cx);
    cx.update_window(fake.frame, |_, w, app| w.press("enter", app))
        .unwrap();
    fake.wait(cx, |ws| !ws.thread_busy(&side) && fake.prompts().len() == 3);
    fake.workspace.read_with(cx, |ws, app| {
        assert_eq!(ws.side_boxes[&side].input.read(app).value(), "");
    });

    click(&fake, cx, "side-add-to-chat");
    fake.workspace.read_with(cx, |ws, app| {
        assert_eq!(ws.composer.read(app).value(), "> Done.\n");
    });

    // Written in, so closing its tab keeps it; it opens again with its history.
    fake.act(cx, |ws, w, cx| {
        let tab = ws.surface().unwrap();
        ws.close_surface(tab, w, cx);
    });
    assert_eq!(sides(&fake, cx).len(), 1);
}

#[gpui_kit::test]
fn a_delegated_subagents_tab_has_a_message_box_of_its_own(cx: &mut TestAppContext) {
    let fake = started(cx);
    let child = fake.workspace.read_with(cx, |ws, _| {
        let project = ws.open.as_ref().unwrap().project.id.clone();
        let child = (ws.engine)
            .create_thread(&project, "Delegated", Isolation::ProjectRoot)
            .unwrap()
            .id;
        let parent = fake.thread.clone();
        (ws.engine.store())
            .modify_thread(&child, |thread| thread.parent_thread_id = Some(parent))
            .unwrap();
        child
    });
    fake.act(cx, |ws, w, cx| {
        let pick = ws.composer_pick();
        ws.keep_chat_pick(child.clone(), pick);
        ws.open_helper(&child, false, w, cx);
        let input = ws.side_boxes[&child].input.clone();
        input.update(cx, |state, cx| {
            state.set_value("look again", w, cx);
            state.focus(w, cx);
        });
    });
    draw(&fake, cx);
    cx.update_window(fake.frame, |_, w, app| w.press("enter", app))
        .unwrap();
    fake.wait(cx, |ws| {
        !ws.thread_busy(&child) && fake.prompts().len() == 2
    });
    assert_eq!(fake.open_thread_id(cx), fake.thread);
    assert!(fake.prompts().pop().unwrap().contains("look again"));
}

#[gpui_kit::test]
fn closing_a_side_chat_nobody_wrote_in_deletes_it(cx: &mut TestAppContext) {
    let fake = started(cx);
    let close = |cx: &mut TestAppContext| {
        fake.act(cx, |ws, w, cx| {
            let tab = ws.surface().unwrap();
            ws.close_surface(tab, w, cx);
        });
    };
    // Empty, from the + menu.
    fake.act(cx, |ws, w, cx| ws.open_surface(Surface::SideChat, w, cx));
    assert_eq!(sides(&fake, cx).len(), 1);
    close(cx);
    assert!(sides(&fake, cx).is_empty());

    // Holding only the quote it was opened with.
    let parent = fake.thread.clone();
    fake.act(cx, |ws, w, cx| {
        ws.ask_in_side_chat(&parent, " a passage ", w, cx)
    });
    let side = shown(&fake, cx);
    fake.workspace.read_with(cx, |ws, app| {
        assert_eq!(
            ws.side_boxes[&side].input.read(app).value(),
            "> a passage\n\n"
        );
        assert_eq!(ws.composer.read(app).value(), "");
    });
    assert_eq!(fake.prompts().len(), 1, "quoting sends nothing");
    close(cx);
    assert!(sides(&fake, cx).is_empty());

    // With words of the user's own it stays.
    fake.act(cx, |ws, w, cx| {
        ws.ask_in_side_chat(&parent, "a passage", w, cx);
        let side = ws.side_chats[&parent][0].id.clone();
        ws.side_boxes[&side].input.clone().update(cx, |state, cx| {
            state.set_value("> a passage\n\nwhy?", w, cx)
        });
    });
    close(cx);
    assert_eq!(sides(&fake, cx).len(), 1);
}

#[gpui_kit::test]
fn a_skill_named_late_in_a_side_chat_box_is_called(cx: &mut TestAppContext) {
    let fake = started(cx);
    let skill = fake.folder.path().join(".claude/skills/zz-tidy");
    std::fs::create_dir_all(&skill).unwrap();
    let about = "---\nname: zz-tidy\ndescription: Tidies.\n---\nTidy.\n";
    std::fs::write(skill.join("SKILL.md"), about).unwrap();
    fake.act(cx, |ws, w, cx| {
        // Only Claude is called this way; the fake agent stands in for it.
        // With the machine's own Claude left in the list it would be the one picked.
        ws.agents.retain(|agent| agent.id == fake.choice.id);
        ws.agents[0].provider = "claude-code".into();
        ws.agent_ix = 0;
        ws.new_side_chat(w, cx);
    });
    let side = shown(&fake, cx);
    fake.act(cx, |ws, w, cx| {
        // Before anything is sent: a real agent must not get it.
        assert_eq!(ws.chat_turn(&side).unwrap().1.id, fake.choice.id);
        ws.ensure_side_box(&side, w, cx);
        ws.side_boxes[&side]
            .input
            .clone()
            .update(cx, |state, cx| state.set_value("please $zz-tidy it", w, cx));
        ws.send_side_box(&side, w, cx);
    });
    fake.wait(cx, |_| fake.prompts().len() == 2);
    let sent = fake.prompts().remove(1);
    assert!(sent.contains("\"/zz-tidy it\""), "{sent}");
}

#[gpui_kit::test]
fn a_side_chat_with_a_draft_or_another_place_stays_when_its_tab_closes(cx: &mut TestAppContext) {
    let fake = started(cx);
    let close = |cx: &mut TestAppContext| {
        fake.act(cx, |ws, w, cx| {
            let tab = ws.surface().unwrap();
            ws.close_surface(tab, w, cx);
        })
    };
    // Written in the main view, then left for its parent, whose tab closes.
    fake.act(cx, |ws, w, cx| ws.new_side_chat(w, cx));
    let drafted = shown(&fake, cx);
    fake.act(cx, |ws, w, cx| ws.open_thread(&drafted, w, cx));
    fake.act(cx, |ws, w, cx| {
        ws.composer
            .update(cx, |state, cx| state.set_value("not sent yet", w, cx));
        ws.open_thread(&fake.thread, w, cx);
    });
    assert_eq!(shown(&fake, cx), drafted);
    close(cx);
    // Shown in its own window.
    fake.act(cx, |ws, w, cx| ws.new_side_chat(w, cx));
    let popped = shown(&fake, cx);
    fake.act(cx, |ws, _, cx| {
        ws.settings.thread_popout_windows = true;
        ws.pop_out(&popped, cx);
    });
    cx.run_until_parked();
    close(cx);
    // Dictated to in the main view, and the words are not there yet.
    let voice = crate::voice::fake::Fake::default();
    cx.update(|app| crate::voice::install(std::sync::Arc::new(voice), app));
    fake.act(cx, |ws, w, cx| {
        let mac = Some(perihelion_engine::Destination::Mac);
        ws.settings = (ws.engine)
            .update_settings(|s| s.voice.destination = mac)
            .unwrap();
        ws.new_side_chat(w, cx)
    });
    let dictated = shown(&fake, cx);
    fake.act(cx, |ws, w, cx| ws.open_thread(&dictated, w, cx));
    fake.act(cx, |ws, w, cx| ws.toggle_dictation(false, w, cx));
    cx.run_until_parked();
    fake.act(cx, |ws, w, cx| {
        ws.open_thread(&fake.thread, w, cx);
        assert!(ws.dictates_in(&dictated));
        let tab = ws.surface().unwrap();
        ws.close_surface(tab, w, cx);
    });
    let kept: Vec<_> = sides(&fake, cx).into_iter().map(|side| side.id).collect();
    assert_eq!(kept, [drafted, popped, dictated]);
}

#[gpui_kit::test]
fn what_goes_wrong_in_a_side_chat_is_said_beside_its_parent(cx: &mut TestAppContext) {
    let fake = started(cx);
    fake.act(cx, |ws, w, cx| ws.new_side_chat(w, cx));
    let side = shown(&fake, cx);
    fake.act(cx, |ws, _, _| ws.notice_about(&side, "The agent is gone"));
    draw(&fake, cx);
    draw(&fake, cx);
    fake.workspace.read_with(cx, |ws, _| {
        assert_eq!(ws.toasts_on_screen(), ["The agent is gone"]);
    });
}

#[gpui_kit::test]
fn what_a_side_chat_delegated_stops_when_its_chat_is_deleted(cx: &mut TestAppContext) {
    let fake = started(cx);
    fake.how("slow");
    fake.act(cx, |ws, w, cx| ws.slash_btw("one", w, cx));
    let side = shown(&fake, cx);
    fake.wait(cx, |_| fake.prompts().len() == 2);
    fake.act(cx, |ws, _, cx| {
        let mut settings = ws.engine.settings().unwrap();
        settings.agents_manage_chats = true;
        ws.engine.save_settings(&settings).unwrap();
        ws.settings.agents_manage_chats = true;
        let catalog = ws.agent_catalog(&side, &side);
        let task = serde_json::json!({"task": "t"});
        ws.engine
            .agent_tool(&side, "delegate_task", &task, &catalog)
            .unwrap();
        cx.notify();
    });
    // What agents asked for is looked at every few seconds.
    cx.executor().advance_clock(Duration::from_secs(4));
    fake.wait(cx, |_| fake.prompts().len() == 3);
    // Its own turn ends; the task goes on.
    fake.act(cx, |ws, _, cx| ws.cancel_chat_turn(&side, cx));
    fake.wait(cx, |ws| !ws.thread_busy(&side));
    let working = |ws: &Workspace| ws.live.values().filter(|l| l.recorder.is_some()).count();
    fake.wait(cx, |ws| working(ws) == 1);
    fake.act(cx, |ws, w, cx| {
        ws.settings.confirm_delete = false;
        ws.remove_thread(fake.thread.clone(), true, w, cx);
    });
    fake.wait(cx, |ws| working(ws) == 0);
}

#[gpui_kit::test]
fn a_message_behind_a_working_side_chat_waits_and_goes_after(cx: &mut TestAppContext) {
    let fake = started(cx);
    fake.how("slow");
    fake.act(cx, |ws, w, cx| ws.slash_btw("one", w, cx));
    let side = shown(&fake, cx);
    fake.wait(cx, |_| fake.prompts().len() == 2);
    fake.act(cx, |ws, w, cx| {
        let input = ws.side_boxes[&side].input.clone();
        input.update(cx, |state, cx| state.set_value("two", w, cx));
        ws.send_side_box(&side, w, cx);
        assert!(ws.queue.has(&side));
        // Its parent is free to work while it does, and can't lose it.
        assert!(!ws.thread_busy(&fake.thread));
        ws.remove_thread(fake.thread.clone(), true, w, cx);
        assert!(ws.engine.thread_view(&fake.thread).is_ok());
    });
    draw(&fake, cx);

    // Stopping holds the queue; a new message lifts that.
    click(&fake, cx, "side-stop");
    fake.wait(cx, |ws| !ws.thread_busy(&side));
    fake.how("say");
    fake.act(cx, |ws, w, cx| {
        let input = ws.side_boxes[&side].input.clone();
        input.update(cx, |state, cx| state.set_value("three", w, cx));
        ws.send_side_box(&side, w, cx);
    });
    fake.wait(cx, |ws| !ws.thread_busy(&side) && !ws.queue.has(&side));
    let said: Vec<_> = fake.workspace.read_with(cx, |ws, _| {
        (ws.engine.store().list_items(&side).unwrap().into_iter())
            .filter(|item| item.run_id.is_some() && item.kind == ItemKind::UserMessage)
            .map(|item| item.text)
            .collect()
    });
    assert_eq!(said, ["one", "three", "two"]);
}

#[gpui_kit::test]
fn what_a_held_side_chat_was_to_get_can_be_sent_from_its_tab(cx: &mut TestAppContext) {
    let fake = started(cx);
    fake.how("slow");
    fake.act(cx, |ws, w, cx| ws.slash_btw("one", w, cx));
    let side = shown(&fake, cx);
    fake.wait(cx, |_| fake.prompts().len() == 2);
    fake.act(cx, |ws, w, cx| {
        ws.settings.queue_follow_ups = true;
        ws.say_in_side_chat(&side, TurnMessage::Typed("two".into()), w, cx);
    });
    click(&fake, cx, "side-stop");
    fake.wait(cx, |ws| !ws.thread_busy(&side));
    fake.how("say");
    let waiting = fake.workspace.read_with(cx, |ws, _| {
        assert!(ws.queue.is_paused(&side));
        ws.queue.for_thread(&side).next().unwrap().id
    });
    draw(&fake, cx);
    cx.update_window(fake.frame, |_, w, app| {
        w.click(("popout-send-queued", waiting), app)
    })
    .unwrap();
    fake.wait(cx, |ws| !ws.thread_busy(&side) && !ws.queue.has(&side));
    assert_eq!(fake.prompts().len(), 3);
}

#[gpui_kit::test]
fn a_side_chat_asks_for_permission_in_its_own_tab(cx: &mut TestAppContext) {
    // An agent that asks before it runs something, and waits.
    let asks = AGENT
        .replace(
            "say) said='Done.' ;;",
            r#"say) said='Done.' ;;
    ask) printf '{"jsonrpc":"2.0","id":99,"method":"session/request_permission","params":{"sessionId":"s1","toolCall":{"toolCallId":"t1","title":"Run tests","kind":"execute"},"options":[{"optionId":"yes","name":"Allow","kind":"allow_once"}]}}\n' ;;"#,
        )
        .replace(r#"[ "$how" = slow ] ||"#, r#"[ "$how" = slow ] || [ "$how" = ask ] ||"#);
    let fake = start(cx, &asks);
    fake.how("ask");
    fake.act(cx, |ws, w, cx| ws.slash_btw("run it", w, cx));
    let side = shown(&fake, cx);
    fake.wait(cx, |ws| ws.split_state(&side) == (true, true));
    click(&fake, cx, "permission-yes");
    fake.wait(cx, |_| !fake.answers().is_empty());
    assert!(
        fake.answers()[0].contains("\"yes\""),
        "{:?}",
        fake.answers()
    );
    fake.workspace.read_with(cx, |ws, _| {
        assert_eq!(ws.split_state(&side), (true, false));
    });
}

#[gpui_kit::test]
fn the_parent_alone_speaks_for_its_side_chats(cx: &mut TestAppContext) {
    let fake = started(cx);
    fake.how("slow");
    fake.act(cx, |ws, w, cx| ws.slash_btw("a slow one", w, cx));
    let side = shown(&fake, cx);
    fake.wait(cx, |_| fake.prompts().len() == 2);
    fake.act(cx, |ws, _, cx| {
        let listed: Vec<_> = (ws.projects.iter().flat_map(|entry| &entry.threads))
            .map(|thread| thread.id.clone())
            .collect();
        assert_eq!(listed, std::slice::from_ref(&fake.thread));
        let parent = listed[0].clone();
        let row = ws.row_status(&ws.projects[0].threads[0], now_ms(), cx);
        assert_eq!(row.unwrap().label.as_ref(), "Working");
        assert_eq!(ws.side_activity(&parent), Some(TabActivity::Running));
    });
    // Listed in the details card, and opened from there.
    fake.act(cx, |ws, w, cx| {
        let tab = ws.surface().unwrap();
        ws.close_surface(tab, w, cx);
        ws.settings.open_side_threads_in_main = false;
    });
    let row = SharedString::from(format!("side-chat-row-{side}"));
    fake.act(cx, |ws, _, cx| {
        ws.settings.show_details = true;
        ws.details_over_chat = true;
        cx.notify();
    });
    draw(&fake, cx);
    cx.update_window(fake.frame, |_, w, app| w.click(row, app))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(shown(&fake, cx), side);
    click(&fake, cx, "side-stop");
    fake.wait(cx, |ws| !ws.thread_busy(&side));
}

#[gpui_kit::test]
fn the_parent_can_mention_a_side_chat_something_was_said_in(cx: &mut TestAppContext) {
    let fake = started(cx);
    let offered = |cx: &mut TestAppContext, query: &str| {
        fake.workspace.read_with(cx, |ws, _| {
            (ws.chat_rows(None, query).into_iter())
                .map(|row| row.label)
                .collect::<Vec<_>>()
        })
    };
    fake.act(cx, |ws, w, cx| ws.new_side_chat(w, cx));
    assert!(offered(cx, "new").is_empty(), "nothing to quote yet");
    fake.act(cx, |ws, w, cx| ws.slash_btw("about ropes", w, cx));
    fake.wait(cx, |_| fake.prompts().len() == 2);
    let side = shown(&fake, cx);
    fake.wait(cx, |ws| !ws.thread_busy(&side));
    assert_eq!(offered(cx, "ropes"), ["about ropes"]);
}

#[gpui_kit::test]
fn a_side_chat_goes_when_deleted_and_with_its_chat(cx: &mut TestAppContext) {
    let fake = started(cx);
    let ask = |cx: &mut TestAppContext| {
        fake.act(cx, |ws, w, cx| ws.slash_btw("why?", w, cx));
        let side = shown(&fake, cx);
        fake.wait(cx, |ws| !ws.thread_busy(&side));
        side
    };
    // Its own delete button, not asking.
    let side = ask(cx);
    fake.act(cx, |ws, _, _| ws.settings.confirm_delete = false);
    click(&fake, cx, "side-delete");
    fake.wait(cx, |ws| ws.side_chat(&side).is_none());
    fake.workspace.read_with(cx, |ws, _| {
        assert!(ws.engine.store().get_thread(&side).unwrap().is_none());
        assert!(!ws.side_boxes.contains_key(&side) && !ws.tab_panes.contains_key(&side));
        assert!(ws.right.tabs[&fake.thread].threads.is_empty());
    });

    // Archived with its chat, and nothing of it left on screen; back with it.
    let side = ask(cx);
    fake.act(cx, |ws, w, cx| {
        ws.remove_thread(fake.thread.clone(), false, w, cx)
    });
    fake.wait(cx, |ws| ws.side_chat(&side).is_none());
    fake.workspace.read_with(cx, |ws, _| {
        assert!(!ws.side_boxes.contains_key(&side));
    });
    fake.act(cx, |ws, _, cx| ws.restore_thread(&fake.thread, cx));
    fake.wait(cx, |ws| ws.side_chat(&side).is_some());

    fake.act(cx, |ws, w, cx| {
        ws.remove_thread(fake.thread.clone(), true, w, cx)
    });
    fake.wait(cx, |ws| ws.side_chat(&side).is_none());
    fake.workspace.read_with(cx, |ws, _| {
        assert!(ws.engine.store().get_thread(&side).unwrap().is_none());
    });
}

#[gpui_kit::test]
fn settings_can_open_side_chats_in_the_main_view(cx: &mut TestAppContext) {
    let fake = started(cx);
    fake.act(cx, |ws, w, cx| {
        ws.settings.open_side_threads_in_main = true;
        ws.composer
            .update(cx, |state, cx| state.set_value("/btw why?", w, cx));
        ws.submit(w, cx);
    });
    fake.wait(cx, |_| fake.prompts().len() == 2);
    let side = sides(&fake, cx)[0].id.clone();
    assert_eq!(fake.open_thread_id(cx), side);
    fake.wait(cx, |ws| !ws.thread_busy(&side));
    // Nothing of the command is left in either message box.
    fake.act(cx, |ws, w, cx| {
        assert_eq!(ws.composer.read(cx).value(), "");
        ws.open_thread(&fake.thread, w, cx);
        assert_eq!(ws.composer.read(cx).value(), "");
    });
}
