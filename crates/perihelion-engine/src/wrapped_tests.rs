use perihelion_core::{
    Item, ItemId, ItemKind, ItemStatus, ProviderSession, ProviderSessionId, Run, RunId, RunStatus,
};
use perihelion_store::{WrappedRows, WrappedRun, WrappedSession};

use super::*;
use crate::threads::Isolation;
use crate::usage::{ModelPrice, Tokens};
use crate::wrapped_story::{Chart, SlideId, hour_label, wrapped_slides};

fn at(time: &str) -> i64 {
    time.parse::<Timestamp>().unwrap().as_millisecond()
}

fn sent(thread: &str, time: i64, model: &str) -> Sent {
    let model = model_of("claude-code", model);
    Sent {
        thread: thread.to_owned(),
        at: time,
        typed: true,
        family: model.as_ref().map_or(Family::Other, |m| m.family),
        model,
    }
}

fn utc(history: &History) -> WrappedReport {
    build(history, TimeZone::UTC)
}

/// `per_day` prompts a minute apart from 10:00 on each of `days` days of November.
fn month(thread: &str, days: std::ops::Range<u32>, per_day: u32, model: &str) -> Vec<Sent> {
    days.flat_map(|day| {
        (0..per_day).map(move |n| {
            let time = at(&format!("2026-11-{day:02}T10:00:00Z")) + i64::from(n) * 60_000;
            sent(thread, time, model)
        })
    })
    .collect()
}

#[test]
fn public_models_are_named_and_private_ones_are_not() {
    let name = |driver, id| model_of(driver, id).map(|m| (m.name, m.family));
    let named = |name: &str, family| Some((name.to_owned(), family));
    assert_eq!(
        name("claude-code", "claude-opus-5-5[1m]"),
        named("Opus 5.5", Family::Claude)
    );
    assert_eq!(
        name("claude-code", "claude-sonnet-4-5-20250929"),
        named("Sonnet 4.5", Family::Claude)
    );
    assert_eq!(name("claude-code", "opus"), named("Opus", Family::Claude));
    assert_eq!(
        name("codex", "gpt-6.1-sol"),
        named("GPT-6.1 Sol", Family::Codex)
    );
    assert_eq!(
        name("antigravity", "gemini-4-neon"),
        named("Gemini 4 Neon", Family::Gemini)
    );
    assert_eq!(name("kiro", "secret-preview"), named("Kiro", Family::Kiro));
    assert_eq!(name("claude-code", "default"), None);
    assert_eq!(name("codex", "gpt-99-internal"), None);
}

#[test]
fn a_day_starts_at_six_and_quick_messages_count_once() {
    let mut prompts = month("a", 1..11, 3, "claude-opus-5-5");
    // Before six belongs to the evening before.
    prompts.push(sent("a", at("2026-11-11T05:59:00Z"), "claude-opus-5-5"));
    // Before six on the first of January stays there.
    prompts.insert(0, sent("b", at("2026-01-01T02:00:00Z"), "claude-opus-5-5"));
    let last = prompts.last().unwrap().at;
    prompts.push(sent("a", last + 1_000, "claude-opus-5-5"));
    let mut command = sent("a", last + 60_000, "claude-opus-5-5");
    command.typed = false;
    prompts.push(command);
    let report = utc(&History {
        prompts,
        ..Default::default()
    });
    assert_eq!(report.prompts, 32);
    assert_eq!(report.since, Some(Date::constant(2026, 1, 1)));
    assert_eq!(report.daily.len(), 11);
    assert_eq!(report.daily[10], (Date::constant(2026, 11, 10), 4));
}

#[test]
fn an_empty_year_and_a_thin_one_have_little_to_tell() {
    let empty = utc(&History::default());
    assert_eq!(empty.prompts, 0);
    let slides: Vec<SlideId> = wrapped_slides(&empty).iter().map(|s| s.id).collect();
    assert_eq!(slides, [SlideId::Finale]);
    let thin = utc(&History {
        prompts: month("a", 1..4, 5, "claude-opus-5-5"),
        ..Default::default()
    });
    assert_eq!(thin.prompts, 15);
    assert_eq!((thin.main_model, thin.longest_thread), (None, None));
}

#[test]
fn the_story_has_the_slides_a_year_is_long_enough_for() {
    let mut prompts = month("long", 1..8, 8, "claude-opus-5-5");
    prompts.extend(month("other", 8..11, 12, "claude-sonnet-5-5"));
    // Agents go on alone overnight, three at a time.
    let night = |start: &str, end: &str, thread: &str| Turn {
        thread: thread.to_owned(),
        start: at(start),
        end: at(end),
    };
    let turns = ["x", "y", "z"]
        .iter()
        .flat_map(|thread| {
            [
                night("2026-11-23T22:00:00Z", "2026-11-24T00:00:00Z", thread),
                night("2026-11-24T00:00:00Z", "2026-11-24T02:00:00Z", thread),
            ]
        })
        .collect();
    prompts.push(sent("long", at("2026-11-23T21:00:00Z"), "claude-opus-5-5"));
    prompts.push(sent("long", at("2026-11-24T08:00:00Z"), "claude-opus-5-5"));
    let report = utc(&History {
        prompts,
        turns,
        ..Default::default()
    });
    assert_eq!(report.peak.len(), 3, "a run ending as another starts");
    let away = report.away.as_ref().unwrap();
    assert_eq!((away.agent_hours, away.spans.len()), (12., 6));
    assert_eq!(report.longest_thread.as_ref().unwrap().prompts, 58);
    let main = report.main_model.as_ref().unwrap();
    assert_eq!(main.ranking[0].0.name, "Opus 5.5");
    assert_eq!(main.ranking[0].1, 9);

    let slides = wrapped_slides(&report);
    let ids: Vec<SlideId> = slides.iter().map(|s| s.id).collect();
    assert_eq!(
        ids,
        [
            SlideId::Start,
            SlideId::Families,
            SlideId::MainModel,
            SlideId::Away,
            SlideId::LongestThread,
            SlideId::Title,
            SlideId::Finale,
        ]
    );
    assert_eq!(slides[0].sentence(), "94 prompts since November 1.");
    assert_eq!(slides[1].sentence(), "You stuck with Claude.");
    assert_eq!(
        slides[2].sentence(),
        "Opus 5.5 was your main model for 9 days."
    );
    assert_eq!(
        slides[3].sentence(),
        "Your agents did 12 hours of work without you."
    );
    let Chart::Lanes { lanes, .. } = &slides[3].chart else {
        panic!("lanes");
    };
    assert_eq!(lanes.len(), 3);
    assert_eq!(slides[5].sentence(), "You’re the Regular");
}

#[test]
fn a_quickly_tried_launch_and_fifty_handoffs_each_make_a_slide() {
    let task = || Task {
        thread: "a".into(),
        from: model_of("claude-code", "claude-opus-5-5"),
        to: model_of("codex", "gpt-6.1-sol"),
    };
    let mut history = History {
        prompts: vec![
            // A launch counts only when the history starts before it.
            sent(
                "a",
                at("2026-09-01T10:00:00Z"),
                "claude-sonnet-4-5-20250929",
            ),
            sent("a", at("2026-09-22T16:30:00Z"), "claude-opus-5-5"),
            sent("a", at("2026-10-01T10:00:00Z"), "claude-sonnet-5-5"),
        ],
        tasks: (0..49).map(|_| task()).collect(),
        ..Default::default()
    };
    // Enough prompts for the year to have something to tell.
    history
        .prompts
        .extend(month("a", 1..3, 10, "claude-opus-5-5"));
    let ids = |history: &History| -> Vec<SlideId> {
        wrapped_slides(&utc(history)).iter().map(|s| s.id).collect()
    };
    assert!(ids(&history).contains(&SlideId::Launches));
    assert!(
        !ids(&history).contains(&SlideId::Handoffs),
        "49 are too few"
    );
    history.tasks.push(task());
    assert!(ids(&history).contains(&SlideId::Handoffs));
}

#[test]
fn a_workday_longer_than_a_day_and_the_hours() {
    let prompts = (0..5)
        .flat_map(|day| month("a", day + 1..day + 2, 24, "claude-opus-5-5"))
        .collect();
    let turns = (0..10)
        .map(|n| Turn {
            thread: format!("t{}", n % 2),
            start: at("2026-12-01T07:00:00Z"),
            end: at("2026-12-01T10:00:00Z"),
        })
        .collect();
    let report = utc(&History {
        prompts,
        turns,
        ..Default::default()
    });
    let day = report.workday.as_ref().unwrap();
    assert_eq!(
        (day.day, day.agent_hours),
        (Date::constant(2026, 12, 1), 30.)
    );
    assert_eq!(day.threads.len(), 2);
    let hours = report.hours.as_ref().unwrap();
    assert_eq!(hours.busiest, 10);
    assert_eq!(hours.quiet, Some((11, 23)));
    assert_eq!(hour_label(hours.busiest), "10 AM");
    assert_eq!(hour_label(0), "12 AM");
}

/// What the agent reported for a session of 1 to 3 November, its history's id "native".
fn reported(cost: i64, past: &[(&str, &str)]) -> WrappedRows {
    WrappedRows {
        sessions: vec![WrappedSession {
            id: "s".into(),
            thread_id: "t".into(),
            provider: "claude-code".into(),
            model: "claude-opus-5-5".into(),
            native_session_id: Some("native".into()),
            cost_micros: Some(cost * 1_000_000),
            created_at: at("2026-11-01T00:00:00Z"),
        }],
        runs: vec![WrappedRun {
            thread_id: "t".into(),
            session_id: "s".into(),
            started_at: at("2026-11-01T00:00:00Z"),
            finished_at: at("2026-11-03T00:00:00Z"),
            interrupted: false,
        }],
        past_natives: past
            .iter()
            .map(|(native, id)| ((*native).into(), (*id).into()))
            .collect(),
        ..Default::default()
    }
}

fn cost(session: &str, day: &str, usd: f64) -> Record {
    Record {
        time: at(&format!("{day}T12:00:00Z")),
        model: "claude-opus-5-5".into(),
        session: session.into(),
        tokens: Tokens {
            output: 1,
            ..Default::default()
        },
        cost: Some(usd),
        ..Default::default()
    }
}

/// What ran in Perihelion and what other tools did.
fn here_and_elsewhere(
    rows: &WrappedRows,
    records: &[Record],
    settings: &UsageSettings,
) -> (f64, f64) {
    let spent = spent(rows, records, settings, true);
    (spent.items.iter().map(|item| item.1).sum(), spent.elsewhere)
}

#[test]
fn spend_counts_what_ran_here_and_beside_it_what_other_tools_did() {
    // Its own history is counted, and then not what the agent reported as well.
    let rows = reported(25, &[]);
    let records = [
        cost("native", "2026-11-02", 30.),
        cost("other", "2026-11-02", 70.),
    ];
    let mut settings = UsageSettings::default();
    let spent = spent(&rows, &records, &settings, true);
    assert_eq!(spent.items.len(), 1);
    assert_eq!((spent.items[0].1, spent.elsewhere), (30., 70.));
    assert!(!spent.complete);
    // With no history read, what the agent reported is all there is.
    let alone = super::spent(&rows, &[], &settings, false);
    assert_eq!(alone.items[0].1, 25.);
    for provider in UsageProvider::ALL {
        settings.access.insert(provider.id().into(), true);
    }
    let report = utc(&History {
        prompts: month("t", 1..11, 3, "claude-opus-5-5"),
        spent: Spent {
            complete: true,
            ..spent
        },
        ..Default::default()
    });
    assert_eq!(report.spend.as_ref().unwrap().total, 30.);
    let slides = wrapped_slides(&report);
    let machines = slides.iter().find(|s| s.id == SlideId::Machines).unwrap();
    assert_eq!(
        machines.sentence(),
        "All your tools came to $100. 30% was in Perihelion."
    );
}

#[test]
fn what_ran_under_an_id_a_session_gave_up_is_still_perihelions() {
    let settings = UsageSettings::default();
    let records = [cost("cleared", "2026-11-02", 300.)];
    // The id was kept when it was given up.
    let kept = reported(300, &[("cleared", "s")]);
    assert_eq!(here_and_elsewhere(&kept, &records, &settings), (300., 0.));
    // It was given up before ids were kept: the report is taken out of the others'.
    let lost = reported(300, &[]);
    assert_eq!(here_and_elsewhere(&lost, &records, &settings), (300., 0.));
    // Two sessions of that time don't take the same record twice.
    let mut two = reported(200, &[]);
    let second = WrappedSession {
        id: "s2".into(),
        ..two.sessions[0].clone()
    };
    two.sessions.push(second);
    let run = WrappedRun {
        session_id: "s2".into(),
        ..two.runs[0].clone()
    };
    two.runs.push(run);
    let records = [cost("cleared", "2026-11-02", 500.)];
    assert_eq!(here_and_elsewhere(&two, &records, &settings), (400., 100.));
}

#[test]
fn a_report_whose_history_is_gone_leaves_other_tools_their_spend() {
    let settings = UsageSettings::default();
    let rows = reported(999, &[]);
    let records = [
        cost("native", "2026-11-02", 30.),
        cost("other", "2026-12-22", 70.),
    ];
    assert_eq!(here_and_elsewhere(&rows, &records, &settings), (999., 70.));
}

#[test]
fn what_a_session_spends_in_the_next_year_is_not_this_years() {
    let settings = UsageSettings::default();
    let rows = reported(530, &[]);
    let records = [
        cost("native", "2026-11-02", 30.),
        cost("native", "2027-01-05", 500.),
        cost("other", "2026-11-02", 70.),
    ];
    assert_eq!(here_and_elsewhere(&rows, &records, &settings), (30., 70.));
}

#[test]
fn an_excluded_model_does_not_come_back_under_another_name() {
    let mut settings = UsageSettings::default();
    let rows = reported(530, &[]);
    let haiku = Record {
        model: "claude-haiku-5-5".into(),
        ..cost("native", "2026-11-02", 500.)
    };
    let records = [cost("native", "2026-11-02", 30.), haiku];
    settings.model_filter.add(false, None, "claude-haiku-5-5");
    assert_eq!(here_and_elsewhere(&rows, &records, &settings), (30., 0.));
}

#[test]
fn a_model_without_a_known_price_is_not_counted_twice() {
    let rows = reported(530, &[]);
    let unknown = Record {
        model: "in-house".into(),
        cost: None,
        ..cost("native", "2026-11-02", 0.)
    };
    let records = [cost("native", "2026-11-02", 30.), unknown];
    // Nobody knows its price: what the agent reported stands for it.
    let mut settings = UsageSettings::default();
    assert_eq!(here_and_elsewhere(&rows, &records, &settings), (530., 0.));
    // Left out, it could be all of the rest.
    settings.model_filter.add(false, None, "in-house");
    assert_eq!(here_and_elsewhere(&rows, &records, &settings), (30., 0.));
    // The user's own price, lower than the agent's, leaves nothing of it to show either.
    let priced = |output| ModelPrice {
        input: 0.,
        output,
        cache_read: None,
        cache_write: None,
    };
    settings
        .prices
        .insert("in-house".into(), priced(100_000_000.));
    assert_eq!(here_and_elsewhere(&rows, &records, &settings), (30., 0.));
    // Nor when it is counted as a model that is known, and cheaper.
    settings.prices.clear();
    settings
        .aliases
        .insert("in-house".into(), "claude-haiku-5-5".into());
    assert_eq!(here_and_elsewhere(&rows, &records, &settings), (30., 0.));
    settings.aliases.clear();
    // Priced by the user and shown, it counts once.
    settings.model_filter = Default::default();
    settings
        .prices
        .insert("in-house".into(), priced(500_000_000.));
    assert_eq!(here_and_elsewhere(&rows, &records, &settings), (530., 0.));
}

#[test]
fn the_database_tells_who_wrote_each_message() {
    let data = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(data.path()).unwrap();
    let project = engine.add_project(folder.path()).unwrap();
    let thread = engine
        .create_thread(&project.id, "Year", Isolation::ProjectRoot)
        .unwrap();
    let store = engine.store();
    let session = ProviderSession {
        id: ProviderSessionId::generate(),
        thread_id: thread.id.clone(),
        provider: "claude-code".into(),
        account_id: None,
        model: "claude-opus-5-5".into(),
        native_session_id: None,
        last_completed_run_ordinal: 0,
        context_window: None,
        used_tokens: None,
        created_at: at("2026-12-01T10:00:00Z"),
        cost_micros: None,
        native_cost_micros: None,
        cost_currency: None,
    };
    store.upsert_session(&session).unwrap();
    let run = Run {
        id: RunId::generate(),
        thread_id: thread.id.clone(),
        ordinal: 1,
        session_id: session.id.clone(),
        status: RunStatus::Completed,
        started_at: at("2026-12-01T10:00:00Z"),
        finished_at: Some(at("2026-12-01T10:05:00Z")),
    };
    store.insert_run(&run).unwrap();
    let message = |minute: i64, text: &str, detail: Option<serde_json::Value>, run_id| Item {
        id: ItemId::generate(),
        thread_id: thread.id.clone(),
        run_id,
        run_ordinal: 1,
        session_id: Some(session.id.clone()),
        kind: ItemKind::UserMessage,
        text: text.to_owned(),
        detail,
        status: ItemStatus::Completed,
        run_status: None,
        created_at: at("2026-12-01T10:00:00Z") + minute * 60_000,
    };
    let ran = Some(run.id.clone());
    for item in [
        message(0, "hello", None, ran.clone()),
        message(1, "/review", None, ran.clone()),
        message(2, "Delegated task \"x\" [done]", None, ran.clone()),
        message(
            3,
            "nightly",
            Some(serde_json::json!({"automation": {"id": "a", "title": "b"}})),
            ran,
        ),
        // Another agent's `send`, and a watched pull request's news as older rows hold it.
        message(
            5,
            "from an agent",
            Some(serde_json::json!({"by_app": true})),
            Some(run.id.clone()),
        ),
        message(
            6,
            "Perihelion is watching pull request https://x/1 (head a), and something happened:",
            None,
            Some(run.id.clone()),
        ),
        // Imported history has no run.
        message(4, "typed elsewhere", None, None),
    ] {
        store.insert_item(&item).unwrap();
    }
    let report = engine.wrapped().unwrap();
    assert_eq!(report.prompts, 1);
    assert_eq!(report.since, Some(Date::constant(2026, 12, 1)));
    // Cached until something changes.
    assert!(Arc::ptr_eq(&report, &engine.wrapped().unwrap()));
    store
        .insert_item(&message(10, "more", None, Some(run.id.clone())))
        .unwrap();
    assert_eq!(engine.wrapped().unwrap().prompts, 2);
}

#[test]
fn the_gift_has_its_dot_until_the_story_was_opened() {
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::in_memory(data.path()).unwrap();
    assert!(!engine.wrapped_unopened(), "a new installation has no year");
    engine.mark_wrapped_opened().unwrap();
    assert!(!engine.wrapped_unopened());
}

#[test]
fn thousands_of_chats_are_counted_quickly() {
    let prompts: Vec<Sent> = (0..100_000)
        .map(|n| {
            let time = at("2026-01-02T00:00:00Z") + n * 250_000;
            sent(&format!("t{}", n % 5_000), time, "claude-opus-5-5")
        })
        .collect();
    let turns: Vec<Turn> = prompts
        .iter()
        .map(|p| Turn {
            thread: p.thread.clone(),
            start: p.at,
            end: p.at + 600_000,
        })
        .collect();
    let started = Instant::now();
    let report = utc(&History {
        prompts,
        turns,
        ..Default::default()
    });
    wrapped_slides(&report);
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn thousands_of_delegated_tasks_are_matched_quickly() {
    let run = |thread: usize, n: i64| perihelion_store::WrappedRun {
        thread_id: format!("t{thread}"),
        session_id: "s".into(),
        started_at: n,
        finished_at: n + 1,
        interrupted: false,
    };
    let rows = WrappedRows {
        runs: (0..100_000).map(|n| run(n % 10_000, n as i64)).collect(),
        ..Default::default()
    };
    let delegated: Vec<(String, String)> = (0..5_000)
        .map(|n| (format!("t{n}"), format!("t{}", n + 5_000)))
        .collect();
    let started = Instant::now();
    assert_eq!(
        history(&rows, &[], &delegated, Vec::new()).tasks.len(),
        5_000
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn subagent_chats_and_runs_left_open_by_a_quit_are_not_counted() {
    let run = |thread: &str, hours: i64, interrupted| perihelion_store::WrappedRun {
        thread_id: thread.into(),
        session_id: "s".into(),
        started_at: at("2026-12-01T10:00:00Z"),
        finished_at: at("2026-12-01T10:00:00Z") + hours * 3_600_000,
        interrupted,
    };
    let message = |thread: &str| perihelion_store::WrappedMessage {
        thread_id: thread.into(),
        created_at: at("2026-12-01T10:00:00Z"),
        head: "hello".into(),
        detail: None,
        session_id: "s".into(),
    };
    let rows = WrappedRows {
        messages: vec![message("own"), message("sub"), message("delegated")],
        runs: vec![
            run("own", 5, false),
            run("cut", 2, true),
            // Closed at the next start, however much later.
            run("left", 30, true),
        ],
        sessions: vec![WrappedSession {
            id: "s".into(),
            thread_id: "own".into(),
            provider: "claude-code".into(),
            model: "claude-opus-5-5".into(),
            native_session_id: None,
            cost_micros: None,
            created_at: at("2026-12-01T10:00:00Z"),
        }],
        subagent_threads: ["sub".to_owned()].into(),
        ..Default::default()
    };
    let delegated = [("own".to_owned(), "delegated".to_owned())];
    let history = history(&rows, &[], &delegated, Vec::new());
    let sent: Vec<_> = history.prompts.iter().map(|p| p.thread.as_str()).collect();
    assert_eq!(sent, ["own"]);
    let turns: Vec<_> = history.turns.iter().map(|t| t.thread.as_str()).collect();
    assert_eq!(turns, ["own", "cut"]);
}

#[test]
fn the_peak_spend_day_is_the_users_day_not_the_utc_one() {
    // Seven hours east, both are 2026-11-03, on two UTC days.
    let rows = reported(0, &[]);
    let mut records = [
        cost("native", "2026-11-02", 30.),
        cost("native", "2026-11-03", 30.),
    ];
    records[0].time = at("2026-11-02T23:30:00Z");
    records[1].time = at("2026-11-03T10:00:00Z");
    let spent = spent(&rows, &records, &UsageSettings::default(), true);
    let history = History {
        prompts: month("t", 1..11, 3, "claude-opus-5-5"),
        spent,
        ..Default::default()
    };
    let spend = build(&history, TimeZone::fixed(jiff::tz::offset(7)))
        .spend
        .unwrap();
    assert_eq!(spend.peak_day, Some((Date::constant(2026, 11, 3), 60.)));
}
