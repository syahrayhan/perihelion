//! Side chats (`/side`, `/btw`, Cmd+;): chats forked from the open one and
//! listed under it alone, shown in tabs beside it with a message box of their
//! own, as in T3 Code.

use super::ci::session_hint;
use super::drafts::ComposerDraft;
use super::last_run::LastRun;
use super::render::details_card::row;
use super::tab_state::TabActivity;
use super::*;
use gpui_kit::base::TestSupportExt as _;

/// The message box of one side chat's tab.
pub(super) struct SideBox {
    pub(super) input: Entity<TextareaState>,
    /// What "Ask in side chat" put there: a box holding only this was not written in.
    pub(super) prefill: String,
    _events: Subscription,
}

/// The name of a side chat: its own once its first message gave it one.
pub(super) fn side_title(thread: &Thread) -> String {
    if thread.title == UNTITLED {
        "Side chat".to_owned()
    } else {
        thread.title.clone()
    }
}

impl Workspace {
    /// The side chat `id` is, when it is one.
    pub(super) fn side_chat(&self, id: &ThreadId) -> Option<&Thread> {
        self.side_chats
            .values()
            .flatten()
            .find(|side| side.id == *id)
    }

    /// `chat` and the side chats beside it.
    pub(super) fn with_side_chats(&self, chat: &ThreadId) -> Vec<ThreadId> {
        let sides = self.side_chats.get(chat).into_iter().flatten();
        std::iter::once(chat.clone())
            .chain(sides.map(|side| side.id.clone()))
            .collect()
    }

    /// What the side chats of `chat` are at, for the row that lists it: one
    /// that asks before one that works.
    pub(super) fn side_activity(&self, chat: &ThreadId) -> Option<TabActivity> {
        (self.side_chats.get(chat).into_iter().flatten())
            .filter_map(|side| self.thread_activity(&side.id))
            .min()
    }

    /// The details card's "Side chats": those of the open chat, or in a side
    /// chat the way back to the chat it is beside.
    pub(super) fn side_chat_rows(
        &self,
        open: &OpenThread,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let chat = &open.thread.id;
        if self.side_chat(chat).is_some() {
            let parent = open.thread.parent_thread_id.clone();
            return parent
                .map(|parent| {
                    row("side-chat-parent", IconName::ArrowUp, "Main chat", cx)
                        .w_full()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_thread(&parent, window, cx)
                        }))
                        .into_any_element()
                })
                .into_iter()
                .collect();
        }
        let mut rows: Vec<AnyElement> = (self.side_chats.get(chat).into_iter().flatten())
            .map(|side| {
                let state = match self.thread_activity(&side.id) {
                    Some(TabActivity::NeedsApproval | TabActivity::NeedsInput) => {
                        " · Needs your answer"
                    }
                    Some(TabActivity::Running) => " · Working",
                    None => "",
                };
                let label = format!("{}{state}", side_title(side));
                let id = side.id.clone();
                row(
                    SharedString::from(format!("side-chat-row-{id}")),
                    IconName::MessagesSquare,
                    &label,
                    cx,
                )
                .w_full()
                .on_click(
                    cx.listener(move |this, event: &gpui_kit::ClickEvent, window, cx| {
                        let other = event.modifiers().secondary(cx);
                        this.open_helper(&id, other, window, cx)
                    }),
                )
                .into_any_element()
            })
            .collect();
        if !rows.is_empty() {
            let heading = div()
                .px_4()
                .py_1()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child("Side chats")
                .into_any_element();
            rows.insert(0, heading);
        }
        rows
    }

    /// A side chat of the open chat, on its agent and model; `None` with the
    /// reason said when there can't be one.
    fn create_side_chat(&mut self, cx: &mut Context<Self>) -> Option<ThreadId> {
        let parent = self.open.as_ref()?.thread.id.clone();
        if self.blocked_named_scope.is_some() || !self.active_project_default_is_available() {
            self.notice = Some("This chat’s named account is disconnected. Choose an account before asking a side question.".into());
            cx.notify();
            return None;
        }
        let side = match self.engine.create_side_chat(&parent, UNTITLED) {
            Ok(side) => side,
            Err(error) => {
                self.notice = Some(error.to_string().into());
                cx.notify();
                return None;
            }
        };
        let pick = self.composer_pick();
        let run = LastRun {
            scope: pick.agent_id.clone(),
            model: pick.model.clone(),
            options: pick.options.clone().into_iter().collect(),
            interaction: InteractionMode::Default,
        };
        self.keep_chat_pick(side.id.clone(), pick);
        self.last_runs.insert(side.id.clone(), run);
        self.reload_projects();
        cx.notify();
        Some(side.id)
    }

    /// Shows the side chat `id` where Settings says, ready to type in.
    pub(super) fn show_side_chat(
        &mut self,
        id: &ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_helper(id, false, window, cx);
        match self.side_boxes.get(id) {
            Some(side) => side
                .input
                .clone()
                .update(cx, |state, cx| state.focus(window, cx)),
            None => self
                .composer
                .update(cx, |state, cx| state.focus(window, cx)),
        }
    }

    /// The shortcut, the panel's + menu and `/side`: a new side chat, shown.
    pub(super) fn new_side_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.create_side_chat(cx) {
            self.show_side_chat(&id, window, cx);
        }
    }

    /// `/btw` with a question asks it in a new side chat; alone it opens one.
    pub(super) fn slash_btw(
        &mut self,
        question: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let question = question.trim();
        let asked = cite::written_out(question, &self.attached_references);
        // Refused before there is a side chat to leave empty.
        let sent = !self.refuses_long_text(&asked, cx)
            && self.create_side_chat(cx).is_some_and(|id| {
                self.show_side_chat(&id, window, cx);
                question.is_empty() || self.say_in_side_chat(&id, asked, window, cx)
            });
        if sent {
            self.take_cites(question);
        } else if !question.is_empty() {
            // What was typed stays for another try.
            self.composer.update(cx, |state, cx| {
                state.set_value(format!("/btw {question}"), window, cx)
            });
        }
    }

    /// A new side chat with `selected` quoted in its box. Nothing is sent.
    pub(super) fn ask_in_side_chat(
        &mut self,
        thread: &ThreadId,
        selected: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .open
            .as_ref()
            .is_none_or(|open| &open.thread.id != thread)
        {
            return;
        }
        let Some(id) = self.create_side_chat(cx) else {
            return;
        };
        let quote = format!("{}\n\n", side_actions::block_quote(selected));
        self.show_side_chat(&id, window, cx);
        match self.side_boxes.get_mut(&id) {
            Some(side) => {
                side.prefill = quote.clone();
                let input = side.input.clone();
                input.update(cx, |state, cx| state.set_value(quote, window, cx));
            }
            // Shown in the main view: its composer takes the quote.
            None => self.append_to_composer(&quote, window, cx),
        }
    }

    /// The box of the side chat `id`'s tab, made when the tab first shows.
    pub(super) fn ensure_side_box(
        &mut self,
        id: &ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.side_chat(id).is_none() || self.side_boxes.contains_key(id) {
            return;
        }
        let enter_sends = self.settings.send_shortcut == SendShortcut::Enter;
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 8)
                .submit_on_enter(true)
                .placeholder("Ask in this side chat")
        });
        input.update(cx, |state, cx| state.set_submit_on_enter(enter_sends, cx));
        let chat = id.clone();
        let events = cx.subscribe_in(
            &input,
            window,
            move |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { secondary, shift } = event
                    && send_keys::enter_press(this.settings.send_shortcut, *secondary, *shift)
                        .is_some()
                {
                    this.send_side_box(&chat, window, cx);
                }
            },
        );
        self.side_boxes.insert(
            id.clone(),
            SideBox {
                input,
                prefill: String::new(),
                _events: events,
            },
        );
    }

    /// Sends what the box of the side chat `id` holds.
    pub(super) fn send_side_box(
        &mut self,
        id: &ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(input) = self.side_boxes.get(id).map(|side| side.input.clone()) else {
            return;
        };
        let text = input.read(cx).value().trim().to_owned();
        if !text.is_empty() && self.say_in_side_chat(id, text, window, cx) {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        }
    }

    /// Where a turn of the side chat `id` runs and on which agent: its own
    /// pick, never the one the composer shows for another chat.
    fn side_chat_target(&self, id: &ThreadId) -> Option<(TurnTarget, AgentChoice)> {
        let project = self.side_chat(id)?.project_id.clone();
        let pick = self.saved_chat_pick(id);
        let hint = match &pick {
            Some(pick) if !pick.agent_id.is_empty() => Some((
                pick.agent_id.clone(),
                pick.model.clone().unwrap_or_default(),
            )),
            _ => session_hint(&self.engine, id),
        };
        let (choice, model) = self.agent_for(&project, hint)?;
        let target = TurnTarget {
            thread_id: id.clone(),
            workdir: self.engine.workdir_of(id).ok()?,
            model,
            options: pick
                .map(|pick| pick.options.into_iter().collect())
                .unwrap_or_default(),
        };
        Some((target, choice))
    }

    /// Sends `text` to the side chat `id`, or queues it behind its turn. Says
    /// whether it was taken.
    pub(super) fn say_in_side_chat(
        &mut self,
        id: &ThreadId,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.refuses_long_text(&text, cx) {
            return false;
        }
        cx.notify();
        if self.thread_busy(id) {
            let draft = ComposerDraft {
                text,
                ..ComposerDraft::default()
            };
            self.queue.push_draft(id.clone(), draft);
            return true;
        }
        let Some((target, choice)) = self.side_chat_target(id) else {
            self.notice = Some(
                "This side chat's agent can't be used now. Open it in the main view to pick another."
                    .into(),
            );
            return false;
        };
        self.queue.resume(id);
        self.launch_turn(
            target,
            choice,
            TurnMessage::Typed(text),
            Vec::new(),
            window,
            cx,
        )
    }

    /// Sends what waits in side chats that are not the open chat, whose own
    /// queue goes the usual way.
    pub(super) fn dispatch_side_queues(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.open.as_ref().map(|open| open.thread.id.clone());
        let waiting: Vec<ThreadId> = self
            .side_boxes
            .keys()
            .filter(|id| Some(*id) != open.as_ref() && !self.thread_busy(id) && self.queue.has(id))
            .cloned()
            .collect();
        for id in waiting {
            let Some(item) = self.queue.pop_next(&id) else {
                continue;
            };
            let sent = self.side_chat_target(&id).is_some_and(|(target, choice)| {
                let (images, _) = split_images(&item.draft.files, &target.workdir);
                let message = TurnMessage::Queued(
                    item.draft.clone(),
                    item.fresh,
                    item.steer,
                    item.by_app || item.agent.is_some(),
                );
                self.launch_turn(target, choice, message, images, window, cx)
            });
            if !sent {
                self.queue.put_back(item);
                self.queue.pause(id);
            }
        }
    }

    /// Answers what the side chat `id`'s agent asked to do.
    fn answer_side_permission(
        &mut self,
        id: &ThreadId,
        request: &str,
        option: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let asking = self.live.values_mut().find(|live| {
            live.thread_id == *id
                && live
                    .permission()
                    .is_some_and(|permission| permission.request_id == request)
        });
        let Some(live) = asking else { return };
        live.mcp.offers.remove(request);
        live.answered.insert(request.to_owned());
        let decision = match option {
            Some(option) => PermissionDecision::Selected(option),
            None => PermissionDecision::Cancelled,
        };
        if let Err(error) = live.connection.respond_permission(request, decision) {
            self.notice = Some(format!("Couldn't send your answer: {error}").into());
        }
        cx.notify();
    }

    /// Deletes, of the side chats `closed`, those nobody wrote in.
    pub(super) fn discard_unused_side_chats(
        &mut self,
        closed: Vec<ThreadId>,
        cx: &mut Context<Self>,
    ) {
        for id in closed {
            let written = self.side_boxes.get(&id).is_some_and(|side| {
                let text = side.input.read(cx).value();
                !text.trim().is_empty() && text.trim() != side.prefill.trim()
            });
            if self.side_chat(&id).is_none()
                || written
                || self.thread_busy(&id)
                || self.queue.has(&id)
            {
                continue;
            }
            let engine = self.engine.clone();
            cx.spawn(async move |this, cx| {
                let chat = id.clone();
                let deleted = cx
                    .background_spawn(async move { engine.delete_unused_side_chat(&chat) })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    match deleted {
                        Ok(true) => {
                            this.drop_side_chats(|gone| *gone == id);
                            this.forget_chats(|gone| *gone == id);
                            this.reload_projects();
                        }
                        Ok(false) => {}
                        Err(error) => this.fail("Couldn't remove the side chat", error),
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// Forgets the boxes and tabs of side chats that are gone.
    pub(super) fn drop_side_chats(&mut self, gone: impl Fn(&ThreadId) -> bool) {
        self.side_boxes.retain(|id, _| !gone(id));
        self.tab_panes.retain(|id, _| !gone(id));
        for tabs in self.right.tabs.values_mut() {
            let slots: Vec<u32> = (tabs.threads.iter())
                .filter(|(_, id)| gone(id))
                .map(|(slot, _)| *slot)
                .collect();
            if slots.is_empty() {
                continue;
            }
            tabs.retain(|tab| !matches!(tab, Surface::Thread(slot) if slots.contains(&slot)));
            for slot in slots {
                tabs.threads.remove(&slot);
            }
        }
    }

    /// Deletes the side chat `id` for good, after asking when Settings says to.
    fn ask_delete_side_chat(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        if !self.settings.confirm_delete {
            return self.remove_thread(id, true, window, cx);
        }
        let Some(title) = self.side_chat(&id).map(side_title) else {
            return;
        };
        let owner = cx.entity().downgrade();
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let (owner, id) = (owner.clone(), id.clone());
            alert
                .title(format!("Delete side chat \u{201c}{title}\u{201d}?"))
                .description("This permanently clears its conversation history.")
                .ok_text("Delete")
                .ok_variant(ButtonVariant::Danger)
                .confirm()
                .on_ok(move |_, window, cx| {
                    let _ = owner.update(cx, |this, cx| {
                        this.remove_thread(id.clone(), true, window, cx)
                    });
                    true
                })
        });
    }

    /// The tab of the side chat `id`: its own messages, what its agent asks,
    /// and its message box.
    pub(super) fn render_side_tab(
        &self,
        id: &ThreadId,
        pane: &split::SplitPane,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = theme::palette(cx);
        let (running, waiting) = self.split_state(id);
        // What it was forked from is the parent's to show.
        let own = (pane.items.iter())
            .position(|item| item.run_id.is_some())
            .unwrap_or(pane.items.len());
        let own = &pane.items[own..];
        let answer = own
            .iter()
            .rev()
            .find(|item| item.kind == ItemKind::AssistantMessage)
            .map(|item| item.text.clone());

        let pick = self.saved_chat_pick(id);
        let agent = pick.as_ref().and_then(|pick| {
            (self.agents.iter())
                .find(|agent| agent.provider_scope() == pick.agent_id)
                .map(|agent| agent.label.clone())
        });
        let model = pick.and_then(|pick| pick.model);
        let state = if waiting {
            "Needs your answer"
        } else if running {
            "Working"
        } else {
            "Not working"
        };
        let about: Vec<String> = std::iter::once(state.to_owned())
            .chain(agent)
            .chain(model)
            .collect();

        let (main, doomed) = (id.clone(), id.clone());
        let header = h_flex()
            .flex_none()
            .min_w_0()
            .px_3()
            .py_1()
            .gap_1()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().text_sm().child(side_title(&pane.thread)))
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .text_color(palette.text_secondary)
                            .child(about.join(" · ")),
                    ),
            )
            .child(
                Button::new("side-add-to-chat")
                    .outline()
                    .xsmall()
                    .flex_none()
                    .label("Add to chat")
                    .disabled(answer.is_none())
                    .tooltip(if answer.is_some() {
                        "Put the last answer in this chat's message box"
                    } else {
                        "Available after the first answer"
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(answer) = &answer {
                            this.add_side_answer_to_chat(answer, window, cx);
                        }
                    })),
            )
            .child(
                Button::new("thread-tab-main")
                    .ghost()
                    .xsmall()
                    .flex_none()
                    .icon(IconName::Maximize2)
                    .accessibility_label("Open in main view")
                    .tooltip("Open in main view")
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.open_thread(&main, window, cx)),
                    ),
            )
            .child(
                Button::new("side-delete")
                    .ghost()
                    .xsmall()
                    .flex_none()
                    .icon(IconName::Trash)
                    .accessibility_label("Delete side chat")
                    .tooltip("Delete side chat")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.ask_delete_side_chat(doomed.clone(), window, cx)
                    })),
            );

        let body = if own.is_empty() {
            v_flex()
                .flex_1()
                .p_4()
                .justify_center()
                .items_center()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child("Ask about this chat. The side chat has its context.")
                .into_any_element()
        } else {
            self.pane_body(pane, own, running, false, cx)
        };

        v_flex()
            .id("thread-tab")
            .test_support()
            .size_full()
            .min_w_0()
            .child(header)
            .child(body)
            .children(self.render_side_permission(id, cx))
            .children(self.pane_question(id))
            .children(self.render_side_box(id, running, cx))
            .into_any_element()
    }

    /// What the side chat's agent waits to be allowed, with its answers.
    fn render_side_permission(&self, id: &ThreadId, cx: &mut Context<Self>) -> Option<AnyElement> {
        let permission = (self.live.values())
            .filter(|live| live.thread_id == *id)
            .find_map(Live::permission)?;
        // shortcut: keeping a tool approval is offered in the main view alone.
        let mut choices: Vec<(SharedString, Option<String>)> = (permission.options.into_iter())
            .filter(|(option, _)| option != ALWAYS_ALLOW)
            .map(|(option, label)| (label, Some(option)))
            .collect();
        if choices.is_empty() {
            choices.push(("Don't allow".into(), None));
        }
        let buttons: Vec<_> = choices
            .into_iter()
            .map(|(label, option)| {
                let (chat, request) = (id.clone(), permission.request_id.clone());
                Button::new(SharedString::from(format!("side-allow-{label}")))
                    .outline()
                    .xsmall()
                    .label(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.answer_side_permission(&chat, &request, option.clone(), cx)
                    }))
            })
            .collect();
        Some(
            v_flex()
                .id("side-permission")
                .flex_none()
                .min_w_0()
                .px_3()
                .py_2()
                .gap_1()
                .border_t_1()
                .border_color(cx.theme().border)
                .bg(theme::palette(cx).inset)
                .child(div().text_sm().child(permission.title))
                .children((permission.hook.into_iter()).map(|row| div().text_xs().child(row)))
                .child(h_flex().flex_wrap().gap_1().children(buttons))
                .into_any_element(),
        )
    }

    /// The message box, with what waits to be sent and the turn's Stop.
    fn render_side_box(
        &self,
        id: &ThreadId,
        running: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let input = self.side_boxes.get(id)?.input.clone();
        let (send, stop) = (id.clone(), id.clone());
        let queued: Vec<_> = (self.queue.for_thread(id))
            .map(|item| (item.id, item.draft.text.clone()))
            .collect();
        Some(
            v_flex()
                .flex_none()
                .min_w_0()
                .p_2()
                .gap_1()
                .border_t_1()
                .border_color(cx.theme().border)
                .children(queued.into_iter().map(|(queued, text)| {
                    h_flex()
                        .min_w_0()
                        .gap_1()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(format!("Queued: {text}")),
                        )
                        .child(
                            Button::new(("side-unqueue", queued))
                                .ghost()
                                .xsmall()
                                .icon(IconName::X)
                                .accessibility_label("Remove from queue")
                                .tooltip("Remove from queue")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.queue.remove(queued);
                                    cx.notify();
                                })),
                        )
                }))
                .child(Textarea::new(&input).aria_label("Message this side chat"))
                .child(
                    h_flex()
                        .justify_end()
                        .gap_1()
                        .when(running, |row| {
                            row.child(
                                Button::new("side-stop")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::CircleStop)
                                    .label("Stop")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.stop_chat_turn(&stop, cx)
                                    })),
                            )
                        })
                        .child(
                            Button::new("side-send")
                                .primary()
                                .xsmall()
                                .label(if running { "Queue" } else { "Send" })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.send_side_box(&send, window, cx)
                                })),
                        ),
                )
                .into_any_element(),
        )
    }
}
