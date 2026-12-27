//! The terminal tab of a chat's own window. The shells of the chat's folder show
//! there instead of in the main window, which says where they are. Nothing is
//! started again, and they go back when the tab or the window closes.
// shortcut: one shell on screen at a time. The main window's splits, find field
// and shell menu stay there; the window has a tab for each shell.

use super::right_panel::Surface;
use super::*;
use gpui_kit::base::TestSupportExt as _;
use std::path::Path;

/// The folder whose shells a window shows.
pub(super) struct Shells {
    pub(super) dir: PathBuf,
    /// What the chat's project scripts add to a shell's environment.
    pub(super) env: Vec<(String, String)>,
}

impl Workspace {
    /// The chat whose window has the shells of `dir`. Of two chats working in
    /// one folder, the same one always does.
    pub(super) fn terminals_held_by(&self, dir: &Path) -> Option<&ThreadId> {
        (self.popouts.iter())
            .filter(|(id, popout)| {
                popout.shells.as_ref().is_some_and(|held| held.dir == dir)
                    && (self.right.tabs.get(*id))
                        .is_some_and(|tabs| tabs.all.contains(&Surface::Terminal))
            })
            .map(|(id, _)| id)
            .min_by_key(|id| id.as_str())
    }

    /// Notes that the window of `id` shows the shells of its chat's folder.
    pub(super) fn popped_hold_terminals(&mut self, id: &ThreadId) {
        let Some(dir) = self.draft_workdir(id) else {
            return;
        };
        if let Some(popout) = self.popouts.get_mut(id)
            && popout.shells.as_ref().is_none_or(|held| held.dir != dir)
        {
            popout.shells = Some(Shells {
                dir,
                env: Vec::new(),
            });
        }
    }

    /// Starts a shell for the window of `id`; with `first`, only while its
    /// folder has none. The main window makes it, as it makes every shell.
    pub(super) fn popped_new_terminal(
        &mut self,
        id: &ThreadId,
        first: bool,
        cx: &mut Context<Self>,
    ) {
        let (Some(thread), Some(held)) = (
            self.popped_thread(id),
            (self.popouts.get(id)).and_then(|popout| popout.shells.as_ref()),
        ) else {
            return;
        };
        let (dir, chat) = (held.dir.clone(), id.clone());
        let (engine, main) = (self.engine.clone(), self.window_handle);
        cx.spawn(async move |this, cx| {
            let scripts = cx
                .background_spawn(async move { engine.worktree_scripts(&thread) })
                .await;
            let _ = main.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| {
                    // The tab or the window may be gone by now.
                    if this.terminals_held_by(&dir) != Some(&chat)
                        || first && this.terminals.contains_key(&dir)
                    {
                        return;
                    }
                    match scripts {
                        Ok(scripts) => {
                            if let Some(held) =
                                (this.popouts.get_mut(&chat)).and_then(|p| p.shells.as_mut())
                            {
                                held.env = scripts.env;
                            }
                        }
                        Err(error) => log::warn!("reading project scripts: {error}"),
                    }
                    let notice = this.notice.take();
                    this.push_terminal(dir, window, cx);
                    if let Some(why) = std::mem::replace(&mut this.notice, notice) {
                        this.refuse_popped(&chat, why, cx);
                    }
                    this.focus_popped_terminal(&chat, cx);
                })
            });
        })
        .detach();
    }

    /// Gives the keys to the shell on show in the window of `id`.
    fn focus_popped_terminal(&self, id: &ThreadId, cx: &mut Context<Self>) {
        let Some(popout) = self.popouts.get(id) else {
            return;
        };
        let (Some(window), Some(view)) = (
            popout.window,
            (popout.shells.as_ref()).and_then(|held| self.shell_on_show(&held.dir)),
        ) else {
            return;
        };
        let focus = view.read(cx).focus_handle();
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| focus.focus(window, cx));
        });
        cx.notify();
    }

    /// Closes shell `ix` of the window of `id`. The main window asks first, when
    /// there is something to ask.
    fn popped_close_terminal(&mut self, id: &ThreadId, ix: usize, cx: &mut Context<Self>) {
        let Some(dir) =
            (self.popouts.get(id)).and_then(|popout| Some(popout.shells.as_ref()?.dir.clone()))
        else {
            return;
        };
        let chat = id.clone();
        self.in_main(cx, move |this, window, cx| {
            let alive = (this.terminals.get(&dir))
                .and_then(|shells| shells.get(ix))
                .is_some_and(|shell| shell.read(cx).is_alive());
            if this.settings.confirm_terminal_close && alive {
                window.activate_window();
            }
            this.ask_close_terminal_in(dir, ix, window, cx);
            this.focus_popped_terminal(&chat, cx);
        });
    }

    /// What the main window shows in place of shells that are in a chat's window.
    pub(super) fn render_terminals_away(
        &self,
        holder: &ThreadId,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let title = (self.listed(holder))
            .map(|thread| thread.title.clone())
            .unwrap_or_default();
        let back = holder.clone();
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_3()
            .p_4()
            .bg(theme::palette(cx).terminal)
            .child(
                div()
                    .id("terminals-away")
                    .test_support()
                    .text_sm()
                    .text_center()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!(
                        "This folder’s terminals are in the window of “{title}”."
                    )),
            )
            .child(
                Button::new("terminals-back")
                    .outline()
                    .xsmall()
                    .label("Return to main window")
                    .on_click(cx.listener(move |this, _, _, cx| this.return_popout(&back, cx))),
            )
            .into_any_element()
    }

    /// The terminal tab of the window of `id`.
    pub(super) fn render_popped_terminal(
        &self,
        id: &ThreadId,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(dir) =
            (self.popouts.get(id)).and_then(|popout| Some(popout.shells.as_ref()?.dir.clone()))
        else {
            return div().into_any_element();
        };
        if let Some(holder) = self.terminals_held_by(&dir).filter(|holder| *holder != id) {
            let holder = holder.clone();
            return self.render_terminals_away(&holder, cx);
        }
        let shells = self.terminals.get(&dir).map_or(&[][..], Vec::as_slice);
        let shown = self.shell_on_show(&dir).cloned();
        let tabs = shells.iter().enumerate().map(|(ix, shell)| {
            let label = self.terminal_label(ix, shell, cx);
            let (chat, close) = (id.clone(), id.clone());
            h_flex()
                .flex_none()
                .child(
                    Button::new(SharedString::from(format!("popout-shell-{ix}")))
                        .ghost()
                        .xsmall()
                        .label(label.clone())
                        .selected(shown.as_ref() == Some(shell))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let held = (this.popouts.get(&chat)).and_then(|p| p.shells.as_ref());
                            if let Some(dir) = held.map(|held| held.dir.clone()) {
                                this.active_terminal.insert(dir, ix);
                                this.focus_popped_terminal(&chat, cx);
                            }
                        })),
                )
                .child(
                    Button::new(SharedString::from(format!("popout-shell-close-{ix}")))
                        .ghost()
                        .xsmall()
                        .icon(IconName::X)
                        .accessibility_label(format!("Close {label}"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.popped_close_terminal(&close, ix, cx)
                        })),
                )
        });
        let (new, add, close) = (id.clone(), id.clone(), id.clone());
        let active = (shown.as_ref())
            .and_then(|shown| shells.iter().position(|shell| shell == shown))
            .unwrap_or_default();
        v_flex()
            .id("popout-terminal")
            .test_support()
            .size_full()
            .bg(theme::palette(cx).terminal)
            .on_action(cx.listener(move |this, _: &NewTerminalTab, _, cx| {
                this.popped_new_terminal(&add, false, cx)
            }))
            .on_action(cx.listener(move |this, _: &CloseTerminalTab, _, cx| {
                this.popped_close_terminal(&close, active, cx)
            }))
            .child(
                h_flex()
                    .flex_none()
                    .flex_wrap()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .children(tabs)
                    .child(
                        Button::new("popout-shell-new")
                            .outline()
                            .xsmall()
                            .label("New Terminal")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.popped_new_terminal(&new, false, cx)
                            })),
                    ),
            )
            .child(match shown {
                Some(shell) => div()
                    .flex_1()
                    .min_h_0()
                    .px_2()
                    .py_1()
                    .child(shell)
                    .into_any_element(),
                None => div()
                    .p_4()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("No terminal sessions for this thread yet.")
                    .into_any_element(),
            })
            .into_any_element()
    }
}
