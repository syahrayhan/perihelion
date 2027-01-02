//! Chat navigation remembers the visible history item, not a pixel offset
//! measured in a different conversation or an outdated row index.
use super::*;

type RowOf = (ItemId, std::mem::Discriminant<transcript::Row>);

enum Anchor {
    /// The top item and the kind of row that drew it, and how far into that row.
    Row(RowOf, Pixels),
    /// The row below the history, with the message on its way.
    Below {
        /// That message, by its id as it is now.
        message: ItemId,
        /// See [`sent_message::Preparing::above_message`].
        above: Pixels,
        offset: Pixels,
    },
    /// The same once the message, on its way still, has this row above it.
    BelowRow(ItemId, Pixels),
}

pub(super) struct ViewPosition {
    anchor: Option<Anchor>,
    expanded: HashSet<ItemId>,
    expanded_runs: HashSet<ItemId>,
}

/// Where a reader `offset` into the message on its way stands once `row` is its
/// row. `above` of the offset was its divider, the row before that.
pub(super) fn place_in_message(
    items: &[Item],
    rows: &transcript::Rows,
    row: &ItemId,
    above: Pixels,
    offset: Pixels,
) -> Option<gpui_kit::ListOffset> {
    let at = items.iter().position(|item| item.id == *row)?;
    let (at, offset_in_item) = if offset < above {
        (at.saturating_sub(1), offset)
    } else {
        (at, offset - above)
    };
    Some(gpui_kit::ListOffset {
        item_ix: rows.row_for(at),
        offset_in_item,
    })
}

impl Workspace {
    /// The message on its way in `chat` has the row `row`: what the reader
    /// opened in it stays open there, and a place saved in it points there.
    pub(super) fn message_landed(&mut self, chat: &ThreadId, row: &ItemId) {
        let Some(shown) = self.preparing.message_id(chat) else {
            return;
        };
        for opened in [&mut self.unfolded, &mut self.unfolded_files] {
            if opened.remove(shown) {
                opened.insert(row.clone());
            }
        }
        let saved = self.view_positions.get_mut(chat);
        if let Some(Anchor::Below { message, .. }) = saved.and_then(|saved| saved.anchor.as_mut())
            && message == shown
        {
            *message = row.clone();
        }
    }

    pub(super) fn park_view_position(&mut self) {
        let Some(open) = &self.open else { return };
        let chat = &open.thread.id;
        let above = self.preparing.above_message(chat, &open.items);
        let rows = open.transcript.sync(open, &self.transcript_scroll);
        let offset = self.transcript_scroll.logical_scroll_top();
        let anchor = (!self.transcript_scroll.is_following_tail())
            .then(|| match rows.entries.get(offset.item_ix) {
                Some(row) => open.items.get(row.item()).map(|item| {
                    let kind = std::mem::discriminant(row);
                    Anchor::Row((item.id.clone(), kind), offset.offset_in_item)
                }),
                None => match self.preparing.arrived(chat, &open.items) {
                    Some(row) => Some(Anchor::BelowRow(row.id.clone(), offset.offset_in_item)),
                    None => (self.preparing.message_id(chat)).map(|message| Anchor::Below {
                        message: message.clone(),
                        above,
                        offset: offset.offset_in_item,
                    }),
                },
            })
            .flatten();
        self.view_positions.insert(
            chat.clone(),
            ViewPosition {
                anchor,
                expanded: open.expanded.clone(),
                expanded_runs: open.expanded_runs.clone(),
            },
        );
    }

    /// Puts the reader back where they left the chat. One left at its end
    /// opens there, or at its last prompt when the settings say so.
    pub(super) fn restore_view_position(&mut self, newly_shown: bool) {
        let Some(open) = &self.open else { return };
        let chat = open.thread.id.clone();
        // The row of a message still being prepared may be stored already.
        let arrived = (self.preparing.arrived(&chat, &open.items)).map(|row| row.id.clone());
        if let Some(row) = &arrived {
            self.message_landed(&chat, row);
        }
        let Some(open) = &mut self.open else { return };
        let saved = self.view_positions.remove(&chat);
        if let Some(saved) = &saved {
            open.expanded = saved.expanded.clone();
            open.expanded_runs = saved.expanded_runs.clone();
        }
        let rows = open.transcript.sync(open, &self.transcript_scroll);
        // What a waiting chat sent is at its end.
        let waiting = self.preparing.has_message(&chat);
        let has = |id: &ItemId| open.items.iter().any(|item| item.id == *id);
        let below = |offset_in_item| gpui_kit::ListOffset {
            item_ix: rows.entries.len(),
            offset_in_item,
        };
        let target = match saved.and_then(|saved| saved.anchor) {
            Some(Anchor::Below {
                message,
                above,
                offset,
            }) if has(&message) => place_in_message(&open.items, &rows, &message, above, offset),
            // Scrolled to, not held: reaching the end follows again.
            Some(Anchor::Below {
                message, offset, ..
            }) if self.preparing.message_id(&chat) == Some(&message) => {
                return self.transcript_scroll.scroll_to(below(offset));
            }
            Some(Anchor::BelowRow(row, offset)) if arrived.as_ref() == Some(&row) => {
                return self.transcript_scroll.scroll_to(below(offset));
            }
            Some(Anchor::Row((id, kind), offset)) => {
                open.items
                    .iter()
                    .position(|item| item.id == id)
                    .map(|index| {
                        let item_ix = rows.row_for(index);
                        // The turn may have folded since; an offset into the old row
                        // means nothing in the one that replaced it.
                        let same = rows
                            .entries
                            .get(item_ix)
                            .is_some_and(|row| std::mem::discriminant(row) == kind);
                        gpui_kit::ListOffset {
                            item_ix,
                            offset_in_item: if same { offset } else { px(0.) },
                        }
                    })
            }
            _ => (newly_shown && !waiting && self.settings.open_threads_at_last_message)
                .then(|| {
                    open.items
                        .iter()
                        .rposition(|item| item.kind == ItemKind::UserMessage)
                })
                .flatten()
                .map(|index| gpui_kit::ListOffset {
                    item_ix: rows.row_for(index),
                    offset_in_item: px(0.),
                }),
        };
        if let Some(target) = target {
            self.transcript_scroll
                .set_follow_mode(gpui_kit::FollowMode::Normal);
            self.transcript_scroll.scroll_to(target);
        }
    }
}
