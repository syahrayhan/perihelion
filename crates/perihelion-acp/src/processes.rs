//! Perihelion's own child processes: what they use and how to stop one.

use std::collections::{HashMap, HashSet};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// A process Perihelion started, directly or through one it started.
#[derive(Debug, Clone, PartialEq)]
pub struct Process {
    pub pid: u32,
    pub parent: u32,
    /// The program, plus the script an interpreter runs. Never the arguments,
    /// which can hold secrets.
    pub name: String,
    /// The share of one core, in percent.
    pub cpu: f32,
    pub memory_bytes: u64,
    pub age_secs: u64,
    /// Processor time used since it started.
    pub cpu_secs: f64,
    /// The start time as the system prints it. With `pid` it names one process
    /// even after the number is reused.
    pub started: String,
    /// The chat or terminal it works for; `None` is Perihelion itself.
    pub owner: Option<String>,
}

/// Every running process below this one.
///
/// Blocking: it runs `ps`.
pub fn child_processes() -> Result<Vec<Process>, String> {
    let mut all = processes_with_self()?;
    all.retain(|process| process.pid != std::process::id());
    Ok(all)
}

/// [`child_processes`] and this process.
///
/// Blocking: it runs `ps`.
pub fn processes_with_self() -> Result<Vec<Process>, String> {
    if cfg!(windows) {
        return Err("Listing processes is not supported on Windows.".into());
    }
    // Two reads: both `comm` and `command` may hold spaces, so each has to be
    // the last column of its own call.
    let (first, stats) = ps("pid=,ppid=,stat=,%cpu=,rss=,etime=,time=,lstart=,comm=")?;
    let (second, commands) = ps("pid=,command=")?;
    let commands: HashMap<u32, &str> = commands
        .lines()
        .filter_map(|line| {
            let (pid, command) = line.trim_start().split_once(' ')?;
            Some((pid.parse().ok()?, command.trim_start()))
        })
        .collect();
    let all = stats
        .lines()
        .filter_map(|line| parse(line, &commands))
        .filter(|process| process.pid != first && process.pid != second)
        .collect();
    Ok(tree_of(all, std::process::id()))
}

/// The bytes `pid` has read from and written to disk since it started; `None`
/// where the system does not say.
#[cfg(target_os = "macos")]
pub fn disk_io(pid: u32) -> Option<(u64, u64)> {
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v2>::zeroed();
    // SAFETY: the buffer is the size that the V2 flavor writes.
    let status = unsafe {
        libc::proc_pid_rusage(
            pid as libc::c_int,
            libc::RUSAGE_INFO_V2,
            info.as_mut_ptr().cast(),
        )
    };
    // SAFETY: zeroed, and every field is a plain number.
    let info = (status == 0).then(|| unsafe { info.assume_init() })?;
    Some((info.ri_diskio_bytesread, info.ri_diskio_byteswritten))
}

/// The bytes `pid` has read from and written to disk since it started; `None`
/// where the system does not say.
#[cfg(not(target_os = "macos"))]
pub fn disk_io(pid: u32) -> Option<(u64, u64)> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/io")).ok()?;
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name)?.trim().parse().ok())
    };
    Some((field("read_bytes:")?, field("write_bytes:")?))
}

/// The memory the system charges `pid` for, which macOS counts in the app
/// that started it.
#[cfg(target_os = "macos")]
pub fn footprint(pid: u32) -> Option<u64> {
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v2>::zeroed();
    // SAFETY: the buffer is the size that the V2 flavor writes.
    let status = unsafe {
        libc::proc_pid_rusage(
            pid as libc::c_int,
            libc::RUSAGE_INFO_V2,
            info.as_mut_ptr().cast(),
        )
    };
    // SAFETY: zeroed, and every field is a plain number.
    (status == 0).then(|| unsafe { info.assume_init() }.ri_phys_footprint)
}

/// The memory the system charges `pid` for; `None` where only `ps` says.
#[cfg(not(target_os = "macos"))]
pub fn footprint(_pid: u32) -> Option<u64> {
    None
}

/// Runs `ps` and returns its own process number with what it printed.
fn ps(columns: &str) -> Result<(u32, String), String> {
    let child = Command::new("ps")
        .args(["-axww", "-o", columns])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("Could not list processes: {error}"))?;
    let pid = child.id();
    let output = child
        .wait_with_output()
        .map_err(|error| format!("Could not list processes: {error}"))?;
    if !output.status.success() {
        return Err("Could not list processes.".into());
    }
    Ok((pid, String::from_utf8_lossy(&output.stdout).into_owned()))
}

fn parse(line: &str, commands: &HashMap<u32, &str>) -> Option<Process> {
    let mut rest = line;
    let mut field = || {
        let text = rest.trim_start();
        let end = text.find(char::is_whitespace)?;
        let (value, tail) = text.split_at(end);
        rest = tail;
        Some(value)
    };
    let pid: u32 = field()?.parse().ok()?;
    let parent = field()?.parse().ok()?;
    // A zombie has ended; only its parent has not collected it yet.
    if field()?.starts_with('Z') {
        return None;
    }
    let cpu = field()?.parse().ok()?;
    let memory_kb: u64 = field()?.parse().ok()?;
    let age_secs = clock_secs(field()?)? as u64;
    let cpu_secs = clock_secs(field()?)?;
    let started = [field()?, field()?, field()?, field()?, field()?].join(" ");
    Some(Process {
        pid,
        parent,
        name: name(rest.trim(), commands.get(&pid).copied().unwrap_or("")),
        cpu,
        memory_bytes: memory_kb * 1024,
        age_secs,
        cpu_secs,
        started,
        owner: None,
    })
}

/// `[[days-]hours:]minutes:seconds`, the seconds with or without a fraction.
fn clock_secs(text: &str) -> Option<f64> {
    let (days, clock) = match text.split_once('-') {
        Some((days, clock)) => (days.parse().ok()?, clock),
        None => (0u64, text),
    };
    let mut secs = 0.0;
    for part in clock.split(':') {
        secs = secs * 60.0 + part.parse::<f64>().ok()?;
    }
    Some(days as f64 * 86_400.0 + secs)
}

fn name(program: &str, command: &str) -> String {
    let leaf = |path: &str| path.rsplit(['/', '\\']).next().unwrap_or(path).to_string();
    let program_name = leaf(program);
    if !matches!(
        program_name.as_str(),
        "node" | "bun" | "deno" | "python" | "python3" | "ruby" | "sh" | "bash" | "zsh"
    ) {
        return program_name;
    }
    let script = command.split_whitespace().skip(1).find(|word| {
        [".js", ".mjs", ".cjs", ".ts", ".py", ".rb", ".sh"]
            .iter()
            .any(|ext| word.ends_with(ext))
    });
    match script {
        Some(script) => format!("{program_name} {}", leaf(script)),
        None => program_name,
    }
}

fn tree_of(all: Vec<Process>, root: u32) -> Vec<Process> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for process in &all {
        children
            .entry(process.parent)
            .or_default()
            .push(process.pid);
    }
    let mut below = HashSet::new();
    let mut queue = vec![root];
    while let Some(parent) = queue.pop() {
        for pid in children.get(&parent).into_iter().flatten() {
            if *pid != root && below.insert(*pid) {
                queue.push(*pid);
            }
        }
    }
    all.into_iter()
        .filter(|process| process.pid == root || below.contains(&process.pid))
        .collect()
}

/// How long a process gets to leave before it is killed.
const STOP_GRACE: Duration = Duration::from_secs(2);

/// How often the tree is listed again before stopping gives up on holding it
/// still.
const FREEZE_ROUNDS: u32 = 20;

/// Stops one process below this one, and every process below it. They are held
/// still first, so that none starts a child or leaves its own behind unseen.
/// Before a signal the start time of each is read again, so a number that now
/// means another process is left alone. Perihelion's agents share its process
/// group, so a group signal is not an option.
///
/// Blocking.
pub fn stop_process(pid: u32, started: &str) -> Result<(), String> {
    stop(|p| p.pid == pid && p.started == started, STOP_GRACE)
}

/// [`stop_process`] for a command this process started and has not collected
/// yet, so that its number is still its own; `grace` is how long it gets.
/// Without any it is killed unasked.
pub(crate) fn stop_child(pid: u32, grace: Duration) -> Result<(), String> {
    stop(|p| p.pid == pid, grace)
}

pub(crate) const ALREADY_ENDED: &str = "That process has already ended.";

fn stop(target: impl Fn(&Process) -> bool, grace: Duration) -> Result<(), String> {
    let all = child_processes()?;
    let Some(target) = all.iter().find(|p| target(p)) else {
        return Err(ALREADY_ENDED.into());
    };
    // Whole from the first list: a quit can cut the rest short.
    let mut tree = vec![target.clone()];
    adopt(&mut tree, &all);
    if !grace.is_zero() {
        let frozen = freeze(&mut tree, Signal::Term);
        release(&tree, &[Signal::Term, Signal::Continue]);
        frozen?;
        let deadline = Instant::now() + grace;
        while Instant::now() < deadline && !running(&tree).is_empty() {
            std::thread::sleep(Duration::from_millis(100));
            // One may start another while it leaves.
            let known = tree.len();
            adopt(&mut tree, &child_processes()?);
            release(&tree[known..], &[Signal::Term]);
        }
        if running(&tree).is_empty() {
            return Ok(());
        }
        adopt(&mut tree, &child_processes()?);
    }
    // Killed whatever holding it still says.
    let frozen = freeze(&mut tree, Signal::Kill);
    release(&tree, &[Signal::Kill]);
    frozen?;
    std::thread::sleep(Duration::from_millis(100));
    if !running(&tree).is_empty() {
        return Err("Some processes below it are still running.".into());
    }
    Ok(())
}

/// Holds `tree` and everything below it still, until [`release`]. A quit
/// meanwhile gives them `last` instead, and once the app quits nothing is held.
fn freeze(tree: &mut Vec<Process>, last: Signal) -> Result<(), String> {
    if holds().quitting {
        return Ok(());
    }
    hold(&running(tree), last);
    for _ in 0..FREEZE_ROUNDS {
        if holds().quitting {
            return Ok(());
        }
        let known = tree.len();
        adopt(tree, &child_processes()?);
        if tree.len() == known {
            return Ok(());
        }
        hold(&tree[known..].iter().collect::<Vec<_>>(), last);
    }
    Err("It kept starting new processes.".into())
}

/// The processes held still at this moment, each with the signal it gets if the
/// app quits now. One left held when the app is gone would keep its memory and
/// never run again.
struct Holds {
    quitting: bool,
    held: Vec<(u32, Signal)>,
}

static HOLDS: Mutex<Holds> = Mutex::new(Holds {
    quitting: false,
    held: Vec::new(),
});

fn holds() -> MutexGuard<'static, Holds> {
    HOLDS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Holds `processes` still, all or, once the app quits, none.
fn hold(processes: &[&Process], last: Signal) {
    let mut holds = holds();
    if holds.quitting {
        return;
    }
    for process in processes {
        signal(process.pid, Signal::Stop);
        holds.held.push((process.pid, last));
    }
}

/// Sends `signals` to each of `tree` and lets go of it. One that is held can't
/// end by itself, so its number is still its own; the others are asked for first.
fn release(tree: &[Process], signals: &[Signal]) {
    let mut others = Vec::new();
    // A mere `Term` ends no hold; one found then is another stop's.
    let ends = signals.iter().any(|s| *s != Signal::Term);
    {
        let mut holds = holds();
        for process in tree {
            let mine = (process.pid, signals[0]);
            let Some(at) = holds.held.iter().position(|held| ends && *held == mine) else {
                others.push(process.clone());
                continue;
            };
            holds.held.swap_remove(at);
            // Another stop may hold it as well: a kill ends that, and it goes on
            // only when nobody holds it any more.
            if signals.contains(&Signal::Kill) {
                holds.held.retain(|(pid, _)| *pid != process.pid);
            }
            let kept = holds.held.iter().any(|(pid, _)| *pid == process.pid);
            for s in signals.iter().filter(|s| !kept || **s != Signal::Continue) {
                signal(process.pid, *s);
            }
        }
    }
    for process in running(&others) {
        signals.iter().for_each(|s| signal(process.pid, *s));
    }
}

/// Ends every hold and has later stops do without one, for the moment the app
/// quits, which can cut a stop short at any point: what a stop was going to ask
/// to leave is asked, and what it was going to kill is killed. Does not block.
pub fn end_holds() {
    let mut holds = holds();
    holds.quitting = true;
    for (pid, last) in holds.held.drain(..) {
        signal(pid, last);
        signal(pid, Signal::Continue);
    }
}

/// Adds the processes that `all` has below a member of `tree`, parents first.
/// One whose parent has gone is no longer below Perihelion; its number and start
/// time still name it.
fn adopt(tree: &mut Vec<Process>, all: &[Process]) {
    let same = |a: &Process, b: &Process| a.pid == b.pid && a.started == b.started;
    let mut next = 0;
    while next < tree.len() {
        if all.iter().any(|p| same(p, &tree[next])) {
            let parent = tree[next].pid;
            for child in all.iter().filter(|p| p.parent == parent) {
                if !tree.iter().any(|p| same(p, child)) {
                    tree.push(child.clone());
                }
            }
        }
        next += 1;
    }
}

/// Those of `tree` that still run. All of them when the system does not say.
fn running(tree: &[Process]) -> Vec<&Process> {
    if tree.is_empty() {
        return Vec::new();
    }
    let pids: Vec<String> = tree.iter().map(|p| p.pid.to_string()).collect();
    let Some(started) = start_times(&pids.join(",")) else {
        return tree.iter().collect();
    };
    tree.iter()
        .filter(|p| started.get(&p.pid) == Some(&p.started))
        .collect()
}

/// When each of `pids`, separated by commas, started, as `ps` prints it, without
/// those that have ended. `None` when `ps` can't be asked.
fn start_times(pids: &str) -> Option<HashMap<u32, String>> {
    let out = Command::new("ps")
        .args(["-o", "pid=,stat=,lstart=", "-p", pids])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    // Ended by a signal, it listed nothing or not all.
    out.status.code()?;
    let line = |line: &str| {
        let mut fields = line.split_whitespace();
        let pid = fields.next()?.parse().ok()?;
        // A zombie has ended; only its parent has not collected it yet.
        let ended = fields.next()?.starts_with('Z');
        (!ended).then(|| (pid, fields.collect::<Vec<_>>().join(" ")))
    };
    Some(
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(line)
            .collect(),
    )
}

/// When the running process `pid` started, as `ps` prints it; `None` once it
/// has ended. Blocking.
pub fn started_at(pid: u32) -> Option<String> {
    start_times(&pid.to_string())?.remove(&pid)
}

#[derive(Clone, Copy, PartialEq)]
enum Signal {
    Term,
    Stop,
    Continue,
    Kill,
}

#[cfg(unix)]
fn signal(pid: u32, signal: Signal) {
    let signal = match signal {
        Signal::Term => libc::SIGTERM,
        Signal::Stop => libc::SIGSTOP,
        Signal::Continue => libc::SIGCONT,
        Signal::Kill => libc::SIGKILL,
    };
    // Zero and below would name a group.
    if let Some(pid) = libc::pid_t::try_from(pid).ok().filter(|pid| *pid > 0) {
        // SAFETY: takes two numbers. A failure means it ended in the meantime.
        unsafe { libc::kill(pid, signal) };
    }
}

#[cfg(not(unix))]
fn signal(_pid: u32, _signal: Signal) {}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn process(pid: u32, parent: u32) -> Process {
        Process {
            pid,
            parent,
            name: String::new(),
            cpu: 0.0,
            memory_bytes: 0,
            age_secs: 0,
            cpu_secs: 0.0,
            started: String::new(),
            owner: None,
        }
    }

    #[test]
    fn strangers_are_not_listed() {
        let tree = tree_of(
            vec![
                process(1, 0),
                process(2, 1),
                process(3, 2),
                process(4, 2),
                process(9, 8),
            ],
            1,
        );
        assert_eq!(tree.iter().map(|p| p.pid).collect::<Vec<_>>(), [1, 2, 3, 4]);
    }

    #[test]
    fn a_line_of_ps_reads_and_an_interpreter_is_named_after_its_script() {
        let commands =
            HashMap::from([(7, "/Apps/My Tools/node /x/y/adapter.mjs --api-key=secret")]);
        let line = "  7     1 S    1.5  2048 1-02:03:04  2:05.50 Fri Dec 25 14:03:11 2026 /Apps/My Tools/node";
        let p = parse(line, &commands).expect("a process");
        assert_eq!(
            (p.pid, p.cpu, p.memory_bytes, p.age_secs, p.name.as_str()),
            (7, 1.5, 2_097_152, 93_784, "node adapter.mjs")
        );
        assert_eq!(p.started, "Fri Dec 25 14:03:11 2026");
        assert_eq!(p.cpu_secs, 125.5);
        assert!(parse(&line.replace(" S ", " Z "), &commands).is_none());
    }

    #[test]
    fn the_system_counts_this_processs_disk_traffic() {
        assert!(disk_io(std::process::id()).is_some());
        assert!(
            processes_with_self()
                .expect("list")
                .iter()
                .any(|p| p.pid == std::process::id())
        );
    }

    #[test]
    fn only_a_matching_child_is_stopped() {
        let mut child = Command::new("sleep").arg("30").spawn().expect("sleep");
        let found = child_processes()
            .expect("list")
            .into_iter()
            .find(|p| p.pid == child.id())
            .expect("the child is listed");
        assert_eq!(found.name, "sleep");

        // Another start time is another process.
        assert!(stop_process(found.pid, "Thu Jan 1 00:00:00 1970").is_err());
        assert!(child.try_wait().expect("running").is_none());
        // Not below this process.
        assert!(stop_process(1, &found.started).is_err());

        stop_process(found.pid, &found.started).expect("stopped");
        assert!(!child.wait().expect("ended").success());
    }

    /// A shell that runs `script` with `$0` as `file`, and it with the two
    /// processes below it.
    fn shell(script: &str, file: &std::path::Path) -> (std::process::Child, Vec<Process>) {
        let mut child = Command::new("sh")
            .args(["-c", script])
            .arg(file)
            .spawn()
            .expect("sh");
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            let all = child_processes().expect("list");
            let mut tree: Vec<_> = all
                .iter()
                .filter(|p| p.pid == child.id())
                .cloned()
                .collect();
            adopt(&mut tree, &all);
            if tree.len() == 3 && tree[1..].iter().all(|p| p.name == "sleep") {
                return (child, tree);
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        panic!("the shell starts its sleeps");
    }

    /// Quitting is for good, so this runs in a process of its own.
    #[test]
    #[ignore = "started by `a_quit_ends_what_is_held_still_and_later_stops_whole`"]
    fn quits_in_the_middle() {
        const UNDOES: &str = "trap 'echo > \"$0\"; exit' TERM; sleep 30 & sleep 30 & wait";
        const IGNORES: &str = "trap '' TERM; sleep 30 & sleep 30 & wait";
        let dir = tempfile::tempdir().expect("folder");
        let ended = |mut child: std::process::Child, tree: &[Process]| {
            child.wait().expect("ended");
            let deadline = Instant::now() + Duration::from_secs(5);
            while !running(tree).is_empty() {
                assert!(Instant::now() < deadline, "{:?} live on", running(tree));
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        // Held still when the app quits: one may undo its work, one is killed.
        let undone = dir.path().join("held");
        let (asked, mut asked_tree) = shell(UNDOES, &undone);
        let (killed, mut killed_tree) = shell(IGNORES, dir.path());
        freeze(&mut asked_tree, Signal::Term).expect("held");
        freeze(&mut killed_tree, Signal::Kill).expect("held");
        end_holds();
        ended(asked, &asked_tree);
        ended(killed, &killed_tree);
        assert!(undone.exists());
        // Stopped only after that.
        let undone = dir.path().join("later");
        let (asked, tree) = shell(UNDOES, &undone);
        stop_child(asked.id(), Duration::from_secs(5)).expect("stopped");
        ended(asked, &tree);
        assert!(undone.exists());
        let (killed, tree) = shell(IGNORES, dir.path());
        stop_child(killed.id(), Duration::ZERO).expect("stopped");
        ended(killed, &tree);
        // One that never stops starting others is asked as well.
        let undone = dir.path().join("busy");
        let busy = "trap 'echo > \"$0\"; exit' TERM; sleep 30 & sleep 30 & \
            while :; do /bin/sleep 0.05; done";
        let mut asked = Command::new("sh")
            .args(["-c", busy])
            .arg(&undone)
            .spawn()
            .expect("sh");
        std::thread::sleep(Duration::from_millis(300));
        stop_child(asked.id(), Duration::from_secs(5)).expect("stopped");
        asked.wait().expect("ended");
        assert!(undone.exists());
    }

    #[test]
    fn a_quit_ends_what_is_held_still_and_later_stops_whole() {
        let run = Command::new(std::env::current_exe().expect("this test"))
            .args([
                "processes::tests::quits_in_the_middle",
                "--exact",
                "--ignored",
            ])
            .output()
            .expect("run");
        let said = String::from_utf8_lossy(&run.stdout);
        assert!(run.status.success() && said.contains("1 passed"), "{said}");
    }

    #[test]
    fn stopping_a_process_ends_those_below_it_too() {
        // One leaves when asked, one has to be killed.
        let script = "sleep 30 & (trap '' TERM; exec sleep 30) & wait";
        let mut child = Command::new("sh").args(["-c", script]).spawn().expect("sh");
        let deadline = Instant::now() + Duration::from_secs(10);
        let (parent, below) = loop {
            let all = child_processes().expect("list");
            let below: Vec<Process> = all
                .iter()
                .filter(|p| p.parent == child.id() && p.name == "sleep")
                .cloned()
                .collect();
            if below.len() == 2 {
                let parent = all.into_iter().find(|p| p.pid == child.id());
                break (parent.expect("the shell is listed"), below);
            }
            assert!(Instant::now() < deadline, "the shell starts its sleeps");
        };

        stop_process(parent.pid, &parent.started).expect("stopped");
        child.wait().expect("ended");
        std::thread::sleep(Duration::from_millis(200));
        for process in below {
            assert_eq!(started_at(process.pid), None, "{} lives on", process.pid);
        }
    }

    #[test]
    fn a_parent_that_restarts_its_child_leaves_nothing_behind() {
        // A number no other test run uses names this loop's sleeps.
        let secs = (400_000 + std::process::id()).to_string();
        let script = format!("while true; do sleep {secs}; done");
        let mut child = Command::new("sh")
            .args(["-c", &script])
            .spawn()
            .expect("sh");
        let sleeps = || -> Vec<String> {
            let (_, all) = ps("pid=,stat=,command=").expect("list");
            all.lines()
                .filter(|line| line.ends_with(&format!("sleep {secs}")))
                .filter(|line| {
                    !line
                        .split_whitespace()
                        .nth(1)
                        .is_some_and(|s| s.starts_with('Z'))
                })
                .filter_map(|line| line.split_whitespace().next().map(str::to_owned))
                .collect()
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while sleeps().is_empty() {
            assert!(Instant::now() < deadline, "the loop starts");
        }
        let parent = child_processes()
            .expect("list")
            .into_iter()
            .find(|p| p.pid == child.id())
            .expect("the shell is listed");

        let stopped = stop_process(parent.pid, &parent.started);
        std::thread::sleep(Duration::from_millis(300));
        let left = sleeps();
        for pid in &left {
            signal(pid.parse().expect("a pid"), Signal::Kill);
        }
        let _ = child.kill();
        let _ = child.wait();
        stopped.expect("stopped");
        assert_eq!(left, Vec::<String>::new());
    }
}
