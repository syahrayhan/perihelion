//! An agent's own `read_chat` call, said as "Read thread “X”" with a link to
//! the chat, as in T3 Code.

use gpui_kit::base::TestSupportExt as _;
use perihelion_engine::MCP_SERVER_NAME;

use super::*;

/// The chat a `read_chat` call of Perihelion's own server reads.
fn read_target(item: &Item) -> Option<ThreadId> {
    if item.kind != ItemKind::ToolCall {
        return None;
    }
    let input = item.detail.as_ref()?.get("raw_input")?;
    let title = item.text.lines().next()?;
    // Claude names the tool in the title, Codex in the input.
    let args = if title == format!("mcp__{MCP_SERVER_NAME}__read_chat") {
        input
    } else if input["server"] == MCP_SERVER_NAME && input["tool"] == "read_chat" {
        &input["arguments"]
    } else {
        return None;
    };
    let id = args["chat_id"].as_str().filter(|id| !id.is_empty())?;
    Some(ThreadId::from(id))
}

fn verb(item: &Item) -> &'static str {
    match item.status {
        ItemStatus::InProgress => "Reading",
        ItemStatus::Completed => "Read",
        _ if item.run_status == Some(perihelion_core::RunStatus::Interrupted) => "Stopped reading",
        _ => "Failed to read",
    }
}

impl Workspace {
    /// The row of `item` when it read a chat this window knows.
    pub(super) fn read_chat_row(&self, item: &Item, cx: &mut Context<Self>) -> Option<AnyElement> {
        let id = read_target(item)?;
        let title = (self.projects.iter())
            .flat_map(|entry| &entry.threads)
            .find(|thread| thread.id == id)?
            .title
            .clone();
        let label = format!("{} thread \u{201c}{title}\u{201d}", verb(item));
        let failed = item.status == ItemStatus::Failed;
        Some(
            h_flex()
                .id(SharedString::from(format!("read-chat-{}", item.id)))
                .test_support()
                .w_full()
                .child(
                    Button::new(SharedString::from(format!("open-read-chat-{}", item.id)))
                        .ghost()
                        .small()
                        .px_1()
                        .min_w_0()
                        .justify_start()
                        .accessibility_label(label.clone())
                        .child(Icon::new(IconName::Eye).size(px(14.)))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .when(failed, |this| this.text_color(cx.theme().danger))
                                .child(label),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_thread(&id, window, cx)
                        })),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::memory_window;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};
    use serde_json::json;

    #[gpui_kit::test]
    fn a_read_of_another_chat_links_to_it_and_an_empty_answer_says_so(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = memory_window(cx, &["One", "Two"]);
        let engine = owner.read_with(cx, |view, _| view.engine.clone());
        let add = |kind, text: &str, detail, created_at| {
            let item = Item {
                id: ItemId::generate(),
                thread_id: ids[0].clone(),
                run_id: None,
                run_ordinal: 0,
                session_id: None,
                kind,
                text: text.into(),
                detail,
                status: ItemStatus::Completed,
                run_status: None,
                created_at,
            };
            engine.store().insert_item(&item).unwrap();
            item
        };
        let input = json!({ "raw_input": { "chat_id": ids[1].as_str() } });
        let read = add(
            ItemKind::ToolCall,
            "mcp__perihelion__read_chat\nwords",
            Some(input),
            1,
        );
        assert_eq!(read_target(&read), Some(ids[1].clone()));
        assert_eq!(verb(&read), "Read");
        let codex = json!({ "raw_input": {
            "server": "perihelion", "tool": "read_chat",
            "arguments": { "chat_id": ids[1].as_str() },
        }});
        let codex = add(ItemKind::ToolCall, "read_chat", Some(codex), 2);
        assert_eq!(read_target(&codex), Some(ids[1].clone()));
        let other = json!({ "raw_input": { "chat_id": "x" } });
        let other = add(ItemKind::ToolCall, "mcp__other__read_chat", Some(other), 3);
        assert_eq!(read_target(&other), None);
        let empty = add(ItemKind::AssistantMessage, " ", None, 4);
        cx.update_window(window, |_, w, app| {
            owner.update(app, |view, cx| view.open_thread(&ids[0], w, cx));
            w.render_frame(app);
            assert!(
                w.try_find(SharedString::from(format!("empty-reply-{}", empty.id)))
                    .is_some()
            );
            // The calls stand folded, as other tool calls do.
            w.click(SharedString::from(format!("trace-run-{}", read.id)), app);
            w.render_frame(app);
            w.click(
                SharedString::from(format!("open-read-chat-{}", read.id)),
                app,
            );
            assert_eq!(owner.read(app).open.as_ref().unwrap().thread.id, ids[1]);
        })
        .unwrap();
    }
}
