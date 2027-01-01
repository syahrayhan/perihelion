//! `/logout` typed in an Antigravity chat signs its account out, as in T3 Code.

use super::*;

/// Said where `/logout` came from something other than the user's own message.
const REFUSED: &str = "Not sent: only you can sign out of a provider. Type /logout in the chat, \
    or sign out in Settings.";

/// Said where `/logout` would go to several chats at once.
pub(super) const ONE_CHAT: &str =
    "/logout is for one chat: type it in a chat of that account, or sign out in Settings.";

/// Whether `text`, sent to `choice`, asks to sign out. Antigravity always runs
/// on a Perihelion account, so there is no other login to remove.
fn is_prompt(choice: &AgentChoice, text: &str) -> bool {
    choice.provider == "antigravity" && choice.account.is_some() && text.trim() == "/logout"
}

/// Whether the user wrote `message`: in a message box, in place or queued, or
/// by a workflow they ran.
fn by_user(message: &TurnMessage) -> bool {
    matches!(
        message,
        TurnMessage::Composer(_)
            | TurnMessage::Typed(_)
            | TurnMessage::Said(_)
            | TurnMessage::Queued(.., false)
    )
}

/// Whether `message` is `/logout` to an account, which no agent gets as a
/// command: the user is asked, and anything else is refused. With a file
/// attached the user's words are an ordinary message.
pub(super) fn signs_out(choice: &AgentChoice, message: &TurnMessage) -> bool {
    let text = match message {
        TurnMessage::Text(text)
        | TurnMessage::Typed(text)
        | TurnMessage::Said(text)
        | TurnMessage::App(text)
        | TurnMessage::CarryOn(text)
        | TurnMessage::Request { text, .. } => text,
        TurnMessage::Task(dispatch) => &dispatch.task.prompt,
        TurnMessage::Composer(draft) | TurnMessage::Queued(draft, ..) => {
            if by_user(message) && !draft.files.is_empty() {
                return false;
            }
            &draft.text
        }
        TurnMessage::Compact(_) => return false,
    };
    is_prompt(choice, text)
}

impl Workspace {
    /// With a file attached the same words are an ordinary message.
    pub(super) fn asks_to_sign_out(&self, text: &str) -> bool {
        self.attached_files.is_empty()
            && (self.agents.get(self.agent_ix)).is_some_and(|choice| is_prompt(choice, text))
    }

    /// [`Self::ask_sign_out`] for the chat on screen and the picked agent.
    pub(super) fn ask_sign_out_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chat = self.open.as_ref().map(|open| open.thread.id.clone());
        if let (Some(chat), Some(choice)) = (chat, self.agents.get(self.agent_ix).cloned()) {
            self.ask_sign_out(&chat, choice, window, cx);
        }
    }

    /// In place of the turn that `message`, a `/logout`, would start. True when
    /// the message is used up: it was the user's, who is now asked.
    pub(super) fn keep_sign_out(
        &mut self,
        chat: &ThreadId,
        choice: AgentChoice,
        message: &TurnMessage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let queued = matches!(message, TurnMessage::Queued(..));
        let mine = by_user(message);
        if queued {
            if mine {
                self.queue.take_going(chat);
                self.save_queue(cx);
            }
            // What waits behind it was written for after it.
            if !mine || self.queue.has(chat) {
                self.queue.pause(chat.clone());
            }
        }
        if mine {
            self.ask_sign_out(chat, choice, window, cx);
        } else {
            self.notice_about(chat, REFUSED);
        }
        cx.notify();
        mine
    }

    /// Why an agent's request of `text` is refused, when it asks to sign out.
    pub(super) fn sign_out_refusal(
        &self,
        choice: &AgentChoice,
        text: &str,
    ) -> Option<&'static str> {
        is_prompt(choice, text).then_some(REFUSED)
    }

    /// The live sessions of the account of `choice`.
    fn sessions_of<'a>(
        &'a self,
        choice: &AgentChoice,
    ) -> impl Iterator<Item = (&'a String, &'a Live)> {
        let scope = choice.provider_scope();
        self.live
            .iter()
            .filter(move |(key, _)| key.split_once(':').is_some_and(|(_, used)| used == scope))
    }

    /// What the question says signing out does, for `chat`.
    pub(super) fn sign_out_warning(&self, choice: &AgentChoice, chat: &ThreadId) -> String {
        let working: HashSet<&ThreadId> = self
            .sessions_of(choice)
            .filter(|(_, live)| live.recorder.is_some() || live.awaits())
            .filter(|(_, live)| live.thread_id != *chat)
            .map(|(_, live)| &live.thread_id)
            .collect();
        let others = match working.len() {
            0 => String::new(),
            1 => " 1 other chat of this account is working now and will be stopped.".to_owned(),
            n => format!(" {n} other chats of this account are working now and will be stopped."),
        };
        format!("Its chats stop and the saved sign-in is removed. The history is kept.{others}")
    }

    /// Asks in the window of `chat`: its own when it is popped out.
    pub(super) fn ask_sign_out(
        &mut self,
        chat: &ThreadId,
        choice: AgentChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.entity().downgrade();
        let warning = SharedString::from(self.sign_out_warning(&choice, chat));
        let ask = move |window: &mut Window, cx: &mut App| {
            crate::dialogs::alert(window, cx, move |alert, _, _| {
                let (owner, choice) = (owner.clone(), choice.clone());
                let account = choice
                    .account
                    .as_ref()
                    .map(|account| account.label.as_str());
                alert
                    .title(format!(
                        "Sign out of {} ({})?",
                        choice.label,
                        account.unwrap_or_default()
                    ))
                    .description(warning.clone())
                    .ok_text("Sign out")
                    .ok_variant(ButtonVariant::Danger)
                    .confirm()
                    .on_ok(move |_, _, cx| {
                        let choice = choice.clone();
                        let _ = owner.update(cx, |this, cx| this.sign_out_of(choice, cx));
                        true
                    })
            });
        };
        match self.popouts.get(chat).and_then(|popout| popout.window) {
            Some(popped) => cx.defer(move |cx| {
                let _ = popped.update(cx, |_, window, cx| ask(window, cx));
            }),
            None => ask(window, cx),
        }
    }

    /// Stops the account's agents, then removes its sign-in off the UI thread.
    pub(super) fn sign_out_of(&mut self, choice: AgentChoice, cx: &mut Context<Self>) {
        let Some(account) = choice.account.clone() else {
            return;
        };
        let mine: Vec<String> = self
            .sessions_of(&choice)
            .map(|(key, _)| key.clone())
            .collect();
        for key in mine {
            self.end_at_once(&key, cx);
        }
        // The command itself, where it still waits in the main message box.
        self.in_main(cx, |this, window, cx| {
            if this.composer.read(cx).value().trim() == "/logout" {
                this.composer
                    .update(cx, |composer, cx| composer.set_value("", window, cx));
            }
        });
        let engine = self.engine.clone();
        let name = format!("{} ({})", choice.label, account.label);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { engine.sign_out_antigravity(&account) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(()) => {
                        this.forget_limits(Some(&choice.provider));
                        this.notice = Some(format!("Signed out of {name}.").into());
                    }
                    Err(error) => {
                        this.notice = Some(format!("Couldn't sign out: {error}").into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
