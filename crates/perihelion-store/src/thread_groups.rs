//! Thread groups and who is in them.

use perihelion_core::{ThreadId, TimestampMs};
use rusqlite::params;

use crate::{Result, Store};

/// A named set of chats, listed together in the sidebar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadGroup {
    pub id: String,
    pub name: String,
    pub created_at: TimestampMs,
    /// The first that joined comes first. Never empty.
    pub members: Vec<ThreadId>,
    /// The chosen icon, as the engine wrote it. Kept beside the group, so that
    /// an older version still reads the database.
    pub icon: Option<String>,
}

const ICON_KEY: &str = "thread_group_icon.";

/// Drops the groups nobody is left in.
const FORGET_EMPTY: &str =
    "DELETE FROM thread_groups WHERE id NOT IN (SELECT group_id FROM thread_group_members);
     DELETE FROM kv WHERE substr(key, 1, 18) = 'thread_group_icon.'
         AND substr(key, 19) NOT IN (SELECT id FROM thread_groups)";

impl Store {
    /// Every group with someone in it, the newest first.
    pub fn list_thread_groups(&self) -> Result<Vec<ThreadGroup>> {
        let conn = self.lock();
        let mut query = conn.prepare(
            "SELECT g.id, g.name, g.created_at, m.thread_id, i.value FROM thread_groups g
             JOIN thread_group_members m ON m.group_id = g.id
             LEFT JOIN kv i ON i.key = 'thread_group_icon.' || g.id
             ORDER BY g.created_at DESC, g.rowid DESC, m.joined_at, m.rowid",
        )?;
        let mut rows = query.query([])?;
        let mut groups: Vec<ThreadGroup> = Vec::new();
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let member = ThreadId(row.get(3)?);
            match groups.last_mut() {
                Some(group) if group.id == id => group.members.push(member),
                _ => groups.push(ThreadGroup {
                    id,
                    name: row.get(1)?,
                    created_at: row.get(2)?,
                    members: vec![member],
                    icon: row.get(4)?,
                }),
            }
        }
        Ok(groups)
    }

    /// Makes the group `id` of `members`, taking them out of the group they
    /// were in.
    pub fn create_thread_group(
        &self,
        id: &str,
        name: &str,
        members: &[ThreadId],
        now: TimestampMs,
    ) -> Result<()> {
        self.with_tx(|tx| {
            tx.execute(
                "INSERT INTO thread_groups (id, name, created_at) VALUES (?1, ?2, ?3)",
                params![id, name, now],
            )?;
            for member in members {
                join(tx, member, id, now)?;
            }
            tx.execute_batch(FORGET_EMPTY)?;
            Ok(())
        })
    }

    /// Puts each chat at the end of the group `id`; one already in it keeps
    /// its place.
    pub fn join_thread_group(
        &self,
        id: &str,
        members: &[ThreadId],
        now: TimestampMs,
    ) -> Result<()> {
        self.with_tx(|tx| {
            for member in members {
                join(tx, member, id, now)?;
            }
            tx.execute_batch(FORGET_EMPTY)?;
            Ok(())
        })
    }

    pub fn leave_thread_group(&self, members: &[ThreadId]) -> Result<()> {
        self.with_tx(|tx| {
            for member in members {
                tx.execute(
                    "DELETE FROM thread_group_members WHERE thread_id = ?1",
                    params![member.as_str()],
                )?;
            }
            tx.execute_batch(FORGET_EMPTY)?;
            Ok(())
        })
    }

    pub fn rename_thread_group(&self, id: &str, name: &str) -> Result<()> {
        self.lock().execute(
            "UPDATE thread_groups SET name = ?2 WHERE id = ?1",
            params![id, name],
        )?;
        Ok(())
    }

    /// Ungroups every chat of `id`. The chats stay as they are.
    pub fn dissolve_thread_group(&self, id: &str) -> Result<()> {
        self.with_tx(|tx| {
            tx.execute("DELETE FROM thread_groups WHERE id = ?1", params![id])?;
            tx.execute_batch(FORGET_EMPTY)?;
            Ok(())
        })
    }

    /// Sets the icon of the group `id`; `None` takes it away.
    pub fn set_thread_group_icon(&self, id: &str, icon: Option<&str>) -> Result<()> {
        let key = format!("{ICON_KEY}{id}");
        match icon {
            Some(icon) => self.set_setting(&key, icon),
            None => self.delete_setting(&key).map(drop),
        }
    }
}

fn join(
    tx: &rusqlite::Transaction<'_>,
    thread: &ThreadId,
    group: &str,
    now: TimestampMs,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO thread_group_members (thread_id, group_id, joined_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(thread_id) DO UPDATE SET group_id = ?2, joined_at = ?3
         WHERE group_id != ?2",
        params![thread.as_str(), group, now],
    )?;
    Ok(())
}
