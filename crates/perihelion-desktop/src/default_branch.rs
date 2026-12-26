//! The question before a step lands on the default branch, as T3 Code asks it:
//! go on there, or check out a feature branch and do the same on it.

use std::path::Path;
use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, WindowExt as _, button::ButtonVariants as _, h_flex,
};
use gpui_kit::{App, IntoElement as _, ParentElement as _, Styled as _, Window, div};

use crate::dialogs;
use crate::motion::Button;

/// What the step does, which words the question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Step {
    pub commits: bool,
    pub pushes: bool,
    pub pr: bool,
}

/// What to ask before a step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ask {
    pub branch: String,
    step: Step,
    /// False on a protected branch, which takes no commit.
    can_continue: bool,
    has_changes: bool,
}

/// What `step` on `branch` of the repository at `dir` has to ask first, `None`
/// when it just runs. Blocking: it runs git.
pub(crate) fn question(dir: &Path, step: Step, has_changes: bool) -> Option<Ask> {
    let branch = perihelion_git::head_branch(dir).ok().flatten()?;
    let protected = perihelion_git::is_protected_branch(&branch);
    let default = protected || perihelion_git::is_default_branch(dir, &branch);
    ask_for(branch, step, protected, default, has_changes)
}

fn ask_for(
    branch: String,
    step: Step,
    protected: bool,
    default: bool,
    has_changes: bool,
) -> Option<Ask> {
    // As T3 Code, a commit alone asks only where this app refuses one.
    let asks = (protected && step.commits) || (default && step.pushes);
    asks.then_some(Ask {
        branch,
        step,
        can_continue: !(protected && step.commits),
        has_changes,
    })
}

impl Ask {
    fn title(&self) -> &'static str {
        let Step {
            commits,
            pushes,
            pr,
        } = self.step;
        match (commits, pushes, pr) {
            (true, true, false) => "Commit & push to default ref?",
            (false, true, false) => "Push to default ref?",
            (true, _, true) => "Commit, push & create PR from default ref?",
            (false, _, true) => "Push & create PR from default ref?",
            _ => "Run action on default branch?",
        }
    }

    fn description(&self) -> String {
        let branch = &self.branch;
        let does = match (self.step.commits, self.step.pushes, self.step.pr) {
            (true, true, false) => "commit and push changes",
            (false, true, false) => "push local commits",
            (true, _, true) => "commit, push, and create a pull request",
            (false, _, true) => "push local commits and create a pull request",
            _ => "commit changes",
        };
        if self.can_continue {
            format!(
                "This action will {does} on \"{branch}\". You can continue on this ref or create \
                 a feature ref and run the same action there."
            )
        } else {
            format!(
                "This action would {does} on \"{branch}\", which is protected. Create a feature \
                 ref and run the same action there."
            )
        }
    }

    /// The button that goes on where the branch is.
    fn continue_label(&self) -> Option<String> {
        let branch = &self.branch;
        self.can_continue.then(
            || match (self.step.commits, self.step.pushes, self.step.pr) {
                (true, true, false) => format!("Commit & push to {branch}"),
                (false, true, false) => format!("Push to {branch}"),
                (true, _, true) => "Commit, push & create PR".to_owned(),
                (false, _, true) => "Push & create PR".to_owned(),
                _ => "Continue".to_owned(),
            },
        )
    }

    /// Why no feature branch can be made: its name comes from the commit.
    fn unavailable(&self) -> Option<String> {
        let branch = &self.branch;
        if !self.has_changes {
            Some(format!(
                "There are no changes to commit, so a feature branch can't be named. Create a \
                 branch yourself or continue on {branch}."
            ))
        } else if !self.step.commits {
            Some(format!(
                "This action doesn't commit your changes, so a feature branch can't be named. \
                 Create a branch yourself or continue on {branch}."
            ))
        } else {
            None
        }
    }
}

/// Asks, then calls `run` with whether a feature branch was picked.
pub(crate) fn ask(
    window: &mut Window,
    cx: &mut App,
    ask: Ask,
    run: impl Fn(bool, &mut Window, &mut App) + 'static,
) {
    let run = Rc::new(run);
    dialogs::alert(window, cx, move |alert, _, cx| {
        let unavailable = ask.unavailable();
        let button = |id: &'static str, label: String, feature: Option<bool>| {
            let run = run.clone();
            Button::new(id)
                .label(label.clone())
                .accessibility_label(label)
                .on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    if let Some(feature) = feature {
                        run(feature, window, cx);
                    }
                })
        };
        let footer = h_flex()
            .flex_wrap()
            .justify_end()
            .gap_2()
            .child(button("default-branch-abort", "Abort".into(), None).outline())
            .children(
                ask.continue_label()
                    .map(|label| button("default-branch-continue", label, Some(false)).outline()),
            )
            .child(
                button(
                    "default-branch-feature",
                    "Check out feature branch & continue".into(),
                    Some(true),
                )
                .primary()
                .disabled(unavailable.is_some()),
            );
        let alert = alert
            .title(ask.title())
            .description(ask.description())
            .footer(footer.into_any_element());
        match unavailable {
            Some(reason) => {
                alert.detail(div().text_color(cx.theme().muted_foreground).child(reason))
            }
            None => alert,
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMIT: Step = Step {
        commits: true,
        pushes: false,
        pr: false,
    };
    const PUSH: Step = Step {
        commits: false,
        pushes: true,
        pr: false,
    };

    fn asked(step: Step, protected: bool, default: bool, changes: bool) -> Option<Ask> {
        ask_for("main".into(), step, protected, default, changes)
    }

    #[test]
    fn a_protected_branch_takes_no_commit_and_a_push_asks_on_the_default() {
        let commit = asked(COMMIT, true, true, true).unwrap();
        assert_eq!(commit.continue_label(), None);
        assert_eq!(commit.unavailable(), None);
        assert_eq!(asked(COMMIT, false, true, true), None);
        assert_eq!(asked(COMMIT, false, false, true), None);
        let push = asked(PUSH, true, true, true).unwrap();
        assert_eq!(push.title(), "Push to default ref?");
        assert_eq!(push.continue_label().as_deref(), Some("Push to main"));
        assert!(push.unavailable().unwrap().contains("doesn't commit"));
        let clean = asked(PUSH, false, true, false).unwrap();
        assert!(clean.unavailable().unwrap().contains("no changes"));
        assert_eq!(asked(PUSH, false, false, true), None);
    }
}
