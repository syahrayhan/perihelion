use std::sync::{Arc, Mutex};

use super::super::shortcuts::tests::memory_window;
use super::*;
use crate::review_comment::ReviewComment;
use crate::voice::fake::Fake;
use crate::workspace::references::ChatReference;
use gpui_kit::{AnyWindowHandle, TestAppContext, test::TestWindowExt as _};

type Owner = Entity<Workspace>;

struct Setup {
    owner: Owner,
    window: AnyWindowHandle,
    ids: Vec<ThreadId>,
    fake: Fake,
    _dirs: Box<dyn std::any::Any>,
}

fn setup(cx: &mut TestAppContext, destination: Option<Destination>) -> Setup {
    let (owner, window, ids, dirs) = memory_window(cx, &["One", "Two", "Three"]);
    let fake = Fake::default();
    cx.update(|app| voice::install(Arc::new(fake.clone()), app));
    cx.update_window(window, |_, w, app| {
        owner.update(app, |view, cx| {
            view.settings = view
                .engine
                .update_settings(|s| s.voice.destination = destination)
                .unwrap();
            view.open_thread(&ids[0], w, cx);
            view.composer.update(cx, |input, cx| {
                input.focus(w, cx);
                // Typed, so the cursor is after it.
                input.replace("Please".to_owned(), w, cx);
            });
        });
        w.render_frame(app);
    })
    .unwrap();
    Setup {
        owner,
        window,
        ids,
        fake,
        _dirs: Box::new(dirs),
    }
}

impl Setup {
    fn step(&self, cx: &mut TestAppContext, act: impl FnOnce(&mut Window, &mut App)) {
        cx.update_window(self.window, |_, w, app| {
            act(w, app);
            w.render_frame(app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(self.window, |_, w, app| w.render_frame(app))
            .unwrap();
    }

    fn click(&self, cx: &mut TestAppContext, id: &'static str) {
        self.step(cx, |w, app| w.click(id, app));
    }

    fn draft(&self, cx: &mut TestAppContext) -> String {
        cx.update(|app| self.owner.read(app).composer.read(app).value().to_string())
    }

    /// The text and files waiting in the draft of chat `ix`.
    fn parked(&self, cx: &mut TestAppContext, ix: usize) -> (String, Vec<String>) {
        cx.update(|app| {
            let draft = self.owner.read(app).drafts.get(&self.ids[ix]);
            draft.map_or_else(Default::default, |d| (d.text.clone(), d.files.clone()))
        })
    }

    fn notice(&self, cx: &mut TestAppContext) -> String {
        cx.update(|app| {
            let notice = self.owner.read(app).notice.clone();
            notice.map_or_else(String::new, |n| n.to_string())
        })
    }

    fn update<R>(
        &self,
        cx: &mut TestAppContext,
        act: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) -> R,
    ) -> R {
        cx.update_window(self.window, |_, w, app| {
            self.owner.update(app, |view, cx| act(view, w, cx))
        })
        .unwrap()
    }

    /// Records in chat One, ends it with `stop`, then at once opens chat Two
    /// and records there, before One's answer is in.
    fn stop_then_record_elsewhere(&self, cx: &mut TestAppContext, stop: &'static str) {
        let two = self.ids[1].clone();
        let (owner, window) = (self.owner.clone(), self.window);
        self.step(cx, move |w, app| {
            w.click(stop, app);
            owner.update(app, |view, cx| view.open_thread(&two, w, cx));
            w.render_frame(app);
            w.click("dictate", app);
            assert_eq!(window, w.window_handle());
        });
    }

    fn open_microphones(&self) -> usize {
        self.fake.0.lock().unwrap().open
    }
}

#[gpui_kit::test]
fn without_a_destination_the_button_opens_setup_and_records_nothing(cx: &mut TestAppContext) {
    let t = setup(cx, None);
    t.click(cx, "dictate");
    cx.update(|app| assert!(t.owner.read(app).panel == Panel::Settings));
    assert!(t.fake.0.lock().unwrap().opened.is_empty());
}

#[gpui_kit::test]
fn stop_writes_at_the_cursor_and_sends_nothing(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.click(cx, "dictate");
    assert_eq!(t.open_microphones(), 1);
    cx.executor().advance_clock(Duration::from_millis(250));
    cx.run_until_parked();
    t.click(cx, "dictation-stop");
    assert_eq!(t.open_microphones(), 0);
    assert_eq!(t.draft(cx), "Please ship the fix");
    cx.update(|app| {
        let view = t.owner.read(app).engine.thread_view(&t.ids[0]).unwrap();
        assert!(view.items.is_empty(), "nothing was sent");
    });
}

#[gpui_kit::test]
fn escape_discards_and_leaving_the_chat_keeps_what_was_said(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.click(cx, "dictate");
    t.step(cx, |w, app| w.press("escape", app));
    assert_eq!(t.open_microphones(), 0);
    assert_eq!(t.draft(cx), "Please");

    t.click(cx, "dictate");
    assert_eq!(t.open_microphones(), 1);
    cx.update_window(t.window, |_, w, app| {
        t.owner
            .update(app, |view, cx| view.open_thread(&t.ids[1], w, cx));
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(t.open_microphones(), 0);
    assert_eq!(t.parked(cx, 0).0, "Please ship the fix");
    assert_eq!(t.draft(cx), "");
}

#[gpui_kit::test]
fn the_shortcut_toggles_and_a_hold_ends_on_release(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    let chord = if cfg!(target_os = "macos") {
        "cmd-shift-d"
    } else {
        "ctrl-shift-d"
    };
    let press = |cx: &mut TestAppContext| t.step(cx, |w, app| w.press(chord, app));
    let release = |cx: &mut TestAppContext| {
        cx.update_window(t.window, |_, _, app| {
            t.owner
                .update(app, |view, cx| view.dictation_key_released(None, cx));
        })
        .unwrap();
        cx.run_until_parked();
    };
    // A tap keeps recording; the next tap stops.
    press(cx);
    release(cx);
    assert_eq!(t.open_microphones(), 1);
    press(cx);
    assert_eq!(t.open_microphones(), 0);
    assert_eq!(t.draft(cx), "Please ship the fix");
    release(cx);

    cx.update(|app| {
        t.owner.update(app, |view, _| {
            view.settings.voice.shortcut = perihelion_engine::ShortcutMode::Hold;
        })
    });
    // Key down alone: `press` also lets go.
    cx.update_window(t.window, |_, w, app| {
        t.owner
            .update(app, |view, cx| view.toggle_dictation(true, w, cx));
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(t.open_microphones(), 1);
    release(cx);
    assert_eq!(t.open_microphones(), 0);
}

#[gpui_kit::test]
fn a_refused_microphone_offers_system_settings(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.fake.0.lock().unwrap().deny_microphone = true;
    t.click(cx, "dictate");
    assert!(t.fake.0.lock().unwrap().opened.is_empty());
    cx.update(|app| {
        let dictation = &t.owner.read(app).dictation;
        assert!(dictation.denied.is_some() && dictation.sessions.is_empty());
    });
}

#[gpui_kit::test]
fn off_hides_the_button_and_ignores_the_shortcut(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Off));
    cx.update_window(t.window, |_, w, app| {
        assert!(w.try_find("dictate").is_none());
        w.press("cmd-shift-d", app);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(t.fake.0.lock().unwrap().opened.is_empty());
}

#[test]
fn a_recording_is_written_only_to_be_attached() {
    let written = write_recording(&[1, 2, 3]).unwrap();
    let path = written.0.clone().unwrap();
    assert_eq!(
        std::fs::read(&path).unwrap(),
        perihelion_engine::wav(&[1, 2, 3])
    );
    // Nobody took it, as when the workspace went during the write.
    drop(written);
    assert!(!path.exists() && !path.parent().unwrap().exists());
}

#[gpui_kit::test]
fn one_chats_words_never_reach_another(cx: &mut TestAppContext) {
    for (cleanup, stop) in [
        (false, "dictation-stop"),
        (true, "dictation-stop"),
        (false, "send"),
        (true, "send"),
    ] {
        let t = setup(cx, Some(Destination::Mac));
        t.update(cx, |view, _, _| view.settings.voice.cleanup = cleanup);
        t.click(cx, "dictate");
        t.stop_then_record_elsewhere(cx, stop);
        assert_eq!(t.parked(cx, 0).0, "Please ship the fix", "{cleanup} {stop}");
        assert_eq!(t.draft(cx), "");
        assert_eq!(t.open_microphones(), 1, "Two is still recording");
        cx.update(|app| {
            let engine = &t.owner.read(app).engine;
            for id in &t.ids {
                assert!(engine.thread_view(id).unwrap().items.is_empty());
            }
        });
        if stop == "send" {
            assert!(t.notice(cx).contains("waits in “One”"), "{}", t.notice(cx));
        }
    }
}

#[gpui_kit::test]
fn a_recording_left_behind_is_attached_to_its_own_chat(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.update(cx, |view, w, cx| {
        view.start_dictation(None, None, false, None, w, cx)
    });
    cx.run_until_parked();
    t.step(cx, |_, _| {});
    t.stop_then_record_elsewhere(cx, "dictation-stop");
    let (_, files) = t.parked(cx, 0);
    assert_eq!(files.len(), 1, "{files:?}");
    assert!(files[0].ends_with("recording.wav"));
    cx.update(|app| assert!(t.owner.read(app).attached_files.is_empty()));
    std::fs::remove_file(&files[0]).unwrap();
}

#[gpui_kit::test]
fn words_for_a_chat_that_is_gone_are_quoted_in_a_notice(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.click(cx, "dictate");
    t.update(cx, |view, w, cx| {
        let id = view.dictating().unwrap().id;
        view.finish_dictation(id, cx);
        view.open_thread(&t.ids[1], w, cx);
        view.engine.store().delete_thread(&t.ids[0]).unwrap();
    });
    cx.run_until_parked();
    assert!(t.notice(cx).contains("ship the fix"), "{}", t.notice(cx));
}

#[gpui_kit::test]
fn a_silent_or_unplugged_microphone_still_ends_the_recording(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.fake.0.lock().unwrap().silent = true;
    t.click(cx, "dictate");
    cx.executor().advance_clock(LIMIT + POLL);
    cx.run_until_parked();
    assert_eq!(t.open_microphones(), 0, "ended by the clock");
    assert!(t.notice(cx).contains("No speech"), "{}", t.notice(cx));

    t.fake.0.lock().unwrap().silent = false;
    t.click(cx, "dictate");
    t.fake.0.lock().unwrap().unplug = true;
    cx.executor().advance_clock(POLL * 2);
    cx.run_until_parked();
    assert_eq!(t.open_microphones(), 0);
    assert_eq!(t.draft(cx), "Please ship the fix");
    assert!(
        t.notice(cx).contains("Recording stopped"),
        "{}",
        t.notice(cx)
    );
}

#[gpui_kit::test]
fn send_ends_a_recording_even_with_an_empty_composer(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.update(cx, |view, w, cx| {
        view.composer
            .update(cx, |input, cx| input.set_value("", w, cx));
        // Keeps the send from starting an agent.
        view.paste.attaching.insert(t.ids[0].clone(), 1);
    });
    t.click(cx, "dictate");
    t.click(cx, "send");
    assert_eq!(t.open_microphones(), 0);
    assert_eq!(t.draft(cx), "ship the fix");
}

#[gpui_kit::test]
fn a_recording_alone_is_a_message(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.update(cx, |view, w, cx| {
        view.composer
            .update(cx, |input, cx| input.set_value("", w, cx));
        view.start_dictation(None, None, false, None, w, cx);
    });
    cx.run_until_parked();
    t.update(cx, |view, _, _| {
        // A running turn: the message is queued, so no agent is started.
        view.settings.queue_follow_ups = true;
        view.open.as_mut().unwrap().running = Some("turn".into());
    });
    t.update(cx, |view, w, cx| view.submit(w, cx));
    cx.run_until_parked();
    let files = t.update(cx, |view, _, _| {
        let queued: Vec<_> = view.queue.drafts().map(|(_, d)| d.files.clone()).collect();
        assert_eq!(queued.len(), 1, "queued: {:?}", view.notice);
        queued[0].clone()
    });
    assert!(files[0].ends_with("recording.wav"));
    std::fs::remove_file(&files[0]).unwrap();
}

#[gpui_kit::test]
fn a_removed_recording_leaves_no_file(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    let record = |cx: &mut TestAppContext| {
        t.update(cx, |view, w, cx| {
            view.start_dictation(None, None, false, None, w, cx)
        });
        cx.run_until_parked();
        t.step(cx, |_, _| {});
        t.click(cx, "dictation-stop");
        t.update(cx, |view, _, _| {
            PathBuf::from(view.attached_files[0].clone())
        })
    };
    let removed = record(cx);
    assert!(removed.exists());
    t.click(cx, "detach-0");
    assert!(!removed.exists(), "removed from the composer");

    let discarded = record(cx);
    t.update(cx, |view, w, cx| {
        view.open_thread(&t.ids[1], w, cx);
        view.discard_draft(&t.ids[0], w, cx);
    });
    assert!(discarded.exists(), "undo can still bring it back");
    t.update(cx, |view, w, cx| view.undo_last(w, cx));
    cx.executor().advance_clock(Duration::from_secs(10));
    cx.run_until_parked();
    assert!(discarded.exists(), "brought back");
    t.update(cx, |view, w, cx| view.discard_draft(&t.ids[0], w, cx));
    cx.executor().advance_clock(Duration::from_secs(10));
    cx.run_until_parked();
    assert!(!discarded.exists(), "the undo lapsed");
}

#[test]
fn a_discarded_permission_wait_opens_no_microphone() {
    let fake = Fake::default();
    let opened = open(&fake, Some(Destination::Mac), &[], &AtomicBool::new(true));
    assert!(matches!(opened, Opened::Failed(_)));
    assert!(fake.0.lock().unwrap().opened.is_empty());
}

/// A running turn with queueing on: what is sent can be read from the queue,
/// and no agent is started.
fn queueing(t: &Setup, cx: &mut TestAppContext) {
    t.update(cx, |view, _, _| {
        view.settings.queue_follow_ups = true;
        view.open.as_mut().unwrap().running = Some("turn".into());
    });
}

fn queued(t: &Setup, cx: &mut TestAppContext) -> Vec<String> {
    t.update(cx, |view, _, _| {
        view.queue.drafts().map(|(_, d)| d.text.clone()).collect()
    })
}

#[gpui_kit::test]
fn a_send_while_the_words_are_coming_waits_for_them(cx: &mut TestAppContext) {
    for (cleanup, raw, stop) in [false, true].into_iter().flat_map(|cleanup| {
        [
            (false, "send"),
            (false, "stop"),
            (true, "send"),
            (true, "stop"),
        ]
        .map(|(raw, stop)| (cleanup, raw, stop))
    }) {
        let t = setup(cx, Some(Destination::Mac));
        t.update(cx, |view, w, cx| {
            view.settings.voice.cleanup = cleanup;
            if raw {
                view.start_dictation(None, None, false, None, w, cx);
            } else {
                view.toggle_dictation(false, w, cx);
            }
        });
        cx.run_until_parked();
        queueing(&t, cx);
        // Nothing runs in between: the answer is not in at the second press.
        t.update(cx, |view, w, cx| {
            if stop == "send" {
                view.submit(w, cx);
            } else {
                let id = view.dictating().unwrap().id;
                view.finish_dictation(id, cx);
            }
            view.submit(w, cx);
            assert!(
                view.queue.drafts().next().is_none(),
                "{cleanup} {raw} {stop}"
            );
        });
        cx.run_until_parked();
        let sent = queued(&t, cx);
        assert_eq!(sent.len(), 1, "{cleanup} {raw} {stop}: {sent:?}");
        assert_eq!(sent[0], if raw { "Please" } else { "Please ship the fix" });
        let files = t.update(cx, |view, _, _| {
            view.queue.drafts().next().unwrap().1.files.clone()
        });
        assert_eq!(files.len(), usize::from(raw));
        for file in files {
            std::fs::remove_file(file).unwrap();
        }
    }
}

#[gpui_kit::test]
fn the_send_chord_and_steer_keep_their_kind(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.click(cx, "dictate");
    queueing(&t, cx);
    t.update(cx, |view, w, cx| {
        view.send_chord(w, cx);
        assert_eq!(
            view.dictating().unwrap().send.as_ref().unwrap().0,
            SendAs::Chord
        );
        view.steer(w, cx);
        assert_eq!(
            view.dictating().unwrap().send.as_ref().unwrap().0,
            SendAs::Steer
        );
    });
}

#[gpui_kit::test]
fn a_recording_alone_can_steer(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.update(cx, |view, w, cx| {
        view.composer
            .update(cx, |input, cx| input.set_value("", w, cx));
        view.start_dictation(None, None, false, None, w, cx);
    });
    cx.run_until_parked();
    t.step(cx, |_, _| {});
    t.click(cx, "dictation-stop");
    queueing(&t, cx);
    let file = t.update(cx, |view, w, cx| {
        view.steer(w, cx);
        let queued: Vec<_> = view.queue.drafts().map(|(_, d)| d.files.clone()).collect();
        assert_eq!(queued.len(), 1, "{:?}", view.notice);
        queued[0][0].clone()
    });
    std::fs::remove_file(file).unwrap();
}

#[gpui_kit::test]
fn what_is_still_being_heard_follows_the_draft_to_its_new_chat(cx: &mut TestAppContext) {
    for (raw, deferred) in [(false, false), (true, false), (false, true)] {
        let t = setup(cx, Some(Destination::Mac));
        t.update(cx, |view, w, cx| {
            if raw {
                view.start_dictation(None, None, false, None, w, cx);
            } else {
                view.toggle_dictation(false, w, cx);
            }
        });
        cx.run_until_parked();
        t.update(cx, |view, w, cx| {
            let id = view.dictating().unwrap().id;
            if deferred {
                view.deliver_dictation(id, Heard::Words("ship the fix".into()), cx);
            } else {
                view.finish_dictation(id, cx);
            }
            view.moving_draft = Some(t.ids[0].clone());
            view.open_thread(&t.ids[1], w, cx);
            view.land_moving_draft(w, cx);
        });
        cx.run_until_parked();
        assert_eq!(t.parked(cx, 0).0, "", "{raw} {deferred}");
        if raw {
            assert_eq!(t.draft(cx), "Please");
            let file = t.update(cx, |view, _, _| view.attached_files[0].clone());
            std::fs::remove_file(file).unwrap();
        } else {
            assert_eq!(t.draft(cx), "Please ship the fix", "{deferred}");
        }
    }
}

#[gpui_kit::test]
fn a_discarded_transcription_is_stopped(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.click(cx, "dictate");
    t.update(cx, |view, _, cx| {
        let id = view.dictating().unwrap().id;
        view.finish_dictation(id, cx);
        view.cancel_session(id, cx);
    });
    cx.run_until_parked();
    assert!(t.fake.0.lock().unwrap().cancelled);
    assert_eq!(t.draft(cx), "Please");
}

#[gpui_kit::test]
fn the_start_of_what_was_said_is_not_sent_by_itself(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.fake.0.lock().unwrap().stops_early = true;
    t.click(cx, "dictate");
    queueing(&t, cx);
    t.update(cx, |view, w, cx| view.submit(w, cx));
    cx.run_until_parked();
    assert!(queued(&t, cx).is_empty());
    assert_eq!(t.draft(cx), "Please ship the fix");
    assert!(t.notice(cx).contains("Not sent"), "{}", t.notice(cx));
}

#[gpui_kit::test]
fn a_prompt_of_the_apps_own_does_not_take_the_words(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.click(cx, "dictate");
    queueing(&t, cx);
    t.update(cx, |view, w, cx| {
        let id = view.dictating().unwrap().id;
        view.finish_dictation(id, cx);
        let comment = crate::review_comment::ReviewComment::on_file("a.txt", "x", 1, 1, "Why");
        view.review_comments
            .update(cx, |list, _| list.extend(comment));
        view.interaction_mode = InteractionMode::Plan;
        view.run_workflow_here("Do the thing".into(), w, cx);
        view.run_slash(SlashCommand::Tour, "", w, cx);
        view.approve_plan(w, cx);
        assert_eq!(view.interaction_mode, InteractionMode::Plan);
    });
    assert!(t.notice(cx).contains("dictation"), "{}", t.notice(cx));
    cx.run_until_parked();
    assert!(queued(&t, cx).is_empty());
    assert_eq!(t.draft(cx), "Please ship the fix");
    t.update(cx, |view, _, cx| {
        assert_eq!(view.review_comments.read(cx).len(), 1)
    });
}

#[gpui_kit::test]
fn the_draft_is_frozen_until_it_goes_out(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.click(cx, "dictate");
    queueing(&t, cx);
    t.update(cx, |view, w, cx| {
        view.composer.update(cx, |input, cx| input.focus(w, cx));
        view.submit(w, cx);
        assert!(view.dictation_sends());
    });
    cx.update_window(t.window, |_, w, app| {
        w.render_frame(app);
        w.input(" and the nex", app);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(queued(&t, cx), ["Please ship the fix"]);
    // With "Steer" the words go ahead of anything waiting.
    let t = setup(cx, Some(Destination::Mac));
    t.click(cx, "dictate");
    queueing(&t, cx);
    t.update(cx, |view, w, cx| {
        view.settings.queue_follow_ups = false;
        view.submit(w, cx);
    });
    cx.run_until_parked();
    assert_eq!(t.draft(cx), "");
    assert_eq!(queued(&t, cx), ["Please ship the fix"]);
}

#[gpui_kit::test]
fn a_draft_that_was_replaced_is_not_sent(cx: &mut TestAppContext) {
    type Act = fn(&mut Workspace, &ThreadId, &mut Window, &mut Context<Workspace>);
    let acts: [(Act, &str); 3] = [
        (|view, id, w, cx| view.discard_draft(id, w, cx), ""),
        (
            |view, _, w, cx| view.mention_file("src/a.rs", w, cx),
            "Please @src/a.rs ship the fix",
        ),
        (
            |view, _, w, cx| {
                let old = drafts::ComposerDraft {
                    text: "Queued".into(),
                    ..Default::default()
                };
                view.apply_composer_draft(old, false, w, cx);
            },
            "ship the fix Queued",
        ),
    ];
    for (act, left) in acts {
        let t = setup(cx, Some(Destination::Mac));
        t.click(cx, "dictate");
        queueing(&t, cx);
        t.update(cx, |view, w, cx| {
            view.submit(w, cx);
            act(view, &t.ids[0], w, cx);
        });
        cx.run_until_parked();
        assert!(queued(&t, cx).is_empty(), "{left}");
        assert_eq!(t.draft(cx), left);
        assert_eq!(t.open_microphones(), 0);
        assert_eq!(t.notice(cx).contains("Not sent"), !left.is_empty());
    }
}

#[gpui_kit::test]
fn settings_do_not_move_where_the_words_land(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.click(cx, "dictate");
    t.update(cx, |view, w, cx| {
        view.composer.update(cx, |input, cx| {
            input.set_value("alpha OMEGA", w, cx);
            input.set_cursor_position(gpui_kit::component::input::Position::new(0, 6), w, cx);
        });
        view.open_settings(w, cx);
    });
    cx.executor().advance_clock(POLL * 2);
    cx.run_until_parked();
    assert_eq!(t.draft(cx), "alpha ship the fix OMEGA");
}

#[gpui_kit::test]
fn a_microphone_granted_with_settings_open_is_not_kept(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.update(cx, |view, w, cx| {
        view.toggle_dictation(false, w, cx);
        view.open_settings(w, cx);
    });
    cx.run_until_parked();
    assert_eq!(t.open_microphones(), 0);
    assert_eq!(t.fake.0.lock().unwrap().recognized, 0);
    cx.update(|app| assert!(t.owner.read(app).dictation.sessions.is_empty()));
}

#[gpui_kit::test]
fn skip_during_cleanup_writes_the_words_as_heard(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    t.click(cx, "dictate");
    t.step(cx, |_, app| {
        t.owner.update(app, |view, cx| {
            let id = view.dictating().unwrap().id;
            view.session(id).unwrap().phase = Phase::Cleaning("raw words".into());
            cx.notify();
        });
    });
    t.click(cx, "dictation-skip");
    assert_eq!(t.draft(cx), "Please raw words");
    assert_eq!(t.open_microphones(), 0);
}

/// A comment box of its own, as the diff and pull request views make them.
fn comment_box(t: &Setup, cx: &mut TestAppContext) -> Entity<InputState> {
    t.update(cx, |_, w, cx| {
        let input = cx.new(|cx| InputState::new(w, cx));
        input.update(cx, |input, cx| {
            input.focus(w, cx);
            input.replace("Note:".to_owned(), w, cx);
        });
        input
    })
}

fn box_text(cx: &mut TestAppContext, input: &Entity<InputState>) -> String {
    cx.update(|app| input.read(app).value().to_string())
}

#[gpui_kit::test]
fn a_box_gets_its_words_wherever_the_focus_went_and_its_send_waits(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    let input = comment_box(&t, cx);
    let into = crate::dictate_box::TextBox::from(&input);
    let start = into.clone();
    t.update(cx, move |view, w, cx| {
        view.dictate_into(start, false, w, cx)
    });
    cx.run_until_parked();
    assert_eq!(t.open_microphones(), 1);
    // One recording at a time, so the composer's microphone stays shut.
    t.update(cx, |view, w, cx| view.toggle_dictation(false, w, cx));
    cx.run_until_parked();
    assert_eq!(t.open_microphones(), 1);
    // The focus moves to the composer, and the box's send is pressed.
    let sent = Arc::new(Mutex::new(None));
    let (seen, of, read) = (sent.clone(), input.entity_id(), input.clone());
    t.update(cx, move |view, w, cx| {
        view.composer.update(cx, |input, cx| input.focus(w, cx));
        let then = move |_: &mut Window, cx: &mut App| {
            *seen.lock().unwrap() = Some(read.read(cx).value().to_string());
        };
        view.box_takes_send(of, Box::new(then), cx);
    });
    cx.run_until_parked();
    assert_eq!(t.open_microphones(), 0);
    assert_eq!(box_text(cx, &input), "Note: ship the fix");
    assert_eq!(sent.lock().unwrap().as_deref(), Some("Note: ship the fix"));
    assert_eq!(t.draft(cx), "Please");
}

#[gpui_kit::test]
fn a_boxs_send_stays_in_the_chat_it_was_pressed_in(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    let input = comment_box(&t, cx);
    let into = crate::dictate_box::TextBox::from(&input);
    t.update(cx, move |view, w, cx| view.dictate_into(into, false, w, cx));
    cx.run_until_parked();
    let sent = Arc::new(Mutex::new(false));
    let (seen, of, two) = (sent.clone(), input.entity_id(), t.ids[1].clone());
    t.update(cx, move |view, w, cx| {
        view.box_takes_send(of, Box::new(move |_, _| *seen.lock().unwrap() = true), cx);
        view.open_thread(&two, w, cx);
    });
    cx.run_until_parked();
    assert!(!*sent.lock().unwrap());
    assert_eq!(t.notice(cx), crate::dictate_box::NOT_SENT);
    assert_eq!(box_text(cx, &input), "Note: ship the fix");
}

#[gpui_kit::test]
fn a_boxs_send_never_adds_the_comment_to_other_lines(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    let anchor = |line| ReviewComment::file_anchor("a.rs", "one\ntwo\n", line, line);
    let input = t.update(cx, |view, w, cx| {
        view.file_box.update(cx, |b, cx| b.open(anchor(1), w, cx));
        view.file_box.read(cx).input.clone()
    });
    let into = crate::dictate_box::TextBox::from(&input);
    t.update(cx, move |view, w, cx| view.dictate_into(into, false, w, cx));
    cx.run_until_parked();
    // Add is pressed, and other lines picked while the words are written.
    t.update(cx, |view, _, cx| {
        view.file_box.update(cx, |b, cx| b.submit(cx));
    });
    t.update(cx, |view, w, cx| {
        view.file_box.update(cx, |b, cx| b.open(anchor(2), w, cx));
    });
    cx.run_until_parked();
    cx.update(|app| assert!(t.owner.read(app).review_comments.read(app).is_empty()));
    assert_eq!(box_text(cx, &input), "ship the fix");
}

#[gpui_kit::test]
fn words_for_a_comment_on_lines_follow_their_chat(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    // Nothing typed yet: the box would be forgotten with the chat.
    let input = t.update(cx, |view, w, cx| {
        let anchor = ReviewComment::file_anchor("a.rs", "one\n", 1, 1);
        view.file_box.update(cx, |b, cx| b.open(anchor, w, cx));
        view.file_box.read(cx).input.clone()
    });
    let into = crate::dictate_box::TextBox::from(&input);
    t.update(cx, move |view, w, cx| view.dictate_into(into, false, w, cx));
    cx.run_until_parked();
    let two = t.ids[1].clone();
    t.update(cx, move |view, w, cx| view.open_thread(&two, w, cx));
    cx.run_until_parked();
    assert_eq!(box_text(cx, &input), "", "not in the other chat's box");
    let one = t.ids[0].clone();
    t.update(cx, move |view, w, cx| view.open_thread(&one, w, cx));
    assert_eq!(box_text(cx, &input), "ship the fix");
}

#[gpui_kit::test]
fn words_for_a_citations_comment_reach_the_chat_that_was_left(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    let two = t.ids[1].clone();
    let id = t.update(cx, |view, w, cx| {
        let id = "cite-1".to_owned();
        let quote = super::super::cite::Citation {
            id: id.clone(),
            message: ItemId::generate(),
            text: "quoted".into(),
            comment: String::new(),
        };
        let thread = view.open.as_ref().unwrap().thread.id.clone();
        view.attached_references
            .push(ChatReference::cite(thread, quote));
        view.open_thread(&two, w, cx);
        view.comment_cite(&id, "said".into(), cx);
        id
    });
    cx.update(|app| {
        let draft = &t.owner.read(app).drafts[&t.ids[0]];
        let quote = draft.references[0].quote.as_ref().unwrap();
        assert_eq!(
            (quote.id.as_str(), quote.comment.as_str()),
            (id.as_str(), "said")
        );
    });
}

#[gpui_kit::test]
fn a_boxs_send_pressed_while_its_words_are_written_waits_for_them(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    let input = comment_box(&t, cx);
    let into = crate::dictate_box::TextBox::from(&input);
    t.update(cx, move |view, w, cx| view.dictate_into(into, false, w, cx));
    cx.run_until_parked();
    let id = t.update(cx, |view, _, cx| {
        let id = view.boxed().unwrap().id;
        view.session(id).unwrap().phase = Phase::Cleaning("raw words".into());
        cx.notify();
        id
    });
    cx.run_until_parked();
    // The box holds text already, and Send is pressed now.
    let sent = Arc::new(Mutex::new(None));
    let (seen, of, pressed) = (sent.clone(), input.entity_id(), input.clone());
    t.update(cx, move |_, _, cx| {
        pressed.update(cx, |input, cx| {
            let send = move |input: &mut InputState, _: &mut Context<InputState>| {
                *seen.lock().unwrap() = Some(input.value().to_string());
            };
            crate::dictate_box::send(of, input, cx, |_, _| (), send);
        });
    });
    cx.run_until_parked();
    assert_eq!(*sent.lock().unwrap(), None);
    t.update(cx, move |view, _, cx| view.skip_cleanup(id, cx));
    cx.run_until_parked();
    assert_eq!(sent.lock().unwrap().as_deref(), Some("Note: raw words"));
}

#[gpui_kit::test]
fn a_boxs_recording_can_be_stopped_where_the_composer_is_not(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    let input = comment_box(&t, cx);
    let into = crate::dictate_box::TextBox::from(&input);
    t.update(cx, move |view, w, cx| view.dictate_into(into, false, w, cx));
    cx.run_until_parked();
    t.step(cx, |w, app| {
        t.owner.update(app, |view, cx| view.open_settings(w, cx));
    });
    assert_eq!(t.open_microphones(), 1);
    t.click(cx, "dictation-stop-away");
    assert_eq!(t.open_microphones(), 0);
    assert_eq!(box_text(cx, &input), "Note: ship the fix");
}

#[gpui_kit::test]
fn leaving_the_chat_closes_a_boxs_microphone_and_keeps_its_words(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    let input = comment_box(&t, cx);
    let into = crate::dictate_box::TextBox::from(&input);
    t.update(cx, move |view, w, cx| view.dictate_into(into, false, w, cx));
    cx.run_until_parked();
    let two = t.ids[1].clone();
    t.update(cx, move |view, w, cx| view.open_thread(&two, w, cx));
    cx.run_until_parked();
    assert_eq!(t.open_microphones(), 0);
    assert_eq!(box_text(cx, &input), "Note: ship the fix");
}

#[gpui_kit::test]
fn words_for_a_cancelled_line_comment_never_reach_the_next_one(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    let anchor = |line| ReviewComment::file_anchor("a.rs", "one\ntwo\n", line, line);
    let input = t.update(cx, |view, w, cx| {
        view.file_box.update(cx, |b, cx| b.open(anchor(1), w, cx));
        view.file_box.read(cx).input.clone()
    });
    let into = crate::dictate_box::TextBox::from(&input);
    t.update(cx, move |view, w, cx| view.dictate_into(into, false, w, cx));
    cx.run_until_parked();
    assert_eq!(t.open_microphones(), 1);
    t.update(cx, |view, _, cx| {
        view.file_box.update(cx, |b, cx| b.cancel(cx));
    });
    assert_eq!(t.open_microphones(), 0);
    t.update(cx, |view, w, cx| {
        view.file_box.update(cx, |b, cx| b.open(anchor(2), w, cx));
    });
    cx.run_until_parked();
    assert_eq!(box_text(cx, &input), "");
    cx.update(|app| assert!(t.owner.read(app).boxed().is_none()));
}

#[gpui_kit::test]
fn a_cancelled_box_keeps_what_was_said_in_the_chat_that_was_left(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    let anchor = |line| ReviewComment::file_anchor("a.rs", "one\ntwo\n", line, line);
    let input = t.update(cx, |view, w, cx| {
        view.file_box.update(cx, |b, cx| b.open(anchor(1), w, cx));
        view.file_box.read(cx).input.clone()
    });
    let into = crate::dictate_box::TextBox::from(&input);
    t.update(cx, move |view, w, cx| view.dictate_into(into, false, w, cx));
    cx.run_until_parked();
    // Chat Two uses the same box for a comment of its own, and gives it up.
    let two = t.ids[1].clone();
    t.update(cx, move |view, w, cx| {
        view.open_thread(&two, w, cx);
        view.file_box.update(cx, |b, cx| {
            b.open(anchor(2), w, cx);
            b.cancel(cx);
        });
    });
    cx.run_until_parked();
    let one = t.ids[0].clone();
    t.update(cx, move |view, w, cx| view.open_thread(&one, w, cx));
    assert_eq!(box_text(cx, &input), "ship the fix");
}

#[gpui_kit::test]
fn a_boxs_recording_can_be_stopped_with_the_panel_over_the_chat(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    let input = comment_box(&t, cx);
    let into = crate::dictate_box::TextBox::from(&input);
    t.update(cx, move |view, w, cx| view.dictate_into(into, false, w, cx));
    cx.run_until_parked();
    t.step(cx, |w, app| {
        t.owner.update(app, |view, cx| {
            view.open_surface(Surface::Files, w, cx);
            view.toggle_panel_size(w, cx);
            assert!(view.right_panel_maximized());
        });
    });
    t.click(cx, "dictation-stop-away");
    assert_eq!(t.open_microphones(), 0);
    assert_eq!(box_text(cx, &input), "Note: ship the fix");
}

fn line(line: usize) -> ReviewComment {
    ReviewComment::file_anchor("a.rs", "one\ntwo\n", line, line)
}

/// Dictates into chat One's file comment box on line 1, holding `typed`, then
/// opens chat Two. The words are not in: nothing has run since.
fn left_while_dictating(t: &Setup, cx: &mut TestAppContext, typed: &str) -> Entity<InputState> {
    let input = t.update(cx, |view, w, cx| {
        view.file_box.update(cx, |b, cx| b.open(line(1), w, cx));
        let input = view.file_box.read(cx).input.clone();
        input.update(cx, |input, cx| input.replace(typed.to_owned(), w, cx));
        input
    });
    let into = crate::dictate_box::TextBox::from(&input);
    t.update(cx, move |view, w, cx| view.dictate_into(into, false, w, cx));
    cx.run_until_parked();
    assert_eq!(t.open_microphones(), 1);
    go(t, cx, 1);
    assert_eq!(t.open_microphones(), 0);
    input
}

fn go(t: &Setup, cx: &mut TestAppContext, ix: usize) {
    let id = t.ids[ix].clone();
    t.update(cx, move |view, w, cx| view.open_thread(&id, w, cx));
}

fn open_line(t: &Setup, cx: &mut TestAppContext, at: usize) {
    t.update(cx, move |view, w, cx| {
        view.file_box.update(cx, |b, cx| b.open(line(at), w, cx));
    });
}

fn cancel_box(t: &Setup, cx: &mut TestAppContext) {
    t.update(cx, |view, _, cx| {
        view.file_box.update(cx, |b, cx| b.cancel(cx));
    });
}

/// The comments on the message on screen, as their first line and text.
fn comments(t: &Setup, cx: &mut TestAppContext) -> Vec<(usize, String)> {
    t.update(cx, |view, _, cx| {
        let list = view.review_comments.read(cx);
        list.iter()
            .map(|c| (c.start_index, c.text.clone()))
            .collect()
    })
}

#[gpui_kit::test]
fn a_box_cancelled_after_the_return_ends_its_dictation(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    let input = left_while_dictating(&t, cx, "Note:");
    go(&t, cx, 0);
    assert_eq!(box_text(cx, &input), "Note:");
    // The box shows the session on its own lines only.
    for (at, shows) in [(1, true), (2, false), (1, true)] {
        open_line(&t, cx, at);
        cx.update(|app| {
            assert_eq!(
                crate::dictate_box::on(input.entity_id(), app),
                shows,
                "{at}"
            )
        });
    }
    cancel_box(&t, cx);
    open_line(&t, cx, 2);
    cx.run_until_parked();
    assert_eq!(box_text(cx, &input), "");
    assert!(comments(&t, cx).is_empty());
    t.update(cx, |view, _, _| assert!(view.boxed().is_none()));
}

#[gpui_kit::test]
fn words_for_one_line_stay_out_of_the_box_on_another(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    let input = left_while_dictating(&t, cx, "");
    go(&t, cx, 0);
    open_line(&t, cx, 2);
    // Line 2 is not the box that dictates: its Send posts without waiting.
    cx.update(|app| assert!(!crate::dictate_box::on(input.entity_id(), app)));
    cx.run_until_parked();
    assert_eq!(box_text(cx, &input), "");
    assert_eq!(comments(&t, cx), [(0, "ship the fix".to_owned())]);

    // The same, with the chat left again before the words are in.
    let t = setup(cx, Some(Destination::Mac));
    let input = left_while_dictating(&t, cx, "");
    go(&t, cx, 0);
    open_line(&t, cx, 2);
    t.update(cx, |_, w, cx| {
        input.update(cx, |input, cx| input.replace("Other".to_owned(), w, cx));
    });
    go(&t, cx, 1);
    cx.run_until_parked();
    go(&t, cx, 0);
    assert_eq!(box_text(cx, &input), "Other");
    assert_eq!(comments(&t, cx), [(0, "ship the fix".to_owned())]);
}

#[gpui_kit::test]
fn words_keep_their_chat_when_a_third_one_is_opened(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    let input = left_while_dictating(&t, cx, "Note:");
    open_line(&t, cx, 2);
    t.update(cx, |_, w, cx| {
        input.update(cx, |input, cx| input.replace("Other".to_owned(), w, cx));
    });
    go(&t, cx, 2);
    cx.run_until_parked();
    cx.update(|app| {
        let drafts = &t.owner.read(app).drafts;
        let typed = |ix: usize| {
            let boxes = drafts[&t.ids[ix]].boxes.iter();
            boxes
                .map(|b| (b.start_index, b.text.clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(typed(0), [(0, "Note: ship the fix".to_owned())]);
        assert_eq!(typed(1), [(1, "Other".to_owned())]);
    });
}

#[gpui_kit::test]
fn a_box_left_while_the_microphone_opens_records_nothing(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    let input = comment_box(&t, cx);
    let into = crate::dictate_box::TextBox::from(&input);
    let two = t.ids[1].clone();
    t.update(cx, move |view, w, cx| {
        view.dictate_into(into, false, w, cx);
        view.open_thread(&two, w, cx);
    });
    cx.run_until_parked();
    assert_eq!(t.open_microphones(), 0);
    assert!(t.fake.0.lock().unwrap().opened.is_empty());
    t.update(cx, |view, _, _| assert!(view.dictation.sessions.is_empty()));
}

#[gpui_kit::test]
fn another_chat_cannot_end_what_is_written_for_the_one_left(cx: &mut TestAppContext) {
    let t = setup(cx, Some(Destination::Mac));
    let input = left_while_dictating(&t, cx, "Note:");
    open_line(&t, cx, 1);
    cx.update_window(t.window, |_, w, app| {
        assert!(!crate::dictate_box::on(input.entity_id(), app));
        w.render_frame(app);
        w.press("escape", app);
    })
    .unwrap();
    t.update(cx, |view, _, cx| {
        let id = view.boxed().expect("still being written").id;
        // Clean-up reads none of the other chat's box.
        assert_eq!(view.box_around(id, cx).before, "");
    });
    cx.run_until_parked();
    go(&t, cx, 0);
    assert_eq!(box_text(cx, &input), "Note: ship the fix");
}

#[gpui_kit::test]
fn a_parked_box_goes_and_moves_with_its_chat(cx: &mut TestAppContext) {
    // Deleted: said, and no draft is made for it.
    let t = setup(cx, Some(Destination::Mac));
    left_while_dictating(&t, cx, "");
    t.update(cx, |view, _, _| {
        // What removes an unused chat by itself asks this first.
        assert!(view.dictates_in(&t.ids[0]));
        assert!(!view.dictates_in(&t.ids[1]));
        view.engine.store().delete_thread(&t.ids[0]).unwrap();
    });
    cx.run_until_parked();
    assert!(t.notice(cx).contains("ship the fix"), "{}", t.notice(cx));
    cx.update(|app| assert!(t.owner.read(app).drafts[&t.ids[0]].boxes.is_empty()));

    // Discarded: the words go with the draft.
    let t = setup(cx, Some(Destination::Mac));
    left_while_dictating(&t, cx, "Note:");
    let one = t.ids[0].clone();
    t.update(cx, move |view, w, cx| view.discard_draft(&one, w, cx));
    cx.run_until_parked();
    cx.update(|app| assert!(!t.owner.read(app).drafts.contains_key(&t.ids[0])));

    // A renamed file and a draft handed to another chat take the lines along.
    let t = setup(cx, Some(Destination::Mac));
    left_while_dictating(&t, cx, "Note:");
    let (one, three) = (t.ids[0].clone(), t.ids[2].clone());
    t.update(cx, move |view, w, cx| {
        let chats = HashSet::from([one.clone()]);
        view.rename_comments(&chats, Path::new("/nowhere"), "a.rs", "b.rs", cx);
        view.hand_draft_on(&one, &three, w, cx);
    });
    cx.run_until_parked();
    cx.update(|app| {
        let boxes = &t.owner.read(app).drafts[&t.ids[2]].boxes;
        assert_eq!(boxes.len(), 1);
        assert_eq!(
            (boxes[0].path.as_str(), boxes[0].text.as_str()),
            ("b.rs", "Note: ship the fix")
        );
    });
}

/// Chat One in its own window, the main window on Two.
fn popped_out(cx: &mut TestAppContext) -> (Setup, AnyWindowHandle) {
    let t = setup(cx, Some(Destination::Mac));
    cx.update(crate::workspace::init);
    let (one, two) = (t.ids[0].clone(), t.ids[1].clone());
    t.update(cx, move |view, _, cx| {
        view.settings.thread_popout_windows = true;
        view.pop_out(&one, cx);
    });
    cx.run_until_parked();
    t.update(cx, move |view, w, cx| view.open_thread(&two, w, cx));
    cx.run_until_parked();
    let window = t.update(cx, |view, _, _| view.popouts[&t.ids[0]].window.unwrap());
    (t, window)
}

fn press(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    cx.update_window(window, |_, w, app| {
        w.render_frame(app);
        w.click(id, app);
    })
    .unwrap();
    cx.run_until_parked();
}

/// A box of the window, recording, with its send pressed into `sent`.
fn record_in_box(
    t: &Setup,
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    input: &Entity<InputState>,
) {
    let (owner, into) = (t.owner.clone(), crate::dictate_box::TextBox::from(input));
    cx.update_window(window, |_, w, app| {
        owner.update(app, |view, cx| view.dictate_into(into, false, w, cx));
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(t.open_microphones(), 1);
}

fn press_send(t: &Setup, cx: &mut TestAppContext, of: EntityId) -> Arc<Mutex<bool>> {
    let sent = Arc::new(Mutex::new(false));
    let seen = sent.clone();
    t.update(cx, move |view, _, cx| {
        let then = move |_: &mut Window, _: &mut App| *seen.lock().unwrap() = true;
        view.box_takes_send(of, Box::new(then), cx);
    });
    sent
}

#[gpui_kit::test]
fn one_microphone_is_open_in_the_whole_app(cx: &mut TestAppContext) {
    let (t, window) = popped_out(cx);
    t.click(cx, "dictate");
    assert_eq!(t.open_microphones(), 1);
    press(cx, window, "dictate");
    assert_eq!(t.open_microphones(), 1);
    assert_eq!(t.fake.0.lock().unwrap().opened.len(), 1);
    t.update(cx, |view, _, _| {
        assert_eq!(
            view.popouts[&t.ids[0]].error.as_deref(),
            Some("Finish or discard the dictation first.")
        );
    });
}

/// The comment box of the file tab in the window of chat One, drawn and with
/// the keyboard.
fn file_comment_box(
    t: &Setup,
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
) -> Entity<InputState> {
    let one = t.ids[0].clone();
    let chat = one.clone();
    t.update(cx, move |view, _, cx| {
        let file = view.draft_workdir(&chat).unwrap().join("a.rs");
        std::fs::write(&file, "one\ntwo\n").unwrap();
        view.popped_open_file(&chat, &file, true, cx);
    });
    cx.run_until_parked();
    let owner = t.owner.clone();
    let input = cx
        .update_window(window, |_, w, app| {
            w.render_frame(app);
            let panel = owner.read(app).popouts[&one].panel.as_ref().unwrap();
            let comment_box = panel.file_box.clone();
            comment_box.update(app, |held, cx| held.open(line(1), w, cx));
            comment_box.read(app).input.clone()
        })
        .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, w, app| {
        w.render_frame(app);
        input.update(app, |input, cx| input.focus(w, cx));
        w.render_frame(app);
    })
    .unwrap();
    input
}

#[gpui_kit::test]
fn the_shortcut_in_a_window_is_for_the_comment_box_with_the_keyboard(cx: &mut TestAppContext) {
    let (t, window) = popped_out(cx);
    let input = file_comment_box(&t, cx, window);
    let shortcut = |cx: &mut TestAppContext| {
        // `press` also lets go.
        cx.update_window(window, |_, w, app| w.press("secondary-shift-d", app))
            .unwrap();
        cx.run_until_parked();
    };
    shortcut(cx);
    let of = input.entity_id();
    t.update(cx, move |view, _, _| {
        let into = view.boxed().and_then(|s| s.into.as_ref()).unwrap();
        assert_eq!(into.id(), of);
    });
    assert_eq!(t.open_microphones(), 1);
    shortcut(cx);
    assert_eq!(t.open_microphones(), 0);
    assert_eq!(box_text(cx, &input), "ship the fix");
}

/// The shortcut goes down in `window`, again and again while it is held.
fn hold_shortcut(cx: &mut TestAppContext, window: AnyWindowHandle, repeats: usize) {
    cx.update_window(window, |_, w, app| {
        w.render_frame(app);
        let keys = if cfg!(target_os = "macos") {
            "cmd-shift-d"
        } else {
            "ctrl-shift-d"
        };
        let keystroke = gpui_kit::Keystroke::parse(keys).unwrap();
        for press in 0..=repeats {
            let down = gpui_kit::KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: press > 0,
                prefer_character_input: false,
            };
            w.dispatch_event(gpui_kit::PlatformInput::KeyDown(down), app);
        }
    })
    .unwrap();
    cx.run_until_parked();
}

/// Its modifiers come up: macOS tells of no other key while Cmd is down.
fn let_go(cx: &mut TestAppContext, window: AnyWindowHandle) {
    cx.update_window(window, |_, w, app| {
        let up = gpui_kit::ModifiersChangedEvent {
            modifiers: gpui_kit::Modifiers::default(),
            capslock: gpui_kit::Capslock::default(),
        };
        w.dispatch_event(gpui_kit::PlatformInput::ModifiersChanged(up), app);
    })
    .unwrap();
    cx.run_until_parked();
}

#[gpui_kit::test]
fn holding_the_shortcut_in_a_window_talks_until_it_comes_up(cx: &mut TestAppContext) {
    for boxed in [false, true] {
        let (t, window) = popped_out(cx);
        if boxed {
            file_comment_box(&t, cx, window);
        }
        // One press, however often the key repeats.
        t.update(cx, |view, _, _| {
            view.settings.voice.shortcut = perihelion_engine::ShortcutMode::Toggle;
        });
        hold_shortcut(cx, window, 1);
        assert_eq!(t.open_microphones(), 1, "{boxed}");
        let_go(cx, window);
        assert_eq!(t.open_microphones(), 1, "{boxed}");
        hold_shortcut(cx, window, 0);
        assert_eq!(t.open_microphones(), 0, "{boxed}");
        let_go(cx, window);

        t.update(cx, |view, _, _| {
            view.settings.voice.shortcut = perihelion_engine::ShortcutMode::Hold;
        });
        hold_shortcut(cx, window, 2);
        assert_eq!(t.open_microphones(), 1, "{boxed}");
        // Keys of the main window are another press's.
        let_go(cx, t.window);
        assert_eq!(t.open_microphones(), 1, "{boxed}");
        let_go(cx, window);
        assert_eq!(t.open_microphones(), 0, "{boxed}");

        // Let go over another window.
        cx.update_window(window, |_, w, _| w.activate_window())
            .unwrap();
        cx.run_until_parked();
        hold_shortcut(cx, window, 2);
        assert_eq!(t.open_microphones(), 1, "{boxed}");
        cx.update_window(t.window, |_, w, _| w.activate_window())
            .unwrap();
        cx.run_until_parked();
        assert_eq!(t.open_microphones(), 0, "{boxed}");
    }
}

#[gpui_kit::test]
fn the_shortcuts_of_a_window_outlive_the_box_that_had_the_keyboard(cx: &mut TestAppContext) {
    let (t, window) = popped_out(cx);
    let input = file_comment_box(&t, cx, window);
    cx.update_window(window, |_, w, app| {
        input.update(app, |input, cx| input.set_value("note", w, cx));
        w.press("enter", app);
    })
    .unwrap();
    cx.run_until_parked();
    for _ in 0..2 {
        cx.update_window(window, |_, w, app| w.render_frame(app))
            .unwrap();
        cx.run_until_parked();
    }
    let one = t.ids[0].clone();
    t.update(cx, move |view, _, _| {
        assert_eq!(view.drafts[&one].comments.len(), 1);
    });
    hold_shortcut(cx, window, 0);
    assert_eq!(t.open_microphones(), 1);
}

/// The panel of chat One's window, over its whole window.
fn cover_the_message(t: &Setup, cx: &mut TestAppContext) {
    let one = t.ids[0].clone();
    t.update(cx, move |view, _, cx| {
        if !view.right.tabs.get(&one).is_some_and(|tabs| tabs.open) {
            view.popped_toggle_panel(&one, cx);
        }
        if !view.right.tabs[&one].maximized {
            view.popped_toggle_size(&one, cx);
        }
    });
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_windows_box_records_with_a_stop_where_its_panel_covers_the_message(cx: &mut TestAppContext) {
    let (t, window) = popped_out(cx);
    let input = file_comment_box(&t, cx, window);
    record_in_box(&t, cx, window, &input);
    cover_the_message(&t, cx);
    press(cx, window, "dictation-stop-away");
    assert_eq!(t.open_microphones(), 0);
    assert_eq!(box_text(cx, &input), "ship the fix");
}

#[gpui_kit::test]
fn a_message_being_recorded_keeps_a_stop_under_the_panel(cx: &mut TestAppContext) {
    let (t, window) = popped_out(cx);
    press(cx, window, "dictate");
    assert_eq!(t.open_microphones(), 1);
    cover_the_message(&t, cx);
    press(cx, window, "dictation-stop-away");
    assert_eq!(t.open_microphones(), 0);
    let one = t.ids[0].clone();
    t.update(cx, move |view, _, _| {
        assert!(view.drafts[&one].text.contains("ship the fix"));
    });

    // The same in the main window.
    let t = setup(cx, Some(Destination::Mac));
    t.update(cx, |view, w, cx| view.toggle_dictation(false, w, cx));
    cx.run_until_parked();
    t.update(cx, |view, w, cx| {
        view.open_surface(Surface::Files, w, cx);
        view.toggle_panel_size(w, cx);
        assert!(view.right_panel_maximized());
    });
    cx.run_until_parked();
    press(cx, t.window, "dictation-stop-away");
    assert_eq!(t.open_microphones(), 0);
    assert_eq!(t.draft(cx), "Please ship the fix");
}

#[gpui_kit::test]
fn a_windows_box_sets_up_voice_in_the_main_window(cx: &mut TestAppContext) {
    let (t, window) = popped_out(cx);
    t.update(cx, |view, _, _| view.settings.voice.destination = None);
    let input = file_comment_box(&t, cx, window);
    let (owner, into) = (t.owner.clone(), crate::dictate_box::TextBox::from(&input));
    cx.update_window(window, |_, w, app| {
        w.activate_window();
        owner.update(app, |view, cx| view.dictate_into(into, false, w, cx));
    })
    .unwrap();
    cx.run_until_parked();
    t.update(cx, |view, w, _| {
        assert!(view.panel == Panel::Settings && w.is_window_active());
    });
    assert_eq!(t.open_microphones(), 0);
}

#[gpui_kit::test]
fn closing_the_window_ends_what_was_recorded_in_it(cx: &mut TestAppContext) {
    for way in ["its close button", "bring back", "archive"] {
        let (t, window) = popped_out(cx);
        let one = t.ids[0].clone();
        // The same chat in the main window too.
        let shown = one.clone();
        t.update(cx, move |view, w, cx| view.open_thread(&shown, w, cx));
        cx.run_until_parked();
        press(cx, window, "dictate");
        assert_eq!(t.open_microphones(), 1, "{way}");
        cx.executor().advance_clock(POLL * 2);
        cx.run_until_parked();
        match way {
            "its close button" => cx
                .update_window(window, |_, w, _| w.remove_window())
                .unwrap(),
            "bring back" => t.update(cx, |view, _, cx| view.return_popout(&one, cx)),
            _ => t.update(cx, |view, w, cx| view.drop_popouts(|id| *id == one, w, cx)),
        }
        cx.run_until_parked();
        assert_eq!(t.open_microphones(), 0, "{way}");
        assert!(t.draft(cx).contains("ship the fix"), "{way}");
    }
}

#[gpui_kit::test]
fn closing_the_window_while_its_microphone_opens_records_nothing(cx: &mut TestAppContext) {
    let (t, window) = popped_out(cx);
    let (owner, one) = (t.owner.clone(), t.ids[0].clone());
    cx.update_window(window, |_, w, app| {
        owner.update(app, |view, cx| {
            view.toggle_dictation_in(Some(&one), false, w, cx);
            view.return_popout(&one, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    assert!(t.fake.0.lock().unwrap().opened.is_empty());
    t.update(cx, |view, _, _| assert!(view.dictation.sessions.is_empty()));
}

#[gpui_kit::test]
fn a_kept_box_of_a_closed_window_gets_its_words_and_is_not_sent(cx: &mut TestAppContext) {
    let (t, window) = popped_out(cx);
    // Held here, as a view that is kept holds its box.
    let input = cx
        .update_window(window, |_, w, app| {
            let input = app.new(|cx| InputState::new(w, cx));
            input.update(app, |input, cx| input.replace("Note:".to_owned(), w, cx));
            input
        })
        .unwrap();
    record_in_box(&t, cx, window, &input);
    // Sent while the words are still to come: held by the close.
    let sent = Arc::new(Mutex::new(false));
    let (seen, of) = (sent.clone(), input.entity_id());
    let owner = t.owner.clone();
    cx.update_window(window, |_, w, app| {
        owner.update(app, |view, cx| {
            let then = move |_: &mut Window, _: &mut App| *seen.lock().unwrap() = true;
            view.box_takes_send(of, Box::new(then), cx);
        });
        w.remove_window();
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(t.open_microphones(), 0);
    assert_eq!(box_text(cx, &input), "Note: ship the fix");
    assert!(!*sent.lock().unwrap());
    assert_eq!(t.notice(cx), crate::dictate_box::NOT_SENT);
}

#[gpui_kit::test]
fn words_for_a_comment_of_a_closed_window_reach_its_lines(cx: &mut TestAppContext) {
    for shown in [false, true] {
        let (t, window) = popped_out(cx);
        let one = t.ids[0].clone();
        if shown {
            let one = one.clone();
            t.update(cx, move |view, w, cx| view.open_thread(&one, w, cx));
        }
        cx.run_until_parked();
        let chat = one.clone();
        t.update(cx, move |view, _, cx| {
            view.popped_show(&chat, crate::workspace::right_panel::Surface::Files, cx);
        });
        cx.run_until_parked();
        cx.update_window(window, |_, w, app| w.render_frame(app))
            .unwrap();
        let (owner, chat) = (t.owner.clone(), one.clone());
        let input = cx
            .update_window(window, |_, w, app| {
                let panel = owner.read(app).popouts[&chat].panel.as_ref().unwrap();
                let comment_box = panel.file_box.clone();
                let typed = ReviewComment::file_anchor("notes.txt", "a\nb\n", 1, 1)
                    .with_text("typed")
                    .unwrap();
                comment_box.update(app, |held, cx| held.set_draft(Some(typed), w, cx));
                comment_box.read(app).input.clone()
            })
            .unwrap();
        record_in_box(&t, cx, window, &input);
        drop(input);
        cx.update_window(window, |_, w, _| w.remove_window())
            .unwrap();
        cx.run_until_parked();
        assert_eq!(t.open_microphones(), 0);
        t.update(cx, move |view, _, cx| {
            let typed = if shown {
                view.file_box.read(cx).draft(cx)
            } else {
                view.drafts[&one].boxes.first().cloned()
            };
            assert_eq!(typed.unwrap().text, "typed ship the fix", "shown: {shown}");
        });
    }
}

#[gpui_kit::test]
fn a_box_of_a_window_keeps_to_that_windows_chat(cx: &mut TestAppContext) {
    let (t, window) = popped_out(cx);
    // The main window's chat is of another project.
    t.update(cx, |view, _, _| {
        view.open.as_mut().unwrap().project.id = ProjectId::generate();
    });
    let input = cx
        .update_window(window, |_, w, app| app.new(|cx| InputState::new(w, cx)))
        .unwrap();
    record_in_box(&t, cx, window, &input);
    let one = t.ids[0].clone();
    t.update(cx, move |view, _, _| {
        let project = view.popouts[&one].pane.thread.project_id.clone();
        assert_eq!(view.boxed().unwrap().project, Some(project));
    });
    let sent = press_send(&t, cx, input.entity_id());
    let three = t.ids[2].clone();
    t.update(cx, move |view, w, cx| view.open_thread(&three, w, cx));
    cx.run_until_parked();
    assert_eq!(box_text(cx, &input), "ship the fix");
    assert!(*sent.lock().unwrap(), "{}", t.notice(cx));
}

#[gpui_kit::test]
fn leaving_the_main_chat_does_not_end_a_windows_box(cx: &mut TestAppContext) {
    let (t, window) = popped_out(cx);
    let input = cx
        .update_window(window, |_, w, app| app.new(|cx| InputState::new(w, cx)))
        .unwrap();
    record_in_box(&t, cx, window, &input);
    let three = t.ids[2].clone();
    t.update(cx, move |view, w, cx| view.open_thread(&three, w, cx));
    cx.run_until_parked();
    assert_eq!(t.open_microphones(), 1);
}
