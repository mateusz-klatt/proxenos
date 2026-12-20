//! Antigravity quota reads through the MCP server and a stub CLI.

use serde_json::{Value, json};

use super::{measured_usage_fleet, usage};

fn quota(id: &str, remaining_fraction: f64, reset_time: &str) -> Value {
    json!({"id":id,"remaining_fraction":remaining_fraction,"reset_time":reset_time})
}

fn standalone(buckets: Vec<Value>) -> Value {
    json!({
        "status":"SUCCESS",
        "num_turns":0,
        "usage":{"input_tokens":0,"output_tokens":0,"thinking_tokens":0,
                 "cache_read_tokens":0,"total_tokens":0},
        "response":"private@example.invalid",
        "command":{"name":"usage","data":{"groups":[{"buckets":buckets}]}}
    })
}

#[test]
fn antigravity_reads_shared_buckets_from_the_measured_local_command() {
    let fleet = measured_usage_fleet(&["agy"]);
    fleet.script(
        "agy",
        json!([{"stdout":include_str!(
            "../fixtures/antigravity/captured-usage-macos-2026-11-30.stdout.json"
        )}]),
    );
    let mut server = fleet.server("antigravity");
    let response = usage(&mut server, json!({"providers":["antigravity"]}));
    let report = &response["antigravity"];
    assert!(matches!(
        report["status"].as_str(),
        Some("freshness_unknown" | "stale")
    ));
    assert_eq!(report["source"], "cli_usage");
    assert_eq!(report["routable"], false);
    let windows = report["windows"].as_array().unwrap();
    assert_eq!(windows.len(), 4);
    for (window, (bucket, period, minutes, used, reset)) in windows.iter().zip([
        (
            "gemini",
            "weekly",
            10_080,
            80.35437315702438,
            Some(1_796_292_770),
        ),
        (
            "gemini",
            "five_hour",
            300,
            9.3720555305481,
            Some(1_796_090_902),
        ),
        (
            "claude_gpt",
            "weekly",
            10_080,
            57.00206756591797,
            Some(1_796_294_324),
        ),
        ("claude_gpt", "five_hour", 300, 0.0, None),
    ]) {
        assert_eq!(window["bucket"], bucket);
        assert_eq!(window["period"], period);
        assert_eq!(window["duration_minutes"], minutes);
        assert!((window["used_percent"].as_f64().unwrap() - used).abs() < 1e-8);
        assert_eq!(window["resets_at_unix_seconds"], json!(reset));
    }
    let records = fleet.records();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0]["args"], json!(["--version"]));
    assert_eq!(
        records[1]["args"],
        json!(["--output-format", "json", "--print", "/usage"])
    );
}

#[test]
fn antigravity_reads_capture_where_unused_bucket_omits_reset_time() {
    let fleet = measured_usage_fleet(&["agy"]);
    fleet.script(
        "agy",
        json!([{"stdout":include_str!(
            "../fixtures/antigravity/captured-usage-linux-2026-12-19.stdout.json"
        )}]),
    );
    let mut server = fleet.server("antigravity");
    let response = usage(&mut server, json!({"providers":["antigravity"]}));
    let report = &response["antigravity"];
    assert!(
        matches!(
            report["status"].as_str(),
            Some("freshness_unknown" | "stale")
        ),
        "{report}"
    );
    assert_eq!(report["source"], "cli_usage");
    assert_eq!(report["routable"], false);
    let windows = report["windows"].as_array().unwrap();
    assert_eq!(windows.len(), 4);
    for (window, (bucket, period, minutes, used, reset)) in windows.iter().zip([
        (
            "gemini",
            "weekly",
            10_080,
            14.341133832931519,
            Some(1_798_320_331_i64),
        ),
        (
            "gemini",
            "five_hour",
            300,
            26.816177368164062,
            Some(1_797_734_988),
        ),
        ("claude_gpt", "weekly", 10_080, 50.0, Some(1_797_878_449)),
        ("claude_gpt", "five_hour", 300, 0.0, None),
    ]) {
        assert_eq!(window["bucket"], bucket);
        assert_eq!(window["period"], period);
        assert_eq!(window["duration_minutes"], minutes);
        assert!((window["used_percent"].as_f64().unwrap() - used).abs() < 1e-8);
        assert_eq!(window["resets_at_unix_seconds"], json!(reset));
    }
}

#[test]
fn antigravity_distinguishes_elapsed_unknown_and_absent_windows() {
    let fleet = measured_usage_fleet(&["agy"]);
    let steps = [
        standalone(vec![quota("gemini-5h", 0.2, "2000-01-01T00:00:00Z")]),
        standalone(vec![
            quota("gemini-5h", 0.2, "9999-12-31T23:59:59Z"),
            quota("3p-5h", 1.0, "1970-01-01T00:00:00Z"),
        ]),
        standalone(vec![json!({"id":"3p-5h","remaining_fraction":1.0})]),
        standalone(vec![quota("private-bucket", 1.0, "private-reset")]),
    ];
    fleet.script(
        "agy",
        json!(steps.map(|frame| json!({"stdout":frame.to_string()}))),
    );
    let mut server = fleet.server("codex");
    for (status, count, first_reset) in [
        ("stale", 1, Some(946_684_800_i64)),
        ("freshness_unknown", 2, Some(253_402_300_799)),
        ("freshness_unknown", 1, None),
        ("no_windows", 0, None),
    ] {
        let response = usage(&mut server, json!({"providers":["antigravity"]}));
        let report = &response["antigravity"];
        assert_eq!(report["status"], status, "{report}");
        assert_eq!(report["source"], "cli_usage");
        assert_eq!(report["routable"], false);
        assert_eq!(report["windows"].as_array().unwrap().len(), count);
        assert_eq!(
            report["windows"][0]["resets_at_unix_seconds"],
            json!(first_reset)
        );
        assert!(!report.to_string().contains("private"));
    }
}

#[test]
fn antigravity_rejects_nonstandalone_and_malformed_results() {
    let fleet = measured_usage_fleet(&["agy"]);
    let bucket = quota("gemini-5h", 0.2, "9999-12-31T23:59:59Z");
    let mut steps = vec![json!({"stdout":"invalid JSON"})];
    for (path, replacement) in [
        ("/status", json!("ERROR")),
        ("/command/name", json!("model")),
        ("/num_turns", json!(1)),
        ("/usage/input_tokens", json!(1)),
        ("/usage/output_tokens", json!(1)),
        ("/usage/thinking_tokens", json!(1)),
        ("/usage/cache_read_tokens", json!(1)),
        ("/usage/total_tokens", json!(1)),
        ("/usage", Value::Null),
    ] {
        let mut frame = standalone(vec![bucket.clone()]);
        *frame.pointer_mut(path).unwrap() = replacement;
        steps.push(json!({"stdout":frame.to_string()}));
    }
    for frame in [
        standalone(vec![bucket.clone(), bucket]),
        standalone(vec![quota("gemini-5h", 1.1, "9999-12-31T23:59:59Z")]),
        standalone(vec![quota("gemini-5h", 0.2, "private-reset")]),
        standalone(vec![quota("gemini-5h", 1.0, "")]),
        standalone(vec![
            json!({"id":"gemini-5h","remaining_fraction":1.0,"reset_time":null}),
        ]),
    ] {
        steps.push(json!({"stdout":frame.to_string()}));
    }
    let count = steps.len();
    fleet.script("agy", json!(steps));
    let mut server = fleet.server("codex");
    for _ in 0..count {
        let response = usage(&mut server, json!({"providers":["antigravity"]}));
        let report = &response["antigravity"];
        assert_eq!(report["status"], "unavailable", "{report}");
        assert_eq!(report["reason"], "invalid_report", "{report}");
        assert_eq!(report["routable"], false);
        assert!(report["windows"].is_null());
        assert!(!report.to_string().contains("private"));
    }
    fleet.assert_steps_remaining("agy", 0);
}
