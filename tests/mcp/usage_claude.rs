//! Claude subscription reads are exercised through the MCP server and stub CLI.
use std::time::SystemTime;

use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};

#[cfg(feature = "test-tools")]
use crate::common::Server;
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
        // Chrono would accept some of these, but the CLI never prints them.
        ("Dec11, 7:05am".to_owned(), None),
        ("Dec 04, 7:05am".to_owned(), None),
        ("Dec 4, 07:05am".to_owned(), None),
        ("Dec 4, 0:05am".to_owned(), None),
        ("Dec 4, 13:05pm".to_owned(), None),
        ("Dec 4, 7:05".to_owned(), None),
        ("Dec 4, 7:5am".to_owned(), None),
        ("Dec 4, 7:60am".to_owned(), None),
        ("Dec 4, 7:x5am".to_owned(), None),
        ("Dec 4, 7:am".to_owned(), None),
        ("dec 4, 7:05am".to_owned(), None),
        ("DEC 4, 7:05am".to_owned(), None),
        ("December 4, 7:05am".to_owned(), None),
        ("Dec 32, 7:05am".to_owned(), None),
        ("Dec 100, 7:05am".to_owned(), None),
        ("Dec 4, 26, 7:05am".to_owned(), None),
        ("Dec 4, 20x6, 7:05am".to_owned(), None),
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
