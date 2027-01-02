//! A chat in a window of its own (beta, off until switched on in Labs): its
//! transcript, its message box, and the agent's questions. The main window shows
//! a note in its place, so one chat never has two boxes.
// shortcut: turns and the background loops belong to the one Workspace, which
// this window calls by the chat's id.

use super::popout_panel::PopoutPanel;
use super::right_panel::Surface;
use super::*;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::{
    AnyWindowHandle, FocusHandle, KeyDownEvent, ModifiersChangedEvent, TaskExt as _,
    TitlebarOptions, WindowBounds, WindowOptions, size,
};

/// A chat with a window of its own.
pub(super) struct Popout {
    pub(super) pane: split::SplitPane,
    pub(super) window: Option<AnyWindowHandle>,
    /// Plan mode as this window has it.
    pub(super) interaction: InteractionMode,
    /// Why the last message did not go.
    pub(super) error: Option<SharedString>,
    /// The views of its side panel, made when the panel is first shown.
    pub(super) panel: Option<popout_panel::PopoutPanel>,
    /// Its message box, and what completes in it.
    pub(super) boxed: popout_box::PopBox,
    /// Its model picker.
    pub(super) picker: popout_models::PopPicker,
    /// Whether its project is a Git one, once read.
    pub(super) repository: Option<bool>,
    /// Set once its terminal tab is shown.
    pub(super) shells: Option<popout_terminal::Shells>,
    /// The thread details card, while it is open.
    pub(super) details: Option<popout_details::Details>,
    /// Find in its transcript, while its bar is open.
    pub(super) find: Option<thread_find::PopFind>,
    /// The quoted message its transcript is yet to show.
    pub(super) quoted: std::rc::Rc<std::cell::RefCell<Option<ItemId>>>,
}

struct PopoutView {
    // Weak, so that closing the main window ends the workspace and this one.
    owner: WeakEntity<Workspace>,
    thread: ThreadId,
    composer: Entity<TextareaState>,
    /// The search of its model picker.
    search: Entity<InputState>,
    /// The draft's words as the box last had them.
    shown: String,
    focus: FocusHandle,
    /// The message box was drawn last: no panel over it, no question in its place.
    box_shown: bool,
    /// It came back in the last draw.
    box_back: bool,
    _subscriptions: [gpui_kit::Subscription; 7],
}

impl Workspace {
    /// The split pane and the window that follow `thread_id`.
    pub(super) fn panes_of<'a>(
        &'a mut self,
        thread_id: &'a ThreadId,
    ) -> impl Iterator<Item = &'a mut split::SplitPane> {
        self.split
            .iter_mut()
            .chain(self.popouts.values_mut().map(|popout| &mut popout.pane))
            .chain(self.tab_panes.values_mut())
            .filter(move |pane| pane.thread.id == *thread_id)
    }

    /// Re-reads the followed chats from the store.
    pub(super) fn reload_popouts(&mut self) {
        self.reload_thread_tabs();
        for (thread_id, popout) in &mut self.popouts {
            if let Ok(view) = self.engine.thread_view(thread_id) {
                popout.pane.thread = view.thread;
                popout.pane.items = view.items;
                popout.pane.scroll_to_bottom();
            }
        }
    }

    /// Closes the windows of chats that went away.
    pub(super) fn drop_popouts(
        &mut self,
        gone: impl Fn(&ThreadId) -> bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ids: Vec<ThreadId> = (self.popouts.keys().filter(|id| gone(id)))
            .cloned()
            .collect();
        for id in ids {
            let draft = self.popped_draft(&id, cx);
            if let Some(popout) = self.popouts.remove(&id) {
                // An archive can be undone.
                self.window_modes.insert(id.clone(), popout.interaction);
                let boxes = popout.panel.as_ref().map(PopoutPanel::boxes);
                self.end_window_dictation(&id, boxes, cx);
                self.release_popped_panel(&id, popout.panel, cx);
            }
            if self.open.as_ref().is_some_and(|open| open.thread.id == id) {
                // The composer has it all again, to be left like any chat's.
                self.drafts.remove(&id);
                self.apply_composer_draft(draft, false, window, cx);
            } else if self.drafts.contains_key(&id) {
                self.persist_composer_draft(&id, &draft);
            }
        }
        cx.notify();
    }

    pub(super) fn pop_out_open(&mut self, cx: &mut Context<Self>) {
        if let Some(thread_id) = self.open.as_ref().map(|open| open.thread.id.clone()) {
            self.pop_out(&thread_id, cx);
        }
    }

    pub(super) fn pop_out(&mut self, thread_id: &ThreadId, cx: &mut Context<Self>) {
        if !self.settings.thread_popout_windows {
            self.notice = Some("Turn on Thread pop-out windows in Settings, Labs.".into());
            return cx.notify();
        }
        if self.popouts.contains_key(thread_id) {
            return self.raise_popout(thread_id, cx);
        }
        let pane = match self.engine.thread_view(thread_id) {
            Ok(view) => split::SplitPane::new(view),
            Err(error) => {
                self.fail("Couldn't pop out the chat", error);
                return cx.notify();
            }
        };
        let title = SharedString::from(pane.thread.title.clone());
        let interaction = self.interaction_for(thread_id);
        let open = self
            .open
            .as_ref()
            .is_some_and(|open| open.thread.id == *thread_id);
        if open && !self.holding_send() {
            // The window starts from what the composer shows.
            match self.blocked_named_scope.clone() {
                Some(agent_id) => self.keep_chat_pick(
                    thread_id.clone(),
                    ChatModelChoice {
                        agent_id,
                        model: None,
                        options: Default::default(),
                    },
                ),
                None => self.save_chat_pick(),
            }
        }
        for agent in 0..self.agents.len() {
            self.load_kept_models(agent);
        }
        self.unseen.remove(thread_id);
        self.popouts.insert(
            thread_id.clone(),
            Popout {
                pane,
                window: None,
                interaction,
                error: None,
                panel: None,
                boxed: Default::default(),
                picker: Default::default(),
                repository: None,
                shells: None,
                details: None,
                find: None,
                quoted: Default::default(),
            },
        );
        self.rehome_items(thread_id, cx);
        self.popped_read_repository(thread_id, cx);
        cx.notify();
        let (owner, thread_id) = (cx.entity(), thread_id.clone());
        let (main, weak) = (self.window_handle, cx.weak_entity());
        // Opening a window draws it, which reads this view: not while it is being updated.
        cx.defer(move |cx| {
            let _ = main.update(cx, |_, window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    // What is typed moves with the chat.
                    if open {
                        // Its window makes views of its own; those holding text
                        // are kept and go along.
                        this.review = None;
                        this.pr_view = None;
                        this.stow_composer(window, cx);
                        this.focus_handle.focus(window, cx);
                    }
                    this.parked_draft(&thread_id);
                    this.flush_composer_draft(cx);
                });
            });
            open_popout(owner, thread_id, title, cx);
        });
    }

    /// Brings the window of `thread_id` to the front.
    pub(super) fn raise_popout(&self, thread_id: &ThreadId, cx: &mut Context<Self>) {
        let window = self.popouts.get(thread_id).and_then(|popout| popout.window);
        if let Some(window) = window {
            // After whatever brought the main window forward.
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, _| window.activate_window());
            });
        }
    }

    /// Whether the chat is read in a window of its own right now.
    pub(super) fn popout_focused(&self, thread_id: &ThreadId, cx: &App) -> bool {
        let window = self.popouts.get(thread_id).and_then(|popout| popout.window);
        window.is_some_and(|window| cx.active_window() == Some(window))
    }

    /// Takes the chat back from its window: the main one has its box again.
    fn take_back(&mut self, thread_id: &ThreadId, cx: &mut Context<Self>) {
        if !self.popouts.contains_key(thread_id) {
            return;
        }
        // A save still waiting will not look at this chat again.
        self.persist_popped_draft(thread_id, cx);
        let Some(popout) = self.popouts.remove(thread_id) else {
            return;
        };
        cx.notify();
        self.window_modes
            .insert(thread_id.clone(), popout.interaction);
        let boxes = popout.panel.as_ref().map(PopoutPanel::boxes);
        self.end_window_dictation(thread_id, boxes, cx);
        self.release_popped_panel(thread_id, popout.panel, cx);
        let shown = self
            .open
            .as_ref()
            .is_some_and(|open| open.thread.id == *thread_id);
        if !shown {
            return;
        }
        self.interaction_mode = popout.interaction;
        let thread_id = thread_id.clone();
        self.in_main(cx, move |this, window, cx| {
            let shown = this
                .open
                .as_ref()
                .is_some_and(|open| open.thread.id == thread_id);
            if !shown || this.popped(&thread_id) {
                return;
            }
            this.move_secret_cards(&thread_id, window, cx);
            // With what the main window added while the chat was away.
            let mut draft = this.drafts.remove(&thread_id).unwrap_or_default();
            draft.merge(this.current_draft(cx));
            this.apply_composer_draft(draft, true, window, cx);
            this.ensure_surface(window, cx);
        });
    }

    /// Closes the window and shows its chat in the main one.
    pub(super) fn return_popout(&mut self, thread_id: &ThreadId, cx: &mut Context<Self>) {
        self.take_back(thread_id, cx);
        let thread_id = thread_id.clone();
        self.in_main(cx, move |this, window, cx| {
            window.activate_window();
            this.open_thread_inner(&thread_id, false, window, cx);
        });
    }

    /// What the main window shows of a chat that is in its own window.
    pub(super) fn render_popped_away(
        &self,
        thread_id: &ThreadId,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let (back, show) = (thread_id.clone(), thread_id.clone());
        v_flex()
            .flex_1()
            .min_h_0()
            .items_center()
            .justify_center()
            .gap_3()
            .p_4()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("This chat is in its own window"),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("popped-bring-back")
                            .primary()
                            .small()
                            .label("Bring back here")
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.return_popout(&back, cx)),
                            ),
                    )
                    .child(
                        Button::new("popped-show-window")
                            .outline()
                            .small()
                            .label("Show window")
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.raise_popout(&show, cx)),
                            ),
                    ),
            )
    }

    fn render_popout(
        &mut self,
        thread_id: &ThreadId,
        composer: &Entity<TextareaState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.move_secret_cards(thread_id, window, cx);
        self.popouts.get_mut(thread_id)?.boxed.input = Some(composer.clone());
        let popout = self.popouts.get(thread_id)?;
        let pane = &popout.pane;
        // The main window's copy is the fresher one while the chat is open there.
        let items = match &self.open {
            Some(open) if open.thread.id == *thread_id => &open.items,
            _ => &pane.items,
        };
        // As the main window does, for broadcast mode.
        for item in items {
            crate::broadcast::note(item.id.as_str(), &item.text, cx);
        }
        let (running, waiting) = self.split_state(thread_id);
        let busy = running || self.preparing.contains(thread_id);
        let status = if waiting {
            "Needs your answer"
        } else if busy {
            "Working"
        } else {
            ""
        };
        let back = thread_id.clone();
        let panel_shown = self.right.tabs.get(thread_id).is_some_and(|tabs| tabs.open);
        let toggle = thread_id.clone();
        let header = h_flex()
            .flex_none()
            .min_w_0()
            .h(theme::layout::subbar_h())
            .px_3()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(status),
            )
            .child(
                Button::new("popout-return")
                    .ghost()
                    .xsmall()
                    .flex_none()
                    .label("Return to main window")
                    .on_click(cx.listener(move |this, _, _, cx| this.return_popout(&back, cx))),
            )
            .child({
                let chat = thread_id.clone();
                let shown = (self.popouts.get(thread_id)).is_some_and(|p| p.details.is_some());
                header::icon_button("popout-details-toggle", IconName::Info)
                    .toggled(shown)
                    .selected(shown)
                    .accessibility_label("Thread details")
                    .tooltip("Thread details")
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.popped_toggle_details(&chat, cx)),
                    )
            })
            .child(
                header::icon_button("popout-panel-toggle", IconName::PanelRight)
                    .toggled(panel_shown)
                    .selected(panel_shown)
                    .accessibility_label("Toggle right panel")
                    .tooltip_with_action("Toggle right panel", &ToggleRightPanel, Some(KEY_CONTEXT))
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.popped_toggle_panel(&toggle, cx)),
                    ),
            );
        let body = self.pane_body(pane, items, running, Some(window), cx);
        let cards = self.popped_cards(thread_id, items, cx);
        let question = self.question_card_of(thread_id);
        let composer = match question {
            // The question's card stands where the box does, as in the main window.
            Some(card) => {
                let of_box = composer.focus_handle(cx);
                card.update(cx, |card, _| card.stands_for(Some(of_box)));
                let stop = thread_id.clone();
                v_flex()
                    .gap_1()
                    .child(card)
                    .child(
                        h_flex().justify_end().child(
                            Button::new("question-stop")
                                .ghost()
                                .small()
                                .icon(IconName::CircleStop)
                                .label("Stop")
                                .tooltip("Stop the turn that asks")
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.stop_popped(&stop, cx)),
                                ),
                        ),
                    )
                    .into_any_element()
            }
            None => self.render_popped_composer(thread_id, composer, busy, cx),
        };
        let drop_on = thread_id.clone();
        let chat = v_flex()
            // Find has a key of its own here, as in the main window's chat.
            .key_context("PerihelionChat")
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .pt(self.find_room(thread_id))
            .on_drop(
                cx.listener(move |this, paths: &gpui_kit::ExternalPaths, _, cx| {
                    this.drop_on_popped(&drop_on, paths, cx)
                }),
            )
            .child(body)
            .child(
                v_flex()
                    .flex_none()
                    .min_w_0()
                    .px_3()
                    .pb_3()
                    .pt_2()
                    .gap_2()
                    .children(cards)
                    .child(composer),
            )
            .children(self.render_popped_find(thread_id, items, cx))
            .into_any_element();
        let below = self.render_popped_body(thread_id, chat, window, cx);
        let details = self.render_popped_details(thread_id, cx);
        let recording = self.render_popped_recording_away(thread_id, window, cx);
        Some(
            v_flex()
                .id("popout-chat")
                .relative()
                .size_full()
                .min_w_0()
                .bg(cx.theme().background)
                .text_color(cx.theme().foreground)
                .child(header)
                .child(v_flex().flex_1().min_h_0().w_full().child(below))
                .children(details)
                .children(recording)
                .into_any_element(),
        )
    }

    /// What the chat waits on the user for, and what waits to be sent.
    fn popped_cards(
        &self,
        thread_id: &ThreadId,
        items: &[Item],
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let palette = theme::palette(cx);
        let mut out = Vec::new();
        let permission = self
            .live
            .values()
            .filter(|live| live.thread_id == *thread_id)
            .find_map(Live::permission);
        if let Some(permission) = permission {
            out.push(self.render_permission(&permission, Some(thread_id), cx));
        }
        out.extend(self.render_secret_cards(thread_id, cx));
        if let Some(plan) = self.popped_plan(thread_id, items) {
            let chat = thread_id.clone();
            out.push(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .px_3()
                    .py_2()
                    .rounded(cx.theme().radius)
                    .bg(palette.inset)
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .font_medium()
                            .text_color(palette.text_secondary)
                            .child("The agent proposed a plan"),
                    )
                    .child(
                        Button::new("plan-build")
                            .primary()
                            .xsmall()
                            .label("Build it")
                            .tooltip("Leave Plan mode and have this agent build the plan")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let chat = chat.clone();
                                this.in_main(cx, move |this, window, cx| {
                                    this.build_popped_plan(&chat, window, cx)
                                });
                            })),
                    )
                    .child(
                        Button::new("plan-keep")
                            .ghost()
                            .xsmall()
                            .label("Keep planning")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.plans_dismissed.insert(plan.clone());
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            );
        }
        out.extend(self.queued_rows(thread_id, cx));
        out
    }

    /// What waits to be sent to `thread_id`, for a window or tab of its own.
    pub(super) fn queued_rows(
        &self,
        thread_id: &ThreadId,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let palette = theme::palette(cx);
        let mut out = Vec::new();
        let paused = self.queue.is_paused(thread_id);
        for item in self.queue.for_thread(thread_id) {
            let (id, chat) = (item.id, thread_id.clone());
            let (send_now, edited) = (self.row_tooltip(item), thread_id.clone());
            out.push(
                h_flex()
                    .min_w_0()
                    .gap_2()
                    .text_xs()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(palette.text_secondary)
                            .child(format!(
                                "{}: {}",
                                if paused { "Paused" } else { "Queued" },
                                item.preview()
                            )),
                    )
                    .when(item.maybe_sent, |this| {
                        this.child(
                            div()
                                .flex_none()
                                .text_color(palette.warning)
                                .child("May have been sent"),
                        )
                    })
                    .child(
                        Button::new(("popout-send-queued", id))
                            .ghost()
                            .xsmall()
                            .label("Send now")
                            .tooltip(send_now)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let chat = chat.clone();
                                this.in_main(cx, move |this, window, cx| {
                                    let how = perihelion_engine::Steer::Queued;
                                    this.send_now_in(&chat, id, how, window, cx)
                                });
                            })),
                    )
                    // The main window has its own Edit, above its box.
                    .when(self.popped(thread_id), |row| {
                        row.child(
                            Button::new(("popout-edit-queued", id))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Pencil)
                                .accessibility_label("Edit")
                                .tooltip("Edit in the message box")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.edit_popped_queued(&edited, id, cx)
                                })),
                        )
                    })
                    .child(
                        Button::new(("popout-drop-queued", id))
                            .ghost()
                            .xsmall()
                            .icon(IconName::X)
                            .accessibility_label("Remove queued message")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.queue.remove(id);
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            );
        }
        out.extend(self.skill_question(thread_id, cx));
        out
    }

    fn render_popped_composer(
        &self,
        thread_id: &ThreadId,
        composer: &Entity<TextareaState>,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = theme::palette(cx);
        let draft = self.drafts.get(thread_id);
        let files = draft.map_or(&[][..], |draft| &draft.files);
        let quotes = draft.map_or(0, |draft| {
            draft.references.len() + usize::from(draft.reply.is_some())
        });
        let comments = draft.map_or(&[][..], |draft| &draft.comments);
        let chips = h_flex()
            .flex_wrap()
            .gap_1()
            .px_3()
            .pt_2()
            .children(files.iter().enumerate().map(|(ix, file)| {
                let (chat, file) = (thread_id.clone(), file.clone());
                let name = composer_attachments::file_name(&file);
                Button::new(("popout-file", ix))
                    .outline()
                    .xsmall()
                    .icon(IconName::X)
                    .label(name.clone())
                    .accessibility_label(format!("Remove {name}"))
                    .on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.remove_popped_file(&chat, &file, cx)
                        }),
                    )
            }))
            .when(quotes > 0, |row| {
                let chat = thread_id.clone();
                row.child(
                    Button::new("popout-quotes")
                        .outline()
                        .xsmall()
                        .icon(IconName::X)
                        .label(format!("{quotes} quoted"))
                        .accessibility_label("Remove quotes")
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.remove_popped_quotes(&chat, cx)),
                        ),
                )
            })
            .children(comments.iter().map(|comment| {
                let (chat, id) = (thread_id.clone(), comment.id);
                let delete = review_comments::delete_button(comment).on_click(
                    cx.listener(move |this, _, _, cx| this.remove_popped_comment(&chat, id, cx)),
                );
                review_comments::comment_chip(comment, cx).child(delete)
            }));
        let paste = {
            let (owner, chat) = (cx.entity().downgrade(), thread_id.clone());
            let composer = composer.clone();
            move |item: &gpui_kit::ClipboardItem, _: &mut Window, cx: &mut App| {
                let selected = composer.read(cx).selected_value();
                owner
                    .update(cx, |this, cx| this.paste_popped(&chat, item, &selected, cx))
                    .unwrap_or(false)
            }
        };
        let (attach, send, stop) = (thread_id.clone(), thread_id.clone(), thread_id.clone());
        let has_draft = draft.is_some_and(ComposerDraft::says_something);
        let row = h_flex()
            .w_full()
            .min_w_0()
            .flex_wrap()
            .gap_1()
            .px_2()
            .pb_2()
            .child(
                Button::new("popout-attach")
                    .ghost()
                    .small()
                    .icon(IconName::Paperclip)
                    .accessibility_label("Attach")
                    .tooltip("Attach, or paste a file or image into the message")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.attach_popped(&attach, false, window, cx)
                    })),
            )
            .children(self.popped_controls(thread_id, cx))
            .child(div().flex_1())
            .children(self.compaction_chip_of(thread_id, busy, cx))
            .children(self.render_dictation_of(Some(thread_id), cx))
            .when(busy, |row| {
                row.child(
                    Button::new("popout-stop")
                        .danger()
                        .small()
                        .icon(IconName::Square)
                        .label("Stop")
                        .tooltip("Stop the current turn and hold queued messages")
                        .on_click(cx.listener(move |this, _, _, cx| this.stop_popped(&stop, cx))),
                )
            })
            .child(
                Button::new("popout-send")
                    .primary()
                    .small()
                    .icon(IconName::ArrowUp)
                    .accessibility_label("Send")
                    .disabled(!has_draft)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let chat = send.clone();
                        this.in_main(cx, move |this, window, cx| {
                            this.send_popped(&chat, false, window, cx)
                        });
                    })),
            );
        let error = self
            .popouts
            .get(thread_id)
            .and_then(|popout| popout.error.clone());
        v_flex()
            .id("popout-composer")
            .test_support()
            .gap_1()
            .child(
                self.with_suggestions_of(
                    Some(thread_id),
                    v_flex()
                        .rounded(px(16.))
                        .border_1()
                        .border_color(palette.outline)
                        .bg(palette.surface)
                        .child(chips)
                        .child(
                            div()
                                .key_context("PerihelionComposer")
                                .px_1()
                                .pt_1()
                                .font_family(theme::prompt_font(cx))
                                .child(
                                    Textarea::new(composer)
                                        .appearance(false)
                                        .when_some(theme::prompt_font_size(), |input, size| {
                                            input.text_size(size)
                                        })
                                        .on_paste(paste),
                                ),
                        )
                        .child(row),
                    cx,
                ),
            )
            .children(error.map(|error| {
                div()
                    .px_3()
                    .text_xs()
                    .text_color(cx.theme().danger)
                    .child(error)
            }))
            .into_any_element()
    }

    /// The model, effort, permissions and plan mode of the window's chat.
    fn popped_controls(&self, thread_id: &ThreadId, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = Vec::new();
        let thread = self
            .popouts
            .get(thread_id)
            .map(|popout| &popout.pane.thread);
        let picked = thread.and_then(|thread| self.popped_pick(thread));
        let provider = picked
            .as_ref()
            .map_or_else(String::new, |(choice, _)| choice.provider.clone());
        if let Some((choice, pick)) = picked {
            out.extend(self.popped_model_picker(thread_id, cx));
            for spec in self.popped_specs(thread_id, &choice, &pick) {
                let option = spec.id.clone();
                let label = (spec.values.iter())
                    .find(|(value, _)| *value == spec.current)
                    .map_or_else(|| spec.current.clone(), |(_, name)| name.clone());
                out.push(self.popped_menu(
                    SharedString::from(format!("popout-option-{option}")),
                    format!("{}: {label}", spec.label),
                    spec.values,
                    spec.current,
                    thread_id,
                    move |this, id, value, cx| this.popped_option(id, option.clone(), value, cx),
                    self.picks_locked(Some(thread_id)),
                    cx,
                ));
            }
        }
        let mode = self.engine.agent_runtime_mode(thread_id, &provider);
        out.push(
            self.popped_menu(
                "popout-permissions",
                mode.label().to_owned(),
                (self.engine.allowed_runtime_modes(&provider).iter())
                    .map(|mode| (mode.id().to_owned(), mode.label().to_owned()))
                    .collect(),
                mode.id().to_owned(),
                thread_id,
                |this, id, picked, cx| {
                    if let Some(mode) = RuntimeMode::ALL.iter().find(|mode| mode.id() == picked) {
                        this.popped_permissions(id, *mode, cx);
                    }
                },
                false,
                cx,
            ),
        );
        let planning = self.interaction_for(thread_id) == InteractionMode::Plan;
        let chat = thread_id.clone();
        out.push(
            Button::new("popout-plan")
                .ghost()
                .small()
                .icon(IconName::ListTodo)
                .label("Plan")
                .selected(planning)
                .toggled(planning)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let mode = if planning {
                        InteractionMode::Default
                    } else {
                        InteractionMode::Plan
                    };
                    this.popped_plan_mode(&chat, mode, cx);
                }))
                .into_any_element(),
        );
        out
    }

    fn popped_specs(
        &self,
        thread_id: &ThreadId,
        choice: &AgentChoice,
        pick: &ChatModelChoice,
    ) -> Vec<OptionSpec> {
        // The open chat's session says what it has.
        if self
            .open
            .as_ref()
            .is_some_and(|open| open.thread.id == *thread_id)
        {
            return self.option_specs();
        }
        // shortcut: options declared for a custom model show only while the
        // chat is open in the main window.
        let kept = self
            .kept_options(&turn::catalog_scope(choice))
            .unwrap_or_default();
        kept.iter()
            .filter(|option| is_tuning_option(&option.id, option.category.as_deref()))
            .map(|option| {
                in_t3_words(OptionSpec {
                    id: option.id.clone(),
                    label: option.name.clone(),
                    current: (pick.options.get(&option.id))
                        .filter(|value| offers(option, value))
                        .unwrap_or(&option.current_value)
                        .clone(),
                    values: (option.options.iter())
                        .map(|value| (value.value.clone(), value.name.clone()))
                        .collect(),
                })
            })
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    fn popped_menu(
        &self,
        id: impl Into<gpui_kit::ElementId>,
        label: String,
        values: Vec<(String, String)>,
        current: String,
        thread_id: &ThreadId,
        pick: impl Fn(&mut Self, &ThreadId, String, &mut Context<Self>) + 'static,
        locked: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (owner, chat) = (cx.entity().downgrade(), thread_id.clone());
        let pick = std::rc::Rc::new(pick);
        Button::new(id)
            .ghost()
            .small()
            .label(label)
            .disabled(locked)
            .dropdown_menu(move |mut menu, _, _| {
                for (value, name) in &values {
                    let (owner, chat, pick) = (owner.clone(), chat.clone(), pick.clone());
                    let (value, checked) = (value.clone(), *value == current);
                    menu = menu.item(
                        gpui_kit::component::menu::PopupMenuItem::new(name.clone())
                            .checked(checked)
                            .on_click(move |_, _, cx| {
                                let _ = owner
                                    .update(cx, |this, cx| pick(this, &chat, value.clone(), cx));
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }
}

fn open_popout(owner: Entity<Workspace>, thread_id: ThreadId, title: SharedString, cx: &mut App) {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::centered(None, size(px(640.), px(760.)), cx)),
        window_min_size: Some(size(px(360.), px(320.))),
        app_id: Some("io.github.syahrayhan.perihelion".into()),
        titlebar: Some(TitlebarOptions {
            title: Some(title),
            ..Default::default()
        }),
        ..Default::default()
    };
    let (holder, id) = (owner.clone(), thread_id.clone());
    let opened = gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| PopoutView::new(owner, thread_id, window, cx))
    });
    cx.spawn(async move |cx| {
        let (window, _) = opened.await?;
        cx.update(|cx| {
            holder.update(cx, |this, _| {
                if let Some(popout) = this.popouts.get_mut(&id) {
                    popout.window = Some(window);
                }
            })
        });
        anyhow::Ok(())
    })
    .detach_and_log_err(cx);
}

impl PopoutView {
    fn new(
        owner: Entity<Workspace>,
        thread: ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let sends_on_enter = owner.read(cx).settings.send_shortcut == SendShortcut::Enter;
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 8)
                .submit_on_enter(sends_on_enter)
                .placeholder("Ask for changes, or describe what to do next")
        });
        composer.update(cx, |state, cx| state.focus(window, cx));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search models…"));
        let subscriptions = [
            cx.subscribe_in(
                &search,
                window,
                |this, state, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => {
                        let query = state.read(cx).value().trim().to_lowercase();
                        this.on_chat(cx, |owner, chat, cx| {
                            if let Some(popout) = owner.popouts.get_mut(chat) {
                                popout.picker.query = query;
                                cx.notify();
                            }
                        });
                    }
                    InputEvent::PressEnter { shift, .. } => {
                        let shift = *shift;
                        this.on_chat(cx, |owner, chat, cx| {
                            owner.pick_first_match(Some(chat), shift, cx)
                        });
                    }
                    _ => {}
                },
            ),
            cx.observe_in(&owner, window, |this, owner, window, cx| {
                // Returned, deleted or archived.
                if !owner.read(cx).popouts.contains_key(&this.thread) {
                    window.remove_window();
                }
                let enter_sends = owner.read(cx).settings.send_shortcut == SendShortcut::Enter;
                this.composer
                    .update(cx, |state, cx| state.set_submit_on_enter(enter_sends, cx));
                cx.notify();
            }),
            // It closes with the main window.
            cx.observe_release_in(&owner, window, |_, _, window, _| window.remove_window()),
            cx.subscribe_in(
                &composer,
                window,
                |this, state, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => {
                        let text = state.read(cx).value().to_string();
                        if text != this.shown {
                            this.shown = text.clone();
                            let _ = this
                                .owner
                                .update(cx, |owner, cx| owner.popout_typed(&this.thread, text, cx));
                        }
                    }
                    InputEvent::PressEnter { secondary, shift } => {
                        let (chat, secondary, shift) = (this.thread.clone(), *secondary, *shift);
                        let _ = this.owner.update(cx, |owner, cx| {
                            let setting = owner.settings.send_shortcut;
                            let Some(other) = send_keys::enter_press(setting, secondary, shift)
                            else {
                                return;
                            };
                            let repeats = owner.card_focus.repeats;
                            if !owner.enter_of_card(&chat, repeats, cx) {
                                owner.in_main(cx, move |owner, window, cx| {
                                    owner.send_popped(&chat, other, window, cx)
                                });
                            }
                        });
                    }
                    _ => {}
                },
            ),
            // What had the focus went away, a comment box say. With none at all
            // the window's shortcuts would be dead.
            cx.on_focus_lost(window, |this, window, cx| {
                // The kit looks after its own.
                if window.has_active_dialog(cx) || window.has_active_sheet(cx) {
                    return;
                }
                // Only the box that just came back: an Enter meant for a field that
                // closed must not send what the box holds.
                if this.box_back {
                    this.composer.focus_handle(cx).focus(window, cx);
                } else {
                    this.focus.focus(window, cx);
                }
            }),
            // Keys let go over another window never come up in this one.
            cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active() {
                    this.dictation_key_released(cx);
                }
            }),
            // Closing it gives the chat up.
            cx.on_release(|this, cx| {
                let _ = this.owner.update(cx, |owner, cx| {
                    owner.take_back(&this.thread, cx);
                });
            }),
        ];
        Self {
            owner: owner.downgrade(),
            thread,
            composer,
            search,
            shown: String::new(),
            focus: cx.focus_handle(),
            box_shown: true,
            box_back: false,
            _subscriptions: subscriptions,
        }
    }

    /// Runs `act` in the workspace for this window's chat.
    fn on_chat(
        &self,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut Workspace, &ThreadId, &mut Context<Workspace>),
    ) {
        let _ = self
            .owner
            .update(cx, |owner, cx| act(owner, &self.thread, cx));
    }

    fn dictation_key_released(&self, cx: &mut Context<Self>) {
        self.on_chat(cx, |owner, chat, cx| {
            owner.dictation_key_released(Some(chat), cx)
        });
    }

    /// Quits as the main window does, which comes forward for its hint or question.
    fn quit(&self, press: Option<bool>, cx: &mut Context<Self>) {
        let _ = self.owner.update(cx, |owner, cx| {
            owner.in_main(cx, move |this, window, cx| {
                window.activate_window();
                this.quit_asked(press, window, cx);
            });
        });
    }

    /// Runs an app-wide command in the main window, as T3 does.
    fn forward(&self, action: &dyn gpui_kit::Action, cx: &mut Context<Self>) {
        let action = action.boxed_clone();
        let _ = self.owner.update(cx, |owner, cx| {
            owner.in_main(cx, move |_, window, cx| {
                window.activate_window();
                window.dispatch_action(action, cx);
            });
        });
    }
}

impl Render for PopoutView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let thread = self.thread.clone();
        // The draft can change from outside: the main window, or a failed send.
        let draft = self
            .owner
            .read_with(cx, |owner, _| {
                owner
                    .drafts
                    .get(&thread)
                    .map_or_else(String::new, |draft| draft.text.clone())
            })
            .unwrap_or_default();
        if draft != self.shown {
            self.shown = draft.clone();
            let end = draft.len();
            self.composer.update(cx, |state, cx| {
                state.set_value(draft, window, cx);
                state.set_selected_range(end..end, cx);
            });
        }
        // The box that comes back takes the keyboard back.
        let box_shown = (self.owner)
            .read_with(cx, |owner, _| owner.popped_box_shown(&thread, window))
            .unwrap_or(false);
        let was_shown = std::mem::replace(&mut self.box_shown, box_shown);
        self.box_back = box_shown && !was_shown;
        // And a question's card takes it from the box it replaces, which had it but for
        // what closed a moment ago.
        let asked = was_shown
            && !box_shown
            && (self.owner)
                .read_with(cx, |owner, _| owner.question_card_of(&thread).is_some())
                .unwrap_or(false);
        if (self.box_back || asked) && self.focus.is_focused(window) {
            self.composer.focus_handle(cx).focus(window, cx);
        }
        let composer = self.composer.clone();
        let search = self.search.clone();
        let body = self.owner.update(cx, |owner, cx| {
            if let Some(popout) = owner.popouts.get_mut(&thread) {
                popout.picker.search = Some(search);
            }
            owner.render_popout(&thread, &composer, window, cx)
        });
        macro_rules! forwards {
            ($root:expr, $($action:ident),*) => {
                $root$(.on_action(cx.listener(|this, action: &$action, _, cx| {
                    this.forward(action, cx)
                })))*
            };
        }
        let root = div()
            .size_full()
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &StopTurn, window, cx| {
                // As in the main window: only while no text field but an empty
                // message box has the focus.
                let empty_box = this.composer.focus_handle(cx).is_focused(window)
                    && this.composer.read(cx).value().is_empty();
                let idle = this.focus.is_focused(window) || window.focused(cx).is_none();
                if !empty_box && !idle {
                    return cx.propagate();
                }
                let chat = this.thread.clone();
                let _ = this
                    .owner
                    .update(cx, |owner, cx| owner.stop_popped(&chat, cx));
            }))
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let _ =
                    (this.owner).update(cx, |owner, _| owner.card_focus.repeats = event.is_held);
                if quit::is_quit_key(&event.keystroke, cx) {
                    cx.stop_propagation();
                    this.quit(Some(event.is_held), cx);
                }
            }))
            .on_action(cx.listener(|this, _: &QuitApp, _, cx| this.quit(quit::key_press(), cx)))
            // A tab of the panel first, then the window.
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                let chat = this.thread.clone();
                let closed = this
                    .owner
                    .update(cx, |owner, cx| owner.popped_close_shown(&chat, cx));
                if !closed.unwrap_or(false) {
                    window.remove_window();
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleRightPanel, _, cx| {
                this.on_chat(cx, |owner, chat, cx| owner.popped_toggle_panel(chat, cx))
            }))
            .on_action(cx.listener(|this, _: &TogglePanelSize, _, cx| {
                this.on_chat(cx, |owner, chat, cx| owner.popped_toggle_size(chat, cx))
            }))
            .on_action(cx.listener(|this, _: &ToggleTerminal, _, cx| {
                this.on_chat(cx, |owner, chat, cx| {
                    owner.popped_toggle(chat, Surface::Terminal, cx)
                })
            }))
            .on_action(cx.listener(|this, _: &ToggleDiff, _, cx| {
                this.on_chat(cx, |owner, chat, cx| {
                    owner.popped_toggle(chat, Surface::Diff, cx)
                })
            }))
            .on_action(cx.listener(|this, _: &ToggleFileExplorer, _, cx| {
                this.on_chat(cx, |owner, chat, cx| {
                    owner.popped_toggle(chat, Surface::Files, cx)
                })
            }))
            .on_action(cx.listener(|this, _: &ToggleModelPicker, window, cx| {
                this.on_chat(cx, |owner, chat, cx| {
                    owner.popped_toggle_picker(chat, window, cx)
                })
            }))
            .on_action(cx.listener(|this, _: &Dictate, window, cx| {
                this.on_chat(cx, |owner, chat, cx| {
                    owner.toggle_dictation_in(Some(chat), true, window, cx)
                })
            }))
            .on_modifiers_changed(cx.listener(|this, event: &ModifiersChangedEvent, _, cx| {
                if !(event.modifiers.platform || event.modifiers.control) {
                    this.dictation_key_released(cx);
                }
            }))
            .on_key_up(cx.listener(|this, _, _, cx| this.dictation_key_released(cx)))
            .on_action(cx.listener(|this, _: &CiteSelection, window, cx| {
                this.on_chat(cx, |owner, _, cx| owner.cite_selection(window, cx))
            }))
            .on_action(cx.listener(|this, _: &OpenThreadFind, window, cx| {
                this.on_chat(cx, |owner, chat, cx| {
                    owner.popped_open_find(chat, window, cx)
                })
            }))
            .on_action(cx.listener(|this, _: &OpenRootThreadFind, window, cx| {
                this.on_chat(cx, |owner, chat, cx| {
                    owner.popped_open_find(chat, window, cx)
                })
            }))
            .on_action(|_: &MinimizeWindow, window, _| window.minimize_window());
        forwards!(
            root,
            OpenCommandPalette,
            OpenFilePicker,
            OpenProjectSearch,
            NewChat,
            NewLocalChat,
            NewScratchChat,
            OpenUsage,
            OpenSettings
        )
        .children(body.ok().flatten())
    }
}

#[cfg(test)]
mod tests;
