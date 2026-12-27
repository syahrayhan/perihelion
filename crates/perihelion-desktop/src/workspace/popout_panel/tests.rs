use super::super::right_panel::Surface;
use super::super::shortcuts::tests::memory_window;
use super::*;
use crate::review_comment::ReviewComment;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, TestAppContext};

struct Popped {
    ws: Entity<Workspace>,
    main: AnyWindowHandle,
    window: AnyWindowHandle,
    /// The popped-out chat, and the one the main window shows.
    ids: Vec<ThreadId>,
    _dirs: [tempfile::TempDir; 2],
}

/// Chat "One" in its own window, the main window on "Two".
fn popped(cx: &mut TestAppContext) -> Popped {
    let (ws, main, ids, dirs) = memory_window(cx, &["One", "Two"]);
    std::fs::write(dirs[1].path().join("notes.txt"), "a\nb\n").unwrap();
    cx.update(crate::workspace::init);
    cx.update_window(main, |_, window, app| {
        ws.update(app, |ws, cx| {
            ws.settings.thread_popout_windows = true;
            ws.open_thread(&ids[0], window, cx);
            ws.pop_out(&ids[0], cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(main, |_, window, app| {
        ws.update(app, |ws, cx| ws.open_thread(&ids[1], window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    let window = (cx.windows().into_iter())
        .find(|window| *window != main)
        .unwrap();
    Popped {
        ws,
        main,
        window,
        ids,
        _dirs: dirs,
    }
}

impl Popped {
    fn act(
        &self,
        cx: &mut TestAppContext,
        act: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>),
    ) {
        cx.update_window(self.main, |_, window, app| {
            self.ws.update(app, |ws, cx| act(ws, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
    }

    /// Whether the pop-out draws `id`.
    fn draws(&self, cx: &mut TestAppContext, id: &str) -> bool {
        let id = SharedString::from(id.to_owned());
        cx.update_window(self.window, |_, window, app| {
            window.render_frame(app);
            window.try_find(id).is_some()
        })
        .unwrap()
    }

    fn click(&self, cx: &mut TestAppContext, id: &str) {
        let id = SharedString::from(id.to_owned());
        cx.update_window(self.window, |_, window, app| {
            window.render_frame(app);
            window.click(id, app);
        })
        .unwrap();
        cx.run_until_parked();
    }
}

fn comment(text: &str) -> ReviewComment {
    ReviewComment::file_anchor("notes.txt", "a\nb\n", 1, 1)
        .with_text(text)
        .unwrap()
}

#[gpui_kit::test]
fn the_window_has_its_own_panel_and_the_main_window_none(cx: &mut TestAppContext) {
    let popped = popped(cx);
    let (one, two) = (popped.ids[0].clone(), popped.ids[1].clone());
    assert!(!popped.draws(cx, "popout-panel"));
    popped.click(cx, "popout-panel-toggle");
    assert!(popped.draws(cx, "popout-panel"));
    popped.click(cx, "popout-open-files");
    popped.act(cx, |ws, window, cx| {
        assert_eq!(ws.popped_tab(&one), Some(Surface::Files));
        assert!(ws.right.tabs.get(&two).is_none_or(|tabs| !tabs.open));
        // A link of the window opens a tab there, not beside the open chat.
        ws.popped_link(&one, "notes.txt", cx);
        assert!(matches!(ws.popped_tab(&one), Some(Surface::File(_))));
        assert!(!ws.right_panel_shown());
        // The main window on the popped chat shows no panel, and what would
        // open beside it opens in the window.
        ws.open_thread(&one, window, cx);
        assert!(!ws.right_panel_shown());
        assert!(ws.shown_tabs().is_none());
        ws.open_surface(Surface::Diff, window, cx);
        assert_eq!(ws.popped_tab(&one), Some(Surface::Diff));
        assert!(!ws.right_panel_shown());
    });
    assert!(popped.draws(cx, "popout-tab-diff"));
    popped.click(cx, "popout-close-diff");
    popped.act(cx, |ws, window, cx| {
        assert!(!ws.right.tabs[&one].all.contains(&Surface::Diff));
        // The tabs go back with the chat.
        ws.return_popout(&one, cx);
        ws.open_thread(&one, window, cx);
    });
    popped.act(cx, |ws, _, _| {
        assert!(ws.right_panel_shown());
        assert!(matches!(ws.surface(), Some(Surface::File(_))));
    });
}

#[gpui_kit::test]
fn a_browser_tab_stays_in_the_main_window(cx: &mut TestAppContext) {
    let popped = popped(cx);
    let one = popped.ids[0].clone();
    popped.act(cx, |ws, _, cx| {
        ws.popped_show(&one, Surface::Browser(0), cx)
    });
    assert!(popped.draws(cx, "popout-main-only"));
    popped.click(cx, "popout-main-return");
    popped.act(cx, |ws, _, _| {
        assert!(!ws.popped(&one));
        assert_eq!(ws.open.as_ref().unwrap().thread.id, one);
    });
}

#[gpui_kit::test]
fn a_comment_of_the_windows_panel_joins_its_chats_message(cx: &mut TestAppContext) {
    let popped = popped(cx);
    let (one, two) = (popped.ids[0].clone(), popped.ids[1].clone());
    popped.act(cx, |ws, _, cx| ws.popped_show(&one, Surface::Files, cx));
    assert!(popped.draws(cx, "popout-panel"));
    popped.act(cx, |ws, _, cx| {
        let panel = ws.popouts[&one].panel.as_ref().unwrap();
        panel.comments.clone().update(cx, |list, cx| {
            list.push(comment("fix this"));
            cx.notify();
        });
    });
    popped.act(cx, |ws, _, cx| {
        assert_eq!(ws.drafts[&one].comments.len(), 1);
        assert!(ws.review_comments.read(cx).is_empty());
        assert!(
            ws.drafts
                .get(&two)
                .is_none_or(|draft| draft.comments.is_empty())
        );
        // Taken off the message, it leaves the panel too.
        ws.drafts.get_mut(&one).unwrap().comments.clear();
        cx.notify();
    });
    assert!(popped.draws(cx, "popout-panel"));
    popped.act(cx, |ws, _, cx| {
        let panel = ws.popouts[&one].panel.as_ref().unwrap();
        assert!(panel.comments.read(cx).is_empty());
    });
}

#[gpui_kit::test]
fn closing_the_window_gives_back_what_was_typed_in_its_panel(cx: &mut TestAppContext) {
    let popped = popped(cx);
    let one = popped.ids[0].clone();
    popped.act(cx, |ws, _, cx| ws.popped_show(&one, Surface::Files, cx));
    assert!(popped.draws(cx, "popout-panel"));
    cx.update_window(popped.window, |_, window, app| {
        popped.ws.update(app, |ws, cx| {
            let mut typed = comment("half");
            typed.text = "half".into();
            let panel = ws.popouts[&one].panel.as_ref().unwrap();
            (panel.file_box.clone()).update(cx, |held, cx| held.set_draft(Some(typed), window, cx));
            assert_eq!(ws.popped_draft(&one, cx).boxes.len(), 1);
        });
        window.remove_window();
    })
    .unwrap();
    cx.run_until_parked();
    popped.act(cx, |ws, _, _| {
        assert!(ws.popouts.is_empty());
        assert_eq!(ws.drafts[&one].boxes.len(), 1);
    });
}
