//! What a chat's row says under the pointer: T3 Code's
//! `SidebarThreadTooltip`, in its order.

use super::*;

/// A line of the card below the title.
#[derive(Clone, PartialEq, Debug)]
pub(super) enum Fact {
    Project(SharedString),
    Branch(SharedString),
    Worktree(SharedString),
    Strain(SharedString),
    OtherBranch,
    Agent(SharedString),
    HandedOff(SharedString),
    Terminals(usize),
    UsageLimit,
    Error,
}

impl Fact {
    pub(super) fn text(&self) -> SharedString {
        match self {
            Self::Project(text)
            | Self::Branch(text)
            | Self::Worktree(text)
            | Self::Strain(text)
            | Self::Agent(text) => text.clone(),
            Self::OtherBranch => "You're currently checked out on another branch.".into(),
            Self::HandedOff(names) => format!("Handed off from {names}").into(),
            Self::Terminals(1) => "1 terminal process running".into(),
            Self::Terminals(count) => format!("{count} terminal processes running").into(),
            Self::UsageLimit => "Usage limit reached".into(),
            Self::Error => "Error occurred".into(),
        }
    }

    fn icon(&self) -> IconName {
        match self {
            Self::Project(_) => IconName::Folder,
            Self::Branch(_) => IconName::GitBranch,
            Self::Worktree(_) => IconName::FolderGit2,
            Self::Strain(_) => IconName::TriangleAlert,
            Self::Agent(_) => IconName::Bot,
            Self::HandedOff(_) => IconName::ArrowRightLeft,
            Self::Terminals(_) => IconName::Terminal,
            Self::OtherBranch | Self::UsageLimit | Self::Error => IconName::CircleAlert,
        }
    }
}

impl Workspace {
    /// The card of the chat `id`: its title and what there is to say about it.
    pub(super) fn row_card(&self, id: &ThreadId, cx: &App) -> Option<(SharedString, Vec<Fact>)> {
        let (entry, thread) = self.projects.iter().find_map(|entry| {
            let thread = entry.threads.iter().find(|thread| thread.id == *id)?;
            Some((entry, thread))
        })?;
        let row = self.chat_row((thread, &entry.project), self.thread_flags(thread), cx);
        let mut facts = vec![Fact::Project(row.project.clone())];
        facts.extend(row.branch.clone().map(Fact::Branch));
        if let Some(path) = thread.worktree_path.as_deref() {
            let path = short_path(std::path::Path::new(path));
            facts.push(Fact::Worktree(path.into()));
        }
        facts.extend(row.strain.clone().map(Fact::Strain));
        // Only the open chat knows what its project's folder has checked out.
        let checked_out = self.open.as_ref().and_then(|open| {
            let same = open.project.id == thread.project_id && open.worktree().is_none();
            let current = open.branches.iter().find(|branch| branch.is_current)?;
            same.then_some(current.name.as_str())
        });
        if thread.worktree_path.is_none()
            && let (Some(own), Some(now)) = (row.branch.as_deref(), checked_out)
            && own != now
        {
            facts.push(Fact::OtherBranch);
        }
        facts.extend(self.card_agent(thread));
        if row.terminals > 0 {
            facts.push(Fact::Terminals(row.terminals));
        }
        if self.resumes.contains_key(id) {
            facts.push(Fact::UsageLimit);
        } else if thread.status == ThreadStatus::Failed {
            facts.push(Fact::Error);
        }
        Some((row.title, facts))
    }

    /// The model the chat runs on, and who had it before.
    fn card_agent(&self, thread: &Thread) -> Vec<Fact> {
        let store = self.engine.store();
        let sessions = store.list_sessions(&thread.id).unwrap_or_default();
        let pick = self.saved_chat_pick(&thread.id);
        let active = sessions
            .iter()
            .find(|session| Some(&session.id) == thread.active_session_id.as_ref());
        let scope = self
            .thread_providers
            .get(&thread.id)
            .cloned()
            .or_else(|| active.map(|session| session.provider_scope()));
        let Some(scope) = scope else {
            return Vec::new();
        };
        let provider = scope.split('@').next().unwrap_or_default();
        let agent = self.agents.iter().find(|agent| {
            pick.as_ref().is_some_and(|pick| pick.agent_id == agent.id)
                || agent.provider_scope() == scope
        });
        let model = pick
            .as_ref()
            .and_then(|pick| pick.model.clone())
            .or_else(|| active.map(|session| session.model.clone()))
            .or_else(|| agent.map(|agent| agent.model.clone()))
            .unwrap_or_else(|| "default".into());
        let model = agent
            .and_then(|agent| {
                // The agent's own choice of model goes by the agent's name.
                if model == "default" {
                    return Some(agent.label.clone());
                }
                let known = agent.models.iter().find(|known| known.id == model)?;
                Some(known.label.clone())
            })
            .unwrap_or_else(|| model_label(&model));
        // A named account is told apart, as T3 names one of several instances.
        let text = match agent.and_then(|agent| agent.account.as_ref()) {
            Some(account) => format!("{model} · {provider} ({})", account.label),
            None => model,
        };
        let mut facts = vec![Fact::Agent(text.into())];
        let mut before: Vec<&str> = Vec::new();
        for session in &sessions {
            if session.provider != provider && !before.contains(&session.provider.as_str()) {
                before.push(&session.provider);
            }
        }
        if !before.is_empty() {
            facts.push(Fact::HandedOff(before.join(", ").into()));
        }
        facts
    }
}

/// Draws what [`Workspace::row_card`] gathered.
pub(super) fn card(title: &SharedString, facts: &[Fact], cx: &App) -> gpui_kit::Div {
    let palette = theme::palette(cx);
    let lines = facts.iter().map(|fact| {
        let color = match fact {
            Fact::Strain(_) | Fact::OtherBranch | Fact::UsageLimit => Some(palette.warning),
            Fact::Error => Some(cx.theme().danger),
            _ => None,
        };
        h_flex()
            .min_w_0()
            .gap_2()
            .items_start()
            .when_some(color, |this, color| this.text_color(color))
            .child(Icon::new(fact.icon()).size(px(12.)).mt(px(2.)))
            .child(div().flex_1().min_w_0().child(fact.text()))
    });
    v_flex()
        .max_w(px(320.))
        .gap_1()
        .text_xs()
        .child(div().text_sm().font_medium().child(title.clone()))
        .children(lines)
}
