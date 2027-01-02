//! The box you write in: the message on top, one row of controls below it.

use super::*;
use composer_controls::{Controls, Primary};
use gpui_kit::component::spinner::Spinner;

fn emphasis(button: Button, default: bool) -> Button {
    if default {
        button.outline()
    } else {
        button.ghost()
    }
}

impl Workspace {
    pub(super) fn render_composer(&self, open: &OpenThread, cx: &mut Context<Self>) -> AnyElement {
        if let Some(card) = self.question_card_of(&open.thread.id) {
            return self.render_question_composer(open, card, cx);
        }
        let palette = theme::palette(cx);
        let mut controls = Controls::new(
            self.preparing_open(),
            open.running.is_some(),
            self.composer.read(cx).text().chars(),
        );
        // A worktree being made can be stopped, unlike a turn being planned.
        let making = self.making_open();
        if making {
            controls.primary = Primary::Stop;
            controls.show_follow_ups = false;
        }
        // Comments or attached references alone are a message.
        controls.has_draft |=
            !self.review_comments.read(cx).is_empty() || !self.attached_references.is_empty();
        let mut hint = controls.hint(
            !self.attached_files.is_empty(),
            self.settings.send_shortcut == SendShortcut::Enter,
            cfg!(target_os = "macos"),
        );
        if making {
            hint = "Preparing worktree…";
        }
        if hint == composer_controls::INTERRUPTS_HINT && self.joins_turn() {
            hint = composer_controls::JOINS_HINT;
        }
        if hint == composer_controls::INTERRUPTS_HINT && self.steer_waits() {
            hint = composer_controls::WAITS_HINT;
        }
        let planning = self.interaction_mode == InteractionMode::Plan;

        let left = h_flex()
            .flex_none()
            .gap_1()
            .child(
                Button::new("attach")
                    .custom(timeline::quiet(cx))
                    .size(px(28.))
                    .icon(Icon::new(IconName::Paperclip).size(px(16.)))
                    .accessibility_label("Attach")
                    .tooltip("Attach, or paste a file or image into the message")
                    .dropdown_menu({
                        let owner = cx.entity().downgrade();
                        move |menu, _, _| Self::attach_menu(menu, owner.clone())
                    }),
            )
            // Modes that differ from the default say so; the default is quiet.
            .when(planning, |row| {
                row.child(
                    Button::new("plan-toggle")
                        .ghost()
                        .small()
                        .icon(IconName::ListTodo)
                        .label("Plan")
                        .selected(true)
                        .toggled(true)
                        .tooltip("The agent plans before it edits. Click to turn plan mode off.")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.set_interaction_mode(InteractionMode::Default, cx)
                        })),
                )
            });

        let right = h_flex()
            .flex_1()
            .min_w_0()
            .flex_wrap()
            .justify_end()
            .gap_1p5()
            .child(self.picker_and_permissions(cx))
            .when(controls.show_follow_ups && controls.has_draft, |row| {
                row.child(
                    // The one Enter does is outlined.
                    Button::new("steer")
                        .map(|button| emphasis(button, !self.settings.queue_follow_ups))
                        .small()
                        .label("Steer")
                        .tooltip(self.steer_tooltip())
                        .on_click(cx.listener(|this, _, window, cx| this.steer(window, cx))),
                )
                .child(
                    Button::new("queue")
                        .map(|button| emphasis(button, self.settings.queue_follow_ups))
                        .small()
                        .label("Queue")
                        .tooltip("Send this when the agent finishes")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.send(window, cx);
                        })),
                )
            })
            .children(self.render_compaction_chip(open, cx))
            .children(self.render_dictation(cx))
            .child(self.render_primary_action(open, &controls, hint, cx));

        let drop_line = cx.theme().primary;
        let input = v_flex()
            .id("composer")
            .key_context("PerihelionComposer")
            .test_support()
            .rounded(px(16.))
            .border_1()
            .border_color(palette.outline)
            .bg(palette.surface)
            .when(!cx.theme().is_dark(), |this| this.shadow_xs())
            .drag_over::<gpui_kit::ExternalPaths>(move |style, _, _, _| {
                style.border_color(drop_line)
            })
            .drag_over::<drag::DraggedThread>(move |style, _, _, _| style.border_color(drop_line))
            .when_some(self.render_read_aloud(cx), |this, player| {
                this.child(div().px_3().pt_3().child(player))
            })
            .when_some(self.render_pending_attachments(cx), |this, attachments| {
                this.child(div().px_3().pt_3().child(attachments))
            })
            .children(
                self.render_reply_draft(cx)
                    .map(|reply| div().px_3().pt_3().child(reply)),
            )
            .children(
                self.render_comment_chips(cx)
                    .map(|chips| div().px_3().pt_3().child(chips)),
            )
            .when_some(self.render_chat_references(cx), |this, panel| {
                this.child(div().px_3().pt_3().child(panel))
            })
            .children(
                self.render_key_chips(cx)
                    .map(|chips| div().px_3().pt_3().child(chips)),
            )
            .child(
                div()
                    .px_1()
                    .pt_2()
                    .min_h(px(64.))
                    .font_family(theme::prompt_font(cx))
                    .on_action(cx.listener(Self::replace_misspelling))
                    .child(
                        Textarea::new(&self.composer)
                            .appearance(false)
                            .context_menu({
                                let composer = self.composer.clone();
                                move |menu, _, cx| {
                                    let state = composer.read(cx);
                                    composer_spelling::menu(
                                        menu,
                                        &state.value(),
                                        state.context_menu_offset(),
                                        state.context_menu_capabilities(),
                                    )
                                }
                            })
                            .when_some(theme::prompt_font_size(), |input, size| {
                                input.text_size(size)
                            })
                            .map(|input| self.with_chip_tokens(input, cx))
                            .readonly(self.dictation_sends())
                            .on_paste({
                                let workspace = cx.entity().downgrade();
                                move |item, window, cx| {
                                    let mut images = Vec::new();
                                    let mut paths = Vec::new();
                                    for entry in item.entries() {
                                        match entry {
                                            gpui_kit::ClipboardEntry::Image(image) => images.push(
                                                (image.format.extension(), image.bytes.clone()),
                                            ),
                                            gpui_kit::ClipboardEntry::ExternalPaths(external) => {
                                                paths.extend(external.paths().iter().cloned())
                                            }
                                            _ => {}
                                        }
                                    }
                                    if images.is_empty() && paths.is_empty() {
                                        return item.text().is_some_and(|text| {
                                            workspace
                                                .update(cx, |this, cx| {
                                                    this.paste_secret_keys(&text, window, cx)
                                                        || this
                                                            .paste_chat_reference(&text, window, cx)
                                                        || this.paste_large_text(&text, cx)
                                                })
                                                .unwrap_or(false)
                                        });
                                    }
                                    workspace
                                        .update(cx, |this, cx| {
                                            this.paste_attachments(images, paths, cx)
                                        })
                                        .unwrap_or(false)
                                }
                            }),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .px_3()
                    .pb_3()
                    .gap_2()
                    .child(left)
                    .child(right),
            );

        v_flex()
            .gap_1()
            .child(self.with_stash(
                self.with_next_prompt(
                    self.with_suggestions(self.with_rich_text(input, cx), cx),
                    cx,
                ),
                cx,
            ))
            .children(self.render_length_error(cx))
            .children(self.render_live_quota_details(cx))
            .into_any_element()
    }

    fn attach_menu(menu: PopupMenu, owner: WeakEntity<Workspace>) -> PopupMenu {
        let item =
            |label: &'static str,
             icon: IconName,
             act: fn(&mut Workspace, &mut Window, &mut Context<Workspace>)| {
                let owner = owner.clone();
                PopupMenuItem::new(label)
                    .icon(icon)
                    .on_click(move |_, window, cx| {
                        let _ = owner.update(cx, |this, cx| act(this, window, cx));
                    })
            };
        menu.item(item("Files…", IconName::File, |this, window, cx| {
            this.attach_files(false, window, cx)
        }))
        .item(item("Folder…", IconName::Folder, |this, window, cx| {
            this.attach_files(true, window, cx)
        }))
        .item(item("Secret…", IconName::KeyRound, |this, window, cx| {
            let at = this.composer.read(cx).cursor();
            this.open_add_secret(at, window, cx)
        }))
    }

    /// The round button that sends, or stops the running turn.
    fn render_primary_action(
        &self,
        open: &OpenThread,
        controls: &Controls,
        hint: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let stop_requested = open
            .running
            .as_ref()
            .and_then(|key| self.live.get(key))
            .is_some_and(|live| live.stop_requested);
        let round = |id: &'static str| Button::new(id).size(px(32.)).rounded_full();
        let waiting = self.pending_key_reason(cx);
        crate::motion::ChangeFade::new(
            SharedString::from(format!("primary-action-{}", open.thread.id)),
            (controls.primary, stop_requested),
            match controls.primary {
                Primary::Stop => round("stop")
                    .danger()
                    // `loading` would swallow the click that asks again.
                    .map(|stop| {
                        if stop_requested {
                            stop.child(Spinner::new().xsmall())
                        } else {
                            stop.icon(Icon::new(IconName::Square).size(px(12.)))
                        }
                    })
                    .accessibility_label(if stop_requested {
                        "Stop requested"
                    } else {
                        "Stop"
                    })
                    .tooltip(if stop_requested {
                        "Waiting for the agent to stop. Click to request again."
                    } else {
                        "Stop the current turn and hold queued messages"
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                Primary::Starting => round("starting-turn")
                    .loading(true)
                    .disabled(true)
                    .accessibility_label("Starting…")
                    .tooltip(hint),
                Primary::Send => round("send")
                    .primary()
                    .icon(Icon::new(IconName::ArrowUp).size(px(16.)))
                    .accessibility_label(match self.compaction_send_hint(open) {
                        Some(_) => "Compact and send",
                        None => "Send",
                    })
                    .disabled(
                        waiting.is_some()
                            || !controls.has_draft
                                && !self.recording()
                                && !self.attached_files.iter().any(|file| {
                                    util::audio_mime(std::path::Path::new(file)).is_some()
                                }),
                    )
                    .tooltip(
                        waiting
                            .map(str::to_owned)
                            .or_else(|| self.compaction_send_hint(open))
                            .map_or_else(|| hint.into(), SharedString::from),
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
            },
        )
        .into_any_element()
    }
}
