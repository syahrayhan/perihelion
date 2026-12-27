//! The pull request and issue marks of a chat's row, as T3 Code's
//! `ThreadPullRequestBadgeControl` and `ThreadLinkedIssueBadgeControl`.

use gpui_kit::Hsla;
use perihelion_engine::{LinkedItem, PullSeen};

use super::*;

/// One mark: an icon and a number or key, and what it says under the pointer.
#[derive(Clone)]
pub(crate) struct Badge {
    pub(crate) icon: IconName,
    pub(crate) color: Hsla,
    pub(crate) text: SharedString,
    pub(crate) label: SharedString,
}

/// What a pull request is at, the most alive first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum State {
    Open,
    Draft,
    Merged,
    Closed,
    /// Linked, and not read yet.
    Unread,
}

fn state(seen: &PullSeen) -> State {
    match seen.state.as_str() {
        "OPEN" if seen.draft => State::Draft,
        "OPEN" => State::Open,
        "MERGED" => State::Merged,
        "CLOSED" => State::Closed,
        _ => State::Unread,
    }
}

fn said(item: &LinkedItem, seen: &PullSeen) -> String {
    let term = if item.url.contains("/merge_requests/") {
        "MR"
    } else {
        "PR"
    };
    let lead = match state(seen) {
        State::Open => format!("{term} #{} - Open", item.number),
        State::Draft => format!("{term} #{} - Draft", item.number),
        State::Merged => format!("{term} #{} - Merged", item.number),
        State::Closed => format!("{term} #{} - Closed", item.number),
        State::Unread => format!("{term} #{}, status pending", item.number),
    };
    if item.title.is_empty() {
        lead
    } else {
        format!("{lead}: {}", item.title)
    }
}

/// The mark of a chat's pull requests: the number of the only one, or how many.
pub(crate) fn pull_badge(pulls: &[(LinkedItem, PullSeen)], cx: &App) -> Option<Badge> {
    // The newest link of the most alive state speaks for all of them.
    let (item, seen) = pulls.iter().rev().min_by_key(|(_, seen)| state(seen))?;
    let palette = theme::palette(cx);
    let color = match state(seen) {
        State::Open => palette.added,
        State::Merged => cx.theme().magenta,
        State::Closed => cx.theme().danger,
        State::Draft | State::Unread => palette.sidebar_secondary,
    };
    let others = pulls.len() - 1;
    let (text, label) = if others == 0 {
        (item.number.to_string(), said(item, seen))
    } else {
        let label = format!("{}, and {others} more linked", said(item, seen));
        (format!("+{}", pulls.len()), label)
    };
    Some(Badge {
        icon: match state(seen) {
            State::Merged => IconName::GitMerge,
            _ => IconName::GitPullRequest,
        },
        color,
        text: text.into(),
        label: label.into(),
    })
}

/// The mark of a chat's issues: the key of the only one, or how many.
pub(crate) fn issue_badge(issues: &[LinkedItem], cx: &App) -> Option<Badge> {
    let first = issues.first()?;
    let reference = super::linked::reference(first);
    let (text, label) = if issues.len() == 1 {
        let label = match first.title.as_str() {
            "" => format!("Issue {reference}"),
            title => format!("Issue {reference}: {title}"),
        };
        (reference.trim_start_matches('#').to_owned(), label)
    } else {
        let count = issues.len();
        (format!("+{count}"), format!("{count} linked issues"))
    };
    Some(Badge {
        icon: IconName::CircleDot,
        color: theme::palette(cx).sidebar_secondary,
        text: text.into(),
        label: label.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pull(number: u64, state: &str, draft: bool) -> (LinkedItem, PullSeen) {
        let item = LinkedItem {
            url: format!("https://github.com/a/b/pull/{number}"),
            number,
            issue: false,
            title: String::new(),
            plain: false,
        };
        let seen = PullSeen {
            state: state.into(),
            draft,
            ..PullSeen::default()
        };
        (item, seen)
    }

    #[test]
    fn a_pull_request_says_what_it_is_at() {
        let said = |item: (LinkedItem, PullSeen)| said(&item.0, &item.1);
        assert_eq!(said(pull(4, "OPEN", false)), "PR #4 - Open");
        assert_eq!(said(pull(4, "OPEN", true)), "PR #4 - Draft");
        assert_eq!(said(pull(4, "", false)), "PR #4, status pending");
        assert!(state(&pull(1, "OPEN", false).1) < state(&pull(2, "MERGED", false).1));
    }
}
