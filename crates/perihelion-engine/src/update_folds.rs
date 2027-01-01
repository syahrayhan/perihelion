//! Labs "Fold background updates", after T3 Code: a short reply to news that a
//! subagent or a watched pull request brought folds away once the reply to later
//! news replaced it.

use std::collections::HashSet;

use perihelion_core::{Item, ItemId, ItemKind, ItemStatus};

use crate::turn::{is_update, joined_turn};

/// T3's size of a reply too long to pass for a status update.
const BRIEF_CHARS: usize = 400;

/// The replies of `items` that a newer update replaced. `working` says the last
/// turn still runs. The first reply after the user's words is their answer and
/// is never one of these.
pub fn replaced_updates(items: &[Item], working: bool) -> HashSet<ItemId> {
    let prompts: Vec<usize> = (0..items.len())
        .filter(|&i| items[i].kind == ItemKind::UserMessage)
        .collect();
    let mut replaced = HashSet::new();
    let mut answered = false;
    // The update reply that the next replying update replaces.
    let mut earlier: Option<ItemId> = None;
    for (nth, &prompt) in prompts.iter().enumerate() {
        let asked = &items[prompt];
        // Only news that follows an answer is an update on it.
        let in_update = is_update(asked) && answered;
        if !is_update(asked) {
            // Words steered into a turn are answered by what follows them.
            (answered, earlier) = (joined_turn(asked), None);
        }
        let next = prompts.get(nth + 1).copied();
        let turn = &items[prompt + 1..next.unwrap_or(items.len())];
        // A turn still going replaces nothing yet.
        if next.is_none() && working
            || turn
                .iter()
                .any(|item| item.status == ItemStatus::InProgress)
        {
            continue;
        }
        let said = |item: &Item| {
            item.kind == ItemKind::AssistantMessage && crate::html_render_of(item).is_none()
        };
        let Some(at) = (turn.iter()).rposition(|item| said(item) && !item.text.trim().is_empty())
        else {
            continue;
        };
        answered = true;
        replaced.extend(earlier.take());
        let text = turn[at].text.trim();
        // A picture is more than a status line.
        let brief = text.chars().count() < BRIEF_CHARS
            && !text.contains("![")
            && !turn[at + 1..]
                .iter()
                .any(|item| item.kind == ItemKind::AssistantMessage);
        if in_update && brief {
            earlier = Some(turn[at].id.clone());
        }
    }
    replaced
}

#[cfg(test)]
mod tests {
    use perihelion_core::ThreadId;
    use serde_json::json;

    use super::*;

    fn item(kind: ItemKind, text: &str) -> Item {
        Item {
            id: ItemId::generate(),
            thread_id: ThreadId::generate(),
            run_id: None,
            run_ordinal: 1,
            session_id: None,
            kind,
            text: text.to_owned(),
            detail: None,
            status: ItemStatus::Completed,
            run_status: None,
            created_at: 0,
        }
    }

    /// A chat as `(who, reply)` turns: "you", "news" or "steer".
    fn chat(turns: &[(&str, &str)]) -> Vec<Item> {
        turns
            .iter()
            .flat_map(|(who, reply)| {
                let mut asked = item(ItemKind::UserMessage, who);
                asked.detail = match *who {
                    "news" => Some(json!({"update": true})),
                    "steer" => Some(json!({"joined": true})),
                    _ => None,
                };
                let reply = (!reply.is_empty()).then(|| item(ItemKind::AssistantMessage, reply));
                std::iter::once(asked).chain(reply)
            })
            .collect()
    }

    fn folded(turns: &[(&str, &str)], working: bool) -> Vec<String> {
        let items = chat(turns);
        let replaced = replaced_updates(&items, working);
        let kept = items.iter().filter(|item| replaced.contains(&item.id));
        kept.map(|item| item.text.clone()).collect()
    }

    #[test]
    fn a_newer_update_replaces_a_brief_one_and_never_the_answer() {
        let chat = [
            ("you", "answer"),
            ("news", "one"),
            ("news", "two"),
            ("news", "three"),
        ];
        assert_eq!(folded(&chat, false), ["one", "two"]);
        // The running turn has replaced nothing yet.
        assert_eq!(folded(&chat, true), ["one"]);
        // The first reply after the user's words is the answer, whoever brought it.
        assert_eq!(
            folded(&[("you", ""), ("news", "answer"), ("news", "later")], false),
            [""; 0]
        );
        // A turn that said nothing leaves the update before it in sight.
        assert_eq!(
            folded(&[("you", "a"), ("news", "one"), ("news", "")], false),
            [""; 0]
        );
    }

    #[test]
    fn the_user_s_words_and_long_updates_stay() {
        let long = "x".repeat(BRIEF_CHARS);
        let after = [("you", "a"), ("news", long.as_str()), ("news", "two")];
        assert_eq!(folded(&after, false), [""; 0]);
        let picture = [("you", "a"), ("news", "![shot](a.png)"), ("news", "two")];
        assert_eq!(folded(&picture, false), [""; 0]);
        // What was read before the user spoke again stays.
        let spoke = [("you", "a"), ("news", "one"), ("you", "b"), ("news", "two")];
        assert_eq!(folded(&spoke, false), [""; 0]);
        let steered = [
            ("you", "a"),
            ("news", "one"),
            ("steer", "ok"),
            ("news", "two"),
        ];
        assert_eq!(folded(&steered, false), [""; 0]);
    }
}
