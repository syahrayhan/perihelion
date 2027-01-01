//! `perihelion usage tokens` and `usage cost`: daily totals by model, UTC, in
//! the words of `t3 usage`.

use std::collections::{BTreeMap, HashSet};

use jiff::civil::Date;
use jiff::{Timestamp, tz::TimeZone};
use serde_json::{Value, json};

use super::{RateTable, Record, SourceState, Tokens, UsageSettings, report};
use crate::{Engine, Error, Result};

#[derive(Default)]
struct Bucket<'a> {
    tokens: Tokens,
    cost: f64,
    savings: f64,
    priced_cached: u64,
    records: u64,
    unpriced: u64,
    sessions: HashSet<&'a str>,
}

/// `YYYY-MM-DD`, a day the calendar has.
fn day(text: &str) -> Result<Date> {
    text.parse::<Date>()
        .ok()
        .filter(|date| date.to_string() == text)
        .ok_or_else(|| Error::Invalid("Expected a valid calendar date (YYYY-MM-DD).".into()))
}

fn tokens_value(tokens: &Tokens) -> Value {
    json!({
        "uncachedInputTokens": tokens.input,
        "cachedInputTokens": tokens.cached,
        "cacheCreationTokens": tokens.cache_write,
        "outputTokens": tokens.output,
        "reasoningTokens": tokens.reasoning,
    })
}

/// The report of the days from `since` to `until`, both counted.
fn summary(
    records: &[Record],
    settings: &UsageSettings,
    table: &RateTable,
    since: Date,
    until: Date,
    cost: bool,
) -> Value {
    let mut buckets: BTreeMap<(Date, &str, &str), Bucket> = BTreeMap::new();
    for record in records {
        let at = Timestamp::from_millisecond(record.time).unwrap_or(Timestamp::UNIX_EPOCH);
        let date = TimeZone::UTC.to_datetime(at).date();
        if date < since || date > until {
            continue;
        }
        let Some((model, priced)) = report::priced_record(settings, table, record) else {
            continue;
        };
        let bucket = buckets
            .entry((date, record.provider.id(), model))
            .or_default();
        bucket.tokens.add(&record.tokens);
        bucket.cost += priced.cost;
        bucket.records += 1;
        bucket.unpriced += u64::from(priced.unpriced);
        if let Some(savings) = priced.cache_savings.filter(|_| !priced.unpriced) {
            bucket.savings += savings;
            bucket.priced_cached += record.tokens.cached;
        }
        if !record.session.is_empty() {
            bucket.sessions.insert(&record.session);
        }
    }
    let rows: Vec<Value> = buckets
        .iter()
        .map(|((date, provider, model), bucket)| {
            json!({
                "day": date.to_string(),
                "provider": provider,
                "model": model,
                "totals": tokens_value(&bucket.tokens),
                "costUsd": bucket.cost,
                "cacheSavingsUsd": bucket.savings,
                "pricedCachedInputTokens": bucket.priced_cached,
                "records": bucket.records,
                "unpricedRecords": bucket.unpriced,
                "sessions": bucket.sessions.len(),
            })
        })
        .collect();
    let mut said = json!({
        "readAt": Timestamp::now().to_string(),
        "timeZone": "UTC",
        "sinceDay": since.to_string(),
        "untilDay": until.to_string(),
        "buckets": rows,
    });
    let all = buckets.values();
    if cost {
        let cached: u64 = all.clone().map(|b| b.tokens.cached).sum();
        let priced: u64 = all.clone().map(|b| b.priced_cached).sum();
        said["costKind"] = json!("api-equivalent");
        said["costUsd"] = json!(all.clone().map(|b| b.cost).sum::<f64>());
        said["cacheSavingsUsd"] = json!(all.clone().map(|b| b.savings).sum::<f64>());
        said["cacheSavingsStatus"] = json!(match () {
            () if buckets.is_empty() => "unavailable",
            () if priced >= cached => "complete",
            () if priced > 0 => "partial",
            () => "unavailable",
        });
        said["unpricedRecords"] = json!(all.map(|b| b.unpriced).sum::<u64>());
    } else {
        let mut totals = Tokens::default();
        all.for_each(|bucket| totals.add(&bucket.tokens));
        said["totals"] = tokens_value(&totals);
        said["totalTokens"] = json!(totals.total());
    }
    said
}

impl Engine {
    /// `perihelion usage tokens` or `cost`. Each day is today in UTC when not
    /// given. Reads the histories of the allowed agents: call it off the UI
    /// thread.
    ///
    /// # Errors
    /// Why the days are not a range, or the histories cannot be read.
    pub fn usage_days(
        &self,
        since: Option<&str>,
        until: Option<&str>,
        cost: bool,
    ) -> Result<Value> {
        let today = TimeZone::UTC.to_datetime(Timestamp::now()).date();
        let since = since.map(day).transpose()?.unwrap_or(today);
        let until = until.map(day).transpose()?.unwrap_or(today);
        if since > until {
            return Err(Error::Invalid("--since must not be after --until.".into()));
        }
        let scan = self.scan_usage()?;
        let settings = self.settings()?.usage;
        let mut said = summary(
            &scan.records,
            &settings,
            RateTable::built_in(),
            since,
            until,
            cost,
        );
        said["sources"] = scan
            .sources
            .iter()
            .map(|source| {
                json!({
                    "provider": source.provider.id(),
                    "path": source.path,
                    "status": match source.state {
                        SourceState::Ok => "ok",
                        SourceState::Partial => "partial",
                        SourceState::Hidden => "failed",
                    },
                    "scannedFiles": source.files,
                    "skippedFiles": source.skipped,
                    "malformedRecords": source.malformed,
                })
            })
            .collect();
        said["accessRequests"] = settings
            .unasked(&self.workspace_agents())
            .into_iter()
            .map(|provider| json!({"provider": provider.id()}))
            .collect();
        Ok(said)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_are_utc_and_both_counted_and_the_totals_add_up() {
        let at = |text: &str| text.parse::<Timestamp>().unwrap().as_millisecond();
        let record = |time: &str, session: &str| Record {
            time: at(time),
            model: "not-a-priced-model".into(),
            session: session.into(),
            tokens: Tokens {
                input: 10,
                cached: 5,
                cache_write: 2,
                output: 3,
                reasoning: 1,
            },
            ..Record::default()
        };
        let records = [
            record("2026-09-01T00:00:00Z", "a"),
            record("2026-09-01T23:59:59Z", "b"),
            record("2026-09-03T00:00:00Z", "a"),
            record("2026-08-31T23:59:59Z", "a"),
        ];
        let run = |cost| {
            summary(
                &records,
                &UsageSettings::default(),
                RateTable::built_in(),
                day("2026-09-01").unwrap(),
                day("2026-09-02").unwrap(),
                cost,
            )
        };
        let tokens = run(false);
        assert_eq!(tokens["buckets"].as_array().unwrap().len(), 1);
        assert_eq!(tokens["buckets"][0]["sessions"], 2);
        // Reasoning is part of output.
        assert_eq!(tokens["totalTokens"], 40);
        let cost = run(true);
        assert_eq!(cost["unpricedRecords"], 2);
        assert_eq!(cost["cacheSavingsStatus"], "unavailable");
        assert!(day("2026-02-30").is_err());
        assert!(day("20260901").is_err());
    }
}
