//! The tools that link pull requests and issues to the calling chat and watch them, with T3
//! Code's names. Linking only notes an address in the chat; watching reads the pull request
//! with the user's sign-in, so it stays within the chat's own repositories.

use std::path::Path;

use perihelion_core::ThreadId;
use perihelion_git::{CheckStatus, ItemRef, PrState};
use serde_json::{Value, json};

use super::{Args, answer, origin, repository, shown};
use crate::engine::Engine;
use crate::linked::{LinkedItem, PullLink};
use crate::watch::WatchUntil;

pub(super) const PULL_READS: [&str; 1] = ["list_thread_pull_requests"];
pub(super) const PULL_WRITES: [&str; 6] = [
    "watch_pull_request",
    "unwatch_pull_request",
    "link_pull_request",
    "link_pull_requests",
    "unlink_pull_request",
    "unlink_pull_requests",
];
/// The ones a chat with only a Linear or Jira tracker gets too.
pub(super) const ISSUE_TOOLS: [&str; 3] = ["link_issue", "unlink_issue", "list_thread_issues"];

/// URLs one `link_pull_requests` call may name.
const LINK_BATCH: usize = 50;

pub(super) fn is_tool(name: &str) -> bool {
    PULL_READS.contains(&name) || PULL_WRITES.contains(&name) || ISSUE_TOOLS.contains(&name)
}

pub(super) fn tools() -> Vec<Value> {
    let text = json!({"type": "string"});
    let number = json!({"type": "integer", "minimum": 1});
    let states =
        json!({"type": "array", "items": {"type": "string", "enum": ["open", "closed", "merged"]}});
    let pr = json!({"url": text, "repository": {"type": "string", "description": "owner/name. Default: this chat's repository."}, "number": number});
    let issue = json!({"url": text, "key": {"type": "string", "description": "The issue's key, such as 12 or ENG-12."}});
    let tool = |name: &str, description: &str, properties: &Value, required: &[&str]| {
        json!({
            "name": name,
            "description": description,
            "inputSchema": {"type": "object", "properties": properties, "required": required},
            "annotations": {
                "readOnlyHint": name.starts_with("list_"),
                "destructiveHint": name.starts_with("unlink_"),
            }
        })
    };
    let mut watched = pr.clone();
    watched["until"] = json!({"type": "string", "enum": ["checks", "merged"], "description":
        "How long this thread stays working. Omit to keep the current value; a new watch starts \
         at \"checks\". \"checks\": until checks finish, for a PR you hand to the user. \"merged\": \
         until it merges, closes or is unwatched, when you act on it yourself, such as merging \
         after approval."});
    vec![
        tool(
            "watch_pull_request",
            "Watch an open pull request for this chat, linking it if needed. Perihelion wakes you \
             on failed checks, passed required checks, new comments or reviews, conflicts, a \
             removal from the merge queue, and once on merge or close. Handle old comments first; \
             only new ones wake you. After this call, end your turn. The watch stays on: do not \
             call this again on a wake. A wake is not a merge decision. Check readiness yourself. \
             Without url or number: the pull request of this chat's branch.",
            &watched,
            &[],
        ),
        tool(
            "unwatch_pull_request",
            "Stop watching a pull request. It stays linked.",
            &pr,
            &[],
        ),
        tool(
            "link_pull_request",
            "Link a pull request to this chat. Needs url or number. For several, use \
             link_pull_requests.",
            &pr,
            &[],
        ),
        tool(
            "link_pull_requests",
            "Link several pull requests to this chat. URLs that are not pull requests come back \
             in invalidUrls.",
            &json!({"urls": {"type": "array", "items": text, "minItems": 1, "maxItems": LINK_BATCH}}),
            &["urls"],
        ),
        tool(
            "unlink_pull_request",
            "Remove a pull request link from this chat. Needs url or number.",
            &pr,
            &[],
        ),
        tool(
            "unlink_pull_requests",
            "Unlink this chat's pull requests whose last known state is in states. Ones with no \
             known state stay linked.",
            &json!({ "states": states }),
            &["states"],
        ),
        tool(
            "list_thread_pull_requests",
            "List this chat's pull requests, with their last known state. Not an end-of-work check.",
            &json!({ "states": states }),
            &[],
        ),
        tool(
            "link_issue",
            "Link an issue to this chat so Perihelion shows it beside the chat. Link every issue \
             you work on or file. Pass its url, or its key.",
            &issue,
            &[],
        ),
        tool(
            "unlink_issue",
            "Remove an issue link from this chat. The issue itself is not changed.",
            &issue,
            &[],
        ),
        tool(
            "list_thread_issues",
            "List the issues linked to this chat.",
            &json!({}),
            &[],
        ),
    ]
}

/// The pull request or issue `url`, or `repository` and `number` or `key`, names; `None`
/// when none is given.
fn named(
    engine: &Engine,
    cwd: &Path,
    caller: Option<&ThreadId>,
    args: &Args<'_>,
    issue: bool,
) -> Result<Option<ItemRef>, String> {
    let what = if issue { "an issue" } else { "a pull request" };
    let other = || format!("url is not {what}'s web address");
    if let Some(url) = args.text("url") {
        let item = ItemRef::parse(&url).filter(|item| item.issue == issue);
        return item.map(Some).ok_or_else(other);
    }
    let number = match args.text("key") {
        Some(key) => Some(
            key.trim_start_matches('#')
                .parse()
                .map_err(|_| "key must be the issue's number".to_owned())?,
        ),
        None => args.0.get("number").and_then(Value::as_u64),
    };
    let Some(number) = number else {
        return Ok(None);
    };
    let (_, mut repo) = origin(engine, cwd, caller)?;
    if let Some(path) = args.text("repository") {
        repo.path = path;
    }
    let url = ItemRef::url(&repo, number, issue);
    // What is not a repository's name would not read back.
    let item = ItemRef::parse(&url)
        .filter(|item| repo.holds(item) && !repo.path.contains(char::is_whitespace))
        .ok_or("repository is not owner/name")?;
    Ok(Some(ItemRef { issue, ..item }))
}

/// Every linked pull request, those of other hosts too.
fn linked_pulls(engine: &Engine, chat: &ThreadId) -> Result<Vec<(LinkedItem, PullLink)>, String> {
    let mut links = engine.linked_with_links(chat).map_err(shown)?;
    links.retain(|(item, _)| !item.issue);
    Ok(links)
}

pub(super) fn call(
    engine: &Engine,
    cwd: &Path,
    caller: Option<&ThreadId>,
    name: &str,
    args: &Args<'_>,
) -> Result<String, String> {
    let caller = caller.ok_or("Only the agent of a Perihelion chat can do this.")?;
    // A subagent's links go to the chat it works for.
    let chat = &engine.linking_chat(caller);
    let linked = |url: &str| {
        engine
            .linked_items(chat)
            .map(|items| items.iter().any(|item| item.url == url))
            .map_err(shown)
    };
    let need = |issue: bool| {
        named(engine, cwd, Some(caller), args, issue)?.ok_or_else(|| {
            let other = if issue { "key" } else { "number" };
            format!("Pass url or {other}.")
        })
    };
    let done = |value: Value| Ok(answer(&value));
    match name {
        "watch_pull_request" => watch(engine, cwd, caller, args),
        "unwatch_pull_request" => {
            let item = match named(engine, cwd, Some(caller), args, false)? {
                Some(item) => item,
                None => branch_pr(engine, cwd, caller)?,
            };
            let url = ItemRef::url(&item.repo, item.number, false);
            let was = engine.watching(caller, &url);
            engine.unwatch(caller, &url);
            done(json!({"number": item.number, "url": url, "watching": false, "wasWatching": was}))
        }
        "link_pull_request" => {
            let item = need(false)?;
            let url = ItemRef::url(&item.repo, item.number, false);
            let already = linked(&url)?;
            if !already {
                engine.link_item(chat, &url, "").map_err(shown)?;
            }
            done(
                json!({"number": item.number, "repository": item.repo.path, "url": url,
                        "alreadyLinked": already}),
            )
        }
        "link_pull_requests" => {
            let urls = args.list("urls");
            if urls.is_empty() || urls.len() > LINK_BATCH {
                return Err(format!(
                    "urls takes 1 to {LINK_BATCH} pull request addresses"
                ));
            }
            let (mut added, mut known, mut invalid) = (Vec::new(), Vec::new(), Vec::new());
            for given in urls {
                let item = ItemRef::parse(&given).filter(|item| !item.issue);
                let Some(item) = item else {
                    invalid.push(given);
                    continue;
                };
                let url = ItemRef::url(&item.repo, item.number, false);
                if added.contains(&url) || linked(&url)? {
                    known.push(url);
                } else {
                    match engine.link_item(chat, &url, "") {
                        Ok(_) => added.push(url),
                        Err(error) => invalid.push(format!("{given} ({error})")),
                    }
                }
            }
            done(json!({"linked": added, "alreadyLinked": known, "invalidUrls": invalid}))
        }
        "unlink_pull_request" => {
            let item = need(false)?;
            let url = ItemRef::url(&item.repo, item.number, false);
            let was = linked(&url)?;
            if was {
                engine.unlink_item(chat, &url).map_err(shown)?;
            }
            done(json!({"number": item.number, "repository": item.repo.path, "wasLinked": was}))
        }
        "unlink_pull_requests" => {
            let states = args.list("states");
            if states.is_empty() {
                return Err("states takes open, closed or merged".into());
            }
            let all = linked_pulls(engine, chat)?;
            let total = all.len();
            let mut unlinked = Vec::new();
            for (item, link) in all {
                let state = last_state(&link);
                if states.contains(&state) {
                    engine.unlink_item(chat, &item.url).map_err(shown)?;
                    unlinked.push(json!({"url": item.url, "state": state}));
                }
            }
            done(
                json!({"unlinkedCount": unlinked.len(), "remaining": total - unlinked.len(),
                        "unlinked": unlinked}),
            )
        }
        "list_thread_pull_requests" => {
            let states = args.list("states");
            let pulls: Vec<Value> = linked_pulls(engine, chat)?
                .into_iter()
                .filter(|(_, link)| {
                    // As T3: one not read yet counts as open.
                    let mut state = last_state(link);
                    if state.is_empty() {
                        state.push_str("open");
                    }
                    states.is_empty() || states.contains(&state)
                })
                .map(|(item, link)| {
                    let state = last_state(&link);
                    let seen = link.seen;
                    let text = |text: String| (!text.is_empty()).then_some(text);
                    let repo = ItemRef::parse(&item.url).map(|item| item.repo);
                    json!({"url": item.url, "number": item.number,
                           "repository": repo.map(|repo| repo.path),
                           "title": text(item.title), "state": text(state),
                           "isDraft": seen.draft, "headBranch": text(seen.head),
                           "baseBranch": text(seen.base),
                           "watching": engine.watching(chat, &item.url)})
                })
                .collect();
            done(json!({ "pullRequests": pulls }))
        }
        "link_issue" => {
            let (url, title) = match tracker_issue(engine, chat, args)? {
                Some(found) => found,
                None => {
                    let item = need(true)?;
                    (ItemRef::url(&item.repo, item.number, true), String::new())
                }
            };
            let already = linked(&url)?;
            if !already {
                engine.link_item(chat, &url, &title).map_err(shown)?;
            }
            done(json!({"url": url, "alreadyLinked": already}))
        }
        "unlink_issue" => {
            let url = args.text("url");
            let key = args.text("key");
            if url.is_none() && key.is_none() {
                return Err("Pass url or key.".into());
            }
            let of_tracker = key
                .as_deref()
                .filter(|key| key.contains('-'))
                .or(url.as_deref().filter(|url| tracker_key(url).is_some()));
            let wanted: Vec<LinkedItem> = engine
                .linked_items(chat)
                .map_err(shown)?
                .into_iter()
                .filter(|item| item.issue)
                .collect();
            let found = match of_tracker {
                Some(named) => {
                    let named = tracker_key(named).unwrap_or_else(|| named.to_owned());
                    wanted.into_iter().find(|item| {
                        tracker_key(&item.url).is_some_and(|key| key.eq_ignore_ascii_case(&named))
                    })
                }
                None => {
                    let item = need(true)?;
                    let url = ItemRef::url(&item.repo, item.number, true);
                    wanted.into_iter().find(|item| item.url == url)
                }
            };
            let was = found.is_some();
            if let Some(found) = found {
                engine.unlink_item(chat, &found.url).map_err(shown)?;
            }
            done(json!({ "wasLinked": was }))
        }
        "list_thread_issues" => {
            let issues: Vec<Value> = engine
                .linked_items(chat)
                .map_err(shown)?
                .into_iter()
                .filter(|item| item.issue)
                .map(|item| {
                    let key = tracker_key(&item.url).unwrap_or_else(|| item.number.to_string());
                    json!({"url": item.url, "key": key, "title": item.title})
                })
                .collect();
            done(json!({ "issues": issues }))
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

/// "open", "closed" or "merged" as last read; empty before the first read.
fn last_state(link: &crate::linked::PullLink) -> String {
    let state = if link.seen.state.is_empty() {
        &link.state
    } else {
        &link.seen.state
    };
    state.to_ascii_lowercase()
}

fn tracker_key(url: &str) -> Option<String> {
    crate::trackers::tracker_url_key(url)
}

/// The address and title of the Linear or Jira issue the arguments name, if they name one.
fn tracker_issue(
    engine: &Engine,
    chat: &ThreadId,
    args: &Args<'_>,
) -> Result<Option<(String, String)>, String> {
    let url = args.text("url");
    let key = args.text("key");
    let of_tracker = match (&url, &key) {
        (Some(url), _) => tracker_key(url).is_some(),
        (None, Some(key)) => super::issues::is_tracker_key(key),
        (None, None) => false,
    };
    if !of_tracker {
        return Ok(None);
    }
    let (project, _) = super::issues::tracked(engine, Some(chat)).ok_or(
        "This chat's project reads no Linear team or Jira project, so it can't use that issue.",
    )?;
    let (_, detail) = engine
        .bound_tracker_issue(&project, key.as_deref(), url.as_deref())
        .map_err(shown)?;
    Ok(Some((detail.info.url, detail.info.title)))
}

/// The pull request of the branch the calling chat's folder is on.
fn branch_pr(engine: &Engine, cwd: &Path, caller: &ThreadId) -> Result<ItemRef, String> {
    let (dir, repo) = repository(engine, cwd, Some(caller))?;
    let pr = perihelion_git::branch_pr_in(&dir, &repo)
        .map_err(shown)?
        .ok_or("This branch has no pull request; pass number or url.")?;
    Ok(ItemRef {
        repo,
        number: pr.number,
        issue: false,
    })
}

fn watch(
    engine: &Engine,
    cwd: &Path,
    caller: &ThreadId,
    args: &Args<'_>,
) -> Result<String, String> {
    engine.refuse_subagent(caller).map_err(|_| {
        "This chat is a subagent, so it cannot watch pull requests. Its parent chat owns the pull \
         request: finish your task and report back instead."
            .to_owned()
    })?;
    let until = match args.0.get("until") {
        None | Some(Value::Null) => None,
        Some(given) => Some(match given.as_str() {
            Some("checks") => WatchUntil::Checks,
            Some("merged") => WatchUntil::Merged,
            _ => {
                return Err(format!(
                    "until takes \"checks\" or \"merged\", not {given}."
                ));
            }
        }),
    };
    let (dir, _) = repository(engine, cwd, Some(caller))?;
    let item = match named(engine, cwd, Some(caller), args, false)? {
        Some(item) => item,
        None => branch_pr(engine, cwd, caller)?,
    };
    if !engine.own_repo(caller, &item.repo) {
        return Err(format!(
            "Perihelion watches pull requests of this chat's own repositories only, not of {}.",
            item.repo.path
        ));
    }
    let url = ItemRef::url(&item.repo, item.number, false);
    let was = engine.watching(caller, &url);
    let mut title = String::new();
    let mut next = None;
    // A read that fails now can succeed while the watch is on.
    if !was && let Ok(detail) = perihelion_git::pr_detail_in(&dir, Some(&item.repo), item.number) {
        title = detail.info.title.clone();
        if matches!(detail.state, PrState::Merged | PrState::Closed) {
            let state = format!("{:?}", detail.state).to_lowercase();
            return Ok(answer(&json!({
                "number": item.number, "repository": item.repo.path, "url": url,
                "watching": false, "wasWatching": false, "state": state,
                "next": format!("This pull request is already {state}, so there is nothing to \
                                 watch. Report that and end your turn."),
            })));
        }
        if !detail.checks.is_empty()
            && detail
                .checks
                .iter()
                .all(|check| check.status == CheckStatus::Success)
        {
            next = Some(
                "Checks already pass on this head, so no wake will come for them. Act on that \
                 now; the watch still wakes you on later changes.",
            );
        }
    }
    engine
        .link_item(caller, &url, &title)
        .and_then(|_| engine.watch_item_until(caller, &url, until))
        .map_err(shown)?;
    let mut out = json!({
        "number": item.number, "repository": item.repo.path, "url": url,
        "watching": true, "wasWatching": was,
    });
    if let Some(next) = next {
        out["next"] = json!(next);
    }
    Ok(answer(&out))
}
