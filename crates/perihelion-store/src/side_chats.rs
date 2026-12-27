//! The mark of a side chat: a fork listed under the chat it was asked beside,
//! and nowhere else. A `kv` row per side chat names that chat, so no new
//! database version is needed; deleting the side chat takes the row along.

use perihelion_core::{Thread, ThreadId};

use crate::threads::{THREAD_COLS, thread_from_row};
use crate::{Result, Store};

/// Heads the `kv` key of the mark; the chat's id follows.
pub(crate) const SIDE_CHAT_PREFIX: &str = "side_chat:";

/// Leaves side chats out of a query on `threads`. One without its parent, which
/// a version that does not know them may have deleted, is a chat like any other.
pub(crate) const NOT_A_SIDE_CHAT: &str = "(threads.parent_thread_id IS NULL \
     OR NOT EXISTS (SELECT 1 FROM kv WHERE kv.key = 'side_chat:' || threads.id))";

impl Store {
    pub fn mark_side_chat(&self, id: &ThreadId, parent: &ThreadId) -> Result<()> {
        self.set_setting(&format!("{SIDE_CHAT_PREFIX}{id}"), parent.as_str())
    }

    /// The chat `id` is a side chat of. `None` too once that chat is gone, as in the lists.
    pub fn side_chat_parent(&self, id: &ThreadId) -> Result<Option<ThreadId>> {
        if self
            .get_setting(&format!("{SIDE_CHAT_PREFIX}{id}"))?
            .is_none()
        {
            return Ok(None);
        }
        Ok(self.get_thread(id)?.and_then(|side| side.parent_thread_id))
    }

    /// Every side chat, oldest first, archived ones too.
    pub fn all_side_chats(&self) -> Result<Vec<Thread>> {
        self.with_conn(|conn| {
            let mut statement = conn.prepare_cached(&format!(
                "SELECT {THREAD_COLS} FROM threads
                 WHERE parent_thread_id IS NOT NULL
                 AND EXISTS (SELECT 1 FROM kv WHERE kv.key = '{SIDE_CHAT_PREFIX}' || threads.id)
                 ORDER BY created_at, id"
            ))?;
            let rows = statement.query_map([], thread_from_row)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// The side chats of `parent`, oldest first, archived ones too.
    pub fn side_chats_of(&self, parent: &ThreadId) -> Result<Vec<Thread>> {
        self.with_conn(|conn| {
            let mut statement = conn.prepare_cached(&format!(
                "SELECT {THREAD_COLS} FROM threads WHERE parent_thread_id = ?1
                 AND EXISTS (SELECT 1 FROM kv WHERE kv.key = '{SIDE_CHAT_PREFIX}' || threads.id)
                 ORDER BY created_at, id"
            ))?;
            let rows = statement.query_map([parent.as_str()], thread_from_row)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }
}
