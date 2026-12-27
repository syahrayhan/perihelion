use serde_json::Value;

use super::*;
use crate::fake_server::in_child;

const AZ: &str = r#"
echo "$@" >> "$HOME/calls"
for arg; do
  [ "$prev" = "--in-file" ] && cat "$arg" >> "$HOME/sent" && echo >> "$HOME/sent"
  case "$prev" in --title|--description) cat "${arg#@}" >> "$HOME/texts"; echo >> "$HOME/texts" ;; esac
  prev="$arg"
done
item='{"id":12,"fields":{"System.TeamProject":"Project","System.Title":"Broken","System.State":"Active",
  "System.WorkItemType":"Bug","Microsoft.VSTS.TCM.ReproSteps":"Press it","System.Tags":"ui; urgent",
  "System.CreatedBy":{"uniqueName":"a@x.test"},"System.AssignedTo":{"uniqueName":"b@x.test"},
  "System.CommentCount":1,"System.ChangedDate":"2026-01-02T00:00:00Z"}}'
case "$*" in
  *"--resource workitemtypes"*) echo '{"value":[{"name":"Bug","states":[
    {"name":"New","category":"Proposed"},{"name":"Active","category":"InProgress"},
    {"name":"Shipped","category":"Completed"}]}]}' ;;
  *"--resource wiql"*) echo '{"workItems":[{"id":12}]}' ;;
  *"--resource workitemsbatch"*) echo "{\"value\":[$item]}" ;;
  *"--resource comments"*"--http-method POST"*) echo '{}' ;;
  *"--resource comments"*) echo '{"comments":[{"id":3,"text":"Seen","createdDate":"2026-01-03T00:00:00Z",
    "createdBy":{"uniqueName":"b@x.test"}},{"id":4,"isDeleted":true}]}' ;;
  *"--resource tags"*) echo '{"value":[{"name":"ui"}]}' ;;
  *"team list-member"*) echo '[{"identity":{"uniqueName":"a@x.test"}}]' ;;
  *"team list"*) echo '[{"id":"t1"},{"id":"t2"}]' ;;
  *"work-item show"*"--id 99"*) echo '{"id":99,"fields":{"System.TeamProject":"Other"}}' ;;
  *) echo "$item" ;;
esac
"#;

#[test]
fn work_items_are_read_and_changed_as_issues() {
    let Some(home) = in_child(
        "azure::work_items::tests::work_items_are_read_and_changed_as_issues",
        &[("az", AZ)],
    ) else {
        return;
    };
    let repo = crate::repo_of_remote("https://dev.azure.com/acme/Project/_git/repo").unwrap();
    let url = "https://dev.azure.com/acme/Project/_workitems/edit/12";
    let item = crate::ItemRef::parse(url).unwrap();
    assert!(item.issue && repo.holds(&item));
    assert_eq!(crate::ItemRef::url(&item.repo, 12, true), url);
    let calls = || std::fs::read_to_string(home.join("calls")).unwrap();
    let sent = || std::fs::read_to_string(home.join("sent")).unwrap();
    let dir = home.as_path();

    let filter = IssueFilter {
        assignee: Some(Assignee::Me),
        labels: vec!["o'brien".into()],
        ..IssueFilter::default()
    };
    let issues = list(dir, &repo, IssueState::Open, "", &filter, 30).unwrap();
    assert_eq!(issues[0].url, url);
    assert_eq!(issues[0].body, "Press it");
    assert_eq!(issues[0].labels, ["ui", "urgent"]);
    assert_eq!(issues[0].facts.assignees, ["b@x.test"]);
    assert!(!issues[0].closed);
    let query: Value = serde_json::from_str(sent().lines().next().unwrap()).unwrap();
    let query = query["query"].as_str().unwrap();
    assert!(
        query.contains("[System.State] NOT IN ('Shipped')"),
        "{query}"
    );
    assert!(query.contains("CONTAINS 'o''brien'"), "{query}");
    assert!(query.contains("[System.AssignedTo] = @Me"), "{query}");

    let detail = read(dir, &repo, 12).unwrap();
    assert_eq!(detail.comments.len(), 1);
    assert_eq!(detail.comments[0].body, "Seen");
    assert!(read(dir, &repo, 99).is_err());

    change(dir, &repo, 12, &IssueAction::Comment("--yes".into())).unwrap();
    assert!(sent().contains(r#"{"text":"--yes"}"#));
    change(dir, &repo, 12, &IssueAction::Close).unwrap();
    assert!(calls().contains("--state Shipped"));
    change(dir, &repo, 12, &IssueAction::Reopen).unwrap();
    assert!(calls().contains("--state New"));
    let two = IssueAction::SetAssignees(vec!["a".into(), "b".into()]);
    assert!(change(dir, &repo, 12, &two).is_err());
    let file = IssueAction::SetLabels(vec!["@/etc/passwd".into()]);
    assert!(change(dir, &repo, 12, &file).is_err());
    // A work item of another project is not changed.
    assert!(change(dir, &repo, 99, &IssueAction::Close).is_err());
    assert!(!calls().contains(
        "work-item update --detect false --organization https://dev.azure.com/acme --id 99"
    ));

    let new = NewIssue {
        title: "@title".into(),
        body: "-body".into(),
        ..NewIssue::default()
    };
    assert_eq!(create(dir, &repo, &new).unwrap().number, 12);
    let texts = std::fs::read_to_string(home.join("texts")).unwrap();
    assert_eq!(texts, "@title\n-body\n");
    assert!(calls().contains("--type Bug"));

    let choices = choices(dir, &repo).unwrap();
    assert_eq!(choices.labels, ["ui"]);
    assert_eq!(choices.people.len(), 1);
    for call in calls().lines() {
        assert!(
            call.contains("--organization https://dev.azure.com/acme "),
            "{call}"
        );
    }
}
