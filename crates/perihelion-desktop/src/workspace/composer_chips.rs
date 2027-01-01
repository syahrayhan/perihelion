//! Context at the cursor, as T3 Code's inline chips. A reference stays in the message as a
//! short mark such as `[Thread: Fix login]`, which the input draws as one token: it is
//! deleted, undone and copied whole, and the agent reads it where it was written. The
//! entry follows its mark (`sync_cites`), so cut, paste and undo keep it.

use super::drafts::ComposerDraft;
use super::references::{ChatReference, MAX_POINTERS};
use super::terminal_context::fits;
use super::*;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{InlineToken, InputContent, InputToken, Textarea, TextareaState};
use gpui_kit::component::tooltip::Tooltip;

/// Longest name a mark carries.
const NAME_CHARS: usize = 60;
pub(super) const THREAD: &str = "[Thread: ";
pub(super) const PULL: &str = "[Pull request: ";
pub(super) const TERMINAL: &str = "[Terminal: ";
pub(super) const ANNOTATION: &str = "[Annotation: ";

/// A name as a mark may hold it. Titles of pull requests and terminals are written by
/// others, and the mark is part of the typed message: nothing in it may name a file
/// (`@`), run a skill (`$`), or end the mark early.
fn clean_name(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| match c {
            '[' | ']' | '@' | '$' | '`' => ' ',
            c if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') => ' ',
            c => c,
        })
        .collect();
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut: String = name.chars().take(NAME_CHARS).collect();
    match cut.len() == name.len() {
        true => name,
        false => format!("{}…", cut.trim_end()),
    }
}

/// A mark for `reference` that stands for no other one: none of `taken` has it, and the
/// words are not in `text` already.
pub(super) fn new_mark(reference: &ChatReference, taken: &[&ChatReference], text: &str) -> String {
    let (kind, name) = reference.mark_words();
    let name = clean_name(&name);
    let mut n = 1;
    loop {
        let mark = match n {
            1 => format!("{kind}{name}]"),
            _ => format!("{kind}{name} {n}]"),
        };
        let used = text.contains(&mark)
            || taken
                .iter()
                .any(|other| !other.same(reference) && other.mark().as_deref() == Some(&mark));
        if !used {
            return mark;
        }
        n += 1;
    }
}

/// Writes `mark` at the cursor of `input`, apart from the words around it.
pub(super) fn write_mark_into(
    input: &Entity<TextareaState>,
    mark: &str,
    window: &mut Window,
    cx: &mut App,
) {
    input.update(cx, |state, cx| {
        let text = state.value();
        let range = state.selected_range();
        let spaced = |c: Option<char>| c.is_none_or(char::is_whitespace);
        let before = match spaced(text[..range.start].chars().next_back()) {
            true => "",
            false => " ",
        };
        // A space that is there already is stepped over.
        let after = if text[range.end..].starts_with(' ') {
            ""
        } else {
            " "
        };
        state.replace(format!("{before}{mark}{after}"), window, cx);
        if after.is_empty() {
            let at = state.selected_range().end + 1;
            state.set_selected_range(at..at, cx);
        }
    });
}

/// What [`Workspace::attach_at_cursor`] does, for the draft of a chat that is not on
/// screen: `words`, then the mark, go to its end. False when it holds no more.
pub(super) fn attach_to_draft(
    draft: &mut ComposerDraft,
    words: &str,
    mut reference: ChatReference,
) -> bool {
    if draft.references.len() >= MAX_POINTERS || !fits(&draft.references, &reference) {
        return false;
    }
    if !words.is_empty() {
        draft.text = match draft.text.trim_end() {
            "" => words.to_owned(),
            held => format!("{held}\n\n{words}"),
        };
    }
    let taken: Vec<_> = draft.references.iter().collect();
    let mark = new_mark(&reference, &taken, &draft.text);
    let gap = match draft.text.chars().next_back() {
        Some(last) if !last.is_whitespace() => " ",
        _ => "",
    };
    draft.text = format!("{}{gap}{mark} ", draft.text);
    reference.mark = Some(mark);
    draft.references.push(reference);
    true
}

/// Gives what `other` adds to a draft holding `held` marks of its own: one mark never
/// stands for two things, and one thing keeps one mark. `text` is rewritten to match.
pub(super) fn fit_marks(held: &[ChatReference], text: &mut String, other: &mut [ChatReference]) {
    let mut taken: Vec<ChatReference> = held.iter().chain(&*other).cloned().collect();
    let mut swaps = Vec::new();
    for reference in other {
        let Some(mark) = reference.mark.clone() else {
            continue;
        };
        let same = held.iter().find(|h| h.same(reference) && h.mark.is_some());
        let clash = || {
            held.iter()
                .any(|h| !h.same(reference) && h.mark().as_deref() == Some(&mark))
        };
        let fitted = match same {
            Some(same) => same.mark.clone(),
            None if clash() => {
                let taken: Vec<_> = taken.iter().collect();
                Some(new_mark(reference, &taken, text))
            }
            None => None,
        };
        if let Some(fitted) = fitted {
            reference.mark = Some(fitted.clone());
            taken.push(reference.clone());
            swaps.push((mark, fitted));
        }
    }
    // All at once: the new mark of one may be the old mark of another.
    let (mut done, mut rest) = (String::new(), text.as_str());
    while let Some((at, old, new)) = swaps
        .iter()
        .filter_map(|(old, new)| Some((rest.find(old.as_str())?, old, new)))
        .min_by_key(|found| found.0)
    {
        done.push_str(&rest[..at]);
        done.push_str(new);
        rest = &rest[at + old.len()..];
    }
    done.push_str(rest);
    *text = done;
}

/// Adds what `more`, written in `text`, stands for to `held`: the one step for putting
/// two lists of references together. Marks are fitted, and one thing is held once.
pub(super) fn join(held: &mut Vec<ChatReference>, text: &mut String, mut more: Vec<ChatReference>) {
    fit_marks(held, text, &mut more);
    for reference in more {
        match held.iter_mut().find(|r| r.same(&reference)) {
            // One kept beside the text takes the mark the other wrote there.
            Some(held) => {
                held.mark = held.mark.take().or_else(|| reference.mark.clone());
                held.take_quotes_of(reference);
            }
            None => held.push(reference),
        }
    }
}

/// `text` with the name alone where a mark stands, for a title or a preview.
pub(super) fn named(text: &str, references: &[ChatReference]) -> String {
    let mut text = text.to_owned();
    for reference in references.iter().filter(|r| r.quote.is_none()) {
        if let Some(mark) = &reference.mark {
            text = text.replace(mark, name_in(mark));
        }
    }
    text
}

/// What a mark says, without its brackets and kind.
fn name_in(mark: &str) -> &str {
    [THREAD, PULL, TERMINAL, ANNOTATION]
        .iter()
        .find_map(|kind| mark.strip_prefix(kind))
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(mark)
}

/// What a click on a terminal's or a page's chip shows: the title, and what the agent gets.
fn dialog_text(reference: &ChatReference) -> Option<(String, SharedString)> {
    if let Some(terminal) = &reference.terminal {
        return Some((terminal.label(), terminal.numbered().into()));
    }
    let annotation = reference.annotation.as_ref()?;
    let text = serde_json::to_string_pretty(annotation).ok()?;
    Some((reference.title().to_owned(), text.into()))
}

/// What the chip of `mark` says.
fn label(mark: &str, reference: &ChatReference) -> String {
    let name = match &reference.quote {
        Some(quote) => clean_name(&cite::label(quote)),
        None => name_in(mark).to_owned(),
    };
    if name.is_empty() {
        "Quote".into()
    } else {
        name
    }
}

/// The token that draws `mark`.
fn token(mark: &str, reference: &ChatReference) -> InlineToken {
    InlineToken::new(mark.to_owned(), mark.to_owned()).with_label(label(mark, reference))
}

/// `text` with a token over every place a mark of `references` is written.
fn tokenised(text: SharedString, references: &[ChatReference]) -> InputContent {
    let mut content = InputContent::new(text.clone());
    for reference in references {
        let Some(mark) = reference.mark() else {
            continue;
        };
        for (at, _) in text.match_indices(&*mark) {
            // One inside another, or inside a grapheme, stays words.
            let range = at..at + mark.len();
            if let Ok(next) = content.clone().with_token(range, token(&mark, reference)) {
                content = next;
            }
        }
    }
    content
}

impl Workspace {
    /// Attaches `reference` and writes its mark at the cursor, over what is selected.
    pub(super) fn attach_at_cursor(
        &mut self,
        mut reference: ChatReference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let text = self.composer.read(cx).value();
        let held = (self.attached_references.iter()).find(|r| r.same(&reference));
        let mark = match held.and_then(ChatReference::mark) {
            Some(mark) => mark.into_owned(),
            None => {
                let taken: Vec<_> = (self.attached_references.iter())
                    .chain(self.made_here())
                    .collect();
                new_mark(&reference, &taken, &text)
            }
        };
        reference.mark = Some(mark.clone());
        if !self.attach_pointer(reference.clone(), cx) {
            return false;
        }
        if let Some(held) = (self.attached_references.iter_mut()).find(|r| r.same(&reference)) {
            held.mark = Some(mark.clone());
        }
        self.keep_made(reference);
        self.write_mark(&mark, window, cx);
        true
    }

    /// Holds `references` for `text` as it replaces what the composer says: what was
    /// marked there goes with those words. Returns `text` as it is to be written.
    pub(super) fn replace_marked(
        &mut self,
        mut text: String,
        references: Vec<ChatReference>,
        cx: &mut Context<Self>,
    ) -> String {
        let old = self.composer.read(cx).value();
        for replaced in self.take_marked(&old) {
            self.keep_made(replaced);
        }
        join(&mut self.attached_references, &mut text, references);
        self.name_unusable(text, cx)
    }

    /// Drops the references that can't be used, and returns `text` with the name alone
    /// where their mark stood: a raw mark is one another chat could take.
    pub(super) fn name_unusable(&mut self, text: String, cx: &mut Context<Self>) -> String {
        let mut lost = self.attached_references.clone();
        self.drop_unusable_references(cx);
        lost.retain(|r| !self.attached_references.iter().any(|a| a.same(r)));
        named(&text, &lost)
    }

    /// Writes `mark` at the cursor, apart from the words around it.
    pub(super) fn write_mark(&mut self, mark: &str, window: &mut Window, cx: &mut Context<Self>) {
        write_mark_into(&self.composer, mark, window, cx);
        self.schedule_composer_draft_save(cx);
    }

    /// Lays the tokens over the marks again: `set_value` drops them. False when
    /// there was nothing to lay.
    pub(super) fn sync_chip_tokens(&mut self, cx: &mut Context<Self>) -> bool {
        let composer = self.composer.read(cx);
        let marks: Vec<(String, String)> = (self.attached_references.iter())
            .filter_map(|r| {
                let mark = r.mark()?;
                Some((mark.clone().into_owned(), label(&mark, r)))
            })
            .collect();
        if composer.tokens().is_empty() && marks.is_empty() {
            return false;
        }
        let text = composer.value();
        let laid = (text.clone(), marks.clone(), composer.tokens().len());
        if self.rich_text.chips.as_ref() == Some(&laid) {
            return false;
        }
        let content = tokenised(text.clone(), &self.attached_references);
        let count = self.composer.update(cx, |state, cx| {
            // Refused while an input method composes, or with the cursor inside a mark
            // typed by hand; the next frame tries again.
            state.set_tokens(content, cx).ok()?;
            Some(state.tokens().len())
        });
        self.rich_text.chips = count.map(|count| (text, marks, count));
        true
    }

    /// Lets go of the marks in `text`, which went elsewhere without its references: they
    /// stay with the message, in the row above.
    pub(super) fn unmark(&mut self, text: &str) {
        for reference in &mut self.attached_references {
            if reference.quote.is_none() && reference.mark().is_some_and(|m| text.contains(&*m)) {
                reference.mark = None;
            }
        }
    }

    /// Whether the message's text shows the whole of `reference`, so the row above
    /// need not: cites have their comment there, picked quotes their number.
    pub(super) fn shown_in_text(&self, reference: &ChatReference, text: &str) -> bool {
        reference.quote.is_none()
            && reference.is_pointer()
            && reference.mark().is_some_and(|mark| text.contains(&*mark))
    }

    /// Shows what a chip stands for.
    fn open_chip(&mut self, mark: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(reference) =
            (self.attached_references.iter()).find(|r| r.mark().as_deref() == Some(mark))
        else {
            return;
        };
        let source = reference.source.clone();
        if let Some(quote) = &reference.quote {
            let message = quote.message.clone();
            self.show_citation(&source, &message, window, cx);
        } else if let Some((title, text)) = dialog_text(reference) {
            window.open_dialog(cx, move |dialog, _, _| {
                dialog.title(title.clone()).child(
                    div()
                        .id("chip-contents")
                        .max_h(px(360.))
                        .overflow_y_scroll()
                        .text_xs()
                        .child(text.clone()),
                )
            });
        } else if reference.is_pull() {
            if let Some(item) = perihelion_git::ItemRef::parse(source.as_str()) {
                self.show_pr(item, window, cx);
            }
        } else {
            self.open_thread(&source, window, cx);
        }
    }

    /// Draws the marks of `input` as chips that open what they stand for.
    pub(super) fn with_chip_tokens(&self, input: Textarea, cx: &mut Context<Self>) -> Textarea {
        // The renderer cannot borrow the workspace while it draws.
        let chips: Vec<(String, IconName, Option<SharedString>)> = (self
            .attached_references
            .iter())
        .filter_map(|reference| {
            let mark = reference.mark()?.into_owned();
            let (icon, more) = match (&reference.quote, &reference.terminal) {
                (Some(quote), _) => (
                    IconName::MessageSquareQuote,
                    Some(quote.text.clone().into()),
                ),
                (_, Some(terminal)) => (IconName::SquareTerminal, Some(terminal.preview().into())),
                _ if reference.annotation.is_some() => {
                    let summary = reference.annotation.as_ref().map(|a| a.summary().into());
                    (reference.icon(), summary)
                }
                _ => (reference.icon(), None),
            };
            Some((mark, icon, more))
        })
        .collect();
        let workspace = cx.entity().downgrade();
        input
            .token(move |context, _, _| {
                let chip = InputToken::new(context);
                let found = chips
                    .iter()
                    .find(|(mark, ..)| mark == context.token().id().as_ref());
                let Some((_, icon, more)) = found else {
                    return chip.into_any_element();
                };
                let chip = chip.icon(*icon);
                match more.clone() {
                    Some(more) => div()
                        .id("composer-chip")
                        .tooltip(move |window, cx| Tooltip::new(more.clone()).build(window, cx))
                        .child(chip)
                        .into_any_element(),
                    None => chip.into_any_element(),
                }
            })
            .on_token_click(move |event, window, cx| {
                let mark = event.token().id().clone();
                let _ = workspace.update(cx, |this, cx| this.open_chip(&mark, window, cx));
            })
    }
}

#[cfg(test)]
mod tests;
