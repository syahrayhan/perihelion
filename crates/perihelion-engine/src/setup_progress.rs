//! The steps of making a chat's worktree, written by the code that does them and
//! read by the card that shows them: T3 Code's `WorktreeSetupSnapshot`.
//!
//! The caller of a step that makes a worktree runs it inside
//! [`SetupProgress::watch`]; the engine then reports to that record, and does
//! nothing of the kind for a caller that watches nothing.

use std::cell::RefCell;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

/// T3 Code's length limits, in characters.
const DETAIL_MAX: usize = 200;
const TAIL_LINE_MAX: usize = 400;
const ERROR_MAX: usize = 1000;
/// How many of the setup script's last lines are kept.
const TAIL_LINES: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupStep {
    Fetch,
    Checkout,
    Submodules,
    Script,
    Agent,
}

impl SetupStep {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Fetch => "Fetch base branch",
            Self::Checkout => "Check out files",
            Self::Submodules => "Init submodules",
            Self::Script => "Run setup script",
            Self::Agent => "Start agent",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepState {
    Pending,
    Running,
    Done,
    Skipped,
    Warning,
    Failed,
}

impl StepState {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Done => "done",
            Self::Skipped => "skipped",
            Self::Warning => "warning",
            Self::Failed => "failed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupPhase {
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug)]
pub struct Stage {
    pub id: SetupStep,
    pub state: StepState,
    pub started: Option<Instant>,
    pub ended: Option<Instant>,
    /// Of the files checked out.
    pub percent: Option<u8>,
    pub detail: Option<String>,
}

#[derive(Clone, Debug)]
pub struct SetupSnapshot {
    pub phase: SetupPhase,
    pub started: Instant,
    pub ended: Option<Instant>,
    pub branch: Option<String>,
    pub base: Option<String>,
    pub path: Option<String>,
    /// Name and command of the setup script.
    pub script: Option<(String, String)>,
    pub stages: Vec<Stage>,
    /// The setup script's last lines.
    pub tail: Vec<String>,
    pub error: Option<String>,
    /// Goes up with every change.
    pub revision: u64,
}

impl SetupSnapshot {
    pub fn stage(&self, id: SetupStep) -> Option<&Stage> {
        self.stages.iter().find(|stage| stage.id == id)
    }

    /// Whether anything happened: until then there is nothing to show.
    pub fn touched(&self) -> bool {
        self.phase != SetupPhase::Running
            || self.stages.iter().any(|s| s.state != StepState::Pending)
    }

    fn stage_mut(&mut self, id: SetupStep) -> Option<&mut Stage> {
        self.stages.iter_mut().find(|stage| stage.id == id)
    }
}

/// A shared handle on the record of one chat's setup.
#[derive(Clone, Debug)]
pub struct SetupProgress(Arc<Mutex<SetupSnapshot>>);

thread_local! {
    static WATCHER: RefCell<Option<SetupProgress>> = const { RefCell::new(None) };
}

impl SetupProgress {
    /// A setup of `steps`, all of them pending.
    pub fn new(steps: &[SetupStep]) -> Self {
        let stages = steps
            .iter()
            .map(|&id| Stage {
                id,
                state: StepState::Pending,
                started: None,
                ended: None,
                percent: None,
                detail: None,
            })
            .collect();
        Self(Arc::new(Mutex::new(SetupSnapshot {
            phase: SetupPhase::Running,
            started: Instant::now(),
            ended: None,
            branch: None,
            base: None,
            path: None,
            script: None,
            stages,
            tail: Vec::new(),
            error: None,
            revision: 0,
        })))
    }

    fn lock(&self) -> MutexGuard<'_, SetupSnapshot> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change(&self, change: impl FnOnce(&mut SetupSnapshot)) {
        let mut setup = self.lock();
        change(&mut setup);
        setup.revision += 1;
    }

    pub fn snapshot(&self) -> SetupSnapshot {
        self.lock().clone()
    }

    pub fn revision(&self) -> u64 {
        self.lock().revision
    }

    /// Runs `run`, recording what the engine and git report on this thread.
    pub fn watch<T>(&self, run: impl FnOnce() -> T) -> T {
        let outer = WATCHER.replace(Some(self.clone()));
        let sink = self.clone();
        let out = perihelion_git::with_progress(Arc::new(move |line| sink.git_line(line)), run);
        WATCHER.set(outer);
        out
    }

    /// A line of git's output: which submodule it is at, or how far the files are.
    fn git_line(&self, line: &str) {
        let line = line.trim();
        let mut setup = self.lock();
        let submodules = setup
            .stage(SetupStep::Submodules)
            .is_some_and(|stage| stage.state == StepState::Running);
        if submodules {
            let path = line
                .strip_prefix("Submodule path '")
                .and_then(|rest| rest.split_once("': "))
                .map(|(path, _)| path.to_owned());
            let detail = path.or_else(|| {
                line.contains("% (")
                    .then(|| line.split_whitespace().collect::<Vec<_>>().join(" "))
            });
            if let Some(detail) = detail {
                if let Some(stage) = setup.stage_mut(SetupStep::Submodules) {
                    stage.detail = Some(clamp(&detail, DETAIL_MAX));
                }
                setup.revision += 1;
            }
        } else if let Some(percent) = perihelion_git::checkout_percent(line)
            && let Some(stage) = setup.stage_mut(SetupStep::Checkout)
            && stage.state == StepState::Running
            && stage.percent != Some(percent)
        {
            stage.percent = Some(percent);
            setup.revision += 1;
        }
    }

    /// Moves `step` to `state`. A step the setup has not is left out.
    pub fn set(&self, step: SetupStep, state: StepState, detail: Option<&str>) {
        self.change(|setup| {
            let now = Instant::now();
            let Some(stage) = setup.stage_mut(step) else {
                return;
            };
            stage.state = state;
            match state {
                StepState::Pending => (stage.started, stage.ended) = (None, None),
                StepState::Running => {
                    stage.started.get_or_insert(now);
                    stage.ended = None;
                }
                _ => {
                    stage.started.get_or_insert(now);
                    stage.ended.get_or_insert(now);
                }
            }
            match detail {
                Some(detail) => stage.detail = Some(clamp(detail, DETAIL_MAX)),
                // Said how far it was.
                None if state == StepState::Done => stage.detail = None,
                None => {}
            }
        });
    }

    pub fn state(&self, step: SetupStep) -> Option<StepState> {
        self.lock().stage(step).map(|stage| stage.state)
    }

    pub fn set_base(&self, base: Option<String>) {
        self.change(|setup| setup.base = base);
    }

    pub fn set_branch(&self, branch: &str) {
        self.change(|setup| setup.branch = Some(branch.to_owned()));
    }

    pub fn set_path(&self, path: &str) {
        self.change(|setup| setup.path = Some(path.to_owned()));
    }

    pub fn set_script(&self, name: &str, command: &str) {
        self.change(|setup| setup.script = Some((name.to_owned(), command.to_owned())));
    }

    /// Keeps the last lines of `output` that say something.
    pub fn set_tail(&self, output: &str) {
        let mut lines: Vec<String> = output
            .lines()
            .rev()
            .map(str::trim_end)
            .filter(|line| !line.is_empty())
            .take(TAIL_LINES)
            .map(|line| clamp(line, TAIL_LINE_MAX))
            .collect();
        lines.reverse();
        let mut setup = self.lock();
        if setup.tail != lines {
            setup.tail = lines;
            setup.revision += 1;
        }
    }

    /// The worktree is there: what was checked out is done, and there were no
    /// submodules when none were started.
    pub fn worktree_made(&self) {
        if self.state(SetupStep::Fetch) == Some(StepState::Pending) {
            self.set(SetupStep::Fetch, StepState::Skipped, None);
        }
        if self.state(SetupStep::Checkout) == Some(StepState::Running) {
            self.set(SetupStep::Checkout, StepState::Done, None);
        }
        if self.state(SetupStep::Submodules) == Some(StepState::Pending) {
            self.set(SetupStep::Submodules, StepState::Skipped, Some("none"));
        }
    }

    /// Ends the setup. What still ran ends with it.
    pub fn finish(&self, phase: SetupPhase, error: Option<&str>) {
        self.change(|setup| {
            let now = Instant::now();
            setup.phase = phase;
            setup.ended = Some(now);
            setup.error = error.map(|error| clamp(error, ERROR_MAX));
            for stage in &mut setup.stages {
                if stage.state == StepState::Running {
                    stage.state = match phase {
                        SetupPhase::Done => StepState::Done,
                        SetupPhase::Cancelled => StepState::Skipped,
                        SetupPhase::Failed | SetupPhase::Running => StepState::Failed,
                    };
                    stage.ended = Some(now);
                }
            }
        });
    }
}

fn clamp(text: &str, max: usize) -> String {
    match text.char_indices().nth(max - 1) {
        Some((cut, _)) if text[cut..].chars().nth(1).is_some() => format!("{}…", &text[..cut]),
        _ => text.to_owned(),
    }
}

/// Tells the setup watched on this thread, when there is one.
pub(crate) fn report(tell: impl FnOnce(&SetupProgress)) {
    let watched = WATCHER.with_borrow(Clone::clone);
    if let Some(watched) = watched {
        tell(&watched);
    }
}

/// Fetches `origin` of the repository at `root`, for a start from `remote`. It
/// goes on with what is here when that fails, so the step is then no failure.
pub(crate) fn fetch_start(root: &Path, remote: &str) {
    let mut missed = false;
    report(|setup| {
        // Of several repositories one that failed still counts.
        missed = setup.state(SetupStep::Fetch) == Some(StepState::Warning);
        setup.set(SetupStep::Fetch, StepState::Running, None);
    });
    if let Err(error) = perihelion_git::fetch_origin(root) {
        log::warn!("couldn't fetch before starting from {remote}: {error}");
        missed = true;
    }
    report(|setup| match missed {
        true => setup.set(SetupStep::Fetch, StepState::Warning, Some("couldn't fetch")),
        false => setup.set(SetupStep::Fetch, StepState::Done, None),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_that_is_done_says_no_longer_how_far_it_is() {
        let setup = SetupProgress::new(&[SetupStep::Submodules]);
        setup.set(SetupStep::Submodules, StepState::Running, Some("50% (1/2)"));
        setup.set(SetupStep::Submodules, StepState::Done, None);
        let now = setup.snapshot();
        assert_eq!(now.stage(SetupStep::Submodules).unwrap().detail, None);
    }

    #[test]
    fn text_is_cut_and_only_the_last_four_lines_are_kept() {
        let setup = SetupProgress::new(&[SetupStep::Script]);
        let long = "é".repeat(500);
        setup.set_tail(&format!("one\ntwo\n\nthree\nfour\n{long}\n\n"));
        let tail = setup.snapshot().tail;
        assert_eq!(tail[..3], ["two", "three", "four"]);
        assert_eq!(tail[3].chars().count(), TAIL_LINE_MAX);
        assert!(tail[3].ends_with('…'));
        assert_eq!(clamp("abc", 3), "abc");
    }

    #[test]
    fn a_running_step_ends_with_the_setup_and_a_pending_one_never_ran() {
        let setup = SetupProgress::new(&[SetupStep::Checkout, SetupStep::Agent]);
        assert!(!setup.snapshot().touched());
        setup.set(SetupStep::Checkout, StepState::Running, None);
        setup.finish(SetupPhase::Cancelled, None);
        let now = setup.snapshot();
        assert_eq!(
            now.stage(SetupStep::Checkout).unwrap().state,
            StepState::Skipped
        );
        assert_eq!(
            now.stage(SetupStep::Agent).unwrap().state,
            StepState::Pending
        );
    }

    #[test]
    fn nothing_is_reported_without_a_watcher() {
        let setup = SetupProgress::new(&[SetupStep::Fetch]);
        report(|setup| setup.set(SetupStep::Fetch, StepState::Running, None));
        setup.watch(|| report(|setup| setup.set(SetupStep::Fetch, StepState::Done, None)));
        report(|setup| setup.set(SetupStep::Fetch, StepState::Failed, None));
        assert_eq!(setup.state(SetupStep::Fetch), Some(StepState::Done));
    }
}
