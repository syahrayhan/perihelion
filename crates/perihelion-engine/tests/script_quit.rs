//! What a quit does to the scripts that run. It is for good, so it has a test
//! binary of its own.

#![cfg(unix)]

use std::process::Command;
use std::time::{Duration, Instant};

use jiff::ToSpan;
use perihelion_engine::{
    Engine, RunState, Schedule, ScheduledTask, TaskWorkspace, end_scripts, local_now,
    run_check_script,
};

fn group_runs(group: &str) -> bool {
    let probe = Command::new("kill")
        .args(["-0", "--", &format!("-{group}")])
        .stderr(std::process::Stdio::null())
        .status();
    probe.is_ok_and(|status| status.success())
}

#[test]
fn a_quit_ends_a_running_gate_and_starts_no_other() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("repo");
    std::fs::create_dir(&folder).unwrap();
    let engine = Engine::open(&dir.path().join("data")).unwrap();
    let task = ScheduledTask {
        name: "Check".into(),
        prompt: "Check the build.".into(),
        project_id: Some(engine.add_project(&folder).unwrap().id),
        workspace: TaskWorkspace::Project,
        schedule: Schedule::Every { minutes: 30 },
        // The shell leads the group, and `sleep` is its child.
        gate_script: Some("echo $$ > pid; sleep 30; true".into()),
        ..ScheduledTask::default()
    };
    let now = local_now();
    let id = engine.save_scheduled_task(task, &now).unwrap().id;
    let later = now.checked_add(31.minutes()).unwrap();
    let due = engine.tick_scheduled_tasks(&later).unwrap().remove(0);

    let started = Instant::now();
    let gate = std::thread::spawn({
        let engine = engine.clone();
        move || engine.pass_task_gate(&due).unwrap()
    });
    let pid = loop {
        let text = std::fs::read_to_string(folder.join("pid")).unwrap_or_default();
        if text.ends_with('\n') {
            break text.trim().to_owned();
        }
        assert!(started.elapsed() < Duration::from_secs(20), "no gate");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(group_runs(&pid));

    end_scripts();
    assert!(!gate.join().unwrap());
    assert!(started.elapsed() < Duration::from_secs(25));
    // A killed process stays until whoever inherited it has reaped it.
    while group_runs(&pid) {
        assert!(started.elapsed() < Duration::from_secs(25), "still running");
        std::thread::sleep(Duration::from_millis(20));
    }
    // The run is left as claimed, for the next start of the app.
    let kept = engine.scheduled_task(&id).unwrap().unwrap();
    assert_eq!(kept.runs[0].state, RunState::Starting);

    let after = run_check_script("touch ran", &folder, &[], Duration::from_secs(5));
    assert!(!after.passed && after.output == "Perihelion is quitting.");
    assert!(!folder.join("ran").exists());
}
