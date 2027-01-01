//! T3 Code's "Work locally" after a worktree could not be made: the chat moves
//! to the project's checkout and its message goes from there. While one is being
//! made, `make_then_launch` does the same.

use super::*;

impl Workspace {
    /// Moves the chat `id` to the project's checkout and sends what waits in
    /// its message box, where the message that did not go is.
    pub(super) fn work_locally(
        &mut self,
        id: &ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let thread_id = id.clone();
        let Ok(root) = self.engine.workdir_of(id) else {
            return;
        };
        if !self.claim_folder(&root, cx) {
            return;
        }
        self.setup_failed.remove(&thread_id);
        self.drop_setup_card(&thread_id);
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
                        if this.shows(&thread_id) {
                            this.open_thread_inner(&thread_id, false, window, cx);
                        }
                        if this.popped(&thread_id) {
                            this.reload_popouts();
                            this.send_popped(&thread_id, false, window, cx);
                        } else if this.shows(&thread_id) {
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
