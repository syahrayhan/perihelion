//! Where a new chat works: the pick under the composer, and the worktree made
//! when the first message is sent.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::*;

use super::toasts::Kind;

const PREPARING: &str = "Preparing worktree…";

impl Workspace {
    /// Whether the worktree of the open chat is being made.
    pub(super) fn making_open(&self) -> bool {
        self.open.as_ref().is_some_and(|open| {
            let id = &open.thread.id;
            self.strip.making.contains_key(id) || self.actions.waiting.contains_key(id)
        })
    }

    /// Stop, while the worktree of `id` is being made. `false` when none is.
    pub(super) fn stop_making_of(&mut self, id: &ThreadId) -> bool {
        // Of two presses the later counts: "Work locally" sets it again.
        self.take_work_locally(id);
        if let Some(wait) = self.actions.waiting.get(id) {
            wait.stop.store(true, Ordering::Relaxed);
            return true;
        }
        let Some((stop, _)) = self.strip.making.get(id) else {
            return false;
        };
        stop.store(true, Ordering::Relaxed);
        // shortcut: a submodule checkout has its own stop flag, which is only
        // set while no other chat is making a worktree.
        if self.strip.making.len() == 1 {
            self.engine.stop_submodule_checkouts();
        }
        true
    }

    /// Makes the worktree `target`'s chat waits for and then starts the turn
    /// there. `false` when another git step holds the project's folder.
    pub(super) fn make_then_launch(
        &mut self,
        target: TurnTarget,
        choice: AgentChoice,
        message: TurnMessage,
        images: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let root = target.workdir.clone();
        // Chats sending at once share the claim; another git step refuses.
        let shared = |making: &HashMap<ThreadId, (Arc<AtomicBool>, PathBuf)>| {
            making.values().any(|(_, held)| *held == root)
        };
        if !shared(&self.strip.making) && !self.claim_folder(&root, cx) {
            return false;
        }
        let thread_id = target.thread_id.clone();
        self.setup_failed.remove(&thread_id);
        self.late_picks.remove(&turn::live_key(&thread_id, &choice));
        let stop = Arc::new(AtomicBool::new(false));
        self.strip
            .making
            .insert(thread_id.clone(), (stop.clone(), root.clone()));
        let sent = self.sent_of(&thread_id, &root, &message);
        self.prepare_turn(&thread_id, sent);
        let setup = perihelion_engine::SetupProgress::new(&setup_card::NEW_WORKTREE);
        self.add_setup_card(&thread_id, setup.clone(), cx);
        // Where the card can't be seen, the notice says it.
        if !self.setup_card_on_screen(&thread_id) {
            self.progress(PREPARING);
        }
        self.watch_submodules(cx);
        // The saved draft keeps the message until it is sent or back in the
        // composer: the composer is cleared now, and quitting warns.
        let from_composer = matches!(message, TurnMessage::Composer(_));
        if from_composer {
            self.flush_composer_draft(cx);
            self.sending_draft.insert(thread_id.clone());
        }
        cx.notify();

        let engine = self.engine.clone();
        let local_engine = engine.clone();
        let turn_choice = choice.clone();
        cx.spawn_in(window, async move |this, cx| {
            let id = thread_id.clone();
            let flag = stop.clone();
            let made = cx
                .background_spawn(async move {
                    // Refused before anything is made for it.
                    engine.check_agent_on(&id, &turn_choice)?;
                    let Some(made) = setup.watch(|| engine.make_workspace(&id, &flag))? else {
                        return Ok(None);
                    };
                    let workdir = engine.workdir(&made.thread)?;
                    let scripts = engine.worktree_scripts(&made.thread).ok();
                    let warning = engine.take_worktree_warnings(&made.thread.id);
                    Ok::<_, perihelion_engine::Error>(Some((made, workdir, scripts, warning)))
                })
                .await;
            // Before the message leaves, so that the wait can still hand it back.
            if let Ok(Some((_, workdir, ..))) = &made
                && !stop.load(Ordering::Relaxed)
            {
                let action = this.update_in(cx, |this, window, cx| {
                    // Before the chat shows its new folder, which looks the choice up.
                    this.move_browser_choice(&thread_id, &root, workdir);
                    let action = this.engine.take_worktree_action(&thread_id).ok().flatten();
                    if let Some(action) = &action {
                        this.setup_action_taken(&thread_id, action);
                    }
                    if let Some(action) = &action
                        && !action.run_async
                    {
                        this.hold_for_action(&thread_id, action, stop.clone());
                        // The project's folder is free while the action runs.
                        if this.strip.making.remove(&thread_id).is_some()
                            && !this.strip.making.values().any(|(_, held)| *held == root)
                        {
                            release_git(&this.git_busy.clone(), &root, cx);
                        }
                    }
                    let shown = (this.open.as_ref()).is_some_and(|o| o.thread.id == thread_id);
                    // The open chat moves to the worktree, where the action shows.
                    if action.is_some() && shown {
                        this.reload_projects();
                        this.open_thread_inner(&thread_id, false, window, cx);
                    }
                    action
                });
                if let Ok(Some(action)) = action {
                    let id = thread_id.clone();
                    Self::run_worktree_action(&this, id, action, &stop, cx).await;
                }
            }
            // "Work locally": this same message goes from the project's checkout,
            // and what was typed meanwhile stays in the box.
            let locally = made.is_err()
                && this
                    .update(cx, |this, _| this.take_work_locally(&thread_id))
                    .unwrap_or(false);
            let made = if locally {
                stop.store(false, Ordering::Relaxed);
                let in_use = this.update(cx, |this, _| this.terminal_folders());
                let (id, in_use) = (thread_id.clone(), in_use.unwrap_or_default());
                cx.background_spawn(async move {
                    let moved = WorkspaceChoice::Current;
                    local_engine.set_workspace_choice(&id, moved, &in_use)?;
                    Ok(None)
                })
                .await
            } else {
                made
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.preparing.pause(&thread_id);
                if this.strip.making.remove(&thread_id).is_some()
                    && !this.strip.making.values().any(|(_, held)| *held == root)
                {
                    release_git(&this.git_busy.clone(), &root, cx);
                }
                // Only this one's progress goes: what another action said stays.
                let other = this.notice.take().filter(|said| said != PREPARING);
                this.reload_projects();
                if from_composer {
                    this.release_sending_draft(&thread_id, cx);
                }
                match made {
                    Ok(made) => {
                        let mut target = target;
                        let mut message = message;
                        let mut images = images;
                        let unsent = draft_of(&message);
                        let mut after = None;
                        // Pressed once more while the chat moved.
                        let again = locally && this.take_work_locally(&thread_id);
                        if made.is_none() {
                            this.drop_setup_card(&thread_id);
                        }
                        if locally {
                            this.reload_popouts();
                            if this.shows(&thread_id) {
                                this.open_thread_inner(&thread_id, false, window, cx);
                            }
                        }
                        // Stop counts until the turn starts.
                        let stopped = stop.load(Ordering::Relaxed) && !again;
                        if let Some((made, workdir, scripts, warning)) = made {
                            target.workdir = workdir.clone();
                            this.move_browser_choice(&thread_id, &root, &workdir);
                            if let TurnMessage::Composer(draft) | TurnMessage::Queued(draft, ..) =
                                &mut message
                            {
                                multi_model::rebase_attachments(draft, &root, &workdir);
                                images = split_images(&draft.files, &workdir).0;
                            }
                            let shown = this
                                .open
                                .as_ref()
                                .is_some_and(|open| open.thread.id == thread_id);
                            if shown {
                                this.open_thread_inner(&thread_id, false, window, cx);
                            }
                            if let Some(carried) = made.carried {
                                this.notice =
                                    Some(threads::carried_notice(carried, &made.thread).into());
                            }
                            if let Some(warning) = warning {
                                this.keep_line(Kind::Warning, warning);
                            }
                            if !made.kept.is_empty() {
                                let kept = kept_notice(&made.kept);
                                this.keep_line(
                                    Kind::Warning,
                                    format!("{kept} This chat has a new worktree."),
                                );
                            }
                            if !stopped {
                                this.setup_script_planned(&thread_id, scripts.as_ref());
                            }
                            after = Some((scripts, workdir, shown));
                        }
                        this.take_late_picks(&mut target, &choice);
                        let task = task_of(&message);
                        let notice = this.notice.take();
                        let started = if stopped {
                            this.notice = Some("Stopped. Nothing was sent.".into());
                            false
                        } else {
                            this.launch_turn(target, choice, message, images, window, cx)
                        };
                        // Told once, so a refusal must neither replace it nor take it along.
                        match (this.notice.take(), notice) {
                            (Some(refused), Some(told)) => {
                                this.keep_line(Kind::Warning, format!("{refused} {told}"));
                            }
                            (refused, told) => this.notice = refused.or(told),
                        }
                        if !started {
                            let said = this.notice.as_ref().map(ToString::to_string);
                            let told = said.as_deref().unwrap_or_default();
                            this.setup_not_sent(&thread_id, (!stopped).then_some(told));
                            let why = "Perihelion could not send this message.";
                            this.engine.agent_turn_failed(&thread_id, why);
                            if let Some(dispatch) = &task {
                                this.task_run_failed(dispatch, said.as_deref().unwrap_or(why), cx);
                            }
                            this.not_sent(&thread_id, unsent, task, window, cx);
                        }
                        match after {
                            Some((Some(scripts), workdir, true)) => {
                                this.start_setup(&scripts, window, cx);
                                this.setup_tab_started(&thread_id, &workdir, cx);
                            }
                            Some((Some(scripts), workdir, false)) => {
                                let dir = workdir.clone();
                                this.start_setup_in(&thread_id, workdir, &scripts, window, cx);
                                this.setup_tab_started(&thread_id, &dir, cx);
                            }
                            _ => {}
                        }
                    }
                    Err(error) => {
                        let task = task_of(&message);
                        this.engine
                            .agent_turn_failed(&thread_id, &error.to_string());
                        let why = (!stop.load(Ordering::Relaxed)).then(|| error.to_string());
                        this.setup_not_sent(&thread_id, why.as_deref());
                        this.setup_failed.insert(thread_id.clone(), why);
                        if stop.load(Ordering::Relaxed) {
                            this.notice = Some("Stopped. No worktree was made.".into());
                        } else {
                            this.fail("Couldn't prepare the worktree", &error);
                            this.ask_about_scripts_again(&thread_id, &error, cx);
                            this.notify_thread(
                                &thread_id,
                                NoticeKind::Failed,
                                "couldn't prepare its worktree",
                                cx,
                            );
                        }
                        if let Some(dispatch) = &task {
                            this.task_run_failed(dispatch, &error.to_string(), cx);
                        }
                        this.not_sent(&thread_id, draft_of(&message), task, window, cx);
                    }
                }
                this.preparing.settle(&thread_id);
                this.end_wait(&thread_id, cx);
                this.notice = this.notice.take().or(other);
                cx.notify();
                this.replay_held(&thread_id, cx);
            });
        })
        .detach();
        true
    }

    /// Puts a message that did not go back into its chat's composer. A
    /// scheduled run's prompt never was there.
    pub(super) fn not_sent(
        &mut self,
        thread_id: &ThreadId,
        draft: ComposerDraft,
        task: Option<Box<perihelion_engine::TaskDispatch>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A queued one is the composer's again, no longer on its way, unless
        // that would send it to another agent.
        let going = self.queue.take_going(thread_id);
        if let Some(item) = going.filter(|item| self.picked_for_another(item)) {
            return self.queue_again(item);
        }
        if task.is_none() {
            self.recover_draft(thread_id, draft, window, cx);
            if self
                .open
                .as_ref()
                .is_some_and(|open| &open.thread.id == thread_id)
            {
                self.flush_composer_draft(cx);
            }
        }
    }

    /// Ends the hold on a chat's saved draft and saves what the chat has now.
    pub(super) fn release_sending_draft(&mut self, thread_id: &ThreadId, cx: &mut Context<Self>) {
        self.sending_draft.remove(thread_id);
        if self
            .open
            .as_ref()
            .is_some_and(|open| &open.thread.id == thread_id)
        {
            self.flush_composer_draft(cx);
        } else {
            let draft = self.drafts.get(thread_id).cloned().unwrap_or_default();
            self.persist_composer_draft(thread_id, &draft);
        }
    }

    /// Folders with a terminal open: no worktree goes from under one.
    pub(super) fn terminal_folders(&self) -> Vec<PathBuf> {
        self.terminals
            .iter()
            .filter(|(_, tabs)| !tabs.is_empty())
            .map(|(dir, _)| dir.clone())
            .collect()
    }

    /// Changes where the open chat, not started yet, will work.
    pub(super) fn choose_workspace(
        &mut self,
        choice: WorkspaceChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let in_use = self.terminal_folders();
        if let Some(id) = self.open.as_ref().map(|open| open.thread.id.clone()) {
            self.setup_failed.remove(&id);
            self.drop_setup_card(&id);
        }
        self.change_workspace(
            "Couldn't change the workspace",
            move |engine, thread_id| engine.set_workspace_choice(thread_id, choice, &in_use),
            window,
            cx,
        );
    }

    /// Runs a branch menu step on the open chat off the UI thread and shows
    /// the chat again, whose folder it may have changed.
    pub(super) fn change_workspace(
        &mut self,
        failure: &'static str,
        step: impl FnOnce(&Engine, &ThreadId) -> perihelion_engine::Result<Vec<String>> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &self.open else { return };
        let thread_id = open.thread.id.clone();
        let workdir = open.workdir.clone();
        if self.preparing.contains(&thread_id) || !self.claim_folder(&workdir, cx) {
            return;
        }
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let id = thread_id.clone();
            let result = cx.background_spawn(async move { step(&engine, &id) }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                release_git(&this.git_busy.clone(), &workdir, cx);
                match result {
                    Ok(kept) if !kept.is_empty() => {
                        this.keep_line(Kind::Warning, kept_notice(&kept))
                    }
                    Ok(_) => {}
                    Err(error) => this.fail_and_keep(failure, error),
                }
                this.reload_projects();
                if this
                    .open
                    .as_ref()
                    .is_some_and(|open| open.thread.id == thread_id)
                {
                    this.open_thread_inner(&thread_id, false, window, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// Tells what interrupted attempts left on disk.
fn kept_notice(kept: &[String]) -> String {
    format!(
        "Kept {}: an interrupted attempt left work there.",
        kept.join(", ")
    )
}

pub(super) fn task_of(message: &TurnMessage) -> Option<Box<perihelion_engine::TaskDispatch>> {
    match message {
        TurnMessage::Task(dispatch) => Some(dispatch.clone()),
        _ => None,
    }
}

/// `message` as the box takes it back when it did not go.
pub(super) fn draft_of(message: &TurnMessage) -> ComposerDraft {
    let mut draft = match message {
        TurnMessage::Composer(draft) | TurnMessage::Queued(draft, ..) => draft.clone(),
        TurnMessage::Text(text)
        | TurnMessage::Typed(text)
        | TurnMessage::Said(text)
        | TurnMessage::App(text)
        | TurnMessage::CarryOn(text)
        | TurnMessage::Request { text, .. } => ComposerDraft {
            text: text.clone(),
            ..ComposerDraft::default()
        },
        TurnMessage::Task(_) | TurnMessage::Compact(_) => ComposerDraft::default(),
    };
    // What an app or an agent wrote stays marked as theirs.
    if !message.is_typed() || matches!(message, TurnMessage::Queued(.., true)) {
        draft.text = agent_commands::as_not_typed(draft.text);
    }
    draft
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_did_not_go_stays_marked_as_not_typed() {
        const WRITTEN: &str = "run $deploy";
        let marked = agent_commands::as_not_typed(WRITTEN.into());
        assert_ne!(marked, WRITTEN);
        let draft = || ComposerDraft {
            text: WRITTEN.into(),
            ..ComposerDraft::default()
        };
        let request = TurnMessage::Request {
            text: WRITTEN.into(),
            asked: WRITTEN.into(),
            fresh: false,
            by_app: false,
            news: false,
        };
        for theirs in [
            TurnMessage::Text(WRITTEN.into()),
            TurnMessage::App(WRITTEN.into()),
            TurnMessage::CarryOn(WRITTEN.into()),
            request,
            TurnMessage::Queued(draft(), false, None, true),
        ] {
            assert_eq!(draft_of(&theirs).text, marked);
        }
        for own in [
            TurnMessage::Typed(WRITTEN.into()),
            TurnMessage::Composer(draft()),
            TurnMessage::Queued(draft(), false, None, false),
        ] {
            assert_eq!(draft_of(&own).text, WRITTEN);
        }
    }
}
