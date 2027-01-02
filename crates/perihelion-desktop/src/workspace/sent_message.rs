//! The message of a turn that is being prepared, shown in the conversation
//! until the turn's own row is there, as in T3 Code. It is a picture of what is
//! on its way: it is in no list of items and is never stored.

use super::*;
use composer_attachments::AttachmentSelection;
use drafts::TurnMessage;
use perihelion_engine::UserMessageContext;
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// A message about to be prepared, see [`Workspace::prepare_turn`].
pub(super) struct Sent {
    /// `None` for what the conversation does not show.
    picture: Option<Shown>,
    /// A queued or scheduled message does not move a reader.
    follow: bool,
}

/// The picture of a message on its way.
#[derive(Clone)]
pub(super) struct Shown {
    pub item: Item,
    /// Where its files were looked up.
    pub workdir: PathBuf,
    /// It starts a fresh session, so its row comes below a divider.
    pub fresh: bool,
}

/// Chats whose turn is being planned or whose agent is starting, and the
/// message each shows meanwhile.
#[derive(Default)]
pub(super) struct Preparing {
    chats: HashSet<ThreadId>,
    messages: HashMap<ThreadId, Shown>,
    /// How high the divider of the message on its way was last drawn, with the
    /// space above it.
    pub divider: Rc<Cell<Pixels>>,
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

    pub fn put(&mut self, shown: Shown) {
        self.messages.insert(shown.item.thread_id.clone(), shown);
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
        self.message_id(&item.thread_id) == Some(&item.id)
    }

    pub fn message_id(&self, chat: &ThreadId) -> Option<&ItemId> {
        self.messages.get(chat).map(|shown| &shown.item.id)
    }

    pub fn starts_session(&self, chat: &ThreadId) -> bool {
        self.messages.get(chat).is_some_and(|shown| shown.fresh)
    }

    /// The message to show after `items`: none once its own row is among them,
    /// as when the chat is read again before the agent has started.
    pub fn message_after(&self, chat: &ThreadId, items: &[Item]) -> Option<&Item> {
        self.unarrived(chat, items).filter(|_| self.contains(chat))
    }

    /// [`Self::message_after`], also between a [`Self::pause`] and its next step.
    pub fn unarrived(&self, chat: &ThreadId, items: &[Item]) -> Option<&Item> {
        let message = &self.messages.get(chat)?.item;
        self.arrived(chat, items).is_none().then_some(message)
    }

    /// The row of the message of `chat`, once it is among `items`.
    pub fn arrived<'a>(&self, chat: &ThreadId, items: &'a [Item]) -> Option<&'a Item> {
        let message = &self.messages.get(chat)?.item;
        (items.iter().rev())
            .take_while(|item| item.created_at >= message.created_at)
            .filter(|item| {
                item.kind == ItemKind::UserMessage && !perihelion_engine::is_background_turn(item)
            })
            .last()
    }

    /// What stands above the message on its way in its own divider, which is a
    /// row of its own once the message has its row.
    pub fn above_message(&self, chat: &ThreadId, items: &[Item]) -> Pixels {
        let divided = self.unarrived(chat, items).is_some()
            && self.starts_session(chat)
            && fresh_session::divides(items);
        if divided { self.divider.get() } else { px(0.) }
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

    fn picture_of(&self, chat: &ThreadId, workdir: &Path, message: &TurnMessage) -> Option<Shown> {
        let waited = self.preparing.messages.get(chat);
        // A wait hands its message on: its files are looked up once per folder.
        if let Some(shown) = waited.filter(|shown| shown.workdir == workdir) {
            return Some(shown.clone());
        }
        // A message that waited keeps its row's identity.
        let (id, at) = waited
            .map(|m| (m.item.id.clone(), m.item.created_at))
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
        Some(Shown {
            item: context.pending_item(chat, id, text, at),
            workdir: workdir.into(),
            fresh: self.starts_fresh(chat, message),
        })
    }
}
