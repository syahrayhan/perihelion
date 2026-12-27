//! "Move to project…": the chat keeps its conversation and runs in another
//! project's folder, or in none, from the next message on. As T3 Code's, a
//! searchable list where picking a project moves the chat.

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::command::{Command, CommandItem, CommandState};

use super::*;

/// Where a chat can go; `None` is "No project".
type Destination = Option<ProjectId>;

/// One row of the picker.
#[derive(Clone)]
struct Choice {
    target: Destination,
    name: SharedString,
    /// Also found by its folder.
    folder: String,
}

impl Workspace {
    /// The projects `thread_id` can move to, `dropped` first. Its own counts
    /// only from a worktree, which it then leaves.
    fn move_choices(&self, thread_id: &ThreadId, dropped: Option<&Destination>) -> Vec<Choice> {
        let Some((entry, thread)) = self.projects.iter().find_map(|entry| {
            let thread = entry.threads.iter().find(|t| t.id == *thread_id)?;
            Some((entry, thread))
        }) else {
            return Vec::new();
        };
        let own = &entry.project.id;
        let mut listed: Vec<&ProjectEntry> = (self.projects.iter())
            .filter(|other| !other.scratch && !other.meta.archived)
            .filter(|other| other.project.id != *own || thread.worktree_path.is_some())
            .collect();
        // Pinned before the rest, and the chat's own before both.
        listed.sort_by_key(|other| (other.project.id != *own, !other.meta.pinned));
        let pinned = listed.iter().filter(|other| other.meta.pinned).count();
        let mut choices: Vec<Choice> = listed
            .iter()
            .map(|other| Choice {
                target: Some(other.project.id.clone()),
                name: other.project.name.clone().into(),
                folder: other.project.root_path.clone(),
            })
            .collect();
        if !entry.scratch && self.engine.scratch_available() {
            let at = (pinned + 1).min(choices.len());
            choices.insert(
                at,
                Choice {
                    target: None,
                    name: perihelion_engine::SCRATCH_PROJECT_NAME.into(),
                    folder: "without project none".into(),
                },
            );
        }
        if let Some(dropped) = dropped {
            choices.sort_by_key(|choice| choice.target != *dropped);
        }
        choices
    }

    /// A chat dropped on the folder of another project: the picker, with that
    /// project first. A chat that works stays where it is, as in its menu.
    pub(super) fn drop_on_folder(
        &mut self,
        thread_id: &ThreadId,
        project: &ProjectId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let holds = |entry: &&ProjectEntry| entry.threads.iter().any(|t| t.id == *thread_id);
        let elsewhere =
            (self.projects.iter().find(holds)).is_some_and(|entry| entry.project.id != *project);
        let Some(onto) = self.projects.iter().find(|e| e.project.id == *project) else {
            return;
        };
        if elsewhere && !self.thread_busy(thread_id) {
            let dropped = (!onto.scratch).then(|| project.clone());
            self.open_move_thread(thread_id, Some(dropped), window, cx);
        }
    }

    /// Opens the picker, with the project the chat was `dropped` on first.
    pub(super) fn open_move_thread(
        &mut self,
        thread_id: &ThreadId,
        dropped: Option<Destination>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let choices = self.move_choices(thread_id, dropped.as_ref());
        if choices.is_empty() {
            return;
        }
        let state = cx.new(|cx| CommandState::new(window, cx));
        let owner = cx.entity().downgrade();
        let thread = thread_id.clone();
        let focused = Cell::new(false);
        crate::dialogs::form(window, cx, move |form, window, cx| {
            // Only once the list is drawn has it a search field to focus.
            if !focused.replace(true) {
                let state = state.clone();
                window.defer(cx, move |window, cx| {
                    state.update(cx, |state, cx| state.focus(window, cx));
                });
            }
            let (owner, thread) = (owner.clone(), thread.clone());
            let rows = choices.clone();
            let items = choices.iter().map(|choice| {
                CommandItem::new()
                    .label(choice.name.clone())
                    .keywords([choice.folder.clone()])
                    .icon(match choice.target {
                        Some(_) => IconName::Folder,
                        None => IconName::MessageSquareDashed,
                    })
            });
            form.title("Move to project…").width(px(448.)).child(
                Command::new(&state)
                    .items(items)
                    .placeholder("Move to project…")
                    .bordered(false)
                    .empty(|_, _, _| div().p_4().text_sm().child("No matching projects."))
                    .footer(|_, _, cx| {
                        div()
                            .px_3()
                            .py_2()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("Files don't move")
                    })
                    .on_confirm(move |index, window, cx| {
                        let Some(choice) = rows.get(index.row) else {
                            return;
                        };
                        window.close_dialog(cx);
                        let (thread, target) = (thread.clone(), choice.target.clone());
                        let _ = owner
                            .update(cx, |owner, cx| owner.move_chat(&thread, target, window, cx));
                    }),
            )
        });
    }

    pub(super) fn move_chat(
        &mut self,
        thread_id: &ThreadId,
        target: Destination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = thread_id.clone();
        self.while_busy(
            vec![thread_id.clone()],
            move |engine| engine.move_thread(&id, target.as_ref()),
            |this, chats, moved, window, cx| {
                let (changed, name) = match moved {
                    Ok(project) => (Ok(None), Some(project.name)),
                    Err(error) => (Err(error), None),
                };
                this.after_folder_change(chats, changed, window, cx);
                if let Some(name) = name {
                    this.notice = Some(format!("Thread moved to {name}.").into());
                }
            },
            window,
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use crate::command_palette::PaletteEvent;
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::{AppContext as _, TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn a_chat_moves_to_the_project_picked(cx: &mut TestAppContext) {
        let (owner, window, chats, _dirs) = window_with_chats(cx, &["One"]);
        let folder = tempfile::tempdir().unwrap();
        let other = owner.update(cx, |owner, _| {
            let other = owner.engine.add_project(folder.path()).unwrap().id;
            owner.reload_projects();
            other
        });
        cx.update_window(window, |_, window, app| {
            owner.update(app, |owner, cx| {
                owner.open_move_thread(&chats[0], None, window, cx)
            });
            window.render_frame(app);
        })
        .unwrap();
        cx.run_until_parked();
        // Enter takes the first row, here the one other project.
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.press("enter", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            assert!(!window.has_active_dialog(app));
        })
        .unwrap();
        cx.run_until_parked();
        assert!(owner.read_with(cx, |owner, _| owner.preparing.is_empty()));
        owner.read_with(cx, |owner, _| {
            let entry = owner
                .projects
                .iter()
                .find(|entry| entry.project.id == other)
                .unwrap();
            assert!(entry.threads.iter().any(|thread| thread.id == chats[0]));
        });
    }

    #[gpui_kit::test]
    fn a_chat_dropped_on_a_folder_has_that_project_first(cx: &mut TestAppContext) {
        let (owner, window, chats, dirs) = window_with_chats(cx, &["One"]);
        let _keep = dirs;
        let folders = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
        let (own, onto) = owner.update(cx, |owner, _| {
            let own = owner.projects[0].project.id.clone();
            let ids = folders
                .each_ref()
                .map(|folder| owner.engine.add_project(folder.path()).unwrap().id);
            owner.reload_projects();
            // The one the list would not start with.
            (own, ids[1].clone())
        });
        cx.update_window(window, |_, window, app| {
            owner.update(app, |owner, cx| {
                owner.drop_on_folder(&chats[0], &own, window, cx)
            });
            assert!(!window.has_active_dialog(app), "it is in that project");
            owner.update(app, |owner, cx| {
                owner.drop_on_folder(&chats[0], &onto, window, cx)
            });
            window.render_frame(app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.press("enter", app);
        })
        .unwrap();
        cx.run_until_parked();
        owner.read_with(cx, |owner, _| {
            let entry = (owner.projects.iter())
                .find(|entry| entry.project.id == onto)
                .unwrap();
            assert!(entry.threads.iter().any(|thread| thread.id == chats[0]));
        });
    }

    #[gpui_kit::test]
    fn a_project_picked_in_the_palette_takes_the_chat_at_once(cx: &mut TestAppContext) {
        let (owner, window, chats, _dirs) = window_with_chats(cx, &["One"]);
        let folder = tempfile::tempdir().unwrap();
        let other = owner.update(cx, |owner, _| {
            let other = owner.engine.add_project(folder.path()).unwrap().id;
            owner.reload_projects();
            other
        });
        cx.update_window(window, |_, window, app| {
            owner.update(app, |owner, cx| owner.open_command_palette(window, cx));
            let (palette, ..) = owner.read(app).palette.as_ref().unwrap();
            palette.clone().update(app, |_, cx| {
                cx.emit(PaletteEvent::MoveTo(chats[0].clone(), Some(other.clone())))
            });
        })
        .unwrap();
        cx.run_until_parked();
        owner.read_with(cx, |owner, _| {
            let entry = owner
                .projects
                .iter()
                .find(|entry| entry.project.id == other)
                .unwrap();
            assert!(entry.threads.iter().any(|thread| thread.id == chats[0]));
        });
    }

    #[gpui_kit::test]
    fn the_palette_copies_the_chat_over_settings_and_offers_no_areas(cx: &mut TestAppContext) {
        let (owner, window, chats, _dirs) = window_with_chats(cx, &["One"]);
        // Whether the palette offers to focus the next area.
        let open = |cx: &mut TestAppContext, settings: bool| {
            cx.update_window(window, |_, window, app| {
                if settings {
                    owner.update(app, |owner, cx| owner.open_settings(window, cx));
                    window.render_frame(app);
                }
                owner.update(app, |owner, cx| owner.open_command_palette(window, cx));
                window.render_frame(app);
                window.input(">focus next", app);
            })
            .unwrap();
            // The palette ranks once the input has told it.
            cx.run_until_parked();
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                (0..5usize).any(|row| {
                    window
                        .try_find(("palette-row", row))
                        .is_some_and(|row| row.label() == Some("Focus next workspace area"))
                })
            })
            .unwrap()
        };
        assert!(open(cx, false));
        cx.update_window(window, |_, window, app| {
            owner.update(app, |owner, cx| owner.close_palette(window, cx));
        })
        .unwrap();
        assert!(!open(cx, true));
        cx.update_window(window, |_, _, app| {
            let (palette, ..) = owner.read(app).palette.as_ref().unwrap();
            palette
                .clone()
                .update(app, |_, cx| cx.emit(PaletteEvent::CopyChatLink));
        })
        .unwrap();
        cx.run_until_parked();
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(copied.as_deref(), Some(chats[0].as_str()));
    }

    #[gpui_kit::test]
    fn a_chat_opened_under_the_palette_closes_it(cx: &mut TestAppContext) {
        let (owner, window, chats, _dirs) = window_with_chats(cx, &["One", "Two"]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |owner, cx| {
                owner.open_thread(&chats[0], window, cx);
                owner.open_command_palette(window, cx);
                // Reading the chat again is no change.
                owner.open_thread(&chats[0], window, cx);
                assert!(owner.palette.is_some());
                owner.open_thread(&chats[1], window, cx);
                assert!(owner.palette.is_none());
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn an_event_that_names_another_chat_is_refused(cx: &mut TestAppContext) {
        let (owner, window, chats, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let folder = cx.update(|app| {
            let owner = owner.read(app);
            let thread = owner.engine.store().get_thread(&chats[0]).unwrap().unwrap();
            owner.engine.workdir(&thread).unwrap()
        });
        std::fs::write(folder.join("a.txt"), "a\n").unwrap();
        let file = |thread: &perihelion_core::ThreadId| PaletteEvent::OpenFile {
            thread: Some(thread.clone()),
            path: "a.txt".into(),
            line: None,
        };
        let send = |cx: &mut TestAppContext, event: PaletteEvent| {
            cx.update_window(window, |_, window, app| {
                owner.update(app, |owner, cx| {
                    owner.open_thread(&chats[0], window, cx);
                    owner.open_command_palette(window, cx);
                    let view = owner.palette.as_ref().unwrap().0.clone();
                    view.update(cx, |_, cx| cx.emit(event));
                });
            })
            .unwrap();
        };
        send(cx, PaletteEvent::RegenerateTitle(chats[1].clone()));
        owner.read_with(cx, |owner, _| assert!(owner.regenerating_titles.is_empty()));
        send(cx, PaletteEvent::InitializeGit(chats[1].clone()));
        send(cx, file(&chats[1]));
        cx.run_until_parked();
        assert!(!folder.join(".git").exists());
        owner.read_with(cx, |owner, _| assert!(owner.file_explorer.is_none()));
        // The same event for the open chat goes through.
        send(cx, file(&chats[0]));
        cx.run_until_parked();
        owner.read_with(cx, |owner, _| assert!(owner.file_explorer.is_some()));
    }

    #[gpui_kit::test]
    fn a_working_chat_is_not_offered_a_move(cx: &mut TestAppContext) {
        let (owner, window, chats, _dirs) = window_with_chats(cx, &["One"]);
        let folder = tempfile::tempdir().unwrap();
        owner.update(cx, |owner, _| {
            owner.engine.add_project(folder.path()).unwrap();
            owner.reload_projects();
        });
        cx.update_window(window, |_, window, app| {
            owner.update(app, |owner, cx| {
                owner.open_thread(&chats[0], window, cx);
                owner.preparing.insert(chats[0].clone());
                owner.open_command_palette(window, cx);
            });
            window.render_frame(app);
            window.input("move to project", app);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            let offered: Vec<_> = (0..5usize)
                .filter_map(|row| window.try_find(("palette-row", row)))
                .filter_map(|row| row.label().map(str::to_string))
                .filter(|label| label.starts_with("Move to project"))
                .collect();
            assert!(offered.is_empty(), "{offered:?}");
        })
        .unwrap();
    }
}
