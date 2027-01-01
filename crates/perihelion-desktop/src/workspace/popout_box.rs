//! What the message box of a chat's own window shares with the main one. The
//! box functions take `of`: `None` for the main window's box and open chat,
//! else the chat whose window has the box.

use super::agent_commands::SkillList;
use super::pull_mentions::PullMentions;
use super::references::{ChatReference, MAX_POINTERS};
use super::suggestions::SuggestionMenu;
use super::*;
use gpui_kit::base::TextSelection;
use gpui_kit::component::input::TextareaState;

/// The box of a pop-out window and what its completion lists have read. Its
/// own, so that two open lists never read over each other.
#[derive(Default)]
pub(super) struct PopBox {
    pub(super) input: Option<Entity<TextareaState>>,
    menu: SuggestionMenu,
    skills: SkillList,
    pulls: PullMentions,
    files: Option<(PathBuf, Rc<Vec<String>>)>,
    loading: Option<PathBuf>,
}

/// The mention files read and the folder being read.
type Files<'a> = (&'a Option<(PathBuf, Rc<Vec<String>>)>, &'a Option<PathBuf>);
type FilesMut<'a> = (
    &'a mut Option<(PathBuf, Rc<Vec<String>>)>,
    &'a mut Option<PathBuf>,
);

impl Workspace {
    fn pop_box(&self, of: Option<&ThreadId>) -> Option<&PopBox> {
        Some(&self.popouts.get(of?)?.boxed)
    }

    fn pop_box_mut(&mut self, of: Option<&ThreadId>) -> Option<&mut PopBox> {
        Some(&mut self.popouts.get_mut(of?)?.boxed)
    }

    pub(super) fn input_of(&self, of: Option<&ThreadId>) -> Option<Entity<TextareaState>> {
        match of {
            None => Some(self.composer.clone()),
            Some(_) => self.pop_box(of)?.input.clone(),
        }
    }

    /// The chat of a box, its project and its folder.
    pub(super) fn box_chat(&self, of: Option<&ThreadId>) -> Option<(ThreadId, ProjectId, PathBuf)> {
        let Some(id) = of else {
            let open = self.open.as_ref()?;
            return Some((
                open.thread.id.clone(),
                open.project.id.clone(),
                open.workdir.clone(),
            ));
        };
        let thread = &self.popouts.get(id)?.pane.thread;
        let workdir = self.engine.workdir(thread).ok()?;
        Some((id.clone(), thread.project_id.clone(), workdir))
    }

    /// The agent a message of this box would go to.
    pub(super) fn agent_of(&self, of: Option<&ThreadId>) -> Option<AgentChoice> {
        match of {
            None => self.agents.get(self.agent_ix).cloned(),
            Some(id) => {
                let thread = &self.popouts.get(id)?.pane.thread;
                self.popped_pick(thread).map(|(choice, _)| choice)
            }
        }
    }

    pub(super) fn menu_of(&self, of: Option<&ThreadId>) -> &SuggestionMenu {
        (self.pop_box(of)).map_or(&self.suggestion_menu, |boxed| &boxed.menu)
    }

    pub(super) fn menu_mut(&mut self, of: Option<&ThreadId>) -> &mut SuggestionMenu {
        match of.filter(|id| self.popouts.contains_key(*id)) {
            Some(id) => &mut self.pop_box_mut(Some(id)).expect("just found").menu,
            None => &mut self.suggestion_menu,
        }
    }

    pub(super) fn skills_of(&self, of: Option<&ThreadId>) -> &SkillList {
        (self.pop_box(of)).map_or(&self.skills, |boxed| &boxed.skills)
    }

    pub(super) fn skills_mut(&mut self, of: Option<&ThreadId>) -> &mut SkillList {
        match of.filter(|id| self.popouts.contains_key(*id)) {
            Some(id) => &mut self.pop_box_mut(Some(id)).expect("just found").skills,
            None => &mut self.skills,
        }
    }

    pub(super) fn pulls_of(&self, of: Option<&ThreadId>) -> &PullMentions {
        (self.pop_box(of)).map_or(&self.pulls, |boxed| &boxed.pulls)
    }

    pub(super) fn pulls_mut(&mut self, of: Option<&ThreadId>) -> &mut PullMentions {
        match of.filter(|id| self.popouts.contains_key(*id)) {
            Some(id) => &mut self.pop_box_mut(Some(id)).expect("just found").pulls,
            None => &mut self.pulls,
        }
    }

    pub(super) fn mention_files_of(&self, of: Option<&ThreadId>) -> Files<'_> {
        match self.pop_box(of) {
            Some(boxed) => (&boxed.files, &boxed.loading),
            None => (&self.mention_files, &self.mention_loading),
        }
    }

    pub(super) fn mention_files_mut(&mut self, of: Option<&ThreadId>) -> FilesMut<'_> {
        match of.filter(|id| self.popouts.contains_key(*id)) {
            Some(id) => {
                let boxed = self.pop_box_mut(Some(id)).expect("just found");
                (&mut boxed.files, &mut boxed.loading)
            }
            None => (&mut self.mention_files, &mut self.mention_loading),
        }
    }

    /// The chat whose own window `window` is.
    pub(super) fn window_chat(&self, window: &Window) -> Option<ThreadId> {
        let window = window.window_handle();
        (self.popouts.iter())
            .find(|(_, popout)| popout.window == Some(window))
            .map(|(id, _)| id.clone())
    }

    /// Writes what a pick or a command left in the box of `of` and sends it.
    pub(super) fn send_box(&mut self, of: Option<&ThreadId>, cx: &mut Context<Self>) {
        let (Some(id), Some(input)) = (of.cloned(), self.input_of(of)) else {
            return;
        };
        let text = input.read(cx).value().to_string();
        self.popout_typed(&id, text, cx);
        self.in_main(cx, move |this, window, cx| {
            this.send_popped(&id, false, window, cx)
        });
    }

    /// The quotes and chips of a window's message follow their marks, as the
    /// main box's do.
    // shortcut: a mark typed back brings its chip even if the chat it names is
    // gone since; the send names it anyway.
    pub(super) fn sync_popped_marks(&mut self, id: &ThreadId, text: &str) {
        let Some(draft) = self.drafts.get_mut(id) else {
            return;
        };
        for reference in cite::drop_unmarked(&mut draft.references, text) {
            self.keep_made_in(id.clone(), reference);
        }
        let held = (self.drafts.get(id)).map_or(&[][..], |draft| &draft.references);
        let back = cite::marked_again(held, self.made_in(Some(id)), text);
        if let Some(draft) = self.drafts.get_mut(id) {
            let room = MAX_POINTERS.saturating_sub(draft.references.len());
            draft.references.extend(back.into_iter().take(room));
        }
    }

    /// Whether the window's message can name one more, saying so if not.
    fn popped_has_room(&mut self, chat: &ThreadId, cx: &mut Context<Self>) -> bool {
        let room = self.parked_draft(chat).references.len() < MAX_POINTERS;
        if !room {
            let why = format!("A message holds at most {MAX_POINTERS} attached references.");
            self.refuse_popped(chat, why, cx);
        }
        room
    }

    /// Attaches the chat `source` at the cursor of the window of `chat`.
    pub(super) fn popped_reference_chat(
        &mut self,
        chat: &ThreadId,
        source: &ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if chat == source || !self.settings.share_chats_with_agents {
            let why = "Bring the chat back to quote from another chat.";
            self.refuse_popped(chat, why, cx);
            return false;
        }
        let Ok(Some(thread)) = self.engine.store().get_thread(source) else {
            return false;
        };
        let reference = ChatReference::chat(thread.id, thread.title);
        self.popped_attach(chat, reference, window, cx)
    }

    /// Attaches `reference` at the cursor of the window of `chat`.
    pub(super) fn popped_attach(
        &mut self,
        chat: &ThreadId,
        mut reference: ChatReference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(input) = self.input_of(Some(chat)) else {
            return false;
        };
        let held = (self.parked_draft(chat).references.iter())
            .find(|r| r.same(&reference))
            .and_then(|r| r.mark.clone());
        if held.is_none() && !self.popped_has_room(chat, cx) {
            return false;
        }
        let mark = held.unwrap_or_else(|| {
            let held = (self.drafts.get(chat)).map_or(&[][..], |draft| &draft.references);
            let taken: Vec<_> = held.iter().chain(self.made_in(Some(chat))).collect();
            composer_chips::new_mark(&reference, &taken, &input.read(cx).value())
        });
        reference.mark = Some(mark.clone());
        let references = &mut self.parked_draft(chat).references;
        match references.iter_mut().find(|r| r.same(&reference)) {
            Some(held) => held.mark = Some(mark.clone()),
            None => references.push(reference.clone()),
        }
        self.keep_made_in(chat.clone(), reference);
        composer_chips::write_mark_into(&input, &mark, window, cx);
        cx.notify();
        true
    }

    /// Attaches `selected` of the reply `item` to the message of the window.
    pub(super) fn popped_cite(
        &mut self,
        chat: &ThreadId,
        item: &ItemId,
        selected: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if selected.is_empty()
            || selected.chars().count() > cite::MAX_CITE_CHARS
            || !self.items_shown(chat).iter().any(|other| other.id == *item)
        {
            return;
        }
        let Some(input) = self.input_of(Some(chat)) else {
            return;
        };
        let reference = cite::new_citation(chat.clone(), item, selected);
        let Some(mark) = reference.quote.as_ref().map(cite::marker) else {
            return;
        };
        if !self.popped_has_room(chat, cx) {
            return;
        }
        (self.parked_draft(chat).references).push(reference.clone());
        self.keep_made_in(chat.clone(), reference);
        TextSelection::clear(window, cx);
        *self.citable.borrow_mut() = None;
        input.update(cx, |state, cx| {
            state.replace(format!("{mark} "), window, cx);
            state.focus(window, cx);
        });
        cx.notify();
    }
}
