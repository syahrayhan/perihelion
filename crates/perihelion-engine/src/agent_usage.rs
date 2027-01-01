//! What agents see of usage limits while "Agents see usage limits" is on, as T3 Code has it:
//! each window's name, what is left and when it resets. No account, mail, organisation or token.

use jiff::Timestamp;
use serde_json::{Value, json};

use crate::fallback_model::used_up;
use crate::{ProviderUsage, UsageAmount, UsageWindow};

/// What was last read of one account's limits.
#[derive(Clone, Debug)]
pub struct AgentUsage {
    /// Unix seconds.
    pub checked_at: Option<i64>,
    pub reading: ProviderUsage,
    /// Whether a used-up window means that a task stops: not while it is unknown which of
    /// several pools the task draws from.
    pub warns: bool,
}

fn iso(seconds: i64) -> Option<String> {
    Timestamp::from_second(seconds)
        .ok()
        .map(|at| at.to_string())
}

/// Whether `label` reads like a name, not like an address or a path.
pub fn is_plain_name(label: &str) -> bool {
    let label = label.trim();
    !(label.is_empty()
        || label.contains(['@', '\\'])
        || label.contains("://")
        || label.starts_with(['/', '~'])
        || label
            .chars()
            .any(|c| c.is_control() || crate::reorders_text(c)))
}

/// A window's name, or "Limit" for one that is not plainly a name.
fn plain(label: &str) -> String {
    let label = label.trim();
    if !is_plain_name(label) {
        "Limit".into()
    } else {
        label.chars().take(80).collect()
    }
}

/// The share left in whole percent, 0 only when used up. `None` for a count.
fn left_percent(amount: UsageAmount) -> Option<u64> {
    let used = match amount {
        UsageAmount::UsedPercent(used) => used,
        UsageAmount::RemainingPercent(left) => 100. - left,
        UsageAmount::RemainingCount(_) => return None,
    };
    Some(match used >= 100. {
        true => 0,
        false => (100. - used.max(0.)).round().max(1.) as u64,
    })
}

impl AgentUsage {
    /// `usage` of a provider in `orchestrator_capabilities`, without readings from before a
    /// reset.
    pub(crate) fn listed(&self, provider: &str, now: i64) -> Option<Value> {
        let ProviderUsage::Reported { windows, .. } = &self.reading else {
            return None;
        };
        let has = |label: &str| windows.iter().any(|window| window.label == label);
        // Claude's spend cap covers extra usage beside its plan windows, and Cursor's total
        // only repeats its two pools.
        let repeats = |window: &&UsageWindow| match provider {
            "claude-code" => window.label == "Monthly spend" && (has("Session") || has("Weekly")),
            "cursor" => window.label == "Overall" && has("Cursor Models") && has("Other Models"),
            _ => false,
        };
        let listed: Vec<Value> = (windows.iter())
            .filter(|window| !repeats(window) && window.resets_at.is_none_or(|at| at > now))
            .filter_map(|window| {
                let left = left_percent(window.amount)?;
                let mut said = json!({"label": plain(&window.label), "leftPercent": left});
                if let Some(at) = window.resets_at.and_then(iso) {
                    said["resetsAt"] = json!(at);
                }
                Some(said)
            })
            .collect();
        (!listed.is_empty()).then(|| {
            let mut said = json!({"windows": listed});
            if let Some(at) = self.checked_at.and_then(iso) {
                said["checkedAt"] = json!(at);
            }
            said
        })
    }

    /// Why a task for `model` may stop before it finishes. It warns without blocking: a
    /// reading can lag a reset.
    pub(crate) fn warning(
        &self,
        agent: &str,
        provider: &str,
        model: Option<&str>,
        now: i64,
    ) -> Option<String> {
        let window = used_up(provider, &self.reading, model, now).filter(|_| self.warns)?;
        let until = (window.resets_at.and_then(iso))
            .map(|at| format!(" until {at}"))
            .unwrap_or_default();
        Some(format!(
            "{agent} has used up its {} limit{until}. This task can stop before it finishes.",
            plain(&window.label)
        ))
    }
}
