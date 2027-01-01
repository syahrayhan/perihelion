//! The thread details card's "Automations", the scheduled tasks that run in
//! the open chat, and "Agent tasks", the agent's own list.

use super::render::details_card::row;
use super::*;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::switch::Switch;
use perihelion_engine::{ScheduledTask, local_now};

/// The last list the agent kept in the chat: each step and its status.
fn agent_tasks(items: &[Item]) -> Vec<(String, String)> {
    let entries = items.iter().rev().find_map(|item| {
        (item.kind == ItemKind::ProposedPlan)
            .then(|| item.detail.as_ref()?.get("entries")?.as_array())
            .flatten()
    });
    let step = |entry: &serde_json::Value| {
        let text = |key| entry.get(key).and_then(serde_json::Value::as_str);
        Some((
            text("content")?.to_owned(),
            text("status").unwrap_or_default().to_owned(),
        ))
    };
    entries.into_iter().flatten().filter_map(step).collect()
}

fn heading(words: &'static str, cx: &App) -> AnyElement {
    div()
        .px_4()
        .py_1()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(words)
        .into_any_element()
}

impl Workspace {
    /// Reads the open chat's scheduled tasks again off the UI thread, if the
    /// card would show them.
    pub(super) fn sample_automations(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        if !self.details_shown() || !self.details_item("automations") {
            return;
        }
        let thread = open.thread.id.clone();
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let tasks = cx
                .background_spawn(async move { engine.scheduled_tasks() })
                .await;
            let tasks = match tasks {
                Ok(tasks) => tasks,
                Err(error) => {
                    log::warn!("reading the scheduled tasks: {error}");
                    return;
                }
            };
            let next = tasks
                .into_iter()
                .filter(|task| task.thread_id.as_ref() == Some(&thread))
                .collect::<Vec<ScheduledTask>>();
            let _ = this.update(cx, |this, cx| {
                if this.details_rows.automations != next {
                    this.details_rows.automations = next;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn switch_automation(&mut self, id: String, enabled: bool, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        cx.spawn(async move |this, cx| {
            let switched = cx
                .background_spawn(async move {
                    engine.set_scheduled_task_enabled(&id, enabled, &local_now())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = switched {
                    this.fail("Couldn't update the scheduled task", error);
                }
                this.sample_automations(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn automation_rows(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let now = now_ms();
        let mine = |task: &&ScheduledTask| task.thread_id.as_ref() == Some(&open.thread.id);
        let mut rows: Vec<AnyElement> = (self.details_rows.automations.iter())
            .filter(mine)
            .map(|task| {
                let status = crate::settings_view::status_line(task, now);
                let id = task.id.clone();
                let open_tasks = row(
                    SharedString::from(format!("automation-{id}")),
                    IconName::CalendarClock,
                    &task.name,
                    cx,
                )
                .flex_1()
                .tooltip(status)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.show_settings(false, window, cx);
                    if let Some((view, _)) = &this.settings_view {
                        view.clone()
                            .update(cx, |view, cx| view.show_scheduled_tasks(window, cx));
                    }
                }));
                let switch = Switch::new(SharedString::from(format!("automation-on-{id}")))
                    .checked(task.enabled)
                    .accessibility_label(format!("Run {}", task.name))
                    .on_click(cx.listener(move |this, on: &bool, _, cx| {
                        this.switch_automation(id.clone(), *on, cx)
                    }));
                h_flex()
                    .w_full()
                    .child(open_tasks)
                    .child(div().px_2().child(switch))
                    .into_any_element()
            })
            .collect();
        if !rows.is_empty() {
            rows.insert(0, heading("Automations", cx));
        }
        rows
    }

    pub(super) fn agent_task_rows(&self, open: &OpenThread, cx: &App) -> Vec<AnyElement> {
        let mut rows: Vec<AnyElement> = agent_tasks(&open.items)
            .into_iter()
            .enumerate()
            .map(|(ix, (step, status))| {
                let (icon, said) = match status.as_str() {
                    "completed" => (IconName::CircleCheck, "Done"),
                    "in_progress" => (IconName::LoaderCircle, "In progress"),
                    _ => (IconName::Circle, "To do"),
                };
                h_flex()
                    .id(SharedString::from(format!("agent-task-{ix}")))
                    .test_support()
                    .aria_label(format!("{said}: {step}"))
                    .items_start()
                    .gap_2()
                    .px_4()
                    .py_1()
                    .text_size(px(13.))
                    .child(Icon::new(icon).xsmall().mt_1())
                    .child(div().flex_1().child(step))
                    .into_any_element()
            })
            .collect();
        if !rows.is_empty() {
            rows.insert(0, heading("Agent tasks", cx));
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn the_card_shows_automations_and_side_chats_and_tasks_once_asked(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let side = cx.update(|app| {
            owner.update(app, |ws, _| {
                // Side chats start after the first message.
                let choice = ws.agents.iter().find(|agent| agent.offline).unwrap();
                ws.engine
                    .begin_turn(&ids[0], choice, "first", false)
                    .unwrap();
                ws.engine.create_side_chat(&ids[0], "Aside").unwrap().id
            })
        });
        let step = SharedString::from("agent-task-0");
        let task = SharedString::from("automation-nightly");
        let side_row = SharedString::from(format!("side-chat-row-{side}"));
        cx.update_window(window, |_, window, app| {
            owner.update(app, |ws, cx| {
                ws.open_thread(&ids[0], window, cx);
                ws.details_over_chat = true;
                ws.settings.show_details = true;
                ws.side_chats = ws.engine.side_chats_by_parent().unwrap();
                ws.details_rows.automations = vec![ScheduledTask {
                    id: "nightly".into(),
                    name: "Nightly".into(),
                    thread_id: Some(ids[0].clone()),
                    ..ScheduledTask::default()
                }];
                ws.open.as_mut().unwrap().items.push(Item {
                    id: perihelion_core::ItemId::generate(),
                    thread_id: ids[0].clone(),
                    run_id: None,
                    run_ordinal: 0,
                    session_id: None,
                    kind: ItemKind::ProposedPlan,
                    text: String::new(),
                    detail: Some(serde_json::json!({
                        "entries": [{"content": "Read", "status": "completed"}],
                    })),
                    status: perihelion_core::ItemStatus::Completed,
                    run_status: None,
                    created_at: 0,
                });
            });
            window.render_frame(app);
            assert!(window.try_find(task.clone()).is_some());
            assert!(window.try_find(side_row.clone()).is_some());
            assert!(window.try_find(step.clone()).is_none());
            owner.update(app, |ws, cx| {
                ws.edit_settings(
                    |s| {
                        for id in ["automations", "side-chats", "tasks"] {
                            crate::workspace::details_rows::toggle_item(&mut s.hidden_details, id);
                        }
                    },
                    cx,
                );
            });
            window.render_frame(app);
            assert!(window.try_find(task.clone()).is_none());
            assert!(window.try_find(side_row.clone()).is_none());
            assert!(window.try_find(step.clone()).is_some());
        })
        .unwrap();
    }
}
