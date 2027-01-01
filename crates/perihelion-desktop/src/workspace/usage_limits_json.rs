//! `perihelion usage limits`: what the app has read of the limits, in the shape
//! of `t3 usage limits`. It reads nothing and spends no reset.

use super::*;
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

impl Workspace {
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
                None => {
                    let live = match self.bound_quota(choice) {
                        Some((_, live)) => live.connection.cached_account_quota().and_then(|q| {
                            reported(live.quota.as_ref().and_then(|b| b.checked_at), &q)
                        }),
                        // Muse says its limits only while one of its chats runs.
                        None if choice.provider == "muse" => self
                            .live
                            .values()
                            .filter(|live| live.provider == choice.provider)
                            .find_map(|live| live.connection.cached_account_quota())
                            .and_then(|quota| reported(None, &quota)),
                        None => None,
                    };
                    Ok(live)
                }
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
