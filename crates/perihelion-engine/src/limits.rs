//! Spotting a turn that stopped on a usage or rate limit, so Perihelion can
//! carry on by itself once the limit resets.

use jiff::{Timestamp, civil, tz::TimeZone};
use perihelion_core::{ItemKind, ThreadId, TimestampMs};

use crate::{Engine, Result};

/// A turn that ended on a provider's usage or rate limit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LimitHit {
    /// When the provider said the limit lifts, if it said.
    pub resets_at: Option<TimestampMs>,
    /// The words that showed the limit, for the notice.
    pub message: String,
}

/// Words in an error that mean "wait and try again".
const ERROR_SIGNS: &[&str] = &[
    "usage limit",
    "rate limit",
    "rate_limit",
    "limit reached",
    "hit your limit",
    "quota exceeded",
    "exceeded your current quota",
    "resource_exhausted",
    "resource exhausted",
    "too many requests",
    "429 too many",
    "status 429",
    "status: 429",
    "status code 429",
    "code 429",
    "code: 429",
    "http 429",
    "error 429",
    "error: 429",
    "(429)",
    "\"429\"",
    "overloaded_error",
    "is overloaded",
    "overloaded error",
    "overloaded, please",
    "error: overloaded",
];

/// Whole error texts that mean "wait", too short to carry a phrase above.
fn bare_limit_error(lower: &str) -> bool {
    let trimmed = lower.trim().trim_end_matches(['.', '!']);
    trimmed == "overloaded"
        || trimmed.starts_with("429 ")
        || trimmed.starts_with("429:")
        || trimmed == "429"
}

/// Stricter words for a short assistant message, which may otherwise just
/// be talking about rate limiting in the user's code.
const MESSAGE_SIGNS: &[&str] = &[
    "usage limit reached",
    "limit reached|",
    "-hour limit reached",
    "weekly limit reached",
    "hit your limit",
    "limit will reset",
    "limit resets",
];

/// Longest assistant message still read as a limit notice.
const NOTICE_MAX_CHARS: usize = 300;

/// "You've hit your session limit", "… weekly limit" and the like.
fn hit_your_limit(lower: &str) -> bool {
    lower.split_once("hit your ").is_some_and(|(_, rest)| {
        let sentence = rest.split(['\n', '.', '\u{b7}']).next().unwrap_or_default();
        sentence.split_whitespace().any(|word| word == "limit")
    })
}

/// The limit `text` reports, if it reports one. `is_error` loosens the test
/// for an agent's error, which can't be ordinary talk. `now` is when it was
/// said, which dates waits such as "try again in 5 minutes" or "resets 3pm".
pub fn limit_hit(text: &str, is_error: bool, now: TimestampMs) -> Option<LimitHit> {
    limit_hit_in(text, is_error, now, &TimeZone::system())
}

/// [`limit_hit`] on a computer whose time zone is `local`.
fn limit_hit_in(
    text: &str,
    is_error: bool,
    now: TimestampMs,
    local: &TimeZone,
) -> Option<LimitHit> {
    let lower = text.to_lowercase();
    let signs = if is_error { ERROR_SIGNS } else { MESSAGE_SIGNS };
    if !is_error && text.chars().count() > NOTICE_MAX_CHARS {
        return None;
    }
    let opens = lower.trim_start();
    let hit = (is_error
        || opens.starts_with("you've hit your")
        || opens.starts_with("you\u{2019}ve hit your"))
        && hit_your_limit(&lower);
    if !hit
        && !signs.iter().any(|sign| lower.contains(sign))
        && !(is_error && bare_limit_error(&lower))
    {
        return None;
    }
    Some(LimitHit {
        resets_at: reset_time(&lower, now, local),
        message: text.trim().to_string(),
    })
}

/// When the limit lifts: a time the adapter gave, an epoch after `|` (Claude
/// Code's form), a relative wait ("try again in 20 minutes") or a clock time
/// ("resets 3pm (Europe/Berlin)", "try again at 3:37 PM").
fn reset_time(lower: &str, now: TimestampMs, local: &TimeZone) -> Option<TimestampMs> {
    if let Some((_, rest)) = lower.rsplit_once("resets at ")
        && let Some(word) = rest.split_whitespace().next()
        && let Ok(at) = word
            .trim_end_matches('.')
            .to_uppercase()
            .parse::<Timestamp>()
    {
        return Some(at.as_millisecond()).filter(|at| *at > now);
    }
    if let Some((_, rest)) = lower.rsplit_once('|') {
        let digits: String = rest
            .trim()
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        if let Ok(value) = digits.parse::<i64>() {
            // Seconds or milliseconds since the epoch.
            let ms = if digits.len() >= 13 {
                value
            } else {
                value * 1000
            };
            if ms > now {
                return Some(ms);
            }
        }
    }
    for lead in [
        "try again in",
        "retry in",
        "retry after",
        "resets in",
        "reset in",
    ] {
        let Some(at) = lower.find(lead) else { continue };
        let rest = lower[at + lead.len()..].trim_start();
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        let Ok(count) = digits.parse::<i64>() else {
            continue;
        };
        let unit = rest[digits.len()..].trim_start();
        let seconds = if unit.starts_with('h') {
            count * 3600
        } else if unit.starts_with("ms") {
            return Some(now + count);
        } else if unit.starts_with('m') {
            count * 60
        } else {
            count
        };
        return Some(now + seconds * 1000);
    }
    // Codex names the day unless it is today, and leaves out the seconds, so
    // the next minute is the first one past the reset.
    // "Try again at 3:37 PM", but "Try again Sep 14 at 7:20 PM".
    let codex = ["try again at ", "try again "].iter().find_map(|lead| {
        let (_, rest) = lower.split_once(lead)?;
        clock_time(rest, now, local, false)
    });
    if let Some(at) = codex {
        return Some(at + 60_000).filter(|at| *at > now);
    }
    ["resets at ", "reset at ", "resets "]
        .iter()
        .find_map(|lead| {
            let (_, rest) = lower.split_once(lead)?;
            clock_time(rest, now, local, true).filter(|at| *at > now)
        })
}

/// "3pm", "3:37 pm", "dec 30, 3pm" or "nov 11th, 2026 3:37 pm", then maybe a
/// zone in brackets. Without a day it is today's, or with `rolls` tomorrow's
/// once today's has passed.
fn clock_time(text: &str, now: TimestampMs, local: &TimeZone, rolls: bool) -> Option<TimestampMs> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let digits = |text: &mut &str| -> Option<i16> {
        let end = text.bytes().take_while(u8::is_ascii_digit).count();
        let (number, rest) = text.split_at(end);
        *text = rest;
        number.parse().ok()
    };
    let mut rest = text.trim_start();
    let month = MONTHS.iter().position(|month| rest.starts_with(month));
    let mut day = None;
    if month.is_some() {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_alphabetic());
        rest = rest.trim_start();
        day = Some(i8::try_from(digits(&mut rest)?).ok()?);
        for suffix in ["st", "nd", "rd", "th"] {
            rest = rest.strip_prefix(suffix).unwrap_or(rest);
        }
        rest = rest.trim_start_matches([',', ' ']);
    }
    let mut year = None;
    let mut after = rest;
    if month.is_some()
        && let Some(number) = digits(&mut after)
        && number > 1000
    {
        year = Some(number);
        rest = after.trim_start_matches([',', ' ']);
    }
    rest = rest.strip_prefix("at ").unwrap_or(rest);
    let hour = digits(&mut rest)?;
    let mut minute = 0;
    if let Some(after) = rest.strip_prefix(':') {
        rest = after;
        minute = digits(&mut rest)?;
    }
    rest = rest.trim_start();
    let noon = match rest.get(..2)? {
        "am" => 0,
        "pm" => 12,
        _ => return None,
    };
    if !(1..=12).contains(&hour) || !(0..60).contains(&minute) {
        return None;
    }
    let zone = match rest[2..].trim_start().strip_prefix('(') {
        // A zone this computer does not know is not guessed at.
        Some(named) => TimeZone::get(named.split_once(')')?.0).ok()?,
        None => local.clone(),
    };
    let today = Timestamp::from_millisecond(now)
        .ok()?
        .to_zoned_datetime(zone.clone());
    let (hour, minute) = (
        i8::try_from(hour % 12 + noon).ok()?,
        i8::try_from(minute).ok()?,
    );
    // The repeated hour of a clock change takes the later one, never early.
    let at = |date: civil::Date| -> Option<TimestampMs> {
        let time = civil::time(hour, minute, 0, 0);
        let zoned = zone
            .to_ambiguous_zoned_datetime(date.to_datetime(time))
            .later();
        Some(zoned.ok()?.timestamp().as_millisecond())
    };
    match (month, day) {
        (Some(month), Some(day)) => {
            let month = i8::try_from(month + 1).ok()?;
            let on = |year| civil::Date::new(year, month, day).ok().and_then(at);
            let found = on(year.unwrap_or(today.year()))?;
            // "Jan 2", said in December.
            if year.is_none() && found < now - 86_400_000 {
                return on(today.year() + 1);
            }
            Some(found)
        }
        _ => {
            let found = at(today.date())?;
            if rolls && found <= now {
                return at(today.date().tomorrow().ok()?);
            }
            Some(found)
        }
    }
}

/// Waits before each new try when the provider gave no reset time, as T3 Code
/// does: after the last one it is left to the user.
const RETRY_MINUTES: [i64; 3] = [2, 5, 15];

/// Margin after a stated reset time, for clocks that disagree a little.
const RESET_MARGIN_MS: i64 = 60_000;

/// When to try again: just after `resets_at` when it is still ahead,
/// otherwise the wait number `retry` (from 0). `None` once the waits are
/// used up.
pub fn resume_at(
    resets_at: Option<TimestampMs>,
    now: TimestampMs,
    retry: usize,
) -> Option<TimestampMs> {
    match resets_at.filter(|at| *at > now) {
        Some(at) => Some(at + RESET_MARGIN_MS),
        None => RETRY_MINUTES
            .get(retry)
            .map(|minutes| now + minutes * 60_000),
    }
}

impl Engine {
    /// The limit `thread_id`'s latest turn stopped on, if it stopped on one:
    /// an error from the agent, or a short closing message that reads as a
    /// limit notice.
    pub fn usage_limit_hit(&self, thread_id: &ThreadId) -> Result<Option<LimitHit>> {
        let items = self.inner.store.list_items(thread_id)?;
        let Some(last) = items.iter().map(|item| item.run_ordinal).max() else {
            return Ok(None);
        };
        let now = perihelion_core::now_ms();
        // Times are read from when they were said; one now past is dropped.
        let read = |item: &perihelion_core::Item, is_error| {
            let mut hit = limit_hit(&item.text, is_error, item.created_at)?;
            hit.resets_at = hit.resets_at.filter(|at| *at > now);
            Some(hit)
        };
        let latest: Vec<_> = items
            .iter()
            .filter(|item| item.run_ordinal == last)
            .collect();
        let error = latest
            .iter()
            .filter(|item| item.kind == ItemKind::Error)
            .find_map(|item| read(item, true));
        if error.is_some() {
            return Ok(error);
        }
        Ok(latest
            .iter()
            .rev()
            // A published page about limits is not the agent reporting one.
            .find(|item| {
                item.kind == ItemKind::AssistantMessage
                    && crate::html_render::html_render_of(item).is_none()
            })
            .and_then(|item| read(item, false)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: TimestampMs = 1_700_000_000_000;

    #[test]
    fn a_resume_waits_for_the_reset_or_tries_after_2_5_and_15_minutes() {
        assert_eq!(resume_at(Some(NOW + 600_000), NOW, 0), Some(NOW + 660_000));
        assert_eq!(resume_at(None, NOW, 0), Some(NOW + 120_000));
        assert_eq!(resume_at(Some(NOW - 5), NOW, 1), Some(NOW + 300_000));
        assert_eq!(resume_at(None, NOW, 2), Some(NOW + 900_000));
        assert_eq!(resume_at(None, NOW, 3), None);
    }

    #[test]
    fn errors_that_mean_wait_are_limits() {
        for text in [
            "Claude AI usage limit reached|1700003600",
            "429 Too Many Requests",
            "API Error: Rate limit exceeded, try again in 20 minutes",
            "RESOURCE_EXHAUSTED: quota exceeded for model",
            "Overloaded",
        ] {
            assert!(limit_hit(text, true, NOW).is_some(), "{text}");
        }
        assert!(limit_hit("permission denied writing src/a.rs", true, NOW).is_none());
    }

    #[test]
    fn a_429_or_overloaded_elsewhere_in_an_error_is_not_a_limit() {
        for text in [
            "SyntaxError: unexpected token at line 429",
            "tool call 4291 failed: file not found",
            "cannot pick between overloaded methods",
        ] {
            assert!(limit_hit(text, true, NOW).is_none(), "{text}");
        }
        for text in [
            "API Error: 429 {\"type\":\"error\"}",
            "request failed with status code 429",
            "API Error: Overloaded.",
            "{\"type\":\"overloaded_error\"}",
        ] {
            assert!(limit_hit(text, true, NOW).is_some(), "{text}");
        }
    }

    #[test]
    fn talk_about_rate_limits_in_code_is_not_a_limit() {
        assert!(limit_hit("I added a rate limit to the login handler.", false, NOW).is_none());
        assert!(limit_hit("5-hour limit reached \u{2219} resets 3pm", false, NOW).is_some());
        let long = format!("usage limit reached {}", "x".repeat(400));
        assert!(limit_hit(&long, false, NOW).is_none());
    }

    /// `NOW` is 2023-11-14 22:13:20 UTC.
    fn at(text: &str) -> TimestampMs {
        text.parse::<Timestamp>().unwrap().as_millisecond()
    }

    fn resets(text: &str) -> Option<TimestampMs> {
        let jakarta = TimeZone::get("Asia/Jakarta").unwrap();
        limit_hit_in(text, true, NOW, &jakarta).unwrap().resets_at
    }

    #[test]
    fn the_session_and_weekly_limits_are_limits() {
        for text in [
            "You've hit your session limit \u{b7} resets 3pm",
            "You\u{2019}ve hit your weekly limit",
            "You've hit your Opus weekly limit \u{b7} resets Dec 30, 3pm (Europe/Berlin)",
        ] {
            assert!(limit_hit(text, true, NOW).is_some(), "{text}");
            assert!(limit_hit(text, false, NOW).is_some(), "{text}");
        }
        let talk = "If you hit your session limit, log in again.";
        assert!(limit_hit(talk, false, NOW).is_none());
    }

    #[test]
    fn a_time_the_adapter_gave_is_taken_as_it_is() {
        let text = "Quota exceeded (code -32003). Resets at 2023-11-15T01:00:00.000Z";
        assert_eq!(resets(text), Some(at("2023-11-15T01:00:00Z")));
        // It goes before what the words say.
        let both =
            "You've hit your session limit \u{b7} resets 3pm. Resets at 2023-11-15T01:00:00Z";
        assert_eq!(resets(both), Some(at("2023-11-15T01:00:00Z")));
    }

    #[test]
    fn clock_times_are_read_in_their_zone_and_roll_over_to_tomorrow() {
        // 05:13 on the 15th in Jakarta: 3pm is later that day.
        let local = "You've hit your session limit \u{b7} resets 3pm";
        assert_eq!(resets(local), Some(at("2023-11-15T08:00:00Z")));
        // 23:13 in Berlin: 11:30pm is today, 3am is tomorrow.
        let tonight = "You've hit your session limit \u{b7} resets 11:30pm (Europe/Berlin)";
        assert_eq!(resets(tonight), Some(at("2023-11-14T22:30:00Z")));
        let tomorrow = "You've hit your session limit \u{b7} resets 3am (Europe/Berlin)";
        assert_eq!(resets(tomorrow), Some(at("2023-11-15T02:00:00Z")));
        let dated = "You've hit your weekly limit \u{b7} resets Nov 17, 9am (UTC)";
        assert_eq!(resets(dated), Some(at("2023-11-17T09:00:00Z")));
        let next_year = "You've hit your weekly limit \u{b7} resets Jan 2 at 9am (UTC)";
        assert_eq!(resets(next_year), Some(at("2024-01-02T09:00:00Z")));
        let unknown = "You've hit your weekly limit \u{b7} resets 9am (Mars/Olympus)";
        assert_eq!(resets(unknown), None);
    }

    #[test]
    fn garbage_gives_no_time_and_the_repeated_hour_is_the_later_one() {
        for when in [
            "resets 3:99pm",
            "resets 13pm",
            "resets 0am",
            "resets 99999999999999999999pm",
            "resets Feb 30, 3pm",
            "resets Nov 17, 30000 3pm",
            "resets 3\u{e9}",
            "resets Nov",
            "resets at banana",
        ] {
            let text = format!("You've hit your weekly limit \u{b7} {when}");
            assert_eq!(resets(&text), None, "{when}");
        }
        // 2:30 happens twice in Berlin that night: never early.
        let twice =
            "You've hit your weekly limit \u{b7} resets Oct 27, 2024 2:30am (Europe/Berlin)";
        assert_eq!(resets(twice), Some(at("2024-10-27T01:30:00Z")));
    }

    #[test]
    fn codex_says_when_to_try_again_to_the_minute() {
        let today = "You\u{2019}ve hit your usage limit. Try again at 3:37 PM.";
        assert_eq!(resets(today), Some(at("2023-11-15T08:38:00Z")));
        let dated = "You've hit your usage limit. Try again at Nov 17th, 2023 12:05 AM.";
        assert_eq!(resets(dated), Some(at("2023-11-16T17:06:00Z")));
        let bare = "You've hit your usage limit. Try again Nov 17 at 7:20 PM.";
        assert_eq!(resets(bare), Some(at("2023-11-17T12:21:00Z")));
        // Words after "try again" that are no time leave the rest to be read.
        let later = "Usage limit reached, try again later. Resets 3:37 pm";
        assert_eq!(resets(later), Some(at("2023-11-15T08:37:00Z")));
        // Without a day it is today, so a past one says nothing.
        let past = "You've hit your usage limit. Try again at 1:00 AM.";
        assert_eq!(resets(past), None);
    }

    #[test]
    fn reset_times_are_read_when_given() {
        let epoch = limit_hit("Claude AI usage limit reached|1700003600", true, NOW);
        assert_eq!(epoch.unwrap().resets_at, Some(1_700_003_600_000));
        let relative = limit_hit("rate limit hit, try again in 20 minutes", true, NOW);
        assert_eq!(relative.unwrap().resets_at, Some(NOW + 20 * 60_000));
        let seconds = limit_hit("429: retry after 30s", true, NOW);
        assert_eq!(seconds.unwrap().resets_at, Some(NOW + 30_000));
        let hours = limit_hit("usage limit reached, resets in 2 hours", true, NOW);
        assert_eq!(hours.unwrap().resets_at, Some(NOW + 2 * 3_600_000));
        // A time already past, or none, leaves it to the caller.
        let past = limit_hit("usage limit reached|1600000000", true, NOW);
        assert_eq!(past.unwrap().resets_at, None);
        assert_eq!(limit_hit("429", true, NOW).unwrap().resets_at, None);
    }
}
