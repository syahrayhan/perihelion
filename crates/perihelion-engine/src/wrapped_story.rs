//! The slides of Wrapped in order, after T3 Code's `slides.tsx` (MIT): the same
//! words, and each one's picture as plain bars.

use jiff::civil::Date;

use crate::usage::format_usd;
use crate::wrapped::{Family, Title, Unit, WrappedReport};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlideId {
    Start,
    Families,
    MainModel,
    Spend,
    Machines,
    Launches,
    Handoffs,
    Hours,
    PromptsPerDay,
    Agents,
    Away,
    LongestThread,
    Workday,
    Title,
    Finale,
}

/// A bar standing up: parts from the bottom, each a share of the full height.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Column {
    pub parts: Vec<(Option<Family>, f32)>,
    /// The one the sentence speaks of.
    pub hot: bool,
    pub hint: String,
}

/// A named bar lying down.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bar {
    pub label: String,
    pub value: String,
    pub share: f32,
    pub family: Option<Family>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Chart {
    #[default]
    None,
    Columns {
        columns: Vec<Column>,
        from: String,
        to: String,
    },
    Bars(Vec<Bar>),
    /// Runs as start and end shares of the width, with what each one says on hover.
    Lanes {
        lanes: Vec<Vec<(f32, f32, String)>>,
        from: String,
        to: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Slide {
    pub id: SlideId,
    /// The sentence in runs; the marked ones are in the accent colour.
    pub title: Vec<(String, bool)>,
    pub line: Option<String>,
    pub chart: Chart,
    /// The families whose colours the chart uses.
    pub legend: Vec<Family>,
    pub note: Option<String>,
}

impl Slide {
    fn new(id: SlideId, title: &[(&str, bool)]) -> Self {
        Self {
            id,
            title: title
                .iter()
                .map(|(text, hot)| ((*text).to_owned(), *hot))
                .collect(),
            line: None,
            chart: Chart::None,
            legend: Vec::new(),
            note: None,
        }
    }

    /// The sentence as one string.
    pub fn sentence(&self) -> String {
        self.title.iter().map(|run| run.0.as_str()).collect()
    }
}

/// "12,345"
pub fn grouped(n: usize) -> String {
    let digits = n.to_string();
    let mut text = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

fn plural(n: usize, one: &str, other: &str) -> String {
    format!("{} {}", grouped(n), if n == 1 { one } else { other })
}

/// Whole dollars.
fn dollars(usd: f64) -> String {
    let whole = format_usd(usd.round());
    whole.strip_suffix(".00").unwrap_or(&whole).to_owned()
}

fn long_day(day: Date) -> String {
    day.strftime("%B %-d").to_string()
}

pub fn short_day(day: Date) -> String {
    day.strftime("%b %-d").to_string()
}

/// "December 14 – 19"
fn long_days(first: Date, last: Date) -> String {
    if first == last {
        long_day(first)
    } else if first.month() == last.month() {
        format!("{} – {}", long_day(first), last.day())
    } else {
        format!("{} – {}", long_day(first), long_day(last))
    }
}

/// "3 PM"
pub fn hour_label(hour: usize) -> String {
    let hour = hour % 24;
    let half = if hour < 12 { "AM" } else { "PM" };
    format!("{} {half}", (hour + 11) % 12 + 1)
}

fn period_label(start: Date, unit: Unit) -> String {
    match unit {
        Unit::Month => start.strftime("%B").to_string(),
        _ => long_day(start),
    }
}

fn axis_label(start: Date, unit: Unit) -> String {
    match unit {
        Unit::Month => start.strftime("%b").to_string(),
        _ => short_day(start),
    }
}

/// A share of the whole, as a height or width.
fn of(value: f64, most: f64) -> f32 {
    if most > 0. {
        (value / most).clamp(0., 1.) as f32
    } else {
        0.
    }
}

fn column(share: f32, hot: bool, hint: String) -> Column {
    Column {
        parts: vec![(None, share)],
        hot,
        hint,
    }
}

fn clock(ms: i64) -> String {
    let at = jiff::Timestamp::from_millisecond(ms).unwrap_or(jiff::Timestamp::UNIX_EPOCH);
    let time = jiff::tz::TimeZone::system().to_datetime(at);
    crate::clock::time_of_day(time.hour().into(), time.minute().into())
}

/// Runs that do not overlap share a lane, earliest first.
fn lanes(spans: &[(i64, i64, String)], from: i64, to: i64) -> Vec<Vec<(f32, f32, String)>> {
    let mut spans: Vec<_> = spans.to_vec();
    spans.sort();
    let mut ends: Vec<i64> = Vec::new();
    let mut lanes: Vec<Vec<(f32, f32, String)>> = Vec::new();
    let width = (to - from).max(1) as f64;
    for (start, end, hint) in spans {
        let free = ends.iter().position(|taken| *taken <= start);
        let lane = free.unwrap_or_else(|| {
            ends.push(0);
            lanes.push(Vec::new());
            lanes.len() - 1
        });
        ends[lane] = end;
        lanes[lane].push((
            of((start - from) as f64, width),
            of((end - from) as f64, width),
            hint,
        ));
    }
    lanes
}

fn start(report: &WrappedReport) -> Option<Slide> {
    let since = report.since?;
    let prompts = plural(report.prompts, "prompt", "prompts");
    let mut slide = Slide::new(
        SlideId::Start,
        &[
            (&prompts, true),
            (&format!(" since {}.", long_day(since)), false),
        ],
    );
    let most = report.daily.iter().map(|d| d.1).max().unwrap_or(0);
    let last = report.daily.last()?.0;
    // A line for each day of a week at least, so one or two days are not giant blocks.
    let week = last.checked_sub(jiff::Span::new().days(6)).unwrap_or(last);
    let first = since.min(week);
    let by_day: std::collections::HashMap<Date, usize> = report.daily.iter().copied().collect();
    let columns = std::iter::successors(Some(first), |day| day.tomorrow().ok())
        .take_while(|day| *day <= last)
        .map(|day| {
            let n = by_day.get(&day).copied().unwrap_or(0);
            let hint = format!("{}: {}", short_day(day), plural(n, "prompt", "prompts"));
            column(of(n as f64, most as f64), day == since, hint)
        })
        .collect();
    slide.chart = Chart::Columns {
        columns,
        from: short_day(first),
        to: short_day(last),
    };
    Some(slide)
}

fn families(report: &WrappedReport) -> Option<Slide> {
    let periods = report.families.as_ref()?;
    let leading = |shares: &std::collections::BTreeMap<Family, f64>| {
        let mut best = (Family::Claude, 0.);
        for family in Family::ALL {
            let share = shares.get(&family).copied().unwrap_or(0.);
            if share > best.1 {
                best = (family, share);
            }
        }
        best.0
    };
    let led: Vec<Family> = periods
        .iter()
        .filter_map(|p| p.1.as_ref().map(leading))
        .collect();
    // A story led by an unnamed lab has nobody to name.
    if led.is_empty() || led.contains(&Family::Other) {
        return None;
    }
    let switches = led.windows(2).filter(|w| w[0] != w[1]).count();
    let mut leaders: Vec<Family> = Family::ALL
        .into_iter()
        .filter(|f| led.contains(f))
        .collect();
    leaders.sort_by_key(|f| std::cmp::Reverse(led.iter().filter(|l| *l == f).count()));
    let mut slide = match leaders[..] {
        [a, b, ..] => {
            let switched = match switches {
                1 => "once".to_owned(),
                2 => "twice".to_owned(),
                n => format!("{n} times"),
            };
            Slide::new(
                SlideId::Families,
                &[
                    (a.name(), true),
                    (" or ", false),
                    (b.name(), true),
                    (&format!("? You switched {switched}."), false),
                ],
            )
        }
        _ => Slide::new(
            SlideId::Families,
            &[
                ("You stuck with ", false),
                (led[0].name(), true),
                (".", false),
            ],
        ),
    };
    let columns = periods
        .iter()
        .map(|(start, shares)| {
            let parts: Vec<(Option<Family>, f32)> = shares.as_ref().map_or_else(Vec::new, |s| {
                s.iter()
                    .map(|(family, share)| (Some(*family), *share as f32))
                    .collect()
            });
            let named: Vec<String> = shares
                .iter()
                .flatten()
                .map(|(family, share)| format!("{} {:.0}%", family.name(), share * 100.))
                .collect();
            Column {
                hint: format!("{}: {}", axis_label(*start, report.unit), named.join(", ")),
                parts,
                hot: false,
            }
        })
        .collect();
    slide.chart = Chart::Columns {
        columns,
        from: axis_label(periods.first()?.0, report.unit),
        to: axis_label(periods.last()?.0, report.unit),
    };
    slide.legend = Family::ALL
        .into_iter()
        .filter(|family| {
            periods.iter().any(|p| {
                p.1.as_ref()
                    .is_some_and(|s| s.get(family).copied().unwrap_or(0.) >= 0.01)
            })
        })
        .collect();
    Some(slide)
}

fn main_model(report: &WrappedReport) -> Option<Slide> {
    let main = report.main_model.as_ref()?;
    let (top, days) = main.ranking.first()?;
    let mut slide = Slide::new(
        SlideId::MainModel,
        &[
            (&top.name, true),
            (
                &format!(" was your main model for {}.", plural(*days, "day", "days")),
                false,
            ),
        ],
    );
    slide.line = main
        .ranking
        .get(1)
        .filter(|second| second.1 == *days)
        .map(|second| format!("So was {}.", second.0.name));
    slide.chart = Chart::Bars(
        main.ranking
            .iter()
            .take(5)
            .map(|(model, n)| Bar {
                label: model.name.clone(),
                value: plural(*n, "day", "days"),
                share: of(*n as f64, *days as f64),
                family: Some(model.family),
            })
            .collect(),
    );
    Some(slide)
}

fn spend(report: &WrappedReport) -> Option<Slide> {
    let spend = report.spend.as_ref()?;
    let mut slide = Slide::new(
        SlideId::Spend,
        &[
            ("You ran at least ", false),
            (&dollars(spend.total), true),
            (" worth of agents in Perihelion.", false),
        ],
    );
    // Costs the agents reported carry no day of their own, so one day means "since".
    let period = if spend.since == spend.until {
        format!("Since {}", long_day(spend.since))
    } else {
        long_days(spend.since, spend.until)
    };
    slide.line = Some(match (spend.contrast, spend.peak_day) {
        (Some((sent, costly, share)), Some((day, usd))) => format!(
            "You prompted {} most, but {} was {:.0}% of the spend. Peak day: {} on {}.",
            sent.name(),
            costly.name(),
            share * 100.,
            dollars(usd),
            long_day(day)
        ),
        (_, Some((day, usd))) => format!(
            "{period} at API prices. Peak day: {} on {}.",
            dollars(usd),
            long_day(day)
        ),
        _ => format!("{period}, at API prices. Not what you paid."),
    });
    let rest = (spend.rest >= 1.).then(|| ("The rest".to_owned(), None, spend.rest));
    let columns: Vec<(String, Option<Family>, f64)> = spend
        .models
        .iter()
        .map(|(model, usd)| (model.name.clone(), Some(model.family), *usd))
        .chain(rest)
        .collect();
    let most = columns.iter().map(|c| c.2).fold(1., f64::max);
    slide.chart = Chart::Bars(
        columns
            .into_iter()
            .map(|(label, family, usd)| Bar {
                label,
                value: dollars(usd),
                share: of(usd, most),
                family,
            })
            .collect(),
    );
    Some(slide)
}

fn machines(report: &WrappedReport) -> Option<Slide> {
    let spend = report.spend.as_ref()?;
    let machine = report.machine?;
    let share = format!("{:.0}%", of(machine.here, machine.usd) * 100.);
    let total = dollars(machine.usd);
    let mut slide = if machine.complete {
        Slide::new(
            SlideId::Machines,
            &[
                ("All your tools came to ", false),
                (&total, true),
                (". ", false),
                (&share, true),
                (" was in Perihelion.", false),
            ],
        )
    } else {
        Slide::new(
            SlideId::Machines,
            &[
                ("Your tools came to at least ", false),
                (&total, true),
                (".", false),
            ],
        )
    };
    slide.line = Some(format!(
        "You spent {} in Perihelion in the last 30 days.",
        dollars(spend.recent)
    ));
    slide.chart = Chart::Bars(vec![Bar {
        label: "This computer".to_owned(),
        value: if machine.usd - machine.here >= 1. {
            format!("{share} in Perihelion")
        } else {
            "Perihelion only".to_owned()
        },
        share: of(machine.here, machine.usd),
        family: None,
    }]);
    slide.note = Some(format!(
        "At API prices since {}, not what you paid.",
        long_day(spend.since)
    ));
    Some(slide)
}

fn launches(report: &WrappedReport) -> Option<Slide> {
    let list = report.launches.as_ref()?;
    let hours = |launch: &(crate::wrapped::Model, i64, i64)| (launch.2 - launch.1) as f64 / 3.6e6;
    let waited = |h: f64| {
        if h <= 1. {
            "under an hour".to_owned()
        } else if h < 48. {
            plural(h.round() as usize, "hour", "hours")
        } else {
            plural((h / 24.).round() as usize, "day", "days")
        }
    };
    let quickest = list.first()?;
    let name = quickest.0.name.as_str();
    let mut slide = if hours(quickest) <= 1. {
        Slide::new(
            SlideId::Launches,
            &[
                ("You tried ", false),
                (name, false),
                (" ", false),
                ("within the hour", true),
                (".", false),
            ],
        )
    } else {
        Slide::new(
            SlideId::Launches,
            &[
                ("It took you ", false),
                (&waited(hours(quickest)), true),
                (&format!(" to try {name}."), false),
            ],
        )
    };
    let most = list.iter().take(8).map(hours).fold(36., f64::max);
    slide.chart = Chart::Bars(
        list.iter()
            .take(8)
            .map(|launch| Bar {
                label: launch.0.name.clone(),
                value: waited(hours(launch)),
                // The first hours and the later weeks both need room.
                share: of(hours(launch).ln_1p(), most.ln_1p()),
                family: Some(launch.0.family),
            })
            .collect(),
    );
    slide.note = Some("From launch to your first prompt.".to_owned());
    Some(slide)
}

/// "Opus 5.5" is "Opus" and "GPT-6.1 Sol" is "Sol", as people say them.
fn nickname(name: &str) -> &str {
    name.split(' ')
        .rfind(|word| !word.bytes().any(|b| b.is_ascii_digit()))
        .unwrap_or(name)
}

fn handoffs(report: &WrappedReport) -> Option<Slide> {
    let pairs = report.handoffs.as_ref()?;
    let (from, to, _) = pairs.first()?;
    let (mut giver, mut taker) = (nickname(&from.name), nickname(&to.name));
    if giver == taker {
        (giver, taker) = (&from.name, &to.name);
    }
    let mut slide = Slide::new(
        SlideId::Handoffs,
        &[
            (taker, false),
            (" works for ", false),
            (giver, true),
            (".", false),
        ],
    );
    let most = pairs[0].2;
    slide.chart = Chart::Bars(
        pairs
            .iter()
            .map(|(from, to, tasks)| Bar {
                label: format!("{} → {}", from.name, to.name),
                value: plural(*tasks, "task", "tasks"),
                share: of(*tasks as f64, most as f64),
                family: Some(from.family),
            })
            .collect(),
    );
    Some(slide)
}

fn hours(report: &WrappedReport) -> Option<Slide> {
    let hours = report.hours.as_ref()?;
    let busiest = hour_label(hours.busiest);
    let mut slide = match hours.quiet {
        Some((from, length)) => {
            let mut slide = Slide::new(
                SlideId::Hours,
                &[
                    ("You barely prompt from ", false),
                    (
                        &format!("{} to {}", hour_label(from), hour_label(from + length)),
                        true,
                    ),
                    (".", false),
                ],
            );
            slide.line = Some(format!("You’re busiest at {busiest}."));
            slide
        }
        None => {
            let mut slide = Slide::new(
                SlideId::Hours,
                &[(&busiest, true), (" is your hour.", false)],
            );
            slide.line = hours
                .prompts
                .iter()
                .all(|n| *n > 0)
                .then(|| "There’s no time of day you don’t prompt.".to_owned());
            slide
        }
    };
    let most = hours.prompts.iter().copied().max().unwrap_or(0);
    slide.chart = Chart::Columns {
        columns: hours
            .prompts
            .iter()
            .enumerate()
            .map(|(hour, n)| {
                let hint = format!("{}: {}", hour_label(hour), plural(*n, "prompt", "prompts"));
                column(of(*n as f64, most as f64), hour == hours.busiest, hint)
            })
            .collect(),
        from: hour_label(0),
        to: hour_label(23),
    };
    Some(slide)
}

fn prompts_per_day(report: &WrappedReport) -> Option<Slide> {
    let trend = report.prompts_per_day.as_ref()?;
    let value = |at: usize| trend.bars[at].1.unwrap_or(0.).round() as usize;
    let name = |at: usize| period_label(trend.bars[at].0, report.unit);
    let mut slide = match trend.changed_from {
        None => {
            let mut slide = Slide::new(
                SlideId::PromptsPerDay,
                &[
                    ("At your peak you sent ", false),
                    (&plural(value(trend.peak), "prompt", "prompts"), true),
                    (" a day.", false),
                ],
            );
            slide.line = Some(format!("That was {}.", name(trend.peak)));
            slide
        }
        Some(from) => {
            let mut slide = Slide::new(
                SlideId::PromptsPerDay,
                &[
                    ("You went from ", false),
                    (
                        &format!(
                            "{} to {}",
                            grouped(value(from)),
                            grouped(value(trend.latest))
                        ),
                        true,
                    ),
                    (" prompts a day.", false),
                ],
            );
            slide.line = Some(format!("{} to {}.", name(from), name(trend.latest)));
            slide
        }
    };
    let most = trend.bars.iter().filter_map(|b| b.1).fold(0., f64::max);
    let named = [trend.changed_from.unwrap_or(trend.peak), trend.latest];
    slide.chart = Chart::Columns {
        columns: trend
            .bars
            .iter()
            .enumerate()
            .map(|(at, bar)| {
                let hot = match trend.changed_from {
                    Some(_) => named.contains(&at),
                    None => at == trend.peak,
                };
                let hint = bar.1.map_or_else(String::new, |v| {
                    format!("{}: {:.0} a day", axis_label(bar.0, report.unit), v)
                });
                column(of(bar.1.unwrap_or(0.), most), hot, hint)
            })
            .collect(),
        from: axis_label(trend.bars.first()?.0, report.unit),
        to: axis_label(trend.bars.last()?.0, report.unit),
    };
    Some(slide)
}

fn agents(report: &WrappedReport) -> Option<Slide> {
    let shown = report.peak.len() >= 2 && report.away.is_none() && report.workday.is_none();
    let from = report.peak.iter().map(|s| s.0).min().filter(|_| shown)?;
    let to = report.peak.iter().map(|s| s.1).max()?;
    let mut slide = Slide::new(
        SlideId::Agents,
        &[
            ("You had ", false),
            (&plural(report.peak.len(), "agent", "agents"), true),
            (" running at once.", false),
        ],
    );
    let spans: Vec<(i64, i64, String)> = report
        .peak
        .iter()
        .map(|s| (s.0, s.1, format!("{} to {}", clock(s.0), clock(s.1))))
        .collect();
    slide.chart = Chart::Lanes {
        lanes: lanes(&spans, from, to),
        from: clock(from),
        to: clock(to),
    };
    Some(slide)
}

fn title_of<'a>(report: &'a WrappedReport, thread: &str) -> &'a str {
    report
        .thread_titles
        .get(thread)
        .map_or("A thread", String::as_str)
}

fn away(report: &WrappedReport) -> Option<Slide> {
    let away = report.away.as_ref()?;
    let spans: Vec<(i64, i64, String)> = away
        .spans
        .iter()
        .map(|s| (s.1, s.2, title_of(report, &s.0).to_owned()))
        .collect();
    let lanes = lanes(&spans, away.start, away.end);
    let mut slide = Slide::new(
        SlideId::Away,
        &[
            ("Your agents did ", false),
            (
                &format!("{} hours", grouped(away.agent_hours.round() as usize)),
                true,
            ),
            (" of work without you.", false),
        ],
    );
    let length = ((away.end - away.start) as f64 / 3.6e6).round() as usize;
    slide.line = Some(format!(
        "You sent no prompts for {length} hours. Up to {} agents kept working.",
        lanes.len()
    ));
    slide.chart = Chart::Lanes {
        lanes,
        from: clock(away.start),
        to: clock(away.end),
    };
    Some(slide)
}

fn longest_thread(report: &WrappedReport) -> Option<Slide> {
    let thread = report.longest_thread.as_ref()?;
    let mut slide = Slide::new(
        SlideId::LongestThread,
        &[
            ("One thread. ", false),
            (&plural(thread.prompts, "prompt", "prompts"), true),
            (".", false),
        ],
    );
    let (first, last) = (thread.days.first()?.0, thread.days.last()?.0);
    slide.line = Some(format!(
        "{}, {}",
        long_days(first, last),
        plural(thread.days.len(), "active day", "active days")
    ));
    let most = thread.days.iter().map(|d| d.1).max().unwrap_or(0);
    slide.chart = Chart::Columns {
        columns: thread
            .days
            .iter()
            .map(|(day, n)| {
                let noun = if *n == 1 { "prompt" } else { "prompts" };
                let hint = format!("{} {noun} on {}", grouped(*n), long_day(*day));
                column(of(*n as f64, most as f64), *n == most, hint)
            })
            .collect(),
        from: short_day(first),
        to: short_day(last),
    };
    slide.note = Some(title_of(report, &thread.thread).to_owned());
    Some(slide)
}

fn workday(report: &WrappedReport) -> Option<Slide> {
    let day = report.workday.as_ref()?;
    let mut slide = Slide::new(
        SlideId::Workday,
        &[
            ("Your agents worked ", false),
            (
                &format!("{} hours", grouped(day.agent_hours.round() as usize)),
                true,
            ),
            (" in one day.", false),
        ],
    );
    slide.line = Some(format!(
        "{}, {}",
        long_day(day.day),
        plural(day.threads.len(), "thread", "threads")
    ));
    let most = day.threads.first()?.1;
    slide.chart = Chart::Bars(
        day.threads
            .iter()
            .take(8)
            .map(|(thread, hours)| Bar {
                label: title_of(report, thread).to_owned(),
                value: format!("{hours:.1} h"),
                share: of(*hours, most),
                family: None,
            })
            .collect(),
    );
    Some(slide)
}

pub fn title_name(title: Title) -> &'static str {
    match title {
        Title::FreeAgent => "Free Agent",
        Title::Regular => "Regular",
    }
}

fn title(report: &WrappedReport) -> Option<Slide> {
    (report.prompts > 0).then(|| {
        let mut slide = Slide::new(
            SlideId::Title,
            &[("You’re the ", false), (title_name(report.title), true)],
        );
        slide.line = Some(format!("{} prompts this year.", grouped(report.prompts)));
        slide
    })
}

/// Which slides a year has enough history for, in order.
pub fn wrapped_slides(report: &WrappedReport) -> Vec<Slide> {
    let mut slides: Vec<Slide> = [
        start,
        families,
        main_model,
        spend,
        machines,
        launches,
        handoffs,
        hours,
        prompts_per_day,
        agents,
        away,
        longest_thread,
        workday,
        title,
    ]
    .iter()
    .filter_map(|slide| slide(report))
    .collect();
    slides.push(Slide::new(
        SlideId::Finale,
        &[("See you next year.", false)],
    ));
    slides
}
