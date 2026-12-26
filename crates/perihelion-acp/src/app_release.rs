//! Whether the project published a newer Perihelion on its GitHub releases.
//!
//! shortcut: Perihelion does not replace itself: the project has no signing key for
//! updates, so the user downloads from the release page. Install in place once
//! releases are signed and can be verified here.

use std::panic::{AssertUnwindSafe, catch_unwind};

use markdown::ParseOptions;
use markdown::mdast::Node;
use semver::Version;

use crate::provider_release::fetch_https;

/// A published release newer than the running app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppRelease {
    pub version: Version,
    /// Its page, built from the repository and the tag, not taken from the answer.
    pub url: String,
    /// What it says changed, as Markdown that loads nothing; empty when it says nothing.
    pub notes: String,
}

/// Characters kept of one release's notes.
const NOTES_LIMIT: usize = 6_000;

/// A release's text for drawing: not without end, and without its comments. Raw HTML stays as
/// written, and pictures too: the view reads no HTML and fetches no picture.
fn plain_notes(body: &str) -> String {
    let body = body.replace('\r', "");
    let body = body.trim();
    let mut text = match body.char_indices().nth(NOTES_LIMIT) {
        Some((end, _)) => format!("{}…", &body[..end]),
        None => body.to_owned(),
    };
    // Comments are not for the reader. Where one stands takes a parser: code may show one.
    if text.contains("<!--") {
        // The parser has panicked on odd input before; such notes keep their comments.
        let tree = catch_unwind(AssertUnwindSafe(|| {
            markdown::to_mdast(&text, &ParseOptions::gfm()).ok()
        }));
        if let Ok(Some(tree)) = tree {
            let mut comments = Vec::new();
            let mut left = vec![&tree];
            while let Some(node) = left.pop() {
                if let Node::Html(html) = node
                    && html.value.starts_with("<!--")
                    && html.value.ends_with("-->")
                    && let Some(position) = &html.position
                {
                    comments.push(position.start.offset..position.end.offset);
                }
                left.extend(node.children().into_iter().flatten());
            }
            comments.sort_unstable_by_key(|comment| comment.start);
            for comment in comments.into_iter().rev() {
                text.replace_range(comment, "");
            }
        }
    }
    text.trim().to_owned()
}

/// Room for a hundred releases with their files.
const LIMIT: usize = 4 * 1024 * 1024;

/// What the file a user of this system installs from ends with.
const INSTALLER: &str = if cfg!(target_os = "macos") {
    ".dmg"
} else if cfg!(windows) {
    ".msi"
} else {
    ".AppImage"
};

/// `owner/name` of a `https://github.com/owner/name` address.
fn slug(repository: &str) -> Option<&str> {
    let slug = repository
        .strip_prefix("https://github.com/")?
        .trim_end_matches('/')
        .trim_end_matches(".git");
    (slug.split('/').count() == 2).then_some(slug)
}

/// A nightly is marked by its version, as T3 Code's `x.y.z-nightly.date.n`.
pub fn is_nightly(version: &Version) -> bool {
    version.pre.as_str().starts_with("nightly")
}

/// The newest release of the track that is newer than `current`.
fn newest(
    repository: &str,
    answer: &[u8],
    current: &Version,
    nightly: bool,
    installer: &str,
) -> Option<Option<AppRelease>> {
    let releases = serde_json::from_slice::<serde_json::Value>(answer).ok()?;
    let found = releases
        .as_array()?
        .iter()
        .filter_map(|release| {
            let flag = |name: &str| release.get(name).and_then(serde_json::Value::as_bool);
            let tag = release.get("tag_name")?.as_str()?;
            let version = Version::parse(tag.strip_prefix('v').unwrap_or(tag)).ok()?;
            let on_track = if nightly {
                is_nightly(&version)
            } else {
                flag("prerelease") != Some(true) && version.pre.is_empty()
            };
            let has_file = release.get("assets").is_some_and(|assets| {
                assets.as_array().is_some_and(|assets| {
                    assets.iter().any(|asset| {
                        asset
                            .get("name")
                            .and_then(serde_json::Value::as_str)
                            .is_some_and(|name| name.ends_with(installer))
                    })
                })
            });
            (flag("draft") != Some(true)
                && has_file
                && on_track
                && version.cmp_precedence(current).is_gt())
            .then_some((version, tag, release))
        })
        .max_by(|(a, ..), (b, ..)| a.cmp_precedence(b))
        // Only the release that is shown is read.
        .map(|(version, tag, release)| AppRelease {
            url: format!("{repository}/releases/tag/{tag}"),
            version,
            notes: plain_notes(
                release
                    .get("body")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default(),
            ),
        });
    Some(found)
}

/// GitHub could not be asked, or did not answer with releases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unreachable;

/// Asks GitHub. `Err` when it could not be asked, so that what is known stays.
/// The request carries nothing about the user.
pub fn check_app(
    repository: &str,
    current: &str,
    nightly: bool,
) -> Result<Option<AppRelease>, Unreachable> {
    let slug = slug(repository).ok_or(Unreachable)?;
    let current = Version::parse(current).map_err(|_| Unreachable)?;
    let url = format!("https://api.github.com/repos/{slug}/releases?per_page=100");
    let answer = fetch_https(&url, LIMIT).ok_or(Unreachable)?;
    let repository = format!("https://github.com/{slug}");
    newest(&repository, &answer, &current, nightly, INSTALLER).ok_or(Unreachable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_notes_stay_short_and_lose_only_their_comments() {
        let kept = "## New\nSee <https://a.example/x> and `Vec<String>`, `vec![1]`.\n\n\
                    ```\n<!-- not a comment -->\n```\n\n![shot](https://a.example/s.png)";
        assert_eq!(plain_notes(kept), kept);
        assert_eq!(plain_notes("<!-- made by a tool -->\r\nFixes"), "Fixes");
        assert_eq!(
            plain_notes(&"é".repeat(9_000)).chars().count(),
            NOTES_LIMIT + 1
        );
        assert_eq!(plain_notes("  \n"), "");
    }

    #[test]
    fn many_releases_with_nested_pictures_are_read_quickly() {
        let body = format!("{}a](b){}", "![".repeat(900), "](c)".repeat(899));
        let releases: Vec<_> = (1..=20)
            .map(|minor| {
                serde_json::json!({
                    "assets": [{"name": "Perihelion.dmg"}],
                    "tag_name": format!("v1.{minor}.0"),
                    "body": body,
                })
            })
            .collect();
        let answer = serde_json::to_vec(&releases).unwrap();
        let started = std::time::Instant::now();
        let current = "1.0.0".parse().unwrap();
        let found = newest("https://github.com/o/r", &answer, &current, false, ".dmg");
        assert_eq!(found.unwrap().unwrap().notes, body);
        assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
    }

    #[test]
    fn versions_are_compared_by_semver_within_a_track() {
        let answer = br#"[
            {"assets":[{"name":"Perihelion.dmg"}],"tag_name":"v0.9.0"},
            {"assets":[{"name":"Perihelion.dmg"}],"tag_name":"v0.10.0","html_url":"https://elsewhere.example","body":"Fixes"},
            {"assets":[{"name":"Perihelion.dmg"}],"tag_name":"v0.11.0","draft":true},
            {"assets":[{"name":"Perihelion.dmg"}],"tag_name":"v0.12.0","prerelease":true},
            {"assets":[{"name":"Perihelion.dmg"}],"tag_name":"v0.13.0-nightly.20260102.1","prerelease":true},
            {"assets":[{"name":"Perihelion.dmg"}],"tag_name":"v0.13.0-nightly.20260102.10","prerelease":true},
            {"assets":[{"name":"Perihelion.dmg"}],"tag_name":"nonsense"},
            {"assets":[{"name":"Perihelion.dmg.sha256"}],"tag_name":"v0.14.0"},
            {"tag_name":"v0.15.0"}
        ]"#;
        let repo = "https://github.com/o/r";
        let at = |current: &str, nightly| {
            let current = current.parse().expect("version");
            newest(repo, answer, &current, nightly, ".dmg").expect("parsed")
        };
        let stable = at("0.1.0", false).expect("newer");
        assert_eq!(stable.version.to_string(), "0.10.0");
        assert_eq!(stable.url, "https://github.com/o/r/releases/tag/v0.10.0");
        assert_eq!(stable.notes, "Fixes");
        assert_eq!(at("0.10.0", false), None);
        assert_eq!(
            at("0.1.0", true).expect("nightly").version.to_string(),
            "0.13.0-nightly.20260102.10"
        );
        assert!(
            newest(
                repo,
                b"{\"message\":\"rate limit\"}",
                &"1.0.0".parse().expect("v"),
                false,
                ".dmg"
            )
            .is_none()
        );
        assert_eq!(slug("https://github.com/o/r.git"), Some("o/r"));
        assert_eq!(slug("https://example.com/o/r"), None);
        assert!(check_app("", "1.0.0", false).is_err());
    }
}
