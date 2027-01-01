//! The message of a turn that is being prepared, shown in the conversation
//! until the turn's own row is there, as in T3 Code. It is a picture of what is
//! on its way: it is in no list of items and is never stored.

use super::*;
use composer_attachments::AttachmentSelection;
use drafts::TurnMessage;
use perihelion_engine::UserMessageContext;
use std::path::Path;

/// A message about to be prepared, see [`Workspace::prepare_turn`].
pub(super) struct Sent {
    /// `None` for what the conversation does not show.
    picture: Option<Item>,
    /// A queued or scheduled message does not move a reader.
    follow: bool,
}

/// Chats whose turn is being planned or whose agent is starting, and the
/// message each shows meanwhile.
#[derive(Default)]
pub(super) struct Preparing {
    chats: HashSet<ThreadId>,
    messages: HashMap<ThreadId, Item>,
}

impl Preparing {
    pub fn insert(&mut self, chat: ThreadId) {
        self.chats.insert(chat);
    }

    pub fn extend(&mut self, chats: impl IntoIterator<Item = ThreadId>) {
        self.chats.extend(chats);
    }

    pub fn remove(&mut self, chat: &ThreadId) {
        self.pause(chat);
        self.settle(chat);
    }

    pub fn contains(&self, chat: &ThreadId) -> bool {
        self.chats.contains(chat)
    }

    pub fn is_empty(&self) -> bool {
        self.chats.is_empty()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.chats.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = &ThreadId> {
        self.chats.iter()
    }

    #[cfg(test)]
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn put(&mut self, message: Item) {
        self.messages.insert(message.thread_id.clone(), message);
    }

    /// Ends a wait that the same update may follow with the next step, which
    /// then keeps the message where it is. [`Self::settle`] follows.
    pub fn pause(&mut self, chat: &ThreadId) {
        self.chats.remove(chat);
    }

    /// Drops the message of a chat that no next step took up.
    pub fn settle(&mut self, chat: &ThreadId) {
        if !self.chats.contains(chat) {
            self.messages.remove(chat);
        }
    }

    /// Whether a message is shown, or was until a [`Self::pause`].
    pub fn has_message(&self, chat: &ThreadId) -> bool {
        self.messages.contains_key(chat)
    }

    pub fn is_picture(&self, item: &Item) -> bool {
        (self.messages.get(&item.thread_id)).is_some_and(|message| message.id == item.id)
    }

    /// The message to show after `items`: none once its own row is among them,
    /// as when the chat is read again before the agent has started.
    pub fn message_after(&self, chat: &ThreadId, items: &[Item]) -> Option<&Item> {
        let message = self.messages.get(chat).filter(|_| self.contains(chat))?;
        let arrived = (items.iter().rev())
            .take_while(|item| item.created_at >= message.created_at)
            .any(|item| {
                item.kind == ItemKind::UserMessage && !perihelion_engine::is_background_turn(item)
            });
        (!arrived).then_some(message)
    }
}

impl Workspace {
    /// Begins preparing the turn of `sent` in `chat`.
    pub(super) fn prepare_turn(&mut self, chat: &ThreadId, sent: Sent) {
        // A step that follows a wait does not move a reader a second time.
        let follow = sent.follow && !self.preparing.has_message(chat);
        self.preparing.insert(chat.clone());
        if let Some(picture) = sent.picture {
            self.preparing.put(picture);
        }
        // Follow the send now, not when async planning finishes: a later
        // marker click or wheel gesture must win, even as streaming starts.
        if follow && self.open.as_ref().is_some_and(|o| o.thread.id == *chat) {
            self.scroll_anim = None;
            self.transcript_scroll
                .set_follow_mode(gpui_kit::FollowMode::Tail);
        }
        for pane in self.panes_of(chat) {
            if follow || pane.at_bottom() {
                pane.scroll_to_bottom();
            }
        }
    }

    /// The row the turn's planning will write for `message`, as far as it is
    /// known before that. `workdir` is where its attached files are named from.
    pub(super) fn sent_of(&self, chat: &ThreadId, workdir: &Path, message: &TurnMessage) -> Sent {
        Sent {
            picture: self.picture_of(chat, workdir, message),
            follow: !matches!(
                message,
                TurnMessage::Queued(..) | TurnMessage::Task(_) | TurnMessage::Compact(_)
            ),
        }
    }

    fn picture_of(&self, chat: &ThreadId, workdir: &Path, message: &TurnMessage) -> Option<Item> {
        // A message that waited keeps its row's identity.
        let (id, at) = (self.preparing.messages.get(chat))
            .map(|m| (m.id.clone(), m.created_at))
            .unwrap_or_else(|| (ItemId::generate(), perihelion_core::now_ms()));
        let mut context = UserMessageContext::default();
        let (text, draft) = match message {
            TurnMessage::Compact(_) => return None,
            TurnMessage::Task(dispatch) => {
                context = context.sent_by_task(&dispatch.task.id, &dispatch.task.name);
                (dispatch.task.prompt.clone(), None)
            }
            TurnMessage::Composer(draft) | TurnMessage::Queued(draft, ..) => {
                let mut text = draft.prompt();
                if !self.settings.share_chats_with_agents {
                    text = references::without_chat_reading(text);
                }
                (text, Some(draft))
            }
            TurnMessage::Text(text)
            | TurnMessage::Typed(text)
            | TurnMessage::Said(text)
            | TurnMessage::App(text)
            | TurnMessage::CarryOn(text)
            | TurnMessage::Request { text, .. } => (text.clone(), None),
        };
        if let TurnMessage::Queued(_, _, Some(how), _) = message {
            context = context.steering(*how);
        }
        if let Some(draft) = draft {
            if let Some(reply) = draft.reply.as_ref().filter(|reply| reply.thread == *chat) {
                context = context.with_reply_to(reply.source.clone());
            }
            // Looks each file up, as a press on its chip does: nothing is read.
            let (files, more) = AttachmentSelection::from_draft(draft).record(workdir);
            context = context.with_sent_attachments(files, more);
        }
        let typed = message.is_typed();
        // A command or skill goes as it is.
        let text = if typed && text.starts_with(['/', '$']) {
            text
        } else {
            with_plan_prefix(&as_plain_message(typed, text), self.interaction_for(chat))
        };
        Some(context.pending_item(chat, id, text, at))
    }
}
