//! The message of a turn being prepared, with the fake agent of the prompt tests.

use super::prompt_tests::Fake;
use super::send_tests::{add_other, commit};
use super::setup_card_tests::{click, frame, ready, send, there, until, waits_for_worktree};
use super::*;
use crate::workspace::drafts::{ComposerDraft, TurnMessage};
use crate::workspace::multi_model::ModelPick;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{FollowMode, SharedString, TestAppContext};

/// The id of the message on its way in `chat`.
fn on_its_way(fake: &Fake, cx: &mut TestAppContext, chat: &ThreadId) -> Option<ItemId> {
    fake.act_read(cx, |ws| {
        ws.preparing
            .message_after(chat, &[])
            .map(|message| message.id.clone())
    })
}

fn named(prefix: &str, id: &ItemId) -> SharedString {
    format!("{prefix}-{id}").into()
}

/// The user messages of the open chat.
fn rows(fake: &Fake, cx: &mut TestAppContext) -> Vec<ItemId> {
    fake.act_read(cx, |ws| {
        (ws.open.iter().flat_map(|open| &open.items))
            .filter(|item| item.kind == ItemKind::UserMessage)
            .map(|item| item.id.clone())
            .collect()
    })
}

#[gpui_kit::test]
fn a_sent_message_is_shown_at_once_and_its_row_takes_the_place(cx: &mut TestAppContext) {
    let fake = ready(cx);
    assert!(frame(&fake, cx, |window, _| {
        window.try_find("draft-hero").is_some()
    }));

    // The frame after the press, before anything was planned.
    let (id, before) = cx
        .update_window(fake.frame, |_, window, app| {
            fake.workspace.update(app, |ws, cx| {
                assert_eq!(ws.agents[ws.agent_ix].provider, fake.choice.provider);
                ws.composer
                    .update(cx, |input, cx| input.set_value("hello there", window, cx));
                assert!(ws.send(window, cx));
            });
            window.render_frame(app);
            let ws = fake.workspace.read(app);
            let sent = ws.preparing.message_after(&fake.thread, &[]).unwrap();
            assert_eq!(sent.text, "hello there");
            let id = sent.id.clone();
            let bubble = window.find(named("prompt", &id)).bounds();
            let starting = window.find("transcript-pending-status").bounds();
            assert!(bubble.bottom() <= starting.top(), "it stands below");
            assert!(window.try_find("draft-hero").is_none());
            assert!(window.try_find(named("edit-from-here", &id)).is_none());
            assert!(window.try_find(named("reply-action", &id)).is_none());
            (id, bubble)
        })
        .unwrap();

    until(&fake, cx, |fake, cx| !rows(fake, cx).is_empty());
    let row = rows(&fake, cx);
    assert_eq!(row.len(), 1);
    assert_eq!(on_its_way(&fake, cx, &fake.thread), None);
    frame(&fake, cx, |window, _| {
        assert!(window.try_find(named("prompt", &id)).is_none());
        let now = window.find(named("prompt", &row[0])).bounds();
        assert_eq!(now.origin, before.origin, "no jump");
        assert_eq!(now.size, before.size);
    });
}

#[gpui_kit::test]
fn a_later_message_does_not_jump_either(cx: &mut TestAppContext) {
    let fake = ready(cx);
    fake.how("say");
    send(&fake, cx, "first");
    until(&fake, cx, |fake, cx| {
        fake.act_read(cx, |ws| {
            (ws.open.as_ref()).is_some_and(|open| open.running.is_none() && !open.items.is_empty())
                && ws.preparing.is_empty()
        })
    });
    fake.how("hang");
    let (id, before) = cx
        .update_window(fake.frame, |_, window, app| {
            fake.workspace.update(app, |ws, cx| {
                ws.composer
                    .update(cx, |input, cx| input.set_value("second", window, cx));
                assert!(ws.send(window, cx));
            });
            window.render_frame(app);
            let ws = fake.workspace.read(app);
            let open = ws.open.as_ref().unwrap();
            let sent = ws.preparing.message_after(&fake.thread, &open.items);
            let id = sent.unwrap().id.clone();
            let bounds = window.find(named("prompt", &id)).bounds();
            (id, bounds)
        })
        .unwrap();
    until(&fake, cx, |fake, cx| rows(fake, cx).len() == 2);
    let row = rows(&fake, cx);
    frame(&fake, cx, |window, _| {
        assert!(window.try_find(named("prompt", &id)).is_none());
        let now = window.find(named("prompt", &row[1])).bounds();
        assert_eq!(now.origin, before.origin, "no jump");
    });
}

#[gpui_kit::test]
fn a_reader_of_a_pane_who_scrolled_up_stays_there(cx: &mut TestAppContext) {
    let fake = ready(cx);
    fake.how("say");
    for turn in 0..12 {
        send(&fake, cx, &format!("message {turn}\n\nmore\n\nmore"));
        until(&fake, cx, |fake, cx| {
            fake.act_read(cx, |ws| {
                ws.preparing.is_empty() && ws.open.as_ref().unwrap().running.is_none()
            })
        });
    }
    fake.act(cx, |ws, w, cx| {
        let project = ws.open.as_ref().unwrap().project.id.clone();
        let other = ws
            .engine
            .create_thread(&project, "Other", perihelion_engine::Isolation::ProjectRoot)
            .unwrap()
            .id;
        ws.open_thread(&other, w, cx);
        ws.open_split(&fake.thread, cx);
    });
    let offset = |fake: &Fake, cx: &mut TestAppContext| {
        frame(fake, cx, |_, _| {});
        fake.act_read(cx, |ws| ws.split.as_ref().unwrap().scroll.offset().y)
    };
    assert!(offset(&fake, cx) < px(0.), "long enough to scroll");
    // The turn stays open: its end shows the pane's end again.
    fake.how("hang");
    cx.update_window(fake.frame, |_, window, app| {
        fake.workspace.update(app, |ws, cx| {
            let (target, choice) = ws.chat_turn(&fake.thread).unwrap();
            let message = TurnMessage::Typed("late".into());
            assert!(ws.launch_hidden_turn(target, choice, message, Vec::new(), window, cx));
        });
        // The bubble is in view, and the reader goes back up.
        window.render_frame(app);
        let ws = fake.workspace.read(app);
        ws.split
            .as_ref()
            .unwrap()
            .scroll
            .set_offset(Default::default());
    })
    .unwrap();
    cx.run_until_parked();
    until(&fake, cx, |fake, cx| {
        fake.act_read(cx, |ws| {
            let items = &ws.split.as_ref().unwrap().items;
            items.iter().any(|item| item.text == "late")
        })
    });
    assert_eq!(offset(&fake, cx), px(0.));
}

#[gpui_kit::test]
fn it_stands_above_the_setup_card(cx: &mut TestAppContext) {
    let fake = ready(cx);
    waits_for_worktree(&fake, cx, Some("while [ ! -e go ]; do sleep 0.05; done"));
    send(&fake, cx, "hello");
    let id = on_its_way(&fake, cx, &fake.thread).expect("shown at once");
    until(&fake, cx, |fake, cx| there(fake, cx, "setup-card"));
    frame(&fake, cx, |window, _| {
        let bubble = window.find(named("prompt", &id)).bounds();
        assert!(bubble.bottom() <= window.find("setup-card").bounds().top());
    });
    // The action moved the chat to its worktree; it is the same bubble still.
    assert_eq!(on_its_way(&fake, cx, &fake.thread), Some(id.clone()));
    let dir = fake.act_read(cx, |ws| ws.engine.workdir_of(&fake.thread).unwrap());
    std::fs::write(dir.join("go"), "").unwrap();
    until(&fake, cx, |fake, cx| !rows(fake, cx).is_empty());
    assert_eq!(on_its_way(&fake, cx, &fake.thread), None);
    assert_eq!(rows(&fake, cx).len(), 1);
}

#[gpui_kit::test]
fn a_step_after_a_wait_does_not_pull_a_reader_down_again(cx: &mut TestAppContext) {
    let fake = ready(cx);
    fake.act(cx, |ws, _, _| {
        let chat = fake.thread.clone();
        let message = TurnMessage::Typed("hello".into());
        let sent = ws.sent_of(&chat, fake.folder.path(), &message);
        ws.transcript_scroll.set_follow_mode(FollowMode::Normal);
        ws.prepare_turn(&chat, sent);
        assert!(ws.transcript_scroll.is_following_tail(), "sending follows");
        let first = ws.preparing.message_after(&chat, &[]).unwrap().id.clone();
        // The reader leaves during the wait, which then hands the message on.
        ws.transcript_scroll.set_follow_mode(FollowMode::Normal);
        ws.preparing.pause(&chat);
        let sent = ws.sent_of(&chat, fake.folder.path(), &message);
        ws.prepare_turn(&chat, sent);
        assert!(!ws.transcript_scroll.is_following_tail());
        assert_eq!(ws.preparing.message_after(&chat, &[]).unwrap().id, first);
        ws.preparing.remove(&chat);
    });
}

#[gpui_kit::test]
fn a_message_that_is_not_sent_leaves_as_its_words_come_back(cx: &mut TestAppContext) {
    let fake = ready(cx);
    waits_for_worktree(&fake, cx, Some("while true; do sleep 0.05; done"));
    send(&fake, cx, "hello");
    until(&fake, cx, |fake, cx| there(fake, cx, "setup-cancel"));
    assert!(on_its_way(&fake, cx, &fake.thread).is_some());
    click(&fake, cx, "setup-cancel");
    // Every draw has the message in exactly one of the two places.
    until(&fake, cx, |fake, cx| {
        let shown = on_its_way(fake, cx, &fake.thread).is_some();
        let back = fake.workspace.read_with(cx, |ws, cx| {
            ws.composer.read(cx).value().as_ref() == "hello"
        });
        assert_ne!(shown, back);
        back
    });
    assert!(!fake.act_read(cx, |ws| ws.preparing.has_message(&fake.thread)));
}

#[gpui_kit::test]
fn stopping_a_worktrees_action_leaves_no_message_behind(cx: &mut TestAppContext) {
    let fake = ready(cx);
    fake.act(cx, |ws, w, cx| {
        let action = perihelion_engine::ProjectAction {
            id: "up".into(),
            name: "up".into(),
            command: "while true; do sleep 0.05; done".into(),
            run_async: false,
            ..Default::default()
        };
        let target = TurnTarget {
            thread_id: fake.thread.clone(),
            workdir: fake.folder.path().into(),
            model: None,
            options: Vec::new(),
        };
        let message = TurnMessage::Typed("hello".into());
        let choice = fake.choice.clone();
        ws.launch_after_action(action, target, choice, message, Vec::new(), w, cx);
    });
    assert!(on_its_way(&fake, cx, &fake.thread).is_some());
    until(&fake, cx, |fake, cx| there(fake, cx, "setup-cancel"));
    click(&fake, cx, "setup-cancel");
    until(&fake, cx, |fake, cx| {
        fake.act_read(cx, |ws| ws.preparing.is_empty())
    });
    // Nothing is left for the next wait of this chat to show.
    assert!(!fake.act_read(cx, |ws| ws.preparing.has_message(&fake.thread)));
}

#[gpui_kit::test]
fn the_message_reads_as_its_row_will_with_files_and_in_plan_mode(cx: &mut TestAppContext) {
    let fake = ready(cx);
    let file = fake.folder.path().join("notes.txt");
    std::fs::write(&file, "notes").unwrap();
    let origin =
        crate::attachment_preview::PickedAttachment::local(&file, fake.folder.path()).unwrap();
    let draft = ComposerDraft {
        text: "read this".into(),
        files: vec!["notes.txt".into()],
        attachment_origins: [("notes.txt".into(), origin)].into(),
        ..ComposerDraft::default()
    };
    let shown = cx
        .update_window(fake.frame, |_, window, app| {
            fake.workspace.update(app, |ws, cx| {
                ws.interaction_mode = InteractionMode::Plan;
                let (target, choice) = ws.chat_turn(&fake.thread).unwrap_or_else(|| {
                    let target = TurnTarget {
                        thread_id: fake.thread.clone(),
                        workdir: fake.folder.path().into(),
                        model: None,
                        options: Vec::new(),
                    };
                    (target, fake.choice.clone())
                });
                let message = TurnMessage::Composer(draft);
                assert!(ws.launch_turn(target, choice, message, Vec::new(), window, cx));
                ws.preparing
                    .message_after(&fake.thread, &[])
                    .unwrap()
                    .clone()
            })
        })
        .unwrap();
    until(&fake, cx, |fake, cx| !rows(fake, cx).is_empty());
    let real = fake.act_read(cx, |ws| {
        let items = &ws.open.as_ref().unwrap().items;
        (items.iter())
            .find(|item| item.kind == ItemKind::UserMessage)
            .unwrap()
            .clone()
    });
    assert_eq!(shown.text, real.text);
    let files = |item: &Item| {
        let saved = perihelion_core::SentAttachments::from_item(item, &fake.thread).unwrap();
        (saved.entries.into_iter())
            .map(|entry| (entry.name, entry.locator))
            .collect::<Vec<_>>()
    };
    assert!(files(&shown)[0].1.is_some());
    assert_eq!(files(&shown), files(&real));
}

#[gpui_kit::test]
fn a_pane_beside_the_chat_shows_it_too(cx: &mut TestAppContext) {
    let fake = ready(cx);
    waits_for_worktree(&fake, cx, Some("while [ ! -e go ]; do sleep 0.05; done"));
    send(&fake, cx, "hello");
    fake.act(cx, |ws, w, cx| {
        let project = ws.open.as_ref().unwrap().project.id.clone();
        let other = ws
            .engine
            .create_thread(&project, "Other", perihelion_engine::Isolation::ProjectRoot)
            .unwrap()
            .id;
        ws.open_thread(&other, w, cx);
        ws.open_split(&fake.thread, cx);
    });
    let id = on_its_way(&fake, cx, &fake.thread).unwrap();
    assert!(frame(&fake, cx, |window, _| {
        window.try_find(named("split-prompt", &id)).is_some()
    }));
    let dir = fake.act_read(cx, |ws| ws.engine.workdir_of(&fake.thread).unwrap());
    std::fs::write(dir.join("go"), "").unwrap();
    until(&fake, cx, |_, _| {
        !fake.requests("session/prompt").is_empty()
    });
    assert_eq!(on_its_way(&fake, cx, &fake.thread), None);
}

#[gpui_kit::test]
fn each_chat_of_several_models_shows_the_message(cx: &mut TestAppContext) {
    let fake = ready(cx);
    commit(fake.folder.path());
    let (other, _log) = add_other(&fake, cx);
    // Each new chat waits for its setup script.
    fake.act(cx, |ws, w, cx| {
        let action = perihelion_engine::ProjectAction {
            id: "up".into(),
            name: "up".into(),
            command: "while [ ! -e go ]; do sleep 0.05; done".into(),
            run_on_worktree_create: true,
            run_async: false,
            ..Default::default()
        };
        ws.engine
            .update_settings(|s| s.project_actions = vec![action])
            .unwrap();
        ws.reload_agents();
        ws.agent_ix = (ws.agents.iter())
            .position(|a| a.provider == fake.choice.provider)
            .unwrap();
        ws.open.as_mut().unwrap().repository = Some(true);
        let second = ws.agents.iter().find(|a| a.provider == other).unwrap();
        let pick = ModelPick {
            scope: second.provider_scope(),
            model: "default".into(),
            label: "Other model".into(),
        };
        ws.toggle_model_pick(None, pick, cx);
        ws.composer
            .update(cx, |input, cx| input.set_value("compare", w, cx));
        assert!(ws.send(w, cx));
        // The chat it was written in, until the new ones are made.
        let sent = ws.preparing.message_after(&fake.thread, &[]);
        assert_eq!(sent.map(|m| m.text.as_str()), Some("compare"));
    });
    let chats: Vec<ThreadId> = fake.act_read(cx, |ws| {
        (ws.preparing.iter())
            .filter(|chat| **chat != fake.thread)
            .cloned()
            .collect()
    });
    assert_eq!(chats.len(), 2);
    for chat in &chats {
        let sent = fake.act_read(cx, |ws| {
            let sent = ws.preparing.message_after(chat, &[]);
            sent.map(|message| (message.thread_id.clone(), message.text.clone()))
        });
        assert_eq!(sent, Some((chat.clone(), "compare".to_owned())));
        let dir = fake.act_read(cx, |ws| ws.engine.workdir_of(chat).unwrap());
        std::fs::write(dir.join("go"), "").unwrap();
    }
    assert!(!fake.act_read(cx, |ws| ws.preparing.has_message(&fake.thread)));
    until(&fake, cx, |fake, cx| {
        fake.act_read(cx, |ws| ws.preparing.is_empty())
    });
}

#[test]
fn a_chat_read_again_while_preparing_shows_the_message_once() {
    let chat = ThreadId::generate();
    let row = |at, detail: Option<serde_json::Value>| {
        let mut item = perihelion_engine::UserMessageContext::default().pending_item(
            &chat,
            ItemId::generate(),
            "hello".into(),
            at,
        );
        item.detail = detail;
        item
    };
    let mut preparing = super::super::sent_message::Preparing::default();
    preparing.insert(chat.clone());
    preparing.put(row(10, None));
    let earlier = row(9, None);
    let background = row(11, Some(serde_json::json!({"background": true})));
    assert!(
        preparing
            .message_after(&chat, &[earlier.clone(), background])
            .is_some()
    );
    assert!(
        preparing
            .message_after(&chat, &[earlier, row(10, None)])
            .is_none()
    );
}
