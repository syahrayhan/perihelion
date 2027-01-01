//! What a chat in its own window sends and answers. Its message is the chat's
//! one draft in `Workspace::drafts`, and every turn starts from the main
//! window, by the chat's id, so it does not matter which chat that one shows.
// What its box shares with the main one is in `popout_box`.

use super::*;
use perihelion_engine::{PastedKey, Steer, pasted_keys};
use turn::live_key;

const KEYS_PASTE: &str = "That looks like an API key. Paste it in the main window, \
                          which keeps it out of the message.";
const KEYS_WAIT: &str = "Keys wait in the main window. Bring the chat back to secure them.";
const NO_AGENT: &str = "The agent or account of this chat is not available. Bring the chat \
                        back and pick one.";

impl Workspace {
    /// Whether `id` is in a window of its own, which then has its message.
    pub(super) fn popped(&self, id: &ThreadId) -> bool {
        self.popouts.contains_key(id)
    }

    /// The chat the main window has open, when it is in its own window: what
    /// would open beside it opens there.
    pub(super) fn popped_open_chat(&self) -> Option<ThreadId> {
        let id = &self.open.as_ref()?.thread.id;
        self.popped(id).then(|| id.clone())
    }

    pub(super) fn shows(&self, id: &ThreadId) -> bool {
        self.open.as_ref().is_some_and(|open| open.thread.id == *id)
    }

    /// Whether the main window's message box holds the draft of `id`.
    pub(super) fn composer_holds(&self, id: &ThreadId) -> bool {
        self.shows(id) && !self.popped(id)
    }

    /// Runs `act` in the main window, which turns need, after this update.
    pub(super) fn in_main(
        &self,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let (main, owner) = (self.window_handle, cx.weak_entity());
        cx.defer(move |cx| {
            let _ = main.update(cx, |_, window, cx| {
                let _ = owner.update(cx, |this, cx| act(this, window, cx));
            });
        });
    }

    /// Moves what the hidden message box of the main window holds to the draft
    /// of its popped-out chat: a comment from the diff, text from the terminal.
    pub(super) fn stow_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            return;
        };
        if !self.popped(&id) {
            return;
        }
        let mut held = self.current_draft(cx);
        // A comment still being typed stays in its box.
        held.boxes.clear();
        let empty = held.is_empty();
        // Also when empty: what an earlier run kept is in the composer already,
        // so it must not be read from the store again.
        self.drafts.entry(id).or_default().merge(held);
        if !empty {
            self.clear_composer(window, cx);
            cx.notify();
        }
    }

    /// The words typed in the window of `id`.
    pub(super) fn popout_typed(&mut self, id: &ThreadId, text: String, cx: &mut Context<Self>) {
        let Some(popout) = self.popouts.get_mut(id) else {
            return;
        };
        popout.error = None;
        let draft = self.drafts.entry(id.clone()).or_default();
        // Typed into, it is the user's own text and no template any more.
        draft.template &= draft.text == text;
        draft.text = text.clone();
        self.sync_popped_marks(id, &text);
        self.word_changed(Some(id), cx);
        self.schedule_composer_draft_save(cx);
        cx.notify();
    }

    pub(super) fn keep_popped_draft(&mut self, id: &ThreadId, cx: &mut Context<Self>) {
        if let Some(draft) = self.drafts.get(id) {
            self.persist_composer_draft(id, draft);
        }
        cx.notify();
    }

    pub(super) fn refuse_popped(
        &mut self,
        id: &ThreadId,
        why: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        if let Some(popout) = self.popouts.get_mut(id) {
            popout.error = Some(why.into());
        }
        cx.notify();
    }

    /// The agent, model and options a message from the window of `id` goes
    /// with: the chat's own pick, else its session's, else what a new chat
    /// starts with. A chat's agent is never swapped for another: one that is
    /// not installed is refused as the turn starts, `None` is one not listed.
    pub(super) fn popped_pick(&self, thread: &Thread) -> Option<(AgentChoice, ChatModelChoice)> {
        let agents = self.agents_for(&thread.project_id);
        let of = |scope: &str| agents.iter().find(|agent| agent.provider_scope() == scope);
        let picked = |scope: &str, model: Option<String>| {
            let agent = of(scope)?;
            let pick = ChatModelChoice {
                agent_id: agent.provider_scope(),
                model,
                options: Default::default(),
            };
            Some((agent.clone(), pick))
        };
        if let Some(pick) = self.saved_chat_pick(&thread.id) {
            return Some((of(&pick.agent_id)?.clone(), pick));
        }
        if let Some((scope, model)) = ci::session_hint(&self.engine, &thread.id) {
            return picked(&scope, (!model.is_empty()).then_some(model));
        }
        match self.engine.new_chat_project_default(&thread.id) {
            Ok(Some(default)) => {
                return (self.project_default_is_available(&default))
                    .then(|| picked(&default.scope(), default.model))?;
            }
            Ok(None) => {}
            Err(_) => return None,
        }
        let off = self.engine.providers_off(&thread.project_id).ok()?;
        let agent = agents.get(default_agent_ix(&self.settings, &agents, &off))?;
        let scope = agent.provider_scope();
        let model = self
            .settings
            .default_model_id
            .clone()
            .filter(|_| self.settings.default_provider_id.as_ref() == Some(&scope));
        picked(&scope, model)
    }

    pub(super) fn popped_model(&mut self, id: &ThreadId, model: String, cx: &mut Context<Self>) {
        if self.shows(id) {
            self.select_model(model, cx);
            return self.remember_pick();
        }
        // A message on its way keeps what it was sent with.
        if self.picks_locked(Some(id)) {
            return;
        }
        let Some(thread) = self.popped_thread(id) else {
            return;
        };
        let Some((choice, mut pick)) = self.popped_pick(&thread) else {
            return;
        };
        if pick.model.as_ref() != Some(&model) {
            self.engine.set_continuing(id, false);
            self.resumes.remove(id);
        }
        pick.model = Some(model.clone());
        let scope = pick.agent_id.clone();
        self.keep_chat_pick(id.clone(), pick);
        self.remember_pick_of(
            Some((thread.project_id, id.clone())),
            scope,
            Some(model.clone()),
        );
        let key = live_key(id, &choice);
        if let Err(error) = self.pick_in_session(id, key, turn::Pick::Model(model)) {
            let why = format!("The agent couldn't switch model now: {error}");
            self.refuse_popped(id, why, cx);
        }
        cx.notify();
    }

    pub(super) fn popped_option(
        &mut self,
        id: &ThreadId,
        option: String,
        value: String,
        cx: &mut Context<Self>,
    ) {
        if self.shows(id) {
            return self.select_option(option, value, cx);
        }
        if self.picks_locked(Some(id)) {
            return;
        }
        let Some((choice, mut pick)) = self.popped_thread(id).and_then(|t| self.popped_pick(&t))
        else {
            return;
        };
        pick.options.insert(option.clone(), value.clone());
        self.keep_chat_pick(id.clone(), pick);
        let (key, pick) = (live_key(id, &choice), turn::Pick::Option(option, value));
        if let Err(error) = self.pick_in_session(id, key, pick) {
            let why = format!("The agent couldn't change that option now: {error}");
            self.refuse_popped(id, why, cx);
        }
        cx.notify();
    }

    pub(super) fn popped_permissions(
        &mut self,
        id: &ThreadId,
        mode: RuntimeMode,
        cx: &mut Context<Self>,
    ) {
        self.told_popout(id, cx, |this, cx| {
            if this.shows(id) {
                return this.set_runtime_mode(mode, cx);
            }
            match this.engine.set_chat_runtime_mode(id, mode) {
                Ok(()) => this.push_mode_to_live(id, cx),
                Err(error) => {
                    let why = format!("Couldn't save the chat's permissions: {error}");
                    this.notice = Some(why.into());
                }
            }
        });
    }

    pub(super) fn popped_plan_mode(
        &mut self,
        id: &ThreadId,
        mode: InteractionMode,
        cx: &mut Context<Self>,
    ) {
        self.told_popout(id, cx, |this, cx| {
            if this.shows(id) {
                return this.set_interaction_mode(mode, cx);
            }
            if let Some(popout) = this.popouts.get_mut(id) {
                popout.interaction = mode;
            }
            this.switch_interaction(id, mode, cx);
        });
    }

    /// Runs `act` and says in the window of `id` what it had to say.
    pub(super) fn told_popout(
        &mut self,
        id: &ThreadId,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut Self, &mut Context<Self>),
    ) {
        let before = self.notice.take();
        act(self, cx);
        let said = self.notice.take();
        if let Some(popout) = self.popouts.get_mut(id) {
            popout.error = said.clone();
        }
        self.notice = said.or(before);
        cx.notify();
    }

    /// What the chat `id` holds as a window shows it: the main window's copy is
    /// the fresher one while the chat is open there too.
    pub(super) fn items_shown(&self, id: &ThreadId) -> &[Item] {
        match &self.open {
            Some(open) if open.thread.id == *id => &open.items,
            _ => (self.popouts.get(id).map(|popout| &popout.pane))
                .or_else(|| self.tab_panes.get(id))
                .map_or(&[], |pane| pane.items.as_slice()),
        }
    }

    pub(super) fn popped_thread(&self, id: &ThreadId) -> Option<Thread> {
        self.engine.store().get_thread(id).ok().flatten()
    }

    /// Sends, queues or steers the draft of the window's chat. `other` is the
    /// send chord that does the other of "Follow-up behavior". Call it in the
    /// main window.
    pub(super) fn send_popped(
        &mut self,
        id: &ThreadId,
        other: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.popped(id) {
            return;
        }
        // What the main window added for this chat goes along.
        if self.shows(id) {
            self.stow_composer(window, cx);
        }
        let Some(thread) = self.popped_thread(id) else {
            return;
        };
        if self.engine.subagent(id).ok().flatten().is_some() {
            return self.refuse_popped(id, "This subagent is read-only.", cx);
        }
        let mut draft = self.parked_draft(id).clone();
        // A comment still being typed stays in its box.
        let boxes = std::mem::take(&mut draft.boxes);
        if !draft.says_something() {
            return;
        }
        let Ok(workdir) = self.engine.workdir(&thread) else {
            return self.refuse_popped(id, "Couldn't find the chat's folder.", cx);
        };
        let refusal = if self.shows(id) && self.holding_send() && self.multi_models.contains_key(id)
        {
            // Sent now it would go to one model, not to those picked.
            Some("This chat is busy. Try again in a moment.".to_owned())
        } else if self.paste.attaching.contains_key(id) {
            Some("Still adding the attachment. Send again in a moment.".to_owned())
        } else if self.dictates_in(id) {
            Some("Stop the dictation first, then send.".to_owned())
        } else if self.has_pending_keys(id) {
            Some(KEYS_WAIT.to_owned())
        } else if self.several_models_unknown(Some(id)) {
            Some("Still reading the project. Send again in a moment.".to_owned())
        } else if !reply::reply_stands(&draft, id, self.items_shown(id)) {
            Some(reply::REPLY_GONE.to_owned())
        } else {
            composer_paste::too_long(&draft)
                .or_else(|| composer_limits::over_limit(&draft.files, &workdir).map(str::to_owned))
        };
        if let Some(why) = refusal {
            return self.refuse_popped(id, why, cx);
        }
        let mut typed = draft.text.trim().to_owned();
        if let Some((command, args)) = slash_parse(&typed)
            && perihelion_engine::match_workflow(&self.settings.workflows, &typed).is_none()
        {
            match self.popped_slash(id, command, &args, window, cx) {
                popout_commands::Slash::Send(prompt) => {
                    typed = prompt.clone();
                    draft.text = prompt;
                }
                popout_commands::Slash::Done => {
                    if let Some(draft) = self.drafts.get_mut(id) {
                        draft.text.clear();
                    }
                    return self.keep_popped_draft(id, cx);
                }
                popout_commands::Slash::Refused(why) => return self.refuse_popped(id, why, cx),
            }
        }
        let workflow = perihelion_engine::match_workflow(&self.settings.workflows, &typed)
            .map(|(workflow, args)| (workflow.expand(&args), workflow.name.clone()));
        let mut ran = None;
        let (mut reply, mut comments) = (None, Vec::new());
        if let Some((prompt, name)) = workflow {
            // A workflow is its own prompt: what waits to go with the user's
            // next message stays.
            (reply, comments) = (draft.reply.take(), std::mem::take(&mut draft.comments));
            draft.text = prompt;
            draft.template = true;
            ran = Some(name);
        }
        let sent = if self.thread_busy(id) {
            if self.preparing.contains(id) {
                return self.refuse_popped(id, "This chat is busy. Try again in a moment.", cx);
            }
            self.queue_popped(id, draft, other, ran.is_none(), window, cx);
            true
        } else if self.several_models_of(Some(id)).is_some() {
            self.send_to_models(Some(id), draft, window, cx)
        } else if self.compact_before_send_of(id, &draft, window, cx) {
            true
        } else {
            let Some((target, choice)) = self.popped_turn(id) else {
                return self.refuse_popped(id, NO_AGENT, cx);
            };
            let images = split_images(&draft.files, &workdir).0;
            let message = TurnMessage::Composer(draft);
            self.launch_hidden_turn(target, choice, message, images, window, cx)
        };
        if !sent {
            return;
        }
        if let Some(name) = ran
            && let Err(error) = self.engine.record_workflow_run(&name, id)
        {
            log::warn!("listing a workflow run: {error}");
        }
        self.drafts.insert(
            id.clone(),
            ComposerDraft {
                boxes,
                reply,
                comments,
                ..ComposerDraft::default()
            },
        );
        self.keep_popped_draft(id, cx);
    }

    /// What a message from the window of `id` goes with.
    pub(super) fn popped_turn(&self, id: &ThreadId) -> Option<(TurnTarget, AgentChoice)> {
        let thread = self.popped_thread(id)?;
        let workdir = self.engine.workdir(&thread).ok()?;
        let (choice, pick) = self.popped_pick(&thread)?;
        let target = TurnTarget {
            thread_id: id.clone(),
            workdir,
            model: pick.model,
            options: pick.options.into_iter().collect(),
        };
        Some((target, choice))
    }

    /// Queues behind the running turn, or stops it for this message.
    pub(super) fn queue_popped(
        &mut self,
        id: &ThreadId,
        draft: ComposerDraft,
        other: bool,
        may_steer: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Asked now, not when the running turn lets it leave the queue.
        let message = TurnMessage::Composer(draft);
        if let Some((_, choice)) = self.chat_turn(id)
            && sign_out::signs_out(&choice, &message)
        {
            self.keep_sign_out(id, choice, &message, window, cx);
            return;
        }
        let TurnMessage::Composer(draft) = message else {
            return;
        };
        let allowed = may_steer && send_keys::lets_steer(&draft.text, self.items_shown(id));
        let fresh = self.fresh_session_due(id);
        let wanted = self.settings.queue_follow_ups == other || self.declinable(id).is_some();
        let steer = wanted && allowed && !fresh;
        let queued = self.queue_typed(id.clone(), draft);
        if fresh {
            self.queue.mark_fresh(queued);
        }
        if steer {
            self.send_now_in(id, queued, Steer::Composer, window, cx);
        }
    }

    /// Puts a queued message back into the window's box, ahead of what is
    /// typed there, with the pick it was queued with.
    pub(super) fn edit_popped_queued(&mut self, chat: &ThreadId, id: u64, cx: &mut Context<Self>) {
        if !self.queue.for_thread(chat).any(|item| item.id == id) {
            return;
        }
        let Some(mut item) = self.queue.remove(id) else {
            return;
        };
        if item.by_app || item.agent.is_some() {
            item.draft.text = agent_commands::as_not_typed(item.draft.text);
        }
        if let Some(pick) = item.pick {
            self.take_back_pick(chat, pick, cx);
        }
        let mut back = item.draft;
        back.merge(self.drafts.remove(chat).unwrap_or_default());
        self.drafts.insert(chat.clone(), back);
        self.keep_popped_draft(chat, cx);
    }

    /// The Stop of the window: the main window's, for this chat.
    pub(super) fn stop_popped(&mut self, id: &ThreadId, cx: &mut Context<Self>) {
        // Escape on an idle chat ends nothing, as in the main window.
        if self.thread_busy(id) {
            self.press_stop(id, cx);
        }
    }

    /// Answers the permission card of the window, once.
    pub(super) fn answer_popped(
        &mut self,
        id: &ThreadId,
        request_id: &str,
        option_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let waiting = self.live.iter().find_map(|(key, live)| {
            (live.thread_id == *id)
                .then(|| live.permission())
                .flatten()
                .map(|permission| (key.clone(), permission))
        });
        let Some((key, permission)) = waiting else {
            return;
        };
        if permission.request_id != request_id {
            return;
        }
        self.send_permission(&key, permission, option_id);
        if let Some(open) = &mut self.open
            && open.thread.id == *id
        {
            open.permission = self.live.get(&key).and_then(Live::permission);
        }
        self.reload_projects();
        cx.notify();
    }

    /// The plan the window's chat waits to have decided on.
    pub(super) fn popped_plan(&self, id: &ThreadId, items: &[Item]) -> Option<ItemId> {
        if self.interaction_for(id) != InteractionMode::Plan || self.thread_busy(id) {
            return None;
        }
        plan::pending_plan(items)
            .map(|(item, _)| item)
            .filter(|item| !self.plans_dismissed.contains(item))
    }

    /// Leaves Plan mode and asks the same agent to build the plan, with what is
    /// typed as notes.
    pub(super) fn build_popped_plan(
        &mut self,
        id: &ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // As in the main window, before Plan mode is left.
        if self.has_pending_keys(id) {
            return self.refuse_popped(id, KEYS_WAIT, cx);
        }
        let draft = self.parked_draft(id);
        draft.text = plan::build_prompt(draft.text.trim());
        self.popped_plan_mode(id, InteractionMode::Default, cx);
        self.send_popped(id, false, window, cx);
    }

    pub(super) fn attach_popped(
        &mut self,
        id: &ThreadId,
        folders: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(workdir) = self.draft_workdir(id) {
            self.attach_picked(id.clone(), workdir, folders, window, cx);
        }
    }

    /// A paste into the window's box. `false` leaves plain text to the box.
    pub(super) fn paste_popped(
        &mut self,
        id: &ThreadId,
        item: &gpui_kit::ClipboardItem,
        selected: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let (mut images, mut paths) = (Vec::new(), Vec::new());
        for entry in item.entries() {
            match entry {
                gpui_kit::ClipboardEntry::Image(image) => {
                    images.push((image.format.extension(), image.bytes.clone()))
                }
                gpui_kit::ClipboardEntry::ExternalPaths(external) => {
                    paths.extend(external.paths().iter().cloned())
                }
                _ => {}
            }
        }
        if images.is_empty() && paths.is_empty() {
            let Some(text) = item.text() else {
                return false;
            };
            let keys: Option<(Vec<PastedKey>, String)> = pasted_keys(&text);
            if keys.is_some() {
                self.refuse_popped(id, KEYS_PASTE, cx);
                return true;
            }
            let Some(workdir) = self.draft_workdir(id) else {
                return false;
            };
            let (typed, files) = (self.drafts.get(id))
                .map_or_else(Default::default, |d| (d.text.clone(), d.files.clone()));
            let chat = (id.clone(), workdir);
            return self.paste_large_text_into(chat, (&typed, selected), &files, &text, cx);
        }
        match self.draft_workdir(id) {
            Some(workdir) => self.paste_attachments_to(id, &workdir, images, paths, cx),
            None => false,
        }
    }

    pub(super) fn drop_on_popped(
        &mut self,
        id: &ThreadId,
        paths: &gpui_kit::ExternalPaths,
        cx: &mut Context<Self>,
    ) {
        if !self.drop_on_question(id, paths, cx)
            && let Some(workdir) = self.draft_workdir(id)
        {
            self.attach_to_draft(id, paths.paths(), &workdir, false, cx);
        }
    }

    pub(super) fn remove_popped_file(&mut self, id: &ThreadId, file: &str, cx: &mut Context<Self>) {
        if let Some(draft) = self.drafts.get_mut(id) {
            draft.files.retain(|kept| kept != file);
            draft.attachment_origins.remove(file);
        }
        self.keep_popped_draft(id, cx);
    }

    /// Takes the quotes, comments and reply off the window's message.
    pub(super) fn remove_popped_quotes(&mut self, id: &ThreadId, cx: &mut Context<Self>) {
        if let Some(draft) = self.drafts.get_mut(id) {
            draft.references.clear();
            draft.reply = None;
        }
        self.keep_popped_draft(id, cx);
    }

    /// Brings the window of `id` forward, on the quoted `message`.
    pub(super) fn show_popped_quote(
        &mut self,
        id: &ThreadId,
        message: &ItemId,
        cx: &mut Context<Self>,
    ) {
        let there = (self.items_shown(id).iter()).any(|item| item.id == *message);
        if let Some(popout) = self.popouts.get_mut(id) {
            if there {
                *popout.quoted.borrow_mut() = Some(message.clone());
            } else {
                popout.error = Some("The quoted message is no longer available.".into());
            }
        }
        self.raise_popout(id, cx);
        cx.notify();
    }

    pub(super) fn remove_popped_comment(
        &mut self,
        id: &ThreadId,
        comment: u64,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.drafts.get_mut(id) {
            draft.comments.retain(|held| held.id != comment);
        }
        self.keep_popped_draft(id, cx);
    }
}
