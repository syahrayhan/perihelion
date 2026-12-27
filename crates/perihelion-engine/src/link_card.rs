//! What the card over a pull request or issue link says. The address comes from a
//! reply, so it is only looked up on the host of the chat's repository,
//! github.com or gitlab.com, through the sign-ins the app already uses; the
//! address itself is never fetched.

use perihelion_core::ThreadId;
use perihelion_git::{ItemRef, PrState, RepoId};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::trackers::{TrackerKind, parse_issue_url};
use crate::{Engine, Error, Result};

/// Hosts whose own command line tool holds the user's sign-in.
const PUBLIC_HOSTS: [&str; 2] = ["github.com", "gitlab.com"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardState {
    Open,
    Draft,
    Merged,
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkCard {
    /// The repository, or the tracker.
    pub scope: String,
    /// `#12`, or an issue's key.
    pub reference: String,
    pub issue: bool,
    pub state: CardState,
    /// The state as the host names it.
    pub state_label: String,
    pub title: String,
    pub author: String,
    /// When it was opened, in milliseconds since 1970.
    pub opened_ms: Option<u64>,
}

/// Whether a card can be asked for `url`.
pub fn previews_link(url: &str) -> bool {
    ItemRef::parse(url).is_some() || parse_issue_url(url).is_some()
}

fn known_host(repo: &RepoId, origin: Option<&RepoId>) -> bool {
    origin.is_some_and(|origin| repo.domain.eq_ignore_ascii_case(&origin.domain))
        || PUBLIC_HOSTS
            .iter()
            .any(|host| repo.domain.eq_ignore_ascii_case(host))
}

fn opened_ms(at: &str) -> Option<u64> {
    let at = OffsetDateTime::parse(at, &Rfc3339).ok()?;
    u64::try_from(at.unix_timestamp_nanos() / 1_000_000).ok()
}

impl Engine {
    /// The card of `url` in `chat`. Runs a command or a request, so call it off
    /// the UI thread.
    pub fn link_card(&self, chat: &ThreadId, url: &str) -> Result<LinkCard> {
        if let Some(link) = parse_issue_url(url) {
            return self.tracker_card(chat, &link.kind, &link.site, &link.key);
        }
        let item = ItemRef::parse(url)
            .filter(|item| known_host(&item.repo, self.origin_of(chat).ok().as_ref()))
            .ok_or_else(|| Error::Invalid("not a host this chat reads".into()))?;
        let dir = self.workdir_of(chat)?;
        let number = item.number;
        if item.issue {
            let detail = perihelion_git::issue_detail(&dir, &item.repo, number)?;
            let state = if detail.closed {
                CardState::Closed
            } else {
                CardState::Open
            };
            return Ok(LinkCard {
                scope: item.repo.path,
                reference: format!("#{number}"),
                issue: true,
                state,
                state_label: if detail.closed { "Closed" } else { "Open" }.into(),
                title: detail.info.title,
                author: detail.author,
                opened_ms: opened_ms(&detail.info.facts.created_at),
            });
        }
        let detail = perihelion_git::pr_detail_in(&dir, Some(&item.repo), number)?;
        let (state, label) = match detail.state {
            PrState::Open => (CardState::Open, "Open"),
            PrState::Draft => (CardState::Draft, "Draft"),
            PrState::Merged => (CardState::Merged, "Merged"),
            PrState::Closed => (CardState::Closed, "Closed"),
        };
        Ok(LinkCard {
            scope: detail.repository.path,
            reference: format!("#{number}"),
            issue: false,
            state,
            state_label: label.into(),
            title: detail.info.title,
            author: detail.author,
            opened_ms: opened_ms(&detail.created_at),
        })
    }

    /// An issue of the tracker the chat's project reads.
    fn tracker_card(
        &self,
        chat: &ThreadId,
        kind: &TrackerKind,
        site: &str,
        key: &str,
    ) -> Result<LinkCard> {
        let project = self.thread_of(chat)?.project_id;
        let account = self
            .tracker_binding(&project)?
            .map(|binding| binding.account)
            .and_then(|id| {
                let accounts = self.tracker_accounts().ok()?;
                accounts.into_iter().find(|account| {
                    account.id == id
                        && account.kind == *kind
                        && (*kind != TrackerKind::Jira || account.site.eq_ignore_ascii_case(site))
                })
            })
            .ok_or_else(|| Error::Invalid("no tracker of this project has that issue".into()))?;
        let detail = self.tracker_issue(&account.id, key)?;
        // Another workspace's key can name an issue of this one.
        if !(parse_issue_url(&detail.info.url))
            .is_some_and(|found| found.site.eq_ignore_ascii_case(site))
        {
            return Err(Error::Invalid("that issue is in another workspace".into()));
        }
        Ok(LinkCard {
            scope: match kind {
                TrackerKind::Linear => "Linear",
                TrackerKind::Jira => "Jira",
            }
            .into(),
            reference: detail.info.key,
            issue: true,
            state: if detail.info.closed {
                CardState::Closed
            } else {
                CardState::Open
            },
            state_label: detail.info.state,
            title: detail.info.title,
            author: detail.author,
            opened_ms: opened_ms(&detail.info.facts.created_at),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_chats_host_and_the_public_ones_are_asked() {
        let repo = |url| ItemRef::parse(url).unwrap().repo;
        let origin = repo("https://git.example.com/o/r/pull/1");
        assert!(known_host(&repo("https://github.com/a/b/pull/2"), None));
        assert!(known_host(
            &repo("https://git.example.com/x/y/pull/2"),
            Some(&origin)
        ));
        assert!(!known_host(&repo("https://evil.example/a/b/pull/2"), None));
        assert!(!known_host(
            &repo("https://github.com.evil.example/a/b/pull/2"),
            Some(&origin)
        ));
        assert!(previews_link("https://github.com/o/r/issues/7"));
        assert!(previews_link("https://linear.app/acme/issue/ENG-1"));
        assert!(!previews_link("https://example.com/o/r"));
    }

    #[test]
    fn a_time_of_the_host_reads_as_milliseconds() {
        assert_eq!(opened_ms("1970-01-01T00:00:01Z"), Some(1000));
        assert_eq!(opened_ms(""), None);
    }
}
