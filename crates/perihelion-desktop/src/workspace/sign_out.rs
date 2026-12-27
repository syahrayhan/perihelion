//! `/logout` typed in an Antigravity chat signs its account out, as in T3 Code.

use super::*;

/// Whether `text`, sent to `choice`, asks to sign out. Antigravity always runs
/// on a Perihelion account, so there is no other login to remove.
fn is_prompt(choice: &AgentChoice, text: &str) -> bool {
    choice.provider == "antigravity" && choice.account.is_some() && text.trim() == "/logout"
}

/// Whether a message that did not come from the composer asks to sign out:
/// only a person at the composer may.
pub(super) fn signs_out(choice: &AgentChoice, message: &TurnMessage) -> bool {
    let text = match message {
        TurnMessage::Text(text)
        | TurnMessage::Typed(text)
        | TurnMessage::App(text)
        | TurnMessage::Request { text, .. } => text,
        TurnMessage::Queued(draft, ..) => &draft.text,
        _ => return false,
    };
    is_prompt(choice, text)
}

impl Workspace {
    /// With a file attached the same words are an ordinary message.
    pub(super) fn asks_to_sign_out(&self, text: &str) -> bool {
        self.attached_files.is_empty()
            && (self.agents.get(self.agent_ix)).is_some_and(|choice| is_prompt(choice, text))
    }

    pub(super) fn ask_sign_out(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(choice) = self.agents.get(self.agent_ix).cloned() else {
            return;
        };
        let owner = cx.entity().downgrade();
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
                .description(
                    "Its chats stop and the saved sign-in is removed. The history is kept.",
                )
                .ok_text("Sign out")
                .ok_variant(ButtonVariant::Danger)
                .confirm()
                .on_ok(move |_, window, cx| {
                    let choice = choice.clone();
                    let _ = owner.update(cx, |this, cx| this.sign_out_of(choice, window, cx));
                    true
                })
        });
    }

    /// Stops the account's agents, then removes its sign-in off the UI thread.
    pub(super) fn sign_out_of(
        &mut self,
        choice: AgentChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(account) = choice.account.clone() else {
            return;
        };
        let scope = choice.provider_scope();
        let mine: Vec<(String, u64)> = self
            .live
            .iter()
            .filter(|(key, _)| key.split_once(':').is_some_and(|(_, used)| used == scope))
            .map(|(key, live)| (key.clone(), live.generation))
            .collect();
        for (key, generation) in mine {
            if let Some(live) = self.live.get_mut(&key)
                && let Some(recorder) = live.recorder.as_mut()
            {
                // Ends the turn now, keeping what was written, and holds what
                // is queued behind it.
                recorder.force_stop();
                live.stop_requested = true;
                let chat = live.thread_id.clone();
                self.queue.pause(chat);
                self.on_agent_event(&key, generation, AgentEvent::Exited { code: None }, cx);
            }
            if let Some(live) = self.live.remove(&key) {
                live.connection.shutdown();
            }
        }
        self.composer
            .update(cx, |composer, cx| composer.set_value("", window, cx));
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
