//! One prompt to several models: Shift-click picks them in a new chat's model
//! picker, and sending starts one chat on its own worktree per model.

use std::path::Path;

use super::*;

/// One picked model: the agent's provider scope and the model id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ModelPick {
    pub(super) scope: String,
    pub(super) model: String,
    pub(super) label: String,
}

/// Adds `pick` to `picks`, or removes it when already there.
fn toggled(mut picks: Vec<ModelPick>, pick: ModelPick) -> Vec<ModelPick> {
    let same = |p: &ModelPick| p.scope == pick.scope && p.model == pick.model;
    if picks.iter().any(same) {
        picks.retain(|p| !same(p));
    } else {
        picks.push(pick);
    }
    picks
}

/// Attached files named relative to the chat's folder, which the new worktree
/// does not have, are named by their full path.
pub(super) fn rebase_attachments(draft: &mut ComposerDraft, from: &Path, to: &Path) {
    for file in &mut draft.files {
        if Path::new(file.as_str()).is_absolute() || to.join(file.as_str()).exists() {
            continue;
        }
        let full = from.join(file.as_str()).to_string_lossy().into_owned();
        if let Some(origin) = draft.attachment_origins.remove(file.as_str()) {
            draft.attachment_origins.insert(full.clone(), origin);
        }
        *file = full;
    }
}

/// What a send to several models takes from the chat it goes from.
struct Source {
    chat: ThreadId,
    project: ProjectId,
    workdir: PathBuf,
    /// The agent and model the effort and other options belong to.
    current: (Option<String>, String),
    model: Option<String>,
    options: HashMap<String, String>,
    mode: RuntimeMode,
}

// `of` is the chat of a window of its own, `None` the open chat of the main
// window, as for the message boxes.
impl Workspace {
    fn picks_chat<'a>(&'a self, of: Option<&'a ThreadId>) -> Option<&'a ThreadId> {
        of.or_else(|| self.open.as_ref().map(|open| &open.thread.id))
    }

    /// Whether the chat is new, and whether its project is a Git one once read.
    fn new_chat_repository(&self, of: Option<&ThreadId>) -> Option<Option<bool>> {
        let open = self.open.as_ref();
        let Some(id) = of else {
            let open = open?;
            return (open.items.is_empty() && open.running.is_none()).then_some(open.repository);
        };
        if !self.items_shown(id).is_empty() || self.split_state(id).0 {
            return None;
        }
        let read = (open.filter(|open| open.thread.id == *id)).and_then(|open| open.repository);
        Some(read.or_else(|| self.popouts.get(id)?.repository))
    }

    /// Whether the chat can send to several models: new, and in a Git project.
    pub(super) fn offers_several_models(&self, of: Option<&ThreadId>) -> bool {
        let sent = of.is_none_or(|id| self.shows(id)) && self.holding_send();
        !sent && self.new_chat_repository(of) == Some(Some(true))
    }

    /// The models the open chat sends to, when more than one.
    pub(super) fn several_models(&self) -> Option<&[ModelPick]> {
        self.several_models_of(None)
    }

    pub(super) fn several_models_of(&self, of: Option<&ThreadId>) -> Option<&[ModelPick]> {
        let picks = self.multi_models.get(self.picks_chat(of)?)?;
        self.offers_several_models(of).then_some(picks.as_slice())
    }

    /// Whether models are picked in a chat whose project is not read yet, so
    /// that a send cannot tell where they would go.
    pub(super) fn several_models_unknown(&self, of: Option<&ThreadId>) -> bool {
        self.new_chat_repository(of) == Some(None)
            && (self.picks_chat(of)).is_some_and(|chat| self.multi_models.contains_key(chat))
    }

    /// A plain pick ends the chat's set.
    pub(super) fn clear_model_picks(&mut self, of: Option<&ThreadId>) {
        if let Some(chat) = self.picks_chat(of).cloned() {
            self.multi_models.remove(&chat);
        }
    }

    /// The agents as a chat of `project` may use them, and which it may pick.
    pub(super) fn agents_of_project(&self, project: &ProjectId) -> Vec<(AgentChoice, bool)> {
        let off = self.engine.providers_off(project).unwrap_or_default();
        (self.agents_for(project).into_iter())
            .map(|agent| {
                let on = !off.contains(&agent.provider)
                    && self.engine.policy_allows_provider(&agent.provider);
                (agent, on)
            })
            .collect()
    }

    fn picks_project(&self, of: Option<&ThreadId>) -> Option<ProjectId> {
        match of {
            None => self.open.as_ref().map(|open| open.project.id.clone()),
            Some(id) => Some(self.popouts.get(id)?.pane.thread.project_id.clone()),
        }
    }

    /// Shift-click on a model: adds it to the set, or takes it out.
    pub(super) fn toggle_model_pick(
        &mut self,
        of: Option<&ThreadId>,
        pick: ModelPick,
        cx: &mut Context<Self>,
    ) {
        // The sent chat takes no picks, see `holding_send`.
        if of.is_none_or(|id| self.shows(id)) && self.holding_send() {
            return;
        }
        let (Some(chat), Some(project)) = (self.picks_chat(of).cloned(), self.picks_project(of))
        else {
            return;
        };
        let current = self.several_models_of(of).map_or_else(
            || {
                (self.picker_current(of).into_iter())
                    .map(|(agent, model)| {
                        let label = (self.agent_models_of(of, agent).into_iter())
                            .find(|row| row.id == model)
                            .map_or_else(|| model_label(&model), |row| row.label);
                        ModelPick {
                            scope: self.agents[agent].provider_scope(),
                            model,
                            label,
                        }
                    })
                    .collect()
            },
            <[ModelPick]>::to_vec,
        );
        let mut picks = toggled(current, pick);
        // One model left that can't be picked stays a set of one: sending must
        // not fall back to another agent.
        let stays = picks.len() > 1
            || picks.first().is_some_and(|left| {
                !self.agents_of_project(&project).iter().any(|(agent, on)| {
                    *on && agent.provider_scope() == left.scope
                        && composer_pick_allowed(&self.engine, agent)
                })
            });
        if stays {
            self.multi_models.insert(chat, picks);
        } else {
            self.multi_models.remove(&chat);
            if let Some(left) = picks.pop() {
                match of {
                    None => self.pick_model(&left.scope, left.model, cx),
                    Some(id) => self.popped_pick_model(id, &left.scope, left.model, cx),
                }
            }
        }
        cx.notify();
    }

    fn source_of(&self, of: Option<&ThreadId>) -> Option<Source> {
        let Some(id) = of else {
            let open = self.open.as_ref()?;
            return Some(Source {
                chat: open.thread.id.clone(),
                project: open.project.id.clone(),
                workdir: open.workdir.clone(),
                current: (
                    self.picked_agent().map(AgentChoice::provider_scope),
                    self.active_model().unwrap_or_default(),
                ),
                model: self.selected_model.clone(),
                options: self.selected_options.clone(),
                mode: self.runtime_mode,
            });
        };
        let thread = self.popped_thread(id)?;
        let current = (self.picker_current(of)).map_or_else(Default::default, |(agent, model)| {
            (Some(self.agents[agent].provider_scope()), model)
        });
        let (model, options) = (self.popped_pick(&thread))
            .map_or_else(Default::default, |(_, pick)| (pick.model, pick.options));
        Some(Source {
            chat: id.clone(),
            workdir: self.engine.workdir(&thread).ok()?,
            project: thread.project_id,
            current,
            model,
            options,
            mode: if self.shows(id) {
                self.runtime_mode
            } else {
                self.engine.stored_runtime_mode(id)
            },
        })
    }

    /// Sends `draft` to every picked model, each in a new chat on a worktree
    /// of its own. This chat stays empty; a model that cannot start keeps its
    /// place in the set and gets the message back into the composer. `false`
    /// when nothing was taken.
    pub(super) fn send_to_models(
        &mut self,
        of: Option<&ThreadId>,
        draft: ComposerDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (Some(picks), Some(from_chat)) = (self.several_models_of(of), self.source_of(of))
        else {
            return false;
        };
        let picks = picks.to_vec();
        let Source {
            chat: source,
            project,
            workdir: from,
            current,
            model: current_model,
            options: current_options,
            mode,
        } = from_chat;
        let agents = self.agents_of_project(&project);
        let title = title_from(&draft.prompt());
        let mut failed: Vec<(ModelPick, String)> = Vec::new();
        let mut targets = Vec::new();
        for pick in picks {
            let choice = agents.iter().find(|(agent, _)| {
                agent.provider_scope() == pick.scope && composer_pick_allowed(&self.engine, agent)
            });
            match choice {
                Some((_, false)) => {
                    failed.push((pick, "its agent is turned off for this project".to_owned()));
                }
                Some((choice, _))
                    if sign_out::signs_out(choice, &TurnMessage::Composer(draft.clone())) =>
                {
                    failed.push((pick, sign_out::ONE_CHAT.trim_end_matches('.').to_owned()));
                }
                Some((choice, _)) if can_compare(choice) => targets.push((pick, choice.clone())),
                _ => failed.push((pick, "its agent isn't set up".to_owned())),
            }
        }
        // The modes of the press, not those the composer shows next. A permission
        // mode picked in a new chat itself counts: it is that chat's own.
        let interaction = self.interaction_for(&source);
        if let Some(popout) = self.popouts.get_mut(&source) {
            popout.error = None;
        }
        // The saved draft stays until the chats start, so quitting keeps the
        // message. A restart only puts it in the composer; nothing sends it.
        self.flush_composer_draft(cx);
        self.sending_draft.insert(source.clone());
        // Holds the composer: nothing sends twice while the worktrees are made.
        let sent = self.sent_of(&source, &from, &TurnMessage::Composer(draft.clone()));
        self.prepare_turn(&source, sent);
        self.watch_submodules(cx);
        if self.composer_holds(&source) {
            self.clear_composer(window, cx);
        }
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let mut made = Vec::new();
            for (pick, choice) in targets {
                let (engine, project) = (engine.clone(), project.clone());
                let from_chat = source.clone();
                let name = format!("{title} \u{b7} {}", pick.label);
                let is_current = current.0.as_ref() == Some(&pick.scope) && current.1 == pick.model;
                let (model, options) = if is_current {
                    (current_model.clone(), current_options.clone())
                } else {
                    let model = Some(pick.model.clone()).filter(|model| !model.is_empty());
                    (model, HashMap::new())
                };
                let setup = perihelion_engine::SetupProgress::new(&setup_card::NEW_WORKTREE);
                let watched = setup.clone();
                let thread = cx
                    .background_spawn(async move {
                        let thread = watched.watch(|| {
                            engine.create_worktree_thread(&project, &name, Some(&from_chat))
                        })?;
                        if let Some(path) = &thread.worktree_path {
                            watched.set_path(path);
                        }
                        if let Some(branch) = &thread.branch {
                            watched.set_branch(branch);
                        }
                        watched.worktree_made();
                        // Before the setup scripts are read: the mode decides
                        // whether they ask.
                        let ready = (engine.set_chat_runtime_mode(&thread.id, mode))
                            .and_then(|()| engine.workdir(&thread));
                        match ready {
                            Ok(workdir) => {
                                let scripts = engine.worktree_scripts(&thread).ok();
                                Ok((thread, workdir, scripts))
                            }
                            Err(error) => {
                                let _ = engine.delete_thread(&thread.id, true);
                                Err(error)
                            }
                        }
                    })
                    .await;
                // Any reload lists it from now on, but it is no empty chat to
                // write in: the message is on its way, and who opens it sees
                // what it runs with.
                if let Ok((thread, workdir, _)) = &thread {
                    let _ = this.update(cx, |this, cx| {
                        this.add_setup_card(&thread.id, setup, cx);
                        this.thread_models.insert(
                            thread.id.clone(),
                            ChatModelChoice {
                                agent_id: pick.scope.clone(),
                                model: model.clone(),
                                options: options.clone(),
                            },
                        );
                        this.last_runs.insert(
                            thread.id.clone(),
                            last_run::LastRun {
                                scope: pick.scope.clone(),
                                model: model.clone(),
                                options: Vec::new(),
                                interaction,
                            },
                        );
                        // Its chat shows the message from now on.
                        let mut message = draft.clone();
                        rebase_attachments(&mut message, &from, workdir);
                        let message = TurnMessage::Composer(message);
                        let sent = this.sent_of(&thread.id, workdir, &message);
                        this.prepare_turn(&thread.id, sent);
                    });
                }
                made.push((pick, choice, model, options, thread));
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.preparing.remove(&source);
                this.sending_draft.remove(&source);
                this.reload_projects();
                let mut started = 0;
                let mut sent = Vec::new();
                for (pick, choice, model, options, thread) in made {
                    let (thread, workdir, scripts) = match thread {
                        Ok(made) => made,
                        Err(error) => {
                            failed.push((pick, error.to_string()));
                            continue;
                        }
                    };
                    this.preparing.pause(&thread.id);
                    if (this.open.as_ref()).is_some_and(|open| open.thread.id == thread.id) {
                        this.interaction_mode = interaction;
                    }
                    // What was picked there meanwhile is for the next message.
                    if let Some(run) = this.last_runs.get_mut(&thread.id) {
                        run.interaction = interaction;
                    }
                    let mut message = draft.clone();
                    rebase_attachments(&mut message, &from, &workdir);
                    let (images, _) = split_images(&message.files, &workdir);
                    let mut target = TurnTarget {
                        thread_id: thread.id.clone(),
                        workdir: workdir.clone(),
                        model,
                        options: options.into_iter().collect(),
                    };
                    this.take_late_picks(&mut target, &choice);
                    // An action is the setup script, and takes the step itself.
                    let scripts_ran = scripts.as_ref();
                    if this.launch_turn(
                        target,
                        choice,
                        TurnMessage::Composer(message),
                        images,
                        window,
                        cx,
                    ) {
                        started += 1;
                        sent.push(thread.id.clone());
                        this.setup_script_planned(&thread.id, scripts_ran);
                        if let Some(scripts) = &scripts {
                            let dir = workdir.clone();
                            this.start_setup_in(&thread.id, workdir, scripts, window, cx);
                            this.setup_tab_started(&thread.id, &dir, cx);
                        }
                    } else {
                        let why = this.notice.take().unwrap_or_default();
                        this.setup_not_sent(&thread.id, Some(why.as_ref()));
                        failed.push((pick, why.to_string()));
                        this.preparing.settle(&thread.id);
                        this.drop_unused(thread.id, window, cx);
                    }
                }
                this.hold_draft_for_waits(&source, &sent);
                this.report_models(&source, started, failed, draft, window, cx);
                this.replay_held(&source, cx);
            });
        })
        .detach();
        cx.notify();
        true
    }

    /// Takes a new chat and its worktree away that nothing went to, unless the
    /// user is there already or wrote in it.
    pub(super) fn drop_unused(
        &mut self,
        id: ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let items = self.engine.store().list_items(&id);
        let used = self.open.as_ref().is_some_and(|open| open.thread.id == id)
            || self.drafts.contains_key(&id)
            || !items.is_ok_and(|items| items.is_empty());
        if !used {
            self.remove_thread(id, true, window, cx);
        }
    }

    fn report_models(
        &mut self,
        source: &ThreadId,
        started: usize,
        failed: Vec<(ModelPick, String)>,
        draft: ComposerDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut said = format!(
            "Started {started} {} in the background.",
            if started == 1 { "chat" } else { "chats" }
        );
        if !failed.is_empty() {
            for (pick, why) in &failed {
                said.push_str(&format!(" Couldn't start {}: {why}.", pick.label));
            }
            // They stay picked here, even one alone, so that sending again
            // goes to them and never to a model that already ran.
            let left = failed.into_iter().map(|(pick, _)| pick).collect();
            self.multi_models.insert(source.clone(), left);
            self.recover_draft(source, draft, window, cx);
        } else {
            self.multi_models.remove(source);
            // What the composer holds now replaces the sent message on disk.
            if self
                .open
                .as_ref()
                .is_some_and(|open| open.thread.id == *source)
            {
                self.flush_composer_draft(cx);
            } else {
                let parked = self.drafts.get(source).cloned().unwrap_or_default();
                self.persist_composer_draft(source, &parked);
            }
        }
        // Where the message was sent from.
        match self.popouts.get_mut(source) {
            Some(popout) => popout.error = Some(said.into()),
            None => self.notice = Some(said.into()),
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick(scope: &str, model: &str) -> ModelPick {
        ModelPick {
            scope: scope.into(),
            model: model.into(),
            label: model.into(),
        }
    }

    #[test]
    fn shift_click_adds_a_model_and_takes_it_out_again() {
        let two = toggled(vec![pick("a", "one")], pick("b", "one"));
        assert_eq!(two, vec![pick("a", "one"), pick("b", "one")]);
        assert_eq!(toggled(two, pick("a", "one")), vec![pick("b", "one")]);
    }

    #[test]
    fn a_file_the_worktree_lacks_is_attached_by_its_full_path() {
        let from = tempfile::tempdir().unwrap();
        let to = tempfile::tempdir().unwrap();
        std::fs::write(to.path().join("tracked.rs"), "x").unwrap();
        let mut draft = ComposerDraft {
            files: vec!["tracked.rs".into(), "new.png".into()],
            ..ComposerDraft::default()
        };
        rebase_attachments(&mut draft, from.path(), to.path());
        assert_eq!(draft.files[0], "tracked.rs");
        assert_eq!(
            draft.files[1],
            from.path().join("new.png").to_string_lossy()
        );
    }
}
