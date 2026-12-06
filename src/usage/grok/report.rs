//! Subscription windows from Grok's ACP billing response and from Unified `usage --json`.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::usage::{map_known, unix_now, unix_seconds};

const PLANS: &[&str] = &[
    "SuperGrok Lite",
    "SuperGrok",
    "SuperGrok Plus",
    "SuperGrok Heavy",
    "X Premium+",
];

#[derive(Deserialize)]
struct Billing {
    config: Config,
    subscription_tier: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Config {
    credit_usage_percent: f64,
    current_period: Period,
}

#[derive(Deserialize)]
struct Period {
    #[serde(rename = "type")]
    kind: String,
    start: String,
    end: String,
}

pub(super) fn report(value: Value) -> Result<Value, &'static str> {
    let Billing {
        config,
        subscription_tier,
    } = serde_json::from_value(value).map_err(|_| "invalid_report")?;
    let percent = config.credit_usage_percent;
    let period = config.current_period;
    if period.kind != "USAGE_PERIOD_TYPE_WEEKLY" || !(0.0..=100.0).contains(&percent) {
        return Err("invalid_report");
    }
    let start = unix_seconds(&period.start).ok_or("invalid_report")?;
    let end = unix_seconds(&period.end).ok_or("invalid_report")?;
    if end <= start {
        return Err("invalid_report");
    }
    let status = if end <= unix_now() {
        "stale"
    } else {
        "freshness_unknown"
    };
    let plan = subscription_tier
        .as_deref()
        .and_then(|tier| map_known(tier, PLANS));
    Ok(json!({
        "status": status,
        "source": "grok_acp_billing",
        "routable": false,
        "plan": plan,
        "windows": [{
            "bucket": "credits",
            "period": "weekly",
            "used_percent": percent,
            "duration_minutes": (end - start) / 60,
            "starts_at_unix_seconds": start,
            "resets_at_unix_seconds": end
        }]
    }))
}

/// The plan names seen in Unified `usage --json` output.
const UNIFIED_PLANS: &[&str] = &["Super"];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Unified {
    status: String,
    plan: Option<String>,
    period: String,
    used_percent: f64,
    resets_at: String,
    partial_failure: Option<Value>,
}

/// The plan's weekly window from Unified `grok usage --json`. Only the measured shape is read:
/// status `ok`, a weekly period, a percentage and a reset time, and no partial failure.
pub(in crate::usage) fn unified(stdout: &[u8]) -> Result<Value, &'static str> {
    let usage: Unified = serde_json::from_slice(stdout).map_err(|_| "invalid_report")?;
    if usage.status != "ok"
        || usage.period != "weekly"
        || usage.partial_failure.is_some()
        || !(0.0..=100.0).contains(&usage.used_percent)
    {
        return Err("invalid_report");
    }
    let reset = unix_seconds(&usage.resets_at).ok_or("invalid_report")?;
    let status = if reset <= unix_now() {
        "stale"
    } else {
        "freshness_unknown"
    };
    let plan = usage
        .plan
        .as_deref()
        .and_then(|plan| map_known(plan, UNIFIED_PLANS));
    Ok(json!({
        "status": status,
        "source": "grok_usage_json",
        "routable": false,
        "plan": plan,
        "windows": [{
            "bucket": "credits",
            "period": "weekly",
            "used_percent": usage.used_percent,
            "duration_minutes": 10_080,
            "resets_at_unix_seconds": reset
        }]
    }))
}
