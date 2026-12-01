//! GitHub CLI account GET, measured with the subscription's premium quota.

use serde::Deserialize;
use serde_json::{Value, json};

pub(super) const COMMAND: &[&str] = &[
    "api",
    "--hostname",
    "github.com",
    "--method",
    "GET",
    "--include",
    "--header",
    "Cache-Control: no-cache",
    "/copilot_internal/user",
];
const SOURCE: &str = "github_account_get";
const PLANS: &[&str] = &[
    "free",
    "individual",
    "individual_pro",
    "individual_pro_plus",
    "individual_max",
    "business",
    "enterprise",
];
// The measured endpoint advertises a 60-second cache lifetime. This also
// bounds how long a matching response and snapshot timestamp can be routed.
const FRESH_SECONDS: i64 = 60;

#[derive(Deserialize)]
struct Account {
    copilot_plan: Option<String>,
    quota_reset_date_utc: Option<String>,
    quota_snapshots: Option<Snapshots>,
}

#[derive(Deserialize)]
struct Snapshots {
    premium_interactions: Option<PremiumQuota>,
}

#[derive(Deserialize)]
struct PremiumQuota {
    entitlement: f64,
    remaining: f64,
    quota_remaining: Option<f64>,
    percent_remaining: f64,
    has_quota: Option<bool>,
    unlimited: bool,
    timestamp_utc: Option<String>,
    overage_count: Option<f64>,
    overage_entitlement: Option<f64>,
    overage_permitted: Option<bool>,
    token_based_billing: Option<bool>,
}

pub(super) fn report(bytes: &[u8]) -> Result<Value, &'static str> {
    let response = std::str::from_utf8(bytes).map_err(|_| "invalid_report")?;
    let (headers, body) = response
        .split_once("\r\n\r\n")
        .or_else(|| response.split_once("\n\n"))
        .ok_or("invalid_report")?;
    let mut headers = headers.lines();
    let response_status = headers
        .next()
        .and_then(|line| line.strip_prefix("HTTP/"))
        .and_then(|line| line.split_ascii_whitespace().nth(1));
    if response_status != Some("200") {
        return Err("invalid_report");
    }
    let header = |name| {
        headers
            .clone()
            .filter_map(|line| line.split_once(':'))
            .find_map(|(key, value)| key.eq_ignore_ascii_case(name).then_some(value))
    };
    let account: Account = serde_json::from_str(body).map_err(|_| "invalid_report")?;
    let plan = account
        .copilot_plan
        .as_deref()
        .and_then(|plan| super::map_known(plan, PLANS));
    let quota = account
        .quota_snapshots
        .and_then(|snapshots| snapshots.premium_interactions)
        .filter(|quota| {
            !quota.unlimited && quota.has_quota != Some(false) && quota.entitlement > 0.0
        });
    let Some(quota) = quota else {
        return plan
            .map(|plan| json!({"status":"plan_only","source":SOURCE,"routable":false,"plan":plan,"windows":null}))
            .ok_or("quota_not_reported");
    };
    let remaining = quota.quota_remaining.unwrap_or(quota.remaining);
    let used = quota.entitlement - remaining;
    if !(0.0..=100.0).contains(&quota.percent_remaining) || !used.is_finite() || used < 0.0 {
        return Err("invalid_report");
    }
    let reset = account
        .quota_reset_date_utc
        .as_deref()
        .and_then(super::unix_seconds);
    let observed = quota.timestamp_utc.as_deref().and_then(super::unix_seconds);
    let response_time = header("Date")
        .and_then(|date| chrono::DateTime::parse_from_rfc2822(date.trim()).ok())
        .map(|date| date.timestamp());
    let now = super::unix_now();
    let expired = reset.is_some_and(|reset| reset <= now)
        || observed.is_some_and(|observed| observed < now - FRESH_SECONDS);
    // The repeat probe returned an older snapshot without an Age header.
    let cached = header("Age").is_some()
        || observed
            .zip(response_time)
            .is_some_and(|(snapshot, date)| snapshot < date);
    let current =
        observed.is_some_and(|snapshot| Some(snapshot) == response_time && snapshot <= now);
    let status = if expired {
        "stale"
    } else if cached {
        "cached"
    } else if reset.is_some() && current {
        "available"
    } else {
        "freshness_unknown"
    };
    Ok(json!({
        "status":status,
        "source":SOURCE,
        "routable":status == "available",
        "plan":plan,
        "observed_at_unix_seconds":observed,
        "windows":[{
            "bucket":"premium_interactions",
            "period":"monthly",
            "used_percent":100.0 - quota.percent_remaining,
            "duration_minutes":null,
            "resets_at_unix_seconds":reset,
            "used":used,
            "entitlement":quota.entitlement,
            "remaining":remaining,
            "overage_count":quota.overage_count,
            "overage_entitlement":quota.overage_entitlement,
            "overage_permitted":quota.overage_permitted,
            "token_based_billing":quota.token_based_billing
        }]
    }))
}
