//! GitHub without the `gh` program: when it is not installed and a token for the host is at
//! hand (saved in Settings, or a token variable), the `gh` calls Perihelion makes are done
//! here over GitHub's API, and answer as `gh` would. The token goes only to its own host's API,
//! never along a redirect to another host, and into no argument, log or error.

use std::path::Path;

use serde_json::{Map, Value, json};

use crate::git::Git;
use crate::http::{self, Auth, Reply};
use crate::pr::{CliOutput, PrHost, opt_str};
use crate::{Error, RepoId, Result};

const JSON: &str = "application/vnd.github+json";
/// How often one read may be sent on by the server it asked.
const HOPS: usize = 3;
/// shortcut: 100 pages of 100; raise it if a longer list turns up.
const PAGES: usize = 100;

const LABELS: &str = "labels(first:100){pageInfo{hasNextPage endCursor} nodes{name color}}";
const ASSIGNEES: &str = "assignees(first:100){pageInfo{hasNextPage endCursor} nodes{login}}";
const REVIEW_REQUESTS: &str = "reviewRequests(first:100){pageInfo{hasNextPage endCursor} \
    nodes{requestedReviewer{__typename ... on User{login} ... on Bot{login} \
    ... on Mannequin{login} ... on Team{name slug organization{login}}}}}";
const CHECKS: &str = "statusCheckRollup:commits(last:1){nodes{commit{oid statusCheckRollup{\
    contexts(first:100){pageInfo{hasNextPage endCursor} nodes{__typename \
    ... on CheckRun{name status conclusion startedAt completedAt detailsUrl \
    checkSuite{workflowRun{event workflow{name}}}} \
    ... on StatusContext{context state targetUrl createdAt}}}}}}}";
/// The commit [`CHECKS`] are of.
const CHECKED: &str = "/statusCheckRollup/nodes/0/commit/oid";

/// The `--json` fields that are lists: their selection, and where the list is in the answer.
fn listed(field: &str) -> Option<(&'static str, &'static str)> {
    Some(match field {
        "labels" => (LABELS, "/labels"),
        "assignees" => (ASSIGNEES, "/assignees"),
        "reviewRequests" => (REVIEW_REQUESTS, "/reviewRequests"),
        "statusCheckRollup" => (
            CHECKS,
            "/statusCheckRollup/nodes/0/commit/statusCheckRollup/contexts",
        ),
        _ => return None,
    })
}

/// Why a step ended: what `gh` would have printed, or an error of our own.
enum Fail {
    Said(CliOutput),
    Other(Error),
}

impl From<Error> for Fail {
    fn from(error: Error) -> Self {
        Self::Other(error)
    }
}

type Step<T> = std::result::Result<T, Fail>;

fn said(code: i32, stdout: String, stderr: String) -> Fail {
    Fail::Said(CliOutput {
        code: Some(code),
        stdout,
        stderr,
    })
}

fn failed(stderr: impl Into<String>) -> Fail {
    said(1, String::new(), stderr.into())
}

/// A `gh` command there is no API call for here.
fn needs_gh(args: &[String]) -> Fail {
    let command: Vec<&str> = args.iter().take(2).map(String::as_str).collect();
    Fail::Other(Error::InvalidInput(format!(
        "The GitHub CLI (gh) is needed for `gh {}`. Install it and run gh auth login.",
        command.join(" ")
    )))
}

/// One host, with the token that goes there.
struct Client {
    host: String,
    rest: String,
    graphql: String,
    token: String,
}

/// Where `host`'s REST and GraphQL APIs are, as T3 Code has it.
pub(crate) fn api_urls(host: &str) -> (String, String) {
    if let Some(base) = crate::forge::api_base(PrHost::GitHub) {
        let graphql = format!("{base}/graphql");
        return (base, graphql);
    }
    if host == "github.com" || host.ends_with(".ghe.com") {
        let base = format!("https://api.{host}");
        let graphql = format!("{base}/graphql");
        (base, graphql)
    } else {
        (
            format!("https://{host}/api/v3"),
            format!("https://{host}/api/graphql"),
        )
    }
}

/// `https://host:port` of `url`.
fn origin(url: &str) -> &str {
    let start = url.find("://").map_or(0, |at| at + 3);
    let end = url[start..].find('/').map_or(url.len(), |at| start + at);
    &url[..end]
}

impl Client {
    fn new(host: &str, token: String) -> Step<Self> {
        if !crate::gh_auth::is_github_host(host) {
            return Err(failed(format!("`{host}` is not a host name")));
        }
        let (rest, graphql) = api_urls(host);
        Ok(Self {
            host: host.to_owned(),
            rest,
            graphql,
            token,
        })
    }

    /// `text` without the token, should the host quote it.
    fn redacted(&self, text: &str) -> String {
        text.replace(&self.token, "***")
    }

    /// One request to `url`, which is on the host's own API. A redirect on the same server is
    /// followed: by a read, and by a write when it asks for the same request again (307, 308:
    /// the server did nothing yet, as after a repository was renamed). Others are handed back.
    fn send(&self, method: &str, url: &str, accept: &str, body: Option<&str>) -> Step<Reply> {
        let read = method == "GET";
        let mut url = url.to_owned();
        for _ in 0..=HOPS {
            let reply = match http::request(method, &url, Auth::Bearer(&self.token), accept, body)?
            {
                Ok(reply) => reply,
                // Nothing reached the host.
                Err(none) if !none.sent => {
                    return Err(failed(format!(
                        "error connecting to {}: {}",
                        self.host, none.message
                    )));
                }
                Err(none) => return Err(failed(format!("gh: {}", none.message))),
            };
            let location = &reply.location;
            let follow = match reply.status {
                307 | 308 => true,
                301..=303 => read,
                _ => false,
            };
            if follow && !location.is_empty() {
                let next = match location.starts_with('/') && !location.starts_with("//") {
                    true => format!("{}{location}", origin(&url)),
                    false => location.clone(),
                };
                if origin(&next) == origin(&self.rest) {
                    url = next;
                    continue;
                }
            }
            return Ok(reply);
        }
        Err(failed(format!("gh: {} keeps redirecting", self.host)))
    }

    /// Why the host turned a request down, in `gh`'s words.
    fn refusal(&self, reply: &Reply) -> Fail {
        let body: Value = serde_json::from_str(&reply.body).unwrap_or_default();
        let mut message = opt_str(&body, "message");
        for error in body["errors"].as_array().into_iter().flatten() {
            let detail = [opt_str(error, "message"), opt_str(error, "code")]
                .into_iter()
                .find(|detail| !detail.is_empty())
                .or_else(|| error.as_str().map(str::to_owned));
            if let Some(detail) = detail {
                message = format!("{message}: {detail}");
            }
        }
        let status = reply.status;
        // The words the callers know a missing thing by.
        let missing = if status == 404 { "404 Not Found: " } else { "" };
        said(
            1,
            self.redacted(&reply.body),
            format!(
                "gh: {missing}{} (HTTP {status})",
                self.redacted(message.trim())
            ),
        )
    }

    fn ok(&self, reply: Reply) -> Step<Reply> {
        match reply.status {
            200..300 => Ok(reply),
            _ => Err(self.refusal(&reply)),
        }
    }

    fn rest_url(&self, path: &str) -> String {
        format!("{}/{}", self.rest, path.trim_start_matches('/'))
    }

    fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Step<Value> {
        let body = body.map(Value::to_string);
        let reply = self.ok(self.send(method, &self.rest_url(path), JSON, body.as_deref())?)?;
        parse(&reply.body)
    }

    fn get(&self, path: &str) -> Step<Value> {
        self.call("GET", path, None)
    }

    /// The answer's body and whether it holds errors; the body is what `gh api graphql` prints.
    fn graphql_reply(&self, query: &str, variables: &Value) -> Step<String> {
        let body = json!({ "query": query, "variables": variables }).to_string();
        let reply = self.ok(self.send("POST", &self.graphql, JSON, Some(&body))?)?;
        let answer = parse(&reply.body)?;
        let errors: Vec<String> = answer["errors"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|error| opt_str(error, "message"))
            .collect();
        if !errors.is_empty() {
            return Err(said(
                1,
                self.redacted(&reply.body),
                format!("GraphQL: {}", self.redacted(&errors.join(", "))),
            ));
        }
        Ok(reply.body)
    }

    fn graphql(&self, query: &str, variables: &Value) -> Step<Value> {
        Ok(parse(&self.graphql_reply(query, variables)?)?["data"].take())
    }

    /// The login the token is of.
    fn viewer(&self) -> Step<String> {
        Ok(opt_str(&self.get("user")?, "login"))
    }
}

fn parse(body: &str) -> Step<Value> {
    if body.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(body).map_err(|_| failed("gh: the answer is not JSON"))
}

/// The login GitHub says `token` is of, for `host`.
///
/// # Errors
/// When the host turns the token down or cannot be reached. The message never holds the token.
pub(crate) fn login_of(host: &str, token: &str) -> Result<String> {
    let found = Client::new(host, token.to_owned()).and_then(|client| client.viewer());
    match found {
        Ok(login) if !login.is_empty() => Ok(login),
        Ok(_) => Err(Error::InvalidInput(format!("{host} named no account"))),
        Err(Fail::Said(out)) => Err(Error::InvalidInput(out.stderr)),
        Err(Fail::Other(error)) => Err(error),
    }
}

/// The `gh` call with `args` in `dir`, which asks for `server` when the arguments name none.
/// `Ok(None)` when no token for the host is at hand, so that `gh` counts as not installed.
///
/// # Errors
/// When the saved token cannot be read, or `gh` alone can do what is asked.
pub(crate) fn run(
    dir: &Path,
    args: &[String],
    input: Option<&str>,
    server: Option<&str>,
) -> Result<Option<CliOutput>> {
    let target = crate::gh_auth::target(dir, args);
    let host = server
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| target.host.clone());
    let Some(token) = crate::gh_auth::own_token(&host)? else {
        return Ok(None);
    };
    let done = Client::new(&host, token.0).and_then(|client| {
        let call = Call {
            client,
            dir,
            repository: target.repository.clone(),
            args,
            input,
        };
        call.command()
    });
    match done {
        Ok(stdout) => Ok(Some(CliOutput {
            code: Some(0),
            stdout,
            stderr: String::new(),
        })),
        Err(Fail::Said(out)) => Ok(Some(out)),
        Err(Fail::Other(error)) => Err(error),
    }
}

/// The flags of one command: `--name value` and `--name=value` alike.
struct Flags<'a> {
    /// The words that are no flag.
    words: Vec<&'a str>,
    given: Vec<(&'a str, &'a str)>,
    switches: Vec<&'a str>,
}

/// The flags that stand alone; every other one takes a value.
const SWITCHES: [&str; 14] = [
    "--private",
    "--public",
    "--draft",
    "--undo",
    "--disable-auto",
    "--merge",
    "--squash",
    "--rebase",
    "--paginate",
    "--include",
    "--log-failed",
    "--slurp",
    "--yes",
    "--admin",
];

impl<'a> Flags<'a> {
    fn of(args: &'a [String]) -> Self {
        let mut flags = Self {
            words: Vec::new(),
            given: Vec::new(),
            switches: Vec::new(),
        };
        let mut rest = args.iter();
        while let Some(arg) = rest.next() {
            if SWITCHES.contains(&arg.as_str()) {
                flags.switches.push(arg);
            } else if let Some((name, value)) =
                arg.split_once('=').filter(|_| arg.starts_with("--"))
            {
                flags.given.push((name, value));
            } else if arg.len() > 1 && arg.starts_with('-') {
                let value = rest.next().map_or("", String::as_str);
                flags.given.push((arg, value));
            } else {
                flags.words.push(arg);
            }
        }
        flags
    }

    fn value(&self, names: &[&str]) -> Option<&'a str> {
        self.given
            .iter()
            .rev()
            .find(|(name, _)| names.contains(name))
            .map(|(_, value)| *value)
    }

    fn has(&self, switch: &str) -> bool {
        self.switches.contains(&switch)
    }
}

/// One command being answered.
struct Call<'a> {
    client: Client,
    dir: &'a Path,
    /// `owner/name`, as `gh` would pick it.
    repository: Option<String>,
    args: &'a [String],
    input: Option<&'a str>,
}

impl Call<'_> {
    fn command(&self) -> Step<String> {
        let group = self.args.first().map_or("", String::as_str);
        if group == "api" {
            return self.api();
        }
        let verb = self.args.get(1).map_or("", String::as_str);
        let flags = Flags::of(self.args.get(2..).unwrap_or_default());
        match (group, verb) {
            ("pr", "view") => self.view(&flags),
            ("pr", "list") => self.list(&flags),
            ("pr", "checks") => self.checks(),
            ("pr", "create") => self.create(&flags),
            ("pr", "checkout") => self.checkout(&flags),
            ("pr", "comment") => self.comment(&flags),
            ("pr", "diff") => self.diff(&flags),
            ("pr", "merge") => self.merge(&flags),
            ("pr", "ready" | "close" | "reopen" | "revert") => self.change(verb, &flags),
            ("issue", "list") => self.issues(&flags),
            ("repo", "view") => self.repo_view(),
            ("repo", "create") => self.repo_create(&flags),
            ("run", "view") => self.log(&flags),
            _ => Err(needs_gh(self.args)),
        }
    }

    /// The repository's `owner` and `name`.
    fn repo(&self) -> Step<(&str, &str)> {
        self.repository
            .as_deref()
            .and_then(|path| path.split_once('/'))
            .ok_or_else(|| failed("no GitHub remote names a repository here"))
    }

    fn base(&self) -> Step<String> {
        let (owner, name) = self.repo()?;
        Ok(format!("repos/{owner}/{name}"))
    }

    fn number<'f>(&self, flags: &Flags<'f>) -> Step<u64> {
        flags
            .words
            .first()
            .and_then(|word| word.parse().ok())
            .ok_or_else(|| needs_gh(self.args))
    }

    /// `gh api`: `-f` and `-F` are a REST call's body or a GraphQL call's variables.
    fn api(&self) -> Step<String> {
        let (mut method, mut path, mut accept) = (None, None, JSON.to_owned());
        let (mut paginate, mut include) = (false, false);
        let mut fields = Map::new();
        let mut rest = self.args.iter().skip(1);
        while let Some(arg) = rest.next() {
            let mut value = || rest.next().map_or("", String::as_str);
            match arg.as_str() {
                "--hostname" => {
                    value();
                }
                "-X" | "--method" => method = Some(value().to_ascii_uppercase()),
                "-f" | "--raw-field" | "-F" | "--field" => {
                    let typed = matches!(arg.as_str(), "-F" | "--field");
                    let (name, text) =
                        value().split_once('=').ok_or_else(|| needs_gh(self.args))?;
                    let field = if typed {
                        self.typed(text)?
                    } else {
                        Value::String(text.to_owned())
                    };
                    fields.insert(name.to_owned(), field);
                }
                "--input" if value() == "-" => {}
                "-H" | "--header" => {
                    if let Some((name, text)) = value().split_once(':')
                        && name.eq_ignore_ascii_case("accept")
                    {
                        accept = text.trim().to_owned();
                    }
                }
                "--paginate" => paginate = true,
                "--include" => include = true,
                other if other.starts_with('-') || path.is_some() => {
                    return Err(needs_gh(self.args));
                }
                other => path = Some(other.to_owned()),
            }
        }
        let path = path.ok_or_else(|| needs_gh(self.args))?;
        if path == "graphql" {
            let query = fields.remove("query").unwrap_or_default();
            return self
                .client
                .graphql_reply(query.as_str().unwrap_or_default(), &Value::Object(fields));
        }
        let path = match path.contains('{') {
            true => {
                let (owner, name) = self.repo()?;
                path.replace("{owner}", owner).replace("{repo}", name)
            }
            false => path,
        };
        let body = self
            .input
            .map(str::to_owned)
            .or_else(|| (!fields.is_empty()).then(|| Value::Object(fields).to_string()));
        let method = method.unwrap_or_else(|| {
            let default = if body.is_some() { "POST" } else { "GET" };
            default.to_owned()
        });
        let mut url = self.client.rest_url(&path);
        let mut out = Vec::new();
        for _ in 0..PAGES {
            let reply =
                self.client
                    .ok(self.client.send(&method, &url, &accept, body.as_deref())?)?;
            let next = next_page(&reply.link)
                .filter(|next| paginate && origin(next) == origin(&self.client.rest));
            if include {
                out.push(format!(
                    "HTTP/2.0 {}\r\nlink: {}\r\n\r\n{}",
                    reply.status, reply.link, reply.body
                ));
            } else {
                out.push(reply.body);
            }
            match next {
                Some(next) => url = next,
                None => return Ok(out.join("\n")),
            }
        }
        Err(failed("gh: the list goes on for too long"))
    }

    /// A `-F` value: a number, a boolean, the repository's placeholders, or text.
    fn typed(&self, text: &str) -> Step<Value> {
        Ok(match text {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            "null" => Value::Null,
            "{owner}" => Value::String(self.repo()?.0.to_owned()),
            "{repo}" => Value::String(self.repo()?.1.to_owned()),
            text => text
                .parse::<i64>()
                .map_or_else(|_| Value::String(text.to_owned()), Value::from),
        })
    }

    /// The GraphQL selection for the `--json` fields `gh` is asked for.
    fn selection(&self, fields: &[&str]) -> Step<String> {
        let mut out = String::from("id number ");
        for field in fields {
            out.push_str(match *field {
                "number" | "id" => "",
                "title" | "url" | "state" | "isDraft" | "body" | "createdAt" | "updatedAt"
                | "mergedAt" | "closedAt" | "headRefName" | "headRefOid" | "baseRefName"
                | "additions" | "deletions" | "changedFiles" | "reviewDecision" | "mergeable"
                | "mergeStateStatus" | "isCrossRepository" => field,
                "author" => "author{login}",
                "headRepositoryOwner" => "headRepositoryOwner{login}",
                "autoMergeRequest" => "autoMergeRequest{mergeMethod}",
                field => listed(field).ok_or_else(|| needs_gh(self.args))?.0,
            });
            out.push(' ');
        }
        Ok(out)
    }

    /// Reads the further pages of `node`'s lists; `on` is its type. What was not read in full
    /// is an error, so that no check or label is missing without a word.
    fn read_on(&self, node: &mut Value, on: &str, fields: &[&str]) -> Step<()> {
        for (selection, at) in fields.iter().filter_map(|field| listed(field)) {
            let selection = selection.replacen("first:100", "first:100,after:$after", 1);
            let query = format!(
                "query($id:ID!,$after:String){{node(id:$id){{... on {on}{{{selection}}}}}}}"
            );
            for page in 1.. {
                let Some(next) = node
                    .pointer(at)
                    .map(|list| &list["pageInfo"])
                    .filter(|next| next["hasNextPage"] == true)
                else {
                    break;
                };
                if page == PAGES {
                    return Err(failed("gh: the list goes on for too long"));
                }
                let variables = json!({ "id": node["id"], "after": next["endCursor"] });
                let mut more = self.client.graphql(&query, &variables)?["node"].take();
                // Checks of a commit pushed meanwhile are not this one's.
                if at.starts_with("/statusCheckRollup")
                    && more.pointer(CHECKED) != node.pointer(CHECKED)
                {
                    return Err(failed("gh: the pull request changed while it was read"));
                }
                let (Some(more), Some(list)) = (more.pointer_mut(at), node.pointer_mut(at)) else {
                    return Err(failed("gh: the rest of a list could not be read"));
                };
                list["pageInfo"] = more["pageInfo"].take();
                if let (Some(nodes), Some(more)) =
                    (list["nodes"].as_array_mut(), more["nodes"].as_array_mut())
                {
                    nodes.append(more);
                }
            }
        }
        Ok(())
    }

    fn fields<'f>(&self, flags: &Flags<'f>) -> Step<Vec<&'f str>> {
        flags
            .value(&["--json"])
            .map(|fields| fields.split(',').map(str::trim).collect())
            .ok_or_else(|| needs_gh(self.args))
    }

    /// The pull request the selector (a number, a branch, or nothing for the checked-out
    /// branch) names, with `fields` read.
    fn pull(&self, selector: Option<&str>, fields: &[&str]) -> Step<Value> {
        let mut pull = self.find_pull(selector, &self.selection(fields)?)?;
        self.read_on(&mut pull, "PullRequest", fields)?;
        Ok(pull)
    }

    fn find_pull(&self, selector: Option<&str>, selection: &str) -> Step<Value> {
        let (owner, name) = self.repo()?;
        let checked_out = match selector {
            Some(_) => None,
            None => Some(self.current_branch()?),
        };
        // `gh pr checkout` of a fork leaves the branch tracking the pull request's own ref.
        let tracked = checked_out
            .as_deref()
            .map(|branch| self.config(branch, "merge"));
        let number = selector
            .and_then(|word| word.parse::<u64>().ok())
            .or_else(|| {
                tracked
                    .as_deref()?
                    .strip_prefix("refs/pull/")?
                    .strip_suffix("/head")?
                    .parse()
                    .ok()
            });
        if let Some(number) = number {
            let query = format!(
                "query($owner:String!,$name:String!,$number:Int!){{repository(owner:$owner,\
                 name:$name){{pullRequest(number:$number){{{selection}}}}}}}"
            );
            let data = self.client.graphql(
                &query,
                &json!({ "owner": owner, "name": name, "number": number }),
            )?;
            return Ok(data["repository"]["pullRequest"].clone());
        }
        let branch = match (selector, checked_out.as_deref()) {
            (Some(branch), _) => branch.to_owned(),
            (None, Some(branch)) => tracked
                .as_deref()
                .and_then(|merge| merge.strip_prefix("refs/heads/"))
                .unwrap_or(branch)
                .to_owned(),
            (None, None) => return Err(needs_gh(self.args)),
        };
        // Whose branch: the fork's that this one is pushed to, or the repository's own.
        let fork = checked_out
            .as_deref()
            .and_then(|branch| self.push_owner(branch))
            .filter(|of| !of.eq_ignore_ascii_case(owner));
        let query = format!(
            "query($owner:String!,$name:String!,$branch:String!,$after:String){{repository(\
             owner:$owner,name:$name){{pullRequests(headRefName:$branch,first:30,after:$after,\
             orderBy:{{field:CREATED_AT,direction:DESC}}){{pageInfo{{hasNextPage endCursor}} \
             nodes{{{selection} state isCrossRepository \
             ownedBy:headRepositoryOwner{{login}}}}}}}}}}"
        );
        let mut variables = json!({ "owner": owner, "name": name, "branch": branch });
        let mut newest = None;
        // Forks often share a branch's name, so the one asked for may be pages down.
        for _ in 0..PAGES {
            let data = self.client.graphql(&query, &variables)?;
            let found = &data["repository"]["pullRequests"];
            for pull in found["nodes"].as_array().into_iter().flatten() {
                let ours = match &fork {
                    Some(fork) => pull["ownedBy"]["login"]
                        .as_str()
                        .is_some_and(|login| login.eq_ignore_ascii_case(fork)),
                    None => pull["isCrossRepository"] != true,
                };
                if ours && pull["state"] == "OPEN" {
                    return Ok(pull.clone());
                }
                if ours && newest.is_none() {
                    newest = Some(pull.clone());
                }
            }
            if found["pageInfo"]["hasNextPage"] != true {
                return newest.ok_or_else(|| {
                    failed(format!("no pull requests found for branch \"{branch}\""))
                });
            }
            variables["after"] = found["pageInfo"]["endCursor"].clone();
        }
        Err(failed("gh: the list goes on for too long"))
    }

    fn current_branch(&self) -> Step<String> {
        crate::git::head_branch(self.dir)?.ok_or_else(|| failed("could not determine the branch"))
    }

    fn config(&self, branch: &str, key: &str) -> String {
        Git::new(self.dir, ["config", "--get"])
            .arg(format!("branch.{branch}.{key}"))
            .allow_exit(1)
            .run()
            .map(|out| out.text())
            .unwrap_or_default()
    }

    /// The owner of the repository `branch` is pushed to.
    fn push_owner(&self, branch: &str) -> Option<String> {
        let remote = [
            self.config(branch, "pushRemote"),
            self.config(branch, "remote"),
        ]
        .into_iter()
        .find(|remote| !remote.is_empty())
        .unwrap_or_else(|| "origin".to_owned());
        let named = Git::new(self.dir, ["remote", "get-url", "--push", "--"])
            .arg(&remote)
            .run()
            .ok()
            .map(|out| out.text());
        let (host, path) = crate::items::web_address(named.as_deref().unwrap_or(&remote))?;
        // An address in place of a remote's name counts only if it is of this host.
        if named.is_none() && !host.eq_ignore_ascii_case(&self.client.host) {
            return None;
        }
        path.split_once('/').map(|(owner, _)| owner.to_owned())
    }

    fn view(&self, flags: &Flags<'_>) -> Step<String> {
        let fields = self.fields(flags)?;
        let selector = flags.words.first().copied();
        let pull = self.pull(selector, &fields)?;
        Ok(shaped(&pull, &fields).to_string())
    }

    fn list(&self, flags: &Flags<'_>) -> Step<String> {
        let fields = self.fields(flags)?;
        let selection = self.selection(&fields)?;
        let (owner, name) = self.repo()?;
        let state = flags.value(&["--state"]).unwrap_or("open");
        let limit = limit(flags);
        let search = flags.value(&["--search"]).unwrap_or_default();
        let mut nodes = if search.is_empty() {
            let states = match state {
                "closed" => json!(["CLOSED", "MERGED"]),
                "merged" => json!(["MERGED"]),
                "all" => json!(["OPEN", "CLOSED", "MERGED"]),
                _ => json!(["OPEN"]),
            };
            let query = format!(
                "query($owner:String!,$name:String!,$states:[PullRequestState!],$count:Int!,\
                 $after:String){{repository(owner:$owner,name:$name){{found:pullRequests(\
                 states:$states,first:$count,after:$after,orderBy:{{field:CREATED_AT,\
                 direction:DESC}}){{pageInfo{{hasNextPage endCursor}} nodes{{{selection}}}}}}}}}"
            );
            let variables = json!({ "owner": owner, "name": name, "states": states });
            self.all(&query, variables, "/repository/found", limit)?
        } else {
            let state = match state {
                "closed" => " is:closed",
                "merged" => " is:merged",
                "all" => "",
                _ => " is:open",
            };
            let found = format!("repo:{owner}/{name} is:pr{state} {search}");
            self.search(&found, "PullRequest", &selection, limit)?
        };
        self.rows(&mut nodes, "PullRequest", &fields)
    }

    /// The `--json` rows of `nodes`, each with its lists read to their end.
    fn rows(&self, nodes: &mut [Value], on: &str, fields: &[&str]) -> Step<String> {
        for node in nodes.iter_mut() {
            self.read_on(node, on, fields)?;
        }
        Ok(Value::Array(nodes.iter().map(|node| shaped(node, fields)).collect()).to_string())
    }

    /// The nodes of the connection at `at` of `query`, at most `limit`.
    fn all(&self, query: &str, mut variables: Value, at: &str, limit: usize) -> Step<Vec<Value>> {
        let mut nodes: Vec<Value> = Vec::new();
        for _ in 0..PAGES {
            variables["count"] = json!((limit - nodes.len()).min(100));
            let data = self.client.graphql(query, &variables)?;
            let found = data.pointer(at).cloned().unwrap_or_default();
            nodes.extend(found["nodes"].as_array().into_iter().flatten().cloned());
            let next = &found["pageInfo"];
            if nodes.len() >= limit || next["hasNextPage"] != true {
                break;
            }
            variables["after"] = next["endCursor"].clone();
        }
        nodes.truncate(limit);
        Ok(nodes)
    }

    fn search(&self, found: &str, on: &str, selection: &str, limit: usize) -> Step<Vec<Value>> {
        let query = format!(
            "query($found:String!,$count:Int!,$after:String){{found:search(query:$found,\
             type:ISSUE,first:$count,after:$after){{pageInfo{{hasNextPage endCursor}} \
             nodes{{... on {on}{{{selection}}}}}}}}}"
        );
        self.all(&query, json!({ "found": found }), "/found", limit)
    }

    fn issues(&self, flags: &Flags<'_>) -> Step<String> {
        let fields = self.fields(flags)?;
        let (owner, name) = self.repo()?;
        let mut found = format!("repo:{owner}/{name} is:issue");
        match flags.value(&["--state"]).unwrap_or("open") {
            "all" => {}
            state => found.push_str(&format!(" state:{state}")),
        }
        for (flag, qualifier) in [
            ("--assignee", "assignee"),
            ("--author", "author"),
            ("--mention", "mentions"),
        ] {
            if let Some(who) = flags.value(&[flag]) {
                // Quoted, so a name never reads as another qualifier.
                let who = who.replace(['\\', '"'], "");
                found.push_str(&format!(" {qualifier}:\"{who}\""));
            }
        }
        // `author:"@me"` is read as `@me` all the same.
        found.push_str(&format!(
            " {}",
            flags.value(&["--search"]).unwrap_or_default()
        ));
        let found = found.replace("\"@me\"", "@me");
        let mut nodes = self.search(&found, "Issue", &self.selection(&fields)?, limit(flags))?;
        self.rows(&mut nodes, "Issue", &fields)
    }

    fn checks(&self) -> Step<String> {
        let pull = self.pull(None, &["statusCheckRollup"])?;
        let shaped = shaped(&pull, &["statusCheckRollup"]);
        // Of the runs of one workflow's job for one event, the latest counts, as in `gh`.
        let mut latest: Vec<(String, String, Value)> = Vec::new();
        for check in shaped["statusCheckRollup"].as_array().into_iter().flatten() {
            let (name, state, link) = if check["__typename"] == "StatusContext" {
                (
                    opt_str(check, "context"),
                    opt_str(check, "state"),
                    opt_str(check, "targetUrl"),
                )
            } else {
                let state = match opt_str(check, "status").as_str() {
                    "COMPLETED" => opt_str(check, "conclusion"),
                    status => status.to_owned(),
                };
                (opt_str(check, "name"), state, opt_str(check, "detailsUrl"))
            };
            let key = format!(
                "{}\n{}\n{}\n{name}",
                opt_str(check, "__typename"),
                opt_str(check, "workflowName"),
                opt_str(&check["checkSuite"]["workflowRun"], "event"),
            );
            // One that has no start yet is the newest: it counts, not the run before it.
            let started = Some(opt_str(check, "startedAt")).filter(|at| !at.is_empty());
            let started = started.unwrap_or_else(|| "~".to_owned());
            let row = json!({ "name": name, "state": state, "link": link });
            match latest.iter_mut().find(|(of, _, _)| *of == key) {
                Some(kept) if kept.1 < started => *kept = (key, started, row),
                Some(_) => {}
                None => latest.push((key, started, row)),
            }
        }
        if latest.is_empty() {
            return Err(failed("no checks reported on this branch"));
        }
        Ok(Value::Array(latest.into_iter().map(|(_, _, row)| row).collect()).to_string())
    }

    fn create(&self, flags: &Flags<'_>) -> Step<String> {
        let (owner, _) = self.repo()?;
        let base_path = self.base()?;
        let branch = self.current_branch().ok();
        let head = match flags.value(&["--head", "-H"]) {
            Some(head) => head.to_owned(),
            None => {
                let branch = branch.clone().ok_or_else(|| failed("HEAD is detached"))?;
                match self.push_owner(&branch) {
                    Some(of) if !of.eq_ignore_ascii_case(owner) => format!("{of}:{branch}"),
                    _ => branch,
                }
            }
        };
        let chosen = flags
            .value(&["--base", "-B"])
            .map(str::to_owned)
            .or_else(|| {
                Some(self.config(branch.as_deref()?, "gh-merge-base"))
                    .filter(|base| !base.is_empty())
            });
        let base = match chosen {
            Some(base) => base,
            None => opt_str(&self.client.get(&base_path)?, "default_branch"),
        };
        let body = json!({
            "title": flags.value(&["--title", "-t"]).unwrap_or_default(),
            "body": flags.value(&["--body", "-b"]).unwrap_or_default(),
            "head": head,
            "base": base,
            "draft": flags.has("--draft"),
        });
        let made = self
            .client
            .call("POST", &format!("{base_path}/pulls"), Some(&body))?;
        Ok(opt_str(&made, "html_url"))
    }

    fn checkout(&self, flags: &Flags<'_>) -> Step<String> {
        let number = self.number(flags)?;
        let (owner, name) = self.repo()?;
        let pull = self
            .client
            .get(&format!("repos/{owner}/{name}/pulls/{number}"))?;
        let branch = opt_str(&pull["head"], "ref");
        if branch.is_empty() {
            return Err(failed("GitHub did not name the pull request's branch"));
        }
        let own = pull["head"]["repo"]["full_name"]
            .as_str()
            .is_some_and(|full| full.eq_ignore_ascii_case(&format!("{owner}/{name}")));
        let repo = RepoId {
            host: PrHost::GitHub,
            domain: self.client.host.clone(),
            path: format!("{owner}/{name}"),
        };
        let local = format!("pulls/{number}");
        // Also when an earlier try switched to the branch and then failed.
        let merge = self.config(&local, "merge");
        let unset = !own && (merge.is_empty() || merge == format!("refs/pull/{number}/head"));
        let done = crate::pr_checkout::switch_to(self.dir, &repo, number, &branch, !own, || {
            Ok((None, format!("refs/pull/{number}/head")))
        })?;
        if unset
            && pull["maintainer_can_modify"] == true
            && let Some(fork) = pull["head"]["repo"]["full_name"].as_str()
        {
            crate::pr_checkout::push_to_fork(self.dir, &repo, &local, fork, &branch)?;
        }
        Ok(done)
    }

    fn comment(&self, flags: &Flags<'_>) -> Step<String> {
        let number = self.number(flags)?;
        let body = match flags.value(&["--body-file", "-F"]) {
            Some("-") => self.input.unwrap_or_default(),
            _ => return Err(needs_gh(self.args)),
        };
        let path = format!("{}/issues/{number}/comments", self.base()?);
        let made = self
            .client
            .call("POST", &path, Some(&json!({ "body": body })))?;
        Ok(opt_str(&made, "html_url"))
    }

    fn diff(&self, flags: &Flags<'_>) -> Step<String> {
        let number = self.number(flags)?;
        let url = self
            .client
            .rest_url(&format!("{}/pulls/{number}", self.base()?));
        let reply = self.client.ok(self.client.send(
            "GET",
            &url,
            "application/vnd.github.diff",
            None,
        )?)?;
        Ok(reply.body)
    }

    /// The node id of pull request `number`.
    fn id_of(&self, number: u64) -> Step<String> {
        let pull = self
            .client
            .get(&format!("{}/pulls/{number}", self.base()?))?;
        Ok(opt_str(&pull, "node_id"))
    }

    /// Runs the mutation `name`, which takes the pull request's id and nothing else.
    fn mutate(&self, name: &str, key: &str, number: u64, answer: &str) -> Step<Value> {
        let query = format!("mutation($id:ID!){{{name}(input:{{{key}:$id}}){{{answer}}}}}");
        let id = self.id_of(number)?;
        self.client.graphql(&query, &json!({ "id": id }))
    }

    fn merge(&self, flags: &Flags<'_>) -> Step<String> {
        let number = self.number(flags)?;
        if flags.has("--disable-auto") {
            self.mutate(
                "disablePullRequestAutoMerge",
                "pullRequestId",
                number,
                "clientMutationId",
            )?;
            return Ok(String::new());
        }
        let method = ["merge", "squash", "rebase"]
            .into_iter()
            .find(|method| flags.has(&format!("--{method}")))
            .ok_or_else(|| needs_gh(self.args))?;
        let mut body = json!({ "merge_method": method });
        let head = flags.value(&["--match-head-commit"]);
        if let Some(head) = head {
            body["sha"] = json!(head);
        }
        if flags.value(&["--body-file"]) == Some("-") && method != "rebase" {
            body["commit_message"] = json!(self.input.unwrap_or_default());
        }
        let path = format!("{}/pulls/{number}/merge", self.base()?);
        match self.client.call("PUT", &path, Some(&body)) {
            Ok(_) => Ok(String::new()),
            // A branch with a merge queue takes a pull request into it instead.
            Err(Fail::Said(out)) if out.stderr.to_ascii_lowercase().contains("merge queue") => {
                let id = self.id_of(number)?;
                self.client.graphql(
                    "mutation($id:ID!,$head:GitObjectID){enqueuePullRequest(input:{\
                     pullRequestId:$id,expectedHeadOid:$head}){clientMutationId}}",
                    &json!({ "id": id, "head": head }),
                )?;
                Ok(String::new())
            }
            Err(other) => Err(other),
        }
    }

    /// `ready`, `close`, `reopen` and `revert`.
    fn change(&self, verb: &str, flags: &Flags<'_>) -> Step<String> {
        let number = self.number(flags)?;
        match verb {
            "ready" => {
                let name = match flags.has("--undo") {
                    true => "convertPullRequestToDraft",
                    false => "markPullRequestReadyForReview",
                };
                self.mutate(name, "pullRequestId", number, "clientMutationId")?;
                Ok(String::new())
            }
            "revert" => {
                let answer = self.mutate(
                    "revertPullRequest",
                    "pullRequestId",
                    number,
                    "revertPullRequest{url}",
                )?;
                Ok(opt_str(
                    &answer["revertPullRequest"]["revertPullRequest"],
                    "url",
                ))
            }
            _ => {
                let state = if verb == "close" { "closed" } else { "open" };
                let path = format!("{}/pulls/{number}", self.base()?);
                self.client
                    .call("PATCH", &path, Some(&json!({ "state": state })))?;
                Ok(String::new())
            }
        }
    }

    fn repo_view(&self) -> Step<String> {
        let repo = self.client.get(&self.base()?)?;
        Ok(json!({ "url": opt_str(&repo, "html_url") }).to_string())
    }

    /// `gh repo create name --private|--public --source=. --remote=…`.
    fn repo_create(&self, flags: &Flags<'_>) -> Step<String> {
        let name = flags.words.first().ok_or_else(|| needs_gh(self.args))?;
        let (owner, name) = match name.split_once('/') {
            Some((owner, name)) => (Some(owner), name),
            None => (None, *name),
        };
        let path = match owner {
            Some(owner) if !owner.eq_ignore_ascii_case(&self.client.viewer()?) => {
                format!("orgs/{}/repos", crate::pr_actions::encode(owner))
            }
            _ => "user/repos".to_owned(),
        };
        let body = json!({ "name": name, "private": flags.has("--private") });
        let made = self.client.call("POST", &path, Some(&body))?;
        let url = opt_str(&made, "html_url");
        if let Some(remote) = flags.value(&["--remote"]) {
            Git::new(self.dir, ["remote", "add", "--"])
                .arg(remote)
                .arg(opt_str(&made, "clone_url"))
                .run()
                .map_err(|error| {
                    failed(format!(
                        "{url} was made, but the remote could not be added: {error}"
                    ))
                })?;
        }
        Ok(url)
    }

    /// The log of one job, or of each failed job of a run.
    ///
    /// shortcut: the whole job's log, where `gh` cuts to the failed steps; its end is what is
    /// kept. Read the steps' own times if that shows too little.
    fn log(&self, flags: &Flags<'_>) -> Step<String> {
        let base = self.base()?;
        if let Some(job) = flags.value(&["--job", "-j"]) {
            let job: u64 = job.parse().map_err(|_| needs_gh(self.args))?;
            return self.job_log(&base, job);
        }
        let run = self.number(flags)?;
        let mut jobs = Vec::new();
        for page in 1.. {
            let found = self.client.get(&format!(
                "{base}/actions/runs/{run}/jobs?filter=latest&per_page=100&page={page}"
            ))?;
            let found = found["jobs"].as_array().cloned().unwrap_or_default();
            let full = found.len() == 100;
            jobs.extend(found);
            if !full {
                break;
            }
            if page == PAGES {
                return Err(failed("gh: the list goes on for too long"));
            }
        }
        let mut logs = Vec::new();
        for job in jobs {
            let failed = matches!(
                job["conclusion"].as_str(),
                Some("failure" | "timed_out" | "startup_failure")
            );
            if let Some(id) = job["id"].as_u64().filter(|_| failed) {
                logs.push(self.job_log(&base, id)?);
            }
        }
        Ok(logs.join("\n"))
    }

    fn job_log(&self, base: &str, job: u64) -> Step<String> {
        let url = self
            .client
            .rest_url(&format!("{base}/actions/jobs/{job}/logs"));
        let reply = self.client.send("GET", &url, JSON, None)?;
        if !matches!(reply.status, 301 | 302 | 303 | 307 | 308) {
            return Ok(self.client.ok(reply)?.body);
        }
        // The log is kept elsewhere, behind an address that signs itself: no token goes there.
        match http::request_signed(&reply.location, &self.client.rest)? {
            Ok(log) if (200..300).contains(&log.status) => Ok(log.body),
            Ok(log) => Err(failed(format!(
                "gh: the log could not be read (HTTP {})",
                log.status
            ))),
            Err(none) => Err(failed(format!("gh: {}", none.message))),
        }
    }
}

fn limit(flags: &Flags<'_>) -> usize {
    flags
        .value(&["--limit"])
        .and_then(|limit| limit.parse().ok())
        .unwrap_or(30)
}

/// The address of the next page a `Link` header names.
fn next_page(link: &str) -> Option<String> {
    link.split(',')
        .find(|part| part.contains("rel=\"next\""))
        .and_then(|part| Some(part.split_once('<')?.1.split_once('>')?.0.to_owned()))
}

/// A GraphQL node as `gh --json` prints it: lists without their `nodes`, checks in one list.
fn shaped(node: &Value, fields: &[&str]) -> Value {
    let nodes = |of: &Value| of["nodes"].as_array().cloned().unwrap_or_default();
    let mut out = Map::new();
    for &field in fields {
        let value = &node[field];
        let value = match field {
            "labels" | "assignees" => Value::Array(nodes(value)),
            "reviewRequests" => nodes(value)
                .into_iter()
                .filter_map(|request| {
                    let mut who = request["requestedReviewer"].as_object()?.clone();
                    if let Some(org) = who.remove("organization") {
                        let slug = format!(
                            "{}/{}",
                            opt_str(&org, "login"),
                            who["slug"].as_str().unwrap_or_default()
                        );
                        who.insert("slug".into(), slug.into());
                    }
                    Some(Value::Object(who))
                })
                .collect(),
            "statusCheckRollup" => nodes(value)
                .iter()
                .flat_map(|head| nodes(&head["commit"]["statusCheckRollup"]["contexts"]))
                .map(|mut check| {
                    if check["__typename"] == "CheckRun" {
                        let workflow = check["checkSuite"]["workflowRun"]["workflow"]["name"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned();
                        check["workflowName"] = workflow.into();
                    } else {
                        check["startedAt"] = check["createdAt"].clone();
                    }
                    check
                })
                .collect(),
            _ => value.clone(),
        };
        out.insert(field.to_owned(), value);
    }
    Value::Object(out)
}

#[cfg(all(test, unix))]
#[path = "gh_api/tests.rs"]
mod tests;
