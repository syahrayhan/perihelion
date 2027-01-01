use std::collections::BTreeSet;
use std::sync::Arc;

use super::*;
use crate::fake_server::{Got, in_child, serve};

const TOKEN: &str = "ghp_saved_secret";

/// A checkout of `github.com/o/r` on the branch `feat`, with a token saved for the host and
/// GitHub's API at `api`.
fn signed_in(home: &Path, api: &str) -> std::path::PathBuf {
    let work = home.join("work");
    std::fs::create_dir(&work).unwrap();
    for args in [
        &["init", "-q", "-b", "feat"][..],
        &["commit", "-q", "--allow-empty", "-m", "first"],
        &["remote", "add", "origin", "https://github.com/o/r.git"],
    ] {
        Git::new(&work, args.iter().copied())
            .config("user.name=t")
            .config("user.email=t@example.com")
            .run()
            .unwrap();
    }
    crate::set_source_hosts(Some(crate::SourceHosts {
        tokens: crate::HostTokens {
            read: None,
            apis: vec![(PrHost::GitHub, format!("http://{api}"))],
        },
        ..Default::default()
    }));
    crate::set_gh_accounts(Some(crate::GhAccounts {
        hosts: Default::default(),
        saved: BTreeSet::from(["github.com".to_owned()]),
        read_token: Arc::new(|_| Ok(Some(TOKEN.to_owned()))),
    }));
    work
}

fn ok(body: Value) -> (u16, String, String) {
    (200, String::new(), body.to_string())
}

fn args(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| word.to_string()).collect()
}

fn lines(got: &[Got]) -> Vec<&str> {
    got.iter().map(|got| got.line.as_str()).collect()
}

fn pull_node() -> Value {
    json!({
        "number": 7, "title": "T", "url": "https://github.com/o/r/pull/7", "state": "OPEN",
        "isDraft": false, "headRefName": "feat", "baseRefName": "main", "headRefOid": "abc1234",
        "mergedAt": null, "closedAt": null, "isCrossRepository": false,
        "mergeable": "MERGEABLE", "reviewDecision": "APPROVED",
        "author": {"login": "ana"}, "labels": {"nodes": [{"name": "bug", "color": "f00"}]},
        "reviewRequests": {"nodes": [{"requestedReviewer":
            {"__typename": "Team", "slug": "core", "organization": {"login": "o"}}}]},
        "statusCheckRollup": {"nodes": [{"commit": {"statusCheckRollup": {"contexts": {"nodes": [
            {"__typename": "CheckRun", "name": "ci", "status": "COMPLETED", "conclusion": "FAILURE",
             "startedAt": "2026-01-01T00:00:00Z",
             "detailsUrl": "https://github.com/o/r/actions/runs/1/job/5",
             "checkSuite": {"workflowRun": {"workflow": {"name": "Tests"}}}},
            {"__typename": "StatusContext", "context": "lint", "state": "SUCCESS",
             "targetUrl": "https://ci.example/1", "createdAt": "2026-01-01T00:00:00Z"}
        ]}}}}]},
        "additions": 3, "deletions": 1, "createdAt": "c", "updatedAt": "u"
    })
}

#[test]
fn without_gh_the_pull_requests_of_a_branch_are_read_with_the_saved_token() {
    let name =
        "gh_api::tests::without_gh_the_pull_requests_of_a_branch_are_read_with_the_saved_token";
    let Some(home) = in_child(name, &[]) else {
        return;
    };
    let (api, got) = serve(|line| match line {
        "POST /graphql" => ok(json!({"data": {"repository": {
            "pullRequests": {"nodes": [pull_node()]},
            "found": {"pageInfo": {"hasNextPage": false}, "nodes": [pull_node()]},
        }}})),
        _ => (404, String::new(), r#"{"message":"Not Found"}"#.to_owned()),
    });
    let work = signed_in(&home, &api);

    let pr = crate::current_pr(&work).unwrap().unwrap();
    assert_eq!((pr.number, pr.head_sha.as_str()), (7, "abc1234"));
    let checks = crate::pr_checks(&work).unwrap();
    let named: Vec<(&str, &str)> = checks
        .iter()
        .map(|check| (check.name.as_str(), check.state.as_str()))
        .collect();
    assert_eq!(named, [("ci", "FAILURE"), ("lint", "SUCCESS")]);

    let repo = crate::repo_of_remote("https://github.com/o/r.git").unwrap();
    let rows = crate::list_pr_rows(&work, &repo, "closed", "", 50, false).unwrap();
    assert_eq!(rows[0].author, "ana");
    assert_eq!(rows[0].labels, [("bug".to_owned(), "f00".to_owned())]);
    assert_eq!(rows[0].review_requests, ["o/core"]);

    let got = got.lock().unwrap();
    assert!(got.iter().all(|got| got.auth == format!("Bearer {TOKEN}")));
    let sent: Value = serde_json::from_str(&got.last().unwrap().body).unwrap();
    assert_eq!(sent["variables"]["states"], json!(["CLOSED", "MERGED"]));
    assert_eq!(sent["variables"]["count"], 50);
}

#[test]
fn without_gh_a_pull_request_is_opened_merged_and_refused_in_ghs_words() {
    let name = "gh_api::tests::without_gh_a_pull_request_is_opened_merged_and_refused_in_ghs_words";
    let Some(home) = in_child(name, &[]) else {
        return;
    };
    let (api, got) = serve(|line| match line {
        "GET /repos/o/r" => ok(json!({"default_branch": "main"})),
        "POST /repos/o/r/pulls" => ok(json!({"html_url": "https://github.com/o/r/pull/9"})),
        "PUT /repos/o/r/pulls/9/merge" => (
            405,
            String::new(),
            r#"{"message":"Changes must be made through the merge queue"}"#.to_owned(),
        ),
        "GET /repos/o/r/pulls/9" => ok(json!({"node_id": "PR_9"})),
        "POST /graphql" => ok(json!({"data": {}})),
        "PATCH /repos/o/r/pulls/9" => (
            422,
            String::new(),
            format!(r#"{{"message":"Validation Failed {TOKEN}","errors":[{{"code":"custom"}}]}}"#),
        ),
        "GET /repos/o/r/pulls/404" => (404, String::new(), r#"{"message":"Not Found"}"#.to_owned()),
        "PATCH /repos/o/r/issues/1" => (502, String::new(), String::new()),
        _ => (0, String::new(), String::new()),
    });
    let work = signed_in(&home, &api);

    let url = crate::create_pr_into(&work, None, "Title", "Body", true).unwrap();
    assert_eq!(url, "https://github.com/o/r/pull/9");
    {
        let got = got.lock().unwrap();
        let sent: Value = serde_json::from_str(&got[1].body).unwrap();
        assert_eq!(
            sent,
            json!({"title": "Title", "body": "Body", "head": "feat", "base": "main", "draft": true})
        );
    }

    let run = |words: &[&str]| {
        super::run(&work, &args(words), None, None)
            .unwrap()
            .unwrap()
    };
    let slug = "github.com/o/r";
    let merged = run(&[
        "pr",
        "merge",
        "9",
        "-R",
        slug,
        "--squash",
        "--match-head-commit",
        "abc1234",
    ]);
    assert_eq!(merged.code, Some(0), "{}", merged.stderr);
    let queued: Value = serde_json::from_str(&got.lock().unwrap().last().unwrap().body).unwrap();
    assert!(
        queued["query"]
            .as_str()
            .unwrap()
            .contains("enqueuePullRequest")
    );
    assert_eq!(
        queued["variables"],
        json!({"id": "PR_9", "head": "abc1234"})
    );

    // What the host turns down is said without the token.
    let closed = run(&["pr", "close", "9", "-R", slug]);
    assert_eq!(closed.code, Some(1));
    assert_eq!(
        closed.stderr,
        "gh: Validation Failed ***: custom (HTTP 422)"
    );
    let missing = run(&["api", "--hostname", "github.com", "repos/o/r/pulls/404"]);
    assert_eq!(missing.stderr, "gh: 404 Not Found: Not Found (HTTP 404)");

    // A write whose answer is lost is not known to have failed.
    let write = |number: &str| {
        let call = crate::pr_actions::CliCall::api(
            &crate::repo_of_remote("https://github.com/o/r.git").unwrap(),
            "PATCH",
            &format!("repos/o/r/issues/{number}"),
            Some(json!({"state": "closed"})),
        );
        crate::pr_actions::run_call(&work, &call)
            .map(drop)
            .unwrap_err()
    };
    assert!(write("1").unsure());
    assert!(write("2").unsure());

    // Nothing is made up for a command there is no call for.
    let Err(error) = super::run(&work, &args(&["pr", "lock", "9"]), None, None) else {
        panic!("`gh pr lock` has no call");
    };
    assert!(
        error
            .to_string()
            .contains("(gh) is needed for `gh pr lock`"),
        "{error}"
    );
}

#[test]
fn without_gh_the_token_goes_along_no_redirect_to_another_server() {
    let name = "gh_api::tests::without_gh_the_token_goes_along_no_redirect_to_another_server";
    let Some(home) = in_child(name, &[]) else {
        return;
    };
    let (elsewhere, there) = serve(|line| match line {
        "GET /blob" => (
            200,
            String::new(),
            "2026-01-01T00:00:00.0000000Z boom\n".to_owned(),
        ),
        _ => ok(json!({})),
    });
    let (api, got) = serve(move |line| match line {
        "GET /repos/o/r/actions/jobs/5/logs" => (
            302,
            format!("Location: http://{elsewhere}/blob\r\n"),
            String::new(),
        ),
        "GET /repos/o/r" => (
            301,
            format!("Location: http://{elsewhere}/repos/o/r\r\n"),
            String::new(),
        ),
        "GET /repos/o/r/pulls/1/files?per_page=100" => (
            200,
            "Link: </never>; rel=\"prev\"\r\n".to_owned(),
            "[1]".to_owned(),
        ),
        _ => (404, String::new(), "{}".to_owned()),
    });
    let work = signed_in(&home, &api);

    let check = crate::PrCheck {
        name: "ci".to_owned(),
        state: "FAILURE".to_owned(),
        link: Some("https://github.com/o/r/actions/runs/1/job/5".to_owned()),
    };
    let logs = crate::failed_check_logs(&work, None, &[check], 4000);
    assert_eq!(logs, "=== ci (FAILURE) ===\nboom");

    let moved = super::run(
        &work,
        &args(&["api", "--hostname", "github.com", "repos/o/r"]),
        None,
        None,
    )
    .unwrap()
    .unwrap();
    assert!(moved.stderr.contains("HTTP 301"), "{}", moved.stderr);

    let listed = super::run(
        &work,
        &args(&[
            "api",
            "--hostname",
            "github.com",
            "--paginate",
            "repos/o/r/pulls/1/files?per_page=100",
        ]),
        None,
        None,
    )
    .unwrap()
    .unwrap();
    assert_eq!(listed.stdout, "[1]");

    let there = there.lock().unwrap();
    assert_eq!(lines(&there), ["GET /blob"]);
    assert_eq!(there[0].auth, "");
    assert!(got.lock().unwrap().iter().all(|got| !got.auth.is_empty()));
}

#[test]
fn without_gh_or_a_token_gh_is_still_not_installed_and_a_token_signs_in() {
    let name =
        "gh_api::tests::without_gh_or_a_token_gh_is_still_not_installed_and_a_token_signs_in";
    let Some(home) = in_child(name, &[]) else {
        return;
    };
    let (api, _) = serve(|line| match line {
        "GET /user" => ok(json!({"login": "ana"})),
        _ => (404, String::new(), "{}".to_owned()),
    });
    let work = signed_in(&home, &api);

    // A token saved in Settings signs in, and is offered as no `gh` login.
    let logins = crate::gh_logins().unwrap().unwrap();
    let found: Vec<_> = logins
        .iter()
        .map(|l| (l.host.as_str(), l.login.as_str(), l.variable.is_some()))
        .collect();
    assert_eq!(found, [("github.com", "ana", true)]);
    assert_eq!(
        crate::host_sign_in(PrHost::GitHub),
        crate::HostSignIn::SignedIn(vec!["ana on github.com".to_owned()])
    );
    assert_eq!(
        crate::check_github_token("github.com", TOKEN).unwrap(),
        "ana"
    );

    crate::set_gh_accounts(None);
    assert!(crate::gh_logins().unwrap().is_none());
    assert_eq!(
        crate::host_sign_in(PrHost::GitHub),
        crate::HostSignIn::Missing
    );
    assert!(
        super::run(&work, &args(&["pr", "view"]), None, None)
            .unwrap()
            .is_none()
    );
    assert!(crate::pr_checks(&work).unwrap().is_empty());
}

#[test]
fn without_gh_issues_a_diff_a_comment_and_a_new_repository_are_asked_of_the_api() {
    let name = "gh_api::tests::without_gh_issues_a_diff_a_comment_and_a_new_repository_are_asked_of_the_api";
    let Some(home) = in_child(name, &[]) else {
        return;
    };
    let (api, got) = serve(|line| match line {
        "POST /graphql" => ok(json!({"data": {"found": {
            "pageInfo": {"hasNextPage": false},
            "nodes": [{"number": 3, "title": "Broken", "url": "https://github.com/o/r/issues/3",
                       "body": "b", "state": "OPEN", "labels": {"nodes": []},
                       "author": {"login": "ana"}, "assignees": {"nodes": [{"login": "bo"}]},
                       "createdAt": "c", "updatedAt": "u"}]}}})),
        "GET /repos/o/r/pulls/7" => (200, String::new(), "diff --git a/x b/x\n".to_owned()),
        "POST /repos/o/r/issues/7/comments" => {
            ok(json!({"html_url": "https://github.com/o/r/pull/7#c1"}))
        }
        "GET /user" => ok(json!({"login": "ana"})),
        "POST /orgs/acme/repos" => ok(json!({
            "html_url": "https://github.com/acme/new",
            "clone_url": "https://github.com/acme/new.git"
        })),
        _ => (404, String::new(), "{}".to_owned()),
    });
    let work = signed_in(&home, &api);

    let repo = crate::repo_of_remote("https://github.com/o/r.git").unwrap();
    let filter = crate::IssueFilter::default();
    let issues =
        crate::list_issues_in(&work, &repo, crate::IssueState::Open, "crash", &filter, 20).unwrap();
    assert_eq!((issues.len(), issues[0].number), (1, 3));
    {
        let got = got.lock().unwrap();
        let sent: Value = serde_json::from_str(&got[0].body).unwrap();
        let found = sent["variables"]["found"].as_str().unwrap();
        assert!(
            found.starts_with("repo:o/r is:issue state:open crash"),
            "{found}"
        );
    }

    let run = |words: &[&str], input: Option<&str>| {
        let out = super::run(&work, &args(words), input, None)
            .unwrap()
            .unwrap();
        assert_eq!(out.code, Some(0), "{}", out.stderr);
        out.stdout
    };
    let slug = "github.com/o/r";
    assert_eq!(
        run(&["pr", "diff", "7", "-R", slug, "--color", "never"], None),
        "diff --git a/x b/x\n"
    );
    run(
        &["pr", "comment", "7", "-R", slug, "--body-file", "-"],
        Some("hi"),
    );
    assert_eq!(got.lock().unwrap().last().unwrap().body, r#"{"body":"hi"}"#);

    let url = run(
        &[
            "repo",
            "create",
            "acme/new",
            "--private",
            "--source=.",
            "--remote=upstream",
        ],
        None,
    );
    assert_eq!(url, "https://github.com/acme/new");
    let added = Git::new(&work, ["remote", "get-url", "upstream"])
        .run()
        .unwrap()
        .text();
    assert_eq!(added, "https://github.com/acme/new.git");
}

#[test]
fn each_host_has_its_own_api() {
    assert_eq!(api_urls("github.com").0, "https://api.github.com");
    assert_eq!(
        api_urls("acme.ghe.com").1,
        "https://api.acme.ghe.com/graphql"
    );
    assert_eq!(
        api_urls("git.acme.test"),
        (
            "https://git.acme.test/api/v3".to_owned(),
            "https://git.acme.test/api/graphql".to_owned()
        )
    );
}

/// A pull request node whose checks are `checks`, of the commit `oid`.
fn checked(oid: &str, more: bool, checks: Value) -> Value {
    let mut node = pull_node();
    node["id"] = json!("PR_7");
    node["statusCheckRollup"] = json!({"nodes": [{"commit": {"oid": oid, "statusCheckRollup": {
        "contexts": {"pageInfo": {"hasNextPage": more, "endCursor": "c1"}, "nodes": checks}
    }}}]});
    node
}

/// A run of the job `build` in the workflow `CI`.
fn build(event: &str, conclusion: &str, started: &str) -> Value {
    json!({
        "__typename": "CheckRun", "name": "build", "status": "COMPLETED",
        "conclusion": conclusion, "startedAt": started,
        "detailsUrl": format!("https://ci.example/{event}"),
        "checkSuite": {"workflowRun": {"event": event, "workflow": {"name": "CI"}}}
    })
}

/// A host whose branch query answers `first` and whose next page answers `then`.
fn serve_pages(first: Value, then: Value) -> String {
    let body = json!({"data": {
        "repository": {"pullRequests": {"nodes": [first]}},
        "node": then,
    }});
    serve(move |_| ok(body.clone())).0
}

#[test]
fn without_gh_a_failed_run_of_another_event_is_not_hidden() {
    let name = "gh_api::tests::without_gh_a_failed_run_of_another_event_is_not_hidden";
    let Some(home) = in_child(name, &[]) else {
        return;
    };
    let runs = json!([
        build("push", "FAILURE", "2026-01-01T00:00:00Z"),
        build("pull_request", "SUCCESS", "2026-01-02T00:00:00Z"),
    ]);
    let work = signed_in(&home, &serve_pages(checked("a1", false, runs), Value::Null));

    let status = crate::ci_status(&work).unwrap().unwrap();
    assert!(matches!(
        crate::ci_verdict(&status.checks),
        crate::CiVerdict::Failing(_)
    ));
}

#[test]
fn without_gh_a_rerun_that_has_not_started_counts_before_the_run_that_passed() {
    let name =
        "gh_api::tests::without_gh_a_rerun_that_has_not_started_counts_before_the_run_that_passed";
    let Some(home) = in_child(name, &[]) else {
        return;
    };
    let mut again = build("push", "", "");
    again["status"] = json!("QUEUED");
    again["startedAt"] = Value::Null;
    let runs = json!([build("push", "SUCCESS", "2026-01-01T00:00:00Z"), again]);
    let work = signed_in(&home, &serve_pages(checked("a1", false, runs), Value::Null));

    let status = crate::ci_status(&work).unwrap().unwrap();
    assert!(matches!(
        crate::ci_verdict(&status.checks),
        crate::CiVerdict::Pending
    ));
}

#[test]
fn without_gh_a_failed_check_on_the_second_page_is_read() {
    let name = "gh_api::tests::without_gh_a_failed_check_on_the_second_page_is_read";
    let Some(home) = in_child(name, &[]) else {
        return;
    };
    let first = json!([build("push", "SUCCESS", "2026-01-01T00:00:00Z")]);
    let late = json!([build("pull_request", "FAILURE", "2026-01-01T00:00:00Z")]);
    let api = serve_pages(
        checked("a1", true, first.clone()),
        checked("a1", false, late.clone()),
    );
    let work = signed_in(&home, &api);

    let status = crate::ci_status(&work).unwrap().unwrap();
    assert_eq!(status.checks.len(), 2);
    assert!(matches!(
        crate::ci_verdict(&status.checks),
        crate::CiVerdict::Failing(_)
    ));

    // Checks of a commit pushed between the pages are not mixed in.
    let api = serve_pages(checked("a1", true, first), checked("b2", false, late));
    crate::set_source_hosts(Some(crate::SourceHosts {
        tokens: crate::HostTokens {
            read: None,
            apis: vec![(PrHost::GitHub, format!("http://{api}"))],
        },
        ..Default::default()
    }));
    assert!(crate::ci_status(&work).is_err());
}

#[test]
fn without_gh_a_failed_job_past_the_first_page_of_a_run_is_read() {
    let name = "gh_api::tests::without_gh_a_failed_job_past_the_first_page_of_a_run_is_read";
    let Some(home) = in_child(name, &[]) else {
        return;
    };
    let (api, _) = serve(|line| match line {
        "GET /repos/o/r/actions/runs/1/jobs?filter=latest&per_page=100&page=1" => ok(json!({
            "jobs": vec![json!({"id": 1, "conclusion": "success"}); 100]
        })),
        "GET /repos/o/r/actions/runs/1/jobs?filter=latest&per_page=100&page=2" => {
            ok(json!({"jobs": [{"id": 2, "conclusion": "failure"}]}))
        }
        "GET /repos/o/r/actions/jobs/2/logs" => (200, String::new(), "it broke".to_owned()),
        _ => (404, String::new(), r#"{"message":"Not Found"}"#.to_owned()),
    });
    let work = signed_in(&home, &api);

    let out = run(
        &work,
        &args(&["run", "view", "1", "--log-failed"]),
        None,
        None,
    )
    .unwrap()
    .unwrap();
    assert_eq!(out.stdout, "it broke");
}

#[test]
fn without_gh_a_write_follows_a_moved_repository_on_the_same_server_only() {
    let name =
        "gh_api::tests::without_gh_a_write_follows_a_moved_repository_on_the_same_server_only";
    let Some(home) = in_child(name, &[]) else {
        return;
    };
    let (other, reached) = serve(|_| ok(json!({})));
    let elsewhere = format!("Location: http://{other}/repos/o/r/pulls/4\r\n");
    let (api, got) = serve(move |line| {
        let moved = |status, to: &str| (status, format!("Location: {to}\r\n"), String::new());
        match line {
            "GET /repos/o/r" => ok(json!({"default_branch": "main"})),
            "POST /repos/o/r/pulls" => moved(307, "/repositories/1/pulls"),
            "POST /repositories/1/pulls" => {
                ok(json!({"html_url": "https://github.com/o/new/pull/9"}))
            }
            "PATCH /repos/o/r/pulls/2" => moved(308, "/repositories/1/pulls/2"),
            "PATCH /repositories/1/pulls/2" => ok(json!({})),
            "PATCH /repos/o/r/pulls/3" => moved(301, "/repositories/1/pulls/3"),
            "PATCH /repos/o/r/pulls/4" => (307, elsewhere.clone(), String::new()),
            _ => (404, String::new(), r#"{"message":"Not Found"}"#.to_owned()),
        }
    });
    let work = signed_in(&home, &api);
    let gh = |words: &[&str]| run(&work, &args(words), None, None).unwrap().unwrap();

    let made = gh(&["pr", "create", "--title", "T", "--body", "B"]);
    assert_eq!(made.stdout, "https://github.com/o/new/pull/9");
    assert_eq!(gh(&["pr", "close", "2"]).code, Some(0));
    assert_eq!(gh(&["pr", "close", "3"]).code, Some(1));
    assert_eq!(gh(&["pr", "close", "4"]).code, Some(1));

    assert!(reached.lock().unwrap().is_empty());
    let got = got.lock().unwrap();
    let posts: Vec<&str> = got
        .iter()
        .filter(|got| got.line.starts_with("POST "))
        .map(|got| got.body.as_str())
        .collect();
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[0], posts[1]);
    assert!(!lines(&got).contains(&"PATCH /repositories/1/pulls/3"));
}

#[test]
fn without_gh_checkout_sets_a_fork_that_allows_edits_up_to_push_to_it() {
    let name = "gh_api::tests::without_gh_checkout_sets_a_fork_that_allows_edits_up_to_push_to_it";
    let ssh = ("fake-ssh", r#"exec git-upload-pack "$HOME/origin.git""#);
    let Some(home) = in_child(name, &[ssh]) else {
        return;
    };
    let pull = |number: u64, owner: &str, edits: bool| {
        ok(json!({"number": number, "maintainer_can_modify": edits,
            "head": {"ref": "topic", "repo": {"full_name": format!("{owner}/r")}}}))
    };
    let mut node = pull_node();
    node["isCrossRepository"] = json!(true);
    node["headRefName"] = json!("topic");
    node["ownedBy"] = json!({"login": "ana"});
    let branch = ok(json!({"data": {"repository": {"pullRequests": {"nodes": [node]}}}}));
    let (api, _) = serve(move |line| match line {
        "GET /repos/o/r/pulls/4" => pull(4, "o", false),
        "GET /repos/o/r/pulls/5" => pull(5, "ana", true),
        "GET /repos/o/r/pulls/6" => pull(6, "bo", false),
        "POST /graphql" => branch.clone(),
        _ => (404, String::new(), r#"{"message":"Not Found"}"#.to_owned()),
    });
    let work = signed_in(&home, &api);
    // The repository itself, on disk, reached over an ssh that leads there.
    let origin = home.join("origin.git");
    let git = |args: &[&str]| {
        Git::new(&work, args.iter().copied())
            .allow_exit(1)
            .run()
            .unwrap()
            .text()
    };
    git(&["init", "-q", "--bare", origin.to_str().unwrap()]);
    let at = origin.to_str().unwrap();
    git(&["push", "-q", at, "HEAD:refs/heads/topic"]);
    for number in [4, 5, 6] {
        git(&["push", "-q", at, &format!("HEAD:refs/pull/{number}/head")]);
    }
    git(&["remote", "set-url", "origin", "git@github.com:o/r.git"]);
    git(&["config", "core.sshCommand", "fake-ssh"]);
    git(&["config", "ssh.variant", "simple"]);
    let checkout = |number: &str| {
        git(&["switch", "-q", "feat"]);
        let out = run(&work, &args(&["pr", "checkout", number]), None, None);
        let out = out.unwrap().unwrap();
        assert_eq!(out.code, Some(0), "{}", out.stderr);
    };
    let set = |branch: &str, key: &str| {
        let key = format!("branch.{branch}.{key}");
        git(&["config", "--get", &key])
    };

    // The repository's own branch keeps its name and tracks itself.
    checkout("4");
    assert_eq!(git(&["branch", "--show-current"]), "topic");
    assert_eq!(set("topic", "remote"), "origin");
    assert_eq!(set("topic", "merge"), "refs/heads/topic");

    checkout("6");
    assert_eq!(set("pulls/6", "remote"), "origin");
    assert_eq!(set("pulls/6", "pushRemote"), "");
    assert_eq!(set("pulls/6", "merge"), "refs/pull/6/head");

    checkout("5");
    let fork = "git@github.com:ana/r.git";
    assert_eq!(set("pulls/5", "remote"), fork);
    assert_eq!(set("pulls/5", "pushRemote"), fork);
    assert_eq!(set("pulls/5", "merge"), "refs/heads/topic");
    // As a try that failed after the switch leaves it: the next one sets it up.
    git(&["config", "branch.pulls/5.remote", "origin"]);
    git(&["config", "branch.pulls/5.merge", "refs/pull/5/head"]);
    checkout("5");
    assert_eq!(set("pulls/5", "remote"), fork);
    assert_eq!(set("pulls/5", "merge"), "refs/heads/topic");

    // Its pull request is still found, by the fork's owner in the address.
    let view = run(
        &work,
        &args(&["pr", "view", "--json", "number"]),
        None,
        None,
    );
    let view = view.unwrap().unwrap();
    assert_eq!(view.stdout, r#"{"number":7}"#, "{}", view.stderr);
}

#[test]
fn without_gh_a_pull_request_is_readied_drafted_and_reverted() {
    let name = "gh_api::tests::without_gh_a_pull_request_is_readied_drafted_and_reverted";
    let Some(home) = in_child(name, &[]) else {
        return;
    };
    let (api, got) = serve(|line| match line {
        "GET /repos/o/r/pulls/7" => ok(json!({"node_id": "PR_7"})),
        "POST /graphql" => ok(json!({"data": {"revertPullRequest": {
            "revertPullRequest": {"url": "https://github.com/o/r/pull/8"}
        }}})),
        _ => (404, String::new(), r#"{"message":"Not Found"}"#.to_owned()),
    });
    let work = signed_in(&home, &api);
    let gh = |words: &[&str]| run(&work, &args(words), None, None).unwrap().unwrap();

    assert_eq!(gh(&["pr", "ready", "7"]).code, Some(0));
    assert_eq!(gh(&["pr", "ready", "7", "--undo"]).code, Some(0));
    let reverted = gh(&["pr", "revert", "7"]);
    assert_eq!(reverted.stdout, "https://github.com/o/r/pull/8");

    let got = got.lock().unwrap();
    let asked: Vec<Value> = got
        .iter()
        .filter(|got| got.line == "POST /graphql")
        .map(|got| serde_json::from_str(&got.body).unwrap())
        .collect();
    let mutations = [
        "markPullRequestReadyForReview",
        "convertPullRequestToDraft",
        "revertPullRequest",
    ];
    assert_eq!(asked.len(), mutations.len());
    for (sent, mutation) in asked.iter().zip(mutations) {
        assert!(sent["query"].as_str().unwrap().contains(mutation), "{sent}");
        assert_eq!(sent["variables"], json!({"id": "PR_7"}));
    }
}
