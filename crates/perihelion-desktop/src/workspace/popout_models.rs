//! The model picker of a chat's own window: the main window's rail and list,
//! for that window's chat. What the two share takes `of`, as the message boxes
//! do: `None` for the main window's picker and open chat.

use super::*;
use crate::workspace::turn::catalog_scope;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::ThemeStyled as _;

/// The picker of a pop-out window, apart from the main window's.
#[derive(Default)]
pub(super) struct PopPicker {
    open: bool,
    rail: Option<String>,
    pub(super) query: String,
    pub(super) search: Option<Entity<InputState>>,
}

impl Workspace {
    fn pop_picker(&self, of: Option<&ThreadId>) -> Option<&PopPicker> {
        Some(&self.popouts.get(of?)?.picker)
    }

    pub(super) fn picker_rail(&self, of: Option<&ThreadId>) -> Option<&str> {
        match of {
            None => self.model_rail.as_deref(),
            Some(_) => self.pop_picker(of)?.rail.as_deref(),
        }
    }

    pub(super) fn set_picker_rail(&mut self, of: Option<&ThreadId>, rail: Option<String>) {
        match of {
            None => self.model_rail = rail,
            Some(id) => {
                if let Some(popout) = self.popouts.get_mut(id) {
                    popout.picker.rail = rail;
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn picker_open(&self, id: &ThreadId) -> bool {
        (self.popouts.get(id)).is_some_and(|popout| popout.picker.open)
    }

    pub(super) fn picker_query(&self, of: Option<&ThreadId>) -> &str {
        match of {
            None => &self.model_query,
            Some(_) => (self.pop_picker(of)).map_or("", |picker| &picker.query),
        }
    }

    pub(super) fn picker_search(&self, of: Option<&ThreadId>) -> Option<Entity<InputState>> {
        match of {
            None => Some(self.model_search.clone()),
            Some(_) => self.pop_picker(of)?.search.clone(),
        }
    }

    /// The agent the chat sends to, as an index into `agents`, and its model.
    pub(super) fn picker_current(&self, of: Option<&ThreadId>) -> Option<(usize, String)> {
        let Some(id) = of else {
            self.picked_agent()?;
            return Some((self.agent_ix, self.active_model().unwrap_or_default()));
        };
        let (choice, pick) = self.popped_pick(&self.popouts.get(id)?.pane.thread)?;
        let scope = choice.provider_scope();
        let agent = (self.agents.iter()).position(|agent| agent.provider_scope() == scope)?;
        let config = self.known_configs.get(&catalog_scope(&choice));
        let model = util::resolve_active_model(pick.model.as_ref(), Some(&choice), config);
        Some((agent, model.unwrap_or_default()))
    }

    /// [`Workspace::pickable_agents`] for the chat of `of`.
    pub(super) fn pickable_agents_of(&self, of: Option<&ThreadId>) -> Vec<usize> {
        let Some(id) = of else {
            return self.pickable_agents();
        };
        let Some(popout) = self.popouts.get(id) else {
            return Vec::new();
        };
        let kept = self.picker_current(of).map(|(agent, _)| agent);
        (self.agents_of_project(&popout.pane.thread.project_id))
            .iter()
            .enumerate()
            .filter(|(ix, (agent, on))| {
                *on && (Some(*ix) == kept || composer_pick_allowed(&self.engine, agent))
            })
            .map(|(ix, _)| ix)
            .collect()
    }

    /// A plain pick of `model` in the picker of `of`.
    pub(super) fn choose_model(
        &mut self,
        of: Option<&ThreadId>,
        scope: &str,
        model: String,
        cx: &mut Context<Self>,
    ) {
        match of {
            None => self.pick_model(scope, model, cx),
            Some(id) => self.popped_pick_model(id, scope, model, cx),
        }
    }

    /// Picks `model` of the agent `scope` for the chat of a window, which may
    /// be another agent than it had.
    pub(super) fn popped_pick_model(
        &mut self,
        id: &ThreadId,
        scope: &str,
        model: String,
        cx: &mut Context<Self>,
    ) {
        if self.shows(id) {
            return self.pick_model(scope, model, cx);
        }
        if self.picks_locked(Some(id)) {
            return;
        }
        let Some(thread) = self.popped_thread(id) else {
            return;
        };
        let current = self.popped_pick(&thread);
        if (current.as_ref()).is_none_or(|(choice, _)| choice.provider_scope() != scope) {
            // The row can outlive the agent's switch or sign-in.
            let allowed = (self.agents_of_project(&thread.project_id).iter()).any(|(agent, on)| {
                *on && agent.provider_scope() == scope && composer_pick_allowed(&self.engine, agent)
            });
            if !allowed {
                return cx.notify();
            }
            // Model ids and option values belong to one provider.
            let back = current.and_then(|(_, from)| self.switch_agent_pick(id, from, scope));
            let pick = back.unwrap_or_else(|| ChatModelChoice {
                agent_id: scope.to_owned(),
                model: None,
                options: Default::default(),
            });
            self.keep_chat_pick(id.clone(), pick);
        }
        self.popped_model(id, model, cx);
    }

    /// Reads off the UI thread whether the project of a window's chat is a
    /// Git one, which the main window reads for the chat it opens.
    pub(super) fn popped_read_repository(&mut self, id: &ThreadId, cx: &mut Context<Self>) {
        let Some(popout) = self.popouts.get(id) else {
            return;
        };
        let (engine, thread, id) = (self.engine.clone(), popout.pane.thread.clone(), id.clone());
        cx.spawn(async move |this, cx| {
            let repository = cx
                .background_spawn(async move {
                    let workdir = engine.workdir(&thread).ok()?;
                    Some(perihelion_git::Repo::discover(&workdir).is_ok())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(popout) = this.popouts.get_mut(&id) {
                    popout.repository = repository;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn popped_set_picker(
        &mut self,
        id: &ThreadId,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if open {
            let of = Some(id);
            for agent in self.pickable_agents_of(of) {
                self.load_kept_models(agent);
            }
            if let Some((agent, _)) = self.picker_current(of) {
                self.load_models_of(of, agent, cx);
            }
            self.popped_read_repository(id, cx);
        }
        let Some(popout) = self.popouts.get_mut(id) else {
            return;
        };
        popout.picker.open = open;
        if !open {
            popout.picker.rail = None;
            popout.picker.query.clear();
            if let Some(search) = popout.picker.search.clone() {
                search.update(cx, |state, cx| state.set_value("", window, cx));
            }
        }
        cx.notify();
    }

    /// The shortcut that opens and closes the picker, in a window of its own.
    pub(super) fn popped_toggle_picker(
        &mut self,
        id: &ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = (self.popouts.get(id)).is_some_and(|popout| !popout.picker.open);
        // No picker is drawn while a question stands in place of the box, or
        // for an agent that is not listed.
        let drawn = self.question_card_of(id).is_none()
            && (self.popouts.get(id))
                .is_some_and(|popout| self.popped_pick(&popout.pane.thread).is_some());
        if open && !drawn {
            return;
        }
        self.popped_set_picker(id, open, window, cx);
        let to = if open {
            self.picker_search(Some(id))
                .map(|search| search.focus_handle(cx))
        } else {
            self.input_of(Some(id)).map(|input| input.focus_handle(cx))
        };
        if let Some(to) = to {
            to.focus(window, cx);
        }
    }

    /// The button that names the window's model, and the picker it opens.
    pub(super) fn popped_model_picker(
        &self,
        id: &ThreadId,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let of = Some(id);
        let popout = self.popouts.get(id)?;
        let (choice, pick) = self.popped_pick(&popout.pane.thread)?;
        let open = popout.picker.open;
        let search = popout.picker.search.clone()?;
        let named = (pick.model.clone())
            .or_else(|| Some(choice.model.clone()).filter(|model| !model.is_empty()))
            .filter(|model| model != "default");
        let model = named.map_or_else(
            || "Default model".to_owned(),
            |model| {
                (self.known_models(&choice).into_iter())
                    .find(|(id, _)| *id == model)
                    .map_or(model, |(_, name)| name)
            },
        );
        let label = match self.several_models_of(of) {
            Some([only]) => only.label.clone(),
            Some(picks) => format!("{} models", picks.len()),
            None => format!("{} · {model}", choice.label),
        };
        let chat = id.clone();
        let surface = open.then(|| {
            let agents = self.pickable_agents_of(of);
            let active = self.picker_current(of).map_or_else(String::new, |c| c.1);
            v_flex()
                .id("popout-model-surface")
                .key_context("PerihelionModelPicker")
                .popover_style(cx)
                .rounded(cx.theme().radius)
                .overflow_hidden()
                .w(px(344.))
                .child(self.render_picker_columns(of, &agents, &active, cx))
                .test_support()
        });
        Some(
            Popover::new("popout-model-picker")
                .anchor(gpui_kit::Anchor::BottomLeft)
                .open(open)
                .on_open_change(cx.listener(move |this, open: &bool, window, cx| {
                    this.popped_set_picker(&chat, *open, window, cx)
                }))
                .track_focus(&search.focus_handle(cx))
                .trigger(
                    Button::new("popout-model")
                        .ghost()
                        .small()
                        .accessibility_label(format!("Choose model: {label}"))
                        .label(label),
                )
                .appearance(false)
                .children(surface)
                .into_any_element(),
        )
    }
}
