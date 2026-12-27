//! Opening a panel on its own when a turn leaves something to look at.

use super::*;
use perihelion_git::ItemRef;

impl Workspace {
    /// With the setting on, opens the pull request panel when a pull request was newly linked to
    /// the open chat, unless the user changed the panel since the chat was opened or its turn
    /// began.
    pub(super) fn offer_pull_requests(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            return;
        };
        // Taken with the setting off too: turning it on later opens nothing old.
        let pulls = match self.engine.take_new_pulls(&id) {
            Ok(pulls) => pulls,
            Err(error) => {
                log::warn!("couldn't read the links of {id}: {error}");
                return;
            }
        };
        if pulls.is_empty() || !self.settings.open_changes_proactively {
            return;
        }
        // One pull request opens itself, more open their list.
        let only = match &pulls[..] {
            [one] => ItemRef::parse(&one.url),
            _ => None,
        };
        let handle = self.window_handle;
        let this = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| {
                    let open = this.open.as_ref().map(|open| &open.thread.id);
                    let elsewhere = open != Some(&id) || this.panel != Panel::Chat;
                    if elsewhere
                        || this.right.moved(&id)
                        || this
                            .tabs_mut()
                            .is_some_and(|tabs| tabs.all.contains(&Surface::PullRequest))
                    {
                        return;
                    }
                    match only {
                        Some(item) => this.show_in_pull_tab(item, window, cx),
                        None => this.open_surface(Surface::PullRequest, window, cx),
                    }
                    this.note_offered(&id);
                    cx.notify();
                })
            });
        });
    }

    /// What a proactive panel opened is not the user's choice, and may be replaced by the next.
    fn note_offered(&mut self, thread: &ThreadId) {
        if let Some(tabs) = self.right.tabs.get_mut(thread) {
            tabs.offered = tabs.active;
        }
        self.right.note(thread);
    }

    /// With the setting on, opens the Subagents tab for a subagent that just started in the open
    /// chat `parent`, also after it was closed. In an open panel, a tab the user put on show
    /// stays in front, and finds the Subagents tab added.
    pub(super) fn offer_subagents(&mut self, parent: ThreadId, cx: &mut Context<Self>) {
        if !self.settings.open_changes_proactively {
            return;
        }
        let handle = self.window_handle;
        let this = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| {
                    let open = this.open.as_ref().map(|open| &open.thread.id);
                    if open != Some(&parent)
                        || this.panel != Panel::Chat
                        || this.chat_covered(window)
                    {
                        return;
                    }
                    let Some(tabs) = this.tabs_mut() else { return };
                    // Not by what moved: a turn that begins forgets the user's own opening.
                    if tabs.open && tabs.active.is_some() && tabs.active != tabs.offered {
                        if !tabs.all.contains(&Surface::Subagents) {
                            tabs.all.push(Surface::Subagents);
                        }
                    } else {
                        this.open_surface(Surface::Subagents, window, cx);
                        this.note_offered(&parent);
                    }
                    cx.notify();
                })
            });
        });
    }

    /// With the setting on, shows the changes of the turn `ordinal` that just finished in
    /// `thread_id`,
    /// unless the user is looking at something else.
    pub(super) fn open_changes_after_turn(
        &mut self,
        thread_id: &ThreadId,
        ordinal: u32,
        cx: &mut Context<Self>,
    ) {
        if !self.settings.open_changes_proactively {
            return;
        }
        let engine = self.engine.clone();
        let thread_id = thread_id.clone();
        let handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let id = thread_id.clone();
            let changed = cx
                .background_spawn(async move {
                    // A chat with a pull request shows that instead.
                    !engine
                        .linked_items(&id)
                        .is_ok_and(|items| items.iter().any(|item| !item.issue))
                        && engine.last_turn_changed(&id, ordinal).unwrap_or(false)
                })
                .await;
            if !changed {
                return;
            }
            let _ = handle.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| {
                    let open = this.open.as_ref().map(|open| &open.thread.id);
                    if open == Some(&thread_id) && this.panel == Panel::Chat {
                        // Already on show, the changes stay whoever's they were.
                        let shown = this
                            .tabs_mut()
                            .filter(|tabs| tabs.open && tabs.active == Some(Surface::Diff))
                            .map(|tabs| tabs.offered);
                        this.open_review(window, cx);
                        this.note_offered(&thread_id);
                        if let Some((offered, tabs)) = shown.zip(this.tabs_mut()) {
                            tabs.offered = offered;
                        }
                        cx.notify();
                    }
                })
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::super::right_panel::Surface;
    use super::super::shortcuts::tests::window_with_chats;
    use gpui_kit::{AppContext as _, Context, Focusable as _, TestAppContext, Window};
    use perihelion_core::{Item, ItemId, ItemKind, ItemStatus};

    #[gpui_kit::test]
    fn a_new_subagent_opens_its_tab_again_after_it_was_closed(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let shown = |cx: &mut TestAppContext| {
            owner.update(cx, |view, _| {
                view.tabs_mut()
                    .is_some_and(|tabs| tabs.open && tabs.active == Some(Surface::Subagents))
            })
        };
        let offer = |cx: &mut TestAppContext| {
            owner.update(cx, |view, cx| view.offer_subagents(ids[0].clone(), cx));
            cx.run_until_parked();
        };
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| view.open_thread(&ids[0], window, cx));
        })
        .unwrap();
        offer(cx);
        assert!(!shown(cx), "off by default");
        owner.update(cx, |view, _| view.settings.open_changes_proactively = true);
        offer(cx);
        assert!(shown(cx));
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.close_surface(Surface::Subagents, window, cx);
            });
        })
        .unwrap();
        assert!(!shown(cx));
        offer(cx);
        assert!(shown(cx));
        // The user's own tab stays in front; the Subagents tab is only added.
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.close_surface(Surface::Subagents, window, cx);
                view.open_surface(Surface::Files, window, cx);
            });
        })
        .unwrap();
        offer(cx);
        owner.update(cx, |view, _| {
            let tabs = view.tabs_mut().unwrap();
            assert_eq!(tabs.active, Some(Surface::Files));
            assert!(tabs.all.contains(&Surface::Subagents));
        });
    }

    #[gpui_kit::test]
    fn a_subagent_leaves_the_side_chat_opened_before_the_turn(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let offer = |cx: &mut TestAppContext| {
            owner.update(cx, |view, cx| view.offer_subagents(ids[0].clone(), cx));
            cx.run_until_parked();
        };
        let act = |cx: &mut TestAppContext,
                       f: fn(
            &mut super::Workspace,
            &mut Window,
            &mut Context<super::Workspace>,
        )| {
            cx.update_window(window, |_, window, app| {
                owner.update(app, |view, cx| f(view, window, cx));
            })
            .unwrap();
            cx.run_until_parked();
        };
        // Only a chat with a message can start a side chat.
        let said = Item {
            id: ItemId::generate(),
            thread_id: ids[0].clone(),
            kind: ItemKind::UserMessage,
            text: "Hi".into(),
            status: ItemStatus::Completed,
            run_id: None,
            run_ordinal: 0,
            session_id: None,
            run_status: None,
            detail: None,
            created_at: 1,
        };
        let side = cx
            .update_window(window, |_, window, app| {
                owner.update(app, |view, cx| {
                    view.engine.store().insert_item(&said).unwrap();
                    view.settings.open_changes_proactively = true;
                    view.open_thread(&ids[0], window, cx);
                    view.open_surface(Surface::SideChat, window, cx);
                    // As a turn that begins does.
                    view.right.note(&ids[0]);
                    view.tabs_mut().and_then(|tabs| tabs.active)
                })
            })
            .unwrap();
        cx.run_until_parked();
        assert!(matches!(side, Some(Surface::Thread(_))), "{side:?}");
        offer(cx);
        owner.update(cx, |view, _| {
            let tabs = view.tabs_mut().unwrap();
            assert_eq!(tabs.active, side);
            assert!(tabs.all.contains(&Surface::Subagents));
        });
        // With the panel closed it opens, and the message box keeps the keys.
        act(cx, |view, window, cx| {
            view.close_surface(Surface::Subagents, window, cx);
            let side = view.tabs_mut().and_then(|tabs| tabs.active).unwrap();
            view.close_surface(side, window, cx);
            view.composer
                .update(cx, |state, cx| state.focus(window, cx));
        });
        offer(cx);
        act(cx, |view, window, cx| {
            let tabs = view.tabs_mut().unwrap();
            assert!(tabs.open && tabs.active == Some(Surface::Subagents));
            assert!(view.composer.focus_handle(cx).is_focused(window));
        });
    }

    #[gpui_kit::test]
    fn a_tab_the_user_opened_again_is_no_longer_the_proactive_one(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let act = |cx: &mut TestAppContext,
                   f: &dyn Fn(
            &mut super::Workspace,
            &mut Window,
            &mut Context<super::Workspace>,
        )| {
            cx.update_window(window, |_, window, app| {
                owner.update(app, |view, cx| f(view, window, cx));
            })
            .unwrap();
            cx.run_until_parked();
        };
        let active = |cx: &mut TestAppContext| {
            owner.update(cx, |view, _| view.tabs_mut().and_then(|tabs| tabs.active))
        };
        // As a proactive panel does.
        let proactive = |cx: &mut TestAppContext| {
            act(cx, &|view, window, cx| {
                view.open_surface(Surface::Diff, window, cx);
                view.note_offered(&ids[0]);
            });
        };
        let subagent = |cx: &mut TestAppContext| {
            act(cx, &|view, _, cx| view.offer_subagents(ids[0].clone(), cx));
        };
        act(cx, &|view, window, cx| {
            view.settings.open_changes_proactively = true;
            view.open_thread(&ids[0], window, cx);
        });
        // Closed, then opened by the user.
        proactive(cx);
        act(cx, &|view, window, cx| {
            view.close_surface(Surface::Diff, window, cx);
            view.open_surface(Surface::Diff, window, cx);
        });
        subagent(cx);
        assert_eq!(active(cx), Some(Surface::Diff));
        // Clicked while proactive panels have it on show: a click opens it too.
        proactive(cx);
        act(cx, &|view, window, cx| {
            view.open_surface(Surface::Diff, window, cx);
        });
        subagent(cx);
        assert_eq!(active(cx), Some(Surface::Diff));
        // Left as proactive panels put it, it gives way.
        proactive(cx);
        subagent(cx);
        assert_eq!(active(cx), Some(Surface::Subagents));
        // Hidden with the panel and brought back, it is the user's.
        proactive(cx);
        act(cx, &|view, window, cx| {
            view.toggle_right_panel(window, cx);
            view.toggle_right_panel(window, cx);
        });
        subagent(cx);
        assert_eq!(active(cx), Some(Surface::Diff));
    }

    #[gpui_kit::test]
    fn changes_the_user_opened_stay_theirs_after_a_turn_that_changed_files(
        cx: &mut TestAppContext,
    ) {
        let (owner, window, ids, dirs) = window_with_chats(cx, &["One"]);
        let root = dirs[1].path();
        let init = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(root)
            .status()
            .unwrap();
        assert!(init.success());
        // What a turn is compared with, and what it then changed.
        perihelion_git::create_checkpoint(root, &format!("run-1 {}", ids[0])).unwrap();
        std::fs::write(root.join("new"), "made by the turn").unwrap();
        let act = |cx: &mut TestAppContext,
                   f: &dyn Fn(
            &mut super::Workspace,
            &mut Window,
            &mut Context<super::Workspace>,
        )| {
            cx.update_window(window, |_, window, app| {
                owner.update(app, |view, cx| f(view, window, cx));
            })
            .unwrap();
            cx.run_until_parked();
        };
        let active = |cx: &mut TestAppContext| {
            owner.update(cx, |view, _| view.tabs_mut().and_then(|tabs| tabs.active))
        };
        let turn_ends = |cx: &mut TestAppContext| {
            act(cx, &|view, _, cx| {
                view.open_changes_after_turn(&ids[0], 1, cx)
            });
        };
        let subagent = |cx: &mut TestAppContext| {
            act(cx, &|view, _, cx| view.offer_subagents(ids[0].clone(), cx));
        };
        act(cx, &|view, window, cx| {
            view.settings.open_changes_proactively = true;
            view.open_thread(&ids[0], window, cx);
            view.open_surface(Surface::Diff, window, cx);
        });
        turn_ends(cx);
        subagent(cx);
        assert_eq!(active(cx), Some(Surface::Diff));
        // Opened by the turn's end, they give way.
        act(cx, &|view, window, cx| {
            view.close_surface(Surface::Diff, window, cx);
            view.close_surface(Surface::Subagents, window, cx);
        });
        turn_ends(cx);
        assert_eq!(active(cx), Some(Surface::Diff));
        subagent(cx);
        assert_eq!(active(cx), Some(Surface::Subagents));
    }

    #[gpui_kit::test]
    fn a_new_linked_pull_request_opens_its_panel_once(cx: &mut TestAppContext) {
        let (owner, window, ids, dirs) = window_with_chats(cx, &["One"]);
        for args in [
            vec!["init", "-q"],
            vec!["remote", "add", "origin", "git@github.com:o/r.git"],
        ] {
            let done = std::process::Command::new("git")
                .args(args)
                .current_dir(dirs[1].path())
                .status()
                .unwrap();
            assert!(done.success());
        }
        let has_tab = |cx: &mut TestAppContext| {
            owner.update(cx, |view, _| {
                view.tabs_mut()
                    .is_some_and(|tabs| tabs.all.contains(&Surface::PullRequest))
            })
        };
        let offer = |cx: &mut TestAppContext| {
            owner.update(cx, |view, cx| view.offer_pull_requests(cx));
            cx.run_until_parked();
        };
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_thread(&ids[0], window, cx);
                view.engine.link_item(&ids[0], "#7", "Fix it").unwrap();
            });
        })
        .unwrap();
        offer(cx);
        // Off by default.
        assert!(!has_tab(cx));
        owner.update(cx, |view, _| {
            view.settings.open_changes_proactively = true;
            view.engine.link_item(&ids[0], "#8", "And that").unwrap();
        });
        offer(cx);
        assert!(has_tab(cx));
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.close_surface(Surface::PullRequest, window, cx);
            });
        })
        .unwrap();
        offer(cx);
        assert!(!has_tab(cx));
        // Unlinking one brings nothing new.
        owner.update(cx, |view, _| {
            view.engine
                .unlink_item(&ids[0], "https://github.com/o/r/pull/8")
                .unwrap();
        });
        let reopen = |cx: &mut TestAppContext| {
            cx.update_window(window, |_, window, app| {
                owner.update(app, |view, cx| view.open_thread(&ids[0], window, cx));
            })
            .unwrap();
        };
        reopen(cx);
        offer(cx);
        assert!(!has_tab(cx));
        // A new one while the user is on another tab is left alone.
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_surface(Surface::Files, window, cx);
                view.engine.link_item(&ids[0], "#9", "More").unwrap();
            });
        })
        .unwrap();
        offer(cx);
        assert!(!has_tab(cx));
        // Seen again, the next new one opens.
        reopen(cx);
        owner.update(cx, |view, _| {
            view.engine.link_item(&ids[0], "#10", "Last").unwrap();
        });
        offer(cx);
        assert!(has_tab(cx));
    }
}
