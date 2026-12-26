//! Made-up readings: no test presses the computer it runs on.

use super::*;

const MIB: u64 = 1024 * 1024;

fn mac(level: u32) -> PressureSample {
    PressureSample {
        darwin_memory_level: Some(level),
        ..Default::default()
    }
}

fn agent(name: &str, memory_bytes: u64, cpu_cores: f64) -> HeavyAgent {
    HeavyAgent {
        thread: ThreadId::from(name.to_owned()),
        memory_bytes,
        cpu_cores,
    }
}

fn usage(app_bytes: u64) -> PressureUsage {
    PressureUsage {
        app_bytes,
        agents: vec![
            agent("a", GIB, 0.1),
            agent("b", 4 * GIB, 3.4),
            agent("c", 2 * GIB, 1.1),
            agent("d", 3 * GIB, 0.0),
        ],
    }
}

fn at(text: &str) -> ZonedDateTime {
    text.parse().unwrap()
}

#[test]
fn a_level_is_left_only_well_below_where_it_was_entered() {
    let mut level = PressureLevel::None;
    let mut step = |value| {
        level = grade(level, Some(value), 10.0, 30.0);
        level
    };
    assert_eq!(step(9.0), PressureLevel::None);
    assert_eq!(step(10.0), Elevated);
    assert_eq!(step(4.0), Elevated);
    assert_eq!(step(3.9), PressureLevel::None);
    assert_eq!(step(30.0), Severe);
    assert_eq!(step(12.0), Severe);
    assert_eq!(step(11.0), Elevated);

    // The smaller of a fixed size and a share of the volume.
    let none = PressureLevel::None;
    assert_eq!(disk_level(none, 4 * GIB, 1000 * GIB), Severe);
    assert_eq!(disk_level(none, 6 * GIB, 1000 * GIB), Elevated);
    assert_eq!(disk_level(Severe, 6 * GIB, 1000 * GIB), Severe);
    assert_eq!(disk_level(none, 21 * GIB, 1000 * GIB), none);
    assert_eq!(disk_level(Elevated, 21 * GIB, 1000 * GIB), Elevated);
    assert_eq!(disk_level(none, 4 * GIB, 40 * GIB), Elevated);
}

#[test]
fn load_is_an_overload_only_while_the_cpus_are_nearly_all_busy() {
    let mut monitor = PressureMonitor::default();
    let mut seen = |ticks, load| {
        let sample = PressureSample {
            load_per_cpu: Some(load),
            cpu_ticks: Some(ticks),
            ..Default::default()
        };
        monitor.observe(&sample, 0, PressureUsage::default).cpu
    };
    // Nothing to compare the first sample with.
    assert_eq!(seen((0, 0), 4.0), PressureLevel::None);
    assert_eq!(seen((50, 100), 4.0), PressureLevel::None);
    assert_eq!(seen((55, 200), 4.0), Severe);
    assert_eq!(seen((75, 300), 4.0), Severe);
}

#[test]
fn macos_warns_of_memory_only_past_the_apps_threshold() {
    let mut monitor = PressureMonitor::default();
    let calm = monitor.observe(&mac(1), 0, || panic!("nothing to attribute"));
    assert_eq!(calm.warning_kinds(), []);

    let small = monitor.observe(&mac(4), 5_000, || usage(GIB));
    assert_eq!(small.memory, Severe);
    assert_eq!(small.mac_memory, Some(None));
    assert_eq!(small.warning_kinds(), []);
    assert!(small.heaviest.is_empty());

    let warned = monitor.observe(&mac(2), 10_000, || usage(9 * GIB));
    assert_eq!(warned.warning_kinds(), [Memory]);
    let memory = warned.mac_memory.clone().flatten().unwrap();
    assert_eq!((memory.since, memory.agent_bytes), (10_000, Some(10 * GIB)));
    let names: Vec<_> = warned.heaviest.iter().map(|a| a.thread.as_str()).collect();
    assert_eq!(names, ["b", "d", "c"]);
    assert!(warned.culprit(&ThreadId::from("b".to_owned())).is_some());
    assert!(warned.culprit(&ThreadId::from("a".to_owned())).is_none());

    // The same episode goes on, and turning critical starts another.
    let on = monitor.observe(&mac(2), 15_000, || usage(9 * GIB));
    assert_eq!(on.mac_memory.flatten().unwrap().since, 10_000);
    let worse = monitor.observe(&mac(4), 20_000, || usage(9 * GIB));
    assert_eq!(worse.mac_memory.flatten().unwrap().since, 20_000);
}

#[test]
fn an_overloaded_computer_ranks_agents_by_cores() {
    let mut monitor = PressureMonitor::default();
    let sample = |idle, all| PressureSample {
        cpu_some: Some(80.0),
        cpu_ticks: Some((idle, all)),
        ..Default::default()
    };
    monitor.observe(&sample(0, 0), 0, || usage(0));
    let pressure = monitor.observe(&sample(1, 100), 5_000, || usage(0));
    assert_eq!(pressure.warning_kinds(), [Cpu]);
    let cores: Vec<_> = pressure.heaviest.iter().map(|a| a.cpu_cores).collect();
    // A tenth of a core is noise.
    assert_eq!(cores, [3.0, 1.0]);
    assert!(!pressure.ranks_by_memory());
}

#[test]
fn a_hidden_warning_returns_with_its_time_or_its_next_episode() {
    let mut monitor = PressureMonitor::default();
    let full = |free| PressureSample {
        disk: Some((free, 1000 * GIB)),
        ..Default::default()
    };
    let mut disk = |free, now| monitor.observe(&full(free), now, PressureUsage::default);
    let first = disk(GIB, 1_000);
    assert_eq!(first.warning_kinds(), [Disk]);
    assert_eq!(first.disk_free_bytes, Some(GIB));
    let noon = at("2026-03-28T23:30:00+01:00[Europe/Berlin]");
    let now = noon.timestamp().as_millisecond();

    let hidden = hide_pressure(&[], &first, &[Disk], PressureHide::UntilClear, &noon);
    assert!(shown_pressure(&hidden, &first, now + 100 * HOUR_MS).is_empty());
    let later = disk(GIB, 6_000);
    assert!(shown_pressure(&hidden, &later, now).is_empty());
    disk(500 * GIB, 11_000);
    let again = disk(GIB, 16_000);
    assert_eq!(shown_pressure(&hidden, &again, now), [Disk]);
    // A gap nobody watched is a new episode too.
    let gap = disk(GIB, 16_000 + EPISODE_GAP_MS + 1);
    assert_ne!(gap.severe_since, again.severe_since);

    let hour = hide_pressure(&hidden, &again, &[Disk], PressureHide::Hour, &noon);
    assert_eq!(hour.len(), 1);
    assert!(shown_pressure(&hour, &again, now + HOUR_MS - 1).is_empty());
    assert_eq!(shown_pressure(&hour, &again, now + HOUR_MS), [Disk]);

    let tomorrow = hide_pressure(&[], &again, &[Disk], PressureHide::Tomorrow, &noon);
    let nine = at("2026-03-29T09:00:00+02:00[Europe/Berlin]");
    assert_eq!(tomorrow[0].until, Some(nine.timestamp().as_millisecond()));
}

#[test]
fn an_agent_is_charged_with_everything_it_started() {
    let process = |pid, parent, memory_bytes| Process {
        // No such process, so the footprint is not read from this computer.
        pid: u32::MAX - pid,
        parent: u32::MAX - parent,
        name: String::new(),
        cpu: 50.0,
        memory_bytes,
        age_secs: 0,
        cpu_secs: 0.0,
        started: String::new(),
        owner: None,
    };
    let processes = [
        process(1, 0, 5 * MIB),
        process(2, 1, 10 * MIB),
        process(3, 2, 20 * MIB),
    ];
    let chat = ThreadId::from("chat".to_owned());
    let usage = usage_of(&processes, &[(u32::MAX - 2, chat.clone())]);
    assert_eq!(usage.app_bytes, 35 * MIB);
    assert_eq!(
        usage.agents,
        [HeavyAgent {
            thread: chat,
            memory_bytes: 30 * MIB,
            cpu_cores: 1.0,
        }]
    );
}

#[test]
fn this_computer_can_be_read() {
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(data.path()).unwrap();
    let sample = engine.pressure_sample();
    assert!(sample.disk.is_some_and(|(free, all)| free <= all));
    assert!(sample.cpu_ticks.is_some() && sample.cpus > 0);
    assert!(sample.memory_available <= sample.memory_total);
}
