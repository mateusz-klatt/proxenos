//! Discovery observes PATH at first use and runs probes under D6 (D1, D7).

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::common::{EXIT_WAIT, Server, WAIT, text};
use crate::provider_support::{Fleet, assert_observed_failure, call, turn};

fn install(file: &Path) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let stub = crate::provider_support::stub();
    fs::hard_link(stub, file).unwrap_or_else(|error| {
        panic!(
            "hard-linking {} to {} failed: {error}",
            stub.display(),
            file.display()
        )
    });
}

fn listed(server: &mut Server) -> Vec<String> {
    let response = server.request(12, "tools/list", json!({}));
    response["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .filter(|name| !name.starts_with("test_") && !matches!(*name, "await" | "cancel" | "usage"))
        .map(str::to_owned)
        .collect()
}

fn version(fleet: &Fleet, cli: &str, step: Value) {
    fs::write(fleet.root.join(format!("{cli}.version")), step.to_string()).unwrap();
}

fn version_probes(fleet: &Fleet) -> usize {
    fleet
        .records()
        .iter()
        .filter(|record| record["args"] == json!(["--version"]))
        .count()
}

/// One call probes once. The returned record is that `--version` invocation.
#[cfg(windows)]
fn probe_record(server: &mut Server, fleet: &Fleet, tool: &str) -> Value {
    let before = fleet.records().len();
    let _ = call(server, tool, json!({"prompt": "locate"}));
    let added: Vec<_> = fleet
        .records()
        .into_iter()
        .skip(before)
        .filter(|record| {
            record["args"]
                .as_array()
                .and_then(|args| args.last())
                .is_some_and(|arg| arg.as_str() == Some("--version"))
        })
        .collect();
    assert_eq!(added.len(), 1, "version probes from the call: {added:?}");
    added.into_iter().next().unwrap()
}

#[test]
fn first_list_freezes_discovery_and_omits_both_tools_of_the_client() {
    let fleet = Fleet::new(&["codex", "agy"]);
    for (client, visible) in [("codex", "antigravity"), ("antigravity", "codex")] {
        let probes = fleet.records().len();
        let mut server = fleet.server(client);
        assert_eq!(fleet.records().len(), probes, "handshake started discovery");
        let names = listed(&mut server);
        assert_eq!(names, [visible.to_owned(), format!("{visible}-reply")]);
        assert_eq!(
            fleet.records().len(),
            probes,
            "tools/list started a version probe"
        );
        assert_eq!(listed(&mut server), names);
        assert_eq!(
            fleet.records().len(),
            probes,
            "a second list started a version probe"
        );
        let denied = server.call(13, client, json!({"prompt":"own provider"}));
        assert_eq!(denied["error"]["code"], -32602);
        assert_eq!(fleet.records().len(), probes);
    }
}

#[test]
fn absent_at_discovery_stays_absent_after_install_until_the_server_restarts() {
    let fleet = Fleet::new(&[]);
    let path = fleet
        .root
        .join("bin")
        .join(format!("codex{}", std::env::consts::EXE_SUFFIX));
    let mut server = fleet.server("claude");
    assert!(listed(&mut server).is_empty());
    install(&path);
    assert!(listed(&mut server).is_empty());
    let absent = call(&mut server, "codex", json!({"prompt":"before restart"}));
    assert_observed_failure(&absent, "not_found", "Could not find codex");
    assert!(fleet.records().is_empty());
    let mut restarted = fleet.server("claude");
    assert_eq!(listed(&mut restarted), ["codex", "codex-reply"]);
}

#[test]
fn failed_version_check_stays_listed_and_recovers_on_call() {
    let fleet = Fleet::new(&["agy"]);
    let ready = fleet.root.join("fail.ready");
    let release = fleet.root.join("fail.release");
    version(
        &fleet,
        "agy",
        json!({
            "ready": ready,
            "wait_for": release,
            "stderr": "stub initialization failed",
            "code": 17
        }),
    );
    let mut server = fleet.server("claude");
    assert_eq!(listed(&mut server), ["antigravity", "antigravity-reply"]);
    assert!(!ready.exists(), "tools/list started the version probe");
    assert!(fleet.records().is_empty(), "tools/list recorded a probe");
    server.start_call(4, "antigravity", json!({"prompt": "first"}));
    let until = Instant::now() + WAIT;
    while !ready.exists() {
        assert!(
            Instant::now() < until,
            "the call did not start a version probe"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(fleet.records().len(), 1, "{:?}", fleet.records());
    fs::write(&release, []).unwrap();
    let failed: Value = serde_json::from_str(text(&server.response(4))).unwrap();
    assert_observed_failure(&failed, "launch", "exit code 17");
    let message = failed["observed"]["failure"]["message"].as_str().unwrap();
    assert!(
        !message.contains("stub initialization failed"),
        "observed failure leaked CLI stderr: {failed}"
    );
    assert_eq!(
        failed["reported"]["diagnostic"], "stub initialization failed",
        "{failed}"
    );
    assert_eq!(
        fleet.records().len(),
        1,
        "the failed probe was recorded twice"
    );

    version(
        &fleet,
        "agy",
        json!({"stdout":"version unavailable","code":1}),
    );
    let failed = call(&mut server, "antigravity", json!({"prompt":"again"}));
    assert_observed_failure(&failed, "launch", "exit code 1");
    let message = failed["observed"]["failure"]["message"].as_str().unwrap();
    assert!(
        !message.contains("version unavailable"),
        "observed failure leaked CLI stdout: {failed}"
    );
    assert_eq!(
        failed["reported"]["diagnostic"], "version unavailable",
        "{failed}"
    );
    assert_eq!(fleet.records().len(), 2, "a failed probe was cached");
    fs::remove_file(fleet.root.join("agy.version")).unwrap();
    fleet.script("agy", json!([turn("answer"), turn("cached")]));
    let success = call(&mut server, "antigravity", json!({"prompt":"after repair"}));
    assert_eq!(success["observed"]["state"], "finished", "{success}");
    assert_eq!(success["reported"]["content"], "answer");
    assert_eq!(version_probes(&fleet), 3, "the repaired CLI was not probed");
    let cached = call(
        &mut server,
        "antigravity",
        json!({"prompt":"again after success"}),
    );
    assert_eq!(cached["observed"]["state"], "finished", "{cached}");
    assert_eq!(cached["reported"]["content"], "cached");
    fleet.assert_steps_remaining("agy", 0);
    assert_eq!(
        version_probes(&fleet),
        3,
        "a successful probe was run again"
    );
    assert_eq!(fleet.records().len(), 5, "{:?}", fleet.records());
}

#[test]
fn version_probe_strips_colour_and_retries_after_a_foreign_version() {
    let fleet = Fleet::new(&["codex"]);
    let foreign =
        include_str!("../fixtures/grok/captured-usage-version-macos-2026-11-30.stdout.txt");
    version(
        &fleet,
        "codex",
        json!({"stdout": format!("\x1b[0m\n\x1b[31m{}\x1b[0m\n", foreign.trim())}),
    );
    fleet.script(
        "codex",
        json!([{"stdout": include_str!("../fixtures/codex/finished.jsonl")}]),
    );

    let mut server = fleet.server("claude");
    assert_eq!(listed(&mut server), ["codex", "codex-reply"]);
    let rejected = call(&mut server, "codex", json!({"prompt":"wrong product"}));
    assert_observed_failure(&rejected, "launch", "another product answered");
    let message = rejected["failure"]["message"].as_str().unwrap();
    assert!(message.contains("looks like Grok"), "{rejected}");
    assert!(message.contains(foreign.trim()), "{rejected}");
    assert_eq!(rejected["reported"]["diagnostic"], foreign.trim());
    assert_eq!(version_probes(&fleet), 1);
    fleet.assert_steps_remaining("codex", 1);

    let own = include_str!("../fixtures/codex/captured-version-macos-2026-12-01.stdout.txt");
    version(
        &fleet,
        "codex",
        json!({"stdout": format!("\x1b[32m{}\x1b[0m\n", own.trim())}),
    );
    let repaired = call(&mut server, "codex", json!({"prompt":"after repair"}));
    assert_eq!(repaired["observed"]["state"], "finished", "{repaired}");
    assert_eq!(repaired["reported"]["content"], "The two paragraphs agree.");
    assert_eq!(version_probes(&fleet), 2, "the mismatch was cached");
    fleet.assert_steps_remaining("codex", 0);
}

#[test]
fn version_probe_keeps_incomplete_csi_text_for_identity() {
    let fleet = Fleet::new(&["codex"]);
    fleet.script(
        "codex",
        json!([{"stdout": include_str!("../fixtures/codex/finished.jsonl")}]),
    );

    let mut server = fleet.server("claude");
    for (stdout, expected_diagnostic) in [
        ("\x1b[3\ncodex-cli 0.172.0\n", "[3"),
        ("Other Product \x1b[1", "Other Product [1"),
    ] {
        version(&fleet, "codex", json!({"stdout": stdout}));
        let rejected = call(&mut server, "codex", json!({"prompt": "incomplete csi"}));
        assert_observed_failure(
            &rejected,
            "launch",
            &format!("unrecognised format: {expected_diagnostic:?}"),
        );
        let diagnostic = rejected["reported"]["diagnostic"].as_str().unwrap();
        assert_eq!(diagnostic, expected_diagnostic);
        assert!(!diagnostic.contains('\x1b'));
        fleet.assert_steps_remaining("codex", 1);
    }

    version(
        &fleet,
        "codex",
        json!({"stdout": "codex-cli 0.172.0 \x1b[1"}),
    );
    let accepted = call(
        &mut server,
        "codex",
        json!({"prompt": "trailing incomplete csi"}),
    );
    assert_eq!(accepted["observed"]["state"], "finished", "{accepted}");
    assert_eq!(accepted["reported"]["content"], "The two paragraphs agree.");
    assert_eq!(version_probes(&fleet), 3);
    fleet.assert_steps_remaining("codex", 0);
}

#[test]
fn unified_grok_cli_reports_unmeasured_generation_and_recovers() {
    let fleet = Fleet::new(&["grok"]);
    let unified =
        include_str!("../fixtures/grok/captured-usage-version-macos-2026-11-30.stdout.txt");
    let grok_start = include_str!("../fixtures/grok/captured-start.stdout.json");
    let mut grok_turn: Value = serde_json::from_str(grok_start).unwrap();
    grok_turn["sessionId"] = json!("{{arg}}");
    fleet.script(
        "grok",
        json!([{"stdout": grok_turn.to_string(), "stdout_arg": "--session-id"}]),
    );

    let mut server = fleet.server("claude");
    for version_line in [
        unified.trim(),
        "grok 2.0.7 (987654321abc, public 1.0.98) [unified]",
        // Releases before the 2.0.13 baseline, and lines without a plain release, stay refused.
        "grok 2.0.12 (0123456789ab, public 1.0.103) [unified]",
        "grok 2.0.13.1 (0123456789ab, public 1.0.104) [unified]",
        "grok 2.0.14-beta (0123456789ab, public 1.0.105) [unified]",
    ] {
        version(
            &fleet,
            "grok",
            json!({"stdout": format!("\x1b[32m{version_line}\x1b[0m\n")}),
        );
        let unmeasured = call(&mut server, "grok", json!({"prompt": "unified"}));
        assert_observed_failure(
            &unmeasured,
            "launch",
            "a new, unmeasured CLI generation, unsupported until captured, see #106",
        );
        let msg = unmeasured["failure"]["message"].as_str().unwrap();
        assert!(msg.contains(version_line), "{unmeasured}");
        assert!(!msg.contains("another product answered"), "{unmeasured}");
        assert!(!msg.contains("looks like"), "{unmeasured}");
        assert_eq!(unmeasured["reported"]["diagnostic"], version_line);
        fleet.assert_steps_remaining("grok", 1);
    }

    version(&fleet, "grok", json!({"stdout": "codex-cli 0.172.0"}));
    let foreign = call(&mut server, "grok", json!({"prompt": "foreign"}));
    assert_observed_failure(
        &foreign,
        "launch",
        "another product answered (looks like Codex)",
    );
    fleet.assert_steps_remaining("grok", 1);

    version(
        &fleet,
        "grok",
        json!({"stdout": "grok 1.0.92 (b06756fd6256)"}),
    );
    let repaired = call(&mut server, "grok", json!({"prompt": "repaired"}));
    assert_eq!(repaired["observed"]["state"], "finished", "{repaired}");
    assert_eq!(
        repaired["reported"]["content"],
        "Proxenos fixture answer 1."
    );
    fleet.assert_steps_remaining("grok", 0);
    // One probe per refused Unified line, one for the foreign line and one for the repair.
    assert_eq!(version_probes(&fleet), 7);
}

#[test]
fn bare_version_providers_refuse_distinctive_versions_and_accept_shared_semver() {
    let fleet = Fleet::new(&["agy", "kimi"]);
    fleet.script("agy", json!([turn("after upgrade")]));
    fleet.script(
        "kimi",
        json!([{"stdout": include_str!("../fixtures/kimi/captured-start.stdout.jsonl")}]),
    );
    let mut server = fleet.server("claude");
    let versions = [
        ("Codex", "codex-cli 5.6.7"),
        ("Claude Code", "5.6.7 (Claude Code)"),
        ("GitHub Copilot CLI", "GitHub Copilot CLI 5.6.7."),
        ("Grok", "grok 5.6.7 (abcdef012345)"),
    ];
    for (cli, provider) in [("agy", "antigravity"), ("kimi", "kimi")] {
        for (product, answer) in versions {
            version(&fleet, cli, json!({"stdout": answer}));
            let rejected = call(&mut server, provider, json!({"prompt":"wrong product"}));
            assert_observed_failure(&rejected, "launch", &format!("looks like {product}"));
        }
        fleet.assert_steps_remaining(cli, 1);
        version(&fleet, cli, json!({"stdout": "90.101.200-rc.3+build.9"}));
        let accepted = call(&mut server, provider, json!({"prompt":"after upgrade"}));
        assert_eq!(accepted["observed"]["state"], "finished", "{accepted}");
        fleet.assert_steps_remaining(cli, 0);
    }
    assert_eq!(version_probes(&fleet), 2 * (versions.len() + 1));
}

#[test]
fn empty_and_unrecognised_versions_refuse_the_call() {
    let fleet = Fleet::new(&["codex"]);
    let mut server = fleet.server("claude");
    for (stdout, expected) in [
        (" \n", "codex did not report a version"),
        (
            "Other Product 9.9.9",
            "unrecognised format: \"Other Product 9.9.9\"",
        ),
    ] {
        version(&fleet, "codex", json!({"stdout": stdout}));
        let rejected = call(&mut server, "codex", json!({"prompt":"should not run"}));
        assert_observed_failure(&rejected, "launch", expected);
    }
    assert_eq!(version_probes(&fleet), 2);
    assert_eq!(fleet.records().len(), 2);
}

#[test]
fn version_probe_cap_is_a_launch_failure_and_is_not_cached() {
    let fleet = Fleet::new(&["codex"]);
    version(
        &fleet,
        "codex",
        json!({"stdout": "ready", "wait_for": fleet.root.join("hold-probe-open")}),
    );
    let (command, failure_file) = fleet.supervision_test_command("claude");
    fs::write(&failure_file, "version-cap").unwrap();
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");
    server.start_call(
        17,
        "codex",
        json!({"prompt": "probe cap", "timeout_ms": 14_400_000}),
    );
    let frame = server.next_frame(Instant::now() + EXIT_WAIT).unwrap();
    assert_eq!(frame["id"], 17);
    let failed: Value = serde_json::from_str(text(&frame)).unwrap();
    assert_observed_failure(
        &failed,
        "launch",
        "Version check exceeded the ten-second probe limit",
    );
    assert_eq!(version_probes(&fleet), 1);
    fs::remove_file(failure_file).unwrap();
    version(
        &fleet,
        "codex",
        json!({"code": 1, "stdout": "still broken"}),
    );
    let again = call(&mut server, "codex", json!({"prompt": "after timeout"}));
    assert_observed_failure(&again, "launch", "exit code 1");
    assert_eq!(fleet.records().len(), 2, "a timed-out probe was cached");
}

#[test]
fn call_deadline_survives_a_version_probe_stop_error() {
    let fleet = Fleet::new(&["agy"]);
    version(
        &fleet,
        "agy",
        json!({"stdout": "ready", "wait_for": fleet.root.join("hold-probe-open")}),
    );
    let (command, failure_file) = fleet.supervision_test_command("claude");
    fs::write(failure_file, "version-stop").unwrap();
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");
    assert_eq!(listed(&mut server), ["antigravity", "antigravity-reply"]);

    server.start_call(
        17,
        "antigravity",
        json!({"prompt": "deadline during probe", "timeout_ms": 3_600_000}),
    );
    let frame = server.next_frame(Instant::now() + EXIT_WAIT).unwrap();
    assert_eq!(frame["id"], 17);
    let failed: Value = serde_json::from_str(text(&frame)).unwrap();
    assert_observed_failure(&failed, "timeout", "Version check exceeded its deadline");
    assert!(
        failed["failure"]["message"]
            .as_str()
            .unwrap()
            .contains("injected stop failure"),
        "{failed}"
    );
    assert!(failed["observed"]["passed"].is_null(), "{failed}");
    let records = fleet.records();
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["args"], json!(["--version"]));
}

#[test]
fn tool_list_returns_without_starting_version_probes() {
    let fleet = Fleet::new(&["codex", "agy"]);
    let codex_ready = fleet.root.join("codex-version.ready");
    let agy_ready = fleet.root.join("agy-version.ready");
    let release = fleet.root.join("codex-version.release");
    version(
        &fleet,
        "codex",
        json!({"ready": &codex_ready, "wait_for": &release, "stdout": "codex-cli 9.9.9"}),
    );
    version(
        &fleet,
        "agy",
        json!({"ready": &agy_ready, "wait_for": &release, "stdout": "9.9.9"}),
    );
    fleet.script(
        "codex",
        json!([{"stdout": include_str!("../fixtures/codex/finished.jsonl"), "final_message": "after locate"}]),
    );
    let mut server = fleet.server("claude");
    let names = listed(&mut server);
    assert_eq!(
        names,
        [
            "codex".to_owned(),
            "codex-reply".to_owned(),
            "antigravity".to_owned(),
            "antigravity-reply".to_owned()
        ]
    );
    assert!(fleet.records().is_empty(), "{:?}", fleet.records());
    assert!(!codex_ready.exists() && !agy_ready.exists());
    assert_eq!(listed(&mut server), names);
    assert!(
        fleet.records().is_empty(),
        "the second list started a version probe: {:?}",
        fleet.records()
    );
    assert!(!codex_ready.exists() && !agy_ready.exists());
    server.start_call(4, "codex", json!({"prompt": "after the list"}));
    let until = Instant::now() + WAIT;
    while !codex_ready.exists() {
        assert!(
            Instant::now() < until,
            "the call did not start the codex probe"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !agy_ready.exists(),
        "listing or the codex call probed antigravity"
    );
    assert_eq!(version_probes(&fleet), 1, "{:?}", fleet.records());
    fs::write(&release, []).unwrap();
    let answer: Value = serde_json::from_str(text(&server.response(4))).unwrap();
    assert_eq!(answer["observed"]["state"], "finished", "{answer}");
    assert_eq!(answer["reported"]["content"], "after locate");
    assert_eq!(version_probes(&fleet), 1, "{:?}", fleet.records());
}

#[test]
fn cancelling_a_list_during_locate_does_not_start_version_probes() {
    let fleet = Fleet::new(&["agy"]);
    let ready = fleet.root.join("probe.ready");
    let release = fleet.root.join("probe.release");
    version(
        &fleet,
        "agy",
        json!({"ready": &ready, "wait_for": &release, "stdout": "1.2.3"}),
    );
    fleet.script("agy", json!([turn("after the cancelled scan")]));
    let gate_path = fleet.root.join("locate.lock");
    fs::File::create(&gate_path).unwrap();
    let mut command = fleet.command("claude");
    command.env("PROXENOS_TEST_DISCOVERY_LOCATE_LOCK", &gate_path);
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");
    let gate = fs::File::open(&gate_path).unwrap();
    gate.lock().unwrap();
    server.send(&json!({"jsonrpc":"2.0","id":22,"method":"tools/list","params":{}}));
    server.wait_for_stderr("discovery locate waiting on test gate");
    // The list owns the scan. A call that starts while locate is still blocked must be
    // able to time out before any CLI is published.
    server.start_call(
        30,
        "antigravity",
        json!({"prompt": "during locate", "timeout_ms": 400}),
    );
    let early: Value = serde_json::from_str(text(&server.response(30))).unwrap();
    assert_observed_failure(&early, "timeout", "Version check exceeded its deadline");
    assert!(
        !ready.exists(),
        "a call that timed out during locate started a version probe"
    );
    server.send(
        &json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":22}}),
    );
    server.wait_for_stderr("discovery list cancelled before locate finished");
    gate.unlock().unwrap();
    assert_eq!(listed(&mut server), ["antigravity", "antigravity-reply"]);
    assert!(
        !ready.exists(),
        "the cancelled list started a version probe"
    );
    assert!(fleet.records().is_empty(), "listing a found CLI probed it");
    server.start_call(8, "antigravity", json!({"prompt": "run after cancel"}));
    let until = Instant::now() + WAIT;
    while !ready.exists() {
        assert!(Instant::now() < until, "the call did not re-probe");
        std::thread::sleep(Duration::from_millis(10));
    }
    fs::write(&release, []).unwrap();
    let answer: Value = serde_json::from_str(text(&server.response(8))).unwrap();
    assert_eq!(answer["observed"]["state"], "finished", "{answer}");
    assert_eq!(answer["reported"]["content"], "after the cancelled scan");
    let version_probes = fleet
        .records()
        .into_iter()
        .filter(|record| record["args"] == json!(["--version"]))
        .count();
    assert_eq!(
        version_probes, 1,
        "the call did not reuse a cancelled probe"
    );
    fleet.assert_steps_remaining("agy", 0);
}

#[test]
fn closing_input_cancels_the_running_version_probe() {
    let fleet = Fleet::new(&["codex"]);
    version(&fleet, "codex", json!({"sleep_ms":60000}));
    let mut server = fleet.server("claude");
    server.start_call(3, "codex", json!({"prompt":"disconnect"}));
    let until = Instant::now() + WAIT;
    while fs::metadata(fleet.root.join("invocations")).map_or(true, |m| m.len() == 0) {
        assert!(Instant::now() < until, "probe did not start");
        std::thread::sleep(Duration::from_millis(10));
    }
    server.close_input();
    server.wait_for_stderr("discovery version check cancelled");
    let reply = server.response(3);
    let envelope: Value = serde_json::from_str(text(&reply)).unwrap();
    assert_observed_failure(&envelope, "cancellation", "Version check was cancelled");
    assert_eq!(fleet.records().len(), 1);
}

#[test]
fn an_unlaunchable_first_path_match_wins_over_a_working_fallback() {
    let fleet = Fleet::new(&[]);
    let native = format!("agy{}", std::env::consts::EXE_SUFFIX);
    let broken = fleet.root.join("bin").join(&native);
    fs::write(&broken, []).unwrap();
    #[cfg(windows)]
    let fallback = fleet.root.join("agy/bin").join(&native);
    #[cfg(unix)]
    let fallback = fleet.root.join(".local/bin").join(&native);
    install(&fallback);
    let mut server = fleet.server("claude");
    let answer = call(&mut server, "antigravity", json!({"prompt":"path order"}));
    assert_observed_failure(&answer, "launch", "Version check");
    assert!(fleet.records().is_empty());
    fs::remove_file(broken).unwrap();
    fleet.script("agy", json!([turn("fallback")]));
    let mut fresh = fleet.server("claude");
    assert_eq!(listed(&mut fresh), ["antigravity", "antigravity-reply"]);
    assert!(fleet.records().is_empty(), "listing the fallback probed it");
    let answer = call(&mut fresh, "antigravity", json!({"prompt": "fallback"}));
    assert_eq!(answer["observed"]["state"], "finished", "{answer}");
    assert_eq!(answer["reported"]["content"], "fallback");
    assert_eq!(version_probes(&fleet), 1, "{:?}", fleet.records());
}

#[test]
fn empty_and_relative_path_entries_are_skipped() {
    let fleet = Fleet::new(&[]);
    let codex = format!("codex{}", std::env::consts::EXE_SUFFIX);
    let agy = format!("agy{}", std::env::consts::EXE_SUFFIX);
    install(&fleet.root.join(&codex));
    install(&fleet.root.join("relative").join(&codex));
    install(&fleet.root.join("bin").join(&agy));
    let mut command = fleet.command("claude");
    let path = std::env::join_paths([
        Path::new(""),
        Path::new("."),
        Path::new("relative"),
        &fleet.root.join("bin"),
    ])
    .unwrap();
    command.env("PATH", path);
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");
    assert_eq!(listed(&mut server), ["antigravity", "antigravity-reply"]);
    assert!(
        fleet.records().is_empty(),
        "tools/list started a version probe"
    );
    fleet.script("agy", json!([turn("from bin")]));
    let answer = call(&mut server, "antigravity", json!({"prompt": "located"}));
    assert_eq!(answer["observed"]["state"], "finished", "{answer}");
    assert_eq!(answer["reported"]["content"], "from bin");
    let records = fleet.records();
    assert!(
        records
            .iter()
            .any(|record| record["cli"] == "agy" && record["args"] == json!(["--version"])),
        "{records:?}"
    );
    assert!(
        records.iter().all(|record| record["cli"] == "agy"),
        "{records:?}"
    );
    let missing = call(&mut server, "codex", json!({"prompt": "should not run"}));
    assert_observed_failure(&missing, "not_found", "Could not find codex");
    assert!(
        fleet.records().iter().all(|record| record["cli"] == "agy"),
        "{:?}",
        fleet.records()
    );
}

#[test]
fn discovery_waits_are_bounded_by_each_callers_deadline_and_cancellation() {
    let fleet = Fleet::new(&["agy"]);
    let ready = fleet.root.join("scan.ready");
    let release = fleet.root.join("scan.release");
    // The grandchild ignores SIGTERM and holds the pipes, so D6 pays its full grace after the
    // deadline. The stop marker is the deadline; the response has its own cleanup watchdog.
    let descendant = fleet.root.join("held-descendant");
    version(
        &fleet,
        "agy",
        json!({
            "stdout": "1.2.3",
            "pipe_holding_descendant": &descendant,
            "ready": &ready,
            "wait_for": &release
        }),
    );
    fleet.script("agy", json!([turn("recovered")]));
    let mut server = fleet.server("claude");
    assert_eq!(listed(&mut server), ["antigravity", "antigravity-reply"]);
    assert!(!ready.exists(), "tools/list started a version probe");
    assert!(fleet.records().is_empty());

    // The probe stays held. Stopping starts at the call deadline. The response waits for D6
    // cleanup, whose SIGTERM grace is 3 s, so that wait has its own watchdog.
    let started = Instant::now();
    server.start_call(
        2,
        "antigravity",
        json!({"prompt": "short", "timeout_ms": 3_000}),
    );
    let until = Instant::now() + WAIT;
    while !ready.exists() {
        assert!(Instant::now() < until, "the short call did not probe");
        std::thread::sleep(Duration::from_millis(10));
    }
    server.wait_for_stderr("proxenos: supervisor stopping child");
    let until_stop = started.elapsed();
    assert!(
        (Duration::from_millis(2_500)..Duration::from_millis(5_000)).contains(&until_stop),
        "stop started at {until_stop:?}; expected the 3 s deadline, before D6's grace"
    );
    let frame = server
        .next_frame(Instant::now() + Duration::from_secs(15))
        .expect("probe cleanup finished");
    assert_eq!(frame["id"], 2);
    let short: Value = serde_json::from_str(text(&frame)).unwrap();
    assert_observed_failure(&short, "timeout", "Version check exceeded its deadline");
    assert!(
        !release.exists(),
        "the held probe finished before the short deadline"
    );
    assert_eq!(version_probes(&fleet), 1);

    server.start_call(3, "antigravity", json!({"prompt": "later"}));
    let until = Instant::now() + WAIT;
    while version_probes(&fleet) < 2 {
        assert!(
            Instant::now() < until,
            "the later call reused the timed-out probe; probes {}",
            version_probes(&fleet)
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    fs::write(&release, []).unwrap();
    let answer: Value = serde_json::from_str(text(&server.response(3))).unwrap();
    assert_eq!(answer["observed"]["state"], "finished", "{answer}");
    assert_eq!(answer["reported"]["content"], "recovered");
    assert_eq!(version_probes(&fleet), 2, "{:?}", fleet.records());
    fleet.assert_steps_remaining("agy", 0);

    let fleet2 = Fleet::new(&["agy"]);
    let fail_ready = fleet2.root.join("fail.ready");
    let fail_release = fleet2.root.join("fail.release");
    version(
        &fleet2,
        "agy",
        json!({
            "code": 1,
            "stderr": "broken",
            "ready": &fail_ready,
            "wait_for": &fail_release
        }),
    );
    let mut server2 = fleet2.server("claude");
    server2.start_call(4, "antigravity", json!({"prompt": "cancel me"}));
    let until = Instant::now() + WAIT;
    while !fail_ready.exists() {
        assert!(Instant::now() < until, "the cancelled call did not probe");
        std::thread::sleep(Duration::from_millis(10));
    }
    server2.start_call(5, "antigravity", json!({"prompt": "keep going"}));
    let until = Instant::now() + WAIT;
    while version_probes(&fleet2) < 2 {
        assert!(
            Instant::now() < until,
            "the second call did not probe on its own"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    server2.send(
        &json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":4}}),
    );
    server2.wait_for_stderr("discovery version check cancelled");
    assert_eq!(version_probes(&fleet2), 2, "{:?}", fleet2.records());
    fs::write(&fail_release, []).unwrap();
    let kept: Value = serde_json::from_str(text(&server2.response(5))).unwrap();
    assert_observed_failure(&kept, "launch", "exit code 1");
    assert_eq!(version_probes(&fleet2), 2);
    let again = call(
        &mut server2,
        "antigravity",
        json!({"prompt": "after cancel"}),
    );
    assert_observed_failure(&again, "launch", "exit code 1");
    assert_eq!(version_probes(&fleet2), 3, "a cancelled probe was cached");
    assert!(server2.finish().0.success());
    assert_eq!(
        server2
            .stderr()
            .matches("discovery version check cancelled")
            .count(),
        1
    );
}

#[test]
fn resolve_waits_only_for_its_own_provider_probe() {
    let fleet = Fleet::new(&["codex", "agy"]);
    let ready = fleet.root.join("codex.ready");
    let release = fleet.root.join("codex.release");
    version(
        &fleet,
        "codex",
        json!({"ready": ready, "wait_for": release, "stdout": "codex-cli 1.2.3"}),
    );
    fleet.script("agy", json!([turn("fast path")]));
    let mut server = fleet.server("claude");
    let fast = call(
        &mut server,
        "antigravity",
        json!({"prompt": "run quickly", "timeout_ms": 5_000}),
    );
    assert_eq!(fast["observed"]["state"], "finished", "{fast}");
    assert_eq!(fast["reported"]["content"], "fast path");
    fleet.assert_steps_remaining("agy", 0);
    assert!(!ready.exists(), "the antigravity call probed codex");
    assert!(
        fleet.records().iter().all(|record| record["cli"] == "agy"),
        "{:?}",
        fleet.records()
    );
    assert_eq!(listed(&mut server).len(), 4);
}

#[cfg(unix)]
mod unix_signals {
    #![allow(unsafe_code)]

    use super::*;

    fn sigkill(pid: i32) {
        // SAFETY: pid belongs to the live stub child started by this test.
        let rc = unsafe { libc::kill(pid, libc::SIGKILL) };
        assert_eq!(rc, 0, "kill({pid}, SIGKILL) failed");
    }

    #[test]
    fn signaled_version_probe_and_turn_report_the_signal_number() {
        let fleet = Fleet::new(&["agy"]);
        let ready1 = fleet.root.join("probe.ready");
        version(&fleet, "agy", json!({"ready": ready1, "sleep_ms": 60000}));
        let mut server = fleet.server("claude");
        server.start_call(1, "antigravity", json!({"prompt": "probe killed"}));
        let until = Instant::now() + WAIT;
        while !ready1.exists() {
            assert!(Instant::now() < until, "probe did not start");
            std::thread::sleep(Duration::from_millis(10));
        }
        let pid = fleet.records()[0]["pid"].as_i64().unwrap() as i32;
        sigkill(pid);
        let probe_failed: Value = serde_json::from_str(text(&server.response(1))).unwrap();
        assert_observed_failure(
            &probe_failed,
            "launch",
            &format!("signal {}", libc::SIGKILL),
        );

        fs::remove_file(fleet.root.join("agy.version")).unwrap();
        let ready2 = fleet.root.join("turn.ready");
        fleet.script("agy", json!([{"ready": ready2, "sleep_ms": 60000}]));
        server.start_call(2, "antigravity", json!({"prompt": "turn killed"}));
        let until = Instant::now() + WAIT;
        while !ready2.exists() {
            assert!(Instant::now() < until, "turn did not start");
            std::thread::sleep(Duration::from_millis(10));
        }
        let pid = fleet.records().last().unwrap()["pid"].as_i64().unwrap() as i32;
        sigkill(pid);
        let turn_failed: Value = serde_json::from_str(text(&server.response(2))).unwrap();
        assert_observed_failure(
            &turn_failed,
            "abnormal_exit",
            &format!("signal {}", libc::SIGKILL),
        );
        assert_eq!(
            turn_failed["observed"]["attempts"][0]["signal"],
            libc::SIGKILL
        );
        fleet.assert_steps_remaining("agy", 0);
    }
}

#[cfg(windows)]
mod windows {
    use super::*;

    #[test]
    fn a_recognized_shim_in_the_first_directory_precedes_a_native_exe_in_the_second() {
        let fleet = Fleet::new(&[]);
        let bin = fleet.root.join("bin");
        let second = fleet.root.join("second");
        install(&second.join("codex.exe"));
        install(&bin.join("other/runner.exe"));
        version(&fleet, "runner", json!({"stdout": "codex-cli 1.2.3"}));
        fs::write(
            bin.join("codex.bat"),
            "@echo off\r\n@setlocal\r\n@set \"loader=%~dp0\"\r\n@\"%loader%other\\runner.exe\" %*\r\n",
        )
        .unwrap();
        let mut command = fleet.command("claude");
        command.env("PATH", std::env::join_paths([&bin, &second]).unwrap());
        let mut server = Server::start_command(command);
        server.initialize("2025-11-25");
        assert_eq!(listed(&mut server), ["codex", "codex-reply"]);
        assert!(
            fleet.records().is_empty(),
            "tools/list started a version probe"
        );
        let record = super::probe_record(&mut server, &fleet, "codex");
        assert_eq!(record["cli"], "runner");
    }

    #[test]
    fn relative_appdata_does_not_select_a_program_from_the_working_directory() {
        let fleet = Fleet::new(&[]);
        install(&fleet.root.join("relative/agy/bin/agy.exe"));
        let mut command = fleet.command("claude");
        command.env("LOCALAPPDATA", "relative");
        let mut server = Server::start_command(command);
        server.initialize("2025-11-25");
        assert!(listed(&mut server).is_empty());
        assert!(fleet.records().is_empty());
    }

    #[test]
    fn opaque_and_ambiguous_launchers_are_listed_but_never_started() {
        let fleet = Fleet::new(&[]);
        let bin = fleet.root.join("bin");
        install(&bin.join("target.exe"));
        fs::write(bin.join("target.cmd"), "@echo wrong").unwrap();
        fs::write(bin.join("target.js"), []).unwrap();
        let sources: &[&[u8]] = &[
            b"\xff\x80",
            b"rem nothing to execute",
            b"relative.exe %*",
            b"echo \"%~dp0target.exe\" %*",
            b"echo \"%~dp0target.js\" %*",
            b"set _prog=other.exe\r\n\"%_prog%\" \"%dp0%target.js\" %*",
            b"echo>%dp0%\\node.exe \"%dp0%target.js\" %*",
            b"other.exe --required-policy \"%~dp0target.js\" %*",
            b"\"%~dp0target.exe\"extra %*",
            b"'missing quote %*",
            b"target.exe %*\r\ntarget.exe %*",
            b"\"%missing%target.exe\" %*",
            b"\"%~dp0target.cmd\" %*",
            b"if \"%1\"==\"--version\" exit /b 0\r\n\"%~dp0target.exe\" %*",
            b"goto skip\r\n\"%~dp0target.exe\" %*\r\n:skip\r\n\"%~dp0target.exe\" %*",
            b"set EXTRA=1\r\n\"%~dp0target.exe\" %*",
            b"cd /d \"%~dp0\"\r\n\"%~dp0target.exe\" %*",
            b"\"%~dp0target.exe\" %*\r\necho trailing",
        ];
        for source in sources {
            fs::write(bin.join("agy.cmd"), source).unwrap();
            let mut server = fleet.server("claude");
            assert_eq!(listed(&mut server), ["antigravity", "antigravity-reply"]);
            let failed = call(&mut server, "antigravity", json!({"prompt":"unsupported"}));
            assert_observed_failure(
                &failed,
                "unsupported_launcher",
                "Cannot follow batch launcher",
            );
            assert!(fleet.records().is_empty());
        }
    }

    #[test]
    fn javascript_shims_resolve_only_native_node_in_precedence_order() {
        let fleet = Fleet::new(&[]);
        let shim_dir = fleet.root.join("shim");
        let other_dir = fleet.root.join("other");
        let shim = shim_dir.join("codex.cmd");
        fs::create_dir_all(&shim_dir).unwrap();
        fs::create_dir_all(&other_dir).unwrap();
        let script = shim_dir.join("loader.cjs");
        fs::write(&script, []).unwrap();
        fs::write(shim, "set \"_prog=node\"\r\nendLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\" \"%dp0%loader.cjs\" %*").unwrap();
        let stable_node = fleet.root.join("Programs/nodejs/node.exe");
        let path_node = other_dir.join("node.exe");
        let sibling = shim_dir.join("node.exe");
        let custom = fleet.root.join("preferred.exe");
        for runtime in ["node", "preferred"] {
            version(&fleet, runtime, json!({"stdout": "codex-cli 1.2.3"}));
        }
        for choice in [
            None,
            Some(&stable_node),
            Some(&path_node),
            Some(&sibling),
            Some(&custom),
        ] {
            if let Some(file) = choice {
                install(file);
            }
            if choice == Some(&path_node) {
                fs::write(shim_dir.join("codex.cmd"), "node \"%dp0%loader.cjs\" %*").unwrap();
            }
            let mut command = fleet.command("claude");
            command.env_remove("PROXENOS_NODE_BIN").env(
                "PATH",
                std::env::join_paths([&other_dir, &shim_dir]).unwrap(),
            );
            // Windows supplies its own ProgramFiles to child processes. An invalid explicit
            // override exercises the missing-runtime diagnostic on hosts with Node installed.
            if choice.is_none() {
                command.env("PROXENOS_NODE_BIN", fleet.root.join("missing.exe"));
            }
            if choice == Some(&custom) {
                command.env("PROXENOS_NODE_BIN", &custom);
            }
            let mut server = Server::start_command(command);
            server.initialize("2025-11-25");
            let before = fleet.records().len();
            assert_eq!(listed(&mut server), ["codex", "codex-reply"]);
            assert_eq!(
                fleet.records().len(),
                before,
                "tools/list started a version probe"
            );
            if let Some(expected) = choice {
                let record = super::probe_record(&mut server, &fleet, "codex");
                assert_eq!(record["args"], json!([script, "--version"]));
                assert_eq!(
                    record["cli"],
                    expected.file_stem().unwrap().to_str().unwrap()
                );
                // Replace each lower-priority binary with an invalid image. A higher rung must
                // reach the stub even while the lower rungs still look like installed runtimes.
                fs::remove_file(expected).unwrap();
                fs::write(expected, []).unwrap();
            } else {
                let err = call(&mut server, "codex", json!({"prompt":"missing node"}));
                assert_observed_failure(&err, "unsupported_launcher", "PROXENOS_NODE_BIN");
                assert!(fleet.records().is_empty());
            }
        }
    }

    #[test]
    fn a_powershell_shim_passes_a_file_argument_to_an_absolute_runtime() {
        let fleet = Fleet::new(&[]);
        let bin = fleet.root.join("bin");
        let script = bin.join("agy.ps1");
        fs::write(&script, []).unwrap();
        fs::write(
            bin.join("agy.cmd"),
            format!(
                "powershell -NoProfile -ExecutionPolicy Bypass -File \"{}\" %*",
                script.display()
            ),
        )
        .unwrap();
        install(
            &fleet
                .root
                .join("System32/WindowsPowerShell/v1.0/powershell.exe"),
        );
        let mut command = fleet.command("claude");
        command.env("SystemRoot", &fleet.root);
        let mut server = Server::start_command(command);
        server.initialize("2025-11-25");
        assert_eq!(listed(&mut server), ["antigravity", "antigravity-reply"]);
        assert!(
            fleet.records().is_empty(),
            "tools/list started a version probe"
        );
        let record = super::probe_record(&mut server, &fleet, "antigravity");
        assert_eq!(record["cli"], "powershell");
        assert_eq!(
            record["args"],
            json!([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                script,
                "--version"
            ])
        );
    }

    #[test]
    fn a_standard_npm_cmd_shim_with_preamble_is_followed() {
        let fleet = Fleet::new(&[]);
        let bin = fleet.root.join("bin");
        let script = bin
            .join("node_modules")
            .join("@openai")
            .join("codex")
            .join("bin")
            .join("codex.js");
        fs::create_dir_all(script.parent().unwrap()).unwrap();
        fs::write(&script, []).unwrap();
        install(&bin.join("node.exe"));
        version(&fleet, "node", json!({"stdout": "codex-cli 1.2.3"}));
        fs::write(
            bin.join("codex.cmd"),
            concat!(
                "@ECHO off\r\n",
                "GOTO start\r\n",
                ":find_dp0\r\n",
                "SET dp0=%~dp0\r\n",
                "EXIT /b\r\n",
                ":start\r\n",
                "SETLOCAL\r\n",
                "CALL :find_dp0\r\n",
                "\r\n",
                "IF EXIST \"%dp0%\\node.exe\" (\r\n",
                "  SET \"_prog=%dp0%\\node.exe\"\r\n",
                ") ELSE (\r\n",
                "  SET \"_prog=node\"\r\n",
                "  SET PATHEXT=%PATHEXT:;.JS;=;%\r\n",
                ")\r\n",
                "\r\n",
                "endLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\"  \"%dp0%\\node_modules\\@openai\\codex\\bin\\codex.js\" %*\r\n"
            ),
        )
        .unwrap();
        let mut command = fleet.command("claude");
        command.env_remove("PROXENOS_NODE_BIN");
        let mut server = Server::start_command(command);
        server.initialize("2025-11-25");
        assert_eq!(listed(&mut server), ["codex", "codex-reply"]);
        assert!(
            fleet.records().is_empty(),
            "tools/list started a version probe"
        );
        let record = super::probe_record(&mut server, &fleet, "codex");
        assert_eq!(record["cli"], "node");
        assert_eq!(record["args"], json!([script, "--version"]));
    }
}
