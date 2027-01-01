//! Whether work on this computer is stalling for memory, CPU or disk, as T3
//! Code's server grades it. Busy is not stalling.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use jiff::ZonedDateTime;
use perihelion_acp::processes::{Process, footprint, processes_with_self};
use perihelion_core::ThreadId;
use serde::{Deserialize, Serialize};

use crate::Engine;

/// Most actionable first: memory and disk failures end turns, overload only
/// slows them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum PressureKind {
    Memory,
    Disk,
    Io,
    Cpu,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum PressureLevel {
    #[default]
    None,
    Elevated,
    Severe,
}

use PressureKind::{Cpu, Disk, Io, Memory};
use PressureLevel::{Elevated, Severe};

const KINDS: [PressureKind; 4] = [Memory, Disk, Cpu, Io];

/// One reading of the computer. `None` is what the system does not say.
#[derive(Debug, Clone, Default)]
pub struct PressureSample {
    /// Linux PSI avg10 percentages.
    pub memory_some: Option<f64>,
    pub memory_full: Option<f64>,
    /// Linux MemAvailable / MemTotal.
    pub memory_available_share: Option<f64>,
    /// macOS `kern.memorystatus_vm_pressure_level`: 1 normal, 2 warning, 4
    /// critical.
    pub darwin_memory_level: Option<u32>,
    /// Linux PSI avg60 percentages.
    pub cpu_some: Option<f64>,
    pub io_full: Option<f64>,
    /// One-minute load average per CPU, where PSI is missing.
    pub load_per_cpu: Option<f64>,
    /// Ticks since the computer started: idle and all.
    pub cpu_ticks: Option<(u64, u64)>,
    pub cpus: usize,
    pub memory_total: Option<u64>,
    pub memory_available: Option<u64>,
    /// Free and total bytes of the volume with the least free.
    pub disk: Option<(u64, u64)>,
}

/// What the agents use, read only while a warning needs it.
#[derive(Debug, Clone, Default)]
pub struct PressureUsage {
    /// Perihelion and everything below it.
    pub app_bytes: u64,
    pub agents: Vec<HeavyAgent>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HeavyAgent {
    pub thread: ThreadId,
    pub memory_bytes: u64,
    /// CPU cores in use, coarsely rounded.
    pub cpu_cores: f64,
}

/// macOS counts local agents in the app's memory total.
#[derive(Debug, Clone, PartialEq)]
pub struct MacMemory {
    pub since: i64,
    pub agent_bytes: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct HostPressure {
    pub memory: PressureLevel,
    pub cpu: PressureLevel,
    pub io: PressureLevel,
    pub disk: PressureLevel,
    pub disk_free_bytes: Option<u64>,
    /// The largest agents by the resource under pressure.
    pub heaviest: Vec<HeavyAgent>,
    /// Set only on macOS, while memory is not calm; `Some(None)` while the app
    /// is below the alert threshold.
    pub mac_memory: Option<Option<MacMemory>>,
    /// When each severe kind became severe: a new time is a new episode.
    pub severe_since: BTreeMap<PressureKind, i64>,
    /// The share of all CPUs in use since the sample before.
    pub cpu_used: Option<f64>,
    pub cpus: usize,
    pub memory_total: Option<u64>,
    pub memory_available: Option<u64>,
    /// Free and total bytes.
    pub disk_space: Option<(u64, u64)>,
}

impl HostPressure {
    pub fn level(&self, kind: PressureKind) -> PressureLevel {
        match kind {
            Memory => self.memory,
            Cpu => self.cpu,
            Io => self.io,
            Disk => self.disk,
        }
    }

    /// macOS warns before critical pressure can suspend the whole app.
    pub fn warning_kinds(&self) -> Vec<PressureKind> {
        KINDS
            .into_iter()
            .filter(|kind| {
                let level = self.level(*kind);
                match (&self.mac_memory, kind) {
                    (Some(None), Memory) => false,
                    (Some(Some(_)), Memory) => level >= Elevated,
                    _ => level == Severe,
                }
            })
            .collect()
    }

    /// Whether agents are ranked by memory rather than CPU cores.
    pub fn ranks_by_memory(&self) -> bool {
        matches!(self.mac_memory, Some(Some(_))) || self.cpu <= self.memory
    }

    /// The chat's agent when it is among the heaviest during a warning.
    pub fn culprit(&self, thread: &ThreadId) -> Option<&HeavyAgent> {
        if !matches!(self.mac_memory, Some(Some(_))) && self.memory != Severe && self.cpu != Severe
        {
            return None;
        }
        self.heaviest.iter().find(|agent| agent.thread == *thread)
    }

    fn episode(&self, kind: PressureKind) -> Option<i64> {
        match &self.mac_memory {
            Some(Some(memory)) if kind == Memory => Some(memory.since),
            _ => self.severe_since.get(&kind).copied(),
        }
    }
}

// A level is left only well below where it was entered, so it does not flicker.
const EXIT_RATIO: f64 = 0.4;
const SATURATED_CPU_IDLE: f64 = 0.1;
const SHORT_MEMORY_SHARE: f64 = 0.1;
const GIB: u64 = 1024 * 1024 * 1024;
const MAC_MEMORY_WARNING_BYTES: u64 = 8 * GIB;
const EPISODE_GAP_MS: i64 = 30_000;
const MAX_UNREAD_SAMPLES: u32 = 6;
const HEAVIEST_AGENTS: usize = 3;
// Below a quarter core is idle noise, not CPU overload.
const MIN_CPU_CORES: f64 = 0.25;

fn grade(previous: PressureLevel, value: Option<f64>, elevated: f64, severe: f64) -> PressureLevel {
    let Some(value) = value else {
        return PressureLevel::None;
    };
    let holds = |level, threshold: f64| {
        let held = if previous >= level { EXIT_RATIO } else { 1.0 };
        value >= threshold * held
    };
    if holds(Severe, severe) {
        Severe
    } else if holds(Elevated, elevated) {
        Elevated
    } else {
        PressureLevel::None
    }
}

/// Waiting work counts as CPU overload only while the CPUs are nearly all busy.
fn while_cpus_busy(previous: PressureLevel, level: PressureLevel, idle: f64) -> PressureLevel {
    let busy = |at| {
        let held = if previous >= at { EXIT_RATIO } else { 1.0 };
        idle < SATURATED_CPU_IDLE / held
    };
    if level == Severe && busy(Severe) {
        Severe
    } else if level != PressureLevel::None && busy(Elevated) {
        Elevated
    } else {
        PressureLevel::None
    }
}

fn disk_level(previous: PressureLevel, free: u64, total: u64) -> PressureLevel {
    let below = |level, limit: u64| {
        let held = if previous >= level { 1.25 } else { 1.0 };
        (free as f64) < limit as f64 * held
    };
    if below(Severe, (5 * GIB).min(total / 20)) {
        Severe
    } else if below(Elevated, (20 * GIB).min(total / 20 * 3)) {
        Elevated
    } else {
        PressureLevel::None
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Levels {
    memory: PressureLevel,
    cpu: PressureLevel,
    io: PressureLevel,
    disk: PressureLevel,
}

/// An unreadable kind keeps its level.
fn next_levels(previous: Levels, sample: &PressureSample, idle: Option<f64>) -> Levels {
    let memory_read = sample.memory_some.is_some()
        || sample.memory_full.is_some()
        || sample.darwin_memory_level.is_some();
    // No hysteresis: a raised memory level must not hold this gate open.
    let host_memory_counts = sample
        .memory_available_share
        .is_none_or(|share| share < SHORT_MEMORY_SHARE);
    let memory = if memory_read {
        let host = |value, elevated, severe| match host_memory_counts {
            true => grade(previous.memory, value, elevated, severe),
            false => PressureLevel::None,
        };
        let darwin = match sample.darwin_memory_level {
            Some(4..) => Severe,
            Some(2..) => Elevated,
            _ => PressureLevel::None,
        };
        host(sample.memory_some, 10.0, f64::INFINITY)
            .max(host(sample.memory_full, 2.0, 10.0))
            .max(darwin)
    } else {
        previous.memory
    };
    let cpu = match (sample.cpu_some, sample.load_per_cpu, idle) {
        (Some(some), _, idle) => {
            let level = grade(previous.cpu, Some(some), 25.0, 60.0);
            idle.map_or(level, |idle| while_cpus_busy(previous.cpu, level, idle))
        }
        (None, Some(load), Some(idle)) => while_cpus_busy(
            previous.cpu,
            grade(previous.cpu, Some(load), 1.5, 3.0),
            idle,
        ),
        _ => previous.cpu,
    };
    let io = match sample.io_full {
        Some(full) => grade(previous.io, Some(full), 10.0, 30.0),
        None => previous.io,
    };
    let disk = match sample.disk {
        Some((free, total)) => disk_level(previous.disk, free, total),
        None => previous.disk,
    };
    Levels {
        memory,
        cpu,
        io,
        disk,
    }
}

/// Up to about an eighth coarser, so ordinary growth does not change the
/// figure with every sample.
fn round_coarsely(bytes: u64) -> u64 {
    if bytes == 0 {
        return 0;
    }
    let step = 1u64 << bytes.ilog2().saturating_sub(3).max(20);
    bytes.div_ceil(step) * step
}

/// Half a core below two cores, whole cores above.
fn round_cores(cores: f64) -> f64 {
    if cores < MIN_CPU_CORES {
        0.0
    } else if cores < 2.0 {
        (cores * 2.0).round() / 2.0
    } else {
        cores.round()
    }
}

/// Ranked by exact size: rounding first could drop the largest.
fn heaviest(mut agents: Vec<HeavyAgent>, by_memory: bool) -> Vec<HeavyAgent> {
    if by_memory {
        agents.retain(|agent| agent.memory_bytes > 0);
        agents.sort_by_key(|agent| std::cmp::Reverse(agent.memory_bytes));
    } else {
        agents.retain(|agent| agent.cpu_cores >= MIN_CPU_CORES);
        agents.sort_by(|a, b| b.cpu_cores.total_cmp(&a.cpu_cores));
    }
    agents.truncate(HEAVIEST_AGENTS);
    for agent in &mut agents {
        agent.memory_bytes = round_coarsely(agent.memory_bytes);
        agent.cpu_cores = round_cores(agent.cpu_cores);
    }
    agents
}

/// What is carried from one sample to the next.
#[derive(Debug, Default)]
pub struct PressureMonitor {
    levels: Levels,
    ticks: Option<(u64, u64)>,
    unread: [u32; 4],
    sampled_at: Option<i64>,
    severe_since: BTreeMap<PressureKind, i64>,
    /// Since when, last seen, and whether memory was critical.
    mac_warning: Option<(i64, i64, bool)>,
}

impl PressureMonitor {
    /// Grades `sample`. `usage` is read only while a warning needs it.
    pub fn observe(
        &mut self,
        sample: &PressureSample,
        now: i64,
        usage: impl FnOnce() -> PressureUsage,
    ) -> HostPressure {
        let idle = match (self.ticks, sample.cpu_ticks) {
            (Some((idle, all)), Some((now_idle, now_all))) if now_all > all => {
                Some(now_idle.saturating_sub(idle) as f64 / (now_all - all) as f64)
            }
            _ => None,
        };
        self.ticks = sample.cpu_ticks;
        let previous = self.levels;
        let mut next = next_levels(previous, sample, idle);
        // A source that stopped answering must not leave a warning up.
        let read = [
            sample.memory_some.is_some()
                || sample.memory_full.is_some()
                || sample.darwin_memory_level.is_some(),
            sample.cpu_some.is_some() || (sample.load_per_cpu.is_some() && idle.is_some()),
            sample.io_full.is_some(),
            sample.disk.is_some(),
        ];
        for (unread, read) in self.unread.iter_mut().zip(read) {
            *unread = if read { 0 } else { *unread + 1 };
        }
        let [memory, cpu, io, disk] = self.unread.map(|count| count >= MAX_UNREAD_SAMPLES);
        for (stale, level) in [
            (memory, &mut next.memory),
            (cpu, &mut next.cpu),
            (io, &mut next.io),
            (disk, &mut next.disk),
        ] {
            if stale {
                *level = PressureLevel::None;
            }
        }
        self.levels = next;
        // After a gap a problem may have cleared and returned.
        let unwatched = self
            .sampled_at
            .replace(now)
            .is_none_or(|before| now - before > EPISODE_GAP_MS);
        let mut pressure = HostPressure {
            memory: next.memory,
            cpu: next.cpu,
            io: next.io,
            disk: next.disk,
            cpu_used: idle.map(|idle| (1.0 - idle).clamp(0.0, 1.0)),
            cpus: sample.cpus,
            memory_total: sample.memory_total,
            memory_available: sample.memory_available,
            disk_space: sample.disk,
            ..Default::default()
        };
        self.severe_since = KINDS
            .into_iter()
            .filter(|kind| pressure.level(*kind) == Severe)
            .map(|kind| {
                let since = self.severe_since.get(&kind).filter(|_| !unwatched);
                (kind, since.copied().unwrap_or(now))
            })
            .collect();
        pressure.severe_since.clone_from(&self.severe_since);
        if next.disk != PressureLevel::None {
            pressure.disk_free_bytes = sample.disk.map(|(free, _)| round_coarsely(free));
        }
        let mac = sample.darwin_memory_level.is_some() && next.memory != PressureLevel::None;
        // One normal poll can be a blip. Two clear the dismissal even inside
        // the episode gap.
        if previous.memory == PressureLevel::None && next.memory == PressureLevel::None {
            self.mac_warning = None;
        }
        if next.memory == PressureLevel::None && next.cpu == PressureLevel::None {
            return pressure;
        }
        let usage = usage();
        if mac {
            let over = usage.app_bytes > MAC_MEMORY_WARNING_BYTES;
            let memory = over.then(|| {
                let critical = next.memory == Severe;
                let since = match self.mac_warning {
                    Some((since, seen, was_critical))
                        if now - seen <= EPISODE_GAP_MS && (was_critical || !critical) =>
                    {
                        since
                    }
                    _ => now,
                };
                self.mac_warning = Some((since, now, critical));
                let bytes = usage.agents.iter().map(|a| a.memory_bytes).sum();
                MacMemory {
                    since,
                    agent_bytes: (!usage.agents.is_empty()).then(|| round_coarsely(bytes)),
                }
            });
            pressure.mac_memory = Some(memory);
        }
        // macOS only measures the agents' memory past the alert threshold.
        if !mac || matches!(pressure.mac_memory, Some(Some(_))) {
            pressure.heaviest = heaviest(usage.agents, pressure.ranks_by_memory());
        }
        pressure
    }
}

/// One warning of one kind, hidden.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PressureDismissal {
    pub kind: PressureKind,
    /// The episode's start.
    pub since: Option<i64>,
    /// When it may show again; `None` hides it until the episode ends.
    pub until: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PressureHide {
    UntilClear,
    Hour,
    Tomorrow,
}

const HOUR_MS: i64 = 60 * 60 * 1000;

/// 9:00 the next local day.
fn tomorrow_morning(now: &ZonedDateTime) -> i64 {
    now.date()
        .tomorrow()
        .and_then(|day| {
            day.at(9, 0, 0, 0)
                .to_zoned_datetime(now.time_zone().clone())
        })
        .map_or_else(
            |_| now.timestamp().as_millisecond() + 24 * HOUR_MS,
            |morning| morning.timestamp().as_millisecond(),
        )
}

/// The warning kinds not hidden. "Until it clears" covers one episode.
pub fn shown_pressure(
    dismissals: &[PressureDismissal],
    pressure: &HostPressure,
    now: i64,
) -> Vec<PressureKind> {
    let mut kinds = pressure.warning_kinds();
    kinds.retain(|kind| {
        !dismissals.iter().any(|dismissal| {
            dismissal.kind == *kind
                && match dismissal.until {
                    None => dismissal.since == pressure.episode(*kind),
                    Some(until) => now < until,
                }
        })
    });
    kinds
}

/// Hides the kinds the notice displayed, and drops hides that have expired.
pub fn hide_pressure(
    dismissals: &[PressureDismissal],
    pressure: &HostPressure,
    kinds: &[PressureKind],
    hide: PressureHide,
    now: &ZonedDateTime,
) -> Vec<PressureDismissal> {
    let now_ms = now.timestamp().as_millisecond();
    let mut kept: Vec<PressureDismissal> = dismissals
        .iter()
        .filter(|d| !kinds.contains(&d.kind) && d.until.is_none_or(|until| now_ms < until))
        .cloned()
        .collect();
    kept.extend(kinds.iter().map(|&kind| {
        let since = pressure.episode(kind);
        let until = match hide {
            PressureHide::Tomorrow => Some(tomorrow_morning(now)),
            PressureHide::Hour => Some(now_ms + HOUR_MS),
            PressureHide::UntilClear => since.is_none().then_some(now_ms + HOUR_MS),
        };
        PressureDismissal { kind, since, until }
    }));
    kept
}

/// Memory as the system charges it to the process.
fn memory_of(process: &Process) -> u64 {
    footprint(process.pid).unwrap_or(process.memory_bytes)
}

/// What each chat's agent uses, with everything it started.
fn usage_of(processes: &[Process], roots: &[(u32, ThreadId)]) -> PressureUsage {
    let roots: HashMap<u32, &ThreadId> = roots.iter().map(|(pid, id)| (*pid, id)).collect();
    let parents: HashMap<u32, u32> = processes.iter().map(|p| (p.pid, p.parent)).collect();
    let mut usage = PressureUsage::default();
    for process in processes {
        let memory = memory_of(process);
        usage.app_bytes += memory;
        let mut pid = process.pid;
        // Bounded, so a cycle from a reused number cannot hang.
        let owner = (0..=parents.len()).find_map(|_| {
            let found = roots.get(&pid).copied();
            if found.is_none() {
                pid = parents.get(&pid).copied().unwrap_or(pid);
            }
            found
        });
        let Some(thread) = owner else {
            continue;
        };
        let cores = f64::from(process.cpu) / 100.0;
        match usage.agents.iter_mut().find(|a| a.thread == *thread) {
            Some(agent) => {
                agent.memory_bytes += memory;
                agent.cpu_cores += cores;
            }
            None => usage.agents.push(HeavyAgent {
                thread: thread.clone(),
                memory_bytes: memory,
                cpu_cores: cores,
            }),
        }
    }
    usage
}

const DISMISSALS: &str = "host-pressure-dismissals";

impl Engine {
    /// Reads the computer, with the disk that holds Perihelion's data and
    /// worktrees. Blocking.
    pub fn pressure_sample(&self) -> PressureSample {
        let data = self.data_dir();
        let disk = [data.to_path_buf(), data.join("worktrees")]
            .iter()
            .filter_map(|dir| disk_space(dir))
            .min_by_key(|(free, _)| *free);
        PressureSample {
            disk,
            ..system::sample()
        }
    }

    /// What the chats' agents use; `roots` are their processes. Blocking.
    pub fn agent_usage(&self, roots: &[(u32, ThreadId)]) -> PressureUsage {
        processes_with_self()
            .map(|processes| usage_of(&processes, roots))
            .unwrap_or_default()
    }

    pub fn pressure_dismissals(&self) -> Vec<PressureDismissal> {
        let saved = self.store().get_setting(DISMISSALS).ok().flatten();
        saved
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save_pressure_dismissals(&self, dismissals: &[PressureDismissal]) {
        let saved = serde_json::to_string(dismissals)
            .map_err(|error| error.to_string())
            .and_then(|text| {
                self.store()
                    .set_setting(DISMISSALS, &text)
                    .map_err(|error| error.to_string())
            });
        if let Err(error) = saved {
            log::warn!("couldn't save the hidden warnings: {error}");
        }
    }
}

/// The bytes still free for this user on the disk of `dir`. Reads the disk.
pub fn free_disk_space(dir: &Path) -> Option<u64> {
    disk_space(dir).map(|(free, _)| free)
}

#[cfg(unix)]
fn disk_space(dir: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt as _;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut info = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
    // SAFETY: a terminated path and a buffer of the size the call writes.
    let status = unsafe { libc::statvfs(path.as_ptr(), info.as_mut_ptr()) };
    // SAFETY: zeroed, and every field is a plain number.
    let info = (status == 0).then(|| unsafe { info.assume_init() })?;
    // The widths differ between systems.
    #[allow(clippy::unnecessary_cast)]
    let (free, all, unit) = (
        info.f_bavail as u64,
        info.f_blocks as u64,
        info.f_frsize as u64,
    );
    Some((free * unit, all * unit))
}

#[cfg(not(unix))]
fn disk_space(_dir: &Path) -> Option<(u64, u64)> {
    None
}

#[cfg(target_os = "macos")]
mod system {
    use super::PressureSample;

    fn sysctl<T: Default>(name: &std::ffi::CStr) -> Option<T> {
        let mut value = T::default();
        let mut len = std::mem::size_of::<T>();
        // SAFETY: the buffer is `len` bytes, and `T` is a plain number.
        let status = unsafe {
            libc::sysctlbyname(
                name.as_ptr(),
                std::ptr::from_mut(&mut value).cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        (status == 0).then_some(value)
    }

    #[allow(deprecated)]
    fn host() -> libc::mach_port_t {
        // SAFETY: takes nothing; the port is this computer's.
        unsafe { libc::mach_host_self() }
    }

    /// Idle and all CPU ticks since the computer started.
    #[allow(deprecated)]
    fn ticks() -> Option<(u64, u64)> {
        let mut info = [0 as libc::integer_t; libc::HOST_CPU_LOAD_INFO_COUNT as usize];
        let mut count = libc::HOST_CPU_LOAD_INFO_COUNT;
        // SAFETY: the buffer holds `count` numbers.
        let status = unsafe {
            libc::host_statistics(
                host(),
                libc::HOST_CPU_LOAD_INFO,
                info.as_mut_ptr(),
                &mut count,
            )
        };
        (status == 0).then(|| {
            let ticks = info.map(|tick| u64::from(tick as u32));
            (ticks[libc::CPU_STATE_IDLE as usize], ticks.iter().sum())
        })
    }

    fn available() -> Option<u64> {
        let mut info = std::mem::MaybeUninit::<libc::vm_statistics64>::zeroed();
        let mut count = libc::HOST_VM_INFO64_COUNT;
        // SAFETY: the buffer is the size that `count` says.
        let status = unsafe {
            libc::host_statistics64(
                host(),
                libc::HOST_VM_INFO64,
                info.as_mut_ptr().cast(),
                &mut count,
            )
        };
        // SAFETY: zeroed, and every field is a plain number.
        let info = (status == 0).then(|| unsafe { info.assume_init() })?;
        // SAFETY: takes a name and returns a number.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let pages = u64::from(info.free_count) + u64::from(info.inactive_count);
        Some(pages * u64::try_from(page).ok()?)
    }

    pub(super) fn sample() -> PressureSample {
        let cpus = std::thread::available_parallelism().map_or(1, usize::from);
        let mut load = [0.0_f64; 1];
        // SAFETY: room for the one value asked for.
        let read = unsafe { libc::getloadavg(load.as_mut_ptr(), 1) };
        PressureSample {
            darwin_memory_level: sysctl::<u32>(c"kern.memorystatus_vm_pressure_level"),
            load_per_cpu: (read == 1).then(|| load[0] / cpus as f64),
            cpu_ticks: ticks(),
            cpus,
            memory_total: sysctl::<u64>(c"hw.memsize"),
            memory_available: available(),
            ..Default::default()
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod system {
    use super::PressureSample;

    fn read(path: &str) -> String {
        std::fs::read_to_string(path).unwrap_or_default()
    }

    /// A PSI file's `some` or `full` average, in percent.
    fn psi(path: &str, kind: &str, window: &str) -> Option<f64> {
        let text = read(path);
        let line = text.lines().find(|line| line.starts_with(kind))?;
        line.split(' ')
            .find_map(|field| field.strip_prefix(window)?.strip_prefix('=')?.parse().ok())
    }

    pub(super) fn sample() -> PressureSample {
        let meminfo = read("/proc/meminfo");
        let bytes = |name: &str| {
            let line = meminfo.lines().find_map(|line| line.strip_prefix(name))?;
            let kb: u64 = line.split_whitespace().next()?.parse().ok()?;
            Some(kb * 1024)
        };
        let (total, available) = (bytes("MemTotal:"), bytes("MemAvailable:"));
        let stat = read("/proc/stat");
        let ticks = stat.lines().next().and_then(|line| {
            let ticks: Vec<u64> = line
                .split_whitespace()
                .skip(1)
                .take(8)
                .filter_map(|tick| tick.parse().ok())
                .collect();
            // Waiting for a disk is idle time too.
            Some((ticks.get(3)? + ticks.get(4)?, ticks.iter().sum()))
        });
        PressureSample {
            memory_some: psi("/proc/pressure/memory", "some", "avg10"),
            memory_full: psi("/proc/pressure/memory", "full", "avg10"),
            memory_available_share: total
                .zip(available)
                .filter(|(total, _)| *total > 0)
                .map(|(total, available)| available as f64 / total as f64),
            cpu_some: psi("/proc/pressure/cpu", "some", "avg60"),
            io_full: psi("/proc/pressure/io", "full", "avg60"),
            cpu_ticks: ticks,
            cpus: std::thread::available_parallelism().map_or(1, usize::from),
            memory_total: total,
            memory_available: available,
            ..Default::default()
        }
    }
}

#[cfg(not(unix))]
mod system {
    pub(super) fn sample() -> super::PressureSample {
        super::PressureSample::default()
    }
}

#[cfg(test)]
mod tests;
