//! Resource accounting and optional memory limits across platforms (D18).

use serde_json::{Value, json};

use crate::provider_support::{Fleet, call, turn};

#[test]
fn accounting_reports_platform_method_caveats_memory_and_cpu() {
    let fleet = Fleet::new(&["agy"]);
    let mut step = turn("measured");
    step["alloc_bytes"] = json!(16_u64 << 20);
    step["burn_cpu_ms"] = json!(80);
    step["sleep_ms"] = json!(250);
    fleet.script("agy", json!([step]));

    let mut server = fleet.server("claude");

    // Parameter validation for wait and memory_limit_bytes.
    for bad in [
        json!({"prompt": "x", "wait": "false"}),
        json!({"prompt": "x", "memory_limit_bytes": 0}),
        json!({"prompt": "x", "memory_limit_bytes": -10}),
        json!({"prompt": "x", "memory_limit_bytes": "1024"}),
    ] {
        let rejected = call(&mut server, "antigravity", bad);
        assert_eq!(rejected["observed"]["failure"]["kind"], "invalid_request");
        assert!(rejected["observed"]["accounting"].is_null());
    }

    let result = call(&mut server, "antigravity", json!({"prompt": "measure"}));
    assert_eq!(result["observed"]["state"], "finished", "{result}");

    for accounting in [
        &result["observed"]["accounting"],
        &result["observed"]["attempts"][0]["accounting"],
    ] {
        #[cfg(target_os = "linux")]
        {
            assert_eq!(accounting["method"], "linux_proc_group_sample");
            assert!(accounting["samples"].as_u64().unwrap() >= 1);
            let caveats = accounting["caveats"].to_string().to_lowercase();
            assert!(caveats.contains("miss"), "{caveats}");
            assert!(caveats.contains("short-lived"), "{caveats}");
            assert!(caveats.contains("leave the process group"), "{caveats}");
            assert!(caveats.contains("double-counts"), "{caveats}");
            assert!(caveats.contains("4096"), "{caveats}");
            assert!(caveats.contains("evicted"), "{caveats}");
            assert!(
                caveats
                    .contains("4096-row cap can omit enough rss to miss a memory-limit crossing"),
                "{caveats}"
            );
        }
        #[cfg(target_os = "macos")]
        {
            assert_eq!(accounting["method"], "macos_proc_group_sample");
            assert!(accounting["samples"].as_u64().unwrap() >= 1);
            let caveats = accounting["caveats"].to_string().to_lowercase();
            assert!(caveats.contains("miss"), "{caveats}");
            assert!(caveats.contains("short-lived"), "{caveats}");
            assert!(caveats.contains("leave the process group"), "{caveats}");
            assert!(caveats.contains("double-counts"), "{caveats}");
            assert!(caveats.contains("4096"), "{caveats}");
            assert!(caveats.contains("evicted"), "{caveats}");
            assert!(
                caveats
                    .contains("4096-row cap can omit enough rss to miss a memory-limit crossing"),
                "{caveats}"
            );
        }
        #[cfg(windows)]
        {
            assert_eq!(accounting["method"], "windows_job_totals");
            assert!(accounting.get("samples").is_none());
            let caveats = accounting["caveats"].to_string().to_lowercase();
            assert!(caveats.contains("committed"), "{caveats}");
            assert!(caveats.contains("refuse"), "{caveats}");
            assert!(caveats.contains("best effort"), "{caveats}");
            assert!(caveats.contains("abnormal_exit"), "{caveats}");
        }
        assert!(accounting["memory_limit_bytes"].is_null());
        assert_eq!(accounting["memory_limit_exceeded"], false);
        assert!(
            accounting["peak_memory_bytes"].as_u64().unwrap() >= (16_u64 << 20),
            "{accounting}"
        );
        assert!(
            accounting["cpu_time_ms"].as_u64().unwrap() > 0,
            "{accounting}"
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn macos_accounting_ignores_a_listed_pid_in_another_group() {
    use crate::common::Server;

    let fleet = Fleet::new(&["agy"]);
    let mut step = turn("replacement ignored");
    step["sleep_ms"] = json!(250);
    fleet.script("agy", json!([step]));

    let mut command = fleet.command("claude");
    // The live test process is outside the stub's new session and process group.
    command.env(
        "PROXENOS_TEST_MACOS_SAMPLE_PID",
        std::process::id().to_string(),
    );
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");
    let result = call(
        &mut server,
        "antigravity",
        json!({"prompt": "sample a replaced PID", "memory_limit_bytes": 1}),
    );

    assert_eq!(result["observed"]["state"], "finished", "{result}");
    let accounting = &result["observed"]["accounting"];
    assert!(accounting["samples"].as_u64().unwrap() > 1, "{accounting}");
    assert_eq!(accounting["peak_memory_bytes"], Value::Null, "{accounting}");
    assert_eq!(accounting["cpu_time_ms"], Value::Null, "{accounting}");
    assert_eq!(accounting["memory_limit_exceeded"], false, "{accounting}");
}

#[test]
fn memory_limit_is_honoured_when_under_and_triggers_memory_limit_failure_when_exceeded() {
    let fleet = Fleet::new(&["agy"]);
    let mut baseline_step = turn("baseline");
    baseline_step["sleep_ms"] = json!(200);
    let mut under_step = turn("within limit");
    under_step["sleep_ms"] = json!(200);
    let mut over_step = turn("over limit");
    over_step["alloc_bytes"] = json!(64_u64 << 20);
    over_step["sleep_ms"] = json!(10_000);
    fleet.script(
        "agy",
        Value::Array(vec![baseline_step, under_step, over_step]),
    );

    let mut server = fleet.server("claude");

    let baseline = call(&mut server, "antigravity", json!({"prompt": "baseline"}));
    assert_eq!(baseline["observed"]["state"], "finished", "{baseline}");
    let base_bytes = baseline["observed"]["accounting"]["peak_memory_bytes"]
        .as_u64()
        .unwrap();

    // Limit well above baseline: delegation finishes cleanly.
    let generous = base_bytes + (64 << 20);
    let under = call(
        &mut server,
        "antigravity",
        json!({"prompt": "under", "memory_limit_bytes": generous}),
    );
    assert_eq!(under["observed"]["state"], "finished", "{under}");
    assert_eq!(
        under["observed"]["accounting"]["memory_limit_bytes"],
        generous
    );
    assert_eq!(
        under["observed"]["accounting"]["memory_limit_exceeded"],
        false
    );

    // Limit above baseline but below the stub's 64 MiB allocation: deterministic memory_limit failure.
    let tight = base_bytes + (16 << 20);
    let over = call(
        &mut server,
        "antigravity",
        json!({"prompt": "over", "memory_limit_bytes": tight}),
    );
    assert_eq!(over["observed"]["state"], "failed", "{over}");
    assert_eq!(
        over["observed"]["failure"]["kind"], "memory_limit",
        "{over}"
    );
    assert_eq!(over["failure"]["kind"], "memory_limit", "{over}");
    assert_eq!(over["failure"]["source"], "observed", "{over}");
    assert_eq!(over["observed"]["accounting"]["memory_limit_bytes"], tight);
    assert_eq!(
        over["observed"]["accounting"]["memory_limit_exceeded"],
        true
    );
    #[cfg(unix)]
    assert!(
        over["observed"]["accounting"]["peak_memory_bytes"]
            .as_u64()
            .unwrap()
            > tight,
        "{over}"
    );
}

#[test]
fn accounting_preserves_exited_child_cpu_time() {
    let fleet = Fleet::new(&["agy"]);
    let mut step = turn("child burned");
    step["child_burn_cpu_ms"] = json!(150);
    step["child_sleep_ms"] = json!(300);
    step["sleep_ms"] = json!(300);
    fleet.script("agy", json!([step]));

    let mut server = fleet.server("claude");
    let result = call(&mut server, "antigravity", json!({"prompt": "child cpu"}));
    assert_eq!(result["observed"]["state"], "finished", "{result}");
    assert!(
        result["observed"]["accounting"]["cpu_time_ms"]
            .as_u64()
            .unwrap()
            >= 50,
        "exited child CPU time was lost: {result}"
    );
}

#[cfg(unix)]
#[test]
fn memory_limit_stop_runs_once_skips_output_read_and_beats_timeout() {
    use std::time::{Duration, Instant};

    let fleet = Fleet::new(&["codex"]);
    let finished = include_str!("../fixtures/codex/finished.jsonl");
    fleet.script(
        "codex",
        json!([
            {"stdout": finished, "sleep_ms": 150},
            {
                "stdout": finished,
                "replace_output_with_dir": true,
                "alloc_bytes": 64_u64 << 20,
                "sleep_ms": 60_000
            }
        ]),
    );

    let mut server = fleet.server("claude");
    let baseline = call(&mut server, "codex", json!({"prompt": "baseline"}));
    assert_eq!(baseline["observed"]["state"], "finished", "{baseline}");
    let base_bytes = baseline["observed"]["accounting"]["peak_memory_bytes"]
        .as_u64()
        .unwrap();

    // timeout_ms is shorter than Unix's 3 s SIGTERM grace, and the stub replaced -o with a dir.
    // A single MemoryLimit stop must finish without running a second stop, without reading output
    // (no capture error), and classify as memory_limit rather than timeout.
    let tight = base_bytes + (16 << 20);
    let started = Instant::now();
    let over = call(
        &mut server,
        "codex",
        json!({
            "prompt": "over with short timeout and bad output",
            "memory_limit_bytes": tight,
            "timeout_ms": 2_500
        }),
    );
    let elapsed = started.elapsed();
    assert_eq!(over["observed"]["state"], "failed", "{over}");
    assert_eq!(
        over["observed"]["failure"]["kind"], "memory_limit",
        "memory_limit must precede timeout and capture checks: {over}"
    );
    assert_eq!(over["failure"]["kind"], "memory_limit", "{over}");
    assert_eq!(over["failure"]["source"], "observed", "{over}");
    assert_eq!(
        over["observed"]["accounting"]["memory_limit_exceeded"],
        true
    );
    assert!(
        elapsed < Duration::from_millis(5_500),
        "memory-limit stop ran more than one stop ({elapsed:?}): {over}"
    );
}
