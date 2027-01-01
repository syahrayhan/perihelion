//! The card that shows a chat's worktree being made, step by step: T3 Code's
//! `WorktreeSetupCard`. The engine and the code here write the record, the card
//! reads it.

use std::time::{Duration, Instant};

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::{Role, WeakEntity};
use perihelion_engine::{
    SetupPhase, SetupProgress, SetupSnapshot, SetupStep, Stage, StepState, WorktreeScripts,
};

use super::render::timeline::duration_label;
use super::scripts::SETUP_TAB;
use super::*;
use crate::terminal_view::TerminalExited;
use perihelion_engine::ProjectAction;

/// How often running setups are looked at again.
const TICK: Duration = Duration::from_millis(500);
/// How far back in the script's output the last lines are looked for.
const TAIL_SEARCH: usize = 40;

/// The steps of a new worktree.
pub(super) const NEW_WORKTREE: [SetupStep; 5] = [
    SetupStep::Fetch,
    SetupStep::Checkout,
    SetupStep::Submodules,
    SetupStep::Script,
    SetupStep::Agent,
];
/// Those of a worktree made again for an old chat.
const MADE_AGAIN: [SetupStep; 3] = [SetupStep::Checkout, SetupStep::Submodules, SetupStep::Agent];
/// Those of a worktree that was there before its first message.
pub(super) const SCRIPT_FIRST: [SetupStep; 2] = [SetupStep::Script, SetupStep::Agent];

struct Card {
    progress: SetupProgress,
    details: bool,
    /// The terminal the setup script runs in, and its folder.
    script: Option<(WeakEntity<TerminalView>, PathBuf)>,
    /// A worktree made again: until it is asked for, there may be none to make,
    /// and Stop ends only its submodule checkout.
    again: bool,
    /// Work locally was pressed while it was made.
    then_locally: bool,
}

#[derive(Default)]
pub(super) struct SetupCards {
    by_chat: HashMap<ThreadId, Card>,
    ticking: bool,
}

fn new_card(progress: SetupProgress, again: bool) -> Card {
    Card {
        progress,
        details: false,
        script: None,
        again,
        then_locally: false,
    }
}

impl Workspace {
    /// A new card for `id`, in place of the one before.
    pub(super) fn add_setup_card(
        &mut self,
        id: &ThreadId,
        progress: SetupProgress,
        cx: &mut Context<Self>,
    ) {
        self.setups
            .by_chat
            .insert(id.clone(), new_card(progress, false));
        self.tick_setups(cx);
    }

    pub(super) fn setup_of(&self, id: &ThreadId) -> Option<&SetupProgress> {
        self.setups.by_chat.get(id).map(|card| &card.progress)
    }

    pub(super) fn drop_setup_card(&mut self, id: &ThreadId) {
        self.setups.by_chat.remove(id);
    }

    pub(super) fn drop_setup_cards(&mut self, went: impl Fn(&ThreadId) -> bool) {
        self.setups.by_chat.retain(|id, _| !went(id));
    }

    /// A message leaves `id`: what an earlier setup said is over. A worktree
    /// that has to be made again gets a card of its own, returned for the
    /// engine to write.
    pub(super) fn setup_message_leaves(
        &mut self,
        id: &ThreadId,
        again: bool,
        cx: &mut Context<Self>,
    ) -> Option<SetupProgress> {
        let running = self
            .setup_of(id)
            .is_some_and(|setup| setup.snapshot().phase == SetupPhase::Running);
        if !running {
            self.drop_setup_card(id);
        }
        if again {
            let progress = SetupProgress::new(&MADE_AGAIN);
            self.setups
                .by_chat
                .insert(id.clone(), new_card(progress.clone(), true));
            self.tick_setups(cx);
            return Some(progress);
        }
        if let Some(setup) = self.setup_of(id)
            && setup.state(SetupStep::Agent) == Some(StepState::Pending)
        {
            setup.set(SetupStep::Agent, StepState::Running, None);
        }
        None
    }

    /// The agent of `id` started, or did not for `why`.
    pub(super) fn setup_agent_ends(&mut self, id: &ThreadId, why: Option<&str>) {
        let Some(card) = self.setups.by_chat.get(id) else {
            return;
        };
        let setup = card.progress.clone();
        let now = setup.snapshot();
        let started = setup.state(SetupStep::Agent) == Some(StepState::Done);
        // A later message's agent is not this setup's.
        if now.phase != SetupPhase::Running || started {
            return;
        }
        // Nothing was to be made again, such as a scratch folder.
        let nothing_made = card.again
            && now
                .stages
                .iter()
                .all(|s| s.id == SetupStep::Agent || s.state == StepState::Pending);
        if nothing_made {
            return self.drop_setup_card(id);
        }
        match why {
            None => {
                setup.set(SetupStep::Agent, StepState::Done, None);
                self.settle_setup(id);
            }
            Some(why) => setup.finish(SetupPhase::Failed, Some(why)),
        }
    }

    /// The message of `id` was not sent: Stop, or `why`.
    pub(super) fn setup_not_sent(&mut self, id: &ThreadId, why: Option<&str>) {
        if let Some(setup) = self.setup_of(id)
            && setup.snapshot().phase == SetupPhase::Running
        {
            match why {
                Some(why) => setup.finish(SetupPhase::Failed, Some(why)),
                None => setup.finish(SetupPhase::Cancelled, None),
            }
        }
    }

    /// Ends the card once the agent started and no setup script runs.
    fn settle_setup(&mut self, id: &ThreadId) {
        let Some(setup) = self.setup_of(id) else {
            return;
        };
        let now = setup.snapshot();
        let state = |step| now.stage(step).map(|stage| stage.state);
        if now.phase != SetupPhase::Running
            || state(SetupStep::Agent) != Some(StepState::Done)
            || state(SetupStep::Script) == Some(StepState::Running)
        {
            return;
        }
        if state(SetupStep::Script) == Some(StepState::Pending) {
            setup.set(SetupStep::Script, StepState::Skipped, None);
        }
        setup.finish(SetupPhase::Done, None);
    }

    /// The project's `perihelion.json` setup script, which starts after the
    /// message left. Nothing when an action already has the step.
    pub(super) fn setup_script_planned(
        &mut self,
        id: &ThreadId,
        scripts: Option<&WorktreeScripts>,
    ) {
        let Some(setup) = self.setup_of(id) else {
            return;
        };
        if setup.state(SetupStep::Script) != Some(StepState::Pending) {
            return;
        }
        match scripts.and_then(|s| Some((s.setup.as_ref()?, s.trusted))) {
            Some((command, true)) => {
                setup.set_script(SETUP_TAB, command);
                setup.set(SetupStep::Script, StepState::Running, None);
            }
            Some((_, false)) => {
                setup.set(
                    SetupStep::Script,
                    StepState::Skipped,
                    Some("not allowed yet"),
                );
            }
            None => setup.set(SetupStep::Script, StepState::Skipped, None),
        }
    }

    /// Follows the tab `start_setup` opened in `workdir`.
    pub(super) fn setup_tab_started(
        &mut self,
        id: &ThreadId,
        workdir: &std::path::Path,
        cx: &mut Context<Self>,
    ) {
        let Some(card) = self.setups.by_chat.get(id) else {
            return;
        };
        let setup = card.progress.clone();
        // An action has the step, or nothing was to start.
        let waits = card.script.is_none()
            && setup.state(SetupStep::Script) == Some(StepState::Running)
            && (setup.snapshot().script).is_some_and(|(name, _)| name == SETUP_TAB);
        if !waits {
            return;
        }
        let view = self.terminals.get(workdir).and_then(|tabs| {
            let mut tabs = tabs.iter().rev();
            tabs.find(|view| view.read(cx).label().is_some_and(|l| l == SETUP_TAB))
        });
        match view.cloned() {
            Some(view) => self.follow_setup_script(id, &view, workdir.to_path_buf(), cx),
            None => {
                setup.set(SetupStep::Script, StepState::Skipped, Some("not started"));
                self.settle_setup(id);
            }
        }
    }

    /// The action of `id` is about to run: it is the setup script.
    pub(super) fn setup_action_taken(&mut self, id: &ThreadId, action: &ProjectAction) {
        if let Some(setup) = self.setup_of(id) {
            setup.set_script(&action.name, &action.command);
            setup.set(SetupStep::Script, StepState::Running, None);
        }
    }

    /// The action had no terminal to run in.
    pub(super) fn setup_action_not_started(&mut self, id: &ThreadId) {
        if let Some(setup) = self.setup_of(id) {
            setup.set(SetupStep::Script, StepState::Skipped, Some("not started"));
        }
    }

    /// Records how the setup script in `view` goes.
    pub(super) fn follow_setup_script(
        &mut self,
        id: &ThreadId,
        view: &Entity<TerminalView>,
        dir: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let Some(card) = self.setups.by_chat.get_mut(id) else {
            return;
        };
        card.script = Some((view.downgrade(), dir));
        if let Some(why) = view.read(cx).start_error() {
            let why = why.clone();
            card.progress
                .set(SetupStep::Script, StepState::Failed, Some(&why));
            return self.settle_setup(id);
        }
        let id = id.clone();
        cx.subscribe(view, move |this, view, ended: &TerminalExited, cx| {
            // A later card of the chat follows a later run.
            let Some(card) = this.setups.by_chat.get(&id) else {
                return;
            };
            let follows = (card.script.as_ref())
                .is_some_and(|(followed, _)| followed.entity_id() == view.entity_id());
            if !follows || card.progress.state(SetupStep::Script) != Some(StepState::Running) {
                return;
            }
            card.progress
                .set_tail(&view.read(cx).recent_text(TAIL_SEARCH));
            let detail = match ended.0 {
                Some(code) => format!("exited with {code}"),
                None => "exited with no exit code".to_owned(),
            };
            let state = match ended.0 {
                Some(0) => StepState::Done,
                _ => StepState::Failed,
            };
            card.progress.set(SetupStep::Script, state, Some(&detail));
            this.settle_setup(&id);
            cx.notify();
        })
        .detach();
    }

    /// Whether the card of `id` shows under `items`.
    pub(super) fn setup_card_shown(&self, id: &ThreadId, items: &[Item], running: bool) -> bool {
        let Some(card) = self.setups.by_chat.get(id) else {
            return false;
        };
        let setup = card.progress.snapshot();
        if card.again && !setup.touched() {
            return false;
        }
        match setup.phase {
            SetupPhase::Done if !script_failed(&setup) => {
                // The one line stays until the agent has something to show.
                running && (items.last()).is_none_or(|item| item.kind == ItemKind::UserMessage)
            }
            _ => true,
        }
    }

    /// Whether the chat on screen says what the submodule notice would.
    pub(super) fn open_card_says_submodules(&self) -> bool {
        self.panel == Panel::Chat
            && self.open.as_ref().is_some_and(|open| {
                (self.setup_of(&open.thread.id)).is_some_and(|setup| {
                    setup.state(SetupStep::Submodules) == Some(StepState::Running)
                })
            })
    }

    pub(super) fn setup_card_on_screen(&self, id: &ThreadId) -> bool {
        self.popped(id) || (self.panel == Panel::Chat && self.shows(id))
    }

    /// Ticks the elapsed times and fetches the script's last lines while a
    /// setup runs.
    fn tick_setups(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.setups.ticking, true) {
            return;
        }
        cx.spawn(async move |this, cx| {
            let mut seen = Vec::new();
            let mut drawn = Instant::now();
            loop {
                cx.background_executor().timer(TICK).await;
                let more = this.update(cx, |this, cx| {
                    let (more, now) = this.look_at_setups(cx);
                    // Once a second for the times, sooner for a change.
                    if !now.is_empty() && (now != seen || drawn.elapsed() >= Duration::from_secs(1))
                    {
                        drawn = Instant::now();
                        cx.notify();
                    }
                    seen = now;
                    this.setups.ticking = more;
                    more
                });
                if !matches!(more, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    /// Whether a setup still runs, and the revisions of those on screen.
    fn look_at_setups(&mut self, cx: &mut Context<Self>) -> (bool, Vec<u64>) {
        let mut more = false;
        let mut seen = Vec::new();
        let mut closed = Vec::new();
        for (id, card) in &self.setups.by_chat {
            if card.progress.snapshot().phase != SetupPhase::Running {
                continue;
            }
            more = true;
            let runs = card.progress.state(SetupStep::Script) == Some(StepState::Running);
            if runs && let Some((view, dir)) = &card.script {
                let open = view.upgrade().filter(|view| {
                    (self.terminals.get(dir)).is_some_and(|tabs| tabs.contains(view))
                });
                match open {
                    Some(view) if self.setup_card_on_screen(id) => {
                        card.progress
                            .set_tail(&view.read(cx).recent_text(TAIL_SEARCH));
                    }
                    Some(_) => {}
                    None => closed.push(id.clone()),
                }
            }
            if self.setup_card_on_screen(id) {
                seen.push(card.progress.revision());
            }
        }
        for id in closed {
            if let Some(setup) = self.setup_of(&id) {
                setup.set(
                    SetupStep::Script,
                    StepState::Warning,
                    Some("terminal closed"),
                );
            }
            self.settle_setup(&id);
            cx.notify();
        }
        (more, seen)
    }

    /// Whether Stop still ends something of the setup of `id`.
    fn setup_cancellable(&self, id: &ThreadId) -> bool {
        match self.setups.by_chat.get(id) {
            Some(card) if card.again => {
                card.progress.state(SetupStep::Submodules) == Some(StepState::Running)
                    && self.engine.submodules_running()
            }
            Some(_) => self.strip.making.contains_key(id) || self.actions.waiting.contains_key(id),
            None => false,
        }
    }

    fn cancel_setup(&mut self, id: &ThreadId, cx: &mut Context<Self>) {
        if self.setups.by_chat.get(id).is_some_and(|card| card.again) {
            self.engine.stop_submodule_checkouts();
        } else {
            self.stop_making_of(id);
        }
        cx.notify();
    }

    /// Stops making the worktree, then sends from the project's checkout.
    fn work_locally_instead(&mut self, id: &ThreadId, cx: &mut Context<Self>) {
        self.cancel_setup(id, cx);
        if let Some(card) = self.setups.by_chat.get_mut(id) {
            card.then_locally = true;
        }
    }

    /// Whether Work locally was pressed while `id` was made, told once.
    pub(super) fn take_work_locally(&mut self, id: &ThreadId) -> bool {
        self.setups
            .by_chat
            .get_mut(id)
            .is_some_and(|card| std::mem::take(&mut card.then_locally))
    }

    fn open_setup_terminal(&mut self, id: &ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let Some((view, dir)) = (self.setups.by_chat.get(id)).and_then(|card| card.script.clone())
        else {
            return;
        };
        let Some(ix) = view.upgrade().and_then(|view| {
            (self.terminals.get(&dir))?
                .iter()
                .position(|tab| *tab == view)
        }) else {
            return;
        };
        self.active_terminal.insert(dir, ix);
        if self.popped(id) {
            self.popped_show(id, Surface::Terminal, cx);
            self.right.tabs.entry(id.clone()).or_default().open = true;
        } else if self.shows(id) {
            self.show_terminal(window, cx);
        }
        cx.notify();
    }

    /// The card of `id`, or nothing when there is none to show.
    pub(super) fn render_setup_card(
        &self,
        id: &ThreadId,
        items: &[Item],
        running: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.setup_card_shown(id, items, running) {
            return None;
        }
        let card = self.setups.by_chat.get(id)?;
        let setup = card.progress.snapshot();
        let palette = theme::palette(cx);
        let muted = cx.theme().muted_foreground;
        let agent_started = setup
            .stage(SetupStep::Agent)
            .is_some_and(|stage| stage.state == StepState::Done);
        let failed_script = script_failed(&setup);
        let over = matches!(setup.phase, SetupPhase::Failed | SetupPhase::Cancelled);
        // Once the agent runs, one line says how the rest goes.
        let folded = setup.phase == SetupPhase::Done || agent_started;

        let mut body = v_flex()
            .id("setup-card")
            .test_support()
            .role(Role::Group)
            .aria_label("Worktree setup")
            .w_full()
            .min_w_0()
            .gap_0p5()
            .text_sm()
            .text_color(muted);
        if folded || over {
            let (label, state) = headline(&setup);
            let tone = match (setup.phase, failed_script) {
                (SetupPhase::Failed, _) => cx.theme().danger,
                (_, true) => palette.warning,
                _ => muted,
            };
            body = body.child(row(
                "setup-headline",
                state,
                label,
                tone,
                None,
                span(Some(setup.started), setup.ended),
            ));
        }
        if !folded {
            for (ix, stage) in setup.stages.iter().enumerate() {
                let name = match (&setup.script, stage.id) {
                    (Some((name, _)), SetupStep::Script) => name.clone(),
                    _ => stage.id.label().to_owned(),
                };
                let tone = match stage.state {
                    StepState::Failed => cx.theme().danger,
                    StepState::Warning => palette.warning,
                    StepState::Pending => muted.opacity(0.4),
                    _ => muted,
                };
                let times = !matches!(stage.state, StepState::Pending | StepState::Skipped);
                let elapsed = times
                    .then(|| span(stage.started, stage.ended.or(setup.ended)))
                    .flatten();
                body = body.child(row(
                    ("setup-step", ix),
                    stage.state,
                    name,
                    tone,
                    trailing(stage),
                    elapsed,
                ));
                if stage.id == SetupStep::Script && shows_tail(&setup, stage) {
                    body = body.child(output_tail(&setup, cx));
                }
            }
        } else if failed_script {
            body = body.child(output_tail(&setup, cx));
        }
        if setup.phase == SetupPhase::Failed
            && let Some(error) = &setup.error
        {
            body = body.child(div().pl_6().text_xs().child(error.clone()));
        }

        let has_terminal = card.script.is_some()
            && setup
                .stage(SetupStep::Script)
                .is_some_and(|stage| stage.state != StepState::Pending);
        // Offered where the project's checkout can still take the message.
        let making = self.strip.making.contains_key(id) && !card.again;
        let made_none = self.setup_failed.contains_key(id) && !self.preparing.contains(id);
        let can_locally = (setup.phase == SetupPhase::Running && making && setup.path.is_none())
            || (over && made_none && self.worktree_path_of(id).is_none());
        let button = |name: &'static str, icon: IconName, label: &'static str| {
            Button::new(name).ghost().xsmall().icon(icon).label(label)
        };
        let (details, terminal, locally, cancel, dismiss) =
            (id.clone(), id.clone(), id.clone(), id.clone(), id.clone());
        let expanded = card.details;
        body = body.child(
            h_flex()
                .flex_wrap()
                .gap_0p5()
                .child(
                    button(
                        "setup-details",
                        if expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        },
                        "Details",
                    )
                    .aria_expanded(expanded)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(card) = this.setups.by_chat.get_mut(&details) {
                            card.details = !card.details;
                            cx.notify();
                        }
                    })),
                )
                .when(has_terminal, |row| {
                    row.child(
                        button("setup-terminal", IconName::SquareTerminal, "Open terminal")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let id = terminal.clone();
                                this.in_main(cx, move |this, window, cx| {
                                    this.open_setup_terminal(&id, window, cx)
                                });
                            })),
                    )
                })
                .when(can_locally, |row| {
                    row.child(
                        button("setup-work-locally", IconName::Monitor, "Work locally").on_click(
                            cx.listener(move |this, _, _, cx| {
                                if this.strip.making.contains_key(&locally) {
                                    return this.work_locally_instead(&locally, cx);
                                }
                                let id = locally.clone();
                                this.in_main(cx, move |this, window, cx| {
                                    this.work_locally(&id, window, cx)
                                });
                            }),
                        ),
                    )
                })
                .when(
                    setup.phase == SetupPhase::Running && self.setup_cancellable(id),
                    |row| {
                        row.child(button("setup-cancel", IconName::X, "Cancel").on_click(
                            cx.listener(move |this, _, _, cx| this.cancel_setup(&cancel, cx)),
                        ))
                    },
                )
                .when(over, |row| {
                    row.child(
                        Button::new("setup-failed-dismiss")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .tooltip("Dismiss")
                            .accessibility_label("Dismiss")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.setup_failed.remove(&dismiss);
                                this.drop_setup_card(&dismiss);
                                cx.notify();
                            })),
                    )
                }),
        );
        if expanded {
            body = body.child(details_list(&setup, failed_script && folded));
        }
        Some(body.into_any_element())
    }

    fn worktree_path_of(&self, id: &ThreadId) -> Option<String> {
        let open = self.open.as_ref().filter(|open| open.thread.id == *id);
        match open {
            Some(open) => open.thread.worktree_path.clone(),
            None => self
                .popouts
                .get(id)
                .and_then(|popout| popout.pane.thread.worktree_path.clone()),
        }
    }
}

fn script_failed(setup: &SetupSnapshot) -> bool {
    setup
        .stage(SetupStep::Script)
        .is_some_and(|stage| stage.state == StepState::Failed)
}

/// The one line of a setup that is over, or goes on behind the agent.
fn headline(setup: &SetupSnapshot) -> (String, StepState) {
    let (label, state) = match setup.phase {
        SetupPhase::Running => ("Background setup", StepState::Running),
        SetupPhase::Done if script_failed(setup) => {
            ("Worktree ready, setup script failed", StepState::Failed)
        }
        SetupPhase::Done => ("Worktree ready", StepState::Done),
        SetupPhase::Failed => ("Worktree setup failed", StepState::Failed),
        SetupPhase::Cancelled => ("Worktree setup cancelled", StepState::Failed),
    };
    (label.to_owned(), state)
}

/// What stands beside a step's name.
fn trailing(stage: &Stage) -> Option<String> {
    match stage.state {
        StepState::Pending => None,
        StepState::Skipped => Some(stage.detail.clone().unwrap_or_else(|| "skipped".to_owned())),
        StepState::Running if stage.id == SetupStep::Checkout && stage.percent.is_some() => {
            stage.percent.map(|percent| format!("{percent}%"))
        }
        _ => stage.detail.clone(),
    }
}

fn span(started: Option<Instant>, ended: Option<Instant>) -> Option<String> {
    let started = started?;
    let until = ended.unwrap_or_else(Instant::now);
    let ms = until.saturating_duration_since(started).as_millis();
    Some(duration_label(i64::try_from(ms).unwrap_or(i64::MAX)))
}

/// One step, or the headline. A screen reader hears its state, and nothing
/// that changes while it runs, so a running step is not read again and again.
fn row(
    id: impl Into<gpui_kit::ElementId>,
    state: StepState,
    name: String,
    tone: gpui_kit::Hsla,
    detail: Option<String>,
    elapsed: Option<String>,
) -> impl IntoElement {
    let mut said = format!("{name}, {}", state.label());
    if state != StepState::Running {
        for part in [&detail, &elapsed].into_iter().flatten() {
            said.push_str(", ");
            said.push_str(part);
        }
    }
    let icon = match state {
        StepState::Running => Spinner::new().xsmall().into_any_element(),
        other => {
            let name = match other {
                StepState::Done => IconName::Check,
                StepState::Failed => IconName::X,
                StepState::Warning => IconName::CircleAlert,
                StepState::Skipped => IconName::Minus,
                _ => IconName::Circle,
            };
            Icon::new(name).xsmall().into_any_element()
        }
    };
    h_flex()
        .id(id)
        .test_support()
        .role(Role::Label)
        .aria_label(said)
        .w_full()
        .min_w_0()
        .gap_2()
        .text_color(tone)
        .child(div().flex_none().w_4().child(icon))
        .child(div().flex_1().min_w_0().truncate().child(name))
        .children(detail.map(|detail| {
            div()
                .max_w(gpui_kit::relative(0.5))
                .min_w_0()
                .truncate()
                .text_xs()
                .child(detail)
        }))
        .children(elapsed.map(|elapsed| div().flex_none().text_xs().child(elapsed)))
}

fn shows_tail(setup: &SetupSnapshot, stage: &Stage) -> bool {
    stage.state == StepState::Failed
        || (stage.state == StepState::Running && !setup.tail.is_empty())
}

/// The script's last lines, four rows high so that the card does not jump.
fn output_tail(setup: &SetupSnapshot, cx: &App) -> impl IntoElement {
    let palette = theme::palette(cx);
    let failed = script_failed(setup);
    let blank = 4usize.saturating_sub(setup.tail.len());
    let lines = std::iter::repeat_n(String::new(), blank).chain(setup.tail.iter().cloned());
    v_flex()
        .id("setup-output")
        .test_support()
        .role(Role::Group)
        .aria_label(format!("Setup script output. {}", setup.tail.join(" ")))
        .ml_6()
        .px_2p5()
        .py_1p5()
        .min_w_0()
        .overflow_hidden()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(if failed {
            cx.theme().danger.opacity(0.4)
        } else {
            cx.theme().border
        })
        .bg(palette.inset)
        .text_xs()
        .font_family(cx.theme().mono_font_family.clone())
        .when(failed, |el| el.text_color(cx.theme().danger))
        .children(lines.map(|line| {
            div()
                .min_h(px(16.))
                .whitespace_nowrap()
                .overflow_hidden()
                .child(line)
        }))
}

/// Branch, base, path and the setup command.
fn details_list(setup: &SetupSnapshot, with_detail: bool) -> impl IntoElement {
    let script = setup.stage(SetupStep::Script);
    let rows = [
        ("Branch", setup.branch.clone()),
        ("Base", setup.base.clone()),
        ("Path", setup.path.clone()),
        ("Setup", setup.script.as_ref().map(|(_, c)| c.clone())),
        (
            "Result",
            script
                .filter(|_| with_detail)
                .and_then(|stage| stage.detail.clone()),
        ),
    ];
    v_flex()
        .id("setup-details-list")
        .test_support()
        .pl_6()
        .gap_0p5()
        .text_xs()
        .children(rows.into_iter().filter_map(|(name, value)| {
            let value = value?;
            Some(
                h_flex()
                    .id(name)
                    .test_support()
                    .role(Role::Label)
                    .aria_label(format!("{name}: {value}"))
                    .gap_3()
                    .min_w_0()
                    .child(div().flex_none().w_12().child(name))
                    .child(div().flex_1().min_w_0().truncate().child(value)),
            )
        }))
}
