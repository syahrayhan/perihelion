//! Side chats (`/side`, `/btw`): real, saved forks of a chat, listed under it
//! and nowhere else, as in T3 Code. They work in its folder with its permission
//! mode while it goes on working, and are archived and deleted with it.

use std::collections::HashMap;

use perihelion_core::{ItemStatus, Thread, ThreadId, ThreadStatus};

use crate::engine::Engine;
use crate::error::{Error, Result};

/// T3 Code's words to a side chat's agent, ahead of its first prompt.
pub const SIDE_CHAT_FRAMING: &str = "You are in a side chat beside the main thread. The main thread may still be running in the same worktree. Answer the user's questions; do not continue or redo the main thread's task.";

impl Engine {
    /// A side chat of `parent`: a fork that is listed under it and nowhere
    /// else, in its folder and permission mode. The parent may be at work.
    pub fn create_side_chat(&self, parent: &ThreadId, title: &str) -> Result<Thread> {
        let store = &self.inner.store;
        self.refuse_subagent(parent)?;
        if store.side_chat_parent(parent)?.is_some() {
            return Err(Error::Invalid("Side chats cannot start side chats.".into()));
        }
        if store.list_items(parent)?.is_empty() {
            return Err(Error::Invalid(
                "Side chats start after the first message.".into(),
            ));
        }
        let child = self.fork_thread(parent, None, title)?;
        if let Err(error) = store.mark_side_chat(&child.id, parent) {
            // Unmarked it would be a chat of its own in the sidebar.
            store.delete_thread(&child.id)?;
            return Err(error.into());
        }
        // Nothing finishes what was still being written when it was copied.
        for item in store.list_items(&child.id)? {
            if item.status == ItemStatus::InProgress {
                store.update_item_text_status(&item.id, &item.text, ItemStatus::Completed)?;
            }
        }
        Ok(child)
    }

    /// The chat `id` is a side chat of.
    pub fn side_chat_parent(&self, id: &ThreadId) -> Result<Option<ThreadId>> {
        Ok(self.inner.store.side_chat_parent(id)?)
    }

    /// The side chats of `parent` that are not archived, oldest first.
    pub fn side_chats(&self, parent: &ThreadId) -> Result<Vec<Thread>> {
        let mut chats = self.inner.store.side_chats_of(parent)?;
        chats.retain(|chat| chat.status != ThreadStatus::Archived);
        Ok(chats)
    }

    /// The side chats that are not archived, by the chat they are beside.
    pub fn side_chats_by_parent(&self) -> Result<HashMap<ThreadId, Vec<Thread>>> {
        let mut by_parent: HashMap<ThreadId, Vec<Thread>> = HashMap::new();
        for chat in self.inner.store.all_side_chats()? {
            if chat.status != ThreadStatus::Archived
                && let Some(parent) = chat.parent_thread_id.clone()
            {
                by_parent.entry(parent).or_default().push(chat);
            }
        }
        Ok(by_parent)
    }

    /// Deletes the side chat `id` if nobody wrote in it, and says whether it did.
    pub fn delete_unused_side_chat(&self, id: &ThreadId) -> Result<bool> {
        let store = &self.inner.store;
        if store.side_chat_parent(id)?.is_none()
            || !store.list_runs(id)?.is_empty()
            || self
                .pending_agent_requests()?
                .iter()
                .any(|request| request.thread_id == *id)
        {
            return Ok(false);
        }
        self.delete_thread(id, false)?;
        Ok(true)
    }
}
