//! Claude subscription reads are exercised through the MCP server and stub CLI.
use std::time::SystemTime;

use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};

use super::{measured_usage_fleet, usage};

const MACOS_UTC: &str = include_str!("../fixtures/claude/usage-macos-utc.stdout.json");
const MACOS_LOCAL: &str = include_str!("../fixtures/claude/usage-macos.stdout.json");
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
