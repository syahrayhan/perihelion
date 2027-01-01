//! What `perihelion thread` asks that only the window can do: answer a waiting
//! question, change a chat's agent, and settle it.

use perihelion_acp::Elicitation;
use perihelion_engine::{AgentEffect, AppCommand, message_answer};
use serde_json::{Value, json};

use super::*;
use crate::theme::{CUSTOM_PREFIX, ThemePreset};

impl Workspace {
    /// The listed chat `id`; one made by another process since the last look is
    /// found too.
    fn cli_chat(&mut self, id: String) -> Result<ThreadId, String> {
        self.reload_projects();
        let id = ThreadId::from(id);
        if self.listed(&id).is_none() {
            return Err(format!("No chat has the id {id}."));
        }
        Ok(id)
    }

    /// `thread start` with `--option` or `--generate-title`.
    pub(super) fn cli_start(
        &mut self,
        command: &AppCommand,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        let AppCommand::ThreadStart {
            prompt,
            options,
            generate_title,
            ..
        } = command
        else {
            return Err("That is not a chat to start.".into());
        };
        let started = if options.is_empty() {
            self.engine.start_command(command)?
        } else {
            let catalog = self.every_agent();
            self.engine.start_with_options(command, &catalog)?
        };
        self.reload_projects();
        let id = started["id"]
            .as_str()
            .map(|id| ThreadId::from(id.to_owned()));
        let title = id
            .as_ref()
            .and_then(|id| Some(self.listed(id)?.title.clone()));
        if let (true, Some(id), Some(title)) = (*generate_title, id, title) {
            self.write_names(id, title, prompt.clone(), cx);
        }
        Ok(started)
    }

    /// `theme set`: a theme's id, or a theme file to publish and set.
    pub(super) fn cli_theme(
        &mut self,
        theme: &str,
        id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        let failed = |e: perihelion_engine::Error| e.to_string();
        // The terminal sends a file as an absolute path, an id as it was typed.
        let file = std::path::Path::new(theme);
        let chosen = if file.is_absolute() {
            self.engine.publish_theme_file(file, id).map_err(failed)?
        } else if id.is_some() {
            return Err(format!(
                "--id names a theme file's published id, but \"{theme}\" is a theme id, not a file."
            ));
        } else {
            theme.to_owned()
        };
        let themes = self.engine.custom_themes().map_err(failed)?;
        let built_in = ThemePreset::all().iter().any(|p| p.id() == chosen);
        let picked = if built_in && !file.is_absolute() {
            chosen.clone()
        } else if themes.iter().any(|theme| theme.id == chosen) {
            format!("{CUSTOM_PREFIX}{chosen}")
        } else {
            let mut known: Vec<&str> = ThemePreset::all().iter().map(|p| p.id()).collect();
            known.extend(themes.iter().map(|theme| theme.id.as_str()));
            known.sort_unstable();
            return Err(format!(
                "No theme named \"{chosen}\". Available: {}. Publish one by passing a theme file \
                 instead of an id.",
                known.join(", ")
            ));
        };
        let settings = self.engine.settings().map_err(failed)?;
        let mut next = settings.clone();
        crate::theme::pick_theme(&mut next, &themes, &picked, None);
        self.show_new_look(&settings, next, &themes, window, cx)?;
        Ok(json!({"id": chosen}))
    }

    /// `browser open` from a chat's terminal: its browser, when links open there.
    pub(super) fn cli_browser(
        &mut self,
        url: &str,
        chat: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        let chat = self.cli_chat(chat.to_owned())?;
        // The embedded browser exists on macOS only.
        let in_app = cfg!(target_os = "macos")
            && perihelion_engine::link_opens_in_app(url, false, self.settings.browser_link_target);
        if !in_app {
            return Ok(json!({"target": "system"}));
        }
        if self
            .open
            .as_ref()
            .is_some_and(|open| open.thread.id == chat)
        {
            self.open_in_app_browser(url, window, cx);
        } else {
            // Waiting there when the chat is opened.
            let slot = self
                .new_browser_slot(&chat, cx)
                .ok_or("That chat has no room for another browser tab.")?;
            let view = self.make_browser(chat.clone(), slot, window, cx);
            self.keep_app_page_of(&chat, slot, url, cx);
            view.update(cx, |view, cx| view.navigate(url.to_owned(), cx));
        }
        Ok(json!({"target": "app"}))
    }

    pub(super) fn cli_settle(
        &mut self,
        id: String,
        settled: bool,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        let id = self.cli_chat(id)?;
        let working = self.listed(&id).is_some_and(|thread| {
            matches!(
                thread.status,
                ThreadStatus::Running | ThreadStatus::NeedsApproval
            )
        });
        if settled && (working || self.thread_busy(&id)) {
            return Err("That chat is still working.".into());
        }
        self.settle_thread(&id, settled, cx);
        Ok(json!({"id": id.to_string(), "settled": settled}))
    }

    /// The message answers the question the chat waits on, as the composer
    /// does; with none on screen it is queued.
    pub(super) fn cli_send(
        &mut self,
        id: String,
        prompt: &str,
        fresh: bool,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        let id = self.cli_chat(id)?;
        let mut open = self.questions_of(&id);
        let Some((asker, request)) = open.pop() else {
            let sent = self.engine.send_named_thread(id.as_str(), prompt, fresh);
            self.reload_projects();
            return sent;
        };
        if fresh {
            return Err(
                "That chat waits on a question, so --fresh can't start a new session. Answer it \
                 first: send without --fresh, or answer in Perihelion."
                    .into(),
            );
        }
        let elsewhere = "Answer it in Perihelion.";
        if !open.is_empty() {
            return Err(format!(
                "That chat waits on {} questions. Answer them in Perihelion.",
                open.len() + 1
            ));
        }
        let elicitation = self
            .cards
            .iter()
            .find(|card| card.asker == asker && card.request == request)
            .map(|card| card.view.read(cx).elicitation().clone());
        let Some(Elicitation::Form(form)) = elicitation else {
            return Err(format!("That question asks to open a link. {elsewhere}"));
        };
        let [question] = &form.questions[..] else {
            return Err(format!(
                "That chat waits on {} questions. Answer them in Perihelion.",
                form.questions.len()
            ));
        };
        if question.secret {
            return Err(format!("That question asks for a secret. {elsewhere}"));
        }
        let answer = message_answer(question, prompt).ok_or_else(|| {
            format!("That chat waits on a question this message does not answer. {elsewhere}")
        })?;
        let answers = [(question.id.clone(), answer)].into_iter().collect();
        self.answer_question(&asker, &request, Some((answers, Default::default())), cx);
        if self
            .questions_of(&id)
            .iter()
            .any(|(_, other)| *other == request)
        {
            return Err(format!("The answer couldn't be sent. {elsewhere}"));
        }
        Ok(json!({"id": id.to_string(), "delivery": "answered"}))
    }

    pub(super) fn cli_configure(
        &mut self,
        id: String,
        provider: Option<String>,
        model: Option<String>,
        options: &[(String, String)],
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        let id = self.cli_chat(id)?;
        if let Some(provider) = provider {
            let mut selection = json!({"instanceId": provider, "model": model});
            if !options.is_empty() {
                selection["options"] = options
                    .iter()
                    .map(|(id, value)| json!({"id": id, "value": value}))
                    .collect();
            }
            let catalog = self.agent_catalog(&id, &id);
            let changed = self.engine.configure_named_chat(&id, selection, &catalog)?;
            for effect in changed.effects {
                if let AgentEffect::Configure {
                    chat,
                    agent,
                    model,
                    options,
                } = effect
                {
                    self.configure_chat_pick(chat, agent, model, options, cx);
                }
            }
        }
        let catalog = self.agent_catalog(&id, &id);
        let read = self
            .engine
            .configure_named_chat(&id, Value::Null, &catalog)?;
        let mut shown = read.reply["modelSelection"].clone();
        // A chat never set runs with what its last turn used.
        if shown["instanceId"].is_null()
            && let Ok(Some(run)) = self.engine.store().latest_run(&id)
            && let Ok(Some(session)) = self.engine.store().get_session(&run.session_id)
        {
            shown["instanceId"] = json!(session.provider);
            shown["model"] = json!(session.model);
        }
        Ok(shown)
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use gpui_kit::{AppContext, TestAppContext};

    #[gpui_kit::test]
    fn a_terminal_sets_a_theme_and_reads_the_limits(cx: &mut TestAppContext) {
        let (owner, window, _, dirs) = window_with_chats(cx, &["One"]);
        let file = dirs[0].path().join("dusk.json");
        std::fs::write(
            &file,
            r##"{"name":"Dusk","appearance":"dark","colors":{"canvas":"#101010"}}"##,
        )
        .unwrap();
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                let path = file.to_string_lossy();
                let done = this.cli_theme(&path, None, window, cx).unwrap();
                assert_eq!(done["id"], "dusk");
                assert_eq!(this.settings.theme_dark.as_deref(), Some("custom:dusk"));
                this.cli_theme("orchid", None, window, cx).unwrap();
                assert_eq!(this.settings.theme_preset, "orchid");
                let unknown = this.cli_theme("nope", None, window, cx).unwrap_err();
                assert!(unknown.contains("Available: ") && unknown.contains("dusk"));
                assert!(this.cli_theme("orchid", Some("x"), window, cx).is_err());
                let limits = this.limits_report();
                assert_eq!(limits["cached"], true);
                assert!(limits["accounts"].as_array().unwrap().is_empty());
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_terminal_reads_a_chats_agent_and_settles_it_both_ways(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, _, app| {
            owner.update(app, |this, cx| {
                let id = ids[0].to_string();
                let shown = this.cli_configure(id.clone(), None, None, &[], cx).unwrap();
                assert!(shown["instanceId"].is_null(), "{shown}");
                let missing = this.cli_configure(id.clone(), Some("nobody".into()), None, &[], cx);
                assert!(missing.unwrap_err().contains("nobody"));
                for settled in [true, false] {
                    let done = this.cli_settle(id.clone(), settled, cx).unwrap();
                    assert_eq!(done["settled"], settled);
                }
                assert!(this.cli_settle("nope".into(), false, cx).is_err());
                let sent = this.cli_send(id.clone(), "hi", true, cx).unwrap();
                assert_eq!(sent["id"], id);
                let queued = this.engine.pending_agent_requests().unwrap();
                assert!(queued[0].fresh && queued[0].user);
            });
        })
        .unwrap();
    }
}
