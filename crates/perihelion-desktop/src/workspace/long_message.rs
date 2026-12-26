//! A long sent message folds to its first lines, as in T3 Code.

use gpui_kit::base::TestSupportExt as _;
use perihelion_core::ItemId;

use super::*;

/// The folded height, T3's `max-h-44`.
const FOLDED_H: f32 = 176.;
/// Lines that are sure to be taller than [`FOLDED_H`].
const FOLD_LINES: usize = 9;
/// Fewer pixels than a character of the bubble takes on average, so a line is
/// never thought to wrap sooner than it does.
const CHAR_W: f32 = 6.;

/// Whether `text` is taller than the folded height in a bubble `width` wide.
/// Counted rather than measured: a height that is only known after a first
/// layout would move the list while it scrolls.
/// shortcut: by character count, so a paragraph near the fold can be judged
/// wrong in a very narrow chat; measure the text if that shows.
fn is_long(text: &str, width: Pixels) -> bool {
    let per_line = ((f32::from(width) / CHAR_W) as usize).max(40);
    let mut lines = 0;
    text.lines().any(|line| {
        // Han, kana, Hangul and emoji take the room of two letters.
        let letters: usize = line.chars().map(|c| 1 + usize::from(c >= '\u{2e80}')).sum();
        lines += letters.div_ceil(per_line).max(1);
        lines >= FOLD_LINES
    })
}

impl Workspace {
    /// Whether the sent words `text` are long enough to fold in this window.
    fn folds(&self, text: &str) -> bool {
        let chat = self.chat_width.get();
        let mut width = self.chat_max_width();
        if chat > px(0.) {
            width = width.min(chat);
        }
        is_long(text, width * 0.8)
    }

    /// `body`, the words of the sent message `item`, folded when they are long.
    pub(super) fn folding(
        &self,
        item: &Item,
        text: &str,
        body: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !self.folds(text) {
            return body;
        }
        let folded = !self.unfolded.contains(&item.id);
        let fill = theme::palette(cx).message;
        let id = item.id.clone();
        v_flex()
            .min_w_0()
            .gap_1p5()
            .child(
                div()
                    .id(SharedString::from(format!("long-message-{id}")))
                    .test_support()
                    .relative()
                    .min_w_0()
                    .when(folded, |this| this.max_h(px(FOLDED_H)).overflow_hidden())
                    .child(body)
                    .when(folded, |this| {
                        this.child(
                            div()
                                .absolute()
                                .left_0()
                                .right_0()
                                .bottom_0()
                                .h(px(28.))
                                .bg(gpui_kit::linear_gradient(
                                    180.,
                                    gpui_kit::linear_color_stop(fill.opacity(0.), 0.),
                                    gpui_kit::linear_color_stop(fill, 1.),
                                )),
                        )
                    }),
            )
            .child(
                h_flex().justify_end().child(
                    Button::new(SharedString::from(format!("show-full-{id}")))
                        .ghost()
                        .xsmall()
                        .label(if folded {
                            "Show full message"
                        } else {
                            "Show less"
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.unfolded.remove(&id) {
                                this.unfolded.insert(id.clone());
                            }
                            this.remeasure(&id);
                            cx.notify();
                        })),
                ),
            )
            .into_any_element()
    }

    /// Shows all of the sent message `id`, as Find and a jump into it do.
    pub(super) fn unfold_message(&mut self, id: &ItemId) {
        // Remeasuring a row that does not fold would only move the list. A
        // scheduled task's message is folded at any length.
        let folds = self.open.as_ref().is_some_and(|open| {
            open.items.iter().any(|item| {
                item.id == *id
                    && item.kind == ItemKind::UserMessage
                    && (perihelion_engine::automation_of(item).is_some() || self.folds(&item.text))
            })
        });
        if folds && self.unfolded.insert(id.clone()) {
            self.remeasure(id);
        }
    }

    /// Has the list measure the row of `id` again.
    pub(super) fn remeasure(&self, id: &ItemId) {
        let Some(open) = &self.open else { return };
        if let Some(ix) = open.items.iter().position(|item| item.id == *id) {
            open.transcript.changed(ix);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::memory_window;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn a_long_message_opens_by_its_button_and_for_a_jump(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = memory_window(cx, &["One"]);
        let engine = owner.read_with(cx, |view, _| view.engine.clone());
        let id = ItemId::generate();
        engine
            .store()
            .insert_item(&Item {
                id: id.clone(),
                thread_id: ids[0].clone(),
                run_id: None,
                run_ordinal: 0,
                session_id: None,
                kind: ItemKind::UserMessage,
                text: "a line\n".repeat(30),
                detail: None,
                status: perihelion_core::ItemStatus::Completed,
                run_status: None,
                created_at: 1,
            })
            .unwrap();
        cx.update_window(window, |_, w, app| {
            owner.update(app, |view, cx| view.open_thread(&ids[0], w, cx));
            w.render_frame(app);
            let body = SharedString::from(format!("long-message-{id}"));
            let button = SharedString::from(format!("show-full-{id}"));
            let folded = w.find(body.clone()).bounds().size.height;
            assert_eq!(folded, px(FOLDED_H));
            w.click(button.clone(), app);
            w.render_frame(app);
            assert!(w.find(body.clone()).bounds().size.height > folded);
            w.click(button, app);
            w.render_frame(app);
            assert_eq!(w.find(body.clone()).bounds().size.height, folded);
            let source = {
                let open = owner.read(app).open.as_ref().unwrap();
                perihelion_core::ReplyContext::from_source(&open.items[0]).unwrap()
            };
            let chat = ids[0].clone();
            owner.update(app, |view, cx| {
                let target = scroll::Destination::Message {
                    thread: chat,
                    source,
                };
                view.smooth_scroll_to(target, w, cx);
            });
            w.render_frame(app);
            assert!(w.find(body.clone()).bounds().size.height > folded);
            // Find opens it too.
            owner.update(app, |view, cx| {
                view.unfolded.remove(&id);
                view.remeasure(&id);
                cx.notify();
            });
            w.render_frame(app);
            assert_eq!(w.find(body.clone()).bounds().size.height, folded);
            owner.update(app, |view, cx| {
                view.open_thread_find(w, cx);
                view.find_typed("line", w, cx);
            });
            w.render_frame(app);
            assert!(w.find(body).bounds().size.height > folded);
        })
        .unwrap();
    }

    #[test]
    fn only_a_message_taller_than_the_fold_folds() {
        let wide = px(600.);
        assert!(!is_long("one\ntwo\nthree", wide));
        assert!(!is_long(&"line\n".repeat(8), wide));
        assert!(is_long(&"line\n".repeat(9), wide));
        // One paragraph counts by how often it wraps.
        assert!(!is_long(&"x".repeat(800), wide));
        assert!(is_long(&"x".repeat(900), wide));
        // Wider bubbles wrap less.
        assert!(!is_long(&"x".repeat(900), px(1200.)));
        // Wide letters wrap twice as often.
        assert!(!is_long(&"字".repeat(400), wide));
        assert!(is_long(&"字".repeat(450), wide));
    }

    #[gpui_kit::test]
    fn files_past_four_fold_behind_show_more(cx: &mut TestAppContext) {
        use perihelion_core::{SENT_ATTACHMENTS_DETAIL_KEY, SentAttachment, SentAttachments};
        let (owner, window, ids, _dirs) = memory_window(cx, &["One"]);
        let engine = owner.read_with(cx, |view, _| view.engine.clone());
        let id = ItemId::generate();
        let sent = SentAttachments {
            thread_id: ids[0].clone(),
            message_id: id.clone(),
            entries: (0..6)
                .map(|n| SentAttachment {
                    name: format!("notes{n}.txt"),
                    locator: None,
                    captured: None,
                })
                .collect(),
            more: 0,
        };
        engine
            .store()
            .insert_item(&Item {
                id: id.clone(),
                thread_id: ids[0].clone(),
                run_id: None,
                run_ordinal: 0,
                session_id: None,
                kind: ItemKind::UserMessage,
                text: "files".into(),
                detail: Some(serde_json::json!({ (SENT_ATTACHMENTS_DETAIL_KEY): sent })),
                status: perihelion_core::ItemStatus::Completed,
                run_status: None,
                created_at: 1,
            })
            .unwrap();
        cx.update_window(window, |_, w, app| {
            owner.update(app, |view, cx| view.open_thread(&ids[0], w, cx));
            w.render_frame(app);
            let chip = |n| SharedString::from(format!("sent-attachment-{id}-{n}"));
            let toggle = SharedString::from(format!("sent-files-toggle-{id}"));
            assert!(w.try_find(chip(2)).is_some());
            assert!(w.try_find(chip(3)).is_none());
            w.click(toggle.clone(), app);
            w.render_frame(app);
            assert!(w.try_find(chip(5)).is_some());
            w.click(toggle, app);
            w.render_frame(app);
            assert!(w.try_find(chip(3)).is_none());
        })
        .unwrap();
    }
}
