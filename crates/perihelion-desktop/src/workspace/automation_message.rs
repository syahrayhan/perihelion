//! A scheduled task's message: folded under "Automation" with the task's
//! title, as in T3 Code. Its prompts are long and repeat.

use gpui_kit::base::TestSupportExt as _;
use perihelion_engine::Automation;

use super::*;

impl Workspace {
    /// `body`, the prompt `item` of a scheduled task, under its header.
    pub(super) fn automation_message(
        &self,
        item: &Item,
        task: &Automation,
        body: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Find and jumps open it as they do a long message.
        let open = self.unfolded.contains(&item.id);
        let id = item.id.clone();
        let header = Button::new(SharedString::from(format!("automation-{id}")))
            .ghost()
            .small()
            .accessibility_label(format!("Automation: {}", task.title))
            .child(
                h_flex()
                    .min_w_0()
                    .gap_1p5()
                    .child(Icon::new(IconName::Calendar).xsmall())
                    .child(div().flex_none().font_medium().child("Automation"))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(cx.theme().muted_foreground)
                            .child(task.title.clone()),
                    )
                    .child(
                        Icon::new(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .xsmall(),
                    ),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.unfolded.remove(&id) {
                    this.unfolded.insert(id.clone());
                }
                this.remeasure(&id);
                cx.notify();
            }));
        v_flex()
            .min_w_0()
            .items_start()
            .gap_1p5()
            .child(header)
            .when(open, |this| {
                this.child(
                    div()
                        .id(SharedString::from(format!("automation-body-{}", item.id)))
                        .test_support()
                        .min_w_0()
                        .child(body),
                )
                .child(
                    Button::new(SharedString::from(format!("open-automation-{}", item.id)))
                        .link()
                        .xsmall()
                        .label("Open automation")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.show_settings(false, window, cx);
                            if let Some((view, _)) = &this.settings_view {
                                view.clone()
                                    .update(cx, |view, cx| view.show_scheduled_tasks(window, cx));
                            }
                        })),
                )
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::memory_window;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn a_scheduled_prompt_is_folded_under_its_task(cx: &mut TestAppContext) {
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
                text: "Check the build".into(),
                detail: Some(serde_json::json!({
                    "automation": { "id": "t1", "title": "Nightly" }
                })),
                status: perihelion_core::ItemStatus::Completed,
                run_status: None,
                created_at: 1,
            })
            .unwrap();
        cx.update_window(window, |_, w, app| {
            owner.update(app, |view, cx| view.open_thread(&ids[0], w, cx));
            w.render_frame(app);
            let body = SharedString::from(format!("automation-body-{id}"));
            assert!(w.try_find(body.clone()).is_none());
            w.click(SharedString::from(format!("automation-{id}")), app);
            w.render_frame(app);
            assert!(w.try_find(body).is_some());
            w.click(SharedString::from(format!("open-automation-{id}")), app);
            assert_eq!(owner.read(app).panel, Panel::Settings);
        })
        .unwrap();
    }
}
