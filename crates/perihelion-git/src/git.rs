//! Low-level plumbing: running `git`, temporary index files and work-tree snapshots.

use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{fs, thread};

use crate::{Error, Result};

/// Default time limit for a git command.
pub(crate) const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
/// Time limit for commands that talk to the network (`push`, `fetch`, PR mutations).
pub(crate) const NETWORK_TIMEOUT: Duration = Duration::from_secs(120);
/// Time limit for heavy local operations on large repos (`worktree add`, `checkout`).
pub(crate) const LONG_TIMEOUT: Duration = Duration::from_secs(300);

/// Captured result of a finished git process.
pub(crate) struct Output {
    pub stdout: Vec<u8>,
    pub code: i32,
    /// The command was stopped early and `stdout` is what had arrived; see [`Git::partial`].
    pub cut: bool,
}

impl Output {
    /// Standard output as lossy UTF-8 with surrounding whitespace removed.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).trim().to_string()
    }

    /// Standard output as one path: only the newline git ends it with is cut,
    /// as a folder name may end in a space.
    pub fn path(&self) -> std::path::PathBuf {
        String::from_utf8_lossy(&self.stdout)
            .trim_end_matches('\n')
            .into()
    }

    /// Standard output as lossy UTF-8, untouched.
    pub fn raw_text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
}

thread_local! {
    static CANCEL: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

thread_local! {
    /// Whether git commands on this thread run hooks; `None` goes by the folder they run in.
    static HOOKS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// The folders holding code from outside, told to [`keep_hooks_off`].
static OUTSIDE: std::sync::RwLock<Vec<PathBuf>> = std::sync::RwLock::new(Vec::new());

/// From now on runs no hook for a git command in `dir` or below, unless the user or an agent
/// asked for it: the code there is from outside, and a tracked hooks folder would run it.
pub fn keep_hooks_off(dir: &Path) {
    let mut outside = OUTSIDE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for dir in [Some(dir.to_path_buf()), dir.canonicalize().ok()]
        .into_iter()
        .flatten()
    {
        if !outside.contains(&dir) {
            outside.push(dir);
        }
    }
}

/// Sets, until dropped, whether git commands on this thread run hooks.
pub(crate) struct Hooks(Option<bool>);

impl Hooks {
    fn set(run: bool) -> Self {
        Self(HOOKS.replace(Some(run)))
    }

    /// For what the user or an agent asked for, a commit, a push or a merge: hooks run also
    /// in a folder of code from outside, unless the caller switched them off.
    pub(crate) fn asked_for() -> Self {
        Self::set(HOOKS.get().unwrap_or(true))
    }
}

impl Drop for Hooks {
    fn drop(&mut self) {
        HOOKS.set(self.0);
    }
}

/// Runs `run` with no git hook run by any git command it starts on this thread, those of
/// `gh` and `glab` too: for code from outside, which a tracked hooks folder would run.
pub fn without_hooks<T>(run: impl FnOnce() -> T) -> T {
    let _off = Hooks::set(false);
    run()
}

/// Whether a git command in `dir` on this thread runs no hook.
pub(crate) fn hooks_off(dir: &Path) -> bool {
    if let Some(run) = HOOKS.get() {
        return !run;
    }
    let outside = OUTSIDE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if outside.is_empty() {
        return false;
    }
    let real = dir.canonicalize().ok();
    outside.iter().any(|folder| {
        dir.starts_with(folder) || real.as_ref().is_some_and(|real| real.starts_with(folder))
    })
}

const COUNT: &str = "GIT_CONFIG_COUNT";
/// What `-c` passes on. It wins over the [`COUNT`] variables.
const PARAMETERS: &str = "GIT_CONFIG_PARAMETERS";

/// The variables that switch every hook off, after the entries the environment already
/// names in `kept` and `parameters`. Key and value apart, not `-c`: a hook's name may hold `=`.
fn hooks_off_env(
    kept: Option<OsString>,
    parameters: Option<OsString>,
    configured: Vec<crate::push_hooks::ConfiguredHook>,
) -> Vec<(String, OsString)> {
    let mut count: usize = kept
        .and_then(|count| count.to_str()?.parse().ok())
        .unwrap_or(0);
    let off = configured
        .into_iter()
        .map(|hook| (format!("hook.{}.enabled", hook.name), "false"));
    let mut parameters = parameters.filter(|held| !held.is_empty());
    // Quoted as Git quotes what `-c` was given.
    let quoted = |word: &str| format!("'{}'", word.replace('\'', r"'\''").replace('!', r"'\!'"));
    let mut vars = Vec::new();
    for (key, value) in std::iter::once(("core.hooksPath".to_owned(), "/dev/null")).chain(off) {
        if let Some(held) = &mut parameters {
            held.push(format!(" {}={}", quoted(&key), quoted(value)));
        }
        vars.push((format!("GIT_CONFIG_KEY_{count}"), key.into()));
        vars.push((format!("GIT_CONFIG_VALUE_{count}"), value.into()));
        count += 1;
    }
    vars.push((COUNT.to_owned(), count.to_string().into()));
    vars.extend(parameters.map(|held| (PARAMETERS.to_owned(), held)));
    vars
}

/// The hooks Git's configuration names for `dir`, to switch off.
fn hooks_to_switch_off(dir: &Path) -> Result<Vec<crate::push_hooks::ConfiguredHook>> {
    // Reading them is a git command itself, which runs no hook.
    let _on = Hooks::set(true);
    crate::push_hooks::configured_hooks(dir)
}

/// What a `gh` or `glab` call in `dir` needs, so that its git runs no hook.
pub(crate) fn hooks_off_vars(dir: &Path) -> Result<Vec<(String, OsString)>> {
    let configured = hooks_to_switch_off(dir)?;
    let [count, parameters] = [COUNT, PARAMETERS].map(std::env::var_os);
    Ok(hooks_off_env(count, parameters, configured))
}

/// Runs `run`, stopping any git command it starts on this thread once `cancel` is set. A
/// stopped command fails with a "cancelled" I/O error; what already finished stays.
pub fn cancellable<T>(cancel: Arc<AtomicBool>, run: impl FnOnce() -> T) -> T {
    let outer = CANCEL.replace(Some(cancel));
    let out = run();
    CANCEL.set(outer);
    out
}

/// Runs `run` with cancelling off: for the steps that find out or undo what a stopped
/// command did.
pub(crate) fn uncancellable<T>(run: impl FnOnce() -> T) -> T {
    let outer = CANCEL.replace(None);
    let out = run();
    CANCEL.set(outer);
    out
}

/// Told each line of a command that reports its progress.
pub(crate) type Progress = Arc<dyn Fn(&str) + Send + Sync>;

thread_local! {
    static PROGRESS: RefCell<Option<Progress>> = const { RefCell::new(None) };
}

/// Runs `run`, telling `on_line` every line of the checkouts it starts on this thread: git
/// draws its progress for them although nothing of ours is a terminal.
pub fn with_progress<T>(on_line: Progress, run: impl FnOnce() -> T) -> T {
    let outer = PROGRESS.replace(Some(on_line));
    let out = run();
    PROGRESS.set(outer);
    out
}

/// Whether the step running in [`cancellable`] on this thread was stopped.
pub fn cancelled() -> bool {
    CANCEL.with_borrow(|flag| {
        flag.as_ref()
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
    })
}

/// Builder for one git invocation. Never goes through a shell.
pub(crate) struct Git<'a> {
    dir: &'a Path,
    args: Vec<OsString>,
    envs: Vec<(OsString, OsString)>,
    config: Vec<String>,
    stdin: Option<Vec<u8>>,
    ok_codes: Vec<i32>,
    timeout: Duration,
    limit: u64,
    enough: Option<Enough>,
    progress: Option<Progress>,
}

/// Told each piece of output; `true` stops the command.
pub(crate) type Enough = Box<dyn FnMut(&[u8]) -> bool + Send>;

impl<'a> Git<'a> {
    pub fn new<I, S>(dir: &'a Path, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        Self {
            dir,
            args: args
                .into_iter()
                .map(|a| a.as_ref().to_os_string())
                .collect(),
            envs: Vec::new(),
            config: Vec::new(),
            stdin: None,
            ok_codes: vec![0],
            timeout: DEFAULT_TIMEOUT,
            limit: u64::MAX,
            enough: None,
            progress: None,
        }
    }

    /// Reports this command's lines to [`with_progress`], when the caller asked for them.
    pub fn reports_progress(mut self) -> Self {
        self.progress = PROGRESS.with_borrow(Clone::clone);
        if self.progress.is_some() {
            // Git prints checkout progress only to a terminal or after a delay.
            self = self.env("GIT_PROGRESS_DELAY", "0");
        }
        self
    }

    /// Whether [`Git::reports_progress`] found somebody listening.
    pub fn is_reporting(&self) -> bool {
        self.progress.is_some()
    }

    /// Keeps at most `bytes` + 1 of each output, so a longer one can be told.
    pub fn limit(mut self, bytes: u64) -> Self {
        self.limit = bytes;
        self
    }

    /// Overrides the default 60 s time limit.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Answers with what had arrived once `enough` says so, past the kept bytes, or when the
    /// time is up, instead of failing.
    pub fn partial(mut self, enough: impl FnMut(&[u8]) -> bool + Send + 'static) -> Self {
        self.enough = Some(Box::new(enough));
        self
    }

    /// Appends more arguments.
    pub fn arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.args.push(arg.as_ref().to_os_string());
        self
    }

    pub fn args(mut self, args: &[&str]) -> Self {
        self.args.extend(args.iter().map(Into::into));
        self
    }

    pub fn env(mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        self.envs
            .push((key.as_ref().to_os_string(), value.as_ref().to_os_string()));
        self
    }

    /// Adds a `-c key=value` override.
    pub fn config(mut self, key_value: &str) -> Self {
        self.config.push(key_value.to_string());
        self
    }

    /// Starts no hook: neither a file of the hooks folder nor a `configured` one.
    pub fn without_hooks(mut self, configured: Vec<crate::push_hooks::ConfiguredHook>) -> Self {
        let [count, parameters] = [COUNT, PARAMETERS].map(|name| {
            let own = self.envs.iter().rev().find(|(key, _)| key == name);
            own.map(|(_, value)| value.clone())
                .or_else(|| std::env::var_os(name))
        });
        for (key, value) in hooks_off_env(count, parameters, configured) {
            self = self.env(key, value);
        }
        self
    }

    /// For a fetch nobody waits at a prompt for: no password dialog may open, as in T3 Code.
    /// `PERIHELION_GIT_PRESERVE_ASKPASS=1` keeps `GIT_ASKPASS`, for a helper that never asks.
    pub fn unprompted(self) -> Self {
        let preserve =
            std::env::var_os("PERIHELION_GIT_PRESERVE_ASKPASS").is_some_and(|value| value == "1");
        let quiet = self
            .env("GCM_INTERACTIVE", "never")
            .env("SSH_ASKPASS", "")
            .env("SSH_ASKPASS_REQUIRE", "never");
        if preserve {
            quiet
        } else {
            quiet.env("GIT_ASKPASS", "")
        }
    }

    pub fn stdin(mut self, data: impl Into<Vec<u8>>) -> Self {
        self.stdin = Some(data.into());
        self
    }

    /// Treats `code` as a non-error exit status (for example `1` from `diff --quiet`).
    pub fn allow_exit(mut self, code: i32) -> Self {
        self.ok_codes.push(code);
        self
    }

    pub fn run(mut self) -> Result<Output> {
        if hooks_off(self.dir) {
            let configured = hooks_to_switch_off(self.dir)?;
            self = self.without_hooks(configured);
        }
        let described = describe(&self.args);
        let mut cmd = Command::new("git");
        cmd.arg("-C")
            .arg(self.dir)
            .args(["-c", "core.quotepath=off", "-c", "color.ui=never"]);
        for kv in &self.config {
            cmd.arg("-c").arg(kv);
        }
        cmd.args(&self.args);
        // Do not let a surrounding git invocation (a hook, for example) redirect us.
        for var in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_COMMON_DIR",
            "GIT_PREFIX",
            // `git config` would read only the file it names, unlike every other command.
            "GIT_CONFIG",
        ] {
            cmd.env_remove(var);
        }
        cmd.env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_LITERAL_PATHSPECS", "1");
        for (k, v) in &self.envs {
            cmd.env(k, v);
        }
        cmd.stdin(Stdio::null());

        log::trace!("git {described}");
        let (out, cut) = run_child(
            &mut cmd,
            self.stdin,
            self.timeout,
            self.limit,
            false,
            self.enough,
            self.progress,
        )
        .map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => Error::GitNotFound,
            io::ErrorKind::TimedOut => Error::Io(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "`git {described}` timed out after {}s",
                    self.timeout.as_secs_f32()
                ),
            )),
            _ => Error::Io(e),
        })?;
        if cut {
            return Ok(Output {
                stdout: out.stdout,
                code: 0,
                cut,
            });
        }
        let code = out.status.code();
        match code {
            Some(c) if self.ok_codes.contains(&c) => Ok(Output {
                stdout: out.stdout,
                code: c,
                cut,
            }),
            _ => Err(Error::Git {
                command: described,
                status: code,
                stderr: crate::clone::redact_urls(String::from_utf8_lossy(&out.stderr).trim()),
            }),
        }
    }
}

/// Runs `cmd` with piped stdout and stderr and a hard time limit.
///
/// Both pipes are drained on helper threads, so a chatty child cannot deadlock against a full
/// pipe. The child is polled with `try_wait`; on timeout it is killed and reaped and an
/// [`io::ErrorKind::TimedOut`] error is returned. Stdin is left as configured by the caller.
pub(crate) fn run_command_with_timeout(
    cmd: &mut Command,
    timeout: Duration,
) -> io::Result<std::process::Output> {
    run_with_input(cmd, None, timeout, u64::MAX)
}

/// Keeps at most `limit` + 1 bytes of `pipe` and discards the rest, so a longer answer can be
/// told apart from a full one without the child blocking or memory growing. With `tail` it
/// keeps the last `limit` bytes instead.
fn drain<R: Read + Send + 'static>(
    pipe: Option<R>,
    limit: u64,
    tail: bool,
) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut p) = pipe {
            if tail {
                return drain_tail(p, usize::try_from(limit).unwrap_or(usize::MAX));
            }
            let _ = p
                .by_ref()
                .take(limit.saturating_add(1))
                .read_to_end(&mut buf);
            let _ = io::copy(&mut p, &mut io::sink());
        }
        buf
    })
}

/// [`drain`] that tells `on_line` each line as it arrives; git redraws progress with a
/// carriage return. With `messages` the progress is left out of what is kept, so an error
/// says only what went wrong.
fn drain_lines<R: Read + Send + 'static>(
    pipe: Option<R>,
    on_line: Progress,
    messages: bool,
) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut kept = Vec::new();
        let mut line = Vec::new();
        let mut take = |line: &mut Vec<u8>, end: u8| {
            let text = String::from_utf8_lossy(line);
            on_line(&text);
            if !messages || !text.contains("% (") {
                kept.extend_from_slice(line);
                kept.push(end);
            }
            line.clear();
        };
        if let Some(pipe) = pipe {
            for byte in io::BufReader::new(pipe).bytes() {
                let Ok(byte) = byte else { break };
                if byte == b'\r' || byte == b'\n' {
                    take(&mut line, b'\n');
                } else {
                    line.push(byte);
                }
            }
        }
        if !line.is_empty() {
            take(&mut line, b'\n');
        }
        kept
    })
}

/// [`drain`] into `kept`, readable while the child still runs, that sets `stop` once there is
/// enough.
fn drain_until<R: Read + Send + 'static>(
    pipe: Option<R>,
    limit: u64,
    mut enough: Enough,
    kept: Arc<Mutex<Vec<u8>>>,
    stop: Arc<AtomicBool>,
) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let mut chunk = [0; 16 * 1024];
        let Some(mut pipe) = pipe else {
            return Vec::new();
        };
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    if stop.load(Ordering::Relaxed) {
                        continue;
                    }
                    let mut kept = kept.lock().unwrap_or_else(|e| e.into_inner());
                    kept.extend_from_slice(&chunk[..n]);
                    if enough(&chunk[..n]) || kept.len() > limit {
                        stop.store(true, Ordering::Relaxed);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        Vec::new()
    })
}

fn drain_tail(mut pipe: impl Read, limit: usize) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0; 16 * 1024];
    loop {
        match pipe.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
        // Cut only now and then, so that each byte is moved about once.
        if buf.len() / 2 > limit {
            buf.drain(..buf.len() - limit);
        }
    }
    buf.drain(..buf.len().saturating_sub(limit));
    buf
}

/// [`run_command_with_timeout`] that keeps only the last `limit` bytes of each output, for logs.
pub(crate) fn run_keeping_tail(
    cmd: &mut Command,
    timeout: Duration,
    limit: u64,
) -> io::Result<std::process::Output> {
    run_child(cmd, None, timeout, limit, true, None, None).map(|(out, _)| out)
}

/// [`run_command_with_timeout`] that also feeds `input` to the child's stdin from a thread and
/// keeps at most `limit` + 1 bytes of each output. Stops when [`cancellable`] says so.
pub fn run_with_input(
    cmd: &mut Command,
    input: Option<Vec<u8>>,
    timeout: Duration,
    limit: u64,
) -> io::Result<std::process::Output> {
    run_child(cmd, input, timeout, limit, false, None, None).map(|(out, _)| out)
}

fn run_child(
    cmd: &mut Command,
    input: Option<Vec<u8>>,
    timeout: Duration,
    limit: u64,
    tail: bool,
    enough: Option<Enough>,
    progress: Option<Progress>,
) -> io::Result<(std::process::Output, bool)> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    if input.is_some() {
        cmd.stdin(Stdio::piped());
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let stopped = || io::Error::new(io::ErrorKind::Interrupted, "cancelled");
    if cancelled() {
        return Err(stopped());
    }
    let mut child = cmd.spawn()?;
    let pid = child.id();
    let partial = enough.is_some();
    let stop = Arc::new(AtomicBool::new(false));
    let kept = Arc::new(Mutex::new(Vec::new()));
    let out_t = match enough {
        Some(enough) => drain_until(
            child.stdout.take(),
            limit,
            enough,
            kept.clone(),
            stop.clone(),
        ),
        None => match &progress {
            Some(on_line) => drain_lines(child.stdout.take(), on_line.clone(), false),
            None => drain(child.stdout.take(), limit, tail),
        },
    };
    let err_t = match progress {
        Some(on_line) => drain_lines(child.stderr.take(), on_line, true),
        None => drain(child.stderr.take(), limit, tail),
    };
    if let (Some(data), Some(mut pipe)) = (input, child.stdin.take()) {
        thread::spawn(move || {
            let _ = pipe.write_all(&data);
        });
    }
    let deadline = Instant::now() + timeout;
    let mut delay = Duration::from_millis(1);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None)
                if Instant::now() < deadline && !cancelled() && !stop.load(Ordering::Relaxed) =>
            {
                thread::sleep(delay);
                delay = (delay * 2).min(Duration::from_millis(25));
            }
            other => {
                #[cfg(unix)]
                if cancelled() {
                    // Ask first, so git removes its lock files.
                    let _ = Command::new("kill")
                        .args(["-TERM", "--", &format!("-{pid}")])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                    let grace = Instant::now() + Duration::from_secs(2);
                    while Instant::now() < grace && matches!(child.try_wait(), Ok(None)) {
                        thread::sleep(Duration::from_millis(10));
                    }
                }
                #[cfg(unix)]
                {
                    let _ = Command::new("kill")
                        .args(["-9", "--", &format!("-{pid}")])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                }
                let _ = child.kill();
                let _ = child.wait();
                // The drain threads are detached: a grandchild may still hold the pipes open.
                if partial && !cancelled() && other.is_ok() {
                    let out = std::process::Output {
                        status: child.wait()?,
                        stdout: std::mem::take(
                            &mut *kept.lock().unwrap_or_else(|e| e.into_inner()),
                        ),
                        stderr: Vec::new(),
                    };
                    return Ok((out, true));
                }
                return Err(match other {
                    Err(e) => e,
                    _ if cancelled() => stopped(),
                    _ => io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!("command timed out after {}s", timeout.as_secs_f32()),
                    ),
                });
            }
        }
    };
    let mut stdout = out_t.join().unwrap_or_default();
    if partial {
        stdout = std::mem::take(&mut *kept.lock().unwrap_or_else(|e| e.into_inner()));
    }
    let out = std::process::Output {
        status,
        stdout,
        stderr: err_t.join().unwrap_or_default(),
    };
    // It may have ended on its own after saying enough.
    Ok((out, stop.load(Ordering::Relaxed)))
}

fn describe(args: &[OsString]) -> String {
    let joined = args
        .iter()
        .map(|a| a.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    // Before the cut, so that no half of a token is left.
    let joined = crate::clone::redact_urls(&joined);
    if joined.chars().count() > 200 {
        let cut: String = joined.chars().take(200).collect();
        format!("{cut}...")
    } else {
        joined
    }
}

/// Whether git ignores `path`, relative to the checkout at `dir`.
pub fn is_ignored(dir: &Path, path: &Path) -> bool {
    let Some(path) = path.to_str() else {
        return false;
    };
    Git::new(dir, ["check-ignore", "-q", "--", path])
        // `check-ignore` refuses to run with literal pathspecs.
        .env("GIT_LITERAL_PATHSPECS", "0")
        .run()
        .is_ok()
}

/// Which of `paths`, relative to the checkout at `dir`, git ignores. Empty outside a
/// checkout.
pub fn ignored_paths(dir: &Path, paths: &[String]) -> HashSet<String> {
    check_ignored(dir, paths, &[]).unwrap_or_default()
}

/// [`ignored_paths`] that says when git could not tell. The names go through
/// stdin, so none can be read as an option.
pub(crate) fn check_ignored(
    dir: &Path,
    paths: &[String],
    flags: &[&str],
) -> Result<HashSet<String>> {
    let mut input = Vec::new();
    for path in paths {
        // The `./` keeps a name that starts with `:` from being read as pathspec magic.
        input.extend_from_slice(b"./");
        input.extend_from_slice(path.as_bytes());
        input.push(0);
    }
    if paths.is_empty() {
        return Ok(HashSet::new());
    }
    let out = Git::new(dir, ["check-ignore", "-z", "--stdin"])
        .args(flags)
        .env("GIT_LITERAL_PATHSPECS", "0")
        .stdin(input)
        // Status 1: none of them is ignored.
        .allow_exit(1)
        .run()?;
    Ok(out
        .stdout
        .split(|byte| *byte == 0)
        .filter_map(|name| std::str::from_utf8(name).ok()?.strip_prefix("./"))
        .map(str::to_string)
        .collect())
}

/// Returns true when a working `git` binary is on `PATH`.
pub fn is_git_available() -> bool {
    run_command_with_timeout(
        Command::new("git").arg("--version").stdin(Stdio::null()),
        DEFAULT_TIMEOUT,
    )
    .is_ok_and(|o| o.status.success())
}

/// Makes `path` absolute without touching the file system.
pub(crate) fn absolute(path: &Path) -> Result<PathBuf> {
    Ok(std::path::absolute(path)?)
}

/// Returns the full SHA of `HEAD`, or `None` for a repository without commits.
pub(crate) fn head_sha(dir: &Path) -> Result<Option<String>> {
    let out = Git::new(dir, ["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
        .allow_exit(1)
        .run()?;
    Ok((out.code == 0).then(|| out.text()))
}

/// The full SHA of the commit that `rev` (a branch, tag or commit) names, or `None`.
pub fn commit_of(dir: &Path, rev: &str) -> Result<Option<String>> {
    let rev = format!("{rev}^{{commit}}");
    let out = Git::new(
        dir,
        ["rev-parse", "--verify", "--quiet", "--end-of-options"],
    )
    .arg(rev)
    .allow_exit(1)
    .run()?;
    Ok((out.code == 0).then(|| out.text()))
}

/// The full name of the ref that `rev` names, such as `refs/heads/main`; `None` for a commit,
/// a detached `HEAD` and a name that several refs have.
pub fn full_ref(dir: &Path, rev: &str) -> Result<Option<String>> {
    let out = Git::new(
        dir,
        ["rev-parse", "--verify", "--quiet", "--symbolic-full-name"],
    )
    .args(&["--end-of-options", rev])
    .allow_exit(1)
    .run()?;
    let name = out.text();
    Ok((out.code == 0 && name.starts_with("refs/")).then_some(name))
}

/// Whether the history of `of` holds the commit `rev`. False when one of them is not there.
pub fn is_in_history(dir: &Path, rev: &str, of: &str) -> Result<bool> {
    let (Some(rev), Some(of)) = (commit_of(dir, rev)?, commit_of(dir, of)?) else {
        return Ok(false);
    };
    let out = Git::new(dir, ["merge-base", "--is-ancestor", &rev, &of])
        .allow_exit(1)
        .run()?;
    Ok(out.code == 0)
}

/// The branch checked out in `dir`; `None` on a detached `HEAD`.
///
/// Read as the full ref: a tag of the branch's name makes git's short form `heads/name`.
pub fn head_branch(dir: &Path) -> Result<Option<String>> {
    let out = Git::new(dir, ["symbolic-ref", "--quiet", "HEAD"])
        .allow_exit(1)
        .run()?;
    let head = out.text();
    Ok((out.code == 0).then(|| {
        head.strip_prefix("refs/heads/")
            .unwrap_or(&head)
            .to_string()
    }))
}

/// The tree `HEAD` points at, or `None` for a repository without commits.
pub(crate) fn head_tree(dir: &Path) -> Result<Option<String>> {
    let out = Git::new(dir, ["rev-parse", "--verify", "--quiet", "HEAD^{tree}"])
        .allow_exit(1)
        .run()?;
    Ok((out.code == 0).then(|| out.text()))
}

/// What the index holds: mode, blob, stage and path of every entry.
pub(crate) fn index_entries(dir: &Path) -> Result<Vec<u8>> {
    Ok(Git::new(dir, ["ls-files", "--stage", "-z"]).run()?.stdout)
}

/// Returns the id of the empty tree for the repository's hash algorithm.
pub(crate) fn empty_tree(dir: &Path) -> Result<String> {
    Ok(Git::new(dir, ["hash-object", "-t", "tree", "--stdin"])
        .stdin(Vec::new())
        .run()?
        .text())
}

/// The tree-ish that represents "HEAD" for diffs: `HEAD`, or the empty tree when unborn.
pub(crate) fn diff_base(dir: &Path) -> Result<String> {
    match head_sha(dir)? {
        Some(_) => Ok("HEAD".to_string()),
        None => empty_tree(dir),
    }
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A throwaway index file that lives next to the real one and is deleted on drop.
///
/// Using it via `GIT_INDEX_FILE` lets us stage and write trees without ever touching the
/// user's real index.
pub(crate) struct TempIndex {
    path: PathBuf,
    real: PathBuf,
    /// When the real index was copied, to put the copy back with the same time.
    real_modified: Option<SystemTime>,
}

impl TempIndex {
    /// Creates a temporary index. With `seed`, it starts as a copy of the real index so that
    /// git's stat cache keeps `git add -A` fast; otherwise it starts empty.
    pub fn new(dir: &Path, seed: bool) -> Result<Self> {
        let rel = Git::new(dir, ["rev-parse", "--git-path", "index"])
            .run()?
            .text();
        let real = absolute(&dir.join(rel))?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let name = format!(
            "perihelion-index-{}-{}-{}",
            std::process::id(),
            nanos,
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let path = real.with_file_name(name);
        // Create the guard first so that a failed copy still cleans up after itself.
        let real_modified = fs::metadata(&real).and_then(|m| m.modified()).ok();
        let idx = Self {
            path,
            real,
            real_modified,
        };
        if seed && idx.real.is_file() {
            fs::copy(&idx.real, &idx.path)?;
        }
        Ok(idx)
    }

    /// Puts the real index back as it was when this seeded copy was taken, unless it no
    /// longer holds `left` because someone staged meanwhile, or `HEAD` no longer has `tree`
    /// because someone committed: the old index would then stage the reverse of that commit.
    /// Works under git's own lock, so no git command writes it meanwhile or reads half of it.
    pub fn restore(&self, dir: &Path, left: &[u8], tree: Option<&str>) -> Result<()> {
        let mut lock = self.real.clone().into_os_string();
        lock.push(".lock");
        let lock = PathBuf::from(lock);
        let file = fs::File::options()
            .write(true)
            .create_new(true)
            .open(&lock)?;
        let replaced = (|| -> Result<bool> {
            let mut file = file;
            if head_tree(dir)?.as_deref() != tree || index_entries(dir)? != left {
                log::warn!("the repository changed during the commit; leaving the index as it is");
                return Ok(false);
            }
            if !self.path.is_file() {
                // There was no index yet.
                fs::remove_file(&self.real)?;
                return Ok(false);
            }
            io::copy(&mut fs::File::open(&self.path)?, &mut file)?;
            // git rechecks files no older than the index, so keep its old time.
            if let Some(modified) = self.real_modified {
                file.set_modified(modified)?;
            }
            file.sync_all()?;
            drop(file);
            fs::rename(&lock, &self.real)?;
            Ok(true)
        })();
        // Once renamed, a lock at that path is somebody else's.
        if !matches!(replaced, Ok(true)) {
            let _ = fs::remove_file(&lock);
        }
        replaced.map(drop)
    }

    /// A git invocation that uses this index.
    pub fn git<'a, I, S>(&self, dir: &'a Path, args: I) -> Git<'a>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        Git::new(dir, args).env("GIT_INDEX_FILE", &self.path)
    }
}

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Writes a tree object that mirrors the current work tree (tracked, modified and untracked
/// files, honouring ignore rules) and returns its id. The real index is never modified.
pub(crate) fn snapshot_tree(dir: &Path) -> Result<String> {
    let idx = TempIndex::new(dir, true)?;
    if let Err(error) = idx.git(dir, ["add", "-A"]).config(PINS_ONLY).run() {
        add_around_broken_submodules(dir, &idx, error)?;
    }
    Ok(idx.git(dir, ["write-tree"]).run()?.text())
}

/// Only the commit a submodule is at gets staged, but Git runs `status` in it all the same, which
/// fails when a submodule inside it is broken. That `status` inherits this setting, and then does
/// not look inside, unless the submodule sets `ignore` for the one in it.
const PINS_ONLY: &str = "diff.ignoreSubmodules=dirty";

/// Whether the `status` that `add` runs in the submodule at `dir` goes well.
fn status_works(dir: &Path) -> bool {
    Git::new(dir, ["status", "--porcelain=2", "-uno"])
        .config(PINS_ONLY)
        .run()
        .is_ok()
}

/// A submodule whose `.git` leads nowhere, or in which `status` fails, stops `add -A`. Adds
/// everything else, so that its pin stays as it is staged; fails with `error` when no submodule
/// is broken.
fn add_around_broken_submodules(dir: &Path, idx: &TempIndex, error: Error) -> Result<()> {
    let root = crate::Repo::discover(dir)?.root().to_path_buf();
    let listed = idx.git(&root, ["ls-files", "-s", "-z"]).run()?.stdout;
    let broken: Vec<String> = crate::submodules::gitlinks_in(&root, &listed)?
        .into_iter()
        .filter(|slot| slot.join(".git").symlink_metadata().is_ok())
        .filter(|slot| !crate::submodules::is_checkout_root(slot) || !status_works(slot))
        .filter_map(|slot| {
            let below = slot.strip_prefix(&root).ok()?.to_str()?;
            Some(format!(":(top,exclude,literal){below}"))
        })
        .collect();
    if broken.is_empty() {
        return Err(error);
    }
    let mut add = idx
        .git(&root, ["add", "-A", "--", ":/"])
        .config(PINS_ONLY)
        .env("GIT_LITERAL_PATHSPECS", "0");
    for path in broken {
        add = add.arg(path);
    }
    add.run()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn names_the_ignored_paths_only() {
        let dir = tempfile::tempdir().unwrap();
        let none = std::collections::HashSet::new();
        let names = ["build".to_string(), "a.txt".into(), ":(top)x".into()];
        assert_eq!(
            super::ignored_paths(dir.path(), &names),
            none,
            "not a checkout"
        );
        super::Git::new(dir.path(), ["init", "-q"]).run().unwrap();
        std::fs::write(dir.path().join(".gitignore"), "build\n").unwrap();
        std::fs::create_dir(dir.path().join("build")).unwrap();
        assert_eq!(
            super::ignored_paths(dir.path(), &names),
            std::collections::HashSet::from(["build".to_string()])
        );
        assert_eq!(super::ignored_paths(dir.path(), &names[1..]), none);
    }

    use super::*;

    #[test]
    fn inherited_parameters_do_not_turn_hooks_on_again() {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| Git::new(dir.path(), args.iter().copied()).run().unwrap();
        run(&["init", "-q"]);
        // A name that needs the quoting.
        for (key, value) in [("event", "post-checkout"), ("command", "true")] {
            run(&["config", &format!("hook.it's!.{key}"), value]);
        }
        // As a `git -c` around the app leaves them.
        let inherited = "'core.hooksPath'='.githooks' 'user.name'='Kept' \
                         'hook.it'\\''s'\\!'.enabled'='true'";
        let read = |key: &str| {
            let configured = crate::push_hooks::configured_hooks(dir.path()).unwrap();
            Git::new(dir.path(), ["config", "--get", key])
                .env(PARAMETERS, inherited)
                .without_hooks(configured)
                .run()
                .unwrap()
                .text()
        };
        assert_eq!(read("core.hooksPath"), "/dev/null");
        assert_eq!(read("hook.it's!.enabled"), "false");
        assert_eq!(read("user.name"), "Kept");
    }

    #[test]
    fn timeout_kills_long_running_child() {
        let started = Instant::now();
        let err =
            run_command_with_timeout(Command::new("sleep").arg("10"), Duration::from_millis(100))
                .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn captures_output_of_fast_child() {
        let out = run_command_with_timeout(
            Command::new("sh").args(["-c", "echo out; echo err >&2"]),
            Duration::from_secs(10),
        )
        .unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout, b"out\n");
        assert_eq!(out.stderr, b"err\n");
    }

    #[test]
    fn keeping_the_tail_drops_the_start() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "head -c 1000000 /dev/zero; printf 'the end'"])
            .stdin(Stdio::null());
        let out = run_keeping_tail(&mut cmd, Duration::from_secs(10), 100).unwrap();
        assert_eq!(out.stdout.len(), 100);
        assert!(out.stdout.ends_with(b"\0the end"));
    }

    #[test]
    fn output_past_the_limit_is_dropped_without_blocking_the_child() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "head -c 1000000 /dev/zero"])
            .stdin(Stdio::null());
        let out = run_with_input(&mut cmd, None, Duration::from_secs(10), 100).unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout.len(), 101);
    }
}
