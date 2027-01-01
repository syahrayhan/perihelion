//! The card of a Codex artifact template in a reply: its name and kind, drawn as a callout
//! around the words, and "Use template", which puts the template's prompt in the message
//! box of the window the card is in.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::TextareaState;
use gpui_kit::component::text::{
    MarkdownExtensions, MarkdownNode, MarkdownParseContext, MarkdownPlugin, markdown_ast::Node,
};
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::{App, Div, Global, IntoElement, WeakEntity, Window, div, px};
use perihelion_core::ThreadId;
use perihelion_engine::{TEMPLATE_BLOCK, TEMPLATE_CALLOUT, TEMPLATE_KINDS, template_prompt};

use super::*;

const BUTTON: &str = "perihelion-template-button";

/// The workspace whose message boxes the cards write to.
pub(super) struct Owner(pub(super) WeakEntity<Workspace>);

impl Global for Owner {}

/// Teaches a Markdown view to draw the frame of a template card.
pub(super) fn extend(extensions: MarkdownExtensions) -> MarkdownExtensions {
    TEMPLATE_KINDS
        .into_iter()
        .fold(extensions, |extensions, (kind, _)| {
            let name = format!("{TEMPLATE_CALLOUT}{kind}");
            extensions.block_surface(name, move |_, cx| frame(kind, cx))
        })
}

fn frame(kind: &str, cx: &App) -> Div {
    let icon = match kind {
        "presentation" | "google-slides" => IconName::Presentation,
        "spreadsheet" | "google-sheets" => IconName::FileSpreadsheet,
        "site" => IconName::Globe,
        "image" => IconName::Image,
        "email" => IconName::Mail,
        "slack" => IconName::MessageSquare,
        _ => IconName::FileText,
    };
    h_flex()
        .my_1()
        .px_3()
        .pt_2()
        .gap_3()
        .border_1()
        .border_color(cx.theme().border)
        .rounded(cx.theme().radius)
        .child(
            div()
                .flex_none()
                .pb_2()
                .text_color(cx.theme().muted_foreground)
                .child(Icon::new(icon).with_size(px(20.))),
        )
}

/// The button of the cards in the replies of `chat`, or of the open chat.
pub(super) struct UseButton {
    pub(super) chat: Option<ThreadId>,
}

/// The kind and the skill of one card's template.
struct Of {
    kind: String,
    skill: String,
    chat: Option<ThreadId>,
}

impl MarkdownPlugin for UseButton {
    fn name(&self) -> &str {
        BUTTON
    }

    fn is_block(&self) -> bool {
        true
    }

    fn parse(&self, node: &Node, _: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        let Node::Code(code) = node else { return None };
        if code.lang.as_deref() != Some(TEMPLATE_BLOCK.as_str()) {
            return None;
        }
        let (kind, skill) = code.value.trim().split_once(' ')?;
        let of = Of {
            kind: kind.to_owned(),
            skill: skill.to_owned(),
            chat: self.chat.clone(),
        };
        // No words and no source: a reader of the reply gets only the name and kind.
        Some(MarkdownNode::new(BUTTON, of).text("").markdown(""))
    }

    fn render(&self, node: &MarkdownNode, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (Some(of), Some(owner)) = (
            node.data::<Of>(),
            cx.try_global::<Owner>().and_then(|owner| owner.0.upgrade()),
        ) else {
            return div().into_any_element();
        };
        let chat = of.chat.as_ref();
        if owner.read(cx).template_box(chat, window).is_none() {
            return div().into_any_element();
        }
        let (kind, skill, chat) = (of.kind.clone(), of.skill.clone(), of.chat.clone());
        div()
            .flex_none()
            .pb_2()
            .child(
                Button::new(gpui_kit::SharedString::from(format!(
                    "use-template-{skill}"
                )))
                .outline()
                .small()
                .label("Use template")
                .accessibility_label("Use template")
                .on_click(move |_, window, cx| {
                    owner.update(cx, |ws, cx| {
                        ws.use_template(chat.as_ref(), &kind, &skill, window, cx)
                    });
                }),
            )
            .into_any_element()
    }
}

impl Workspace {
    /// The message box that writes to the chat of a card drawn in `window`, if one does:
    /// `chat`, or the open chat. A chat beside the open one to be read has none, nor one whose
    /// box gave way to a question.
    pub(super) fn template_box(
        &self,
        chat: Option<&ThreadId>,
        window: &Window,
    ) -> Option<Entity<TextareaState>> {
        if let Some(popped) = self.window_chat(window) {
            return (chat == Some(&popped)
                && self.has_tab_box(&popped)
                && self.question_card_of(&popped).is_none())
            .then(|| self.input_of(Some(&popped)))?;
        }
        let open = self.open.as_ref().map(|open| &open.thread.id);
        let id = chat.or(open)?;
        if self.read_only(id) || self.question_card_of(id).is_some() {
            None
        } else if Some(id) == open {
            Some(self.composer.clone())
        } else {
            self.side_boxes.get(id).map(|side| side.input.clone())
        }
    }

    /// "Use template": the template's prompt at the end of the draft, once, and the focus.
    fn use_template(
        &mut self,
        chat: Option<&ThreadId>,
        kind: &str,
        skill: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(input) = self.template_box(chat, window) else {
            return;
        };
        if input == self.composer {
            self.uncover_chat(window, cx);
        }
        input.update(cx, |state, cx| {
            let draft = state.value().to_string();
            state.set_selected_range(draft.len()..draft.len(), cx);
            if let Some(prompt) = template_prompt(kind, skill, &draft) {
                state.replace(prompt, window, cx);
            }
            state.focus(window, cx);
        });
        // A chat in its own window keeps its draft apart.
        self.stow_composer(window, cx);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::memory_window;
    use gpui_kit::component::input::TextareaState;
    use gpui_kit::{
        AnyWindowHandle, App, AppContext as _, Entity, Focusable as _, SharedString,
        TestAppContext, test::TestWindowExt as _,
    };
    use perihelion_core::{Item, ItemId, ItemKind, ItemStatus, RunId, ThreadId};

    const BUTTON: &str = "use-template-artifact-template-brief";
    const PROMPT: &str = "Create a document using this $artifact-template-brief about…";

    fn reply(chat: &ThreadId) -> Item {
        Item {
            id: ItemId::generate(),
            thread_id: chat.clone(),
            run_id: None,
            run_ordinal: 1,
            session_id: None,
            kind: ItemKind::AssistantMessage,
            text: "Use this one:\n::artifact-template{artifact_kind=\"document\" \
                   display_name=\"Brief\" skill_name=\"artifact-template-brief\" \
                   skill_directory=\"/s\"}\n"
                .into(),
            detail: None,
            status: ItemStatus::Completed,
            run_status: None,
            created_at: 1,
        }
    }

    fn drawn(cx: &mut TestAppContext, window: AnyWindowHandle) -> bool {
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.try_find(SharedString::from(BUTTON)).is_some()
        })
        .unwrap()
    }

    fn press(cx: &mut TestAppContext, window: AnyWindowHandle) {
        assert!(drawn(cx, window), "no button");
        cx.update_window(window, |_, window, app| {
            window.click(SharedString::from(BUTTON), app);
        })
        .unwrap();
        cx.run_until_parked();
    }

    /// The box holds `text` and has the keyboard.
    fn holds(
        cx: &mut TestAppContext,
        window: AnyWindowHandle,
        input: impl Fn(&App) -> Entity<TextareaState>,
        text: &str,
    ) {
        cx.update_window(window, |_, window, app| {
            let input = input(app);
            assert_eq!(input.read(app).value().as_ref(), text);
            assert!(input.focus_handle(app).is_focused(window));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn use_template_writes_into_the_box_of_the_window_its_card_is_in(cx: &mut TestAppContext) {
        let (ws, main, ids, _dirs) = memory_window(cx, &["One", "Two"]);
        let item = reply(&ids[0]);
        cx.update_window(main, |_, window, app| {
            ws.update(app, |ws, cx| {
                ws.engine.store().insert_item(&item).unwrap();
                ws.open_thread(&ids[0], window, cx);
                ws.composer
                    .update(cx, |state, cx| state.set_value("Hi", window, cx));
            });
        })
        .unwrap();
        let composer = |app: &App| ws.read(app).composer.clone();
        let both = format!("Hi {PROMPT}");
        press(cx, main);
        holds(cx, main, composer, &both);
        // Never a second time.
        press(cx, main);
        holds(cx, main, composer, &both);

        // Beside the open chat it is only read.
        cx.update_window(main, |_, window, app| {
            ws.update(app, |ws, cx| {
                ws.open_thread(&ids[1], window, cx);
                ws.open_split(&ids[0], cx);
            });
        })
        .unwrap();
        assert!(!drawn(cx, main));

        // A side chat's tab has a box of its own.
        cx.update_window(main, |_, window, app| {
            ws.update(app, |ws, cx| {
                // A side chat starts only after its chat's first message.
                let first = Item {
                    id: ItemId::generate(),
                    kind: ItemKind::UserMessage,
                    ..reply(&ids[1])
                };
                ws.engine.store().insert_item(&first).unwrap();
                ws.close_split(window, cx);
                ws.open_thread(&ids[1], window, cx);
                ws.new_side_chat(window, cx);
            });
        })
        .unwrap();
        // Its box is made as the tab draws.
        drawn(cx, main);
        let side = cx.update(|app| ws.read(app).side_boxes.keys().next().cloned().unwrap());
        cx.update_window(main, |_, _, app| {
            ws.update(app, |ws, cx| {
                let pane = ws.tab_panes.get_mut(&side).unwrap();
                // A side chat shows what ran in it.
                pane.items.push(Item {
                    run_id: Some(RunId::generate()),
                    ..reply(&side)
                });
                cx.notify();
            });
        })
        .unwrap();
        press(cx, main);
        holds(
            cx,
            main,
            |app| ws.read(app).side_boxes[&side].input.clone(),
            PROMPT,
        );

        // A chat's own window writes to its own draft.
        cx.update(crate::workspace::init);
        cx.update_window(main, |_, window, app| {
            ws.update(app, |ws, cx| {
                ws.settings.thread_popout_windows = true;
                ws.open_thread(&ids[0], window, cx);
                ws.composer
                    .update(cx, |state, cx| state.set_value("", window, cx));
                ws.drafts.remove(&ids[0]);
                ws.pop_out(&ids[0], cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        let popped = (cx.windows().into_iter())
            .find(|window| *window != main)
            .unwrap();
        press(cx, popped);
        cx.update(|app| assert_eq!(ws.read(app).drafts[&ids[0]].text, PROMPT));
    }
}
