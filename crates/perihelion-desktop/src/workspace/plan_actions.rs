//! What a proposed plan offers, as T3 Code's plan card does: copy it, save it
//! as Markdown where the user says or in the chat's folder, and fold it.

use super::*;
use crate::menus::{self, Entry};
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::{ClickEvent, ElementId};

/// The most bytes of a title in a file name: room is left for ".md" and a
/// browser's " (1)" within a file system's 255.
const NAME_BYTES: usize = 240;
/// How many steps of a folded plan show.
const FOLDED_STEPS: usize = 10;
/// How tall a folded plan with no steps is: about ten lines.
const FOLDED_HEIGHT: f32 = 200.;

/// Whether a plan is long enough to start folded.
fn folds(plan: &str) -> bool {
    plan.len() > 900 || plan.lines().count() > 20
}

/// The first heading of `plan`, without its marks.
fn title(plan: &str) -> Option<String> {
    let mut fenced = false;
    plan.lines().find_map(|line| {
        let line = line.trim_start_matches('\u{feff}');
        let text = line.trim_start_matches(' ');
        if text.starts_with("```") || text.starts_with("~~~") {
            fenced = !fenced;
        }
        let rest = text.trim_start_matches('#');
        let marks = text.len() - rest.len();
        if fenced
            || line.len() - text.len() > 3
            || !(1..=6).contains(&marks)
            || !rest.starts_with([' ', '\t'])
        {
            return None;
        }
        let title = rest.trim().trim_end_matches('#').replace(['*', '`'], "");
        (!title.trim().is_empty()).then(|| title.trim().to_owned())
    })
}

/// T3 Code's file name of a plan: its title as a slug, or `plan.md`.
fn file_name(plan: &str) -> String {
    let title = title(plan).unwrap_or_default().to_lowercase();
    let mut slug = String::new();
    for c in title.chars() {
        if c.is_alphanumeric() {
            slug.push(c);
        } else if !"`'\".,!?()[]{}".contains(c) && !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    while slug.len() > NAME_BYTES {
        slug.pop();
    }
    let slug = slug.trim_end_matches('-');
    // Windows keeps these names for devices, even before ".md".
    let device = matches!(slug, "con" | "prn" | "aux" | "nul")
        || (slug.len() == 4
            && (slug.starts_with("com") || slug.starts_with("lpt"))
            && matches!(slug.as_bytes()[3], b'1'..=b'9'));
    match slug {
        "" => "plan.md".into(),
        _ if device => format!("{slug}-plan.md"),
        _ => format!("{slug}.md"),
    }
}

/// The "Plan actions" button of a plan of a chat that works in `workdir`.
pub(super) fn menu_button(
    id: impl Into<ElementId>,
    plan: &str,
    workdir: PathBuf,
    cx: &mut Context<Workspace>,
) -> impl IntoElement {
    let owner = cx.entity().downgrade();
    let plan = format!("{}\n", plan.trim_end());
    Button::new(id)
        .icon(IconName::Ellipsis)
        .ghost()
        .xsmall()
        .tooltip("Plan actions")
        .accessibility_label("Plan actions")
        .dropdown_menu(move |menu, window, cx| {
            let (copied, saved, kept) = (plan.clone(), plan.clone(), plan.clone());
            let (name, folder) = (file_name(&plan), workdir.clone());
            let (owner, workdir) = (owner.clone(), workdir.clone());
            let entries = [
                Entry::copy("Copy to clipboard", copied),
                Entry::new("Download as markdown").run({
                    let owner = owner.clone();
                    move |_, cx| {
                        let task = crate::file_clipboard::save_text(
                            name.clone(),
                            saved.clone(),
                            &folder,
                            cx,
                        );
                        let owner = owner.clone();
                        cx.spawn(async move |cx| {
                            if let Err(error) = task.await {
                                let _ = owner.update(cx, |this, cx| {
                                    this.notice = Some(error.into());
                                    cx.notify();
                                });
                            }
                        })
                        .detach();
                    }
                }),
                Entry::new("Save to workspace").run(move |window, cx| {
                    let _ = owner.update(cx, |this, cx| {
                        this.open_save_plan(kept.clone(), workdir.clone(), window, cx)
                    });
                }),
            ];
            menus::fill(menu, &entries, window, cx)
        })
}

impl Workspace {
    /// Asks where in the chat's folder the plan goes.
    fn open_save_plan(
        &mut self,
        plan: String,
        workdir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = file_name(&plan);
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(name.clone()));
        input.update(cx, |state, cx| {
            state.set_value(name, window, cx);
            state.focus(window, cx);
        });
        // Why the last try failed: the dialog stays with what was typed.
        let failed = Rc::new(RefCell::new(None::<String>));
        let shown = Rc::new(Cell::new(None));
        let writing = Rc::new(Cell::new(false));
        let save = Rc::new({
            let (owner, input) = (cx.entity().downgrade(), input.clone());
            let (workdir, failed, shown) = (workdir.clone(), failed.clone(), shown.clone());
            move |window: &mut Window, cx: &mut App| {
                if writing.get() {
                    return;
                }
                let path = input.read(cx).value().trim().to_owned();
                if path.is_empty() {
                    failed.replace(Some("Enter a workspace path.".into()));
                    return window.refresh();
                }
                let (workdir, plan) = (workdir.clone(), plan.clone());
                let saved = cx.background_spawn(async move {
                    crate::file_explorer::write_in_root(&workdir, &path, &plan)
                });
                writing.set(true);
                let (owner, failed) = (owner.clone(), failed.clone());
                let (shown, writing) = (shown.clone(), writing.clone());
                window
                    .spawn(cx, async move |cx| {
                        let saved = saved.await;
                        writing.set(false);
                        let _ = cx.update(|window, cx| match saved {
                            Ok(path) => {
                                // Another dialog may be on top by now.
                                if let Some(id) = shown.get() {
                                    window.close_dialog_by_id(id, cx);
                                }
                                let _ = owner.update(cx, |this, cx| {
                                    this.notice =
                                        Some(format!("Plan saved to workspace: {path}").into());
                                    cx.notify();
                                });
                            }
                            Err(error) => {
                                failed.replace(Some(format!("Could not save plan: {error}")));
                                window.refresh();
                            }
                        });
                    })
                    .detach();
            }
        });
        let pressed = save.clone();
        cx.subscribe_in(&input, window, move |_, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                // The dialog's own update of this view comes after this one.
                let pressed = pressed.clone();
                window.defer(cx, move |window, cx| pressed(window, cx));
            }
        })
        .detach();
        let description = format!("Enter a path relative to {}.", workdir.display());
        let id = crate::dialogs::form(window, cx, move |form, _, cx| {
            let save = save.clone();
            let mut form = form
                .title("Save plan to workspace")
                .description(description.clone())
                .width(px(520.))
                .child(Input::new(&input).id("plan-path"));
            if let Some(error) = failed.borrow().clone() {
                form = form.child(
                    div()
                        .id("plan-save-error")
                        .test_support()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(error),
                );
            }
            form.footer(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("plan-save-cancel")
                            .outline()
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("plan-save")
                            .primary()
                            .label("Save")
                            .on_click(move |_, window, cx| save(window, cx)),
                    ),
            )
        });
        shown.set(Some(id));
    }

    /// The row of the agent's plan in the transcript: its steps, what to do with
    /// it, and for a long one a fold.
    pub(super) fn render_plan_row(
        &self,
        open: &OpenThread,
        item: &Item,
        expanded: bool,
        toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = theme::palette(cx);
        let entries: Vec<(String, String)> = item
            .detail
            .as_ref()
            .and_then(|detail| detail.get("entries"))
            .and_then(|entries| entries.as_array())
            .map(|entries| {
                entries
                    .iter()
                    .map(|entry| {
                        let field = |name: &str| {
                            entry
                                .get(name)
                                .and_then(|value| value.as_str())
                                .unwrap_or_default()
                                .to_string()
                        };
                        (field("content"), field("status"))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let can_fold = folds(&item.text) && (entries.is_empty() || entries.len() > FOLDED_STEPS);
        // Find counts and marks every step, so none is folded away while it is open.
        let finding = (self.thread_find.as_ref()).is_some_and(|find| find.thread == open.thread.id);
        let shown = if can_fold && !expanded && !finding {
            FOLDED_STEPS
        } else {
            entries.len()
        };
        let mut seen = 0;
        // A plan that came with no steps is its text.
        let body = entries.is_empty().then(|| {
            div()
                .id("plan-text")
                .test_support()
                .when(can_fold && !expanded && !finding, |text| {
                    text.max_h(px(FOLDED_HEIGHT)).overflow_hidden()
                })
                .text_sm()
                .text_color(palette.text_secondary)
                .child(self.found_text(item, &item.text, 0, &mut 0, cx))
        });
        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("Plan"),
                    )
                    .child(menu_button(
                        SharedString::from(format!("plan-actions-{}", item.id.as_str())),
                        &item.text,
                        open.workdir.clone(),
                        cx,
                    )),
            )
            .children(body)
            .children(entries.into_iter().take(shown).enumerate().map(
                |(part, (content, status))| {
                    let content = self.found_text(item, &content, part, &mut seen, cx);
                    let done = status == "completed";
                    h_flex()
                        .items_start()
                        .gap_2()
                        .text_sm()
                        .text_color(if done {
                            cx.theme().muted_foreground
                        } else {
                            palette.text_secondary
                        })
                        .child(
                            Icon::new(if done {
                                IconName::CircleCheck
                            } else if status == "in_progress" {
                                IconName::CircleDot
                            } else {
                                IconName::Circle
                            })
                            .small()
                            .mt_0p5(),
                        )
                        .child(div().min_w_0().child(content))
                },
            ))
            .when(can_fold && !finding, |row| {
                row.child(
                    h_flex().justify_center().child(
                        Button::new("plan-fold")
                            .outline()
                            .xsmall()
                            .label(if expanded {
                                "Collapse plan"
                            } else {
                                "Expand plan"
                            })
                            .on_click(toggle),
                    ),
                )
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::shortcuts::tests::window_with_chats;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn a_plan_with_no_steps_shows_its_text(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let mut frame = |act: &dyn Fn(&mut gpui_kit::Window, &mut App)| {
            cx.update_window(window, |_, window, app| {
                act(window, app);
                window.render_frame(app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        frame(&|window, app| owner.update(app, |view, cx| view.open_thread(&ids[0], window, cx)));
        frame(&|_, app| {
            owner.update(app, |view, cx| {
                let open = view.open.as_mut().unwrap();
                open.items.push(Item {
                    id: ItemId::generate(),
                    thread_id: open.thread.id.clone(),
                    run_id: None,
                    run_ordinal: 1,
                    session_id: None,
                    kind: ItemKind::ProposedPlan,
                    text: "Add a form\n".repeat(30),
                    detail: None,
                    status: perihelion_core::ItemStatus::Completed,
                    run_status: None,
                    created_at: 1,
                });
                open.transcript.changed(0);
                cx.notify();
            })
        });
        frame(&|_, _| {});
        frame(&|window, _| {
            assert!(window.try_find("plan-text").is_some());
            assert!(window.try_find("plan-fold").is_some(), "a long plan folds");
        });
    }

    #[gpui_kit::test]
    fn a_save_that_fails_keeps_the_dialog_and_what_was_typed(cx: &mut TestAppContext) {
        let (owner, window, ids, dirs) = window_with_chats(cx, &["One"]);
        let folder = dirs[1].path().to_path_buf();
        let mut frame = |act: &dyn Fn(&mut gpui_kit::Window, &mut App)| {
            cx.update_window(window, |_, window, app| {
                act(window, app);
                window.render_frame(app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        frame(&|window, app| owner.update(app, |view, cx| view.open_thread(&ids[0], window, cx)));
        frame(&|window, app| {
            owner.update(app, |view, cx| {
                view.open_save_plan("# Plan".into(), folder.clone(), window, cx)
            })
        });
        frame(&|_, _| {});
        // The path is selected whole, so typing takes its place.
        frame(&|window, app| window.press("secondary-a", app));
        frame(&|window, app| window.input("../out.md", app));
        frame(&|window, app| window.click("plan-save", app));
        frame(&|window, _| assert!(window.try_find("plan-save-error").is_some()));
        frame(&|window, app| window.press("secondary-a", app));
        frame(&|window, app| window.input("in.md", app));
        frame(&|window, app| window.click("plan-save", app));
        frame(&|window, _| assert!(window.try_find("plan-save").is_none()));
        assert_eq!(
            std::fs::read_to_string(dirs[1].path().join("in.md")).unwrap(),
            "# Plan"
        );
    }

    #[test]
    fn a_plans_file_is_named_after_its_heading() {
        for (plan, name) in [
            ("# Add a Form, (v2)!\n\nbody", "add-a-form-v2.md"),
            (
                "```\n# not this\n```\n## **Real** `title` ##",
                "real-title.md",
            ),
            ("- [ ] step one", "plan.md"),
            ("# CON", "con-plan.md"),
            ("#\tCafé / naïve", "café-naïve.md"),
        ] {
            assert_eq!(file_name(plan), name, "{plan}");
        }
        assert!(file_name(&format!("# {}", "é".repeat(200))).len() <= NAME_BYTES + 3);
        assert!(!folds("short"));
        assert!(folds(&"step\n".repeat(21)));
    }

    #[test]
    fn a_plan_is_saved_only_inside_the_chats_folder() {
        use crate::file_explorer::write_in_root;
        let folder = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = folder.path();
        assert_eq!(
            write_in_root(root, "docs/plan.md", "a").unwrap(),
            "docs/plan.md"
        );
        // As in T3 Code, a file that is there is written over.
        write_in_root(root, "docs/plan.md", "b").unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("docs/plan.md")).unwrap(),
            "b"
        );
        for bad in ["", "../plan.md", "/tmp/plan.md", ".git/config"] {
            assert!(write_in_root(root, bad, "x").is_err(), "{bad}");
        }
        #[cfg(unix)]
        {
            let secret = outside.path().join("secret");
            std::fs::write(&secret, "kept").unwrap();
            std::os::unix::fs::symlink(&secret, root.join("link.md")).unwrap();
            std::os::unix::fs::symlink(outside.path().join("none"), root.join("dangling")).unwrap();
            std::os::unix::fs::symlink(outside.path(), root.join("out")).unwrap();
            for bad in ["link.md", "dangling", "out/plan.md"] {
                assert!(write_in_root(root, bad, "x").is_err(), "{bad}");
            }
            assert_eq!(std::fs::read_to_string(secret).unwrap(), "kept");
            assert!(!outside.path().join("plan.md").exists());
        }
    }
}
