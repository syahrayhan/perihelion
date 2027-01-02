//! Chat navigation remembers the visible history item, not a pixel offset
//! measured in a different conversation or an outdated row index.
use super::*;

type RowOf = (ItemId, std::mem::Discriminant<transcript::Row>);

pub(super) struct ViewPosition {
    /// The top item and the kind of row that drew it, and how far into that
    /// row. No item is the row below the history, kept while the chat waits.
    anchor: Option<(Option<RowOf>, Pixels)>,
    expanded: HashSet<ItemId>,
    expanded_runs: HashSet<ItemId>,
}

impl Workspace {
    pub(super) fn park_view_position(&mut self) {
        let Some(open) = &self.open else { return };
        let rows = open.transcript.sync(open, &self.transcript_scroll);
        let offset = self.transcript_scroll.logical_scroll_top();
        let anchor = (!self.transcript_scroll.is_following_tail())
            .then(|| match rows.entries.get(offset.item_ix) {
                Some(row) => open.items.get(row.item()).map(|item| {
                    let kind = std::mem::discriminant(row);
                    Some((item.id.clone(), kind))
                }),
                None => self.preparing.holds(&open.thread.id).then_some(None),
            })
            .flatten()
            .map(|row| (row, offset.offset_in_item));
        self.view_positions.insert(
            open.thread.id.clone(),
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
        let Some(open) = &mut self.open else { return };
        let saved = self.view_positions.remove(&open.thread.id);
        if let Some(saved) = &saved {
            open.expanded = saved.expanded.clone();
            open.expanded_runs = saved.expanded_runs.clone();
        }
        let rows = open.transcript.sync(open, &self.transcript_scroll);
        // What a waiting chat sent is at its end.
        let waiting = self.preparing.holds(&open.thread.id);
        let target = match saved.and_then(|saved| saved.anchor) {
            // Scrolled to, not held: reaching the end follows again.
            Some((None, offset_in_item)) if waiting => {
                return self.transcript_scroll.scroll_to(gpui_kit::ListOffset {
                    item_ix: rows.entries.len(),
                    offset_in_item,
                });
            }
            Some((Some((id, kind)), offset)) => {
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
                        (item_ix, if same { offset } else { px(0.) })
                    })
            }
            _ => (newly_shown && !waiting && self.settings.open_threads_at_last_message)
                .then(|| {
                    open.items
                        .iter()
                        .rposition(|item| item.kind == ItemKind::UserMessage)
                })
                .flatten()
                .map(|index| (rows.row_for(index), px(0.))),
        };
        if let Some((item_ix, offset_in_item)) = target {
            self.transcript_scroll
                .set_follow_mode(gpui_kit::FollowMode::Normal);
            self.transcript_scroll.scroll_to(gpui_kit::ListOffset {
                item_ix,
                offset_in_item,
            });
        }
    }
}
