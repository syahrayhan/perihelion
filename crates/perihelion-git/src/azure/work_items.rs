//! Azure DevOps work items as the issues of a repository. They belong to the project, so
//! every repository of a project lists the same ones.

use std::path::Path;

use serde_json::{Value, json};

use super::{az, file_of, place};
use crate::forge::unsupported;
use crate::issues::{
    IssueAction, IssueChoices, IssueComment, IssueDetail, IssueFacts, IssueFilter, IssueInfo,
    IssueState, NewIssue, Person,
};
use crate::pr::{PrHost, opt_str};
use crate::pr_actions::encode;
use crate::pr_detail::RepoId;
use crate::{Assignee, Error, Mine, Result};

const COMMENTS_VERSION: &str = "7.1-preview.4";
/// The type a new work item gets: the first of these the project has.
const CREATE_TYPES: [&str; 5] = ["Issue", "Bug", "Task", "User Story", "Product Backlog Item"];
const FINISHED: [&str; 3] = ["Resolved", "Completed", "Removed"];
/// The finished states of Azure's stock processes, where the types report none.
const STOCK_CLOSED: [&str; 5] = ["Closed", "Done", "Removed", "Resolved", "Completed"];
/// The most work items one `workitemsbatch` call answers.
const BATCH: usize = 200;
const TEAMS: &str = "10";
const DESCRIPTION: &str = "System.Description";
const REPRO_STEPS: &str = "Microsoft.VSTS.TCM.ReproSteps";

/// The page of work item `number` of the project of `repo`.
pub(crate) fn web_url(repo: &RepoId, number: u64) -> String {
    let mut parts: Vec<String> = repo.path.split('/').map(encode).collect();
    parts.pop();
    format!(
        "https://{}/{}/_workitems/edit/{number}",
        repo.domain,
        parts.join("/")
    )
}

/// One call of the `wit` area of the project of `repo`.
struct Wit<'a> {
    resource: &'a str,
    route: &'a [String],
    query: &'a [String],
    /// The method and body of a call that sends one.
    send: Option<(&'a str, Value)>,
    version: &'a str,
    write: bool,
}

impl Default for Wit<'_> {
    fn default() -> Self {
        Self {
            resource: "",
            route: &[],
            query: &[],
            send: None,
            version: super::API_VERSION,
            write: false,
        }
    }
}

fn wit(dir: &Path, repo: &RepoId, call: Wit<'_>) -> Result<Value> {
    let place = place(repo)?;
    let project = format!("project={}", place.project);
    let mut args = vec![
        "devops",
        "invoke",
        "--detect",
        "false",
        "--organization",
        &place.organization,
        "--area",
        "wit",
        "--resource",
        call.resource,
        "--api-version",
        call.version,
        "--route-parameters",
        &project,
    ];
    args.extend(call.route.iter().map(String::as_str));
    if !call.query.is_empty() {
        args.push("--query-parameters");
        args.extend(call.query.iter().map(String::as_str));
    }
    let file;
    let path;
    if let Some((method, body)) = &call.send {
        file = file_of(&body.to_string())?;
        path = file.path().to_string_lossy().into_owned();
        args.extend(["--http-method", method, "--in-file", &path]);
    }
    az(dir, &args, call.write)
}

fn entries<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v[key].as_array().into_iter().flatten()
}

/// The work item types of the project, with their states.
fn types(dir: &Path, repo: &RepoId) -> Result<Vec<Value>> {
    let call = Wit {
        resource: "workitemtypes",
        ..Wit::default()
    };
    Ok(entries(&wit(dir, repo, call)?, "value").cloned().collect())
}

/// The names of the states the project counts as finished.
fn closed_states(types: &[Value]) -> Vec<String> {
    let mut names: Vec<String> = types
        .iter()
        .flat_map(|kind| entries(kind, "states"))
        .filter(|state| FINISHED.contains(&state["category"].as_str().unwrap_or_default()))
        .map(|state| opt_str(state, "name"))
        .collect();
    names.sort();
    names.dedup();
    if names.is_empty() {
        names = STOCK_CLOSED.map(str::to_owned).to_vec();
    }
    names
}

/// The state a work item of type `kind` is closed or reopened with.
fn state_for(types: &[Value], kind: &str, close: bool) -> Option<String> {
    let kind = types
        .iter()
        .find(|known| opt_str(known, "name").eq_ignore_ascii_case(kind))?;
    let wanted: &[&str] = if close {
        &["Completed", "Resolved", "Removed"]
    } else {
        &["Proposed", "InProgress"]
    };
    wanted.iter().find_map(|category| {
        entries(kind, "states")
            .find(|state| state["category"].as_str() == Some(*category))
            .map(|state| opt_str(state, "name"))
    })
}

/// An identity is an object, or a "Name <address>" string a project rule left.
fn person(v: &Value) -> String {
    let named = v["uniqueName"]
        .as_str()
        .or_else(|| v["displayName"].as_str());
    named.or_else(|| v.as_str()).unwrap_or_default().to_owned()
}

/// The field a work item keeps its text in: a Bug has Repro Steps for a Description.
fn body_field(fields: &Value) -> &'static str {
    let described = !opt_str(fields, DESCRIPTION).is_empty();
    let bug = opt_str(fields, "System.WorkItemType").eq_ignore_ascii_case("bug");
    if !described && (bug || !opt_str(fields, REPRO_STEPS).is_empty()) {
        REPRO_STEPS
    } else {
        DESCRIPTION
    }
}

fn info(repo: &RepoId, v: &Value, closed: &[String]) -> Result<IssueInfo> {
    let number = v["id"]
        .as_u64()
        .ok_or_else(|| Error::Parse("a work item without a number".into()))?;
    let fields = &v["fields"];
    let state = opt_str(fields, "System.State");
    let assigned = person(&fields["System.AssignedTo"]);
    Ok(IssueInfo {
        host: PrHost::AzureDevOps,
        number,
        title: opt_str(fields, "System.Title"),
        url: web_url(repo, number),
        body: opt_str(fields, body_field(fields)),
        labels: opt_str(fields, "System.Tags")
            .split(';')
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
            .map(str::to_owned)
            .collect(),
        closed: closed.iter().any(|name| name.eq_ignore_ascii_case(&state)),
        facts: IssueFacts {
            author: person(&fields["System.CreatedBy"]),
            assignees: Some(assigned)
                .filter(|a| !a.is_empty())
                .into_iter()
                .collect(),
            comments: fields["System.CommentCount"].as_u64().unwrap_or(0),
            created_at: opt_str(fields, "System.CreatedDate"),
            updated_at: opt_str(fields, "System.ChangedDate"),
            label_colors: Vec::new(),
        },
    })
}

/// A string of a WIQL query.
fn quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn wiql(
    project: &str,
    state: IssueState,
    closed: &[String],
    text: &str,
    filter: &IssueFilter,
) -> String {
    let mut wiql = format!(
        "SELECT [System.Id] FROM WorkItems WHERE [System.TeamProject] = {}",
        quoted(project)
    );
    let finished: Vec<String> = closed.iter().map(|name| quoted(name)).collect();
    let finished = finished.join(", ");
    match state {
        IssueState::Open => wiql += &format!(" AND [System.State] NOT IN ({finished})"),
        IssueState::Closed => wiql += &format!(" AND [System.State] IN ({finished})"),
        IssueState::All => {}
    }
    if !text.is_empty() {
        wiql += &format!(" AND [System.Title] CONTAINS {}", quoted(text));
    }
    for label in &filter.labels {
        wiql += &format!(" AND [System.Tags] CONTAINS {}", quoted(label));
    }
    match &filter.assignee {
        Some(Assignee::Me) => wiql += " AND [System.AssignedTo] = @Me",
        Some(Assignee::Named(name)) => {
            wiql += &format!(" AND [System.AssignedTo] = {}", quoted(name));
        }
        None => {}
    }
    if filter.mine == Some(Mine::Authored) {
        wiql += " AND [System.CreatedBy] = @Me";
    }
    let order = if filter.newest {
        "[System.CreatedDate]"
    } else {
        "[System.ChangedDate]"
    };
    wiql + &format!(" ORDER BY {order} DESC")
}

pub(super) fn list(
    dir: &Path,
    repo: &RepoId,
    state: IssueState,
    query: &str,
    filter: &IssueFilter,
    limit: usize,
) -> Result<Vec<IssueInfo>> {
    // A query over REST cannot ask who was mentioned.
    if filter.mine == Some(Mine::Mentioned) {
        return Err(unsupported(
            "Azure DevOps cannot list the work items that mention you.",
        ));
    }
    let closed = closed_states(&types(dir, repo)?);
    let project = place(repo)?.project;
    let call = Wit {
        resource: "wiql",
        query: &[format!("$top={}", limit.clamp(1, BATCH))],
        send: Some((
            "POST",
            json!({ "query": wiql(&project, state, &closed, query.trim(), filter) }),
        )),
        ..Wit::default()
    };
    let found = wit(dir, repo, call)?;
    let ids: Vec<u64> = entries(&found, "workItems")
        .filter_map(|row| row["id"].as_u64())
        .collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let call = Wit {
        resource: "workitemsbatch",
        send: Some(("POST", json!({ "ids": ids }))),
        ..Wit::default()
    };
    let read = wit(dir, repo, call)?;
    // The batch answers in its own order; the query's is the one asked for.
    ids.iter()
        .filter_map(|id| entries(&read, "value").find(|item| item["id"].as_u64() == Some(*id)))
        .map(|item| info(repo, item, &closed))
        .collect()
}

/// Work item `number`, when it is one of the project of `repo`.
fn item(dir: &Path, repo: &RepoId, number: u64) -> Result<Value> {
    let place = place(repo)?;
    let id = number.to_string();
    let args = [
        "boards",
        "work-item",
        "show",
        "--detect",
        "false",
        "--organization",
        &place.organization,
        "--id",
        &id,
    ];
    let item = az(dir, &args, false)?;
    let project = opt_str(&item["fields"], "System.TeamProject");
    // `az` names a work item by number alone, in any project of the organization.
    if !project.eq_ignore_ascii_case(&place.project) {
        return Err(Error::InvalidInput(format!(
            "Work item {number} is not of this project."
        )));
    }
    Ok(item)
}

pub(super) fn read(dir: &Path, repo: &RepoId, number: u64) -> Result<IssueDetail> {
    let item = item(dir, repo, number)?;
    let closed = closed_states(&types(dir, repo)?);
    let call = Wit {
        resource: "comments",
        route: &[format!("workItemId={number}")],
        query: &[
            "$top=100".into(),
            "order=asc".into(),
            format!("api-version={COMMENTS_VERSION}"),
        ],
        version: "7.1-preview",
        ..Wit::default()
    };
    let comments = entries(&wit(dir, repo, call)?, "comments")
        .filter(|comment| comment["isDeleted"].as_bool() != Some(true))
        .map(|comment| IssueComment {
            id: comment["id"].to_string(),
            author: person(&comment["createdBy"]),
            body: opt_str(comment, "text"),
            at: opt_str(comment, "createdDate"),
        })
        .collect();
    let info = info(repo, &item, &closed)?;
    Ok(IssueDetail {
        closed: info.closed,
        author: info.facts.author.clone(),
        info,
        comments,
    })
}

/// `name=value` for `--fields`; `az` reads a value that starts with `@` as a file's contents.
fn field(name: &str, value: &str) -> Result<String> {
    if value.starts_with('@') {
        return Err(Error::InvalidInput(
            "Azure DevOps takes no tag or assignee that starts with `@`.".into(),
        ));
    }
    Ok(format!("{name}={value}"))
}

/// The `--fields` of the tags and the assignee given.
fn fields(labels: Option<&[String]>, assignees: Option<&[String]>) -> Result<Vec<String>> {
    let mut fields = Vec::new();
    if let Some(labels) = labels {
        fields.push(field("System.Tags", &labels.join("; "))?);
    }
    if let Some(assignees) = assignees {
        if assignees.len() > 1 {
            return Err(Error::InvalidInput(
                "An Azure DevOps work item has one assignee at most.".into(),
            ));
        }
        let name = assignees.first().map_or("", String::as_str);
        fields.push(field("System.AssignedTo", name)?);
    }
    Ok(fields)
}

fn update(dir: &Path, repo: &RepoId, number: u64, change: &[&str]) -> Result<()> {
    let place = place(repo)?;
    let id = number.to_string();
    let mut args = vec![
        "boards",
        "work-item",
        "update",
        "--detect",
        "false",
        "--organization",
        &place.organization,
        "--id",
        &id,
    ];
    args.extend_from_slice(change);
    az(dir, &args, true).map(drop)
}

/// `@path` of a file holding `text`, so that no text is read as an option.
fn from_file(text: &str) -> Result<(tempfile::NamedTempFile, String)> {
    let file = file_of(text)?;
    let at = format!("@{}", file.path().display());
    Ok((file, at))
}

pub(super) fn change(dir: &Path, repo: &RepoId, number: u64, action: &IssueAction) -> Result<()> {
    // Refuses a work item of another project before anything is changed.
    let item = item(dir, repo, number)?;
    let set = |fields: Vec<String>| {
        let mut args = vec!["--fields"];
        args.extend(fields.iter().map(String::as_str));
        update(dir, repo, number, &args)
    };
    match action {
        IssueAction::Comment(text) => {
            let call = Wit {
                resource: "comments",
                route: &[format!("workItemId={number}")],
                query: &[
                    "format=markdown".into(),
                    format!("api-version={COMMENTS_VERSION}"),
                ],
                send: Some(("POST", json!({ "text": text }))),
                version: "7.1-preview",
                write: true,
            };
            wit(dir, repo, call).map(drop)
        }
        IssueAction::Edit { title, body } => {
            if title.trim().is_empty() {
                return Err(Error::InvalidInput("empty title".into()));
            }
            let (_title, title) = from_file(title)?;
            let (_body, body) = from_file(body)?;
            let field = body_field(&item["fields"]);
            let described;
            let mut args = vec!["--title", &title];
            if field == DESCRIPTION {
                args.extend(["--description", &body]);
            } else {
                described = format!("{field}={body}");
                args.extend(["--fields", &described]);
            }
            update(dir, repo, number, &args)
        }
        IssueAction::Close | IssueAction::Reopen => {
            let close = matches!(action, IssueAction::Close);
            let kind = opt_str(&item["fields"], "System.WorkItemType");
            let state = state_for(&types(dir, repo)?, &kind, close).ok_or_else(|| {
                unsupported("Azure DevOps names no state for this. Change it on its own page.")
            })?;
            update(dir, repo, number, &["--state", &state])
        }
        IssueAction::SetLabels(labels) => set(fields(Some(labels), None)?),
        IssueAction::SetAssignees(names) => set(fields(None, Some(names))?),
        IssueAction::React { .. } => Err(unsupported(
            "Perihelion does not set reactions on Azure DevOps.",
        )),
    }
}

pub(super) fn create(dir: &Path, repo: &RepoId, issue: &NewIssue) -> Result<IssueInfo> {
    let fields = fields(
        (!issue.labels.is_empty()).then_some(&issue.labels[..]),
        (!issue.assignees.is_empty()).then_some(&issue.assignees[..]),
    )?;
    let types = types(dir, repo)?;
    let names: Vec<String> = types
        .iter()
        .filter(|kind| kind["isDisabled"].as_bool() != Some(true))
        .map(|kind| opt_str(kind, "name"))
        .collect();
    let kind = CREATE_TYPES
        .iter()
        .find_map(|wanted| names.iter().find(|name| name == wanted))
        .or_else(|| names.first())
        .ok_or_else(|| unsupported("The project offers no work item type to file."))?;
    let place = place(repo)?;
    let (_title, title) = from_file(&issue.title)?;
    let (_body, body) = from_file(&issue.body)?;
    let mut args = vec![
        "boards",
        "work-item",
        "create",
        "--detect",
        "false",
        "--organization",
        &place.organization,
        "--project",
        &place.project,
        "--type",
        kind,
        "--title",
        &title,
    ];
    if !issue.body.is_empty() {
        args.extend(["--description", &body]);
    }
    if !fields.is_empty() {
        args.push("--fields");
        args.extend(fields.iter().map(String::as_str));
    }
    let made = az(dir, &args, true)?;
    // The call went out: an answer that cannot be read proves nothing.
    info(repo, &made, &closed_states(&types)).map_err(|error| {
        Error::Unsure(format!(
            "{error} Perihelion couldn't tell whether the work item was filed, so look at \
             Azure DevOps before filing it again."
        ))
    })
}

/// The project's tags, and the people of its teams.
pub(super) fn choices(dir: &Path, repo: &RepoId) -> Result<IssueChoices> {
    let tags = Wit {
        resource: "tags",
        ..Wit::default()
    };
    let labels = entries(&wit(dir, repo, tags)?, "value")
        .map(|tag| opt_str(tag, "name"))
        .collect();
    let place = place(repo)?;
    let team = |command: &'static str, more: &[&str]| {
        let mut args = vec![
            "devops",
            "team",
            command,
            "--detect",
            "false",
            "--organization",
            &place.organization,
            "--project",
            &place.project,
        ];
        args.extend_from_slice(more);
        az(dir, &args, false)
    };
    let mut people: Vec<Person> = Vec::new();
    for one in team("list", &["--top", TEAMS])?
        .as_array()
        .into_iter()
        .flatten()
    {
        let members = team("list-member", &["--team", &opt_str(one, "id")])?;
        for member in members.as_array().into_iter().flatten() {
            let id = opt_str(&member["identity"], "uniqueName");
            if !id.is_empty() && !people.iter().any(|known| known.id == id) {
                people.push(Person {
                    id: id.clone(),
                    name: id,
                });
            }
        }
    }
    Ok(IssueChoices { labels, people })
}

#[cfg(test)]
mod tests;
