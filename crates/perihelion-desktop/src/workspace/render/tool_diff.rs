//! "Open diff" on an edit's row: the diff of that one call.

use super::transcript_actions::TraceLine;
use super::*;

/// The path, the text before (`None` for a new file) and the text after that an edit recorded.
fn edit_of(item: &Item) -> Option<(&str, Option<&str>, &str)> {
    if item.status == ItemStatus::Failed {
        return None;
    }
    let detail = item.detail.as_ref()?;
    let text = |key| detail.get(key).and_then(|value| value.as_str());
    let path = text("path").filter(|path| !path.is_empty())?;
    Some((path, text("old_text"), text("new_text")?))
}

impl Workspace {
    pub(super) fn render_edit_step(
        &self,
        line: TraceLine,
        item: &Item,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if edit_of(item).is_none() {
            return line.plain(cx);
        }
        let id = item.id.clone();
        h_flex()
            .w_full()
            .gap_2()
            .child(div().flex_1().min_w_0().child(line.plain(cx)))
            .child(
                Button::new(SharedString::from(format!("tool-diff-{id}")))
                    .ghost()
                    .xsmall()
                    .label("Open diff")
                    .on_click(
                        cx.listener(move |this, _, window, cx| {
                            this.open_tool_diff(&id, window, cx)
                        }),
                    ),
            )
            .into_any_element()
    }

    fn open_tool_diff(&mut self, id: &ItemId, window: &mut Window, cx: &mut Context<Self>) {
        let edit = self.open.as_ref().and_then(|open| {
            let item = open.items.iter().find(|item| &item.id == id)?;
            let (path, old, new) = edit_of(item)?;
            Some((path.to_owned(), old.map(str::to_owned), new.to_owned()))
        });
        let Some((path, old, new)) = edit else { return };
        self.open_review(window, cx);
        if let Some((review, _)) = &self.review {
            let item = id.to_string();
            review.update(cx, |view, cx| view.show_tool_call(item, path, old, new, cx));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{TestAppContext, base::Root, size};
    use perihelion_acp::{AgentEvent, ToolDiff, ToolKind, ToolStatus};
    use perihelion_engine::Isolation;

    #[gpui_kit::test]
    fn an_edits_row_opens_the_diff_of_that_call(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let init = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(folder.path())
            .status()
            .unwrap();
        assert!(init.success());
        let engine = Engine::in_memory(data.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Edits", Isolation::ProjectRoot)
            .unwrap();
        let offline = engine
            .workspace_agents()
            .into_iter()
            .find(|a| a.id == "perihelion-demo")
            .unwrap();
        let plan = engine
            .begin_turn(&thread.id, &offline, "Edit", false)
            .unwrap();
        let mut recorder = engine.recorder(&plan);
        recorder.prompt_dispatched("native");
        recorder.apply(&AgentEvent::ToolCall {
            session_id: "native".into(),
            tool_call_id: "edit".into(),
            title: "Edit a.rs".into(),
            kind: ToolKind::Edit,
            status: ToolStatus::InProgress,
            raw_input: serde_json::Value::Null,
            locations: Vec::new(),
        });
        let changed = recorder.apply(&AgentEvent::ToolCallUpdate {
            session_id: "native".into(),
            tool_call_id: "edit".into(),
            status: Some(ToolStatus::Completed),
            title: None,
            content_text: None,
            diff: Some(ToolDiff {
                path: "a.rs".into(),
                old_text: Some("one\n".into()),
                new_text: "two\n".into(),
            }),
        });
        let item = changed[0].item.id.clone();
        recorder.apply(&AgentEvent::PromptFinished {
            session_id: "native".into(),
            stop_reason: "end_turn".into(),
        });

        cx.update(|app| {
            gpui_kit::init(app);
            crate::workspace::init(app);
        });
        let mut view = None;
        let window = cx.open_window(size(px(1240.), px(820.)), |window, app| {
            let entity = app.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, app| {
            window.render_frame(app);
            window.click(SharedString::from(format!("tool-diff-{item}")), app);
        })
        .unwrap();
        cx.run_until_parked();
        let view = view.unwrap();
        cx.update(|app| {
            let review = &view.read(app).review.as_ref().unwrap().0;
            assert_eq!(review.read(app).scope_label(), "Edit of a.rs");
        });
    }
}
