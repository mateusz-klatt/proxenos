//! Subscription windows printed by Claude Code's built-in local usage command.
use std::time::SystemTime;

use chrono::{DateTime, Datelike, NaiveDateTime, Utc};
use serde::Deserialize;
use serde_json::{Map, Value, json};

pub(super) const COMMAND: &[&str] = &[
    "-p",
    "/usage",
    "--output-format",
    "json",
    "--setting-sources",
    "",
    "--strict-mcp-config",
    "--no-session-persistence",
];

const SUBSCRIPTION_HEADER: &str =
    "You are currently using your subscription to power your Claude Code usage";
const WINDOWS: &[(&str, &str, &str, u64)] = &[
    ("Current session", "all", "five_hour", 300),
    ("Current week (all models)", "all", "weekly", 10_080),
    ("Current week (Fable)", "fable", "weekly", 10_080),
];

#[derive(Deserialize)]
struct PrintResult {
    #[serde(rename = "type")]
    kind: String,
    subtype: String,
    is_error: bool,
    local_command: String,
    result: String,
    num_turns: u64,
    duration_api_ms: u64,
    total_cost_usd: f64,
    usage: Tokens,
    #[serde(rename = "modelUsage")]
    model_usage: Map<String, Value>,
}

#[derive(Deserialize)]
struct Tokens {
    input_tokens: u64,
    output_tokens: u64,
    cache_creation_input_tokens: u64,
    cache_read_input_tokens: u64,
    #[serde(default)]
    output_tokens_details: OutputTokens,
}

#[derive(Default, Deserialize)]
struct OutputTokens {
    thinking_tokens: u64,
}

pub(super) fn report(bytes: &[u8]) -> Result<Value, &'static str> {
    let response: PrintResult = serde_json::from_slice(bytes).map_err(|_| "invalid_report")?;
    if response.kind != "result"
        || response.subtype != "success"
        || response.is_error
        || response.local_command != "usage"
    {
        return Err("invalid_report");
    }
    let usage = response.usage;
    if response.num_turns != 0
        || response.duration_api_ms != 0
        || response.total_cost_usd != 0.0
        || usage.input_tokens != 0
        || usage.output_tokens != 0
        || usage.cache_creation_input_tokens != 0
        || usage.cache_read_input_tokens != 0
        || usage.output_tokens_details.thinking_tokens != 0
        || !response.model_usage.is_empty()
    {
        return Err("unexpected_turn");
    }

    let now = now();
    let mut windows = Vec::new();
    let mut expired = false;
    let mut lines = response.result.lines();
    if lines.next() == Some(SUBSCRIPTION_HEADER) {
        // The next paragraph contains the subscription windows. Later paragraphs can contain
        // local activity details and names from user configuration.
        for line in lines
            .skip_while(|line| line.is_empty())
            .take_while(|line| !line.is_empty())
        {
            let Some((label, details)) = line.split_once(": ") else {
                continue;
            };
            let Some(&(_, bucket, period, duration)) =
                WINDOWS.iter().find(|&&(known, ..)| known == label)
            else {
                continue;
            };
            if windows
                .iter()
                .any(|window: &Value| window["bucket"] == bucket && window["period"] == period)
            {
                return Err("invalid_report");
            }
            let (percent, rest) = details.split_once("% used").ok_or("invalid_report")?;
            let percent = percent
                .parse::<u32>()
                .ok()
                .filter(|&value| value <= 100)
                .ok_or("invalid_report")?;
            let reset = rest
                .strip_prefix(" · resets ")
                .and_then(|label| reset_at(label, now, duration * 60));
            expired |= reset.is_some_and(|reset| reset <= now.timestamp());
            windows.push(json!({
                "bucket":bucket,
                "period":period,
                "duration_minutes":duration,
                "used_percent":percent,
                "resets_at_unix_seconds":reset,
            }));
        }
    }
    let status = if windows.is_empty() {
        "no_windows"
    } else if expired {
        "stale"
    } else {
        "freshness_unknown"
    };
    Ok(json!({
        "status":status,
        "source":"cli_usage",
        "routable":false,
        "windows":windows,
    }))
}

fn now() -> DateTime<Utc> {
    // Tests pin the clock so a capture's reset stays inside its window in any year.
    #[cfg(feature = "test-tools")]
    if let Some(now) = std::env::var("PROXENOS_TEST_NOW_UNIX")
        .ok()
        .and_then(|value| value.parse::<i64>().ok())
        .and_then(|seconds| DateTime::from_timestamp(seconds, 0))
    {
        return now;
    }
    DateTime::<Utc>::from(SystemTime::now())
}

/// `Dec 4` or `Dec 11`: a capitalised three-letter month, one space and a day without a
/// leading zero.
fn is_month_day(day: &str) -> bool {
    let Some((month, number)) = day.split_once(' ') else {
        return false;
    };
    let mut letters = month.chars();
    month.len() == 3
        && letters.next().is_some_and(|c| c.is_ascii_uppercase())
        && letters.all(|c| c.is_ascii_lowercase())
        && is_unpadded(number, 31)
}

/// `7am`, `12pm` or `6:59am`: an hour from 1 to 12 without a leading zero, optionally two
/// minute digits, then `am` or `pm`.
fn is_clock(time: &str) -> bool {
    let Some(clock) = time.strip_suffix("am").or_else(|| time.strip_suffix("pm")) else {
        return false;
    };
    let (hour, minute) = clock.split_once(':').unwrap_or((clock, "00"));
    is_unpadded(hour, 12)
        && minute.len() == 2
        && minute.bytes().all(|b| b.is_ascii_digit())
        && minute < "60"
}

fn is_unpadded(number: &str, max: u32) -> bool {
    !number.starts_with('0')
        && (1..=2).contains(&number.len())
        && number.bytes().all(|b| b.is_ascii_digit())
        && number
            .parse::<u32>()
            .is_ok_and(|value| (1..=max).contains(&value))
}

fn reset_at(label: &str, now: DateTime<Utc>, duration_seconds: u64) -> Option<i64> {
    let label = label.strip_suffix(" (UTC)")?;
    // The CLI formats the reset for en-US whatever the user's locale is. The macOS capture
    // joins date and time with " at " and the Linux capture with ", ". An hour on the hour has
    // no minutes, and a reset in another calendar year names that year.
    let (date, time) = label.rsplit_once(' ')?;
    let date = date
        .strip_suffix(" at")
        .or_else(|| date.strip_suffix(','))?;
    // Without a year in the label, infer it only within one window of now, including across
    // New Year. A named year is the only candidate and passes the same bound.
    let (day, years) = match date.split_once(", ") {
        Some((day, year)) if year.len() == 4 && year.bytes().all(|b| b.is_ascii_digit()) => {
            (day, [year.parse::<i32>().ok()?; 3])
        }
        Some(_) => return None,
        None => (date, [-1, 0, 1].map(|offset| now.year() + offset)),
    };
    // Chrono accepts more than the CLI prints, such as a missing space or a one-digit minute,
    // so the label must have the printed shape before it is parsed.
    if !is_month_day(day) || !is_clock(time) {
        return None;
    }
    // The minute is the smallest unit the CLI displays.
    let clock = if time.contains(':') {
        time.to_owned()
    } else {
        let (hour, half) = time.split_at_checked(time.len().checked_sub(2)?)?;
        format!("{hour}:00{half}")
    };
    years
        .into_iter()
        .filter_map(|year| {
            let date = format!("{year} {day} {clock}");
            let reset = NaiveDateTime::parse_from_str(&date, "%Y %b %e %l:%M%P").ok()?;
            Some(reset.and_utc().timestamp())
        })
        .find(|&reset| reset.abs_diff(now.timestamp()) <= duration_seconds)
}
