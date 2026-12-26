//! The addresses the user opened in the browser pane, kept per project for the empty tab.

use std::collections::BTreeMap;

use perihelion_core::{ProjectId, TimestampMs, now_ms};
use serde::{Deserialize, Serialize};
use url::{Host, Url};

use crate::engine::Engine;
use crate::error::{Error, Result};

/// T3 Code's bounds.
const PER_PROJECT: usize = 50;
const PROJECTS: usize = 20;
const MAX_URL: usize = 2048;
const MAX_TITLE: usize = 512;
const KEY: &str = "browser_history";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub url: String,
    pub visited_ms: TimestampMs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

type History = BTreeMap<String, Vec<HistoryEntry>>;

/// `url` as kept: a web page without the name and password it carried.
fn kept(url: &str) -> Option<String> {
    let mut url = Url::parse(url).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let _ = url.set_username("");
    let _ = url.set_password(None);
    Some(url.into()).filter(|url: &String| url.len() <= MAX_URL)
}

/// One page under any of this machine's names is one entry.
fn same_entry(url: &str) -> Option<Url> {
    let mut url = Url::parse(url).ok()?;
    let local = match url.host()? {
        Host::Domain(name) => name == "localhost" || name.ends_with(".localhost"),
        Host::Ipv4(ip) => ip.is_loopback() || ip.is_unspecified(),
        Host::Ipv6(ip) => ip.is_loopback() || ip.is_unspecified(),
    };
    if local {
        url.set_host(Some("localhost")).ok()?;
    }
    Some(url)
}

fn visit(history: &mut History, project: &str, url: &str, at: TimestampMs) {
    let Some(url) = kept(url) else { return };
    let entries = history.entry(project.to_owned()).or_default();
    let key = same_entry(&url);
    let found = entries
        .iter()
        .position(|entry| same_entry(&entry.url) == key);
    let mut entry = match found {
        Some(index) => entries.remove(index),
        None => HistoryEntry {
            url,
            visited_ms: at,
            title: None,
        },
    };
    entry.visited_ms = at;
    entries.insert(0, entry);
    entries.truncate(PER_PROJECT);
    while history.len() > PROJECTS {
        let oldest = history
            .iter()
            .min_by_key(|(_, entries)| entries.first().map_or(0, |entry| entry.visited_ms))
            .map(|(project, _)| project.clone());
        let Some(oldest) = oldest else { break };
        history.remove(&oldest);
    }
}

impl Engine {
    fn saved_browser_history(&self) -> Result<History> {
        // A history that cannot be read is lost rather than in the way.
        Ok(self
            .store()
            .get_setting(KEY)?
            .and_then(|saved| serde_json::from_str(&saved).ok())
            .unwrap_or_default())
    }

    fn change_browser_history(&self, change: impl FnOnce(&mut History)) -> Result<()> {
        let mut history = self.saved_browser_history()?;
        let before = history.clone();
        change(&mut history);
        if history == before {
            return Ok(());
        }
        let json = serde_json::to_string(&history)
            .map_err(|_| Error::Invalid("Couldn't save the browser history".into()))?;
        Ok(self.store().set_setting(KEY, &json)?)
    }

    /// The addresses opened in `project`, newest first.
    pub fn browser_history(&self, project: &ProjectId) -> Vec<HistoryEntry> {
        self.saved_browser_history()
            .ok()
            .and_then(|mut history| history.remove(&project.to_string()))
            .unwrap_or_default()
    }

    pub fn record_browser_visit(&self, project: &ProjectId, url: &str) -> Result<()> {
        self.change_browser_history(|history| visit(history, &project.to_string(), url, now_ms()))
    }

    /// Names the entry for `url`, if there is one.
    pub fn set_browser_title(&self, project: &ProjectId, url: &str, title: &str) -> Result<()> {
        let title: String = title
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(MAX_TITLE)
            .collect();
        let Some(key) = kept(url).and_then(|url| same_entry(&url)) else {
            return Ok(());
        };
        if title.is_empty() {
            return Ok(());
        }
        self.change_browser_history(|history| {
            if let Some(entry) = history
                .get_mut(&project.to_string())
                .into_iter()
                .flatten()
                .find(|entry| same_entry(&entry.url).as_ref() == Some(&key))
            {
                entry.title = Some(title);
            }
        })
    }

    pub fn remove_browser_history(&self, project: &ProjectId, url: &str) -> Result<()> {
        self.change_browser_history(|history| {
            if let Some(entries) = history.get_mut(&project.to_string()) {
                entries.retain(|entry| entry.url != url);
                if entries.is_empty() {
                    history.remove(&project.to_string());
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_visit_moves_to_the_front_and_the_history_stays_bounded() {
        let mut history = History::new();
        visit(&mut history, "a", "http://localhost:3000/x", 1);
        visit(&mut history, "a", "https://user:secret@example.com/", 2);
        visit(&mut history, "a", "http://127.0.0.1:3000/x", 3);
        let urls: Vec<_> = history["a"].iter().map(|e| e.url.as_str()).collect();
        assert_eq!(urls, ["http://localhost:3000/x", "https://example.com/"]);
        for page in ["file:///etc/passwd", "javascript:alert(1)", "nonsense"] {
            visit(&mut history, "a", page, 4);
        }
        assert_eq!(history["a"].len(), 2);
        for n in 0..60 {
            visit(
                &mut history,
                "a",
                &format!("https://example.com/{n}"),
                5 + n,
            );
        }
        assert_eq!(history["a"].len(), PER_PROJECT);
        for n in 0..25 {
            visit(
                &mut history,
                &format!("p{n}"),
                "https://example.com/",
                100 + n,
            );
        }
        assert_eq!(history.len(), PROJECTS);
        assert!(!history.contains_key("a"), "the oldest project left");
    }

    #[test]
    fn an_address_is_kept_named_and_removed_per_project() {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let [one, two] = ["one", "two"].map(|id| ProjectId::from(id.to_owned()));
        engine
            .record_browser_visit(&one, "https://example.com/")
            .unwrap();
        engine
            .set_browser_title(&one, "https://example.com/", " The\nexample ")
            .unwrap();
        engine
            .set_browser_title(&one, "https://elsewhere.example/", "Not visited")
            .unwrap();
        let kept = engine.browser_history(&one);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].title.as_deref(), Some("Theexample"));
        assert!(engine.browser_history(&two).is_empty());
        engine.remove_browser_history(&one, &kept[0].url).unwrap();
        assert!(engine.browser_history(&one).is_empty());
    }
}
