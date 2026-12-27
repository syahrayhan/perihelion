//! A push that would run the repository's hooks, below Full access: the pull request tool
//! asks the user each time, naming the branch and the hooks, as T3 Code does. There is no
//! "always allow", and nobody but the user answers.

use std::path::Path;

use perihelion_git::{Error, PushHooks};
use serde_json::Value;

/// What the MCP server asks the app over the bridge. No agent sees a tool of this name.
pub const PUSH_APPROVAL_TOOL: &str = "approve_push";
/// The app's answer that lets the hooks run.
pub(crate) const APPROVED: &str = "approved";
/// Told to the agent when the pull request went up without the hooks.
pub(crate) const SKIPPED: &str =
    "The repository's push hooks were not run, because nobody could be asked to approve them.";
const DECLINED: &str = "The person declined to run this repository's push hooks. Nothing was \
     pushed and no PR was opened.";
const UNCONFIRMED: &str = "Perihelion has no approval from the person for this repository's push \
     hooks. Nothing was pushed and no PR was opened. Call again to ask.";
const KEPT_CHANGING: &str = "This repository's push hooks kept changing while approval was asked. \
     Nothing was pushed.";
/// Each question is followed by one look at the hooks, so the last approval is tried too.
const MAX_QUESTIONS: usize = 3;
/// Characters of a branch or a command the card shows.
const SHOWN: usize = 2_000;
/// Hooks of one kind it shows.
const MOST: usize = 20;

/// Asks the user whether a push of the branch may run the hooks: `Err` when no answer came.
pub(crate) type AskPush<'a> = Option<&'a dyn Fn(&str, &PushHooks) -> Result<bool, String>>;

/// Whether the push of `branch` from `dir` runs the repository's hooks. `false` starts none:
/// there are none, or nobody can be asked (`skipped`).
pub(crate) fn approve(
    dir: &Path,
    branch: &str,
    ask: AskPush<'_>,
    skipped: &mut bool,
) -> perihelion_git::Result<bool> {
    let refused = |why: &str| Error::InvalidInput(why.to_owned());
    let mut approved = None;
    for question in 0..=MAX_QUESTIONS {
        // None now, so none later either: a hook that turns up must not run unasked.
        let Some(hooks) = perihelion_git::push_hooks(dir)? else {
            return Ok(false);
        };
        if approved.as_ref() == Some(&hooks) {
            return Ok(true);
        }
        if question == MAX_QUESTIONS {
            break;
        }
        let Some(ask) = ask else {
            *skipped = true;
            return Ok(false);
        };
        if !ask(branch, &hooks).map_err(|why| refused(&format!("{UNCONFIRMED} ({why})")))? {
            return Err(refused(DECLINED));
        }
        approved = Some(hooks);
    }
    Err(refused(KEPT_CHANGING))
}

/// What the card shows of a question that came over the bridge.
#[derive(Debug, PartialEq, Eq)]
pub struct PushAsk {
    pub branch: String,
    /// Rows of the card: what each is and its text.
    pub hooks: Vec<(String, String)>,
}

impl PushAsk {
    /// Whoever holds the session's token can send this, so it is shown as text from outside.
    pub fn parse(args: &Value) -> Result<Self, String> {
        let shown = |value: &Value| {
            value
                .as_str()
                .map(|text| crate::untrusted::label(text, SHOWN))
                .filter(|text| !text.is_empty())
        };
        let all = |key: &str| args[key].as_array().into_iter().flatten();
        // What the card could not show whole is not asked about.
        let long = |value: &Value| {
            value
                .as_str()
                .is_some_and(|text| text.chars().count() > SHOWN)
        };
        if all("files").count() > MOST
            || all("commands").count() > MOST
            || all("files").any(long)
            || all("commands").any(|hook| long(&hook[0]) || long(&hook[1]))
        {
            return Err(
                "the push would run more hooks, or a longer command, than can be shown, so \
                 asking again will not help: the person has to push it themselves"
                    .into(),
            );
        }
        let branch = shown(&args["branch"]).ok_or("branch is required")?;
        // Git runs a hook whose name is empty or unseen too, so each keeps its row.
        let row = |value: &Value| shown(value).unwrap_or_else(|| "(blank)".to_owned());
        let mut hooks: Vec<(String, String)> = all("files")
            .map(|file| ("Hook file".to_owned(), row(file)))
            .collect();
        hooks.extend(all("commands").map(|hook| {
            let name = format!("Configured hook {}", row(&hook[0]));
            (name, row(&hook[1]))
        }));
        if hooks.is_empty() {
            return Err("No hook is named.".into());
        }
        Ok(Self { branch, hooks })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_push_the_card_can_not_show_whole_is_not_asked_about() {
        let long = "x".repeat(SHOWN + 1);
        for args in [
            json!({"branch": "b", "commands": [["a", long]]}),
            json!({"branch": "b", "files": vec!["f"; MOST + 1]}),
        ] {
            assert!(PushAsk::parse(&args).unwrap_err().contains("more hooks"));
        }
        let odd = json!([
            ["a", "make"],
            ["", "one"],
            [" ", "two"],
            ["\u{2060}", "\u{2060}"]
        ]);
        let shown = PushAsk::parse(&json!({"branch": "b", "commands": odd})).unwrap();
        let rows = [
            ("a", "make"),
            ("(blank)", "one"),
            ("(blank)", "two"),
            ("(blank)", "(blank)"),
        ]
        .map(|(name, command)| (format!("Configured hook {name}"), command.to_owned()));
        assert_eq!(shown.hooks, rows);
    }
}
