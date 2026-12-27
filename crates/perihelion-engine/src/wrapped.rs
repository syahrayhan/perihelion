//! "Perihelion Wrapped 2026": the user's year with their agents, after T3 Code's
//! `wrappedReport.ts` and `WrappedService.ts` (MIT), counted from Perihelion's
//! own database and, where Usage may read them, the agents' histories. Nothing
//! is sent anywhere.
//!
//! T3 Code also ranks a person against everyone who uses it, from numbers in
//! its source. Those describe its own users, so no ranking is here, and the
//! year is the whole of 2026 rather than ending where those numbers were taken.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan as _};
use perihelion_core::ThreadId;
use perihelion_store::{WrappedRows, WrappedRun, WrappedSession};

use crate::engine::Engine;
use crate::error::Result;
use crate::usage::{RateTable, Record, UsageProvider, UsageSettings, price, priced_as};

pub const WRAPPED_YEAR: i16 = 2026;
/// With fewer prompts than this, a year has nothing to tell.
pub const WRAPPED_MIN_PROMPTS: usize = 20;

/// Midnight UTC starting 2026, 22 November 2026 and 2027.
const FROM: i64 = 1_767_225_600_000;
/// Turns and breaks are looked at from here on, as T3 Code does.
const RECENT_FROM: i64 = 1_795_305_600_000;
const UNTIL: i64 = 1_798_761_600_000;

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;
/// With fewer prompts than this, the longest thread is an ordinary one.
const LONG_THREAD_PROMPTS: usize = 40;
/// A break is long enough to have left the computer and short enough to be one absence.
const BREAK_HOURS: std::ops::RangeInclusive<f64> = 3.0..=16.0;
/// A run open for longer than this may be waiting for an answer, so it does not count as work.
const LONGEST_WORKING_RUN: i64 = 3 * HOUR_MS;
/// Someone whose quickest try took longer than this was in no hurry.
const QUICK_TRY: i64 = 72 * HOUR_MS;
const MIN_SPEND_USD: f64 = 20.;
/// A report this old is counted again: other tools' histories change on their own.
const CACHE_TTL: Duration = Duration::from_secs(60);
/// The `kv` row that says the story was opened, which clears the gift's dot.
const OPENED_KEY: &str = "wrapped_2026_opened";

/// The UTC hour each model came out, for how long the user waited to try it.
const LAUNCHED: [(&str, &str); 15] = [
    ("claude-opus-5-5", "2026-09-22T16"),
    ("gpt-6-sol", "2026-09-22T18"),
    ("gpt-6-luna", "2026-09-22T18"),
    ("claude-sonnet-5-5", "2026-09-28T19"),
    ("gpt-6.1-sol", "2026-09-29T17"),
    ("claude-haiku-5-5", "2026-10-07T18"),
    ("gpt-6.1-terra", "2026-10-26T18"),
    ("claude-fable-5-2", "2026-11-09T19"),
    ("gemini-4-carbon", "2026-11-10T19"),
    ("gpt-6.2-sol", "2026-11-17T18"),
    ("gpt-6.2-astra", "2026-11-17T18"),
    ("gemini-4-neon", "2026-11-18T23"),
    ("gpt-6.3-astra", "2026-12-11T19"),
    ("claude-sonnet-5-6", "2026-12-21T19"),
    ("claude-opus-5-6", "2026-12-21T19"),
];

/// Who made a model, or for other labs' models the agent that ran it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Family {
    Claude,
    Codex,
    Gemini,
    Cursor,
    OpenCode,
    Kiro,
    Muse,
    Pi,
    Fx,
    #[default]
    Other,
}

impl Family {
    pub const ALL: [Family; 10] = [
        Self::Claude,
        Self::Codex,
        Self::Gemini,
        Self::Cursor,
        Self::OpenCode,
        Self::Kiro,
        Self::Muse,
        Self::Pi,
        Self::Fx,
        Self::Other,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Codex => "Codex",
            Self::Gemini => "Gemini",
            Self::Cursor => "Cursor",
            Self::OpenCode => "OpenCode",
            Self::Kiro => "Kiro",
            Self::Muse => "Muse Code",
            Self::Pi => "Pi",
            Self::Fx => "Fx",
            Self::Other => "Others",
        }
    }

    fn of(driver: &str, model: &str) -> Self {
        let model = model.to_ascii_lowercase();
        for (part, family) in [
            ("claude", Self::Claude),
            ("gemini", Self::Gemini),
            ("gpt", Self::Codex),
            ("codex", Self::Codex),
            ("grok", Self::Cursor),
            ("muse", Self::Muse),
        ] {
            if model.contains(part) {
                return family;
            }
        }
        match driver {
            "claude-code" => Self::Claude,
            "codex" => Self::Codex,
            "antigravity" | "gemini" => Self::Gemini,
            "cursor" | "grok" => Self::Cursor,
            "opencode" => Self::OpenCode,
            "kiro" => Self::Kiro,
            "muse" => Self::Muse,
            "pi" => Self::Pi,
            "fx" => Self::Fx,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Model {
    pub name: String,
    pub family: Family,
}

/// What to call the model `id` that `driver` ran. Only public models have a
/// name: people share Wrapped, and an id can be private or unreleased.
fn model_of(driver: &str, id: &str) -> Option<Model> {
    let id = id.trim().to_ascii_lowercase();
    let id = id.split('[').next().unwrap_or_default();
    let id = id.rsplit('/').next().unwrap_or_default();
    let capital = |word: &str| {
        let mut letters = word.chars();
        letters.next().map_or_else(String::new, |first| {
            first.to_uppercase().collect::<String>() + letters.as_str()
        })
    };
    let public = RateTable::built_in().knows(id) || LAUNCHED.iter().any(|(slug, _)| *slug == id);
    let alias = driver == "claude-code" && ["opus", "sonnet", "haiku", "fable"].contains(&id);
    let number = |part: &&str| part.len() < 8 && part.bytes().all(|b| b.is_ascii_digit());
    let name = if alias {
        Some(capital(id))
    } else if let Some(rest) = id.strip_prefix("claude-").filter(|_| public) {
        let mut parts = rest.split('-');
        let word = parts.next().filter(|word| !number(word));
        let version: Vec<&str> = parts.take_while(number).collect();
        word.filter(|_| !version.is_empty())
            .map(|word| format!("{} {}", capital(word), version.join(".")))
    } else if let Some(rest) = id.strip_prefix("gpt-").filter(|_| public) {
        let mut parts = rest.split('-');
        let version = parts.next().unwrap_or_default();
        let words: String = parts.map(|word| format!(" {}", capital(word))).collect();
        Some(format!("GPT-{version}{words}"))
    } else if id.starts_with("gemini-") && public {
        Some(
            id.split('-')
                .filter(|word| !["low", "medium", "high", "preview"].contains(word))
                .map(capital)
                .collect::<Vec<_>>()
                .join(" "),
        )
    } else {
        None
    };
    // Agents with no public list to check a name against go by their own.
    let name = name.or_else(|| match driver {
        "cursor" | "grok" => (!id.is_empty()).then(|| "Grok Build".to_owned()),
        "kiro" => (!id.is_empty()).then(|| "Kiro".to_owned()),
        "muse" => (!id.is_empty()).then(|| "Muse Code".to_owned()),
        _ => None,
    })?;
    Some(Model {
        name,
        family: Family::of(driver, id),
    })
}

/// Something the user sent.
#[derive(Clone, Debug, Default)]
struct Sent {
    thread: String,
    at: i64,
    /// False for slash commands, which buttons also send.
    typed: bool,
    family: Family,
    model: Option<Model>,
}

#[derive(Clone, Debug, Default)]
struct Turn {
    thread: String,
    start: i64,
    end: i64,
}

#[derive(Clone, Debug)]
struct Task {
    thread: String,
    from: Option<Model>,
    to: Option<Model>,
}

#[derive(Clone, Debug, Default)]
struct Spent {
    /// What ran in Perihelion, by model; `None` for a model without a name.
    items: Vec<(Option<Model>, f64)>,
    /// The same by UTC day start, where the day is known.
    by_day: Vec<(i64, f64)>,
    since: Option<i64>,
    /// What other tools on this computer ran since `since`.
    elsewhere: f64,
    /// Whether any other history was read, and whether all of them were.
    counts_other_tools: bool,
    complete: bool,
}

/// When things happened in the year.
#[derive(Clone, Debug, Default)]
struct History {
    /// Oldest first.
    prompts: Vec<Sent>,
    settled: Vec<String>,
    turns: Vec<Turn>,
    tasks: Vec<Task>,
    spent: Spent,
}

/// How much time one bar covers. Short histories use weeks or days.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Unit {
    #[default]
    Day,
    Week,
    Month,
}

/// Each period's share of prompts by family; `None` where it has too little.
pub type FamilyShares = Vec<(Date, Option<BTreeMap<Family, f64>>)>;

#[derive(Clone, Debug, PartialEq)]
pub struct MainModel {
    /// The most prompted model of each day.
    pub days: Vec<(Date, String)>,
    /// For how many days each model was that, most first.
    pub ranking: Vec<(Model, usize)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Trend {
    /// Average prompts on an active day, one per period; `None` for too little.
    pub bars: Vec<(Date, Option<f64>)>,
    pub peak: usize,
    pub latest: usize,
    /// The oldest bar, when `latest` is far from it.
    pub changed_from: Option<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hours {
    /// Prompts in each local hour, midnight first.
    pub prompts: [usize; 24],
    pub busiest: usize,
    /// The longest stretch with almost none, as its first hour and length.
    pub quiet: Option<(usize, usize)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LongestThread {
    pub thread: String,
    pub prompts: usize,
    pub days: Vec<(Date, usize)>,
}

/// The break between two prompts in which agents worked the most.
#[derive(Clone, Debug, PartialEq)]
pub struct Away {
    pub start: i64,
    pub end: i64,
    pub agent_hours: f64,
    /// Chat, start and end of each run inside it.
    pub spans: Vec<(String, i64, i64)>,
}

/// The day agents worked more hours between them than a day has.
#[derive(Clone, Debug, PartialEq)]
pub struct Workday {
    pub day: Date,
    pub agent_hours: f64,
    /// Longest first.
    pub threads: Vec<(String, f64)>,
}

/// API-price dollars of what ran in Perihelion.
#[derive(Clone, Debug, PartialEq)]
pub struct Spend {
    pub since: Date,
    pub until: Date,
    pub total: f64,
    /// Up to three, most first.
    pub models: Vec<(Model, f64)>,
    pub rest: f64,
    /// The last weeks of the year.
    pub recent: f64,
    pub peak_day: Option<(Date, f64)>,
    /// One family led the prompts and another took most of the spend.
    pub contrast: Option<(Family, Family, f64)>,
}

/// What every tool on this computer spent, and how much of it in Perihelion.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Machine {
    pub usd: f64,
    pub here: f64,
    /// Whether every agent's history could be read.
    pub complete: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Title {
    FreeAgent,
    #[default]
    Regular,
}

/// A person's year. A part is missing when there is too little for it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WrappedReport {
    pub unit: Unit,
    /// The first day with a prompt.
    pub since: Option<Date>,
    pub prompts: usize,
    pub settled_threads: usize,
    /// Prompts on every active day, oldest first.
    pub daily: Vec<(Date, usize)>,
    pub families: Option<FamilyShares>,
    pub main_model: Option<MainModel>,
    pub spend: Option<Spend>,
    pub machine: Option<Machine>,
    /// Model, launch and first prompt, quickest first.
    pub launches: Option<Vec<(Model, i64, i64)>>,
    /// Tasks one model handed to another, most first.
    pub handoffs: Option<Vec<(Model, Model, usize)>>,
    pub hours: Option<Hours>,
    pub prompts_per_day: Option<Trend>,
    /// Most agents working at the same moment, and each one's start and end.
    pub peak: Vec<(i64, i64)>,
    pub longest_thread: Option<LongestThread>,
    pub away: Option<Away>,
    pub workday: Option<Workday>,
    pub title: Title,
    /// Names of the chats the slides point at. Never on the card.
    pub thread_titles: HashMap<String, String>,
}

/// Local days, which start at 6 AM: late nights belong to the evening before.
struct Clock(TimeZone);

impl Clock {
    fn local(&self, at: i64) -> (Date, usize) {
        let time = self
            .0
            .to_datetime(Timestamp::from_millisecond(at).unwrap_or(Timestamp::UNIX_EPOCH));
        let mut day = time.date();
        if time.hour() < 6 {
            day = day.yesterday().unwrap_or(day);
        }
        // None is before January 1.
        let first = Date::constant(WRAPPED_YEAR, 1, 1);
        (day.max(first), time.hour() as usize)
    }

    fn day(&self, at: i64) -> Date {
        self.local(at).0
    }

    fn ends(&self, day: Date) -> i64 {
        let next = day.tomorrow().unwrap_or(day).at(6, 0, 0, 0);
        self.0
            .to_timestamp(next)
            .map_or(i64::MAX, |at| at.as_millisecond())
    }
}

fn days_between(from: Date, to: Date) -> i32 {
    from.until(to).map_or(0, |span| span.get_days())
}

fn period_start(day: Date, unit: Unit) -> Date {
    match unit {
        Unit::Day => day,
        Unit::Week => {
            let back = i64::from(day.weekday().to_monday_zero_offset());
            day.checked_sub(back.days()).unwrap_or(day)
        }
        Unit::Month => day.first_of_month(),
    }
}

fn next_period(start: Date, unit: Unit) -> Option<Date> {
    match unit {
        Unit::Day => start.tomorrow().ok(),
        Unit::Week => start.checked_add(7.days()).ok(),
        Unit::Month => start.checked_add(1.month()).ok(),
    }
}

/// Groups in the order their keys first appear.
fn group_by<K: Clone + Eq + std::hash::Hash, V>(
    items: impl IntoIterator<Item = V>,
    key: impl Fn(&V) -> K,
) -> Vec<(K, Vec<V>)> {
    let mut at = HashMap::new();
    let mut groups: Vec<(K, Vec<V>)> = Vec::new();
    for item in items {
        let key = key(&item);
        let index = *at.entry(key.clone()).or_insert_with(|| {
            groups.push((key, Vec::new()));
            groups.len() - 1
        });
        groups[index].1.push(item);
    }
    groups
}

#[derive(Clone, Copy)]
struct Prompt<'a> {
    sent: &'a Sent,
    day: Date,
    hour: usize,
}

struct Period<'a> {
    start: Date,
    prompts: Vec<Prompt<'a>>,
    active_days: usize,
    enough: bool,
}

/// Prompts a bar needs to be drawn, and active days to be named in a sentence.
fn limits(unit: Unit) -> (usize, usize) {
    match unit {
        Unit::Month => (20, 10),
        Unit::Week => (8, 3),
        Unit::Day => (3, 1),
    }
}

fn periods<'a>(prompts: &[Prompt<'a>], unit: Unit) -> Vec<Period<'a>> {
    let (Some(first), Some(last)) = (prompts.first(), prompts.last()) else {
        return Vec::new();
    };
    let mut by_start: HashMap<Date, Vec<Prompt>> = HashMap::new();
    for prompt in prompts {
        let start = period_start(prompt.day, unit);
        by_start.entry(start).or_default().push(*prompt);
    }
    let end = period_start(last.day, unit);
    let mut all = Vec::new();
    let mut next = Some(period_start(first.day, unit));
    while let Some(start) = next.filter(|start| *start <= end) {
        let list = by_start.remove(&start).unwrap_or_default();
        all.push(Period {
            start,
            active_days: list.iter().map(|p| p.day).collect::<HashSet<_>>().len(),
            enough: list.len() >= limits(unit).0,
            prompts: list,
        });
        next = next_period(start, unit);
    }
    let Some(from) = all.iter().position(|p| p.enough) else {
        return Vec::new();
    };
    let to = all.iter().rposition(|p| p.enough).unwrap_or(from);
    all.truncate(to + 1);
    all.split_off(from)
}

fn trend(periods: &[Period], unit: Unit) -> Option<Trend> {
    let bars: Vec<(Date, Option<f64>, bool)> = periods
        .iter()
        .map(|p| {
            let value = p
                .enough
                .then(|| p.prompts.len() as f64 / p.active_days as f64);
            let named = value.is_some() && p.active_days >= limits(unit).1;
            (p.start, value, named)
        })
        .collect();
    let candidates: Vec<_> = bars.iter().filter(|bar| bar.2).collect();
    if candidates.len() < 3 {
        return None;
    }
    let peak = candidates.iter().fold(
        candidates[0],
        |top, bar| if bar.1 > top.1 { bar } else { top },
    );
    let (peak_start, peak_value) = (peak.0, peak.1?);
    // A period that just started can have a wild average. It may not stand taller than the peak.
    let shown: Vec<_> = bars
        .iter()
        .map(|&(start, value, named)| (start, value.filter(|v| *v <= peak_value), named))
        .collect();
    let from = shown.iter().position(|bar| bar.1.is_some())?;
    let to = shown.iter().rposition(|bar| bar.1.is_some())?;
    let drawn = &shown[from..=to];
    let oldest = drawn.iter().position(|bar| bar.2)?;
    let latest = drawn.iter().rposition(|bar| bar.2)?;
    let (before, after) = (drawn[oldest].1?, drawn[latest].1?);
    // One day against another is mostly noise.
    let changed = unit != Unit::Day
        && before.round() != after.round()
        && (after / before >= 1.5 || after / before <= 0.67);
    // Without a change, the slide names the peak. Two equal bars have none.
    let tied = drawn
        .iter()
        .filter(|bar| bar.1.is_some_and(|v| v.round() == peak_value.round()))
        .count();
    if !changed && tied > 1 {
        return None;
    }
    Some(Trend {
        bars: drawn.iter().map(|bar| (bar.0, bar.1)).collect(),
        peak: drawn.iter().position(|bar| bar.0 == peak_start)?,
        latest,
        changed_from: changed.then_some(oldest),
    })
}

/// The spans open at the moment most were. One that ends as another starts does not overlap it.
fn busiest_moment(turns: &[Turn]) -> Vec<(i64, i64)> {
    let mut events: Vec<(i64, i32)> = turns
        .iter()
        .flat_map(|turn| [(turn.start, 1), (turn.end, -1)])
        .collect();
    events.sort_unstable();
    let (mut open, mut most, mut peak) = (0, 0, 0);
    for (at, change) in events {
        open += change;
        if open > most {
            most = open;
            peak = at;
        }
    }
    if most == 0 {
        return Vec::new();
    }
    let mut spans: Vec<(i64, i64)> = turns
        .iter()
        .filter(|turn| turn.start <= peak && turn.end > peak)
        .map(|turn| (turn.start, turn.end))
        .collect();
    spans.sort_unstable();
    spans
}

fn busiest_break(prompts: &[&Sent], turns: &[Turn]) -> Option<Away> {
    let mut by_start: Vec<&Turn> = turns
        .iter()
        .filter(|turn| turn.end - turn.start <= LONGEST_WORKING_RUN)
        .collect();
    by_start.sort_by_key(|turn| turn.start);
    let mut best: Option<Away> = None;
    for pair in prompts.windows(2) {
        let (start, end) = (pair[0].at, pair[1].at);
        let length = (end - start) as f64 / HOUR_MS as f64;
        if !BREAK_HOURS.contains(&length) {
            continue;
        }
        // No run here is longer than three hours, so earlier ones cannot reach into the break.
        let from = by_start.partition_point(|turn| turn.start < start - LONGEST_WORKING_RUN);
        let spans: Vec<(String, i64, i64)> = by_start[from..]
            .iter()
            .take_while(|turn| turn.start < end)
            .filter(|turn| turn.end > start)
            .map(|turn| {
                let (from, to) = (turn.start.max(start), turn.end.min(end));
                (turn.thread.clone(), from, to)
            })
            .collect();
        let agent_hours =
            spans.iter().map(|span| span.2 - span.1).sum::<i64>() as f64 / HOUR_MS as f64;
        // Less work than time away is nothing to tell.
        if agent_hours > length && best.as_ref().is_none_or(|b| agent_hours > b.agent_hours) {
            best = Some(Away {
                start,
                end,
                agent_hours,
                spans,
            });
        }
    }
    best
}

fn busiest_workday(turns: &[Turn], clock: &Clock) -> Option<Workday> {
    let mut days: BTreeMap<Date, HashMap<&str, f64>> = BTreeMap::new();
    for turn in turns {
        if turn.end - turn.start > LONGEST_WORKING_RUN {
            continue;
        }
        let mut from = turn.start;
        while from < turn.end {
            let day = clock.day(from);
            let to = turn.end.min(clock.ends(day));
            if to <= from {
                break;
            }
            *days
                .entry(day)
                .or_default()
                .entry(&turn.thread)
                .or_default() += (to - from) as f64 / HOUR_MS as f64;
            from = to;
        }
    }
    let mut best: Option<(Date, f64, HashMap<&str, f64>)> = None;
    for (day, threads) in days {
        let hours: f64 = threads.values().sum();
        if best.as_ref().is_none_or(|b| hours > b.1) {
            best = Some((day, hours, threads));
        }
    }
    let (day, agent_hours, threads) = best.filter(|b| b.1.round() > 24.)?;
    let mut threads: Vec<(String, f64)> = threads
        .into_iter()
        .map(|(thread, hours)| (thread.to_owned(), hours))
        .collect();
    threads.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Some(Workday {
        day,
        agent_hours,
        threads,
    })
}

fn launches(prompts: &[Prompt]) -> Option<Vec<(Model, i64, i64)>> {
    let mut tried: HashMap<String, (Model, i64)> = HashMap::new();
    let mut known_from = i64::MAX;
    for prompt in prompts {
        let Some(model) = &prompt.sent.model else {
            continue;
        };
        known_from = known_from.min(prompt.sent.at);
        let id = model.name.to_ascii_lowercase().replace(' ', "-");
        let id = match model.family {
            Family::Claude => format!("claude-{}", id.replace('.', "-")),
            _ => id,
        };
        tried
            .entry(id)
            .or_insert_with(|| (model.clone(), prompt.sent.at));
    }
    let mut list: Vec<(Model, i64, i64)> = LAUNCHED
        .iter()
        .filter_map(|(slug, hour)| {
            let (model, first) = tried.get(*slug)?;
            let launched = format!("{hour}:00:00Z")
                .parse::<Timestamp>()
                .ok()?
                .as_millisecond();
            // Someone with early access did not wait for the launch.
            (launched >= known_from && *first >= launched)
                .then(|| (model.clone(), launched, *first))
        })
        .collect();
    list.sort_by_key(|(_, launched, tried)| tried - launched);
    let quickest = list.first()?;
    (list.len() >= 2 && quickest.2 - quickest.1 <= QUICK_TRY).then_some(list)
}

fn family_shares(periods: &[Period], unit: Unit) -> Option<FamilyShares> {
    let needed = if unit == Unit::Month { 2 } else { 3 };
    if periods.iter().filter(|p| p.enough).count() < needed {
        return None;
    }
    let shares = |p: &Period| {
        let mut counts: BTreeMap<Family, f64> = BTreeMap::new();
        for prompt in &p.prompts {
            *counts.entry(prompt.sent.family).or_default() += 1. / p.prompts.len() as f64;
        }
        counts
    };
    Some(
        periods
            .iter()
            .map(|p| (p.start, p.enough.then(|| shares(p))))
            .collect(),
    )
}

fn main_model(prompts: &[Prompt]) -> Option<MainModel> {
    let named = prompts
        .iter()
        .filter_map(|p| p.sent.model.as_ref().map(|model| (p.day, model)));
    let days: Vec<(Date, &Model)> = group_by(named, |(day, _)| *day)
        .into_iter()
        .map(|(day, list)| {
            let groups = group_by(list, |(_, model)| model.name.clone());
            // The first of equals, as they were first used.
            let top = groups.iter().rev().max_by_key(|g| g.1.len());
            (day, top.map_or(groups[0].1[0].1, |g| g.1[0].1))
        })
        .collect();
    let mut ranking: Vec<(Model, usize)> = group_by(&days, |(_, model)| model.name.clone())
        .into_iter()
        .map(|(_, list)| (list[0].1.clone(), list.len()))
        .collect();
    ranking.sort_by_key(|entry| std::cmp::Reverse(entry.1));
    (days.len() >= 5 && ranking.len() >= 2).then(|| MainModel {
        days: days
            .into_iter()
            .map(|(day, model)| (day, model.name.clone()))
            .collect(),
        ranking,
    })
}

fn handoffs(tasks: &[Task], own: &HashSet<&str>) -> Option<Vec<(Model, Model, usize)>> {
    // A model that starts copies of itself would hide who works with whom.
    let between: Vec<(&Model, &Model)> = tasks
        .iter()
        .filter(|task| own.contains(task.thread.as_str()))
        .filter_map(|task| Some((task.from.as_ref()?, task.to.as_ref()?)))
        .filter(|(from, to)| from.name != to.name)
        .collect();
    if between.len() < 50 {
        return None;
    }
    let total = between.len();
    let mut pairs: Vec<(Model, Model, usize)> =
        group_by(between, |(from, to)| (from.name.clone(), to.name.clone()))
            .into_iter()
            .map(|(_, list)| (list[0].0.clone(), list[0].1.clone(), list.len()))
            .collect();
    pairs.sort_by_key(|pair| std::cmp::Reverse(pair.2));
    pairs.retain(|pair| pair.2 * 50 >= total);
    pairs.truncate(10);
    (!pairs.is_empty()).then_some(pairs)
}

fn hours_of_day(prompts: &[Prompt]) -> Option<Hours> {
    if prompts.len() < 100 {
        return None;
    }
    let mut hours = [0; 24];
    for prompt in prompts {
        hours[prompt.hour] += 1;
    }
    // A quiet hour has under a quarter of an average hour's prompts.
    let quiet_below = prompts.len() as f64 / 24. / 4.;
    let mut quiet = (0, 0);
    for from in 0..24 {
        let length = (0..24)
            .take_while(|step| (hours[(from + step) % 24] as f64) < quiet_below)
            .count();
        if length > quiet.1 {
            quiet = (from, length);
        }
    }
    let most = hours.iter().copied().max().unwrap_or(0);
    Some(Hours {
        prompts: hours,
        busiest: hours.iter().position(|n| *n == most).unwrap_or(0),
        quiet: (quiet.1 >= 3).then_some(quiet),
    })
}

fn spend_report(spent: &Spent, prompts: &[Prompt], clock: &Clock) -> Option<Spend> {
    let since = spent.since?;
    let mut total = 0.;
    let mut unlisted = 0.;
    let mut by_model: Vec<(Model, f64)> = Vec::new();
    let mut by_family: BTreeMap<Family, f64> = BTreeMap::new();
    for (model, usd) in &spent.items {
        total += usd;
        let Some(model) = model else {
            unlisted += usd;
            continue;
        };
        match by_model.iter_mut().find(|(m, _)| m.name == model.name) {
            Some(entry) => entry.1 += usd,
            None => by_model.push((model.clone(), *usd)),
        }
        *by_family.entry(model.family).or_default() += usd;
    }
    if total < MIN_SPEND_USD {
        return None;
    }
    by_model.sort_by(|a, b| b.1.total_cmp(&a.1));
    let rest = by_model.iter().skip(3).map(|m| m.1).sum::<f64>() + unlisted;
    by_model.truncate(3);

    // Only compare the prompt leader and the spend leader inside the priced window.
    let mut sent: BTreeMap<Family, usize> = BTreeMap::new();
    for prompt in prompts.iter().filter(|p| p.sent.at >= since) {
        *sent.entry(prompt.sent.family).or_default() += 1;
    }
    let top_sent = sent.iter().max_by_key(|entry| *entry.1).map(|e| *e.0);
    let top_spend = by_family.iter().max_by(|a, b| a.1.total_cmp(b.1));
    let contrast = top_sent.zip(top_spend).and_then(|(sent, (family, usd))| {
        let share = usd / total;
        // Other providers have no name to put in the sentence.
        (sent != *family && sent != Family::Other && *family != Family::Other && share >= 0.55)
            .then_some((sent, *family, share))
    });

    let utc_day = |ms: i64| {
        let at = Timestamp::from_millisecond(ms).unwrap_or(Timestamp::UNIX_EPOCH);
        TimeZone::UTC.to_datetime(at).date()
    };
    let mut daily: BTreeMap<Date, f64> = BTreeMap::new();
    for (day, usd) in &spent.by_day {
        *daily.entry(utc_day(*day)).or_default() += usd;
    }
    let peak_day = daily
        .iter()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .map(|(day, usd)| (*day, *usd))
        .filter(|(_, usd)| *usd >= 1.);
    let since_day = clock.day(since);
    Some(Spend {
        since: since_day,
        until: daily
            .keys()
            .next_back()
            .map_or(since_day, |day| (*day).max(since_day)),
        total,
        models: by_model,
        rest,
        recent: spent
            .by_day
            .iter()
            .filter(|(day, _)| *day >= RECENT_FROM)
            .map(|(_, usd)| usd)
            .sum(),
        peak_day,
        contrast,
    })
}

fn build(history: &History, zone: TimeZone) -> WrappedReport {
    let clock = Clock(zone);
    // One paste can arrive as many messages, so messages in quick succession count once.
    let mut last_sent: HashMap<&str, i64> = HashMap::new();
    let prompts: Vec<Prompt> = history
        .prompts
        .iter()
        .filter(|sent| {
            if !sent.typed {
                return false;
            }
            let before = last_sent.insert(&sent.thread, sent.at).unwrap_or(0);
            sent.at - before >= 2_000
        })
        .map(|sent| {
            let (day, hour) = clock.local(sent.at);
            Prompt { sent, day, hour }
        })
        .collect();
    let own: HashSet<&str> = prompts.iter().map(|p| p.sent.thread.as_str()).collect();
    let span = prompts
        .first()
        .zip(prompts.last())
        .map_or(0, |(a, b)| days_between(a.day, b.day) + 1);
    let unit = match span {
        85.. => Unit::Month,
        15.. => Unit::Week,
        _ => Unit::Day,
    };
    let recent: Vec<Turn> = history
        .turns
        .iter()
        .filter(|turn| turn.end >= RECENT_FROM)
        .cloned()
        .collect();
    let mut daily: BTreeMap<Date, usize> = BTreeMap::new();
    for prompt in &prompts {
        *daily.entry(prompt.day).or_default() += 1;
    }
    let base = WrappedReport {
        unit,
        since: prompts.first().map(|p| p.day),
        prompts: prompts.len(),
        settled_threads: history
            .settled
            .iter()
            .filter(|thread| own.contains(thread.as_str()))
            .count(),
        daily: daily.into_iter().collect(),
        peak: busiest_moment(&recent),
        ..Default::default()
    };
    if prompts.len() < WRAPPED_MIN_PROMPTS {
        return base;
    }
    let periods = periods(&prompts, unit);
    let compared: Vec<&Sent> = history
        .prompts
        .iter()
        .filter(|sent| sent.at >= RECENT_FROM)
        .collect();
    let longest = group_by(prompts.iter(), |p| p.sent.thread.clone())
        .into_iter()
        .rev()
        .max_by_key(|group| group.1.len())
        .filter(|group| group.1.len() >= LONG_THREAD_PROMPTS)
        .map(|(thread, list)| LongestThread {
            thread,
            prompts: list.len(),
            days: group_by(list, |p| p.day)
                .into_iter()
                .map(|(day, sent)| (day, sent.len()))
                .collect(),
        });
    let families: HashSet<Family> = prompts.iter().map(|p| p.sent.family).collect();
    let spend = spend_report(&history.spent, &prompts, &clock);
    let here: f64 = history.spent.items.iter().map(|item| item.1).sum();
    let usd = here + history.spent.elsewhere;
    WrappedReport {
        machine: (spend.is_some() && history.spent.counts_other_tools && usd >= 1.).then_some(
            Machine {
                usd,
                here,
                complete: history.spent.complete,
            },
        ),
        spend,
        families: family_shares(&periods, unit),
        main_model: main_model(&prompts),
        handoffs: handoffs(&history.tasks, &own),
        launches: launches(&prompts),
        hours: hours_of_day(&prompts),
        prompts_per_day: trend(&periods, unit),
        longest_thread: longest,
        away: busiest_break(&compared, &recent),
        workday: busiest_workday(&recent, &clock),
        title: match families.len() {
            3.. => Title::FreeAgent,
            _ => Title::Regular,
        },
        ..base
    }
}

/// Who wrote a message filed as the user's: `None` when the app or an agent did,
/// else whether it was typed rather than a command.
fn written(head: &str, detail: Option<&str>) -> Option<bool> {
    let detail: Option<serde_json::Value> = detail.and_then(|d| serde_json::from_str(d).ok());
    let sent_by_app = detail.is_some_and(|detail| {
        // The app or an agent, a scheduled task, an idle chat's compaction, or a message
        // that never left.
        [
            crate::turn::BY_APP_DETAIL_KEY,
            "automation",
            crate::IDLE_COMPACTION_DETAIL_KEY,
            "delivery",
        ]
        .iter()
        .any(|key| detail.get(key).is_some())
    });
    // The wake of a delegated task or of a watched pull request, which older messages do not
    // mark, and a part of `/multitask`.
    let from_agents = head.starts_with("Delegated task \"")
        || head.starts_with("Perihelion is watching pull request ")
        || head.starts_with("You are one of ") && head.contains(" agents working in parallel");
    let command = head.starts_with('/') || {
        let split = crate::multitask::prompt_head();
        head.starts_with(
            split
                .split(' ')
                .take(4)
                .collect::<Vec<_>>()
                .join(" ")
                .as_str(),
        )
    };
    (!sent_by_app && !from_agents).then_some(!command)
}

/// The session behind each id of an agent's own history, the ids it gave up included.
fn by_native<'a>(
    sessions: &'a [WrappedSession],
    past: &'a [(String, String)],
) -> HashMap<&'a str, &'a WrappedSession> {
    let by_id: HashMap<&str, &WrappedSession> =
        sessions.iter().map(|s| (s.id.as_str(), s)).collect();
    let past = past
        .iter()
        .filter_map(|(native, id)| Some((native.as_str(), *by_id.get(id.as_str())?)));
    let current = sessions
        .iter()
        .filter_map(|s| Some((s.native_session_id.as_deref()?, s)));
    past.chain(current).collect()
}

/// Prices what the agents' histories hold of the year.
fn spent(rows: &WrappedRows, records: &[Record], settings: &UsageSettings, scanned: bool) -> Spent {
    let by_native = by_native(&rows.sessions, &rows.past_natives);
    let table = RateTable::built_in();
    let mut spent = Spent::default();
    let every_model = UsageSettings {
        model_filter: Default::default(),
        ..settings.clone()
    };
    // What each session's records explain of what its agent reported.
    let mut found: HashMap<&str, f64> = HashMap::new();
    let mut elsewhere = Vec::new();
    for record in records {
        let session = by_native.get(record.session.as_str());
        if let Some(session) = session {
            // What the agent reports covers every year and model, at the agent's own prices;
            // the user's stand in where those are not known.
            let own = price(table, &BTreeMap::new(), record);
            let usd = if own.unpriced {
                priced_as(&every_model, table, record).map_or(0., |(_, usd)| usd)
            } else {
                own.cost
            };
            // A left-out model without a known price could be all of the rest, whatever the
            // user makes of it.
            let hidden = own.unpriced
                && record.tokens.total() > 0
                && priced_as(settings, table, record).is_none();
            *found.entry(session.id.as_str()).or_default() +=
                if hidden { f64::INFINITY } else { usd };
        }
        if !(FROM..UNTIL).contains(&record.time) {
            continue;
        }
        let Some((model, usd)) = priced_as(settings, table, record) else {
            continue;
        };
        if !(usd > 0. && usd.is_finite()) {
            continue;
        }
        let Some(session) = session else {
            elsewhere.push((record.time, usd, record.provider));
            continue;
        };
        let model = model_of(&session.provider, model);
        spent.items.push((model, usd));
        spent.by_day.push((record.time - record.time % DAY_MS, usd));
        spent.since = Some(spent.since.map_or(record.time, |s| s.min(record.time)));
    }
    let mut last_run: HashMap<&str, i64> = HashMap::new();
    for run in &rows.runs {
        let last = last_run.entry(&run.session_id).or_insert(run.finished_at);
        *last = run.finished_at.max(*last);
    }
    // What an agent reported beyond the records found for its session: a history that is gone
    // or may not be read, or one under an id given up before those were kept. The latter's
    // records are among the others', from the session's own time, so the amount comes out of them.
    // shortcut: a session that goes on in the next year without a history to read counts whole.
    for session in &rows.sessions {
        let found = found.get(session.id.as_str()).copied().unwrap_or(0.);
        let usd = session.cost_micros.unwrap_or(0) as f64 / 1e6 - found;
        if usd <= 0.005 || !(FROM..UNTIL).contains(&session.created_at) {
            continue;
        }
        spent
            .items
            .push((model_of(&session.provider, &session.model), usd));
        let at = session.created_at;
        spent.since = Some(spent.since.map_or(at, |s| s.min(at)));
        let (Some(provider), Some(end)) = (
            UsageProvider::from_id(&session.provider),
            last_run.get(session.id.as_str()),
        ) else {
            continue;
        };
        let mut over = usd;
        for (time, usd, by) in &mut elsewhere {
            if *by == provider && (at..=*end).contains(time) {
                let taken = usd.min(over);
                *usd -= taken;
                over -= taken;
            }
        }
    }
    let since = spent.since.unwrap_or(i64::MAX);
    spent.elsewhere = elsewhere
        .iter()
        .filter(|(at, ..)| *at >= since)
        .map(|(_, usd, _)| usd)
        .sum();
    spent.counts_other_tools = scanned;
    spent.complete = [
        UsageProvider::Claude,
        UsageProvider::Codex,
        UsageProvider::OpenCode,
        UsageProvider::Antigravity,
    ]
    .iter()
    .all(|p| settings.allowed(*p))
        && settings.access.values().all(|allowed| *allowed);
    spent
}

fn history(
    rows: &WrappedRows,
    records: &[Record],
    delegated: &[(String, String)],
    settled: Vec<String>,
) -> History {
    let sessions: HashMap<&str, &WrappedSession> =
        rows.sessions.iter().map(|s| (s.id.as_str(), s)).collect();
    // A session that names no model, such as "default", is named by its own history.
    let natives = by_native(&rows.sessions, &rows.past_natives);
    let mut recorded: HashMap<&str, HashMap<&str, usize>> = HashMap::new();
    for record in records {
        let Some(session) = natives.get(record.session.as_str()) else {
            continue;
        };
        *recorded
            .entry(&session.id)
            .or_default()
            .entry(&record.model)
            .or_default() += 1;
    }
    let models: HashMap<&str, (Option<Model>, Family)> = rows
        .sessions
        .iter()
        .map(|session| {
            let used = recorded
                .get(session.id.as_str())
                .and_then(|models| models.iter().max_by_key(|m| (*m.1, *m.0)))
                .map(|m| *m.0);
            let model = model_of(&session.provider, &session.model)
                .or_else(|| model_of(&session.provider, used?));
            let family = model.as_ref().map_or_else(
                || Family::of(&session.provider, &session.model),
                |m| m.family,
            );
            (session.id.as_str(), (model, family))
        })
        .collect();
    let children: HashSet<&str> = delegated.iter().map(|(_, child)| child.as_str()).collect();
    let prompts = rows
        .messages
        .iter()
        .filter(|message| {
            !rows.subagent_threads.contains(&message.thread_id)
                && !children.contains(message.thread_id.as_str())
        })
        .filter_map(|message| {
            let typed = written(&message.head, message.detail.as_deref())?;
            let (model, family) = models.get(message.session_id.as_str())?.clone();
            Some(Sent {
                thread: message.thread_id.clone(),
                at: message.created_at,
                typed,
                family,
                model,
            })
        })
        .collect();
    let turns = rows
        .runs
        .iter()
        // A run cut off by a quit is closed at the next start, however much later.
        .filter(|run| !run.interrupted || run.finished_at - run.started_at <= LONGEST_WORKING_RUN)
        .map(|run| Turn {
            thread: run.thread_id.clone(),
            start: run.started_at,
            end: run.finished_at,
        })
        .collect();
    let model_at = |session: &str| {
        sessions
            .get(session)
            .and_then(|_| models[session].0.clone())
    };
    let mut runs: HashMap<&str, Vec<&WrappedRun>> = HashMap::new();
    for run in &rows.runs {
        runs.entry(&run.thread_id).or_default().push(run);
    }
    let tasks = delegated
        .iter()
        .filter_map(|(parent, child)| {
            let first = runs
                .get(child.as_str())?
                .iter()
                .min_by_key(|run| run.started_at)?;
            let asking = runs
                .get(parent.as_str())
                .into_iter()
                .flatten()
                .filter(|run| run.started_at <= first.started_at)
                .max_by_key(|run| run.started_at);
            Some(Task {
                thread: parent.clone(),
                from: asking.and_then(|run| model_at(&run.session_id)),
                to: model_at(&first.session_id),
            })
        })
        .collect();
    History {
        prompts,
        settled,
        turns,
        tasks,
        spent: Spent::default(),
    }
}

type Cached = (PathBuf, String, Instant, Arc<WrappedReport>);
static CACHE: Mutex<Option<Cached>> = Mutex::new(None);

impl Engine {
    /// The user's year. Blocking: call it off the UI thread.
    pub fn wrapped(&self) -> Result<Arc<WrappedReport>> {
        let settings = self.settings()?;
        let store = &self.inner.store;
        let key = format!(
            "{:?} {:?} {:?}",
            store.wrapped_fingerprint()?,
            settings.settle_marks,
            settings.usage
        );
        let dir = self.data_dir().to_path_buf();
        let cache = || CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((at_dir, at_key, at, report)) = &*cache()
            && *at_dir == dir
            && *at_key == key
            && at.elapsed() < CACHE_TTL
        {
            return Ok(report.clone());
        }
        let rows = store.wrapped_rows(FROM, UNTIL)?;
        // The histories Usage may read. Without them the story has less, not none.
        let scan = self.scan_usage().unwrap_or_else(|error| {
            log::warn!("wrapped: the usage histories could not be read: {error}");
            Default::default()
        });
        let delegated: Vec<(String, String)> = self
            .delegated_tasks()
            .unwrap_or_default()
            .into_iter()
            .map(|task| (task.parent.0, task.child.0))
            .collect();
        let settled = settings
            .settle_marks
            .iter()
            .filter(|(_, mark)| mark.settled && (FROM..UNTIL).contains(&mark.at))
            .map(|(thread, _)| thread.clone())
            .collect();
        let mut history = history(&rows, &scan.records, &delegated, settled);
        history.spent = spent(
            &rows,
            &scan.records,
            &settings.usage,
            !scan.sources.is_empty(),
        );
        let mut report = build(&history, TimeZone::system());
        let shown = report
            .away
            .iter()
            .flat_map(|away| away.spans.iter().map(|span| &span.0))
            .chain(report.longest_thread.iter().map(|t| &t.thread))
            .chain(
                report
                    .workday
                    .iter()
                    .flat_map(|day| day.threads.iter().map(|t| &t.0)),
            );
        let mut titles = HashMap::new();
        for thread in shown {
            if !titles.contains_key(thread)
                && let Ok(found) = self.thread_of(&ThreadId(thread.clone()))
            {
                titles.insert(thread.clone(), found.title);
            }
        }
        report.thread_titles = titles;
        let report = Arc::new(report);
        *cache() = Some((dir, key, Instant::now(), report.clone()));
        Ok(report)
    }

    /// Whether the gift in the sidebar still has its dot: there is a year to show and it was
    /// never opened.
    pub fn wrapped_unopened(&self) -> bool {
        let store = &self.inner.store;
        matches!(store.get_setting(OPENED_KEY), Ok(None))
            && store
                .wrapped_fingerprint()
                .is_ok_and(|[_, _, finished, _]| (FROM..UNTIL).contains(&finished))
    }

    pub fn mark_wrapped_opened(&self) -> Result<()> {
        Ok(self.inner.store.set_setting(OPENED_KEY, "1")?)
    }
}

#[cfg(test)]
#[path = "wrapped_tests.rs"]
mod tests;
