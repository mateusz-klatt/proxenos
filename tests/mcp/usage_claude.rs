//! Claude subscription reads are exercised through the MCP server and stub CLI.
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};

#[cfg(feature = "test-tools")]
use crate::common::Server;
use crate::common::text;
use crate::provider_support::Fleet;

use super::{measured_usage_fleet, stub_version, usage};

const MACOS_UTC: &str = include_str!("../fixtures/claude/usage-macos-utc.stdout.json");
const MACOS_LOCAL: &str = include_str!("../fixtures/claude/usage-macos.stdout.json");
#[cfg(feature = "test-tools")]
const LINUX_UTC: &str = include_str!("../fixtures/claude/usage-linux-utc-2026-12-04.stdout.json");
#[cfg(feature = "test-tools")]
const LINUX_VERSION: &str =
    include_str!("../fixtures/claude/captured-usage-version-linux-2026-12-04.stdout.txt");
const WINDOWS_LOCAL_ONLY: &str =
    include_str!("../fixtures/claude/usage-print-isolated.stdout.json");

// Derive synthetic windows from the captured zero-turn envelope and vary only the text under test.
fn with_windows(windows: &str) -> Value {
    let mut reply: Value = serde_json::from_str(MACOS_UTC).unwrap();
    reply["result"] = json!(format!(
        "You are currently using your subscription to power your Claude Code usage\n\n{windows}"
    ));
    reply
}

fn at(time: DateTime<Utc>) -> String {
    format!("{} (UTC)", time.format("%b %-d at %-I:%M%P"))
}

#[test]
fn claude_usage_reads_redacted_captures_and_discards_local_breakdowns() {
    let fleet = measured_usage_fleet(&["claude"]);
    fleet.script(
        "claude",
        json!([
            {"stdout": MACOS_UTC},
            {"stdout": MACOS_LOCAL},
            {"stdout": WINDOWS_LOCAL_ONLY}
        ]),
    );
    let mut server = fleet.server("codex");
    let utc = usage(&mut server, json!({"providers":["claude"],"full":true}));
    assert_eq!(utc["claude"]["source"], "cli_usage");
    assert_eq!(utc["claude"]["routable"], false);
    assert_eq!(utc["claude"]["model_prices"], Value::Null);
    let windows = utc["claude"]["windows"].as_array().unwrap();
    assert_eq!(windows.len(), 2);
    assert_eq!(windows[0]["bucket"], "all");
    assert_eq!(windows[0]["period"], "weekly");
    assert_eq!(windows[0]["used_percent"], 63);
    assert_eq!(windows[1]["bucket"], "fable");
    assert_eq!(windows[1]["period"], "weekly");
    assert_eq!(windows[1]["used_percent"], 3);
    assert!(!utc.to_string().contains("REDACTED"));

    let local = usage(&mut server, json!({"providers":["claude"]}));
    assert_eq!(
        local["claude"],
        json!({
            "status":"freshness_unknown",
            "source":"cli_usage",
            "routable":false,
            "windows":[
                {"bucket":"all","period":"weekly","duration_minutes":10_080,
                 "used_percent":63,"resets_at_unix_seconds":null},
                {"bucket":"fable","period":"weekly","duration_minutes":10_080,
                 "used_percent":3,"resets_at_unix_seconds":null}
            ]
        })
    );
    let costs = usage(&mut server, json!({"providers":["claude"]}));
    assert_eq!(
        costs["claude"],
        json!({"status":"no_windows","source":"cli_usage","routable":false,"windows":[]})
    );
}

#[test]
fn claude_usage_preserves_bounded_resets_and_flags_expired_or_unknown_windows() {
    let fleet = measured_usage_fleet(&["claude"]);
    let now = DateTime::<Utc>::from(SystemTime::now());
    let next = now + TimeDelta::minutes(20);
    let past = now - TimeDelta::minutes(20);
    let far = now + TimeDelta::days(21);
    let incoming = with_windows(&format!("Current session: 14% used · resets {}", at(next)));
    let expired = with_windows(&format!(
        "Current week (all models): 27% used · resets {}",
        at(past)
    ));
    let ambiguous = with_windows(&format!(
        "unrecognized heading\nCurrent week (private-model): 25% used · resets private@example.invalid\nCurrent session: 0% used · resets {}\nCurrent week (all models): 100% used · resets private@example.invalid (UTC)\nCurrent week (Fable): 10% used\n\nOther section\nCurrent session: 99% used",
        at(far)
    ));
    fleet.script(
        "claude",
        json!([
            {"stdout":incoming.to_string()},
            {"stdout":expired.to_string()},
            {"stdout":ambiguous.to_string()}
        ]),
    );
    let mut server = fleet.server("codex");
    let next_report = usage(&mut server, json!({"providers":["claude"]}));
    assert_eq!(next_report["claude"]["status"], "freshness_unknown");
    assert_eq!(next_report["claude"]["routable"], false);
    assert_eq!(
        next_report["claude"]["windows"],
        json!([{
            "bucket":"all","period":"five_hour","duration_minutes":300,"used_percent":14,
            "resets_at_unix_seconds":next.timestamp().div_euclid(60) * 60,
        }])
    );
    let past_report = usage(&mut server, json!({"providers":["claude"]}));
    assert_eq!(past_report["claude"]["status"], "stale");
    assert_eq!(past_report["claude"]["routable"], false);
    assert_eq!(
        past_report["claude"]["windows"][0]["resets_at_unix_seconds"],
        past.timestamp().div_euclid(60) * 60
    );
    let unknown = usage(&mut server, json!({"providers":["claude"]}));
    assert_eq!(unknown["claude"]["status"], "freshness_unknown");
    assert_eq!(unknown["claude"]["routable"], false);
    let windows = unknown["claude"]["windows"].as_array().unwrap();
    assert_eq!(windows.len(), 3);
    assert_eq!(windows[0]["used_percent"], 0);
    assert_eq!(windows[1]["used_percent"], 100);
    assert_eq!(windows[2]["used_percent"], 10);
    assert!(
        windows
            .iter()
            .all(|window| window["resets_at_unix_seconds"].is_null())
    );
    assert!(!unknown.to_string().contains("private"));
}

#[test]
fn claude_usage_reads_only_a_valid_weekly_day_before_the_reset() {
    let fleet = measured_usage_fleet(&["claude"]);
    let now = DateTime::<Utc>::from(SystemTime::now());
    let past = now - TimeDelta::minutes(20);
    let cases = [
        ("Current week (all models)", "", true),
        ("Current week (all models)", " · day 1 of 7", true),
        ("Current week (all models)", " · day 3 of 7", true),
        ("Current week (all models)", " · day 7 of 7", true),
        ("Current week (all models)", " · day 0 of 7", false),
        ("Current week (all models)", " · day 8 of 7", false),
        ("Current week (all models)", " · day 03 of 7", false),
        ("Current week (all models)", " · day x of 7", false),
        ("Current week (all models)", " · day 3 of 70", false),
        ("Current week (all models)", " · day 3 of 6", false),
        ("Current week (all models)", " · day 3 of 7 extra", false),
        ("Current week (all models)", " · note", false),
        ("Current session", " · day 3 of 7", false),
    ];
    // Synthetic input uses the weekly format measured in #258 and contains no local activity.
    let steps: Vec<Value> = cases
        .iter()
        .map(|(heading, field, _)| {
            let reply = with_windows(&format!("{heading}: 85% used{field} · resets {}", at(past)));
            json!({"stdout": reply.to_string()})
        })
        .collect();
    fleet.script("claude", json!(steps));
    let mut server = fleet.server("codex");
    for (heading, field, valid) in cases {
        let report = usage(&mut server, json!({"providers":["claude"]}));
        let windows = report["claude"]["windows"].as_array().unwrap();
        assert_eq!(windows.len(), 1, "{heading}{field}: {report}");
        assert_eq!(windows[0]["used_percent"], 85);
        assert_eq!(
            windows[0]["resets_at_unix_seconds"],
            json!(valid.then_some(past.timestamp().div_euclid(60) * 60)),
            "{heading}{field}: {report}"
        );
        assert_eq!(
            report["claude"]["status"],
            if valid { "stale" } else { "freshness_unknown" }
        );
    }
}

#[test]
fn claude_usage_can_finish_after_the_standard_account_read_deadline() {
    let fleet = measured_usage_fleet(&["claude", "agy"]);
    let agy = include_str!("../fixtures/antigravity/captured-usage-linux-2026-12-19.stdout.json");
    fleet.script(
        "claude",
        json!([{"sleep_ms":12_000,"after_sleep_stdout":MACOS_UTC}]),
    );
    fleet.script("agy", json!([{"sleep_ms":12_000,"after_sleep_stdout":agy}]));
    let mut server = fleet.server("codex");
    server.start_call(11, "usage", json!({"providers":["claude"]}));
    server.start_call(12, "usage", json!({"providers":["antigravity"]}));
    let deadline = Instant::now() + Duration::from_secs(40);
    let mut ids = Vec::new();
    for _ in 0..2 {
        let frame = server.next_frame(deadline).expect("account read response");
        assert_ne!(frame["result"]["isError"], true, "{frame}");
        let report: Value = serde_json::from_str(text(&frame)).unwrap();
        let id = frame["id"].as_i64().unwrap();
        match id {
            11 => {
                let claude = &report["providers"]["claude"];
                assert_eq!(claude["source"], "cli_usage", "{report}");
                assert_eq!(claude["windows"].as_array().unwrap().len(), 2);
            }
            12 => {
                let agy = &report["providers"]["antigravity"];
                assert_eq!(agy["status"], "unavailable", "{report}");
                assert_eq!(agy["reason"], "timeout", "{report}");
            }
            _ => panic!("unexpected response: {frame}"),
        }
        ids.push(id);
    }
    ids.sort_unstable();
    assert_eq!(ids, [11, 12]);
}

#[cfg(feature = "test-tools")]
#[test]
fn claude_usage_reads_the_linux_capture_that_joins_the_date_with_a_comma() {
    // Both captured lines end "resets Dec 11, 7am (UTC)" without a year. The server's clock is
    // pinned so the capture is judged against the week it was taken in, in any year.
    let reset = DateTime::parse_from_rfc3339("2026-12-11T07:00:00Z")
        .unwrap()
        .timestamp();
    for (clock, expected, status) in [
        ("2026-12-10T07:00:00Z", json!(reset), "freshness_unknown"),
        ("2026-12-11T08:00:00Z", json!(reset), "stale"),
        // A week and a day later the label could name the next year's Dec 11 as well, and
        // neither candidate lies within one window, so the reset stays unknown.
        ("2026-12-19T08:00:00Z", Value::Null, "freshness_unknown"),
    ] {
        let fleet = Fleet::new(&["claude"]);
        stub_version(&fleet, "claude", LINUX_VERSION);
        fleet.script("claude", json!([{"stdout": LINUX_UTC}]));
        let now = DateTime::parse_from_rfc3339(clock).unwrap().timestamp();
        let mut command = fleet.command("codex");
        command.env("PROXENOS_TEST_NOW_UNIX", now.to_string());
        let mut server = Server::start_command(command);
        server.initialize("2025-11-25");
        let report = usage(&mut server, json!({"providers":["claude"]}));
        assert_eq!(
            report["claude"],
            json!({
                "status":status,
                "source":"cli_usage",
                "routable":false,
                "windows":[
                    {"bucket":"all","period":"weekly","duration_minutes":10_080,
                     "used_percent":2,"resets_at_unix_seconds":expected},
                    {"bucket":"fable","period":"weekly","duration_minutes":10_080,
                     "used_percent":3,"resets_at_unix_seconds":expected}
                ]
            }),
            "{clock}"
        );
        let records = fleet.records();
        assert_eq!(records.len(), 2);
        assert_eq!(records[1]["env"]["TZ"], "UTC");
    }
}

#[test]
fn claude_usage_reads_each_reset_label_shape_and_reports_the_rest_as_unknown() {
    let fleet = measured_usage_fleet(&["claude"]);
    let next = DateTime::<Utc>::from(SystemTime::now()) + TimeDelta::minutes(20);
    let minute = next.timestamp().div_euclid(60) * 60;
    // The CLI prints no minutes for a reset on the hour.
    let hour = (next.timestamp().div_euclid(3600) + 1) * 3600;
    let on_the_hour = DateTime::from_timestamp(hour, 0).unwrap();
    let beyond = next + TimeDelta::days(366);
    let shapes = [
        // The macOS capture joins date and time with " at ". The Linux capture uses ", ".
        (next.format("%b %-d at %-I:%M%P").to_string(), Some(minute)),
        (next.format("%b %-d, %-I:%M%P").to_string(), Some(minute)),
        (
            on_the_hour.format("%b %-d at %-I%P").to_string(),
            Some(hour),
        ),
        (on_the_hour.format("%b %-d, %-I%P").to_string(), Some(hour)),
        // A reset in another calendar year names its year. The reader accepts any named year
        // within one window of the clock.
        (
            next.format("%b %-d, %Y at %-I:%M%P").to_string(),
            Some(minute),
        ),
        (
            next.format("%b %-d, %Y, %-I:%M%P").to_string(),
            Some(minute),
        ),
        (
            on_the_hour.format("%b %-d, %Y, %-I%P").to_string(),
            Some(hour),
        ),
        (beyond.format("%b %-d, %Y, %-I:%M%P").to_string(), None),
        (next.format("%b %-d, soon, %-I:%M%P").to_string(), None),
        (next.format("%b %-d %-I:%M%P").to_string(), None),
        (next.format("%b %-d, %-I").to_string(), None),
        (next.format("%b %-d, pm").to_string(), None),
        (next.format("%b %-d, \u{e9}m").to_string(), None),
    ];
    let steps: Vec<Value> = shapes
        .iter()
        .map(|(label, _)| {
            let reply = with_windows(&format!("Current session: 14% used · resets {label} (UTC)"));
            json!({"stdout":reply.to_string()})
        })
        .collect();
    fleet.script("claude", json!(steps));
    let mut server = fleet.server("codex");
    for (label, reset) in shapes {
        let report = usage(&mut server, json!({"providers":["claude"]}));
        assert_eq!(
            report["claude"],
            json!({
                "status":"freshness_unknown",
                "source":"cli_usage",
                "routable":false,
                "windows":[{
                    "bucket":"all","period":"five_hour","duration_minutes":300,
                    "used_percent":14,"resets_at_unix_seconds":reset,
                }]
            }),
            "{label}"
        );
    }
}

/// Runs one `usage` call per label with the server's clock pinned to `clock`, or not pinned
/// when `clock` is not a valid instant, and returns the five-hour reset each label yielded.
#[cfg(feature = "test-tools")]
fn resets_at_clock(clock: &str, labels: &[&str]) -> Vec<Value> {
    resets_in_window("Current session", clock, labels)
}

/// Like `resets_at_clock`, for the window printed under `heading`.
#[cfg(feature = "test-tools")]
fn resets_in_window(heading: &str, clock: &str, labels: &[&str]) -> Vec<Value> {
    let fleet = measured_usage_fleet(&["claude"]);
    let steps: Vec<Value> = labels
        .iter()
        .map(|label| {
            let reply = with_windows(&format!("{heading}: 14% used · resets {label} (UTC)"));
            json!({"stdout":reply.to_string()})
        })
        .collect();
    fleet.script("claude", json!(steps));
    let mut command = fleet.command("codex");
    command.env("PROXENOS_TEST_NOW_UNIX", clock);
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");
    labels
        .iter()
        .map(|_| {
            let report = usage(&mut server, json!({"providers":["claude"]}));
            // A null must come from the reset, not from a missing or extra window.
            let windows = report["claude"]["windows"].as_array().unwrap();
            assert_eq!(windows.len(), 1, "{report}");
            assert!(
                windows[0].get("resets_at_unix_seconds").is_some(),
                "{report}"
            );
            windows[0]["resets_at_unix_seconds"].clone()
        })
        .collect()
}

#[cfg(feature = "test-tools")]
#[test]
fn claude_usage_rejects_reset_labels_the_cli_never_prints() {
    // The clock sits two hours before each valid label, well inside the five-hour window, so a
    // null can only come from the label's shape.
    let clock = DateTime::parse_from_rfc3339("2026-12-04T05:05:00Z")
        .unwrap()
        .timestamp();
    let at = |text: &str| json!(DateTime::parse_from_rfc3339(text).unwrap().timestamp());
    let cases = [
        ("Dec 4, 7:05am", at("2026-12-04T07:05:00Z")),
        ("Dec 4 at 7am", at("2026-12-04T07:00:00Z")),
        ("Dec 4, 2026, 7:05am", at("2026-12-04T07:05:00Z")),
        ("Dec4, 7:05am", Value::Null),
        ("Dec 04, 7:05am", Value::Null),
        ("Dec 100, 7:05am", Value::Null),
        ("Dec 32, 7:05am", Value::Null),
        ("Dec x4, 7:05am", Value::Null),
        ("dec 4, 7:05am", Value::Null),
        ("December 4, 7:05am", Value::Null),
        ("Dec 4, 07:05am", Value::Null),
        ("Dec 4, 0:05am", Value::Null),
        ("Dec 4, 13:05pm", Value::Null),
        ("Dec 4, x7:05am", Value::Null),
        ("Dec 4, 7:05", Value::Null),
        ("Dec 4, 7:5am", Value::Null),
        ("Dec 4, 7:60am", Value::Null),
        ("Dec 4, 7:x5am", Value::Null),
        ("Dec 4, 02026, 7:05am", Value::Null),
        ("Dec 4, 20x6, 7:05am", Value::Null),
    ];
    let labels: Vec<&str> = cases.iter().map(|(label, _)| *label).collect();
    let resets = resets_at_clock(&clock.to_string(), &labels);
    for ((label, expected), reset) in cases.iter().zip(&resets) {
        assert_eq!(reset, expected, "{label}");
    }
    // Twelve in the afternoon is noon, twelve at night is midnight, and 2026 has no
    // February 29.
    let morning = DateTime::parse_from_rfc3339("2026-02-28T10:00:00Z")
        .unwrap()
        .timestamp();
    assert_eq!(
        resets_at_clock(&morning.to_string(), &["Feb 28, 12pm", "Feb 29, 12pm"]),
        [at("2026-02-28T12:00:00Z"), Value::Null]
    );
    let night = DateTime::parse_from_rfc3339("2026-02-28T22:00:00Z")
        .unwrap()
        .timestamp();
    assert_eq!(
        resets_at_clock(&night.to_string(), &["Mar 1, 12am"]),
        [at("2026-03-01T00:00:00Z")]
    );
}

#[cfg(feature = "test-tools")]
#[test]
fn claude_usage_infers_the_year_across_new_year_and_bounds_resets_by_the_window() {
    let unix = |text: &str| DateTime::parse_from_rfc3339(text).unwrap().timestamp();
    let at = |text: &str| json!(unix(text));
    let week = "Current week (all models)";
    // A label without a year takes the year that puts it within one window of the clock, on
    // either side of New Year, and a named year in the other calendar year is accepted too.
    assert_eq!(
        resets_in_window(
            week,
            &unix("2026-12-30T07:00:00Z").to_string(),
            &["Jan 3, 7am", "Jan 3, 2027, 7am"]
        ),
        [at("2027-01-03T07:00:00Z"), at("2027-01-03T07:00:00Z")]
    );
    assert_eq!(
        resets_in_window(
            week,
            &unix("2027-01-02T07:00:00Z").to_string(),
            &["Dec 30, 7am", "Dec 30, 2026, 7am"]
        ),
        [at("2026-12-30T07:00:00Z"), at("2026-12-30T07:00:00Z")]
    );
    // A named year is the only candidate: the right month and day in another year is refused.
    assert_eq!(
        resets_at_clock(
            &unix("2026-12-04T05:05:00Z").to_string(),
            &["Dec 4, 2025, 7:05am", "Dec 4, 2027, 7:05am"]
        ),
        [Value::Null, Value::Null]
    );
    // A reset exactly one five-hour window from the clock is accepted on either side; one
    // second further is refused.
    let label = ["Dec 4, 7:05am"];
    for (clock, expected) in [
        ("2026-12-04T02:05:00Z", at("2026-12-04T07:05:00Z")),
        ("2026-12-04T02:04:59Z", Value::Null),
        ("2026-12-04T12:05:00Z", at("2026-12-04T07:05:00Z")),
        ("2026-12-04T12:05:01Z", Value::Null),
    ] {
        assert_eq!(
            resets_at_clock(&unix(clock).to_string(), &label),
            std::slice::from_ref(&expected),
            "{clock}"
        );
    }
}

#[cfg(feature = "test-tools")]
#[test]
fn an_unusable_test_clock_falls_back_to_the_system_clock() {
    let next = DateTime::<Utc>::from(SystemTime::now()) + TimeDelta::minutes(20);
    let label = next.format("%b %-d, %-I:%M%P").to_string();
    let minute = json!(next.timestamp().div_euclid(60) * 60);
    for clock in ["not a number", "9223372036854775807"] {
        assert_eq!(
            resets_at_clock(clock, &[&label]),
            std::slice::from_ref(&minute),
            "{clock}"
        );
    }
}

#[test]
fn claude_usage_requires_a_zero_turn_local_result_and_valid_percentages() {
    let fleet = measured_usage_fleet(&["claude"]);
    let base: Value = serde_json::from_str(MACOS_UTC).unwrap();
    let mut steps = vec![json!({"stdout":"not json"})];
    for (field, value) in [
        ("type", json!("message")),
        ("subtype", json!("error")),
        ("is_error", json!(true)),
        ("local_command", json!("cost")),
    ] {
        let mut bad = base.clone();
        bad[field] = value;
        steps.push(json!({"stdout":bad.to_string()}));
    }
    for text in [
        "Current week (all models): unrecognized percentage",
        "Current week (all models): 101% used",
        "Current session: 11% used\nCurrent session: 15% used",
    ] {
        steps.push(json!({"stdout":with_windows(text).to_string()}));
    }
    let malformed = steps.len();
    for (field, value) in [
        ("num_turns", json!(1)),
        ("duration_api_ms", json!(500)),
        ("total_cost_usd", json!(0.01)),
        ("modelUsage", json!({"unknown-model":{}})),
    ] {
        let mut bad = base.clone();
        bad[field] = value;
        steps.push(json!({"stdout":bad.to_string()}));
    }
    for field in [
        "input_tokens",
        "output_tokens",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
    ] {
        let mut bad = base.clone();
        bad["usage"][field] = json!(1);
        steps.push(json!({"stdout":bad.to_string()}));
    }
    let mut bad = base;
    bad["usage"]["output_tokens_details"]["thinking_tokens"] = json!(1);
    steps.push(json!({"stdout":bad.to_string()}));
    fleet.script("claude", json!(steps));
    let mut server = fleet.server("codex");
    for index in 0..steps.len() {
        let report = usage(&mut server, json!({"providers":["claude"]}));
        let reason = if index < malformed {
            "invalid_report"
        } else {
            "unexpected_turn"
        };
        assert_eq!(report["claude"]["status"], "unavailable");
        assert_eq!(report["claude"]["reason"], reason);
        assert_eq!(report["claude"]["routable"], false);
    }
}

/// Runs one `usage` call per full reset label, zone included, under `heading` with the server's
/// clock pinned to `clock`, and returns the reset each label yielded.
#[cfg(feature = "test-tools")]
fn zoned_resets(heading: &str, clock: &str, labels: &[&str]) -> Vec<Value> {
    let fleet = measured_usage_fleet(&["claude"]);
    let steps: Vec<Value> = labels
        .iter()
        .map(|label| {
            let reply = with_windows(&format!("{heading}: 14% used · resets {label}"));
            json!({"stdout":reply.to_string()})
        })
        .collect();
    fleet.script("claude", json!(steps));
    let mut command = fleet.command("codex");
    command.env("PROXENOS_TEST_NOW_UNIX", clock);
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");
    labels
        .iter()
        .map(|_| {
            let report = usage(&mut server, json!({"providers":["claude"]}));
            report["claude"]["windows"][0]["resets_at_unix_seconds"].clone()
        })
        .collect()
}

#[cfg(feature = "test-tools")]
#[test]
fn claude_usage_reads_reset_labels_in_the_zone_the_cli_names() {
    let unix = |text: &str| DateTime::parse_from_rfc3339(text).unwrap().timestamp();
    let at = |text: &str| json!(unix(text));
    let session = "Current session";
    // On Windows the CLI ignores TZ=UTC and names the host's zone, as in
    // `resets Dec 11, 8am (Europe/Budapest)` measured on 2026-12-06 with Claude Code 2.1.337.
    assert_eq!(
        zoned_resets(
            "Current week (all models)",
            &unix("2026-12-06T10:00:00Z").to_string(),
            &["Dec 11, 8am (Europe/Budapest)"]
        ),
        [at("2026-12-11T07:00:00Z")]
    );
    // Every zone the database knows reads the same instant. An unknown zone, a name that stands
    // for no place (`Etc/Unknown`, `Factory`), or a label whose zone is not enclosed in
    // parentheses, leaves the reset unknown.
    assert_eq!(
        zoned_resets(
            session,
            &unix("2026-12-06T06:00:00Z").to_string(),
            &[
                "Dec 6, 7am (UTC)",
                "Dec 6, 7am (Etc/UTC)",
                "Dec 6, 2am (America/New_York)",
                "Dec 6, 8am (Mars/Olympus)",
                "Dec 6, 7am (Etc/Unknown)",
                "Dec 6, 7am (Factory)",
                "Dec 6, 8am (Europe/Budapest",
                "Dec 6, 8am Europe/Budapest",
                "Dec 6, 8am Europe/Budapest)",
                "Dec 6, 8am ()",
            ]
        ),
        [
            at("2026-12-06T07:00:00Z"),
            at("2026-12-06T07:00:00Z"),
            at("2026-12-06T07:00:00Z"),
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
        ]
    );
    // Budapest moved its clocks from 2am to 3am on 2026-03-29, so 2:30am did not happen there.
    assert_eq!(
        zoned_resets(
            session,
            &unix("2026-03-29T00:00:00Z").to_string(),
            &[
                "Mar 29, 2:30am (Europe/Budapest)",
                "Mar 29, 3:30am (Europe/Budapest)"
            ]
        ),
        [Value::Null, at("2026-03-29T01:30:00Z")]
    );
    // Budapest moved its clocks from 3am back to 2am on 2026-10-25, so 2:30am happened twice.
    // The earlier instant, in summer time, is the one read.
    assert_eq!(
        zoned_resets(
            session,
            &unix("2026-10-25T00:00:00Z").to_string(),
            &[
                "Oct 25, 2:30am (Europe/Budapest)",
                "Oct 25, 3:30am (Europe/Budapest)"
            ]
        ),
        [at("2026-10-25T00:30:00Z"), at("2026-10-25T02:30:00Z")]
    );
}
