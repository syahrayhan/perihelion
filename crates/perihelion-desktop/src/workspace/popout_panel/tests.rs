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

#[cfg(unix)]
impl Popped {
    /// The folder of the first chat, as the workspace names it.
    fn shown_dir(&self, cx: &mut TestAppContext, folder: &std::path::Path) -> PathBuf {
        let id = self.ids[0].clone();
        let dir = self
            .ws
            .read_with(cx, |ws, _| ws.draft_workdir(&id).unwrap());
        assert_eq!(dir.canonicalize().unwrap(), folder.canonicalize().unwrap());
        dir
    }

    /// Shells are made after the project's scripts are read.
    fn wait_for_shells(&self, cx: &mut TestAppContext, dir: &std::path::Path, count: usize) {
        let started = std::time::Instant::now();
        loop {
            cx.run_until_parked();
            if (self.ws).read_with(cx, |ws, _| {
                ws.terminals.get(dir).map_or(0, Vec::len) == count
            }) {
                return;
            }
            assert!(started.elapsed().as_secs() < 20, "no shell");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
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
fn one_comment_of_the_window_is_removed_alone(cx: &mut TestAppContext) {
    let popped = popped(cx);
    let (one, two) = (popped.ids[0].clone(), popped.ids[1].clone());
    let (keep, drop) = (comment("keep"), comment("drop"));
    popped.act(cx, |ws, window, cx| {
        ws.open_thread(&two, window, cx);
        ws.review_comments
            .update(cx, |list, _| list.push(comment("main")));
        ws.drafts.entry(one.clone()).or_default().comments = vec![keep.clone(), drop.clone()];
        cx.notify();
    });
    cx.update_window(popped.window, |_, window, app| {
        window.render_frame(app);
        window.click(("composer-comment-delete", drop.id as usize), app);
    })
    .unwrap();
    cx.run_until_parked();
    popped.act(cx, |ws, _, cx| {
        assert_eq!(ws.drafts[&one].comments, vec![keep.clone()]);
        assert_eq!(ws.review_comments.read(cx).len(), 1);
    });
}

#[gpui_kit::test]
fn a_quotes_link_goes_to_the_window_that_shows_the_text(cx: &mut TestAppContext) {
    let popped = popped(cx);
    let (one, two) = (popped.ids[0].clone(), popped.ids[1].clone());
    let item = perihelion_core::Item {
        id: ItemId::generate(),
        thread_id: one.clone(),
        run_id: None,
        run_ordinal: 1,
        session_id: None,
        kind: ItemKind::AssistantMessage,
        text: "the words".into(),
        detail: None,
        status: ItemStatus::Completed,
        run_status: None,
        created_at: 0,
    };
    popped.act(cx, |ws, window, cx| {
        ws.open_thread(&two, window, cx);
        ws.popouts
            .get_mut(&one)
            .unwrap()
            .pane
            .items
            .push(item.clone());
        ws.show_citation(&one, &item.id, window, cx);
        // The main window stays on its chat.
        assert_eq!(ws.open.as_ref().unwrap().thread.id, two);
        assert_eq!(*ws.popouts[&one].quoted.borrow(), Some(item.id.clone()));
    });
    assert!(popped.draws(cx, "popout-panel-toggle"));
    popped.act(cx, |ws, window, cx| {
        assert!(ws.popouts[&one].quoted.borrow().is_none());
        ws.show_citation(&one, &ItemId::generate(), window, cx);
        assert!(ws.popouts[&one].error.is_some());
    });
    // A chat without a window, asked about from one, opens in the main window.
    cx.update_window(popped.window, |_, window, app| {
        popped.ws.update(app, |ws, cx| {
            ws.show_citation(&two, &ItemId::generate(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    popped.act(cx, |ws, _, _| {
        assert_eq!(ws.open.as_ref().unwrap().thread.id, two);
        assert!(ws.notice.is_some());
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

#[cfg(unix)]
#[gpui_kit::test]
fn the_chats_shells_move_to_its_window_and_come_back(cx: &mut TestAppContext) {
    // Starts real shells.
    cx.executor().allow_parking();
    let popped = popped(cx);
    let one = popped.ids[0].clone();
    // A shell the chat already has, started from the main window.
    let dir = popped.shown_dir(cx, popped._dirs[1].path());
    popped.act(cx, |ws, window, cx| {
        ws.push_terminal(dir.clone(), window, cx)
    });
    let shell = popped
        .ws
        .read_with(cx, |ws, _| ws.terminals[&dir][0].clone());
    popped.act(cx, |ws, _, cx| ws.popped_show(&one, Surface::Terminal, cx));
    assert!(popped.draws(cx, "popout-terminal"));
    popped.act(cx, |ws, window, cx| {
        assert_eq!(ws.terminals_held_by(&dir), Some(&one));
        // Nothing was started again.
        assert_eq!(ws.terminals[&dir].as_slice(), std::slice::from_ref(&shell));
        ws.open_thread(&one, window, cx);
        ws.toggle_terminal(window, cx);
    });
    popped.act(cx, |ws, _, cx| {
        assert!(ws.render_terminal(cx).is_some());
        assert_eq!(ws.terminals[&dir].as_slice(), std::slice::from_ref(&shell));
    });
    cx.update_window(popped.main, |_, window, app| {
        window.render_frame(app);
        assert!(window.try_find("terminals-away").is_some());
    })
    .unwrap();
    popped.click(cx, "popout-shell-new");
    cx.run_until_parked();
    popped.wait_for_shells(cx, &dir, 2);
    // What is picked in the shell joins the message of its window's chat.
    popped.act(cx, |_, _, cx| {
        let picked = crate::terminal_view::TerminalSelection {
            line_start: 1,
            line_end: 1,
            text: "boom".into(),
        };
        shell.update(cx, |_, cx| cx.emit(crate::terminal_view::AddToChat(picked)));
    });
    popped.act(cx, |ws, _, _| {
        let held = &ws.drafts[&one].references;
        assert!(held.iter().any(|reference| reference.terminal.is_some()));
        assert!(ws.attached_references.is_empty());
    });
    popped.act(cx, |ws, _, cx| ws.return_popout(&one, cx));
    popped.act(cx, |ws, _, _| {
        assert_eq!(ws.terminals_held_by(&dir), None);
        assert_eq!(ws.terminals[&dir].len(), 2);
        assert_eq!(ws.terminals[&dir][0], shell);
    });
}

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[gpui_kit::test]
fn the_windows_details_act_on_its_chats_folder(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let popped = popped(cx);
    let one = popped.ids[0].clone();
    // The main window shows a chat of another folder.
    let elsewhere = tempfile::tempdir().unwrap();
    let folders = [popped._dirs[1].path(), elsewhere.path()];
    for folder in folders {
        git(folder, &["init", "-q", "-b", "work"]);
        // The app commits with the repository's own name.
        git(folder, &["config", "user.name", "t"]);
        git(folder, &["config", "user.email", "t@example.invalid"]);
        git(folder, &["config", "commit.gpgsign", "false"]);
        git(folder, &["config", "core.hooksPath", "/dev/null"]);
        git(folder, &["commit", "-q", "--allow-empty", "-m", "first"]);
        std::fs::write(folder.join("new.txt"), "x\n").unwrap();
    }
    popped.act(cx, |ws, window, cx| {
        let project = ws.engine.add_project(elsewhere.path()).unwrap();
        let other = ws
            .engine
            .create_thread(&project.id, "Other", Isolation::ProjectRoot)
            .unwrap();
        ws.reload_projects();
        ws.open_thread(&other.id, window, cx);
        ws.settings.show_git_actions = true;
    });
    popped.click(cx, "popout-details-toggle");
    assert!(popped.draws(cx, "popout-details"));
    // No remote: the commit is made, the push fails and the window says so.
    popped.click(cx, "git-next-step");
    popped.act(cx, |ws, _, _| {
        let said = ws.popouts[&one].error.clone().unwrap();
        assert!(said.contains("Couldn't finish the git step"), "{said}");
    });
    let [own, other] = folders.map(|folder| git(folder, &["log", "--format=%s"]));
    assert_eq!(own, "One\nfirst\n");
    assert_eq!(other, "first\n");
    // The linked items of its chat, and the row that links one.
    assert!(popped.draws(cx, "link-item-row"));
    popped.click(cx, "popout-details-toggle");
    assert!(!popped.draws(cx, "popout-details"));
}
