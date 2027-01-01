use std::sync::Arc;

use serde_json::{Value, json};

use crate::bitbucket::cloud_secret;
use crate::fake_server::{Got, in_child, serve};
use crate::rest::Secret;
use crate::{
    BitbucketAccounts, BitbucketToken, DraftComment, PrAction, PrHost, RepoId, ReviewSubmission,
    SourceHosts, Verdict,
};

const HEAD: &str = "0123456789012345678901234567890123456789";

fn signed_in(server: &str, cloud_api: &str) {
    crate::set_source_hosts(Some(SourceHosts {
        off: Vec::new(),
        bitbucket: BitbucketAccounts {
            server: server.to_owned(),
            email: "me@example.com".to_owned(),
            cloud_api: cloud_api.to_owned(),
            read_token: Some(Arc::new(|which| {
                Ok(match which {
                    BitbucketToken::Access => String::new(),
                    BitbucketToken::Api => "api-secret".to_owned(),
                    BitbucketToken::Server => "server-secret".to_owned(),
                })
            })),
        },
        ..Default::default()
    }));
}

fn review(verdict: Verdict) -> ReviewSubmission {
    ReviewSubmission {
        verdict,
        body: "fine".to_owned(),
        head: HEAD.to_owned(),
        comments: vec![DraftComment {
            id: 7,
            path: "a.rs".to_owned(),
            line: 2,
            body: "here".to_owned(),
            ..DraftComment::default()
        }],
    }
}

fn posts(got: &[Got]) -> Vec<String> {
    got.iter()
        .filter(|g| !g.line.starts_with("GET"))
        .map(|g| g.line.clone())
        .collect()
}

fn ok(v: Value) -> (u16, String, String) {
    (200, String::new(), v.to_string())
}

fn cloud_pull() -> Value {
    json!({
        "id": 3, "title": "Add x", "description": "why", "state": "OPEN", "draft": false,
        "author": {"nickname": "ana"},
        "source": {"branch": {"name": "feat"}, "commit": {"hash": &HEAD[..12]},
                   "repository": {"full_name": "w/r"}},
        "destination": {"branch": {"name": "main"}, "repository": {"full_name": "w/r"}},
        "created_on": "2026-01-01T00:00:00Z", "updated_on": "2026-01-02T00:00:00Z",
        "participants": [{"user": {"nickname": "bo"}, "approved": true, "role": "REVIEWER"}],
        "links": {"html": {"href": "https://bitbucket.org/w/r/pull-requests/3"}},
    })
}

fn cloud_answer(line: &str) -> (u16, String, String) {
    let (method, target) = line.split_once(' ').unwrap_or_default();
    let path = target.split('?').next().unwrap_or_default();
    let values = |v: Value| ok(json!({ "values": v }));
    match (method, path) {
        ("GET", "/2.0/repositories/w/r/pullrequests/3") => ok(cloud_pull()),
        ("GET", "/2.0/repositories/w/r") => ok(json!({"is_private": true})),
        ("GET", "/2.0/repositories/w/r/commit/012345678901") => ok(json!({"hash": HEAD})),
        ("GET", "/2.0/user") => ok(json!({"nickname": "me"})),
        ("GET", "/2.0/repositories/w/r/pullrequests/3/statuses") => {
            values(json!([{"name": "ci", "state": "FAILED", "url": "https://ci"}]))
        }
        ("GET", "/2.0/repositories/w/r/pullrequests/3/commits") => {
            values(json!([{"hash": HEAD, "message": "one\ntwo", "author": {"raw": "a <a@b>"}}]))
        }
        ("GET", "/2.0/repositories/w/r/pullrequests/3/diffstat") => {
            values(json!([{"status": "modified", "lines_added": 2, "lines_removed": 1}]))
        }
        ("GET", "/2.0/repositories/w/r/pullrequests/3/conflicts") => {
            values(json!([{"path": "a.rs"}]))
        }
        ("GET", "/2.0/repositories/w/r/pullrequests/3/comments") => values(json!([
            {"id": 1, "content": {"raw": "on a line"}, "user": {"nickname": "bo"},
             "inline": {"path": "a.rs", "to": 2}},
            {"id": 2, "content": {"raw": "answer"}, "user": {"nickname": "ana"},
             "parent": {"id": 1}},
            {"id": 3, "content": {"raw": "in all"}, "user": {"nickname": "bo"}},
        ])),
        // Sent on to the diff of the commits, on the same server.
        ("GET", "/2.0/repositories/w/r/pullrequests/3/diff") => (
            302,
            "Location: /2.0/repositories/w/r/diff/spec\r\n".to_owned(),
            String::new(),
        ),
        ("GET", "/2.0/repositories/w/r/diff/spec") => {
            (200, String::new(), "diff --git a/a.rs b/a.rs\n".to_owned())
        }
        ("GET", "/2.0/repositories/w/r/diff/abcdef0") => (
            302,
            "Location: http://localhost:1/stolen\r\n".to_owned(),
            String::new(),
        ),
        ("POST", "/2.0/repositories/w/r/pullrequests/3/comments") => ok(json!({})),
        ("POST", "/2.0/repositories/w/r/pullrequests/3/approve") => {
            (502, String::new(), String::new())
        }
        _ => (404, String::new(), String::new()),
    }
}

#[test]
fn cloud_is_read_and_written_with_its_token_and_nothing_is_sent_twice() {
    let Some(home) = in_child(
        "bitbucket::tests::cloud_is_read_and_written_with_its_token_and_nothing_is_sent_twice",
        &[],
    ) else {
        return;
    };
    let (at, got) = serve(cloud_answer);
    signed_in("", &format!("http://{at}/2.0"));
    let repo = RepoId {
        host: PrHost::Bitbucket,
        domain: "bitbucket.org".to_owned(),
        path: "w/r".to_owned(),
    };

    let detail = crate::pr_detail_in(&home, Some(&repo), 3).unwrap();
    assert_eq!(detail.info.head_sha, HEAD);
    assert_eq!((detail.additions, detail.deletions), (2, 1));
    assert_eq!(detail.viewer, "me");
    assert_eq!(detail.checks.len(), 1);
    assert_eq!(detail.reviewers[0].login, "bo");
    // A vote decides no review, and only the conflicts route says the merge would fail.
    assert_eq!(detail.decision, None);
    assert_eq!(detail.mergeable, crate::Mergeability::Conflicting);
    let activity = crate::pr_activity(&home, &repo, 3).unwrap();
    assert_eq!(activity.threads[0].notes.len(), 2);
    assert_eq!(activity.comments[0].body, "in all");
    assert_eq!(activity.reviews.len(), 1);
    let diff = crate::pr_diff(&home, &repo, 3, None).unwrap();
    assert!(diff.patch.starts_with("diff --git"), "{}", diff.patch);
    let away = crate::pr_diff(&home, &repo, 3, Some("abcdef0")).unwrap_err();
    assert!(away.to_string().contains("another server"), "{away}");

    // The comments are posted, then the approval is lost: it is not sent again.
    let sent = crate::submit_review(&home, &repo, 3, &review(Verdict::Approve), &mut |_| {});
    let sent = sent.unwrap();
    assert_eq!(sent.posted, [7]);
    assert!(sent.body_posted);
    assert!(sent.error.unwrap().unsure);
    let got = got.lock().unwrap();
    assert_eq!(
        posts(&got),
        [
            "POST /2.0/repositories/w/r/pullrequests/3/comments",
            "POST /2.0/repositories/w/r/pullrequests/3/comments",
            "POST /2.0/repositories/w/r/pullrequests/3/approve",
        ]
    );
    // `me@example.com:api-secret`, and the token nowhere but the header.
    assert!(
        got.iter()
            .all(|g| g.auth == "Basic bWVAZXhhbXBsZS5jb206YXBpLXNlY3JldA=="),
        "{got:?}"
    );
    assert!(got.iter().all(|g| !g.line.contains("secret")));
    assert!(got.iter().all(|g| !g.body.contains("secret")));
}

fn server_pull(at: &str) -> Value {
    let side = |branch: &str, sha: &str| {
        json!({"displayId": branch, "id": format!("refs/heads/{branch}"), "latestCommit": sha,
               "repository": {"id": 1, "slug": "r", "project": {"key": "KEY"}}})
    };
    json!({
        "id": 3, "version": 5, "title": "Add x", "description": "why", "state": "OPEN",
        "createdDate": 1_767_225_600_000_u64, "updatedDate": 1_767_225_600_000_u64,
        "fromRef": side("feat", HEAD), "toRef": side("main", "def"),
        "author": {"user": {"name": "ana"}},
        "reviewers": [{"user": {"name": "bo"}, "status": "NEEDS_WORK", "role": "REVIEWER"}],
        "links": {"self": [{"href": format!("http://{at}/bitbucket/projects/KEY/repos/r/pull-requests/3")}]},
    })
}

fn server_answer(at: &str, line: &str) -> (u16, String, String) {
    let (method, target) = line.split_once(' ').unwrap_or_default();
    let path = target.split('?').next().unwrap_or_default();
    let path = path.strip_prefix("/bitbucket/rest/").unwrap_or(path);
    let values = |v: Value| ok(json!({ "values": v, "isLastPage": true }));
    match (method, path) {
        ("GET", "api/latest/application-properties") => {
            (200, "X-AUSERNAME: me\r\n".to_owned(), "{}".to_owned())
        }
        ("GET", "api/latest/projects/KEY/repos/r/pull-requests/3") => ok(server_pull(at)),
        ("GET", "api/latest/projects/KEY/repos/r") => ok(json!({"public": false})),
        ("GET", "api/latest/repos") => values(json!([{"slug": "r"}])),
        ("GET", "api/latest/projects/KEY/repos/r/pull-requests/3/commits") => {
            values(json!([{"id": HEAD, "message": "one", "author": {"name": "ana"}}]))
        }
        ("GET", "api/latest/projects/KEY/repos/r/pull-requests/3/merge") => {
            ok(json!({"conflicted": true}))
        }
        ("GET", "api/latest/projects/KEY/repos/r/settings/pull-requests") => ok(json!(
            {"mergeConfig": {"strategies": [{"id": "squash", "enabled": true}]}}
        )),
        ("GET", "api/latest/projects/KEY/repos/r/pull-requests/3/diff") => (
            200,
            String::new(),
            "diff --git src://a.rs dst://a.rs\n--- src://a.rs\n+++ dst://a.rs\n@@ -1,2 +1,3 @@\n \
             one\n+two\n three\n"
                .to_owned(),
        ),
        ("GET", "api/latest/users") => values(json!([{"name": "me", "slug": "me"}])),
        ("GET", "api/latest/projects/KEY/repos/r/settings/auto-merge") => {
            ok(json!({"enabled": true}))
        }
        ("GET", "api/latest/projects/KEY/repos/r/pull-requests/3/auto-merge") => {
            ok(json!({"strategyId": "squash"}))
        }
        ("DELETE", "api/latest/projects/KEY/repos/r/pull-requests/3/auto-merge") => ok(json!({})),
        ("GET", p) if p.starts_with("build-status/") => values(json!([])),
        ("POST", "api/latest/projects/KEY/repos/r/pull-requests/3/comments") => ok(json!({})),
        ("POST", "api/latest/projects/KEY/repos/r/pull-requests/3/merge") => ok(json!({})),
        ("PUT", "api/latest/projects/KEY/repos/r/pull-requests/3/participants/me") => ok(json!({})),
        _ => (404, String::new(), String::new()),
    }
}

#[test]
fn a_data_center_server_under_a_path_is_read_and_written_with_its_own_token() {
    let Some(home) = in_child(
        "bitbucket::tests::a_data_center_server_under_a_path_is_read_and_written_with_its_own_token",
        &[],
    ) else {
        return;
    };
    let own = Arc::new(std::sync::Mutex::new(String::new()));
    let address = own.clone();
    let (at, got) = serve(move |line| server_answer(&address.lock().unwrap(), line));
    own.lock().unwrap().clone_from(&at);
    signed_in(&format!("http://{at}/bitbucket"), "");

    // A clone URL over `ssh` names the same repository as the web address.
    let repo = crate::repo_of_remote("ssh://git@127.0.0.1:7999/key/r.git").unwrap();
    assert_eq!(
        (repo.domain.as_str(), repo.path.as_str()),
        (at.as_str(), "KEY/r")
    );
    assert_eq!(repo.host, PrHost::Bitbucket);

    let detail = crate::pr_detail_in(&home, Some(&repo), 3).unwrap();
    assert_eq!(detail.viewer, "me");
    assert_eq!(detail.created_at, "2026-01-01T00:00:00Z");
    assert_eq!(detail.mergeable, crate::Mergeability::Conflicting);
    assert_eq!(detail.merge_methods, [crate::MergeMethod::Squash]);
    assert!(detail.can_write);
    let diff = crate::pr_diff(&home, &repo, 3, None).unwrap();
    assert!(
        diff.patch
            .starts_with("diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n")
    );

    let sent = crate::submit_review(
        &home,
        &repo,
        3,
        &review(Verdict::RequestChanges),
        &mut |_| {},
    );
    let sent = sent.unwrap();
    assert!(sent.error.is_none(), "{:?}", sent.error);
    let merge = PrAction::Merge {
        method: crate::MergeMethod::Squash,
        head: HEAD.to_owned(),
    };
    crate::run_pr_change_with(&home, &repo, 3, &merge, false).unwrap();
    // The server merges on its own when asked, and the request is read back and taken off.
    assert!(detail.can_auto_merge);
    assert_eq!(detail.auto_merge, Some(crate::MergeMethod::Squash));
    let auto = PrAction::EnableAutoMerge {
        method: crate::MergeMethod::Squash,
        head: HEAD.to_owned(),
    };
    crate::run_pr_change_with(&home, &repo, 3, &auto, false).unwrap();
    crate::run_pr_change_with(&home, &repo, 3, &PrAction::DisableAutoMerge, false).unwrap();

    let got = got.lock().unwrap();
    // Compared as values: the order of the keys depends on what else is built.
    let armed = json!({"autoMerge": true, "strategyId": "squash"});
    assert!(got.iter().any(|g| g.line.starts_with("POST ")
        && serde_json::from_str::<Value>(&g.body).is_ok_and(|body| body == armed)));
    assert!(
        got.iter()
            .any(|g| g.line.starts_with("DELETE ") && g.line.ends_with("/auto-merge"))
    );
    assert!(
        got.iter().all(|g| g.auth == "Bearer server-secret"),
        "{got:?}"
    );
    let line = got.iter().find(|g| g.body.contains("anchor")).unwrap();
    assert!(
        line.body.contains("\"lineType\":\"ADDED\""),
        "{}",
        line.body
    );
    // The verdict names the commit the user saw.
    assert!(
        got.iter().any(|g| g.line.ends_with("/participants/me")
            && g.body
                .contains(&format!("\"lastReviewedCommit\":\"{HEAD}\""))),
        "{got:?}"
    );
    assert!(
        got.iter()
            .any(|g| g.line.ends_with("/pull-requests/3/merge?version=5")
                && g.body.contains("\"strategyId\":\"squash\"")),
        "{got:?}"
    );
}

#[test]
fn a_failed_pipelines_step_logs_are_read_and_the_token_stays_on_bitbucket() {
    let Some(home) = in_child(
        "bitbucket::tests::a_failed_pipelines_step_logs_are_read_and_the_token_stays_on_bitbucket",
        &[],
    ) else {
        return;
    };
    let (elsewhere, there) = serve(|_| (200, String::new(), "ok\tpkg\t0.1s\nboom\n".to_owned()));
    let (at, got) = serve(move |line| match line {
        "GET /2.0/repositories/w/r/pipelines/12" => ok(json!({"uuid": "{p}"})),
        "GET /2.0/repositories/w/r/pipelines/%7Bp%7D/steps?pagelen=100" => ok(json!({"values": [
            {"uuid": "{a}", "name": "Build", "started_on": "t",
             "state": {"result": {"name": "SUCCESSFUL"}}},
            {"uuid": "{b}", "name": "Test", "started_on": "t",
             "state": {"result": {"name": "FAILED"}}},
        ]})),
        "GET /2.0/repositories/w/r/pipelines/%7Bp%7D/steps/%7Bb%7D/log" => (
            307,
            format!("Location: http://{elsewhere}/blob\r\n"),
            String::new(),
        ),
        "GET /2.0/repositories/w/r/pipelines/13" => (403, String::new(), "{}".to_owned()),
        _ => (404, String::new(), "{}".to_owned()),
    });
    signed_in("", &format!("http://{at}/2.0"));
    let repo = RepoId {
        host: PrHost::Bitbucket,
        domain: "bitbucket.org".to_owned(),
        path: "w/r".to_owned(),
    };
    let check = |link: &str| crate::PrCheck {
        name: "ci".to_owned(),
        state: "FAILURE".to_owned(),
        link: Some(link.to_owned()),
    };
    let logs = |link: &str| crate::failed_check_logs(&home, Some(&repo), &[check(link)], 4000);

    assert_eq!(
        logs("https://bitbucket.org/w/r/addon/pipelines/home#!/results/12"),
        "=== ci (FAILURE) ===\nStep: Test\nok\tpkg\t0.1s\nboom"
    );
    assert!(there.lock().unwrap().iter().all(|got| got.auth.is_empty()));
    assert!(got.lock().unwrap().iter().all(|got| !got.auth.is_empty()));
    assert!(
        logs("https://bitbucket.org/w/r/pipelines/results/13").contains("read:pipeline:bitbucket")
    );
    // Another repository's run is not asked for.
    let asked = got.lock().unwrap().len();
    assert!(logs("https://bitbucket.org/w/other/pipelines/results/12").contains("holds no log"));
    assert_eq!(got.lock().unwrap().len(), asked);
}

#[test]
fn a_finished_pipeline_is_started_again_once_and_only_as_it_ran() {
    let Some(home) = in_child(
        "bitbucket::tests::a_finished_pipeline_is_started_again_once_and_only_as_it_ran",
        &[],
    ) else {
        return;
    };
    let run = |state: &str, commit: &str, variables: bool, kind: &str| {
        ok(json!({
            "has_variables": variables,
            "state": {"name": state},
            "target": {"type": kind, "ref_type": "branch", "ref_name": "topic",
                       "commit": {"hash": commit},
                       "selector": {"type": "branches", "pattern": "**"}},
        }))
    };
    let (at, got) = serve(move |line| {
        let branch = "pipeline_ref_target";
        match line {
            "GET /2.0/repositories/w/r/pipelines/1" => run("COMPLETED", HEAD, false, branch),
            "GET /2.0/repositories/w/r/pipelines/2" => run("IN_PROGRESS", HEAD, false, branch),
            "GET /2.0/repositories/w/r/pipelines/3" => run("COMPLETED", HEAD, true, branch),
            "GET /2.0/repositories/w/r/pipelines/4" => {
                run("COMPLETED", HEAD, false, "pipeline_commit_target")
            }
            "GET /2.0/repositories/w/r/pipelines/5" => {
                run("COMPLETED", &"0".repeat(40), false, branch)
            }
            "GET /2.0/repositories/w/r/pipelines/6" => (403, String::new(), "{}".to_owned()),
            "POST /2.0/repositories/w/r/pipelines/" => ok(json!({})),
            _ => (404, String::new(), "{}".to_owned()),
        }
    });
    signed_in("", &format!("http://{at}/2.0"));
    let repo = RepoId {
        host: PrHost::Bitbucket,
        domain: "bitbucket.org".to_owned(),
        path: "w/r".to_owned(),
    };
    let link = |n: u64| format!("https://bitbucket.org/w/r/pipelines/results/{n}");
    // The same pipeline by both of its addresses.
    let links = [
        link(1),
        "https://bitbucket.org/w/r/addon/pipelines/home#!/results/1".to_owned(),
        link(2),
        link(3),
        link(4),
        link(5),
        link(6),
        link(7),
        "https://ci.example.com/1".to_owned(),
    ];
    let told = crate::rerun_checks(&home, &repo, HEAD, &links);
    assert_eq!(told[..2], [None, None]);
    for (why, said) in told[2..].iter().zip([
        "has not finished",
        "cannot repeat",
        "cannot repeat",
        "another commit",
        "read:pipeline:bitbucket",
        "no pipeline 7",
        "run it on the host",
    ]) {
        assert!(
            why.as_deref().is_some_and(|why| why.contains(said)),
            "{why:?}"
        );
    }
    let got = got.lock().unwrap();
    let sent: Vec<&Got> = got.iter().filter(|g| g.line.starts_with("POST")).collect();
    assert_eq!(sent.len(), 1, "{got:?}");
    assert_eq!(
        serde_json::from_str::<Value>(&sent[0].body).unwrap(),
        json!({"target": {"type": "pipeline_ref_target", "ref_type": "branch",
                          "ref_name": "topic", "commit": {"type": "commit", "hash": HEAD}}})
    );
}

#[test]
fn a_token_that_cannot_run_pipelines_is_told_which_scope_it_lacks() {
    let Some(home) = in_child(
        "bitbucket::tests::a_token_that_cannot_run_pipelines_is_told_which_scope_it_lacks",
        &[],
    ) else {
        return;
    };
    let (at, got) = serve(|line| match line {
        "GET /2.0/repositories/w/r/pipelines/1" => ok(json!({
            "state": {"name": "COMPLETED"},
            "target": {"type": "pipeline_pullrequest_target", "source": "topic",
                       "destination": "main", "destination_commit": {"hash": "abc"},
                       "commit": {"hash": HEAD}, "pullrequest": {"id": 3},
                       "selector": {"type": "pull-requests", "pattern": "**"}},
        })),
        _ => (403, String::new(), "{}".to_owned()),
    });
    signed_in("", &format!("http://{at}/2.0"));
    let repo = RepoId {
        host: PrHost::Bitbucket,
        domain: "bitbucket.org".to_owned(),
        path: "w/r".to_owned(),
    };
    let links = ["https://bitbucket.org/w/r/pipelines/results/1".to_owned()];
    let why = crate::rerun_checks(&home, &repo, HEAD, &links).remove(0);
    assert!(why.unwrap().contains("write:pipeline:bitbucket"));
    let got = got.lock().unwrap();
    let sent = got.iter().find(|g| g.line.starts_with("POST")).unwrap();
    assert!(
        sent.body.contains("\"pullrequest\":{\"id\":\"3\"}"),
        "{}",
        sent.body
    );
}

#[test]
fn a_saved_bitbucket_token_wins_over_the_environments() {
    let saved = |access: &'static str, email: &str, api: &'static str| BitbucketAccounts {
        email: email.to_owned(),
        read_token: Some(std::sync::Arc::new(move |which| {
            Ok(match which {
                BitbucketToken::Access => access,
                _ => api,
            }
            .to_owned())
        })),
        ..Default::default()
    };
    let env = |values: [&str; 3]| values.map(str::to_owned);
    let used = |accounts: &BitbucketAccounts, values| match cloud_secret(accounts, env(values)) {
        Ok(Some(Secret::Bearer(token))) => token,
        Ok(Some(Secret::Basic(email, token))) => format!("{email}:{token}"),
        _ => "none".to_owned(),
    };
    let all = ["env-access", "env@x", "env-api"];
    assert_eq!(used(&saved("access", "me@x", "api"), all), "access");
    assert_eq!(used(&saved("", "me@x", "api"), all), "me@x:api");
    // A saved token without its other half is not a credential.
    assert_eq!(used(&saved("", "me@x", ""), all), "env-access");
    assert_eq!(
        used(&saved("", "", ""), ["", "env@x", "env-api"]),
        "env@x:env-api"
    );
    assert_eq!(used(&saved("", "me@x", ""), ["", "", "env-api"]), "none");
}
