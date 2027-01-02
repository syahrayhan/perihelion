//! Bitbucket: what both editions share, and Bitbucket Cloud through its REST API. The
//! endpoints and what is offered are T3 Code's.
//!
//! Cloud takes an access token, or an Atlassian email and API token, saved in Settings.

use std::path::Path;

use serde_json::{Value, json};

use crate::forge::{BitbucketAccounts, BitbucketToken, Forge, NewPull, unsupported};
use crate::issues::{IssueAction, IssueChoices, IssueDetail, IssueFilter, IssueInfo, IssueState};
use crate::pr::{PrHost, PullRequestInfo, opt_str};
use crate::pr_actions::{PrAction, encode};
use crate::pr_activity::{PrActivity, PrNote, PrReview, PrThread};
use crate::pr_detail::{
    CheckStatus, DetailCheck, MergeMethod, Mergeability, PrCommit, PrDetail, PrLabel, PrState,
    RepoId, ReviewOutcome, Reviewer,
};
use crate::pr_diff::PrDiff;
use crate::pr_list::PrRow;
use crate::pr_review::{Posted, ReviewResult, ReviewSubmission, Verdict};
use crate::publish::NewRepository;
use crate::reactions::IssueReactions;
use crate::rest::{Api, PAGES, Secret, filled, name_or_ghost};
use crate::{Error, NewIssue, Result};

/// Where Cloud's API is, when nothing else is set.
const CLOUD_API: &str = "https://api.bitbucket.org/2.0";

pub(crate) struct Cloud;

/// A pipeline keeps one log per step; these many failed ones fit an answer.
const STEP_LOGS: usize = 3;
/// What the steps' logs may weigh together, in characters.
const STEP_LOG_CHARS: usize = 24_000;
const PIPELINES_DENIED: &str = "Your Bitbucket token can't read Pipelines. Use an API token with \
    the read:pipeline:bitbucket scope, or an access token with Pipelines read access.";
const PIPELINES_WRITE_DENIED: &str = "Your Bitbucket token can't run Pipelines. Use an API token \
    with the write:pipeline:bitbucket scope, or an access token with Pipelines write access.";

/// The number of the run of `repo`'s pipeline that `link` leads to.
fn pipeline_of(repo: &RepoId, link: &str) -> Option<u64> {
    let rest = link.strip_prefix("https://bitbucket.org/")?;
    let (workspace, rest) = rest.split_once('/')?;
    let (slug, rest) = rest.split_once('/')?;
    if !repo
        .path
        .eq_ignore_ascii_case(&format!("{workspace}/{slug}"))
    {
        return None;
    }
    // Bitbucket links a run by its path, or in the fragment of its pipelines page.
    let number = rest
        .strip_prefix("pipelines/results/")
        .or_else(|| rest.strip_prefix("addon/pipelines/home#!/results/"))?;
    number
        .split(['/', '?', '#'])
        .next()?
        .parse()
        .ok()
        .filter(|number| *number > 0)
}

/// The logs of the steps that failed in the pipeline `number`, or of its last step that ran.
fn pipeline_log(api: &Api, repo: &RepoId, number: u64) -> Result<Option<String>> {
    let denied = |error: Error| match error.to_string().contains("HTTP 403") {
        true => Error::InvalidInput(PIPELINES_DENIED.to_owned()),
        false => error,
    };
    let base = repo_path(repo)?;
    let Some(pipeline) = api
        .find(&format!("{base}/pipelines/{number}"))
        .map_err(denied)?
    else {
        return Ok(None);
    };
    let steps = format!(
        "{base}/pipelines/{}/steps",
        encode(&opt_str(&pipeline, "uuid"))
    );
    let (listed, _) = api
        .values(&format!("{steps}?pagelen=100"))
        .map_err(denied)?;
    let ran: Vec<&Value> = listed
        .iter()
        .filter(|step| {
            !opt_str(step, "started_on").is_empty()
                && !matches!(
                    step["state"]["result"]["name"].as_str(),
                    Some("NOT_RUN" | "SKIPPED")
                )
        })
        .collect();
    let failed: Vec<&Value> = ran
        .iter()
        .copied()
        .filter(|step| {
            matches!(
                step["state"]["result"]["name"].as_str(),
                Some("FAILED" | "ERROR")
            )
        })
        .collect();
    // A check that is not failing has no failed step, so its last step stands for it.
    let shown: Vec<&Value> = match failed.is_empty() {
        true => ran.last().copied().into_iter().collect(),
        false => failed.iter().copied().take(STEP_LOGS).collect(),
    };
    let mut logs = Vec::new();
    for step in &shown {
        let name = name_or_ghost(step, &["name", "uuid"]);
        let path = format!("{steps}/{}/log", encode(&opt_str(step, "uuid")));
        let log = api.log(&path).map_err(denied)?.unwrap_or_default();
        logs.push(match log.trim_end() {
            "" => format!("Step: {name}\nBitbucket holds no log for this step."),
            log => format!(
                "Step: {name}\n{}",
                crate::ci::tail_plain(log, STEP_LOG_CHARS / shown.len())
            ),
        });
    }
    let unshown: Vec<String> = failed
        .iter()
        .skip(shown.len())
        .map(|step| name_or_ghost(step, &["name", "uuid"]))
        .collect();
    if !unshown.is_empty() {
        logs.push(format!("Failed steps not shown: {}.", unshown.join(", ")));
    }
    Ok((!logs.is_empty()).then(|| logs.join("\n\n")))
}

/// The "Run a pipeline" body that starts `pipeline` again, as Bitbucket documents it for each
/// kind of target; `None` when that would not repeat this run.
fn rerun_body(pipeline: &Value) -> Option<Value> {
    // A secured variable reads back empty, so a run that had variables cannot be repeated.
    if pipeline["has_variables"] == true {
        return None;
    }
    let target = &pipeline["target"];
    let said = |v: &Value| {
        v.as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    let text = |key: &str| said(&target[key]);
    let commit = said(&target["commit"]["hash"])?;
    let kind = text("type")?;
    let selector = said(&target["selector"]["type"]);
    let pattern = said(&target["selector"]["pattern"]);
    // Bitbucket picks a branch's or tag's pipeline from the ref, so only a custom one is named.
    let custom = match (selector.as_deref(), &pattern) {
        (Some("custom"), Some(pattern)) => Some(json!({"type": "custom", "pattern": pattern})),
        _ => None,
    };
    let body = match kind.as_str() {
        "pipeline_pullrequest_target" => {
            let mut selector = json!({"type": selector?});
            if let Some(pattern) = pattern {
                selector["pattern"] = json!(pattern);
            }
            json!({
                "type": kind,
                "source": text("source")?,
                "destination": text("destination")?,
                "destination_commit": {"hash": said(&target["destination_commit"]["hash"])?},
                "commit": {"hash": commit},
                "pullrequest": {"id": target["pullrequest"]["id"].as_u64()?.to_string()},
                "selector": selector,
            })
        }
        "pipeline_ref_target" => {
            let mut body = json!({
                "type": kind,
                "ref_type": text("ref_type")?,
                "ref_name": text("ref_name")?,
                "commit": {"type": "commit", "hash": commit},
            });
            if let Some(custom) = custom {
                body["selector"] = custom;
            }
            body
        }
        "pipeline_commit_target" => json!({
            "type": kind,
            "commit": {"type": "commit", "hash": commit},
            "selector": custom?,
        }),
        _ => return None,
    };
    Some(json!({ "target": body }))
}

/// Starts the pipeline at `path` again, if it built `head` and can be repeated as it ran.
fn rerun_pipeline(api: &Api, path: &str, head: &str) -> Result<()> {
    let refused = |why: &str| Error::InvalidInput(why.to_owned());
    let (runs, number) = path
        .rsplit_once('/')
        .ok_or_else(|| refused("That is not a pipeline."))?;
    let pipeline = api
        .find(path)
        .map_err(|error| match error.to_string().contains("HTTP 403") {
            true => refused(PIPELINES_DENIED),
            false => error,
        })?
        .ok_or_else(|| {
            refused(&format!(
                "Bitbucket has no pipeline {number} in this repository."
            ))
        })?;
    // Anyone who can post a status chooses its link, so it must not start another commit's run.
    let built = opt_str(&pipeline["target"]["commit"], "hash").to_ascii_lowercase();
    let head = head.to_ascii_lowercase();
    if built.is_empty()
        || head.is_empty()
        || !(built.starts_with(&head) || head.starts_with(&built))
    {
        return Err(refused(
            "This check links to a pipeline that built another commit.",
        ));
    }
    if pipeline["state"]["name"].as_str() != Some("COMPLETED") {
        return Err(refused(
            "This pipeline has not finished, so there is nothing to re-run.",
        ));
    }
    let body = rerun_body(&pipeline).ok_or_else(|| {
        refused("Bitbucket's API cannot repeat this pipeline as it ran. Re-run it in Bitbucket.")
    })?;
    let reply = api.call("POST", &format!("{runs}/"), "application/json", Some(&body))?;
    match reply.status {
        200..300 => Ok(()),
        403 => Err(refused(PIPELINES_WRITE_DENIED)),
        404 => Err(refused("Bitbucket has no Pipelines for this repository.")),
        _ => Err(api.refusal(&reply)),
    }
}

/// Refused when Settings switched the host off; else what Settings hold.
pub(crate) fn accounts() -> Result<crate::forge::BitbucketAccounts> {
    if crate::forge::is_off(PrHost::Bitbucket) {
        return Err(unsupported(
            "Bitbucket is switched off in Settings \u{2192} Source control.",
        ));
    }
    Ok(crate::forge::source_hosts()
        .map(|hosts| hosts.bitbucket)
        .unwrap_or_default())
}

pub(crate) const NO_ISSUES: &str = "Bitbucket's issues are not read here.";
pub(crate) const NO_LABELS: &str = "Bitbucket pull requests have no labels.";

/// What signs in to Cloud: a saved access token, then a saved API token with its email,
/// then the same two from the environment, as in T3 Code.
pub(crate) fn cloud_secret(
    accounts: &BitbucketAccounts,
    [env_access, env_email, env_api]: [String; 3],
) -> Result<Option<Secret>> {
    let access = accounts.token(BitbucketToken::Access)?;
    if !access.is_empty() {
        return Ok(Some(Secret::Bearer(access)));
    }
    let api = accounts.token(BitbucketToken::Api)?;
    Ok(if !accounts.email.is_empty() && !api.is_empty() {
        Some(Secret::Basic(accounts.email.clone(), api))
    } else if !env_access.is_empty() {
        Some(Secret::Bearer(env_access))
    } else if !env_email.is_empty() && !env_api.is_empty() {
        Some(Secret::Basic(env_email, env_api))
    } else {
        None
    })
}

fn cloud() -> Result<Api> {
    let accounts = accounts()?;
    let Some(secret) = cloud_secret(&accounts, crate::forge::bitbucket_env())? else {
        return Err(unsupported(
            "Bitbucket needs a token. Add an access token, or your Atlassian email and an API \
             token, in Settings \u{2192} Source control.",
        ));
    };
    let base = match accounts.cloud_api.as_str() {
        "" => CLOUD_API.to_owned(),
        other => other.to_owned(),
    };
    Ok(Api { base, secret })
}

/// Who the saved Cloud token belongs to, for Settings; empty when the token cannot say.
pub(crate) fn cloud_viewer() -> Result<String> {
    let api = cloud()?;
    let reply = api.call("GET", "/user", "application/json", None)?;
    match reply.status {
        200..300 => Ok(name_or_ghost(
            &api.value(&reply)?,
            &["nickname", "display_name"],
        )),
        // A repository access token has no user of its own.
        403 => Ok(String::new()),
        _ => Err(api.refusal(&reply)),
    }
}

/// `/repositories/workspace/slug`.
fn repo_path(repo: &RepoId) -> Result<String> {
    match repo.path.split_once('/') {
        Some((workspace, slug)) if !slug.contains('/') => Ok(format!(
            "/repositories/{}/{}",
            encode(workspace),
            encode(slug)
        )),
        _ => Err(unsupported("That is not a Bitbucket repository.")),
    }
}

impl Api {
    /// Every value of a Cloud list, following `next` on the same server, and whether some
    /// were left.
    fn values(&self, path: &str) -> Result<(Vec<Value>, bool)> {
        let mut all = Vec::new();
        let mut next = path.to_owned();
        for _ in 0..PAGES {
            let mut page = self.get(&next)?;
            if let Value::Array(rows) = page["values"].take() {
                all.extend(rows);
            }
            match page["next"].as_str() {
                Some(more) => next = more.to_owned(),
                None => return Ok((all, false)),
            }
        }
        Ok((all, true))
    }
}

fn rows_of<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v[key].as_array().into_iter().flatten()
}

fn who(user: &Value) -> String {
    name_or_ghost(user, &["nickname", "display_name"])
}

fn number_of(v: &Value) -> Result<u64> {
    v["id"]
        .as_u64()
        .ok_or_else(|| Error::Parse("a pull request without a number".to_owned()))
}

/// The pull request as Cloud says it; `head_sha` is still the short hash it sends.
fn info(v: &Value) -> Result<PullRequestInfo> {
    let state = match v["state"].as_str() {
        Some("MERGED") => "MERGED",
        Some("OPEN") => "OPEN",
        _ => "CLOSED",
    };
    let ended_at = match state {
        "OPEN" => String::new(),
        _ => Some(opt_str(v, "closed_on"))
            .filter(|at| !at.is_empty())
            .unwrap_or_else(|| opt_str(v, "updated_on")),
    };
    Ok(PullRequestInfo {
        host: PrHost::Bitbucket,
        number: number_of(v)?,
        title: opt_str(v, "title"),
        url: opt_str(&v["links"]["html"], "href"),
        state: state.to_owned(),
        is_draft: v["draft"] == true,
        head_branch: opt_str(&v["source"]["branch"], "name"),
        base_branch: opt_str(&v["destination"]["branch"], "name"),
        head_sha: opt_str(&v["source"]["commit"], "hash"),
        ended_at,
    })
}

fn full_name(side: &Value) -> String {
    opt_str(&side["repository"], "full_name").to_ascii_lowercase()
}

fn same_repository(v: &Value) -> bool {
    let head = full_name(&v["source"]);
    !head.is_empty() && head == full_name(&v["destination"])
}

/// Cloud abbreviates the head; the whole hash is what a merge or a checkout compares.
fn with_full_head(api: &Api, pull: &Value, mut info: PullRequestInfo) -> Result<PullRequestInfo> {
    let short = info.head_sha.clone();
    let source = full_name(&pull["source"]);
    if short.len() < 40 && !short.is_empty() && source.split('/').count() == 2 {
        let path = source.split('/').map(encode).collect::<Vec<_>>().join("/");
        // A deleted fork leaves the short hash.
        if let Some(commit) = api.find(&format!("/repositories/{path}/commit/{short}"))? {
            let full = opt_str(&commit, "hash");
            if full.starts_with(&short) {
                info.head_sha = full;
            }
        }
    }
    Ok(info)
}

fn pull(api: &Api, repo: &RepoId, number: u64) -> Result<Value> {
    api.find(&format!(
        "{}/pullrequests/{number}?fields=%2Bclosed_on",
        repo_path(repo)?
    ))?
    .ok_or(Error::PrNotFound(number))
}

fn check_status(state: &str) -> CheckStatus {
    match state {
        "SUCCESSFUL" => CheckStatus::Success,
        "FAILED" => CheckStatus::Failure,
        "INPROGRESS" => CheckStatus::Pending,
        "STOPPED" => CheckStatus::Cancelled,
        _ => CheckStatus::Neutral,
    }
}

fn verdict_of(participant: &Value) -> Option<ReviewOutcome> {
    if participant["approved"] == true {
        Some(ReviewOutcome::Approved)
    } else if participant["state"] == "changes_requested" {
        Some(ReviewOutcome::ChangesRequested)
    } else {
        None
    }
}

/// Who was asked, and who said something without being asked.
fn reviewers(pull: &Value) -> Vec<Reviewer> {
    let mut all: Vec<Reviewer> = rows_of(pull, "reviewers")
        .map(|user| Reviewer {
            login: who(user),
            outcome: None,
            stale: false,
        })
        .collect();
    for participant in rows_of(pull, "participants") {
        let login = who(&participant["user"]);
        let outcome = verdict_of(participant);
        match all.iter_mut().find(|r| r.login == login) {
            Some(held) => held.outcome = outcome,
            None if outcome.is_some() => all.push(Reviewer {
                login,
                outcome,
                stale: false,
            }),
            None => {}
        }
    }
    all
}

fn note(v: &Value) -> PrNote {
    PrNote {
        id: v["id"].as_u64().unwrap_or(0).to_string(),
        author: who(&v["user"]),
        is_bot: false,
        trusted: false,
        body: opt_str(&v["content"], "raw"),
        url: opt_str(&v["links"]["html"], "href"),
        at: opt_str(v, "created_on"),
    }
}

/// The comments on lines as threads, and the rest in the order they came.
fn conversation(comments: &[Value]) -> (Vec<PrThread>, Vec<PrNote>) {
    let parent = |v: &Value| v["parent"]["id"].as_u64();
    let by_id = |id: u64| comments.iter().find(|c| c["id"].as_u64() == Some(id));
    let shown = |v: &&Value| v["deleted"] != true && v["pending"] != true;
    let mut threads: Vec<(u64, PrThread)> = Vec::new();
    let mut plain = Vec::new();
    for comment in comments.iter().filter(shown) {
        // A reply belongs to the thread of the first comment above it.
        let mut root = comment;
        let mut steps = 0;
        while let Some(above) = parent(root).and_then(by_id)
            && steps < comments.len()
        {
            root = above;
            steps += 1;
        }
        let inline = &root["inline"];
        if !inline.is_object() {
            plain.push(note(comment));
            continue;
        }
        let id = root["id"].as_u64().unwrap_or(0);
        if let Some((_, thread)) = threads.iter_mut().find(|(held, _)| *held == id) {
            thread.notes.push(note(comment));
            continue;
        }
        let line = |key: &str| inline[key].as_u64().and_then(|n| u32::try_from(n).ok());
        let (line, old_side) = match (line("to"), line("from")) {
            (Some(to), _) => (Some(to), false),
            (None, Some(from)) => (Some(from), true),
            (None, None) => (None, false),
        };
        let outdated = inline["outdated"] == true;
        threads.push((
            id,
            PrThread {
                id: id.to_string(),
                path: opt_str(inline, "path"),
                line: line.filter(|_| !outdated),
                old_side,
                resolved: root["resolution"].is_object(),
                outdated,
                notes: vec![note(comment)],
            },
        ));
    }
    (threads.into_iter().map(|(_, t)| t).collect(), plain)
}

fn comment_on(api: &Api, pull_path: &str, body: Value) -> Result<()> {
    api.write("POST", &format!("{pull_path}/comments"), Some(body))
}

/// The members of a workspace, as `(name, uuid)`.
fn members(api: &Api, repo: &RepoId) -> Result<(Vec<(String, String)>, bool)> {
    let workspace = repo.path.split('/').next().unwrap_or_default();
    let (rows, more) = api.values(&format!(
        "/workspaces/{}/members?pagelen=100",
        encode(workspace)
    ))?;
    let members = rows
        .iter()
        .map(|row| (who(&row["user"]), opt_str(&row["user"], "uuid")))
        .collect();
    Ok((members, more))
}

/// The statuses that answer the question the pull request list asks.
fn states(state: &str) -> Result<&'static [&'static str]> {
    Ok(match state {
        "open" => &["OPEN"],
        "merged" => &["MERGED"],
        "closed" => &["DECLINED", "SUPERSEDED"],
        "all" => &["OPEN", "MERGED", "DECLINED", "SUPERSEDED"],
        _ => return Err(unsupported("unknown state")),
    })
}

/// `value` inside a quoted string of a Cloud query.
fn quoted(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

fn can_write(api: &Api, repo: &RepoId) -> bool {
    let workspace = repo.path.split('/').next().unwrap_or_default();
    let query = format!("repository.full_name={}", quoted(&repo.path));
    let path = format!(
        "/user/workspaces/{}/permissions/repositories?q={}",
        encode(workspace),
        encode(&query)
    );
    // A token without the scope cannot say. Withholding the controls from who may use them is
    // the worse mistake: Bitbucket refuses the rest.
    api.get(&path)
        .ok()
        .and_then(|v| v["values"][0]["permission"].as_str().map(str::to_owned))
        .is_none_or(|permission| permission != "read")
}

impl Forge for Cloud {
    fn rerun_path(&self, repo: &RepoId, link: &str) -> Option<String> {
        let number = pipeline_of(repo, link)?;
        Some(format!("{}/pipelines/{number}", repo_path(repo).ok()?))
    }

    fn rerun(&self, _repo: &RepoId, path: &str, head: &str) -> Result<()> {
        rerun_pipeline(&cloud()?, path, head)
    }

    fn check_log(&self, _dir: &Path, repo: &RepoId, link: &str) -> Result<Option<String>> {
        let Some(number) = pipeline_of(repo, link) else {
            return Ok(None);
        };
        pipeline_log(&cloud()?, repo, number)
    }

    fn create_repository(&self, _dir: &Path, name: &str, private: bool) -> Result<NewRepository> {
        let api = cloud()?;
        let (workspace, slug) = name
            .split_once('/')
            .ok_or_else(|| unsupported("Use workspace/repository."))?;
        let path = format!("/repositories/{}/{}", encode(workspace), encode(slug));
        let body = json!({ "scm": "git", "is_private": private });
        let reply = api.send("POST", &path, Some(&body))?;
        let v = api
            .value(&reply)
            .map_err(|error| Error::Unsure(error.to_string()))?;
        let clone = |name: &str| {
            v["links"]["clone"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|link| opt_str(link, "name").eq_ignore_ascii_case(name))
                .map(|link| opt_str(link, "href"))
                .unwrap_or_default()
        };
        let web_url = opt_str(&v["links"]["html"], "href");
        let https_url = match clone("https") {
            url if url.is_empty() => web_url.clone(),
            url => url,
        };
        Ok(NewRepository {
            web_url,
            https_url,
            ssh_url: clone("ssh"),
        })
    }

    fn default_branch(&self, _dir: &Path, repo: &RepoId) -> Result<String> {
        let api = cloud()?;
        let v = api.get(&repo_path(repo)?)?;
        Some(opt_str(&v["mainbranch"], "name"))
            .filter(|name| !name.is_empty())
            .ok_or_else(|| unsupported("The repository names no main branch."))
    }

    fn branch_pr(
        &self,
        _dir: &Path,
        repo: &RepoId,
        branch: &str,
    ) -> Result<Option<PullRequestInfo>> {
        let api = cloud()?;
        let query = format!("source.branch.name={}", quoted(branch));
        let states: String = states("all")?
            .iter()
            .map(|state| format!("state={state}&"))
            .collect();
        let found = api.get(&format!(
            "{}/pullrequests?{states}sort=-updated_on&pagelen=50&q={}",
            repo_path(repo)?,
            encode(&query)
        ))?;
        let mine: Vec<&Value> = rows_of(&found, "values")
            .filter(|row| same_repository(row))
            .collect();
        // An open one wins over one that is over.
        let row = mine
            .iter()
            .find(|row| row["state"] == "OPEN")
            .or_else(|| mine.first());
        row.map(|row| with_full_head(&api, row, info(row)?))
            .transpose()
    }

    fn pr_info(&self, _dir: &Path, repo: &RepoId, number: u64) -> Result<PullRequestInfo> {
        let api = cloud()?;
        let pull = pull(&api, repo, number)?;
        with_full_head(&api, &pull, info(&pull)?)
    }

    fn rows(
        &self,
        _dir: &Path,
        repo: &RepoId,
        state: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<PrRow>> {
        let api = cloud()?;
        let states: String = states(state)?
            .iter()
            .map(|state| format!("state={state}&"))
            .collect();
        let mut next = format!(
            "{}/pullrequests?{states}sort=-updated_on&pagelen=50&fields=%2Bvalues.reviewers",
            repo_path(repo)?
        );
        if !query.trim().is_empty() {
            next.push_str("&q=");
            next.push_str(&encode(&format!("title~{}", quoted(query.trim()))));
        }
        let mut rows = Vec::new();
        for _ in 0..PAGES {
            let page = api.get(&next)?;
            for row in rows_of(&page, "values") {
                let info = info(row)?;
                rows.push(PrRow {
                    author: who(&row["author"]),
                    labels: Vec::new(),
                    review: None,
                    checks: None,
                    conflicting: false,
                    review_requests: rows_of(row, "reviewers").map(who).collect(),
                    created_at: opt_str(row, "created_on"),
                    updated_at: opt_str(row, "updated_on"),
                    additions: 0,
                    deletions: 0,
                    info,
                });
            }
            match page["next"].as_str() {
                Some(more) if rows.len() < limit => next = more.to_owned(),
                _ => break,
            }
        }
        rows.truncate(limit);
        Ok(rows)
    }

    fn create(&self, dir: &Path, repo: &RepoId, new: &NewPull<'_>) -> Result<String> {
        let api = cloud()?;
        let base = match new.base {
            Some(base) => base.to_owned(),
            None => self.default_branch(dir, repo)?,
        };
        let body = json!({
            "title": new.title,
            "description": new.body,
            "draft": new.draft,
            "source": {
                "branch": { "name": new.head },
                "repository": { "full_name": new.from.path },
            },
            "destination": { "branch": { "name": base } },
        });
        let path = format!("{}/pullrequests", repo_path(repo)?);
        let reply = api.send("POST", &path, Some(&body))?;
        api.value(&reply)
            .ok()
            .map(|v| opt_str(&v["links"]["html"], "href"))
            .filter(|url| !url.is_empty())
            .ok_or_else(|| {
                Error::Unsure("Bitbucket opened the pull request but named no address.".to_owned())
            })
    }

    fn detail(&self, _dir: &Path, repo: &RepoId, number: u64) -> Result<PrDetail> {
        let api = cloud()?;
        let pull = pull(&api, repo, number)?;
        let settings = api.get(&repo_path(repo)?)?;
        let info = with_full_head(&api, &pull, info(&pull)?)?;
        let open_now = info.state == "OPEN";
        let state = match info.state.as_str() {
            "MERGED" => PrState::Merged,
            "CLOSED" => PrState::Closed,
            _ if info.is_draft => PrState::Draft,
            _ => PrState::Open,
        };
        let pull_path = format!("{}/pullrequests/{number}", repo_path(repo)?);
        let (statuses, checks_truncated) =
            api.values(&format!("{pull_path}/statuses?pagelen=100"))?;
        let checks: Vec<DetailCheck> = statuses
            .iter()
            .map(|status| DetailCheck {
                name: name_or_ghost(status, &["name", "key"]),
                status: check_status(&opt_str(status, "state")),
                link: opt_str(status, "url"),
            })
            .collect();
        let (raw, commits_truncated) = api.values(&format!("{pull_path}/commits?pagelen=100"))?;
        let mut commits: Vec<PrCommit> = raw
            .iter()
            .map(|c| PrCommit {
                oid: opt_str(c, "hash"),
                subject: opt_str(c, "message")
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_owned(),
                author: match c["author"]["user"].is_object() {
                    true => who(&c["author"]["user"]),
                    false => opt_str(&c["author"], "raw"),
                },
                at: opt_str(c, "date"),
            })
            .collect();
        commits.sort_by(|a, b| a.at.cmp(&b.at));
        let (files, _) = api.values(&format!("{pull_path}/diffstat?pagelen=100"))?;
        let total = |key: &str| {
            let sum: u64 = files.iter().filter_map(|f| f[key].as_u64()).sum();
            u32::try_from(sum).unwrap_or(u32::MAX)
        };
        // No conflicts listed is the only proof; a failed read says nothing.
        let mergeable = match open_now
            .then(|| api.get(&format!("{pull_path}/conflicts")))
            .and_then(std::result::Result::ok)
            .and_then(|page| page["values"].as_array().map(Vec::is_empty))
        {
            Some(true) => Mergeability::Mergeable,
            Some(false) => Mergeability::Conflicting,
            None => Mergeability::Unknown,
        };
        let reviewers = reviewers(&pull);
        let viewer = self.viewer(_dir, repo).unwrap_or_default();
        Ok(PrDetail {
            state,
            repository: repo.clone(),
            is_private: settings["is_private"] == true,
            body: opt_str(&pull, "description"),
            author: who(&pull["author"]),
            viewer,
            created_at: opt_str(&pull, "created_on"),
            updated_at: opt_str(&pull, "updated_on"),
            merged_at: (state == PrState::Merged).then(|| info.ended_at.clone()),
            closed_at: (state == PrState::Closed).then(|| info.ended_at.clone()),
            is_fork: !same_repository(&pull),
            additions: total("lines_added"),
            deletions: total("lines_removed"),
            changed_files: u32::try_from(files.len()).unwrap_or(u32::MAX),
            labels: Vec::new(),
            decision: None,
            reviewers,
            mergeable,
            behind_base: false,
            checks_truncated,
            merge_queue: None,
            maintainer_edits: None,
            can_auto_merge: false,
            checks,
            commits,
            commits_truncated,
            auto_merge: None,
            merge_methods: vec![MergeMethod::Merge, MergeMethod::Squash, MergeMethod::Rebase],
            can_write: can_write(&api, repo),
            workflows_waiting: 0,
            required_checks: Vec::new(),
            queue_removed: None,
            info,
        })
    }

    fn activity(&self, _dir: &Path, repo: &RepoId, number: u64) -> Result<PrActivity> {
        let api = cloud()?;
        let pull = pull(&api, repo, number)?;
        let (comments, truncated) = api.values(&format!(
            "{}/pullrequests/{number}/comments?pagelen=100",
            repo_path(repo)?
        ))?;
        let (threads, plain) = conversation(&comments);
        let reviews = rows_of(&pull, "participants")
            .filter_map(|participant| {
                let outcome = verdict_of(participant)?;
                Some(PrReview {
                    note: PrNote {
                        id: format!("review:{}", who(&participant["user"])),
                        author: who(&participant["user"]),
                        is_bot: false,
                        trusted: false,
                        body: String::new(),
                        url: opt_str(&pull["links"]["html"], "href"),
                        at: opt_str(participant, "participated_on"),
                    },
                    outcome: Some(outcome),
                    commit: None,
                })
            })
            .collect();
        Ok(PrActivity {
            threads,
            comments: plain,
            reviews,
            truncated,
        })
    }

    fn diff(&self, dir: &Path, repo: &RepoId, number: u64, commit: Option<&str>) -> Result<PrDiff> {
        let api = cloud()?;
        let before = match commit {
            Some(sha) => sha.to_owned(),
            None => self.pr_info(dir, repo, number)?.head_sha,
        };
        // Cloud sends a pull request's diff on to the diff of its commits, on the same server.
        let patch = match commit {
            Some(sha) => api.text(&format!("{}/diff/{}", repo_path(repo)?, encode(sha)))?,
            None => api.text(&format!("{}/pullrequests/{number}/diff", repo_path(repo)?))?,
        };
        if commit.is_none() && self.pr_info(dir, repo, number)?.head_sha != before {
            return Err(unsupported(
                "New commits were pushed while the diff was read.",
            ));
        }
        Ok(PrDiff {
            patch,
            head: before,
            partial: false,
            omitted: Vec::new(),
        })
    }

    fn viewer(&self, _dir: &Path, _repo: &RepoId) -> Result<String> {
        cloud_viewer()
    }

    /// Cloud has no refs for pull requests, so a fork's branch is read from the fork.
    fn fork_head(&self, repo: &RepoId, number: u64) -> Result<(Option<String>, String)> {
        let api = cloud()?;
        let source = &pull(&api, repo, number)?["source"];
        let (fork, branch) = (
            opt_str(&source["repository"], "full_name"),
            opt_str(&source["branch"], "name"),
        );
        if fork.is_empty() || branch.is_empty() {
            return Err(unsupported("The fork of this pull request is gone."));
        }
        Ok((Some(fork), format!("refs/heads/{branch}")))
    }

    fn change(&self, dir: &Path, repo: &RepoId, number: u64, action: &PrAction) -> Result<()> {
        let api = cloud()?;
        let path = format!("{}/pullrequests/{number}", repo_path(repo)?);
        let same_head = |head: &str| -> Result<()> {
            if self.pr_info(dir, repo, number)?.head_sha == head {
                Ok(())
            } else {
                Err(Error::InvalidInput(format!(
                    "#{number} has new commits; refresh it first"
                )))
            }
        };
        match action {
            PrAction::Merge { method, head } => {
                same_head(head)?;
                let strategy = match method {
                    MergeMethod::Merge => "merge_commit",
                    MergeMethod::Squash => "squash",
                    MergeMethod::Rebase => "rebase_fast_forward",
                    MergeMethod::FastForward => "fast_forward",
                };
                let close = pull(&api, repo, number)?["close_source_branch"] == true;
                let body = json!({ "merge_strategy": strategy, "close_source_branch": close });
                let reply = api.send("POST", &format!("{path}/merge"), Some(&body))?;
                if reply.status == 202 {
                    return Err(Error::Unsure(
                        "Bitbucket is still merging. Look again in a moment.".to_owned(),
                    ));
                }
                Ok(())
            }
            PrAction::Ready => api.write("PUT", &path, Some(json!({ "draft": false }))),
            PrAction::Draft => api.write("PUT", &path, Some(json!({ "draft": true }))),
            PrAction::Close => api.write("POST", &format!("{path}/decline"), None),
            PrAction::Approve { head } => {
                same_head(head)?;
                api.write("POST", &format!("{path}/approve"), None)
            }
            PrAction::Comment(body) => {
                filled(body, "comment")?;
                comment_on(&api, &path, json!({ "content": { "raw": body } }))
            }
            PrAction::SetTitle(title) => {
                filled(title, "title")?;
                api.write("PUT", &path, Some(json!({ "title": title })))
            }
            PrAction::SetBody(body) => {
                api.write("PUT", &path, Some(json!({ "description": body })))
            }
            PrAction::AskReview(login) | PrAction::UnaskReview(login) => {
                filled(login, "reviewer")?;
                let mut asked: Vec<String> = rows_of(&pull(&api, repo, number)?, "reviewers")
                    .map(|user| opt_str(user, "uuid"))
                    .collect();
                let (members, _) = members(&api, repo)?;
                let uuid = members
                    .into_iter()
                    .find(|(name, _)| name == login)
                    .map(|(_, uuid)| uuid)
                    .ok_or_else(|| {
                        Error::InvalidInput(format!("{login} is not in the workspace"))
                    })?;
                asked.retain(|held| *held != uuid);
                if matches!(action, PrAction::AskReview(_)) {
                    asked.push(uuid);
                }
                // Cloud replaces the whole list.
                let reviewers: Vec<Value> =
                    asked.iter().map(|uuid| json!({ "uuid": uuid })).collect();
                api.write("PUT", &path, Some(json!({ "reviewers": reviewers })))
            }
            PrAction::ResolveThread { id, resolved } => {
                let id: u64 = id
                    .parse()
                    .map_err(|_| unsupported("That is not a conversation."))?;
                let method = if *resolved { "POST" } else { "DELETE" };
                api.write(method, &format!("{path}/comments/{id}/resolve"), None)
            }
            PrAction::Reopen => Err(unsupported(
                "Bitbucket cannot reopen a declined pull request.",
            )),
            PrAction::AddLabel(_) | PrAction::RemoveLabel(_) => Err(unsupported(NO_LABELS)),
            _ => Err(unsupported("Bitbucket Cloud can't do this.")),
        }
    }

    fn review(
        &self,
        dir: &Path,
        repo: &RepoId,
        number: u64,
        review: &ReviewSubmission,
        result: &mut ReviewResult,
        posted: &mut dyn FnMut(Posted),
    ) -> Result<()> {
        let api = cloud()?;
        let path = format!("{}/pullrequests/{number}", repo_path(repo)?);
        if self.pr_info(dir, repo, number)?.head_sha != review.head {
            return Err(Error::InvalidInput(format!(
                "#{number} has new commits; refresh it before reviewing"
            )));
        }
        // The line comments first, so a review that fails part way leaves no approval.
        for comment in &review.comments {
            let side = if comment.old_side { "from" } else { "to" };
            let mut inline = json!({ "path": comment.path });
            inline[side] = json!(comment.line);
            let body = json!({ "content": { "raw": comment.body }, "inline": inline });
            comment_on(&api, &path, body)?;
            result.posted.push(comment.id);
            posted(Posted::Comment(comment.id));
        }
        if !review.body.trim().is_empty() {
            comment_on(&api, &path, json!({ "content": { "raw": review.body } }))?;
            result.body_posted = true;
            posted(Posted::Summary);
        }
        match review.verdict {
            Verdict::Approve => api.write("POST", &format!("{path}/approve"), None),
            Verdict::RequestChanges => api.write("POST", &format!("{path}/request-changes"), None),
            Verdict::Comment => Ok(()),
        }
    }

    fn reply(
        &self,
        _dir: &Path,
        repo: &RepoId,
        number: u64,
        thread: &str,
        body: &str,
    ) -> Result<()> {
        filled(body, "reply")?;
        let id: u64 = thread
            .parse()
            .map_err(|_| unsupported("That is not a conversation."))?;
        let api = cloud()?;
        let path = format!("{}/pullrequests/{number}", repo_path(repo)?);
        let body = json!({ "content": { "raw": body }, "parent": { "id": id } });
        comment_on(&api, &path, body)
    }

    fn collaborators(&self, _dir: &Path, repo: &RepoId) -> Result<(Vec<String>, bool)> {
        let api = cloud()?;
        let (members, more) = members(&api, repo)?;
        Ok((members.into_iter().map(|(name, _)| name).collect(), more))
    }

    fn labels(&self, _dir: &Path, _repo: &RepoId) -> Result<(Vec<PrLabel>, bool)> {
        Ok((Vec::new(), false))
    }

    fn reactions(&self, _: &Path, _: &RepoId, _: u64, _: bool) -> Result<IssueReactions> {
        Err(unsupported("Bitbucket Cloud has no reactions."))
    }

    fn issues(
        &self,
        _: &Path,
        _: &RepoId,
        _: IssueState,
        _: &str,
        _: &IssueFilter,
        _: usize,
    ) -> Result<Vec<IssueInfo>> {
        Err(unsupported(NO_ISSUES))
    }

    fn issue(&self, _: &Path, _: &RepoId, _: u64) -> Result<IssueDetail> {
        Err(unsupported(NO_ISSUES))
    }

    fn change_issue(&self, _: &Path, _: &RepoId, _: u64, _: &IssueAction) -> Result<()> {
        Err(unsupported(NO_ISSUES))
    }

    fn create_issue(&self, _: &Path, _: &RepoId, _: &NewIssue) -> Result<IssueInfo> {
        Err(unsupported(NO_ISSUES))
    }

    fn issue_choices(&self, _: &Path, _: &RepoId) -> Result<IssueChoices> {
        Err(unsupported(NO_ISSUES))
    }
}

#[cfg(test)]
mod tests;
