//! GitHub's "Viewed" box on the files of a pull request. Other hosts have none.

use std::path::Path;

use serde_json::Value;

use crate::error::{Error, Result};
use crate::pr::PrHost;
use crate::pr_detail::RepoId;

/// What GitHub holds of one file for the signed-in account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileViewed {
    Viewed,
    /// Marked viewed, and changed since.
    Changed,
    Unviewed,
}

const FILES_QUERY: &str = "query($owner: String!, $repo: String!, $number: Int!, $after: String) \
    { repository(owner: $owner, name: $repo) { pullRequest(number: $number) { \
    files(first: 100, after: $after) { pageInfo { hasNextPage endCursor } \
    nodes { path viewerViewedState } } } } }";

const MARK: &str = "mutation($id: ID!, $path: String!) { markFileAsViewed(input: \
    {pullRequestId: $id, path: $path}) { clientMutationId } }";

const UNMARK: &str = "mutation($id: ID!, $path: String!) { unmarkFileAsViewed(input: \
    {pullRequestId: $id, path: $path}) { clientMutationId } }";

/// GitHub lists at most 3000 files of a pull request.
const PAGES: usize = 30;

/// The viewed state of every file of pull request `number` of `repo`. Blocking.
pub fn viewed_files(dir: &Path, repo: &RepoId, number: u64) -> Result<Vec<(String, FileViewed)>> {
    github(repo)?;
    let dir = crate::git::absolute(dir)?;
    let _of = crate::gh_auth::acting_on(repo);
    let (owner, name) = repo.path.split_once('/').unwrap_or_default();
    let [owner, name] = [format!("owner={owner}"), format!("repo={name}")];
    let number_field = format!("number={number}");
    let mut files = Vec::new();
    let mut after = None::<String>;
    for _ in 0..PAGES {
        let cursor = after.take().map(|cursor| format!("after={cursor}"));
        let mut variables = vec!["-f", &owner, "-f", &name, "-F", &number_field];
        if let Some(cursor) = &cursor {
            variables.extend(["-f", cursor]);
        }
        let answer = crate::pr_actions::query(&dir, repo, number, FILES_QUERY, &variables)?;
        after = read_page(&answer, &mut files)?;
        if after.is_none() {
            break;
        }
    }
    Ok(files)
}

/// Adds one page of files to `into`, and returns where the next page starts.
fn read_page(answer: &Value, into: &mut Vec<(String, FileViewed)>) -> Result<Option<String>> {
    let files = answer
        .pointer("/data/repository/pullRequest/files")
        .ok_or_else(|| Error::Parse("GitHub listed no files".into()))?;
    for node in files["nodes"].as_array().into_iter().flatten() {
        let state = match node["viewerViewedState"].as_str() {
            Some("VIEWED") => FileViewed::Viewed,
            Some("DISMISSED") => FileViewed::Changed,
            _ => FileViewed::Unviewed,
        };
        if let Some(path) = node["path"].as_str() {
            into.push((path.to_owned(), state));
        }
    }
    let more = files["pageInfo"]["hasNextPage"].as_bool() == Some(true);
    Ok(files["pageInfo"]["endCursor"]
        .as_str()
        .filter(|_| more)
        .map(str::to_owned))
}

/// Ticks or clears GitHub's "Viewed" box of `path`. Blocking.
pub fn set_file_viewed(
    dir: &Path,
    repo: &RepoId,
    number: u64,
    path: &str,
    viewed: bool,
) -> Result<()> {
    github(repo)?;
    let dir = crate::git::absolute(dir)?;
    let live = crate::pr_actions::read_live(&dir, repo, number)?;
    let id = live["id"]
        .as_str()
        .ok_or_else(|| Error::Parse("GitHub named no pull request".into()))?;
    let call = crate::pr_actions::graphql_call(
        repo,
        if viewed { MARK } else { UNMARK },
        &[format!("id={id}"), format!("path={path}")],
    );
    crate::pr_actions::run_call(&dir, &call)?;
    Ok(())
}

fn github(repo: &RepoId) -> Result<()> {
    match repo.host {
        PrHost::GitHub => Ok(()),
        _ => Err(Error::InvalidInput("only GitHub keeps viewed files".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_of_files_says_which_are_viewed_and_where_the_next_starts() {
        let answer = serde_json::json!({"data": {"repository": {"pullRequest": {"files": {
            "pageInfo": {"hasNextPage": true, "endCursor": "c1"},
            "nodes": [
                {"path": "a", "viewerViewedState": "VIEWED"},
                {"path": "b", "viewerViewedState": "DISMISSED"},
                {"path": "c", "viewerViewedState": "UNVIEWED"},
            ],
        }}}}});
        let mut files = Vec::new();
        assert_eq!(
            read_page(&answer, &mut files).unwrap().as_deref(),
            Some("c1")
        );
        let states: Vec<_> = files.iter().map(|(_, state)| *state).collect();
        assert_eq!(
            states,
            [
                FileViewed::Viewed,
                FileViewed::Changed,
                FileViewed::Unviewed
            ]
        );
        assert!(read_page(&serde_json::json!({}), &mut files).is_err());
    }
}
