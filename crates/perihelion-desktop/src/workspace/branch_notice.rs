//! "Branch changed from …": the checkout moved off the branch a chat last ran
//! on, as T3 Code says above the composer.

use super::*;
use gpui_kit::component::tooltip::Tooltip;

/// A chat, the branch it last ran on and the one checked out now.
type Key = (ThreadId, String, String);

#[derive(Default)]
pub(super) struct BranchNotice {
    /// The mismatch the notice showed for: it stays when the composer is emptied.
    shown: RefCell<Option<Key>>,
    /// Dismissed until Perihelion closes.
    dismissed: HashSet<Key>,
    restoring: Option<Key>,
}

/// Only a chat that works in the project's own checkout can have moved.
fn mismatch(open: &OpenThread) -> Option<Key> {
    if open.thread.worktree_path.is_some() || open.items.is_empty() {
        return None;
    }
    let last = open.thread.branch.as_ref()?;
    let now = &open.branches.iter().find(|branch| branch.is_current)?.name;
    (last != now).then(|| (open.thread.id.clone(), last.clone(), now.clone()))
}

impl Workspace {
    pub(super) fn render_branch_notice(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let key = mismatch(open)?;
        if self.branch_notice.dismissed.contains(&key)
            || (self.composer.read(cx).value().trim().is_empty()
                && self.branch_notice.shown.borrow().as_ref() != Some(&key))
        {
            return None;
        }
        self.branch_notice.shown.replace(Some(key.clone()));
        let busy = self.git_busy.read(cx).contains(&open.workdir);
        let restoring = busy && self.branch_notice.restoring.as_ref() == Some(&key);
        let (_, last, now) = &key;
        let tooltip = format!("This thread last ran on {last}. Sending will continue on {now}.");
        let palette = theme::palette(cx);
        let (restored, dismissed, branch) = (key.clone(), key.clone(), last.clone());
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
                .child(Icon::new(IconName::GitBranch).xsmall())
                .child(
                    h_flex()
                        .id("branch-changed")
                        .flex_1()
                        .min_w_0()
                        .gap_1p5()
                        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                        .child(
                            div()
                                .flex_none()
                                .text_color(palette.text_secondary)
                                .child("Branch changed from"),
                        )
                        .child(
                            div()
                                .truncate()
                                .font_family(cx.theme().mono_font_family.clone())
                                .font_medium()
                                .child(last.clone()),
                        ),
                )
                .child(
                    Button::new("branch-restore")
                        .ghost()
                        .xsmall()
                        .label(if restoring {
                            "Restoring..."
                        } else {
                            "Restore branch"
                        })
                        .disabled(busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.branch_notice.restoring = Some(restored.clone());
                            this.checkout(branch.clone(), cx);
                        })),
                )
                .child(
                    Button::new("branch-dismiss")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .tooltip("Dismiss branch change notice")
                        .accessibility_label("Dismiss branch change notice")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.branch_notice.dismissed.insert(dismissed.clone());
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use crate::workspace::shortcuts::tests::window_with_chats;
    use crate::workspace::{Item, ItemId, ItemKind};
    use gpui_kit::{AppContext as _, TestAppContext, test::TestWindowExt as _};
    use perihelion_git::BranchInfo;

    #[gpui_kit::test]
    fn the_notice_comes_with_text_stays_and_can_be_dismissed(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let mut on = |act: &dyn Fn(&mut gpui_kit::Window, &mut gpui_kit::App)| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
                window.render_frame(app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        let shows = |window: &mut gpui_kit::Window| window.try_find("branch-restore").is_some();
        on(&|window, app| owner.update(app, |view, cx| view.open_thread(&ids[0], window, cx)));
        on(&|_, app| {
            owner.update(app, |view, cx| {
                let open = view.open.as_mut().unwrap();
                open.thread.branch = Some("feature".into());
                open.branches = vec![BranchInfo {
                    name: "main".into(),
                    is_current: true,
                    is_remote: false,
                    upstream: None,
                    ahead: 0,
                    behind: 0,
                }];
                open.items.push(Item {
                    id: ItemId::generate(),
                    thread_id: open.thread.id.clone(),
                    run_id: None,
                    run_ordinal: 1,
                    session_id: None,
                    kind: ItemKind::UserMessage,
                    text: "hello".into(),
                    detail: None,
                    status: perihelion_core::ItemStatus::Completed,
                    run_status: None,
                    created_at: 1,
                });
                // The card names what is checked out, not what the chat last ran on.
                assert_eq!(open.branch(), Some("main"));
                cx.notify();
            })
        });
        on(&|window, _| assert!(!shows(window), "nothing typed"));
        let typed = |text: &'static str, window: &mut gpui_kit::Window, app: &mut gpui_kit::App| {
            owner.update(app, |view, cx| {
                view.composer
                    .update(cx, |input, cx| input.set_value(text, window, cx));
                cx.notify();
            })
        };
        on(&|window, app| typed("go", window, app));
        on(&|window, _| assert!(shows(window)));
        on(&|window, app| typed("", window, app));
        on(&|window, app| {
            assert!(shows(window), "it stays once shown");
            window.click("branch-dismiss", app);
        });
        on(&|window, app| typed("go", window, app));
        on(&|window, _| assert!(!shows(window)));
    }
}
