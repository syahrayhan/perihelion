//! The agent's own slash commands and skills: what each session offers, and
//! telling a command apart from a message.

use super::*;
use perihelion_acp::AgentCommand;

/// The skills of one agent in one folder.
#[derive(Default)]
pub(super) struct SkillList {
    key: String,
    /// `None` while the folders are read.
    skills: Option<Vec<perihelion_engine::Skill>>,
}

/// Commands vary by project as well as by agent and account.
fn cache_key(project: &ProjectId, choice_scope: &str) -> String {
    format!("agent_commands:{project}:{choice_scope}")
}

/// A skill the picker offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct OfferedSkill {
    pub(super) name: String,
    pub(super) description: String,
    /// Whose it is, as the picker says it.
    pub(super) source: &'static str,
    /// Its `SKILL.md`; none for one only the provider knows.
    pub(super) file: Option<PathBuf>,
}

/// The skills on disk and those a session offers as `$name`, one per name.
/// Hidden ones are left out.
fn offered_skills(
    files: &[perihelion_engine::Skill],
    offered: &[AgentCommand],
    hidden: &[String],
) -> Vec<OfferedSkill> {
    let files = files.iter().map(|skill| OfferedSkill {
        name: skill.name.clone(),
        description: skill.description.clone(),
        source: if skill.project { "Project" } else { "Personal" },
        file: Some(skill.file.clone()),
    });
    let offered = offered.iter().filter_map(|command| {
        Some(OfferedSkill {
            name: command.name.strip_prefix('$')?.to_owned(),
            description: command.description.clone(),
            source: "Provider",
            file: None,
        })
    });
    let mut found: Vec<OfferedSkill> = Vec::new();
    for skill in files.chain(offered) {
        if !hidden.contains(&skill.name) && !found.iter().any(|known| known.name == skill.name) {
            found.push(skill);
        }
    }
    found
}

/// Claude runs a skill only as `/name` at the start of the prompt, so a
/// message starting with `$name` for a known skill is rewritten to that.
pub(super) fn claude_skill(skills: &[perihelion_engine::Skill], text: &str) -> Option<String> {
    let rest = text.strip_prefix('$')?;
    let name = rest.split_whitespace().next()?;
    skills
        .iter()
        .any(|s| s.name == name)
        .then(|| format!("/{rest}"))
}

/// The line above a prompt that a link put in the box.
pub(super) const LINK_PROMPT: &str = "Prompt from a link:";

/// The line above a prompt that the app or an agent wrote, once it is back in the box.
const APP_PROMPT: &str = "Prompt from the app or an agent:";

/// `text`, which the user did not write, as the box holds it: sent from there it would count as
/// typed, and run.
pub(super) fn as_not_typed(text: String) -> String {
    let runs = super::util::starts_like_command(&text) || text.contains('$');
    if !runs || text.starts_with(APP_PROMPT) || text.starts_with(LINK_PROMPT) {
        return text;
    }
    format!("{APP_PROMPT}\n{text}")
}

/// What of `message` the user typed into the box: not its chips, comments or files,
/// and nothing of a message the app or an agent wrote.
pub(super) fn typed_words(message: &TurnMessage) -> Option<&str> {
    match message {
        TurnMessage::Said(text) => Some(text),
        TurnMessage::Composer(draft) | TurnMessage::Queued(draft, _, _, false) => {
            (!draft.template).then_some(&draft.text)
        }
        _ => None,
    }
}

/// Claude runs a skill only from the start of the prompt's last text block, so for a
/// `$name` further on, this is the block that goes last: `/name` and what follows it.
/// The last skill named wins, as in T3 Code. A name in code, in a quote or in a prompt
/// a link, the app or an agent wrote calls nothing.
pub(super) fn claude_skill_call(skills: &[perihelion_engine::Skill], text: &str) -> Option<String> {
    skill_call_of(skills.iter().map(|skill| skill.name.as_str()), text)
}

/// [`claude_skill_call`] by the names of the skills alone.
pub(super) fn skill_call_of<'a>(
    names: impl Iterator<Item = &'a str> + Clone,
    text: &str,
) -> Option<String> {
    const AFTER: &str = "*~.,;:!?…)]}\"'’”»";
    let text = [LINK_PROMPT, APP_PROMPT].iter().fold(text, |text, mark| {
        text.split_once(mark).map_or(text, |(typed, _)| typed)
    });
    let skip = perihelion_engine::code_and_quotes(text)?;
    text.match_indices('$').rev().find_map(|(at, _)| {
        let before = text[..at].trim_end_matches(['*', '~']);
        if !(before.is_empty() || before.ends_with(char::is_whitespace))
            || skip.iter().any(|span| span.contains(&at))
        {
            return None;
        }
        let rest = &text[at + 1..];
        let ends = |after: &str| {
            let after = after.trim_start_matches(|c| AFTER.contains(c));
            after.is_empty() || after.starts_with(char::is_whitespace)
        };
        let name = (names.clone())
            .filter(|name| rest.strip_prefix(name).is_some_and(ends))
            .max_by_key(|name| name.len())?;
        let after = &rest[name.len()..];
        // Claude ends a command's name at a space only.
        let space = if after.starts_with(char::is_whitespace) {
            ""
        } else {
            " "
        };
        Some(format!("/{name}{space}{after}").trim_end().to_owned())
    })
}

/// [`claude_skill_call`] with the skills of `choice` in `dir` that are switched on.
/// Reads files, so call it off the UI thread.
pub(super) fn skill_call(
    engine: &Engine,
    choice: &AgentChoice,
    project: Option<&ProjectId>,
    dir: &std::path::Path,
    typed: &str,
) -> Option<String> {
    if choice.provider != "claude-code" || !typed.contains('$') {
        return None;
    }
    let off = engine.disabled_skills(project);
    let mut skills = engine.skills(choice, dir);
    skills.retain(|skill| !off.contains(&skill.name));
    claude_skill_call(&skills, typed)
}

/// Whether plan mode holds a message back until the session says it is planning:
/// for a skill it calls, or for a `command` that still starts the prompt.
pub(super) fn held_in_plan(
    planning: bool,
    command: Option<&str>,
    call: Option<&str>,
    prompt: &str,
) -> bool {
    // A command that carries history goes as an ordinary message.
    planning
        && (call.is_some_and(blocked_in_plan_mode)
            || (command.is_some_and(blocked_in_plan_mode) && prompt.starts_with(['/', '$'])))
}

/// Whether `text` starts with one of `commands` as a slash command.
pub(super) fn is_command(commands: &[AgentCommand], text: &str) -> bool {
    text.strip_prefix('/')
        .and_then(|rest| rest.split_whitespace().next())
        .is_some_and(|name| commands.iter().any(|c| c.name == name))
}

/// The text to send for a message the user typed that may start with a skill
/// or command, and whether the agent must get it as typed. `skills` are the
/// ones on disk, `offered` what a session reported.
pub(super) fn as_agent_command(
    provider: &str,
    skills: &[perihelion_engine::Skill],
    offered: &[AgentCommand],
    text: String,
) -> (String, bool) {
    if provider == "claude-code" {
        if let Some(command) = claude_skill(skills, &text) {
            return (command, true);
        }
        let skill = text
            .strip_prefix('/')
            .and_then(|rest| rest.split_whitespace().next())
            .is_some_and(|name| skills.iter().any(|s| s.name == name));
        if skill {
            return (text, true);
        }
    }
    // Copilot and Pi run a skill by their own slash form. fx takes `$name`.
    let form = match provider {
        "registry-github-copilot-cli" => Some("/"),
        "pi" => Some("/skill:"),
        _ => None,
    };
    if let Some(form) = form
        && let Some(command) = claude_skill(skills, &text)
    {
        return (command.replacen('/', form, 1), true);
    }
    let command = is_command(offered, &text);
    (text, command)
}

/// Commands that change nothing, so plan mode lets them through.
const PLAN_SAFE_COMMANDS: [&str; 5] = ["compact", "context", "cost", "help", "status"];

/// Whether plan mode must hold `command` back from an agent that cannot
/// enforce planning itself.
pub(super) fn blocked_in_plan_mode(command: &str) -> bool {
    let name = command.split_whitespace().next().unwrap_or_default();
    !PLAN_SAFE_COMMANDS.contains(&name.trim_start_matches(['/', '$']))
}

impl Workspace {
    fn project_of(&self, thread: &ThreadId) -> Option<ProjectId> {
        let thread = self.engine.store().get_thread(thread).ok().flatten()?;
        Some(thread.project_id)
    }

    /// The commands last offered to `choice` in `thread`'s project.
    pub(super) fn agent_commands(
        &self,
        thread: &ThreadId,
        choice: &AgentChoice,
    ) -> Vec<AgentCommand> {
        let Some(project) = self.project_of(thread) else {
            return Vec::new();
        };
        let key = cache_key(&project, &choice.provider_scope());
        if let Some(commands) = self.known_commands.get(&key) {
            return commands.clone();
        }
        self.engine
            .store()
            .get_setting(&key)
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    /// Keeps the list a session reported, also for the next start of Perihelion.
    /// `live_key` is the session's "{thread}:{provider scope}".
    pub(super) fn remember_commands(
        &mut self,
        thread: &ThreadId,
        live_key: &str,
        commands: &[AgentCommand],
    ) {
        let Some(project) = self.project_of(thread) else {
            return;
        };
        let Some(scope) = live_key.strip_prefix(&format!("{thread}:")) else {
            return;
        };
        let key = cache_key(&project, scope);
        if let Ok(json) = serde_json::to_string(commands)
            && let Err(error) = self.engine.store().set_setting(&key, &json)
        {
            log::warn!("saving the agent's commands: {error}");
        }
        self.known_commands.insert(key, commands.to_vec());
    }

    /// Reads the picked agent's skills in the background, once per agent and
    /// folder while a list that shows them is open.
    pub(super) fn load_skills(&mut self, of: Option<&ThreadId>, cx: &mut Context<Self>) {
        let (Some((chat, _, workdir)), Some(choice)) = (self.box_chat(of), self.agent_of(of))
        else {
            return;
        };
        let key = self.skills_key(of);
        if self.skills_of(of).key == key {
            return;
        }
        *self.skills_mut(of) = SkillList {
            key: key.clone(),
            skills: None,
        };
        let (engine, of) = (self.engine.clone(), of.cloned());
        let (session, thread) = (turn::live_key(&chat, &choice), chat.clone());
        cx.spawn(async move |this, cx| {
            let (skills, names) = cx
                .background_spawn(async move {
                    let skills = engine.skills(&choice, &workdir);
                    let names = queued_skill::names_switched_on(&engine, &thread, &skills);
                    (skills, names)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                // One added since its turn began is no plain word of that turn either.
                if this.running_key(&chat).as_ref() == Some(&session) {
                    this.queue.skills.names.insert(chat, names);
                }
                let list = this.skills_mut(of.as_ref());
                if list.key == key {
                    list.skills = Some(skills);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Names the picked agent and the open folder.
    fn skills_key(&self, of: Option<&ThreadId>) -> String {
        match (self.box_chat(of), self.agent_of(of)) {
            (Some((.., workdir)), Some(choice)) => {
                format!("{}:{}", choice.provider_scope(), workdir.display())
            }
            _ => String::new(),
        }
    }

    /// Whether the skills read, or being read, are the picked agent's in the
    /// open folder.
    pub(super) fn skills_are_current(&self, of: Option<&ThreadId>) -> bool {
        self.skills_of(of).key == self.skills_key(of)
    }

    /// The next list reads the folders again.
    pub(super) fn forget_skills(&mut self, of: Option<&ThreadId>) {
        self.skills_mut(of).key.clear();
    }

    pub(super) fn skills_loading(&self, of: Option<&ThreadId>) -> bool {
        self.skills_of(of).skills.is_none() || !self.skills_are_current(of)
    }

    /// The slash commands and skills of the picked agent. A skill the agent
    /// also lists as a command is a skill only.
    pub(super) fn offered_by_agent(
        &self,
        of: Option<&ThreadId>,
    ) -> (Vec<AgentCommand>, Vec<OfferedSkill>) {
        let (Some((thread, project, _)), Some(choice)) = (self.box_chat(of), self.agent_of(of))
        else {
            return Default::default();
        };
        let mut commands = self.agent_commands(&thread, &choice);
        let files = match &self.skills_of(of).skills {
            Some(files) if self.skills_are_current(of) => files.as_slice(),
            _ => &[],
        };
        // What is switched off for agents is not offered either.
        let mut hidden = self.settings.hidden_skills.clone();
        hidden.extend(self.engine.disabled_skills(Some(&project)));
        let hidden = &hidden;
        let skills = offered_skills(files, &commands, hidden);
        commands.retain(|command| {
            !command.name.starts_with('$')
                && !hidden.contains(&command.name)
                && !skills.iter().any(|skill| skill.name == command.name)
        });
        (commands, skills)
    }

    pub(super) fn hide_skill(&mut self, name: &str, cx: &mut Context<Self>) {
        match self.engine.set_skill_hidden(name, true) {
            Ok(saved) => self.settings.hidden_skills = saved.hidden_skills,
            Err(error) => self.fail("Couldn't hide the skill", error),
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commands(names: &[&str]) -> Vec<AgentCommand> {
        names
            .iter()
            .map(|name| AgentCommand {
                name: (*name).into(),
                description: String::new(),
            })
            .collect()
    }

    #[test]
    fn a_command_is_the_whole_first_word() {
        let offered = commands(&["compact", "review", "$deploy"]);
        assert!(is_command(&offered, "/compact keep the plan"));
        assert!(!is_command(&offered, "/compactx"));
        assert!(!is_command(&offered, "about /compact"));
    }

    #[test]
    fn skills_come_from_disk_and_the_session_and_reach_claude_as_commands() {
        let files = [perihelion_engine::Skill {
            name: "deploy".into(),
            description: String::new(),
            project: true,
            file: PathBuf::new(),
        }];
        let offered = commands(&["compact", "$deploy", "$review-it"]);
        let names = |hidden: &[String]| -> Vec<(String, &'static str)> {
            offered_skills(&files, &offered, hidden)
                .into_iter()
                .map(|skill| (skill.name, skill.source))
                .collect()
        };
        assert_eq!(
            names(&[]),
            [
                ("deploy".into(), "Project"),
                ("review-it".into(), "Provider")
            ]
        );
        assert_eq!(
            names(&["deploy".into()]),
            [("review-it".into(), "Provider")]
        );
        assert_eq!(
            claude_skill(&files, "$deploy to staging").as_deref(),
            Some("/deploy to staging")
        );
        assert_eq!(claude_skill(&files, "$5 is the price"), None);
    }

    #[test]
    fn a_skill_named_in_the_middle_is_repeated_at_the_end_for_claude() {
        let skills = ["deploy", "review"].map(|name| perihelion_engine::Skill {
            name: name.into(),
            description: String::new(),
            project: false,
            file: Default::default(),
        });
        let call = |text| claude_skill_call(&skills, text);
        assert_eq!(
            call("Fix it, then $deploy to\nstaging").as_deref(),
            Some("/deploy to\nstaging")
        );
        assert_eq!(
            call("$review and **$deploy**!").as_deref(),
            Some("/deploy **!")
        );
        assert_eq!(call("please $review, ok").as_deref(), Some("/review , ok"));
        assert_eq!(call("it costs $5 and a$deploy"), None);
        assert_eq!(call("run $deploy:prod or $deployment"), None);
    }

    fn named(names: &[&str]) -> Vec<perihelion_engine::Skill> {
        let skill = |name: &&str| perihelion_engine::Skill {
            name: (*name).to_owned(),
            description: String::new(),
            project: false,
            file: Default::default(),
        };
        names.iter().map(skill).collect()
    }

    #[test]
    fn only_what_the_user_typed_calls_a_skill() {
        let skills = named(&["deploy", "review"]);
        let called = |message: &TurnMessage| {
            typed_words(message).and_then(|typed| claude_skill_call(&skills, typed))
        };
        let typed = |text: &str, references| {
            TurnMessage::Composer(ComposerDraft {
                text: text.into(),
                references,
                ..ComposerDraft::default()
            })
        };
        for text in [
            "Why does this fail?\n```sh\necho $deploy\n```",
            "Why does this fail?\n\n    echo $deploy",
            "Run `echo $deploy` first",
            "> $deploy to prod\n\nWhat does this mean?",
            "Prompt from a link:\nplease $deploy to production",
        ] {
            assert_eq!(called(&typed(text, Vec::new())), None, "{text}");
        }
        let excerpt = crate::workspace::terminal_context::TerminalExcerpt {
            name: "zsh".into(),
            line_start: 1,
            line_end: 1,
            text: "$deploy now".into(),
        };
        let lines = typed(
            "What is this?",
            vec![references::ChatReference::terminal(excerpt)],
        );
        assert_eq!(called(&lines), None);
        let quote = crate::workspace::cite::Citation {
            id: "1".into(),
            message: ItemId::generate(),
            text: "then run $deploy to ship".into(),
            comment: String::new(),
        };
        let words = format!(
            "please $review this {}",
            crate::workspace::cite::marker(&quote)
        );
        let cited = typed(
            &words,
            vec![references::ChatReference::cite(ThreadId::generate(), quote)],
        );
        assert!(cited.into_parts().0.contains("$deploy"));
        let quote = typed(&words, Vec::new());
        assert!(called(&quote).unwrap().starts_with("/review this"));
        // What a link added after the user's own words stays out of the call.
        let both = typed("please $review\n\nPrompt from a link:\n$deploy", Vec::new());
        assert_eq!(called(&both).as_deref(), Some("/review"));
        // Nor does a workflow's template, also after a restart.
        let id = ThreadId::generate();
        let template = ComposerDraft {
            text: "then $deploy".into(),
            template: true,
            ..ComposerDraft::default()
        };
        let back = super::super::drafts::saved_form(&id, &template);
        let back = super::super::drafts::revive_draft(&id, back, &[]);
        assert_eq!(typed_words(&TurnMessage::Composer(back)), None);
        let written = typed(&as_not_typed("then $deploy".into()), Vec::new());
        assert_eq!(called(&written), None);
        let queued = |by_app| {
            let draft = ComposerDraft {
                text: "then $deploy".into(),
                ..ComposerDraft::default()
            };
            TurnMessage::Queued(draft, false, None, by_app)
        };
        assert_eq!(called(&queued(false)).as_deref(), Some("/deploy"));
        assert_eq!(called(&queued(true)), None);
        assert_eq!(called(&TurnMessage::Text("then $deploy".into())), None);
    }

    #[test]
    fn a_skill_that_is_off_does_not_take_the_place_of_one_that_is_on() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["zz-on", "zz-off"] {
            let folder = dir.path().join(".claude/skills").join(name);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("SKILL.md"), format!("---\nname: {name}\n---\n")).unwrap();
        }
        let engine = Engine::in_memory(&dir.path().join("data")).unwrap();
        let mut settings = engine.settings().unwrap();
        settings.disabled_skills = vec!["zz-off".into()];
        engine.save_settings(&settings).unwrap();
        let claude = (engine.workspace_agents().into_iter())
            .find(|agent| agent.provider == "claude-code")
            .unwrap();
        let call = skill_call(
            &engine,
            &claude,
            None,
            dir.path(),
            "run $zz-on then $zz-off",
        );
        assert_eq!(call.as_deref(), Some("/zz-on then $zz-off"));
    }

    #[test]
    fn plan_mode_holds_a_skill_called_later_in_the_message() {
        let prompt = "please $deploy";
        assert!(held_in_plan(true, None, Some("/deploy"), prompt));
        assert!(!held_in_plan(false, None, Some("/deploy"), prompt));
        assert!(!held_in_plan(true, None, Some("/status"), prompt));
        assert!(!held_in_plan(true, None, None, prompt));
        assert!(held_in_plan(true, Some("/deploy"), None, "/deploy"));
        // A command behind the history goes as words.
        assert!(!held_in_plan(
            true,
            Some("/deploy"),
            None,
            "History\n/deploy"
        ));
    }

    #[test]
    fn a_skill_on_disk_is_a_command_before_any_session_reported_one() {
        let skills = [perihelion_engine::Skill {
            name: "deploy".into(),
            description: String::new(),
            project: false,
            file: PathBuf::new(),
        }];
        let sent =
            |provider: &str, text: &str| as_agent_command(provider, &skills, &[], text.to_owned());
        for typed in ["/deploy now", "$deploy now"] {
            assert_eq!(sent("claude-code", typed), ("/deploy now".to_owned(), true));
        }
        assert!(!sent("claude-code", "/unknown").1);
        assert!(!sent("codex", "/deploy").1);
        assert_eq!(sent("pi", "$deploy now").0, "/skill:deploy now");
        assert_eq!(
            sent("registry-github-copilot-cli", "$deploy $now").0,
            "/deploy $now"
        );
        assert_eq!(sent("fx", "$deploy now"), ("$deploy now".to_owned(), false));
        assert!(blocked_in_plan_mode("/deploy now"));
        assert!(blocked_in_plan_mode("$deploy"));
        assert!(!blocked_in_plan_mode("/compact keep the plan"));
    }
}
