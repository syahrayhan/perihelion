//! What a side chat's or subagent's tab is doing, shown as a dot on the tab and
//! said in its name, as in T3 Code; and the state of a pull request's tab.

use super::right_panel::Surface;
use super::*;
use perihelion_engine::SubagentStatus;
use perihelion_git::PrState;

/// Why a tab has a dot, the most pressing first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum TabActivity {
    NeedsApproval,
    NeedsInput,
    Running,
}

impl TabActivity {
    pub(super) fn words(self) -> &'static str {
        match self {
            Self::NeedsApproval => "needs approval",
            Self::NeedsInput => "needs input",
            Self::Running => "running",
        }
    }

    /// The dot's colour: what waits for the user stands out.
    pub(super) fn color(self, cx: &App) -> gpui_kit::Hsla {
        match self {
            Self::Running => cx.theme().muted_foreground,
            _ => cx.theme().info,
        }
    }
}

/// The state in a pull request tab's accessible name.
pub(super) fn state_words(state: PrState) -> &'static str {
    match state {
        PrState::Open => "open",
        PrState::Draft => "draft",
        PrState::Merged => "merged",
        PrState::Closed => "closed",
    }
}

impl Workspace {
    /// The number and state of the pull request tab's pull request, once known:
    /// the one on show, else the branch's own.
    pub(super) fn tab_pull_request(&self, cx: &App) -> Option<(u64, PrState)> {
        let shown = self.pr_view.as_ref();
        if let Some(shown) = shown.and_then(|(view, _)| view.read(cx).shown_state()) {
            return Some(shown);
        }
        let pr = self.open.as_ref()?.current_pr.as_ref()?;
        let state = match pr.state.as_str() {
            "MERGED" => PrState::Merged,
            "CLOSED" => PrState::Closed,
            _ if pr.is_draft => PrState::Draft,
            _ => PrState::Open,
        };
        Some((pr.number, state))
    }

    pub(super) fn tab_activity(&self, tab: Surface) -> Option<TabActivity> {
        match tab {
            Surface::Thread(slot) => self.thread_activity(self.tab_thread(slot)?),
            Surface::Subagents => self
                .listed_subagents()
                .filter_map(|id| self.thread_activity(id))
                .min(),
            _ => None,
        }
    }

    pub(super) fn thread_activity(&self, id: &ThreadId) -> Option<TabActivity> {
        // Listed nowhere else: its turn says how it stands.
        if self.side_chat(id).is_some() {
            return if self.question_card_of(id).is_some() {
                Some(TabActivity::NeedsInput)
            } else if self.split_state(id).1 {
                Some(TabActivity::NeedsApproval)
            } else {
                // Also between turns, while what its turn started still runs.
                (self.thread_busy(id)
                    || self.native_subagents.contains_key(id)
                    || self.awaits_background(id))
                .then_some(TabActivity::Running)
            };
        }
        // A native subagent's chat keeps its own record of how it stands.
        if let Some(status) = self.subagent_list.natives.get(id) {
            return match status {
                SubagentStatus::Running => Some(TabActivity::Running),
                SubagentStatus::Waiting => {
                    let parent = &self.open.as_ref()?.thread.id;
                    Some(self.waiting_for(parent))
                }
                _ => None,
            };
        }
        let status = self
            .projects
            .iter()
            .flat_map(|entry| &entry.threads)
            .find(|thread| thread.id == *id)
            .map(|thread| thread.status)
            .or_else(|| Some(self.tab_panes.get(id)?.thread.status))?;
        match status {
            ThreadStatus::NeedsApproval => Some(self.waiting_for(id)),
            ThreadStatus::Running => Some(TabActivity::Running),
            _ => None,
        }
    }

    /// Whether what `chat` waits for is an answer or an approval.
    fn waiting_for(&self, chat: &ThreadId) -> TabActivity {
        match self.question_card_of(chat) {
            Some(_) => TabActivity::NeedsInput,
            None => TabActivity::NeedsApproval,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn a_pull_request_tab_knows_the_state_of_the_branchs_own(cx: &mut TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, _, app| {
            owner.update(app, |view, cx| {
                assert_eq!(view.tab_pull_request(cx), None);
                let pr = |state: &str, is_draft| perihelion_git::PullRequestInfo {
                    host: perihelion_git::PrHost::GitHub,
                    number: 7,
                    url: "https://example.invalid/pr/7".into(),
                    title: "Done".into(),
                    state: state.into(),
                    is_draft,
                    head_branch: "work".into(),
                    base_branch: "main".into(),
                    head_sha: "0123".into(),
                    ended_at: String::new(),
                };
                for (state, draft, looks) in [
                    ("OPEN", false, PrState::Open),
                    ("OPEN", true, PrState::Draft),
                    ("MERGED", false, PrState::Merged),
                    ("CLOSED", true, PrState::Closed),
                ] {
                    view.open.as_mut().unwrap().current_pr = Some(pr(state, draft));
                    assert_eq!(view.tab_pull_request(cx), Some((7, looks)));
                }
            });
        })
        .unwrap();
    }

    #[test]
    fn a_pull_request_tab_says_its_state() {
        assert_eq!(state_words(PrState::Merged), "merged");
        assert_eq!(state_words(PrState::Draft), "draft");
    }

    #[gpui_kit::test]
    fn a_side_chat_runs_while_its_background_work_does(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_thread(&ids[0], window, cx);
                // Side chats start after the first message.
                let choice = view.agents.iter().find(|agent| agent.offline).unwrap();
                view.engine
                    .begin_turn(&ids[0], choice, "first", false)
                    .unwrap();
                let side = view.engine.create_side_chat(&ids[0], "Aside").unwrap().id;
                view.reload_projects();
                assert!(view.side_chat(&side).is_some());
                assert_eq!(view.thread_activity(&side), None);
                view.native_subagents.insert(side.clone(), 1);
                assert_eq!(view.thread_activity(&side), Some(TabActivity::Running));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_tab_says_that_its_chat_runs_or_waits(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        cx.update_window(window, |_, window, app| {
            let tab = owner.update(app, |view, cx| {
                view.open_thread(&ids[0], window, cx);
                view.open_helper(&ids[1], false, window, cx);
                view.surface().unwrap()
            });
            assert_eq!(owner.read(app).tab_activity(tab), None);
            let mut set = |status, app: &mut App| {
                owner.update(app, |view, cx| {
                    let threads = view.projects.iter_mut().flat_map(|e| &mut e.threads);
                    for thread in threads.filter(|thread| thread.id == ids[1]) {
                        thread.status = status;
                    }
                    cx.notify();
                });
                window.render_frame(app);
                owner.read(app).tab_activity(tab)
            };
            assert_eq!(set(ThreadStatus::Running, app), Some(TabActivity::Running));
            assert_eq!(
                set(ThreadStatus::NeedsApproval, app),
                Some(TabActivity::NeedsApproval)
            );
            assert_eq!(set(ThreadStatus::Idle, app), None);

            // The "Subagents" tab says the most pressing of its rows.
            owner.update(app, |view, cx| {
                let threads = view.projects.iter_mut().flat_map(|e| &mut e.threads);
                for thread in threads.filter(|thread| thread.id == ids[1]) {
                    thread.parent_thread_id = Some(ids[0].clone());
                    thread.status = ThreadStatus::Running;
                }
                view.refresh_subagent_list();
                cx.notify();
                assert_eq!(
                    view.tab_activity(Surface::Subagents),
                    Some(TabActivity::Running)
                );
                view.subagent_list
                    .natives
                    .insert(ids[1].clone(), SubagentStatus::Completed);
                assert_eq!(view.tab_activity(Surface::Subagents), None);
                view.subagent_list.natives.clear();
            });
        })
        .unwrap();
    }
}
