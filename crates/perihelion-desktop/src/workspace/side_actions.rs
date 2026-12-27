//! Moving text between a reply and its side chat, and forking from a reply.

use super::*;
use gpui_kit::base::ElementExt as _;

/// Longest passage T3 quotes into a side chat.
const MAX_QUOTE_CHARS: usize = 8_000;

/// `text` as a Markdown block quote.
pub(super) fn block_quote(text: &str) -> String {
    text.trim()
        .lines()
        .map(|line| format!("> {line}").trim_end().to_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

impl Workspace {
    /// The action for text selected in a reply; nothing without a selection.
    pub(super) fn ask_in_side_chat_action(
        &self,
        item: &Item,
        selected: String,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if selected.trim().is_empty() {
            return None;
        }
        let too_long = selected.chars().count() > MAX_QUOTE_CHARS;
        let thread = item.thread_id.clone();
        let read = self.read_from_here_button(item, &selected, cx);
        Some(
            div()
                .flex()
                .gap_1()
                .child(self.cite_button(item, &selected, cx))
                // Pressing the button must not drop the selection it quotes.
                .keep_text_selection("keep-reply-selection")
                .child(
                    Button::new(SharedString::from(format!("ask-side-chat-{}", item.id)))
                        .outline()
                        .xsmall()
                        .icon(IconName::MessagesSquare)
                        .label("Ask in side chat")
                        .accessibility_label("Ask in side chat")
                        .disabled(too_long)
                        .when(too_long, |this| {
                            this.tooltip("The selection is too long to quote")
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.ask_in_side_chat(&thread, &selected, window, cx);
                        })),
                )
                .children(read)
                .into_any_element(),
        )
    }

    /// Puts a side chat answer into the main composer as a quote, after what
    /// is already there.
    pub(super) fn add_side_answer_to_chat(
        &mut self,
        answer: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let quote = format!("{}\n", block_quote(answer));
        self.append_to_composer(&quote, window, cx);
    }

    /// "Fork from this response" under a finished reply.
    pub(super) fn fork_from_action(&self, item: &Item, cx: &Context<Self>) -> Button {
        let id = item.id.clone();
        let thread = item.thread_id.clone();
        Button::new(SharedString::from(format!("fork-from-{}", item.id)))
            .ghost()
            .xsmall()
            .icon(IconName::GitFork)
            .accessibility_label("Fork from this response")
            .tooltip("Fork from this response")
            .on_click(cx.listener(move |this, _, window, cx| {
                if this
                    .open
                    .as_ref()
                    .is_some_and(|open| open.thread.id == thread)
                {
                    this.fork_at(Some(&id), window, cx);
                }
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quote_marks_every_line() {
        assert_eq!(block_quote(" one\n\ntwo \n"), "> one\n>\n> two");
    }
}
