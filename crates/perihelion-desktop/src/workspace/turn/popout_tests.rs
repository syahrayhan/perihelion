//! Working in a chat's own window while the main window shows another chat.

use super::option_tests;
use super::prompt_tests::{AGENT, Fake};
use super::question_tests;
use super::send_tests;
use super::*;
use crate::review_comment::ReviewComment;
use crate::workspace::drafts::ComposerDraft;
use crate::workspace::multi_model::ModelPick;
use crate::workspace::references::ChatReference;
use crate::workspace::reply::ReplyDraft;
use crate::workspace::terminal_context::TerminalExcerpt;
use gpui_kit::test::{TestEventExt as _, TestWindowExt as _};
use gpui_kit::{AnyWindowHandle, TestAppContext};
use perihelion_core::ReplyContext;
use perihelion_engine::Steer;

/// An agent that asks for permission on each prompt and ends the turn once answered.
const ASKS: &str = r#"while IFS= read -r line; do
printf '%s\n' "$line" >> "$0"
id=${line#*\"id\":}; id=${id%%[!0-9]*}
reply() { printf '{"jsonrpc":"2.0","id":%s,%s}\n' "$id" "$1"; }
case "$line" in
*'"method":"initialize"'*) reply '"result":{"protocolVersion":1,"agentCapabilities":{}}' ;;
*'"method":"session/new"'*) reply '"result":{"sessionId":"s1"}' ;;
*'"method":"session/prompt"'*) turn=$id
  printf '%s\n' '{"jsonrpc":"2.0","id":99,"method":"session/request_permission","params":{"sessionId":"s1","toolCall":{"toolCallId":"t1","title":"Run it","kind":"execute"},"options":[{"optionId":"allow","name":"Allow","kind":"allow_once"},{"optionId":"reject","name":"Reject","kind":"reject_once"}]}}' ;;
*'"id":99,'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$turn" ;;
*'"method":"session/cancel"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"cancelled"}}\n' "$turn" ;;
esac
done"#;

/// The window of the fake's chat, popped out while the main window goes on to
/// another chat.
fn popped(cx: &mut TestAppContext, script: &str) -> (Fake, AnyWindowHandle, ThreadId) {
    let fake = Fake::with_agent(cx, script);
    cx.update(crate::workspace::init);
    fake.act(cx, |ws, _, cx| {
        ws.settings.thread_popout_windows = true;
        ws.settings.queue_follow_ups = true;
        ws.agent_ix = (ws.agents.iter())
            .position(|a| a.provider == fake.choice.provider)
            .unwrap();
        ws.pop_out(&fake.thread, cx);
    });
    let other = fake.workspace.read_with(cx, |ws, _| {
        let project = &ws.open.as_ref().unwrap().project.id;
        ws.engine
            .create_thread(project, "Other", Isolation::ProjectRoot)
            .unwrap()
            .id
    });
    fake.act(cx, |ws, w, cx| {
        ws.reload_projects();
        ws.open_thread(&other, w, cx);
    });
    let window = cx
        .windows()
        .into_iter()
        .find(|window| *window != fake.frame)
        .unwrap();
    // Nothing sent from the window may reach an agent of this machine.
    assert_fake_agent(&fake, cx);
    (fake, window, other)
}

fn assert_fake_agent(fake: &Fake, cx: &mut TestAppContext) {
    fake.workspace.read_with(cx, |ws, _| {
        let thread = ws.popped_thread(&fake.thread).unwrap();
        let (choice, _) = ws.popped_pick(&thread).unwrap();
        assert_eq!(choice.provider, fake.choice.provider);
    });
}

fn found(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) -> bool {
    cx.update_window(window, |_, window, app| {
        window.render_frame(app);
        window.try_find(id).is_some()
    })
    .unwrap()
}

/// Types `text` in the popped window's box and presses `keys`.
fn write(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str, keys: &str) {
    cx.update_window(window, |_, window, app| {
        window.render_frame(app);
        window.input(text, app);
        window.render_frame(app);
        if !keys.is_empty() {
            window.press(keys, app);
        }
    })
    .unwrap();
    cx.run_until_parked();
}

fn click(cx: &mut TestAppContext, window: AnyWindowHandle, id: impl Into<gpui_kit::ElementId>) {
    let id = id.into();
    cx.update_window(window, |_, window, app| {
        window.render_frame(app);
        window.click(id, app);
    })
    .unwrap();
    cx.run_until_parked();
}

fn draft(fake: &Fake, cx: &mut TestAppContext) -> String {
    fake.workspace.read_with(cx, |ws, _| {
        (ws.drafts.get(&fake.thread)).map_or_else(String::new, |draft| draft.text.clone())
    })
}

/// Once a slow agent has read the cancellation, lets it answer the next prompt.
fn answer_next(fake: &Fake, cx: &mut TestAppContext) {
    fake.wait(cx, |_| fake.requests("session/cancel").len() == 1);
    std::thread::sleep(std::time::Duration::from_millis(300));
    fake.how("say");
}

#[gpui_kit::test]
fn what_is_typed_moves_with_the_chat_and_back(cx: &mut TestAppContext) {
    let fake = Fake::new(cx);
    cx.update(crate::workspace::init);
    fake.act(cx, |ws, w, cx| {
        ws.settings.thread_popout_windows = true;
        ws.settings.recover_composer_drafts = true;
        ws.engine
            .update_settings(|settings| settings.recover_composer_drafts = true)
            .unwrap();
        ws.composer
            .update(cx, |state, cx| state.set_value("half a thought", w, cx));
        ws.pop_out(&fake.thread, cx);
    });
    let window = cx
        .windows()
        .into_iter()
        .find(|window| *window != fake.frame)
        .unwrap();
    fake.act(cx, |ws, _, cx| {
        assert_eq!(ws.composer.read(cx).value().as_ref(), "");
    });
    assert_eq!(draft(&fake, cx), "half a thought");
    // Saving the main window's empty box does not wipe it.
    fake.act(cx, |ws, _, cx| ws.flush_composer_draft(cx));
    let saved = |fake: &Fake, cx: &mut TestAppContext| {
        fake.workspace.read_with(cx, |ws, _| {
            ws.restore_composer_draft(&fake.thread, &[]).text
        })
    };
    assert_eq!(saved(&fake, cx), "half a thought");
    write(cx, window, ", finished", "");
    assert_eq!(draft(&fake, cx), "half a thought, finished");
    fake.act(cx, |ws, _, cx| ws.return_popout(&fake.thread, cx));
    fake.act(cx, |ws, _, cx| {
        assert_eq!(
            ws.composer.read(cx).value().as_ref(),
            "half a thought, finished"
        );
        assert!(!ws.drafts.contains_key(&fake.thread));
    });
    assert_eq!(cx.windows().len(), 1);
    // Closing the window gives it back too.
    fake.act(cx, |ws, _, cx| ws.pop_out(&fake.thread, cx));
    let window = cx
        .windows()
        .into_iter()
        .find(|window| *window != fake.frame)
        .unwrap();
    write(cx, window, " again", "");
    cx.update_window(window, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    fake.act(cx, |ws, _, cx| {
        assert_eq!(
            ws.composer.read(cx).value().as_ref(),
            "half a thought, finished again"
        );
    });
}

#[gpui_kit::test]
fn a_message_goes_to_the_chat_of_its_window_once(cx: &mut TestAppContext) {
    let (fake, window, other) = popped(cx, AGENT);
    write(cx, window, "for the popped chat", "enter");
    cx.update_window(window, |_, window, app| window.press("enter", app))
        .unwrap();
    fake.wait(cx, |ws| fake.idle(ws) && !fake.prompts().is_empty());
    assert_eq!(fake.prompts().len(), 1);
    assert!(fake.prompts()[0].contains("for the popped chat"));
    assert_eq!(draft(&fake, cx), "");
    fake.act(cx, |ws, _, cx| {
        assert_eq!(ws.open.as_ref().unwrap().thread.id, other);
        assert!(ws.open.as_ref().unwrap().items.is_empty());
        assert_eq!(ws.composer.read(cx).value().as_ref(), "");
        let said = ws.engine.thread_view(&fake.thread).unwrap().items;
        assert!(said.iter().any(|item| item.text == "for the popped chat"));
    });
    // What is left typed comes back with the chat.
    write(cx, window, "not sent yet", "");
    fake.act(cx, |ws, _, cx| ws.return_popout(&fake.thread, cx));
    fake.act(cx, |ws, _, cx| {
        assert_eq!(ws.open.as_ref().unwrap().thread.id, fake.thread);
        assert_eq!(ws.composer.read(cx).value().as_ref(), "not sent yet");
    });
}

#[gpui_kit::test]
fn escape_stops_and_app_keys_act_in_the_main_window(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    fake.how("hang");
    write(cx, window, "first", "enter");
    fake.wait(cx, |_| fake.prompts().len() == 1);
    write(cx, window, "", "escape");
    fake.wait(cx, |_| fake.requests("session/cancel").len() == 1);
    let main = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    write(cx, window, "", &format!("{main}-k"));
    fake.wait(cx, |ws| ws.palette.is_some());
    write(cx, window, "", crate::keybindings::quit_key());
    fake.wait(cx, |ws| ws.quit_keys.hint.is_some());
}

#[gpui_kit::test]
fn a_chats_agent_is_never_swapped_for_another(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    let gone = ChatModelChoice {
        agent_id: "removed-agent".into(),
        model: None,
        options: Default::default(),
    };
    fake.act(cx, |ws, _, cx| {
        ws.keep_chat_pick(fake.thread.clone(), gone);
        cx.notify();
    });
    write(cx, window, "for that agent only", "enter");
    assert!(fake.prompts().is_empty());
    assert_eq!(draft(&fake, cx), "for that agent only");
}

/// What the main window puts in a message goes to the popped chat it shows.
#[gpui_kit::test]
fn text_added_in_the_main_window_reaches_the_popped_chat(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    fake.act(cx, |ws, w, cx| ws.open_thread(&fake.thread, w, cx));
    write(cx, window, "see this", "");
    fake.act(cx, |ws, w, cx| ws.add_to_composer("$ make", w, cx));
    assert_eq!(draft(&fake, cx), "see this\n\n$ make");
    fake.act(cx, |ws, _, cx| {
        assert_eq!(ws.composer.read(cx).value().as_ref(), "");
    });
    fake.act(cx, |ws, w, cx| ws.mention_file("src/a.rs", w, cx));
    assert!(draft(&fake, cx).contains("src/a.rs"));
}

#[gpui_kit::test]
fn the_send_shortcut_changes_in_an_open_window(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    fake.act(cx, |ws, _, cx| {
        ws.settings.send_shortcut = SendShortcut::CmdEnter;
        cx.notify();
    });
    write(cx, window, "one", "enter");
    write(cx, window, "two", "");
    assert!(fake.prompts().is_empty());
    assert_eq!(draft(&fake, cx), "one\ntwo");
}

#[gpui_kit::test]
fn escape_in_the_main_window_leaves_a_popped_chats_turn(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    fake.how("hang");
    write(cx, window, "first", "enter");
    fake.wait(cx, |_| fake.prompts().len() == 1);
    fake.act(cx, |ws, w, cx| {
        ws.open_thread(&fake.thread, w, cx);
        ws.focus_handle.focus(w, cx);
    });
    write(cx, fake.frame, "", "escape");
    assert_eq!(cancels(&fake, cx), 0);
}

#[gpui_kit::test]
fn a_running_turn_queues_what_is_sent_and_stops_from_its_window(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    fake.how("hang");
    write(cx, window, "first", "enter");
    fake.wait(cx, |_| fake.prompts().len() == 1);
    write(cx, window, "second", "enter");
    fake.wait(cx, |ws| ws.queue.has(&fake.thread));
    assert_eq!(fake.prompts().len(), 1);
    click(cx, window, "popout-stop");
    fake.wait(cx, |_| fake.requests("session/cancel").len() == 1);
    fake.workspace.read_with(cx, |ws, _| {
        assert!(ws.queue.is_paused(&fake.thread), "Stop holds what waits");
    });
}

#[gpui_kit::test]
fn a_queued_message_of_a_popped_chat_goes_when_its_turn_ends(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    fake.how("slow");
    write(cx, window, "first", "enter");
    fake.wait(cx, |_| fake.prompts().len() == 1);
    write(cx, window, "second", "enter");
    fake.act(cx, |ws, _, cx| ws.cancel_chat_turn(&fake.thread, cx));
    answer_next(&fake, cx);
    fake.wait(cx, |ws| fake.prompts().len() == 2 && fake.idle(ws));
    assert!(fake.prompts()[1].contains("second"));
}

#[gpui_kit::test]
fn where_follow_ups_steer_a_message_stops_the_turn_and_goes(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    fake.act(cx, |ws, _, _| ws.settings.queue_follow_ups = false);
    fake.how("slow");
    write(cx, window, "first", "enter");
    fake.wait(cx, |_| fake.prompts().len() == 1);
    write(cx, window, "second", "enter");
    answer_next(&fake, cx);
    fake.wait(cx, |ws| fake.prompts().len() == 2 && fake.idle(ws));
    assert_eq!(fake.requests("session/cancel").len(), 1);
    assert!(fake.prompts()[1].contains("second"));
}

#[gpui_kit::test]
fn a_permission_is_answered_in_the_window_once(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, ASKS);
    write(cx, window, "go", "enter");
    fake.wait(cx, |ws| ws.live.values().any(|l| l.permission().is_some()));
    let request = fake.workspace.read_with(cx, |ws, _| {
        let mut asked = ws.live.values().filter_map(Live::permission);
        asked.next().unwrap().request_id
    });
    click(cx, window, "permission-allow");
    // A second press that raced the first one finds nothing to answer.
    fake.act(cx, |ws, _, cx| {
        ws.answer_popped(&fake.thread, &request, Some("allow".into()), cx)
    });
    fake.wait(cx, |ws| fake.idle(ws));
    assert_eq!(fake.answers().len(), 1);
    assert!(fake.answers()[0].contains("allow"));
}

#[gpui_kit::test]
fn the_main_window_says_where_a_popped_chat_is(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    fake.act(cx, |ws, w, cx| ws.open_thread(&fake.thread, w, cx));
    cx.update_window(fake.frame, |_, window, app| {
        window.render_frame(app);
        assert!(window.try_find("popped-bring-back").is_some());
        assert!(window.try_find("composer").is_none(), "one box only");
    })
    .unwrap();
    click(cx, fake.frame, "popped-bring-back");
    cx.update_window(fake.frame, |_, window, app| {
        window.render_frame(app);
        assert!(window.try_find("composer").is_some());
    })
    .unwrap();
    assert!(!cx.windows().contains(&window));
}

#[gpui_kit::test]
fn a_question_is_answered_in_the_window(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, question_tests::ASKS);
    write(cx, window, "go", "enter");
    fake.wait(cx, |ws| !ws.cards.is_empty());
    click(cx, window, "question-option-0");
    // One choice goes on by itself to the second question.
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(250));
    cx.run_until_parked();
    click(cx, window, "question-submit");
    fake.wait(cx, |ws| ws.cards.is_empty() && fake.idle(ws));
    let sent = fake.answers();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].contains("\"store\":\"r\""), "{sent:?}");
}

#[gpui_kit::test]
fn what_is_picked_in_the_window_is_for_its_chat_alone(cx: &mut TestAppContext) {
    let (fake, _, other) = popped(cx, AGENT);
    let before = fake.workspace.read_with(cx, |ws, _| {
        (ws.agent_ix, ws.engine.chat_runtime_mode(&other))
    });
    fake.act(cx, |ws, _, cx| {
        ws.popped_model(&fake.thread, "m2".into(), cx);
        ws.popped_permissions(&fake.thread, RuntimeMode::FullAccess, cx);
        ws.popped_plan_mode(&fake.thread, InteractionMode::Plan, cx);
    });
    fake.workspace.read_with(cx, |ws, _| {
        let pick = ws.saved_chat_pick(&fake.thread).unwrap();
        assert_eq!(pick.model.as_deref(), Some("m2"));
        assert_eq!(
            ws.engine.chat_runtime_mode(&fake.thread),
            RuntimeMode::FullAccess
        );
        assert_eq!(ws.interaction_for(&fake.thread), InteractionMode::Plan);
        assert_eq!(ws.interaction_for(&other), InteractionMode::Default);
        assert!(ws.saved_chat_pick(&other).is_none());
        assert_eq!((ws.agent_ix, ws.engine.chat_runtime_mode(&other)), before);
    });
}

#[gpui_kit::test]
fn building_a_plan_sends_it_with_the_notes_typed(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    fake.act(cx, |ws, _, cx| {
        ws.popped_plan_mode(&fake.thread, InteractionMode::Plan, cx)
    });
    write(cx, window, "skip the docs", "");
    fake.act(cx, |ws, w, cx| ws.build_popped_plan(&fake.thread, w, cx));
    fake.wait(cx, |ws| fake.idle(ws) && !fake.prompts().is_empty());
    assert!(fake.prompts()[0].contains("implement the plan"));
    assert!(fake.prompts()[0].contains("skip the docs"));
    fake.workspace.read_with(cx, |ws, _| {
        assert_eq!(ws.interaction_for(&fake.thread), InteractionMode::Default);
    });
}

#[gpui_kit::test]
fn a_paste_goes_to_the_chat_of_its_window_and_keys_are_refused(cx: &mut TestAppContext) {
    let (fake, _, other) = popped(cx, AGENT);
    let key = format!("ghp_{}", "aZQ7".repeat(9));
    fake.act(cx, |ws, _, cx| {
        let key = gpui_kit::ClipboardItem::new_string(key);
        assert!(ws.paste_popped(&fake.thread, &key, "", cx));
        assert!(ws.popouts[&fake.thread].error.is_some());
        let image = gpui_kit::Image::from_bytes(gpui_kit::ImageFormat::Png, b"not really".to_vec());
        let image = gpui_kit::ClipboardItem::new_image(&image);
        assert!(ws.paste_popped(&fake.thread, &image, "", cx));
    });
    fake.wait(cx, |ws| {
        (ws.drafts.get(&fake.thread)).is_some_and(|draft| draft.files.len() == 1)
    });
    assert_eq!(draft(&fake, cx), "", "the key is in no draft");
    fake.workspace.read_with(cx, |ws, cx| {
        assert!(!ws.drafts.contains_key(&other));
        assert_eq!(ws.composer.read(cx).value().as_ref(), "");
    });
}

/// What the main window adds to a popped chat it shows: a review comment, a
/// screenshot or recording, a terminal excerpt and a comment still being typed.
fn add_in_main(fake: &Fake, cx: &mut TestAppContext) {
    fake.act(cx, |ws, w, cx| {
        ws.open_thread(&fake.thread, w, cx);
        let comment = |text| ReviewComment::on_file("a.rs", "one", 1, 1, text).unwrap();
        let said = comment("a finished comment");
        ws.review_comments.update(cx, |list, _| list.push(said));
        std::fs::write(fake.folder.path().join("shot.png"), "png").unwrap();
        ws.attached_files.push("shot.png".into());
        ws.attached_references
            .push(ChatReference::terminal(TerminalExcerpt {
                name: "Shell 1".into(),
                line_start: 1,
                line_end: 1,
                text: "boom".into(),
            }));
        let typed = comment("half a comment");
        ws.file_box
            .update(cx, |b, cx| b.set_draft(Some(typed), w, cx));
    });
}

fn has_all_that_was_added(draft: &ComposerDraft) {
    assert_eq!(draft.text, "typed in the window");
    assert_eq!(draft.files, ["shot.png"]);
    assert_eq!(draft.references.len(), 1);
    assert_eq!(draft.comments.len(), 1);
    assert_eq!(draft.boxes.len(), 1);
    assert_eq!(draft.boxes[0].text, "half a comment");
}

/// Brings the chat back with `back` and finds everything in the composer.
fn brought_back_whole(
    cx: &mut TestAppContext,
    back: impl FnOnce(&Fake, AnyWindowHandle, &mut TestAppContext),
) {
    let (fake, window, _) = popped(cx, AGENT);
    write(cx, window, "typed in the window", "");
    add_in_main(&fake, cx);
    back(&fake, window, cx);
    fake.act(cx, |ws, _, cx| {
        has_all_that_was_added(&ws.current_draft(cx))
    });
}

#[gpui_kit::test]
fn what_the_main_window_added_comes_back_with_the_chat(cx: &mut TestAppContext) {
    brought_back_whole(cx, |fake, _, cx| {
        fake.act(cx, |ws, _, cx| ws.return_popout(&fake.thread, cx));
    });
}

#[gpui_kit::test]
fn closing_the_window_keeps_what_the_main_window_added(cx: &mut TestAppContext) {
    brought_back_whole(cx, |_, window, cx| {
        cx.update_window(window, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
    });
}

#[gpui_kit::test]
fn a_quit_keeps_what_the_main_window_added(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    fake.act(cx, |ws, _, _| {
        ws.settings.recover_composer_drafts = true;
        ws.engine
            .update_settings(|settings| settings.recover_composer_drafts = true)
            .unwrap();
    });
    write(cx, window, "typed in the window", "");
    add_in_main(&fake, cx);
    fake.act(cx, |ws, _, cx| {
        ws.flush_composer_draft(cx);
        has_all_that_was_added(&ws.restore_composer_draft(&fake.thread, &[]));
    });
}

#[gpui_kit::test]
fn what_the_main_window_added_goes_with_a_send_from_the_window(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    add_in_main(&fake, cx);
    write(cx, window, "typed in the window", "enter");
    fake.wait(cx, |ws| fake.idle(ws) && !fake.prompts().is_empty());
    let sent = &fake.prompts()[0];
    for part in [
        "typed in the window",
        "a finished comment",
        "shot.png",
        "boom",
    ] {
        assert!(sent.contains(part), "{part}: {sent}");
    }
    // The comment still being typed waits in its box.
    assert!(!sent.contains("half a comment"));
    fake.act(cx, |ws, _, cx| ws.return_popout(&fake.thread, cx));
    fake.act(cx, |ws, _, cx| {
        let draft = ws.current_draft(cx);
        assert_eq!(draft.boxes[0].text, "half a comment");
        assert!(draft.text.is_empty() && draft.files.is_empty());
    });
}

fn keep_drafts(fake: &Fake, cx: &mut TestAppContext) {
    fake.act(cx, |ws, _, _| {
        ws.settings.recover_composer_drafts = true;
        ws.engine
            .update_settings(|settings| settings.recover_composer_drafts = true)
            .unwrap();
    });
}

fn saved(fake: &Fake, cx: &mut TestAppContext) -> ComposerDraft {
    fake.workspace
        .read_with(cx, |ws, _| ws.restore_composer_draft(&fake.thread, &[]))
}

/// Closed before the save that typing schedules has run.
#[gpui_kit::test]
fn what_was_just_typed_is_saved_as_the_window_closes(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    keep_drafts(&fake, cx);
    write(cx, window, "typed just now", "");
    cx.update_window(window, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    assert_eq!(saved(&fake, cx).text, "typed just now");
}

#[gpui_kit::test]
fn a_window_that_goes_with_its_chat_saves_the_draft(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    keep_drafts(&fake, cx);
    write(cx, window, "typed just now", "");
    fake.act(cx, |ws, w, cx| {
        ws.drop_popouts(|gone| *gone == fake.thread, w, cx)
    });
    assert_eq!(saved(&fake, cx).text, "typed just now");
}

#[gpui_kit::test]
fn a_window_that_goes_while_shown_keeps_both_boxes(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    keep_drafts(&fake, cx);
    write(cx, window, "typed in the window", "");
    add_in_main(&fake, cx);
    fake.act(cx, |ws, w, cx| {
        ws.drop_popouts(|gone| *gone == fake.thread, w, cx);
        // As removing the chat leaves it.
        ws.park_open_draft(cx);
    });
    has_all_that_was_added(&saved(&fake, cx));
}

/// Plan mode set in the window, then the chat brought back with `back`.
fn brought_back_in_plan_mode(
    cx: &mut TestAppContext,
    back: impl FnOnce(&Fake, AnyWindowHandle, &ThreadId, &mut TestAppContext),
) {
    let (fake, window, other) = popped(cx, AGENT);
    fake.act(cx, |ws, _, cx| {
        ws.popped_plan_mode(&fake.thread, InteractionMode::Plan, cx)
    });
    back(&fake, window, &other, cx);
    let mode = |thread: &ThreadId, cx: &mut TestAppContext| {
        fake.act(cx, |ws, w, cx| ws.open_thread(thread, w, cx));
        fake.workspace.read_with(cx, |ws, _| {
            (ws.interaction_mode, ws.interaction_for(thread))
        })
    };
    let plan = (InteractionMode::Plan, InteractionMode::Plan);
    let not = (InteractionMode::Default, InteractionMode::Default);
    assert_eq!(mode(&fake.thread, cx), plan);
    assert_eq!(mode(&other, cx), not, "the other chat is left alone");
    assert_eq!(mode(&fake.thread, cx), plan, "it stays with its chat");
    fake.act(cx, |ws, _, cx| {
        ws.set_interaction_mode(InteractionMode::Default, cx)
    });
    assert_eq!(mode(&other, cx), not);
    assert_eq!(mode(&fake.thread, cx), not, "until it is set here");
}

#[gpui_kit::test]
fn plan_mode_comes_back_with_a_chat_that_is_not_shown(cx: &mut TestAppContext) {
    brought_back_in_plan_mode(cx, |fake, _, _, cx| {
        fake.act(cx, |ws, _, cx| ws.return_popout(&fake.thread, cx));
    });
}

#[gpui_kit::test]
fn plan_mode_comes_back_with_the_chat_the_main_window_shows(cx: &mut TestAppContext) {
    brought_back_in_plan_mode(cx, |fake, window, _, cx| {
        fake.act(cx, |ws, w, cx| ws.open_thread(&fake.thread, w, cx));
        fake.workspace.read_with(cx, |ws, _| {
            assert_eq!(ws.interaction_mode, InteractionMode::Plan);
        });
        cx.update_window(window, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
    });
}

#[gpui_kit::test]
fn plan_mode_stays_with_a_chat_whose_window_went_with_it(cx: &mut TestAppContext) {
    brought_back_in_plan_mode(cx, |fake, _, _, cx| {
        fake.act(cx, |ws, w, cx| {
            ws.drop_popouts(|gone| *gone == fake.thread, w, cx)
        });
    });
}

/// A turn of the popped chat that runs while the main window shows another.
fn running(cx: &mut TestAppContext) -> Fake {
    let (fake, window, _) = popped(cx, AGENT);
    fake.how("hang");
    write(cx, window, "first", "enter");
    fake.wait(cx, |ws| {
        !fake.prompts().is_empty() && ws.live.values().any(|l| l.session_config.is_some())
    });
    fake
}

#[gpui_kit::test]
fn plan_mode_set_in_the_window_reaches_its_running_turn(cx: &mut TestAppContext) {
    let fake = running(cx);
    let before = fake.requests("session/set_mode").len();
    fake.act(cx, |ws, _, cx| {
        ws.popped_plan_mode(&fake.thread, InteractionMode::Plan, cx)
    });
    fake.wait(cx, |_| fake.requests("session/set_mode").len() > before);
    assert!(
        fake.requests("session/set_mode")
            .last()
            .unwrap()
            .contains("plan")
    );
}

#[gpui_kit::test]
fn the_window_says_that_a_reply_keeps_full_access(cx: &mut TestAppContext) {
    let fake = running(cx);
    fake.act(cx, |ws, _, cx| {
        for live in ws.live.values_mut() {
            live.provider = "opencode".into();
        }
        ws.popped_permissions(&fake.thread, RuntimeMode::ApprovalRequired, cx);
        let said = ws.popouts[&fake.thread].error.clone();
        let said = said.expect("said in the window");
        assert!(said.contains("keeps Full access"), "{said}");
    });
}

fn cancels_after_escape(fake: &Fake, window: AnyWindowHandle, cx: &mut TestAppContext) -> usize {
    write(cx, window, "", "escape");
    cancels(fake, cx)
}

#[gpui_kit::test]
fn escape_leaves_the_turn_alone_while_the_box_has_text(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    fake.how("hang");
    write(cx, window, "first", "enter");
    fake.wait(cx, |_| fake.prompts().len() == 1);
    write(cx, window, "x", "");
    assert_eq!(cancels_after_escape(&fake, window, cx), 0);
    write(cx, window, "", "backspace");
    write(cx, window, "", "escape");
    fake.wait(cx, |_| fake.requests("session/cancel").len() == 1);
}

fn toggle_panel(fake: &Fake, cx: &mut TestAppContext, window: AnyWindowHandle) {
    fake.act(cx, |ws, _, cx| {
        ws.popped_toggle_panel(&fake.thread, cx);
        // Over the chat, whatever the window's width.
        if let Some(tabs) = ws.right.tabs.get_mut(&fake.thread) {
            tabs.maximized = tabs.open;
        }
    });
    found(cx, window, "popout-panel");
    cx.run_until_parked();
}

#[gpui_kit::test]
fn the_box_has_the_keyboard_again_once_the_panel_is_gone(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    fake.how("hang");
    write(cx, window, "first", "enter");
    fake.wait(cx, |_| fake.prompts().len() == 1);
    write(cx, window, "half a ", "");
    toggle_panel(&fake, cx, window);
    write(cx, window, "lost", "");
    toggle_panel(&fake, cx, window);
    write(cx, window, "sentence", "");
    assert_eq!(draft(&fake, cx), "half a sentence");
    assert_eq!(cancels_after_escape(&fake, window, cx), 0);
}

/// Adds a comment in the panel beside the chat with Enter: its box closes.
fn add_a_comment(fake: &Fake, window: AnyWindowHandle, cx: &mut TestAppContext) {
    fake.act(cx, |ws, _, cx| {
        let file = ws.draft_workdir(&fake.thread).unwrap().join("a.rs");
        std::fs::write(&file, "one\ntwo\n").unwrap();
        ws.popped_open_file(&fake.thread, &file, true, cx);
    });
    cx.simulate_window_resize(window, gpui_kit::size(px(1200.), px(800.)));
    assert!(found(cx, window, "popout-panel"));
    cx.update_window(window, |_, w, app| {
        let ws = fake.workspace.read(app);
        assert!(ws.popped_box_shown(&fake.thread, w), "beside the chat");
        let held = ws.popouts[&fake.thread].panel.as_ref().unwrap();
        let held = held.file_box.clone();
        let line = ReviewComment::file_anchor("a.rs", "one\ntwo\n", 1, 1);
        held.update(app, |held, cx| held.open(line, w, cx));
    })
    .unwrap();
    cx.run_until_parked();
    write(cx, window, "note", "enter");
    fake.workspace.read_with(cx, |ws, _| {
        assert_eq!(ws.drafts[&fake.thread].comments.len(), 1);
    });
}

/// A second Enter, meant for a comment that has just been added.
#[gpui_kit::test]
fn an_enter_after_a_comment_sends_nothing(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    write(cx, window, "half a thought", "");
    add_a_comment(&fake, window, cx);
    write(cx, window, "", "enter");
    assert!(fake.prompts().is_empty());
    assert_eq!(draft(&fake, cx), "half a thought");
}

#[gpui_kit::test]
fn a_question_takes_the_keyboard_from_the_box_and_gives_it_back(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, question_tests::ASKS);
    write(cx, window, "go", "enter");
    fake.wait(cx, |ws| !ws.cards.is_empty());
    found(cx, window, "question-stop");
    cx.run_until_parked();
    let writes = |cx: &mut TestAppContext| {
        cx.update_window(window, |_, w, app| {
            let ws = fake.workspace.read(app);
            ws.template_box(Some(&fake.thread), w).is_some()
        })
        .unwrap()
    };
    assert!(!writes(cx));
    // Escape is the card's, as in the main window.
    assert_eq!(cancels_after_escape(&fake, window, cx), 0);
    click(cx, window, "question-stop");
    fake.wait(cx, |ws| ws.cards.is_empty());
    found(cx, window, "question-stop");
    cx.run_until_parked();
    assert!(writes(cx));
    write(cx, window, "after", "");
    assert_eq!(draft(&fake, cx), "after");
}

#[gpui_kit::test]
fn a_question_popped_out_with_its_chat_gives_the_keyboard_to_the_box_there(
    cx: &mut TestAppContext,
) {
    let fake = question_tests::asked(cx);
    fake.act(cx, |ws, _, cx| {
        ws.settings.thread_popout_windows = true;
        ws.pop_out(&fake.thread, cx);
    });
    let window = (cx.windows().into_iter())
        .find(|window| *window != fake.frame)
        .unwrap();
    // Answered with the mouse.
    found(cx, window, "question-submit");
    cx.run_until_parked();
    click(cx, window, "question-option-0");
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(250));
    cx.run_until_parked();
    click(cx, window, "question-submit");
    fake.wait(cx, |ws| ws.cards.is_empty() && fake.idle(ws));
    found(cx, window, "question-submit");
    cx.run_until_parked();
    write(cx, window, "after", "");
    assert_eq!(draft(&fake, cx), "after");
}

#[gpui_kit::test]
fn a_question_right_after_a_comment_has_the_keyboard(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, question_tests::ASKS);
    write(cx, window, "go", "");
    add_a_comment(&fake, window, cx);
    fake.act(cx, |ws, w, cx| ws.send_popped(&fake.thread, false, w, cx));
    fake.wait(cx, |ws| !ws.cards.is_empty());
    found(cx, window, "question-stop");
    cx.run_until_parked();
    // Escape is the card's, and does not stop the turn that asks.
    assert_eq!(cancels_after_escape(&fake, window, cx), 0);
}

#[gpui_kit::test]
fn the_enter_of_an_answer_pressed_twice_sends_no_draft(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, question_tests::ASKS);
    write(cx, window, "go", "enter");
    fake.wait(cx, |ws| !ws.cards.is_empty());
    fake.act(cx, |ws, _, cx| {
        let draft = ws.drafts.entry(fake.thread.clone()).or_default();
        draft.text = "half a thought".into();
        cx.notify();
    });
    found(cx, window, "question-stop");
    click(cx, window, "question-option-0");
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(250));
    cx.run_until_parked();
    write(cx, window, "because", "enter");
    fake.wait(cx, |ws| ws.cards.is_empty() && fake.idle(ws));
    found(cx, window, "question-stop");
    cx.run_until_parked();
    write(cx, window, "", "enter");
    assert_eq!(fake.prompts().len(), 1, "{:?}", fake.prompts());
    // Held, the first repeat may come late.
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(600));
    cx.update_window(window, |_, window, app| window.key_down("enter", true, app))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(fake.prompts().len(), 1, "{:?}", fake.prompts());
    assert_eq!(draft(&fake, cx), "half a thought");
    // A break of the line begins no new wait.
    fake.act(cx, |ws, _, cx| ws.card_went(fake.thread.clone(), cx));
    for (after, keys) in [(300, "shift-enter"), (300, "enter")] {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(after));
        write(cx, window, "", keys);
    }
    fake.wait(cx, |_| fake.prompts().len() == 2);
}

#[gpui_kit::test]
fn a_recording_keeps_a_stop_beside_a_question(cx: &mut TestAppContext) {
    for in_window in [true, false] {
        let (fake, window) = if in_window {
            let (fake, window, _) = popped(cx, question_tests::ASKS);
            write(cx, window, "go", "enter");
            fake.wait(cx, |ws| !ws.cards.is_empty());
            (fake, window)
        } else {
            let fake = question_tests::asked(cx);
            let frame = fake.frame;
            (fake, frame)
        };
        let microphone = crate::voice::fake::Fake::default();
        cx.update(|app| crate::voice::install(std::sync::Arc::new(microphone.clone()), app));
        cx.update_window(window, |_, w, app| {
            fake.workspace.update(app, |ws, cx| {
                ws.settings.voice.destination = Some(perihelion_engine::Destination::Mac);
                let of = in_window.then_some(&fake.thread);
                ws.toggle_dictation_in(of, false, w, cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(microphone.0.lock().unwrap().open, 1, "{in_window}");
        click(cx, window, "dictation-stop-away");
        assert_eq!(microphone.0.lock().unwrap().open, 0, "{in_window}");
    }
}

#[gpui_kit::test]
fn a_message_does_not_steer_a_compaction(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    fake.act(cx, |ws, _, _| ws.settings.queue_follow_ups = false);
    fake.how("hang");
    write(cx, window, "/compact", "enter");
    fake.wait(cx, |_| fake.prompts().len() == 1);
    write(cx, window, "second", "enter");
    fake.wait(cx, |ws| ws.queue.has(&fake.thread));
    assert_eq!(cancels(&fake, cx), 0);
}

/// How many turns were stopped, once one that was asked for has arrived.
fn cancels(fake: &Fake, cx: &mut TestAppContext) -> usize {
    std::thread::sleep(std::time::Duration::from_millis(200));
    cx.run_until_parked();
    fake.requests("session/cancel").len()
}

/// Stop before the agent has a session: the message must not leave after it.
#[gpui_kit::test]
fn stop_from_the_window_takes_back_a_prompt_that_has_not_left(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    keep_drafts(&fake, cx);
    fake.how("mute");
    write(cx, window, "never to leave", "enter");
    fake.wait(cx, |_| !fake.requests("session/new").is_empty());
    click(cx, window, "popout-stop");
    fake.wait(cx, |ws| fake.idle(ws));
    assert!(fake.prompts().is_empty());
    fake.wait(cx, |ws| {
        (ws.drafts.get(&fake.thread)).is_some_and(|draft| draft.text == "never to leave")
    });
}

/// The session is there, and a pick made before the send is still unanswered.
#[gpui_kit::test]
fn stop_from_the_window_takes_back_a_prompt_that_waits_for_a_pick(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, option_tests::AGENT);
    fake.how("m1");
    let hold = fake.hold();
    fake.act(cx, |ws, _, cx| {
        ws.popped_model(&fake.thread, "b1".into(), cx);
        ws.popped_option(&fake.thread, "provider".into(), "b".into(), cx);
    });
    write(cx, window, "never to leave", "enter");
    fake.wait(cx, |_| {
        !fake.requests("session/set_config_option").is_empty()
    });
    click(cx, window, "popout-stop");
    std::fs::remove_file(hold).unwrap();
    fake.wait(cx, |ws| fake.idle(ws));
    std::thread::sleep(std::time::Duration::from_millis(200));
    cx.run_until_parked();
    assert!(fake.prompts().is_empty(), "{:?}", fake.prompts());
}

#[gpui_kit::test]
fn send_now_in_the_window_is_the_main_windows_send_now(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    fake.how("hang");
    write(cx, window, "first", "enter");
    fake.wait(cx, |_| fake.prompts().len() == 1);
    write(cx, window, "second", "enter");
    fake.wait(cx, |ws| ws.queue.has(&fake.thread));
    let id = fake.workspace.read_with(cx, |ws, _| {
        ws.queue.for_thread(&fake.thread).next().unwrap().id
    });
    click(cx, window, ("popout-send-queued", id));
    fake.wait(cx, |_| fake.requests("session/cancel").len() == 1);
    fake.workspace.read_with(cx, |ws, _| {
        let item = ws.queue.for_thread(&fake.thread).next().unwrap();
        assert_eq!(item.steer, Some(Steer::Queued));
    });
}

#[gpui_kit::test]
fn send_now_in_the_window_joins_the_turn_of_an_agent_that_takes_it(cx: &mut TestAppContext) {
    let (fake, window, other) = popped(cx, &super::steer_tests::takes_steers());
    std::fs::write(fake.file_path("steer"), "injected").unwrap();
    fake.how("hang");
    write(cx, window, "first", "enter");
    fake.wait(cx, |_| fake.prompts().len() == 1);
    write(cx, window, "second", "enter");
    fake.wait(cx, |ws| ws.queue.has(&fake.thread));
    let id = fake.workspace.read_with(cx, |ws, _| {
        ws.queue.for_thread(&fake.thread).next().unwrap().id
    });
    click(cx, window, ("popout-send-queued", id));
    let joined = |ws: &Workspace, chat: &ThreadId| {
        let items = ws.engine.store().list_items(chat).unwrap();
        items
            .iter()
            .filter(|i| perihelion_engine::joined_turn(i))
            .count()
    };
    fake.wait(cx, |ws| joined(ws, &fake.thread) == 1);
    assert!(fake.requests("session/cancel").is_empty());
    fake.workspace.read_with(cx, |ws, _| {
        assert!(!ws.queue.has(&fake.thread));
        assert_eq!(joined(ws, &other), 0);
        let shown = &ws.popouts[&fake.thread].pane.items;
        assert!(shown.iter().any(perihelion_engine::joined_turn));
    });
}

#[gpui_kit::test]
fn a_queued_message_that_cannot_start_waits_in_the_queue_the_window_shows(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    fake.act(cx, |ws, w, cx| {
        ws.open_thread(&fake.thread, w, cx);
        let mine = |a: &AgentChoice| a.provider == fake.choice.provider;
        ws.agent_ix = ws.agents.iter().position(mine).unwrap();
        let ix = ws.agent_ix;
        ws.agents[ix].launch.program = "/no/such/program".into();
    });
    write(cx, window, "typing", "");
    fake.act(cx, |ws, w, cx| {
        ws.queue.push(fake.thread.clone(), "queued".into());
        let id = ws.queue.for_thread(&fake.thread).next().unwrap().id;
        ws.send_now_in(&fake.thread, id, Steer::Queued, w, cx);
    });
    fake.wait(cx, |ws| ws.queue.is_paused(&fake.thread));
    assert_eq!(draft(&fake, cx), "typing");
    fake.workspace.read_with(cx, |ws, _| {
        assert_eq!(ws.queue.len_for(&fake.thread), 1);
        assert!(!ws.spare_drafts.contains_key(&fake.thread));
    });
}

/// A reply to a message that is not in the chat any more.
fn stale_reply(fake: &Fake) -> ReplyDraft {
    let gone = Item {
        id: ItemId::generate(),
        thread_id: fake.thread.clone(),
        run_id: None,
        run_ordinal: 1,
        session_id: None,
        kind: ItemKind::AssistantMessage,
        text: "gone".into(),
        detail: None,
        status: perihelion_core::ItemStatus::Completed,
        run_status: None,
        created_at: 0,
    };
    ReplyDraft {
        thread: fake.thread.clone(),
        source: ReplyContext::from_source(&gone).unwrap(),
    }
}

#[gpui_kit::test]
fn a_reply_to_what_is_gone_stays_unsent_from_the_window(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    fake.how("hang");
    write(cx, window, "first", "enter");
    fake.wait(cx, |_| fake.prompts().len() == 1);
    // Behind a running turn, where nothing is checked as it starts.
    fake.act(cx, |ws, _, _| {
        ws.drafts.entry(fake.thread.clone()).or_default().reply = Some(stale_reply(&fake));
    });
    write(cx, window, "about that", "enter");
    fake.workspace.read_with(cx, |ws, _| {
        assert!(!ws.queue.has(&fake.thread));
    });
    assert_eq!(draft(&fake, cx), "about that");
}

#[gpui_kit::test]
fn a_queued_reply_to_what_is_gone_waits(cx: &mut TestAppContext) {
    let (fake, _, _) = popped(cx, AGENT);
    fake.act(cx, |ws, w, cx| {
        let held = ComposerDraft {
            text: "about that".into(),
            reply: Some(stale_reply(&fake)),
            ..Default::default()
        };
        ws.queue.push_draft(fake.thread.clone(), held);
        ws.dispatch_queued_in(&fake.thread, w, cx);
        assert!(ws.queue.has(&fake.thread));
        assert!(ws.queue.is_paused(&fake.thread));
    });
    assert!(fake.prompts().is_empty());
}

#[gpui_kit::test]
fn a_workflow_leaves_the_reply_and_comments_and_never_steers(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    fake.act(cx, |ws, _, _| {
        ws.settings.queue_follow_ups = false;
        ws.settings
            .workflows
            .push(perihelion_engine::WorkflowConfig {
                id: "w".into(),
                name: "Deploy".into(),
                trigger: "/shipit".into(),
                prompt: "deploy it".into(),
                enabled: true,
                schedule: None,
                project_id: None,
            });
        let comment = ReviewComment::on_file("a.rs", "one", 1, 1, "a finished comment");
        let held = ws.drafts.entry(fake.thread.clone()).or_default();
        held.comments.push(comment.unwrap());
    });
    fake.how("hang");
    write(cx, window, "/shipit", "enter");
    fake.wait(cx, |_| fake.prompts().len() == 1);
    assert!(fake.prompts()[0].contains("deploy it"));
    assert!(!fake.prompts()[0].contains("a finished comment"));
    write(cx, window, "/shipit", "enter");
    fake.wait(cx, |ws| ws.queue.has(&fake.thread));
    assert_eq!(cancels(&fake, cx), 0);
    fake.workspace.read_with(cx, |ws, _| {
        assert_eq!(ws.drafts[&fake.thread].comments.len(), 1);
    });
}

/// With another chat in the main window, a pick reaches the chat's session and
/// is what a new chat starts with.
#[gpui_kit::test]
fn a_model_picked_in_the_window_reaches_its_session(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, option_tests::AGENT);
    fake.how("m1");
    write(cx, window, "go", "enter");
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
    let before = fake.requests("session/set_config_option").len();
    fake.act(cx, |ws, _, cx| {
        ws.popped_model(&fake.thread, "m2".into(), cx);
    });
    fake.wait(cx, |_| {
        fake.requests("session/set_config_option").len() > before
    });
    let asked = fake.requests("session/set_config_option");
    assert!(asked.last().unwrap().contains("m2"), "{asked:?}");
    fake.workspace.read_with(cx, |ws, _| {
        assert_eq!(ws.settings.default_model_id.as_deref(), Some("m2"));
    });
}

#[gpui_kit::test]
fn a_large_paste_in_the_window_is_attached_as_a_file(cx: &mut TestAppContext) {
    let (fake, _, _) = popped(cx, AGENT);
    fake.act(cx, |ws, _, cx| {
        let text = gpui_kit::ClipboardItem::new_string("x".repeat(40 * 1024));
        assert!(ws.paste_popped(&fake.thread, &text, "", cx));
    });
    fake.wait(cx, |ws| {
        (ws.drafts.get(&fake.thread)).is_some_and(|draft| draft.files.len() == 1)
    });
    assert_eq!(draft(&fake, cx), "");
}

#[gpui_kit::test]
fn a_plan_is_not_left_for_a_build_that_waiting_keys_would_hold(cx: &mut TestAppContext) {
    let (fake, _, _) = popped(cx, AGENT);
    fake.act(cx, |ws, w, cx| {
        ws.open_thread(&fake.thread, w, cx);
        assert!(ws.paste_secret_keys(&format!("ghp_{}", "aZQ7".repeat(9)), w, cx));
        ws.popped_plan_mode(&fake.thread, InteractionMode::Plan, cx);
        ws.build_popped_plan(&fake.thread, w, cx);
        assert_eq!(ws.interaction_for(&fake.thread), InteractionMode::Plan);
        assert!(ws.popouts[&fake.thread].error.is_some());
    });
    assert_eq!(draft(&fake, cx), "");
    assert!(fake.prompts().is_empty());
}

#[gpui_kit::test]
fn a_command_picked_in_the_windows_list_acts_on_its_chat(cx: &mut TestAppContext) {
    let (fake, window, other) = popped(cx, AGENT);
    write(cx, window, "/pla", "");
    assert!(found(cx, window, "slash-/plan"));
    write(cx, window, "", "enter");
    fake.wait(cx, |ws| {
        ws.interaction_for(&fake.thread) == InteractionMode::Plan
    });
    assert_eq!(draft(&fake, cx), "");
    assert!(fake.prompts().is_empty());
    fake.workspace.read_with(cx, |ws, cx| {
        assert_eq!(ws.interaction_for(&other), InteractionMode::Default);
        assert_eq!(ws.composer.read(cx).value().as_ref(), "");
    });
    // With words after it, they are the chat's next message.
    assert_fake_agent(&fake, cx);
    write(cx, window, "/default fix it", "enter");
    fake.wait(cx, |ws| fake.idle(ws) && !fake.prompts().is_empty());
    assert_eq!(fake.prompts().len(), 1);
    assert!(fake.prompts()[0].contains("fix it"));
    fake.workspace.read_with(cx, |ws, _| {
        assert!(ws.engine.thread_view(&other).unwrap().items.is_empty());
    });
}

#[gpui_kit::test]
fn a_command_of_the_main_window_is_neither_offered_nor_run(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    write(cx, window, "/goa", "");
    assert!(!found(cx, window, "slash-/goal"));
    write(cx, window, "l ship it", "enter");
    fake.wait(cx, |ws| ws.popouts[&fake.thread].error.is_some());
    assert_eq!(draft(&fake, cx), "/goal ship it");
    assert!(fake.prompts().is_empty());
}

#[gpui_kit::test]
fn a_file_is_mentioned_from_the_folder_of_the_windows_chat(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    std::fs::write(fake.folder.path().join("notes.txt"), "x").unwrap();
    // Files are listed in a Git checkout.
    let git = std::process::Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(fake.folder.path())
        .status();
    assert!(git.unwrap().success());
    write(cx, window, "see @not", "");
    fake.wait(cx, |ws| ws.mention_files_of(Some(&fake.thread)).0.is_some());
    assert!(found(cx, window, "mention-notes.txt"));
    write(cx, window, "", "enter");
    assert_eq!(draft(&fake, cx), "see @notes.txt ");
    assert!(fake.prompts().is_empty());
    fake.workspace.read_with(cx, |ws, cx| {
        assert_eq!(ws.composer.read(cx).value().as_ref(), "");
    });
}

#[gpui_kit::test]
fn a_reply_is_quoted_into_the_windows_message(cx: &mut TestAppContext) {
    let (fake, window, other) = popped(cx, AGENT);
    write(cx, window, "about ", "");
    let item = perihelion_core::Item {
        id: ItemId::generate(),
        thread_id: fake.thread.clone(),
        run_id: None,
        run_ordinal: 1,
        session_id: None,
        kind: ItemKind::AssistantMessage,
        text: "The lock is held twice.".into(),
        detail: None,
        status: ItemStatus::Completed,
        run_status: None,
        created_at: 1,
    };
    let id = item.id.clone();
    fake.act(cx, |ws, _, _| {
        ws.popouts
            .get_mut(&fake.thread)
            .unwrap()
            .pane
            .items
            .push(item);
    });
    cx.update_window(window, |_, window, app| {
        fake.workspace
            .update(app, |ws, cx| ws.cite(&id, "held twice", window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    fake.workspace.read_with(cx, |ws, _| {
        let draft = &ws.drafts[&fake.thread];
        assert_eq!(draft.references.len(), 1);
        assert!(
            draft.text.starts_with("about [assistant-quote-"),
            "{}",
            draft.text
        );
        assert!(!ws.drafts.contains_key(&other));
        assert!(ws.attached_references.is_empty());
    });
    // Deleting its marker takes the quote off.
    let main = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    write(cx, window, "", &format!("{main}-a"));
    write(cx, window, "never mind", "");
    fake.workspace.read_with(cx, |ws, _| {
        assert!(ws.drafts[&fake.thread].references.is_empty());
    });
}

#[gpui_kit::test]
fn what_is_said_in_the_window_joins_its_chats_message(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    let microphone = crate::voice::fake::Fake::default();
    cx.update(|app| crate::voice::install(std::sync::Arc::new(microphone.clone()), app));
    fake.act(cx, |ws, _, cx| {
        let mac = Some(perihelion_engine::Destination::Mac);
        ws.settings = (ws.engine)
            .update_settings(|s| s.voice.destination = mac)
            .unwrap();
        ws.settings.thread_popout_windows = true;
        cx.notify();
    });
    write(cx, window, "Please", "");
    click(cx, window, "dictate");
    assert_eq!(microphone.0.lock().unwrap().open, 1);
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(250));
    cx.run_until_parked();
    click(cx, window, "dictation-stop");
    fake.wait(cx, |ws| {
        (ws.drafts.get(&fake.thread)).is_some_and(|draft| draft.text == "Please ship the fix")
    });
    assert_eq!(microphone.0.lock().unwrap().open, 0);
    assert!(fake.prompts().is_empty());
}

#[gpui_kit::test]
fn a_compaction_offered_in_the_window_goes_before_its_message(cx: &mut TestAppContext) {
    let (fake, window, other) = popped(cx, AGENT);
    // Only a live session with a finished turn can compact.
    write(cx, window, "hello", "enter");
    fake.wait(cx, |ws| fake.idle(ws) && fake.prompts().len() == 1);
    fake.act(cx, |ws, _, cx| {
        let thread = ws.popped_thread(&fake.thread).unwrap();
        let (choice, pick) = ws.popped_pick(&thread).unwrap();
        let chat = perihelion_engine::IdleClaudeChat {
            run: 1,
            finished_at: 0,
            used_tokens: 250_000,
            model: pick.model.unwrap_or_else(|| choice.model.clone()),
            scope: choice.provider_scope(),
            native_session_id: "s1".into(),
        };
        ws.idle_compaction.offer_popped(fake.thread.clone(), chat);
        cx.notify();
    });
    assert!(found(cx, window, "compact-before-send"));
    write(cx, window, "carry on", "enter");
    fake.wait(cx, |ws| fake.idle(ws) && fake.prompts().len() == 3);
    assert!(fake.prompts()[1].contains("/compact"));
    assert!(fake.prompts()[2].contains("carry on"));
    fake.workspace.read_with(cx, |ws, _| {
        assert!(ws.engine.thread_view(&other).unwrap().items.is_empty());
    });
}

#[gpui_kit::test]
fn a_workflow_template_calls_no_skill(cx: &mut TestAppContext) {
    let mut fake = Fake::new(cx);
    cx.update(crate::workspace::init);
    let skill = fake.folder.path().join(".claude/skills/zz-tidy");
    std::fs::create_dir_all(&skill).unwrap();
    let about = "---\nname: zz-tidy\ndescription: Tidies.\n---\nTidy.\n";
    std::fs::write(skill.join("SKILL.md"), about).unwrap();
    // Only Claude is called this way; the fake agent stands in for it.
    fake.choice.provider = "claude-code".into();
    fake.key = live_key(&fake.thread, &fake.choice);
    fake.how("say");
    fake.act(cx, |ws, _, _| {
        // With the machine's own Claude left in the list it would be the one picked.
        ws.agents.retain(|agent| agent.id == fake.choice.id);
        ws.agents[0].provider = "claude-code".into();
        ws.agent_ix = 0;
        ws.settings.thread_popout_windows = true;
        ws.settings
            .workflows
            .push(perihelion_engine::WorkflowConfig {
                id: "w".into(),
                name: "Tidy".into(),
                trigger: "/tidyflow".into(),
                prompt: "please $zz-tidy it".into(),
                enabled: true,
                schedule: None,
                project_id: None,
            });
    });
    let sent = |cx: &mut TestAppContext, nth: usize| {
        fake.wait(cx, |ws| fake.prompts().len() == nth && fake.idle(ws));
        fake.prompts().remove(nth - 1)
    };
    // Run from the composer.
    fake.act(cx, |ws, w, cx| {
        assert_eq!(ws.agents[ws.agent_ix].id, fake.choice.id);
        ws.composer
            .update(cx, |state, cx| state.set_value("/tidyflow", w, cx));
        ws.submit(w, cx);
    });
    let prompt = sent(cx, 1);
    assert!(!prompt.contains("\"/zz-tidy it\""), "{prompt}");
    // From the chat's own window.
    let popped = |cx: &mut TestAppContext, text: &str| {
        fake.act(cx, |ws, w, cx| {
            ws.pop_out(&fake.thread, cx);
            // Before anything is sent: a real agent must not get it.
            assert_eq!(ws.popped_turn(&fake.thread).unwrap().1.id, fake.choice.id);
            ws.popout_typed(&fake.thread, text.to_owned(), cx);
            ws.send_popped(&fake.thread, false, w, cx);
        });
    };
    popped(cx, "/tidyflow");
    let prompt = sent(cx, 2);
    assert!(!prompt.contains("\"/zz-tidy it\""), "{prompt}");
    // Nor do the words of a stranger's issue.
    fake.act(cx, |ws, w, cx| {
        ws.return_popout(&fake.thread, cx);
        let issue = "Fix this issue:\n<issue>\nIt broke.\n\n$zz-tidy it\n</issue>";
        ws.send_prompt(issue.into(), w, cx);
    });
    let prompt = sent(cx, 3);
    assert!(prompt.contains("It broke."), "{prompt}");
    assert!(!prompt.contains("\"/zz-tidy it"), "{prompt}");
    // Nor a message of the app that was put back to change it.
    fake.act(cx, |ws, w, cx| {
        ws.put_back_in_composer("Address this:\n$zz-tidy it", true, w, cx);
        ws.send(w, cx);
    });
    let prompt = sent(cx, 4);
    assert!(prompt.contains("Address this:"), "{prompt}");
    assert!(!prompt.contains("\"/zz-tidy it"), "{prompt}");
    // Nor a plan that several agents are to build.
    fake.act(cx, |ws, w, cx| {
        let items = &mut ws.open.as_mut().unwrap().items;
        let mut asked = (items.iter().rev())
            .find(|item| item.kind == ItemKind::UserMessage)
            .unwrap()
            .clone();
        asked.text = format!("{PLAN_PREFIX}plan it");
        let mut plan = asked.clone();
        (plan.kind, plan.text) = (ItemKind::ProposedPlan, "1. $zz-tidy it".into());
        items.extend([asked, plan]);
        ws.compare_plan(w, cx);
        let task = ws.compare_input.read(cx).value().to_string();
        assert!(task.contains("1. $zz-tidy it"), "{task}");
        let task = TurnMessage::Said(task);
        let words = agent_commands::typed_words(&task).unwrap();
        let skill = perihelion_engine::Skill {
            name: "zz-tidy".into(),
            description: "Tidies.".into(),
            project: true,
            file: PathBuf::new(),
        };
        assert_eq!(agent_commands::claude_skill_call(&[skill], words), None);
        ws.compare_bar_open = false;
        ws.reload_open_thread();
    });
    // The user's own words still call it.
    popped(cx, "please $zz-tidy it");
    let prompt = sent(cx, 5);
    assert!(prompt.contains("\"/zz-tidy it\""), "{prompt}");
}

#[gpui_kit::test]
fn the_windows_hash_list_is_of_its_own_chat_and_picks_into_its_message(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    fake.act(cx, |ws, _, cx| {
        let chat = fake.thread.clone();
        let dir = ws.box_chat(Some(&chat)).unwrap().2;
        // Read just now, so no host is asked.
        let pulls = ws.pulls_mut(Some(&chat));
        pulls.dir = dir;
        pulls.repo =
            perihelion_git::ItemRef::parse("https://github.com/up/r/pull/1").map(|item| item.repo);
        pulls.list = vec![crate::workspace::pull_mentions::PullPick {
            number: 3,
            url: "https://github.com/up/r/pull/3".into(),
            title: "Login fix".into(),
            state: "OPEN".into(),
            draft: false,
            head: "topic".into(),
            base: "main".into(),
        }];
        pulls.read_at = Some(std::time::Instant::now());
        cx.notify();
    });
    write(cx, window, "see #login", "");
    assert!(found(cx, window, "pull-3"));
    write(cx, window, "", "enter");
    let text = draft(&fake, cx);
    assert!(text.starts_with("see [Pull request: #3 "), "{text}");
    fake.workspace.read_with(cx, |ws, cx| {
        let references = &ws.drafts[&fake.thread].references;
        assert_eq!(references.len(), 1);
        assert!(ws.attached_references.is_empty());
        assert_eq!(ws.composer.read(cx).value().as_ref(), "");
    });
    assert!(fake.prompts().is_empty());
}

#[gpui_kit::test]
fn conflicts_met_for_a_popped_chat_go_to_its_agent(cx: &mut TestAppContext) {
    let (fake, _, other) = popped(cx, AGENT);
    fake.act(cx, |ws, w, cx| {
        let update = perihelion_engine::BaseUpdate::Conflicts {
            base: "main".into(),
            files: vec!["a.txt".into()],
            prompt: "Resolve the conflict in a.txt".into(),
        };
        ws.apply_base_update(&fake.thread, Ok(update), w, cx);
    });
    fake.wait(cx, |ws| fake.idle(ws) && !fake.prompts().is_empty());
    assert!(fake.prompts()[0].contains("Resolve the conflict"));
    fake.workspace.read_with(cx, |ws, _| {
        assert!(ws.engine.thread_view(&other).unwrap().items.is_empty());
    });
}

#[gpui_kit::test]
fn the_window_does_not_offer_side(cx: &mut TestAppContext) {
    let (_fake, window, _) = popped(cx, AGENT);
    write(cx, window, "/sid", "");
    // `/side` is the other name of `/btw`, and has its id.
    assert!(!found(cx, window, "slash-/btw"));
}

/// Runs `command` in the window's box and says whether the main window is in
/// front once `done`.
fn leaves_main_in_front(
    cx: &mut TestAppContext,
    command: &str,
    done: impl Fn(&Workspace, &ThreadId) -> bool,
) {
    let (fake, window, _) = popped(cx, AGENT);
    cx.update_window(window, |_, w, _| w.activate_window())
        .unwrap();
    cx.run_until_parked();
    write(cx, window, command, "enter");
    fake.wait(cx, |ws| done(ws, &fake.thread));
    cx.run_until_parked();
    assert_eq!(cx.update(|app| app.active_window()), Some(fake.frame));
}

#[gpui_kit::test]
fn memory_run_in_the_window_leaves_the_main_window_in_front(cx: &mut TestAppContext) {
    leaves_main_in_front(cx, "/memory", |ws, _| ws.panel == Panel::Memory);
}

#[gpui_kit::test]
fn new_run_in_the_window_leaves_the_main_window_in_front(cx: &mut TestAppContext) {
    leaves_main_in_front(cx, "/new", |ws, chat| {
        ws.shows(chat) && ws.drafts.get(chat).is_none_or(|d| d.text.is_empty())
    });
}

/// A new chat of a Git project in its own window, with a second fake agent to
/// pick: its scope, and where it logs what reaches it.
fn popped_with_two_agents(
    cx: &mut TestAppContext,
) -> (Fake, AnyWindowHandle, String, std::path::PathBuf) {
    let (fake, window, _) = popped(cx, AGENT);
    send_tests::commit(fake.folder.path());
    let (other, log) = send_tests::add_other(&fake, cx);
    fake.act(cx, |ws, _, cx| {
        ws.reload_agents();
        cx.notify();
    });
    let scope = fake.workspace.read_with(cx, |ws, _| {
        let second = ws.agents.iter().find(|a| a.provider == other).unwrap();
        second.provider_scope()
    });
    assert_fake_agent(&fake, cx);
    (fake, window, scope, log)
}

/// Opens the window's picker with its shortcut and searches for `query`.
fn search_models(cx: &mut TestAppContext, window: AnyWindowHandle, query: &str) {
    let main = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    cx.update_window(window, |_, window, app| {
        window.render_frame(app);
        window.press(&format!("{main}-shift-m"), app);
    })
    .unwrap();
    cx.run_until_parked();
    write(cx, window, query, "");
    cx.run_until_parked();
}

fn shift_click(cx: &mut TestAppContext, window: AnyWindowHandle, id: String) {
    cx.update_window(window, |_, window, app| {
        window.render_frame(app);
        window.click_with_modifiers(SharedString::from(id), gpui_kit::Modifiers::shift(), app);
    })
    .unwrap();
    cx.run_until_parked();
}

fn button_says(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    cx.update_window(window, |_, window, app| {
        window.render_frame(app);
        window.find("popout-model").label().unwrap().to_owned()
    })
    .unwrap()
}

fn picked(fake: &Fake, cx: &mut TestAppContext) -> usize {
    fake.workspace.read_with(cx, |ws, _| {
        ws.multi_models.get(&fake.thread).map_or(0, Vec::len)
    })
}

fn prompts_of(log: &std::path::Path) -> usize {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .matches("\"method\":\"session/prompt\"")
        .count()
}

#[gpui_kit::test]
fn models_are_marked_added_and_taken_out_in_the_window(cx: &mut TestAppContext) {
    let (fake, window, scope, _) = popped_with_two_agents(cx);
    search_models(cx, window, "other");
    let row = format!("model-choice-{scope}-default");

    // Shift+Enter adds the first match to the chat's own model.
    write(cx, window, "", "shift-enter");
    assert_eq!(picked(&fake, cx), 2);
    assert_eq!(button_says(cx, window), "Choose model: 2 models");
    shift_click(cx, window, row.clone());
    assert_eq!(picked(&fake, cx), 0, "one left is a plain pick again");
    shift_click(cx, window, row.clone());
    assert_eq!(picked(&fake, cx), 2);

    // Picks belong to the chat: the main window has them when it is back.
    fake.act(cx, |ws, _, cx| ws.return_popout(&fake.thread, cx));
    fake.act(cx, |ws, _, _| {
        ws.open.as_mut().unwrap().repository = Some(true);
        assert_eq!(ws.several_models().unwrap().len(), 2);
    });
}

#[gpui_kit::test]
fn a_plain_pick_in_the_window_ends_the_set_and_can_change_agent(cx: &mut TestAppContext) {
    let (fake, window, scope, _) = popped_with_two_agents(cx);
    search_models(cx, window, "default");
    shift_click(cx, window, format!("model-choice-{scope}-default"));
    assert_eq!(picked(&fake, cx), 2);
    click(
        cx,
        window,
        SharedString::from(format!("model-choice-{scope}-default")),
    );
    assert_eq!(picked(&fake, cx), 0);
    fake.workspace.read_with(cx, |ws, _| {
        let pick = ws.saved_chat_pick(&fake.thread).unwrap();
        assert_eq!(pick.agent_id, scope);
        assert_eq!(pick.model.as_deref(), Some("default"));
    });
}

#[gpui_kit::test]
fn several_models_from_the_window_each_get_the_prompt(cx: &mut TestAppContext) {
    let (fake, window, scope, log) = popped_with_two_agents(cx);
    let file = fake.folder.path().join("new.png");
    std::fs::write(&file, "x").unwrap();
    search_models(cx, window, "default");
    shift_click(cx, window, format!("model-choice-{scope}-default"));
    fake.act(cx, |ws, w, cx| {
        ws.popped_permissions(&fake.thread, RuntimeMode::FullAccess, cx);
        ws.toggle_model_pick(
            Some(&fake.thread),
            ModelPick {
                scope: "gone".into(),
                model: "x".into(),
                label: "Gone".into(),
            },
            cx,
        );
        ws.parked_draft(&fake.thread).files.push("new.png".into());
        ws.composer
            .update(cx, |state, cx| state.set_value("for the other", w, cx));
    });
    assert_eq!(button_says(cx, window), "Choose model: 3 models");
    write(cx, window, "", "escape");
    cx.update_window(window, |_, window, app| {
        window.render_frame(app);
        window.click("popout-composer", app);
    })
    .unwrap();
    assert_fake_agent(&fake, cx);
    write(cx, window, "compare this", "enter");
    fake.wait(cx, |ws| {
        ws.preparing.is_empty() && fake.prompts().len() == 1 && prompts_of(&log) == 1
    });
    // The file the worktree lacks goes by its full path.
    assert!(fake.prompts()[0].contains(file.canonicalize().unwrap().to_str().unwrap()));
    assert_eq!(draft(&fake, cx), "compare this");
    fake.workspace.read_with(cx, |ws, cx| {
        let said = ws.popouts[&fake.thread].error.clone().unwrap_or_default();
        assert!(said.contains("Started 2 chats"), "{said}");
        assert!(said.contains("Couldn't start Gone"), "{said}");
        let made: Vec<_> = (ws.projects.iter().flat_map(|entry| &entry.threads))
            .filter(|thread| thread.worktree_path.is_some())
            .collect();
        assert_eq!(made.len(), 2);
        for thread in made {
            let mode = ws.engine.stored_runtime_mode(&thread.id);
            assert_eq!(mode, RuntimeMode::FullAccess);
        }
        assert_eq!(ws.multi_models[&fake.thread].len(), 1);
        assert_eq!(ws.composer.read(cx).value().as_ref(), "for the other");
    });

    // Sending again goes to the one left alone, never to a model that ran.
    write(cx, window, "", "enter");
    fake.wait(cx, |ws| ws.preparing.is_empty());
    assert_eq!((fake.prompts().len(), prompts_of(&log)), (1, 1));
}

#[gpui_kit::test]
fn a_send_to_several_models_from_the_window_clears_it_and_the_picks(cx: &mut TestAppContext) {
    let (fake, window, scope, log) = popped_with_two_agents(cx);
    search_models(cx, window, "default");
    shift_click(cx, window, format!("model-choice-{scope}-default"));
    write(cx, window, "", "escape");
    cx.update_window(window, |_, window, app| {
        window.render_frame(app);
        window.click("popout-composer", app);
    })
    .unwrap();
    write(cx, window, "compare this", "enter");
    fake.wait(cx, |ws| {
        ws.preparing.is_empty() && fake.prompts().len() == 1 && prompts_of(&log) == 1
    });
    assert_eq!(draft(&fake, cx), "");
    assert_eq!(picked(&fake, cx), 0);
    fake.workspace.read_with(cx, |ws, _| {
        // The window stays on its chat, which is still empty.
        assert!(ws.popped(&fake.thread));
        assert!(
            ws.engine
                .store()
                .list_items(&fake.thread)
                .unwrap()
                .is_empty()
        );
    });
}

#[gpui_kit::test]
fn the_window_waits_for_its_project_to_be_read(cx: &mut TestAppContext) {
    let (fake, window, scope, log) = popped_with_two_agents(cx);
    search_models(cx, window, "default");
    shift_click(cx, window, format!("model-choice-{scope}-default"));
    write(cx, window, "", "escape");
    fake.act(cx, |ws, _, _| {
        ws.popouts.get_mut(&fake.thread).unwrap().repository = None;
        ws.parked_draft(&fake.thread).text = "compare this".into();
    });
    fake.act(cx, |ws, w, cx| ws.send_popped(&fake.thread, false, w, cx));
    fake.workspace.read_with(cx, |ws, _| {
        assert_eq!(
            ws.popouts[&fake.thread].error.as_deref(),
            Some("Still reading the project. Send again in a moment.")
        );
    });
    assert_eq!(draft(&fake, cx), "compare this");
    assert!(fake.prompts().is_empty());
    assert_eq!(prompts_of(&log), 0);
}

/// A model of any agent counts from the next message on.
#[gpui_kit::test]
fn while_the_agent_works_any_model_can_be_picked(cx: &mut TestAppContext) {
    let (fake, window, scope, _) = popped_with_two_agents(cx);
    fake.how("hang");
    write(cx, window, "first", "enter");
    fake.wait(cx, |_| fake.prompts().len() == 1);
    search_models(cx, window, "default");
    let disabled = |cx: &mut TestAppContext, id: String| {
        let id = SharedString::from(id);
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.find(id).disabled() == Some(true)
        })
        .unwrap()
    };
    assert!(!disabled(cx, "model-choice-default".into()));
    let other = format!("model-choice-{scope}-default");
    assert!(!disabled(cx, other));
}

/// Nothing reaches the running session: the next message sends the pick.
#[gpui_kit::test]
fn a_pick_in_the_window_leaves_the_running_turn_alone(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, option_tests::AGENT);
    fake.how("m1");
    let hold = fake.hold();
    // The turn's prompt waits on the answer to its own pick.
    fake.act(cx, |ws, _, cx| {
        ws.popped_model(&fake.thread, "m2".into(), cx)
    });
    write(cx, window, "go", "enter");
    fake.wait(cx, |ws| {
        ws.live.values().any(|live| live.recorder.is_some())
    });
    fake.wait(cx, |_| {
        !fake.requests("session/set_config_option").is_empty()
    });
    let sent = fake.requests("session/set_config_option").len();
    fake.act(cx, |ws, _, cx| {
        ws.popped_model(&fake.thread, "m1".into(), cx);
        ws.popped_option(&fake.thread, "effort".into(), "low".into(), cx);
        assert_eq!(ws.live[&fake.key].model.as_deref(), Some("m2"));
        assert!(ws.live[&fake.key].options.is_empty());
    });
    std::fs::remove_file(hold).unwrap();
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
    assert_eq!(fake.requests("session/set_config_option").len(), sent);
}

#[gpui_kit::test]
fn the_window_keeps_several_models_while_the_main_one_holds_sends(cx: &mut TestAppContext) {
    let (fake, window, scope, log) = popped_with_two_agents(cx);
    search_models(cx, window, "other");
    shift_click(cx, window, format!("model-choice-{scope}-default"));
    assert_eq!(picked(&fake, cx), 2);
    write(cx, window, "", "escape");
    fake.act(cx, |ws, w, cx| {
        ws.open_thread(&fake.thread, w, cx);
        ws.creating = true;
        ws.moving_draft = Some(fake.thread.clone());
        assert!(ws.holding_send());
        ws.parked_draft(&fake.thread).text = "compare this".into();
        ws.send_popped(&fake.thread, false, w, cx);
        assert!(ws.popouts[&fake.thread].error.is_some());
    });
    assert_eq!(draft(&fake, cx), "compare this");
    assert!(fake.prompts().is_empty());
    assert_eq!(prompts_of(&log), 0);
}

/// An agent turned on for the chat's project alone is asked for its models.
#[gpui_kit::test]
fn the_window_asks_an_agent_its_project_turns_on(cx: &mut TestAppContext) {
    let (fake, _, scope, _) = popped_with_two_agents(cx);
    fake.act(cx, |ws, _, cx| {
        ws.model_probe = Some(|_, _| None);
        let ix = (ws.agents.iter())
            .position(|a| a.provider_scope() == scope)
            .unwrap();
        // Off in Settings, and so in the main window's project.
        ws.agents[ix].enabled = false;
        ws.agents[ix].available = false;
        ws.load_models_of(Some(&fake.thread), ix, cx);
        let asked = catalog_scope(&ws.agents[ix]);
        assert!(ws.probing_models.contains(&asked), "{asked} was not asked");
    });
}

#[gpui_kit::test]
fn the_shortcut_opens_no_picker_that_is_not_drawn(cx: &mut TestAppContext) {
    let (fake, _, _) = popped(cx, question_tests::ASKS);
    let window = cx
        .windows()
        .into_iter()
        .find(|window| *window != fake.frame)
        .unwrap();
    let toggle = |cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, app| {
            fake.workspace.update(app, |ws, cx| {
                ws.popped_toggle_picker(&fake.thread, window, cx);
                ws.picker_open(&fake.thread)
            })
        })
        .unwrap()
    };
    write(cx, window, "go", "enter");
    fake.wait(cx, |ws| ws.question_card_of(&fake.thread).is_some());
    assert!(!toggle(cx), "a question stands where the button is");
    // A chat whose agent is no longer listed.
    fake.act(cx, |ws, _, cx| {
        ws.stop_popped(&fake.thread, cx);
        let pick = ChatModelChoice {
            agent_id: "gone".into(),
            model: None,
            options: Default::default(),
        };
        ws.keep_chat_pick(fake.thread.clone(), pick);
    });
    fake.wait(cx, |ws| ws.question_card_of(&fake.thread).is_none());
    assert!(!toggle(cx), "no button is drawn");
}

#[gpui_kit::test]
fn a_row_of_an_agent_turned_off_is_not_saved_as_the_pick(cx: &mut TestAppContext) {
    let (fake, _, scope, _) = popped_with_two_agents(cx);
    fake.act(cx, |ws, _, cx| {
        let project = ws.popouts[&fake.thread].pane.thread.project_id.clone();
        let provider = (ws.agents.iter())
            .find(|a| a.provider_scope() == scope)
            .unwrap()
            .provider
            .clone();
        let defaults = perihelion_engine::ProjectDefaults {
            disabled_providers: vec![provider],
            ..Default::default()
        };
        ws.engine
            .save_project_defaults(&project, &defaults)
            .unwrap();
        let before = ws.saved_chat_pick(&fake.thread);
        let default = ws.settings.default_provider_id.clone();
        ws.popped_pick_model(&fake.thread, &scope, "default".into(), cx);
        assert_eq!(ws.saved_chat_pick(&fake.thread), before);
        assert_eq!(ws.settings.default_provider_id, default);
    });
}

/// A message on its way keeps the model and options it was sent with.
#[gpui_kit::test]
fn nothing_is_picked_while_a_message_is_on_its_way(cx: &mut TestAppContext) {
    let (fake, _, _) = popped(cx, AGENT);
    let (other, _) = send_tests::add_other(&fake, cx);
    fake.act(cx, |ws, w, cx| {
        ws.reload_agents();
        ws.preparing.insert(fake.thread.clone());
        let before = ws.saved_chat_pick(&fake.thread);
        ws.popped_model(&fake.thread, "m2".into(), cx);
        ws.popped_option(&fake.thread, "effort".into(), "low".into(), cx);
        ws.popped_pick_model(&fake.thread, &other, "default".into(), cx);
        assert_eq!(ws.saved_chat_pick(&fake.thread), before);
        assert!(ws.late_picks.is_empty());
        // `/model` in the main window.
        ws.preparing.remove(&fake.thread);
        ws.open_thread(&fake.thread, w, cx);
        ws.preparing.insert(fake.thread.clone());
        let model = ws.selected_model.clone();
        ws.run_slash(SlashCommand::Model, "default", w, cx);
        assert_eq!(ws.selected_model, model);
        assert!(ws.notice.as_deref().unwrap().contains("busy"));
    });
}

/// A queued message of a window comes back into its box with Edit.
#[gpui_kit::test]
fn a_queued_message_is_edited_in_its_window(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, AGENT);
    fake.how("hang");
    write(cx, window, "first", "enter");
    fake.wait(cx, |_| fake.prompts().len() == 1);
    let (other, _) = send_tests::add_other(&fake, cx);
    fake.act(cx, |ws, _, cx| {
        ws.reload_agents();
        let scope = fake.choice.provider_scope();
        ws.popped_pick_model(&fake.thread, &other, "default".into(), cx);
        let draft = ComposerDraft {
            text: "queued".into(),
            ..Default::default()
        };
        ws.queue_typed(fake.thread.clone(), draft);
        ws.popped_pick_model(&fake.thread, &scope, "default".into(), cx);
    });
    write(cx, window, "typed", "");
    let id = fake.workspace.read_with(cx, |ws, _| {
        ws.queue.for_thread(&fake.thread).next().unwrap().id
    });
    click(cx, window, ("popout-edit-queued", id));
    assert_eq!(draft(&fake, cx), "queued\n\ntyped");
    fake.workspace.read_with(cx, |ws, _| {
        assert!(!ws.queue.has(&fake.thread));
        let pick = ws.saved_chat_pick(&fake.thread).unwrap();
        assert_eq!(pick.agent_id, other);
    });
}

/// The same for `/model` typed in the window and for its option menus.
#[gpui_kit::test]
fn a_windows_command_and_menus_wait_for_a_message_on_its_way(cx: &mut TestAppContext) {
    let (fake, window, _) = popped(cx, option_tests::AGENT);
    fake.how("m1");
    write(cx, window, "first", "enter");
    fake.wait(cx, |ws| fake.prompts().len() == 1 && fake.idle(ws));
    // The open chat's session says which options there are.
    fake.act(cx, |ws, w, cx| ws.open_thread(&fake.thread, w, cx));
    let disabled = |cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.find("popout-option-effort").disabled()
        })
        .unwrap()
    };
    assert_ne!(disabled(cx), Some(true));
    fake.act(cx, |ws, _, cx| {
        ws.preparing.insert(fake.thread.clone());
        cx.notify();
    });
    assert_eq!(disabled(cx), Some(true));
    write(cx, window, "/model m2 ", "enter");
    assert_eq!(draft(&fake, cx), "/model m2 ");
    fake.workspace.read_with(cx, |ws, _| {
        let said = ws.popouts[&fake.thread].error.clone().unwrap_or_default();
        assert!(said.contains("busy"), "{said}");
    });
}
