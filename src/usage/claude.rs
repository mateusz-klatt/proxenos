//! Subscription windows printed by Claude Code's built-in local usage command.
use std::time::SystemTime;

use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, NaiveTime, Timelike, Utc};
use jiff::tz::{AmbiguousOffset, TimeZone, TimeZoneDatabase};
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
            let reset = after_day(rest, duration / 1_440)
                .and_then(|rest| rest.strip_prefix(" · resets "))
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

/// Claude Code 2.1.353 prints ` · day 3 of 7` between the percentage and the reset of the weekly
/// window for all models. Returns the text after that field, or all of it when there is none. A
/// day outside the window, or any other text after ` · day `, gives nothing.
fn after_day(text: &str, days: u64) -> Option<&str> {
    let Some(field) = text.strip_prefix(" · day ") else {
        return Some(text);
    };
    let (day, rest) = field.split_once(&format!(" of {days}"))?;
    let day = unpadded(day, 31)?;
    (u64::from(day) <= days).then_some(rest)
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

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Decimal digits only, with no sign or space, as the CLI prints them. Callers pass at most
/// four digits.
fn digits<T: From<u8> + std::ops::Add<Output = T> + std::ops::Mul<Output = T>>(
    text: &str,
) -> Option<T> {
    text.bytes().try_fold(T::from(0), |value, byte| {
        byte.is_ascii_digit()
            .then(|| value * T::from(10) + T::from(byte - b'0'))
    })
}

/// One or two digits without a leading zero, at most `max`.
fn unpadded(text: &str, max: u32) -> Option<u32> {
    if text.starts_with('0') || !(1..=2).contains(&text.len()) {
        return None;
    }
    digits(text).filter(|&value| value <= max)
}

/// `Dec 4` or `Dec 11`: a three-letter English month, one space and an unpadded day.
fn month_day(text: &str) -> Option<(u32, u32)> {
    let (month, day) = text.split_once(' ')?;
    let month = MONTHS.iter().zip(1..).find(|&(&name, _)| name == month)?.1;
    Some((month, unpadded(day, 31)?))
}

/// `7am`, `12pm` or `6:59am`: an unpadded hour from 1 to 12, optionally two minute digits,
/// then `am` or `pm`.
fn clock(text: &str) -> Option<NaiveTime> {
    let (clock, afternoon) = match text.strip_suffix("am") {
        Some(clock) => (clock, 0),
        None => (text.strip_suffix("pm")?, 12),
    };
    let (hour, minute) = match clock.split_once(':') {
        Some((hour, minute)) if minute.len() == 2 => (hour, digits(minute)?),
        Some(_) => return None,
        None => (clock, 0),
    };
    NaiveTime::from_hms_opt(unpadded(hour, 12)? % 12 + afternoon, minute, 0)
}

// The instant of a local time in a zone. A repeated local time takes its earlier offset, and a
// skipped one has no instant.
fn zoned_timestamp(zone: &TimeZone, local: NaiveDateTime) -> Option<i64> {
    // A clock year outside jiff's range of -9999 to 9999 has no civil time there.
    let year = i16::try_from(local.year()).ok()?;
    let [month, day, hour, minute] =
        [local.month(), local.day(), local.hour(), local.minute()].map(|n| n as i8);
    let civil = jiff::civil::DateTime::new(year, month, day, hour, minute, 0, 0).ok()?;
    let offset = match zone.to_ambiguous_timestamp(civil).offset() {
        AmbiguousOffset::Unambiguous { offset } | AmbiguousOffset::Fold { before: offset, .. } => {
            offset
        }
        AmbiguousOffset::Gap { .. } => return None,
    };
    Some(local.and_utc().timestamp() - i64::from(offset.seconds()))
}

fn reset_at(label: &str, now: DateTime<Utc>, duration_seconds: u64) -> Option<i64> {
    // The label ends with the zone the CLI used, in parentheses. Proxenos launches it with
    // `TZ=UTC`, which the CLI honours on macOS and Linux. On Windows it ignores `TZ` and names
    // the host's IANA zone, such as `(Europe/Budapest)`. A name the zone database does not know
    // leaves the reset unknown.
    let (label, zone) = label.strip_suffix(')')?.rsplit_once(" (")?;
    // Only the bundled database is asked, so no build feature can bring in the host's zone files.
    // It maps `Etc/Unknown` to an unknown zone and keeps `Factory`, both of which convert as UTC
    // and name no place, so neither gives a reset.
    let zone = TimeZoneDatabase::bundled()
        .get(zone)
        .ok()
        .filter(|zone| !zone.is_unknown() && zone.iana_name() != Some("Factory"))?;
    // The CLI formats the reset for en-US whatever the user's locale is. The macOS capture
    // joins date and time with " at " and the Linux capture with ", ". An hour on the hour has
    // no minutes, and a reset in another calendar year names that year. Chrono's own parser
    // accepts more than the CLI prints, such as a missing space or a one-digit minute, so the
    // label is read field by field.
    let (date, time) = label.rsplit_once(' ')?;
    let date = date
        .strip_suffix(" at")
        .or_else(|| date.strip_suffix(','))?;
    // Without a year in the label, infer it only within one window of now, including across
    // New Year. A named year is the only candidate and passes the same bound. A local time that
    // a daylight-saving change repeats is read as its earlier instant, and one that the change
    // skips has no instant.
    let (day, years) = match date.split_once(", ") {
        Some((day, year)) if year.len() == 4 => (day, [digits::<i32>(year)?; 3]),
        Some(_) => return None,
        None => (date, [-1, 0, 1].map(|offset| now.year() + offset)),
    };
    let (month, day) = month_day(day)?;
    let time = clock(time)?;
    years
        .into_iter()
        .filter_map(|year| NaiveDate::from_ymd_opt(year, month, day))
        .filter_map(|date| zoned_timestamp(&zone, date.and_time(time)))
        .find(|&reset| reset.abs_diff(now.timestamp()) <= duration_seconds)
}
