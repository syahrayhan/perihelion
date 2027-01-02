//! Opt-in editor recovery. Keep this outside history/search and the agent API.

use crate::{Result, Store};
use perihelion_core::{ReplyContext, ThreadId};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

pub(crate) const DRAFT_PREFIX: &str = "composer_draft:v1:";
/// Drafts waiting behind a chat's unsent one. Under [`DRAFT_PREFIX`], so
/// turning recovery off clears these too.
pub(crate) const SPARES_PREFIX: &str = "composer_draft:v1:spares:";
const APP_SETTINGS_KEY: &str = "app_settings";
/// The follow-ups waiting in a chat's queue. Not under [`DRAFT_PREFIX`]: they
/// were sent, so turning draft recovery off keeps them.
pub const QUEUE_PREFIX: &str = "queued:v1:";
/// Key prefix of a queue that could not be read, set aside.
pub const QUEUE_ASIDE_PREFIX: &str = "queued-aside:v1:";
/// Key prefix of each chat's goal.
pub const GOAL_PREFIX: &str = "goal:v1:";
/// Key prefix of each chat stopped on a usage limit.
pub const RESUME_PREFIX: &str = "resume:v1:";

/// A file attached to a saved or stashed message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedFile {
    pub path: std::path::PathBuf,
    /// Perihelion's own copy, in its folder, of a file that may not last.
    pub copy: Option<String>,
    /// The window a SnapShot pictured, as the desktop app serializes it. Text,
    /// so that one that can't be read does not take the draft with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snap: Option<String>,
}

/// The editable text, its attached files, a same-thread reply and review comments
/// may cross a process restart.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedComposerDraft {
    pub text: String,
    pub reply: Option<ReplyContext>,
    /// Review comments waiting to be sent, as the desktop app serializes them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comments: Vec<serde_json::Value>,
    /// Review comments still being typed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comment_boxes: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<SavedFile>,
    /// Attached chats and pull requests that hold no quoted text, as the desktop app
    /// serializes them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<serde_json::Value>,
    /// The text is a workflow's template, which calls no skill.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub template: bool,
}

/// A follow-up waiting in a chat's queue.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedQueued {
    pub draft: SavedComposerDraft,
    /// It starts a fresh session.
    #[serde(default)]
    pub fresh: bool,
    /// The chat whose agent wrote it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<ThreadId>,
    /// How it was to steer the turn, as the engine serializes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steer: Option<serde_json::Value>,
    /// The app or an agent wrote it, not the user.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_app: bool,
    /// The agent may already have it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub maybe_sent: bool,
    /// The agent, model and options it was queued with, as the desktop app
    /// writes a chat's pick.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pick: Option<String>,
}

impl Store {
    /// The waiting follow-ups of `thread`, in sending order.
    pub fn queued_messages(&self, thread: &ThreadId) -> Result<Vec<SavedQueued>> {
        let raw = self.get_setting(&format!("{QUEUE_PREFIX}{thread}"))?;
        Ok(raw
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?
            .unwrap_or_default())
    }

    pub fn save_queued_messages(&self, thread: &ThreadId, queued: &[SavedQueued]) -> Result<()> {
        let key = format!("{QUEUE_PREFIX}{thread}");
        if queued.is_empty() {
            self.delete_setting(&key)?;
            return Ok(());
        }
        let value = serde_json::to_string(queued)?;
        self.with_conn(|conn| {
            // A chat that was deleted meanwhile gets nothing back.
            conn.execute(
                "INSERT INTO kv (key, value) SELECT ?1, ?2 WHERE EXISTS (
                    SELECT 1 FROM threads WHERE id = ?3
                ) ON CONFLICT(key) DO UPDATE SET value = excluded.value WHERE value != excluded.value",
                params![key, value, thread.as_str()],
            )?;
            Ok(())
        })
    }

    /// Moves a queue that can't be read out of the way of the next one, one
    /// per chat.
    pub fn set_queued_messages_aside(&self, thread: &ThreadId) -> Result<()> {
        let key = format!("{QUEUE_PREFIX}{thread}");
        if let Some(raw) = self.get_setting(&key)? {
            self.set_setting(&format!("{QUEUE_ASIDE_PREFIX}{thread}"), &raw)?;
            self.delete_setting(&key)?;
        }
        Ok(())
    }

    /// The chats that have follow-ups waiting.
    pub fn threads_with_queues(&self) -> Result<Vec<ThreadId>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare("SELECT threads.id FROM threads JOIN kv ON kv.key = ?1 || threads.id")?;
            let ids = stmt.query_map([QUEUE_PREFIX], |row| Ok(row.get::<_, String>(0)?.into()))?;
            Ok(ids.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn saved_composer_draft(&self, thread: &ThreadId) -> Result<Option<SavedComposerDraft>> {
        let key = format!("{DRAFT_PREFIX}{thread}");
        let raw: Option<String> = self.with_conn(|conn| {
            Ok(conn
                .query_row("SELECT value FROM kv WHERE key = ?1", [&key], |row| {
                    row.get(0)
                })
                .optional()?)
        })?;
        Ok(raw.as_deref().map(serde_json::from_str).transpose()?)
    }

    /// The chats that have a saved draft, or only one kept beside it.
    pub fn threads_with_drafts(&self) -> Result<Vec<ThreadId>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT DISTINCT threads.id FROM threads \
                 JOIN kv ON kv.key IN (?1 || threads.id, ?2 || threads.id)",
            )?;
            let ids = stmt.query_map([DRAFT_PREFIX, SPARES_PREFIX], |row| {
                Ok(row.get::<_, String>(0)?.into())
            })?;
            Ok(ids.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn save_composer_draft(&self, thread: &ThreadId, draft: &SavedComposerDraft) -> Result<()> {
        let key = format!("{DRAFT_PREFIX}{thread}");
        if *draft == SavedComposerDraft::default() {
            self.delete_setting(&key)?;
            return Ok(());
        }

        self.keep_draft(thread, &key, &serde_json::to_string(draft)?)
    }

    pub fn spare_composer_drafts(&self, thread: &ThreadId) -> Result<Vec<SavedComposerDraft>> {
        let raw = self.get_setting(&format!("{SPARES_PREFIX}{thread}"))?;
        Ok(raw
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?
            .unwrap_or_default())
    }

    pub fn save_spare_composer_drafts(
        &self,
        thread: &ThreadId,
        drafts: &[SavedComposerDraft],
    ) -> Result<()> {
        let key = format!("{SPARES_PREFIX}{thread}");
        if drafts.is_empty() {
            self.delete_setting(&key)?;
            return Ok(());
        }
        self.keep_draft(thread, &key, &serde_json::to_string(drafts)?)
    }

    fn keep_draft(&self, thread: &ThreadId, key: &str, value: &str) -> Result<()> {
        self.with_conn(|conn| {
            // A window can finish handling an event after the thread was removed.
            // It must not recreate a draft with no owner.
            conn.execute(
                "INSERT INTO kv (key, value) SELECT ?1, ?2 WHERE EXISTS (
                    SELECT 1 FROM threads WHERE id = ?3
                ) AND (?5 OR EXISTS (
                    SELECT 1 FROM kv WHERE key = ?4
                    AND json_extract(CASE WHEN json_valid(value) THEN value END,
                                     '$.recover_composer_drafts') = 1
                )) ON CONFLICT(key) DO UPDATE SET value = excluded.value WHERE value != excluded.value",
                params![
                    key,
                    value,
                    thread.as_str(),
                    APP_SETTINGS_KEY,
                    self.drafts_by_policy.load(std::sync::atomic::Ordering::Relaxed)
                ],
            )?;
            Ok(())
        })
    }

    /// Update the app setting and clear recovery data in the same transaction.
    /// A failed cleanup must not leave the user seeing recovery as disabled.
    pub fn save_settings_without_composer_drafts(&self, value: &str) -> Result<()> {
        self.with_tx(|tx| {
            tx.execute(
                "DELETE FROM kv WHERE substr(key, 1, length(?1)) = ?1",
                [DRAFT_PREFIX],
            )?;
            tx.execute(
                "INSERT INTO kv (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![APP_SETTINGS_KEY, value],
            )?;
            Ok(())
        })
    }
}
