//! `perihelion usage limits`: what the app has read of the limits, in the shape
//! of `t3 usage limits`. It reads nothing and spends no reset.

use super::*;
use perihelion_engine::{AgentUsage, UsageWindow, is_plain_name};
use serde_json::{Value, json};
use time::format_description::well_known::Rfc3339;

fn iso(at: OffsetDateTime) -> Value {
    at.format(&Rfc3339).map_or(Value::Null, Value::from)
}

fn unix(seconds: i64) -> Value {
    OffsetDateTime::from_unix_timestamp(seconds).map_or(Value::Null, iso)
}

/// The account's windows and banked resets, or why there are none.
fn limits(at: OffsetDateTime, reading: &ProviderUsage) -> Result<Value, &'static str> {
    let (windows, credits) = match reading {
        ProviderUsage::Reported {
            windows, credits, ..
        } => (windows, credits),
        ProviderUsage::Unavailable { reason } => return Err(reason),
        ProviderUsage::Unsupported => return Err("This agent reports no limits."),
    };
    let windows: Vec<Value> = windows
        .iter()
        .map(|window| {
            let mut said = json!({"label": window.label});
            match window.amount {
                UsageAmount::UsedPercent(used) => {
                    said["usedPercent"] = json!(used);
                    said["remainingPercent"] = json!((100. - used.clamp(0., 100.)).round());
                }
                UsageAmount::RemainingPercent(left) => {
                    said["usedPercent"] = json!(100. - left.clamp(0., 100.));
                    said["remainingPercent"] = json!(left.clamp(0., 100.).round());
                }
                UsageAmount::RemainingCount(count) => said["remainingCount"] = json!(count),
            }
            if let Some(minutes) = window.window_minutes {
                said["windowDurationMins"] = json!(minutes);
            }
            if let Some(resets) = window.resets_at {
                said["resetsAt"] = unix(resets);
            }
            said
        })
        .collect();
    let mut said = json!({"checkedAt": iso(at), "windows": windows});
    if let Some(credits) = credits {
        said["resetCredits"] = json!({"availableCount": credits.available});
        if let Some(expires) = credits.expires_at {
            said["resetCredits"]["nextExpiresAt"] = unix(expires);
        }
    }
    Ok(said)
}

/// The windows a running agent reported itself.
fn reported(at: Option<OffsetDateTime>, snapshot: &AccountQuotaSnapshot) -> Option<Value> {
    let windows: Vec<Value> = snapshot
        .pools
        .iter()
        .flat_map(|pool| pool.meters.iter().map(move |meter| (pool, meter)))
        .take(MAX_METERS)
        .map(|(pool, meter)| {
            let label = [&pool.label, &meter.label, &meter.window]
                .into_iter()
                .flatten()
                .map(|part| public_label(part, "Limit"))
                .collect::<Vec<_>>()
                .join(" · ");
            let mut said = json!({"label": label});
            if let Some(used) = meter.used_percent {
                said["usedPercent"] = json!(used);
                said["remainingPercent"] = json!((100. - used.clamp(0., 100.)).round());
            }
            if let Some(resets) = &meter.resets_at {
                said["resetsAt"] = json!(public_label(resets, ""));
            }
            said
        })
        .collect();
    (!windows.is_empty())
        .then(|| json!({"checkedAt": at.map_or(Value::Null, iso), "windows": windows}))
}

/// The windows of a running agent's pools, and whether one that is used up means that a
/// task stops: of several pools, only when all are.
fn pool_windows(quota: &AccountQuotaSnapshot, now: i64) -> (Vec<UsageWindow>, bool) {
    let several = quota.pools.len() > 1;
    let (mut windows, mut used_up) = (Vec::new(), 0);
    for pool in &quota.pools {
        // Only a plain name, and only when there are pools to tell apart: an agent may
        // name one after the account.
        let name = (pool.label.as_ref()).filter(|name| several && is_plain_name(name));
        let before = windows.len();
        windows.extend(pool.meters.iter().filter_map(|meter| {
            let label: Vec<&str> = [name, meter.label.as_ref(), meter.window.as_ref()]
                .into_iter()
                .flatten()
                .map(String::as_str)
                .collect();
            let resets = (meter.resets_at.as_deref())
                .and_then(|at| OffsetDateTime::parse(at, &Rfc3339).ok());
            Some(UsageWindow {
                label: label.join(" · "),
                amount: UsageAmount::UsedPercent(meter.used_percent?),
                window_minutes: None,
                resets_at: resets.map(OffsetDateTime::unix_timestamp),
                overage_allowed: false,
            })
        }));
        used_up += usize::from(windows[before..].iter().any(|window| {
            matches!(window.amount, UsageAmount::UsedPercent(used) if used >= 100.)
                && window.resets_at.is_none_or(|at| at > now)
        }));
    }
    windows.truncate(MAX_METERS);
    (windows, !several || used_up == quota.pools.len())
}

impl Workspace {
    /// What a running agent of `choice` reported itself, with when.
    fn running_quota(
        &self,
        choice: &AgentChoice,
    ) -> Option<(Option<OffsetDateTime>, AccountQuotaSnapshot)> {
        match self.bound_quota(choice) {
            Some((_, live)) => {
                let at = live.quota.as_ref().and_then(|b| b.checked_at);
                Some((at, live.connection.cached_account_quota()?))
            }
            // Muse says its limits only while one of its chats runs.
            None if choice.provider == "muse" => (self.live.values())
                .filter(|live| live.provider == choice.provider)
                .find_map(|live| live.connection.cached_account_quota())
                .map(|quota| (None, quota)),
            None => None,
        }
    }

    /// The limits last read for `choice`, for agents to see while Settings lets them. Reads
    /// nothing.
    pub(in crate::workspace) fn agent_usage(&self, choice: &AgentChoice) -> Option<AgentUsage> {
        if !self.settings.agent_usage_limits_visible
            || !self.quota_allowed(&choice.provider_scope())
        {
            return None;
        }
        if let Some((at, reading)) = self.limits_reading_at(choice) {
            return Some(AgentUsage {
                checked_at: Some(at.unix_timestamp()),
                reading: reading.clone(),
                warns: true,
            });
        }
        let (at, quota) = self.running_quota(choice)?;
        let now = OffsetDateTime::now_utc().unix_timestamp();
        let (windows, warns) = pool_windows(&quota, now);
        Some(AgentUsage {
            checked_at: at.map(OffsetDateTime::unix_timestamp),
            reading: ProviderUsage::Reported {
                source: "running agent",
                windows,
                credits: None,
            },
            warns,
        })
    }

    pub(in crate::workspace) fn limits_report(&self) -> Value {
        let mut accounts = Vec::new();
        let mut notices = Vec::new();
        let mut seen = HashSet::new();
        for choice in &self.agents {
            let scope = choice.provider_scope();
            if !self.quota_allowed(&scope) || !seen.insert(scope.clone()) {
                continue;
            }
            let name = choice.label.clone();
            let found = match self.limits_reading_at(choice) {
                Some((at, reading)) => limits(at, reading).map(Some),
                None => Ok(self
                    .running_quota(choice)
                    .and_then(|(at, quota)| reported(at, &quota))),
            };
            match found {
                Ok(Some(limits)) => accounts.push(json!({
                    "id": scope,
                    "driver": choice.provider,
                    "displayName": name,
                    "limits": limits,
                })),
                Ok(None) => {}
                Err(reason) => notices.push(format!("{name}: {reason}")),
            }
        }
        let mut sources = Vec::new();
        for (at, reading) in self.configured_readings() {
            let label = public_label(&reading.name, "Usage source");
            if let Some(error) = &reading.error {
                notices.push(format!("{label}: {error}"));
            }
            let accounts: Vec<Value> = reading
                .accounts
                .iter()
                .filter_map(|account| {
                    let name = public_label(&account.label, "Account");
                    match limits(at, &account.usage) {
                        Ok(mut said) => {
                            said["id"] = json!(account.id);
                            said["label"] = json!(name);
                            Some(said)
                        }
                        Err(reason) => {
                            notices.push(format!("{label} · {name}: {reason}"));
                            None
                        }
                    }
                })
                .collect();
            sources.push(json!({
                "id": reading.source,
                "label": label,
                "checkedAt": iso(at),
                "accounts": accounts,
            }));
        }
        json!({
            "readAt": iso(OffsetDateTime::now_utc()),
            "cached": true,
            "accounts": accounts,
            "quotaSources": sources,
            "notices": notices,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn several_pools_are_named_and_warn_only_when_all_are_used_up() {
        let pool = |label: &str, used: f64| {
            json!({"poolId": label, "label": label,
                "meters": [{"meterId": "m", "window": "5h", "usedPercent": used}]})
        };
        let read = |pools: Vec<Value>| {
            let quota: AccountQuotaSnapshot =
                serde_json::from_value(json!({"pools": pools})).unwrap();
            let (windows, warns) = pool_windows(&quota, 0);
            let labels: Vec<String> = windows.into_iter().map(|window| window.label).collect();
            (labels, warns)
        };
        // One pool needs no name.
        assert_eq!(read(vec![pool("Pro", 100.)]), (vec!["5h".to_owned()], true));
        let (labels, warns) = read(vec![pool("Pro", 100.), pool("me@example.com", 10.)]);
        assert_eq!(labels, ["Pro · 5h", "5h"]);
        assert!(!warns, "the other may be the one the task draws from");
        assert!(read(vec![pool("Pro", 100.), pool("Max", 100.)]).1);
    }
}
