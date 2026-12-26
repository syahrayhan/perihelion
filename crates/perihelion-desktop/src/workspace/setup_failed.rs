//! What a chat offers after its worktree could not be made or was stopped:
//! T3 Code's "Work locally", which sends the message in the project's checkout.

use super::*;

impl Workspace {
    pub(super) fn render_setup_failed(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let why = self.setup_failed.get(&open.thread.id)?;
        if self.preparing.contains(&open.thread.id) || open.thread.worktree_path.is_some() {
            return None;
        }
        let palette = theme::palette(cx);
        let dismissed = open.thread.id.clone();
        Some(
            h_flex()
                .px_3()
                .py_1p5()
                .gap_2()
                .text_xs()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(cx.theme().border)
                .bg(palette.inset)
                .child(Icon::new(IconName::TriangleAlert).xsmall())
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(if why.is_some() {
                            "Worktree setup failed"
                        } else {
                            "Worktree setup cancelled"
                        })
                        .children(
                            why.clone()
                                .map(|why| div().text_color(palette.text_secondary).child(why)),
                        ),
                )
                .child(
                    Button::new("setup-work-locally")
                        .ghost()
                        .xsmall()
                        .label("Work locally")
                        .on_click(cx.listener(|this, _, window, cx| this.work_locally(window, cx))),
                )
                .child(
                    Button::new("setup-failed-dismiss")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .tooltip("Dismiss")
                        .accessibility_label("Dismiss")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.setup_failed.remove(&dismissed);
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    /// Moves the open chat to the project's checkout and sends what is in the
    /// composer, where the message that did not go is.
    fn work_locally(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        let (thread_id, root) = (open.thread.id.clone(), open.workdir.clone());
        if !self.claim_folder(&root, cx) {
            return;
        }
        self.setup_failed.remove(&thread_id);
        let (engine, in_use) = (self.engine.clone(), self.terminal_folders());
        cx.spawn_in(window, async move |this, cx| {
            let id = thread_id.clone();
            let moved = cx
                .background_spawn(async move {
                    engine.set_workspace_choice(&id, WorkspaceChoice::Current, &in_use)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                release_git(&this.git_busy.clone(), &root, cx);
                match moved {
                    Ok(_) => {
                        this.reload_projects();
                        if this.open.as_ref().is_some_and(|o| o.thread.id == thread_id) {
                            this.open_thread_inner(&thread_id, false, window, cx);
                            this.send(window, cx);
                        }
                    }
                    Err(error) => this.fail("Couldn't change the workspace", error),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use crate::workspace::shortcuts::tests::memory_window;
    use gpui_kit::{AppContext as _, TestAppContext, test::TestWindowExt as _};
    use perihelion_engine::WorkspaceChoice;

    #[gpui_kit::test]
    fn work_locally_sends_the_message_in_the_checkout(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = memory_window(cx, &["One"]);
        cx.executor().allow_parking();
        let on = |cx: &mut TestAppContext,
                  act: &dyn Fn(&mut gpui_kit::Window, &mut gpui_kit::App)| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
                window.render_frame(app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        on(cx, &|window, app| {
            owner.update(app, |view, cx| {
                // An agent that quits at once: only the recorded message is looked for.
                let agent = view
                    .engine
                    .add_custom_provider(perihelion_engine::CustomProviderConfig {
                        id: String::new(),
                        label: "Quits".into(),
                        program: "/bin/sh".into(),
                        args: vec!["-c".into(), "exit 1".into()],
                        env: Vec::new(),
                        default_model: "default".into(),
                        enabled: true,
                        registry: None,
                    })
                    .unwrap();
                view.agents = view.engine.workspace_agents();
                view.agent_ix = view
                    .agents
                    .iter()
                    .position(|a| a.provider == agent)
                    .unwrap();
                view.open_thread(&ids[0], window, cx);
                let root = view.open.as_ref().unwrap().workdir.clone();
                let run = |args: &[&str]| {
                    let git = std::process::Command::new("git")
                        .args(args)
                        .current_dir(&root)
                        .status();
                    assert!(git.unwrap().success());
                };
                for args in [
                    &["init", "-q"][..],
                    &[
                        "-c",
                        "user.name=t",
                        "-c",
                        "user.email=t@example.com",
                        "commit",
                        "-qm",
                        "first",
                        "--allow-empty",
                    ],
                ] {
                    run(args);
                }
                run(&["branch", "gone"]);
                view.engine
                    .set_workspace_choice(
                        &ids[0],
                        WorkspaceChoice::NewWorktree {
                            base: Some("gone".into()),
                            from_origin: false,
                        },
                        &[],
                    )
                    .unwrap();
                run(&["branch", "-qD", "gone"]);
                view.open_thread(&ids[0], window, cx);
            })
        });
        on(cx, &|window, app| {
            owner.update(app, |view, cx| {
                view.composer
                    .update(cx, |input, cx| input.set_value("hello", window, cx));
                view.send(window, cx);
            })
        });
        let wait = |cx: &mut TestAppContext,
                    done: &dyn Fn(&crate::workspace::Workspace) -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while !cx.read(|app| done(owner.read(app))) {
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(20));
                cx.run_until_parked();
            }
        };
        wait(cx, &|view| view.setup_failed.contains_key(&ids[0]));
        on(cx, &|window, app| window.click("setup-work-locally", app));
        wait(cx, &|view| {
            view.open
                .as_ref()
                .is_some_and(|open| open.items.iter().any(|item| item.text == "hello"))
        });
        cx.read(|app| {
            let open = owner.read(app).open.as_ref().unwrap();
            assert_eq!(open.thread.worktree_path, None);
        });
    }
}
