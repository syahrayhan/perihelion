//! What "Perihelion Wrapped" counts from: one year's messages, turns and
//! sessions, read in one go. No message text but the few words that tell who
//! wrote it.

use std::collections::HashSet;

use crate::{Result, Store};

/// A message filed as the user's. Some were written by the app or an agent;
/// `head` and `detail` tell which.
#[derive(Clone, Debug, Default)]
pub struct WrappedMessage {
    pub thread_id: String,
    pub created_at: i64,
    /// The first words, without leading blanks.
    pub head: String,
    pub detail: Option<String>,
    pub session_id: String,
}

#[derive(Clone, Debug, Default)]
pub struct WrappedRun {
    pub thread_id: String,
    pub session_id: String,
    pub started_at: i64,
    pub finished_at: i64,
    pub interrupted: bool,
}

#[derive(Clone, Debug, Default)]
pub struct WrappedSession {
    pub id: String,
    pub thread_id: String,
    pub provider: String,
    pub model: String,
    pub native_session_id: Option<String>,
    /// What the agent reported, in millionths of a dollar; `None` in another currency.
    pub cost_micros: Option<i64>,
    pub created_at: i64,
}

#[derive(Clone, Debug, Default)]
pub struct WrappedRows {
    /// Oldest first.
    pub messages: Vec<WrappedMessage>,
    pub runs: Vec<WrappedRun>,
    pub sessions: Vec<WrappedSession>,
    /// Ids sessions gave up: the id, and the session that had it.
    pub past_natives: Vec<(String, String)>,
    /// Chats that are an agent's own subagents.
    pub subagent_threads: HashSet<String>,
}

impl Store {
    /// Everything between `from` and `until`, both in milliseconds, `until` excluded.
    pub fn wrapped_rows(&self, from: i64, until: i64) -> Result<WrappedRows> {
        self.with_reader(|conn| {
            // Imported history has no run: it was typed in another app. A merged-back fork's
            // messages are copies of the fork's own.
            let mut statement = conn.prepare(
                "SELECT thread_id, created_at, substr(ltrim(text, char(9, 10, 13, 32)), 1, 64), \
                        detail, session_id \
                 FROM items \
                 WHERE kind = 'user_message' AND run_id IS NOT NULL AND session_id IS NOT NULL \
                   AND created_at >= ?1 AND created_at < ?2 \
                   AND run_id NOT IN (SELECT run_id FROM items WHERE kind = 'handoff_marker' \
                                      AND run_id IS NOT NULL AND detail LIKE '%\"merge_back\"%') \
                 ORDER BY created_at, seq",
            )?;
            let messages = statement
                .query_map([from, until], |row| {
                    Ok(WrappedMessage {
                        thread_id: row.get(0)?,
                        created_at: row.get(1)?,
                        head: row.get(2)?,
                        detail: row.get(3)?,
                        session_id: row.get(4)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
            let mut statement = conn.prepare(
                "SELECT thread_id, session_id, started_at, finished_at, status = 'interrupted' \
                 FROM runs \
                 WHERE finished_at > started_at AND finished_at >= ?1 AND finished_at < ?2",
            )?;
            let runs = statement
                .query_map([from, until], |row| {
                    Ok(WrappedRun {
                        thread_id: row.get(0)?,
                        session_id: row.get(1)?,
                        started_at: row.get(2)?,
                        finished_at: row.get(3)?,
                        interrupted: row.get(4)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
            // A cost in another currency is not one in dollars; the session's messages count.
            let mut statement = conn.prepare(
                "SELECT id, thread_id, provider, model, native_session_id, \
                        CASE WHEN cost_currency IS NULL OR cost_currency = 'USD' \
                             THEN cost_micros END, \
                        created_at \
                 FROM provider_sessions",
            )?;
            let sessions = statement
                .query_map([], |row| {
                    Ok(WrappedSession {
                        id: row.get(0)?,
                        thread_id: row.get(1)?,
                        provider: row.get(2)?,
                        model: row.get(3)?,
                        native_session_id: row.get(4)?,
                        cost_micros: row.get(5)?,
                        created_at: row.get(6)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
            let mut statement = conn.prepare(
                "SELECT substr(key, 13), value FROM kv \
                 WHERE key >= 'past_native:' AND key < 'past_native;'",
            )?;
            let past_natives = statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let mut statement = conn.prepare("SELECT thread_id FROM subagents")?;
            let subagent_threads = statement
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(WrappedRows {
                messages,
                runs,
                sessions,
                past_natives,
                subagent_threads,
            })
        })
    }

    /// Changes whenever what [`Store::wrapped_rows`] reads does.
    pub fn wrapped_fingerprint(&self) -> Result<[i64; 4]> {
        self.with_conn(|conn| {
            Ok(conn.query_row(
                "SELECT (SELECT coalesce(max(seq), 0) FROM items), \
                        (SELECT count(*) FROM threads), \
                        (SELECT coalesce(max(finished_at), 0) FROM runs), \
                        (SELECT coalesce(sum(cost_micros), 0) FROM provider_sessions)",
                [],
                |row| Ok([row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?]),
            )?)
        })
    }
}
