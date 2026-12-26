//! The gate script of a scheduled task, after T3 Code's: a command that runs
//! before each run by the clock, and the agent starts only if it exits 0.
//! "Run now" does not ask. A queued or retried run asks again.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::check::{run_shell, scripts_ended};
use crate::engine::Engine;
use crate::error::Result;
use crate::scheduled_tasks::{RunState, ScheduledTask, TaskWorkspace};
use crate::task_clock::TaskDispatch;

/// T3's `GATE_TIMEOUT`.
const TIMEOUT: Duration = Duration::from_secs(60);

impl Engine {
    /// Runs the gate script of a claimed run. False when it holds the run back:
    /// another end than exit 0 forgets the run, as if its time had not come, and a
    /// command that could not finish fails it. Takes up to a minute, so not for
    /// the UI thread.
    pub fn pass_task_gate(&self, dispatch: &TaskDispatch) -> Result<bool> {
        let Some(script) = &dispatch.task.gate_script else {
            return Ok(true);
        };
        if dispatch.run().is_none_or(|run| run.manual) {
            return Ok(true);
        }
        let why = match self.gate_folder(&dispatch.task) {
            Err(why) => Some(why),
            Ok(folder) => match run_gate(script, &folder, TIMEOUT) {
                Gate::Passed => return Ok(true),
                Gate::Skipped => None,
                Gate::Broke(why) => Some(why),
            },
        };
        // A quit ended the gate, so it said nothing: the claim is left for the
        // next start to take again.
        if scripts_ended() {
            return Ok(false);
        }
        let claimed = dispatch.claimed_at();
        let mut unused = None;
        self.change_task(&dispatch.task.id, |task| {
            let Some(at) = task.runs.iter().position(|run| {
                run.id == dispatch.run_id
                    && run.state == RunState::Starting
                    && Some(run.started_at) == claimed
            }) else {
                return false;
            };
            // A run held back did not happen.
            task.run_count = task.run_count.saturating_sub(1);
            match &why {
                Some(why) => {
                    task.runs[at].state = RunState::Failed;
                    task.runs[at].error = Some(why.clone());
                }
                None => {
                    let run = task.runs.remove(at);
                    unused = run.thread_id.clone();
                    task.held_run = Some(run);
                }
            }
            true
        })?;
        // A claim taken again may have left a chat behind.
        if let Some(chat) = unused {
            self.discard_task_chat(dispatch, &chat)?;
        }
        Ok(false)
    }

    /// The folder of the run's chat, else the one its new chat starts from.
    fn gate_folder(&self, task: &ScheduledTask) -> std::result::Result<PathBuf, String> {
        const NO_THREAD: &str = "Could not find the thread for the gate script.";
        const NO_FOLDER: &str = "Could not find the project folder for the gate script.";
        let (folder, root) = match task.bound_thread() {
            Some(id) => {
                let thread = self.thread_of(id).map_err(|_| NO_THREAD)?;
                let project = self.project_of(&thread.project_id);
                let root = project.map_err(|_| NO_FOLDER)?.root_path;
                (self.workdir(&thread).ok(), PathBuf::from(root))
            }
            None => {
                let project = match &task.project_id {
                    Some(id) => self.project_of(id),
                    None => self.scratch_project(),
                };
                let root = PathBuf::from(project.map_err(|_| NO_FOLDER)?.root_path);
                // A missing checkout fails to start, as it does for the run.
                if let TaskWorkspace::Checkout { path } = &task.workspace
                    && task.project_id.is_some()
                {
                    return Ok(path.into());
                }
                (None, root)
            }
        };
        // A removed worktree is only made again by the run itself.
        Ok(folder.filter(|folder| folder.is_dir()).unwrap_or(root))
    }
}

enum Gate {
    Passed,
    Skipped,
    Broke(String),
}

fn run_gate(script: &str, folder: &Path, timeout: Duration) -> Gate {
    // Git variables this process inherited would point the command elsewhere.
    let script = format!("unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR\n{script}");
    let path = perihelion_acp::login_path().to_string_lossy().into_owned();
    let env = [("PATH".to_owned(), path)];
    let done = run_shell("/bin/sh", &["-c"], &script, folder, &env, timeout);
    match done.exit_code {
        _ if done.timed_out => Gate::Broke(format!(
            "Gate script timed out after {} seconds.",
            timeout.as_secs()
        )),
        Some(0) => Gate::Passed,
        // Any other end holds the run back, a signal too, as in T3.
        _ if done.started => Gate::Skipped,
        _ => Gate::Broke(format!("Gate script could not run: {}", done.output.trim())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::Schedule;
    use crate::scheduled_tasks::tests::{at, fixture, task};

    #[test]
    fn a_run_goes_only_when_its_gate_exits_0() {
        let f = fixture();
        let gated = ScheduledTask {
            // In the project folder, where `go` appears later.
            gate_script: Some("test -f go".into()),
            ..task(&f.project)
        };
        let id = f.engine.save_scheduled_task(gated, &at(9, 0)).unwrap().id;
        let task = || f.engine.scheduled_task(&id).unwrap().unwrap();
        let tick = |h, m| f.engine.tick_scheduled_tasks(&at(h, m)).unwrap();

        let due = tick(9, 30);
        assert!(!f.engine.pass_task_gate(&due[0]).unwrap());
        assert!(task().runs.is_empty());
        assert_eq!(task().run_count, 0);
        assert!(task().next_run_at > Some(at(9, 30).timestamp().as_millisecond()));

        // "Run now" does not ask.
        let now = f.engine.run_scheduled_task_now(&id, &at(9, 31)).unwrap();
        let now = now.unwrap();
        assert!(f.engine.pass_task_gate(&now).unwrap());
        assert!(f.engine.fail_task_run(&now, "stopped").unwrap());

        std::fs::write(f.dir.path().join("repo/go"), "").unwrap();
        let due = tick(10, 1);
        assert!(f.engine.pass_task_gate(&due[0]).unwrap());
        // Put back to wait, it asks again.
        f.engine.requeue_task_run(&due[0]).unwrap();
        std::fs::remove_file(f.dir.path().join("repo/go")).unwrap();
        let again = tick(10, 2);
        assert_eq!(again[0].run_id, due[0].run_id);
        assert!(!f.engine.pass_task_gate(&again[0]).unwrap());
        assert!(task().runs.iter().all(|run| run.id != due[0].run_id));
    }

    #[test]
    fn a_clock_that_steps_back_does_not_ask_a_gate_twice_a_day() {
        let f = fixture();
        let daily = ScheduledTask {
            gate_script: Some("exit 1".into()),
            schedule: Schedule::At {
                hour: 9,
                minute: 0,
                weekdays: Vec::new(),
            },
            ..task(&f.project)
        };
        f.engine.save_scheduled_task(daily, &at(8, 0)).unwrap();
        let tick = |h, m| f.engine.tick_scheduled_tasks(&at(h, m)).unwrap();
        let due = tick(9, 0);
        assert!(!f.engine.pass_task_gate(&due[0]).unwrap());
        assert!(tick(8, 50).is_empty());
        assert!(tick(9, 1).is_empty());
    }

    #[test]
    fn a_gate_that_cannot_finish_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let slow = run_gate("sleep 5", dir.path(), Duration::from_millis(200));
        assert!(matches!(slow, Gate::Broke(why) if why.starts_with("Gate script timed out")));
        let nowhere = run_gate("true", &dir.path().join("gone"), TIMEOUT);
        assert!(
            matches!(nowhere, Gate::Broke(why) if why.starts_with("Gate script could not run"))
        );
        for ended in ["exit 3", "kill -9 $$"] {
            let gate = run_gate(ended, dir.path(), TIMEOUT);
            assert!(matches!(gate, Gate::Skipped), "{ended}");
        }
    }
}
