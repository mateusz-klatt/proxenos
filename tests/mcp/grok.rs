use std::time::{Duration, Instant};

use serde_json::{Value, json};
use uuid::Uuid;

use crate::common::{Server, WAIT, text};
use crate::provider_support::{
    AUTHENTICATION_DIAGNOSTIC, AUTHENTICATION_FAILURE_MESSAGE, Fleet, assert_observed_failure,
    assert_reported_failure, call,
};

const START: &str = include_str!("../fixtures/grok/captured-start.stdout.json");
const REPLY: &str = include_str!("../fixtures/grok/captured-reply.stdout.json");
const LOGIN: &str = include_str!("../fixtures/grok/captured-missing-login.stdout.json");
const LOGIN_ERR: &str = include_str!("../fixtures/grok/captured-missing-login.stderr.txt");
const MISSING: &str = include_str!("../fixtures/grok/captured-unknown-session.stdout.json");
const MISSING_ERR: &str = include_str!("../fixtures/grok/captured-unknown-session.stderr.txt");
const ID_IN_USE: &str = include_str!("../fixtures/grok/captured-session-id-in-use.stdout.json");
const ID_IN_USE_ERR: &str = include_str!("../fixtures/grok/captured-session-id-in-use.stderr.txt");
pub(super) const UNIFIED_VERSION: &str =
    include_str!("../fixtures/grok/captured-unified-2.0.7-version.stdout.txt");
pub(super) const UNIFIED_209_VERSION: &str =
    include_str!("../fixtures/grok/captured-unified-2.0.9-version.stdout.txt");
pub(super) const UNIFIED_2013_VERSION: &str =
    include_str!("../fixtures/grok/captured-unified-2.0.13-version.stdout.txt");
const SESSION: &str = "01a21907-cf8c-7550-ad5c-dadebae7ae4b";
const ABSENT: &str = "00000000-0000-4000-8000-000000000001";
const INTERRUPTED_TURN_HISTORY: &str = "Grok keeps the interrupted turn in the session history.";
const TIMEOUT_MESSAGE: &str = "exceeded the call's deadline. Edits on disk are not rolled back.";

fn echo_session(mut result: Value, flag: &str) -> Value {
    result["sessionId"] = json!("{{arg}}");
    json!({"stdout": result.to_string(), "stdout_arg": flag})
}

#[test]
fn measured_unified_grok_reports_captured_turns_and_session_errors() {
    assert_unified_capture(&UnifiedCapture {
        version: UNIFIED_VERSION,
        session: "fd383d57-168b-4890-a157-90c8540ab944",
        absent: ABSENT,
        start: include_str!("../fixtures/grok/captured-unified-2.0.7-start.stdout.json"),
        reply: include_str!("../fixtures/grok/captured-unified-2.0.7-reply.stdout.json"),
        existing: (
            include_str!("../fixtures/grok/captured-unified-2.0.7-existing-id.stdout.json"),
            include_str!("../fixtures/grok/captured-unified-2.0.7-existing-id.stderr.txt"),
        ),
        unknown: (
            include_str!("../fixtures/grok/captured-unified-2.0.7-unknown-session.stdout.json"),
            include_str!("../fixtures/grok/captured-unified-2.0.7-unknown-session.stderr.txt"),
        ),
    });
}

#[test]
fn measured_unified_grok_209_reports_captured_turns_and_session_errors() {
    assert_unified_capture(&UnifiedCapture {
        version: UNIFIED_209_VERSION,
        session: "a3f00600-6275-4ef0-921f-9080e8486412",
        absent: "9264264f-5132-47b1-899c-784a56f927c2",
        start: include_str!("../fixtures/grok/captured-unified-2.0.9-start.stdout.json"),
        reply: include_str!("../fixtures/grok/captured-unified-2.0.9-reply.stdout.json"),
        existing: (
            include_str!("../fixtures/grok/captured-unified-2.0.9-existing-id.stdout.json"),
            include_str!("../fixtures/grok/captured-unified-2.0.9-existing-id.stderr.txt"),
        ),
        unknown: (
            include_str!("../fixtures/grok/captured-unified-2.0.9-unknown-session.stdout.json"),
            include_str!("../fixtures/grok/captured-unified-2.0.9-unknown-session.stderr.txt"),
        ),
    });
}

#[test]
fn measured_unified_grok_2013_reports_captured_turns_and_session_errors() {
    assert_unified_capture(&UnifiedCapture {
        version: UNIFIED_2013_VERSION,
        session: "3a0ca427-c7bf-4a34-83e9-76c7953764fa",
        absent: "6f767675-579c-4522-bede-e9c03fb42335",
        start: include_str!("../fixtures/grok/captured-unified-2.0.13-start.stdout.json"),
        reply: include_str!("../fixtures/grok/captured-unified-2.0.13-reply.stdout.json"),
        existing: (
            include_str!("../fixtures/grok/captured-unified-2.0.13-existing-id.stdout.json"),
            include_str!("../fixtures/grok/captured-unified-2.0.13-existing-id.stderr.txt"),
        ),
        unknown: (
            include_str!("../fixtures/grok/captured-unified-2.0.13-unknown-session.stdout.json"),
            include_str!("../fixtures/grok/captured-unified-2.0.13-unknown-session.stderr.txt"),
        ),
    });
}

/// A synthetic version line for a Unified release after the last measured one (ADR 010).
pub(super) const LATER_UNIFIED_VERSION: &str =
    "grok 2.0.14 (0123456789ab, public 1.0.105) [unified]\n";

#[test]
fn a_later_unified_grok_release_runs_like_the_last_measured_one() {
    // No capture of this release exists. It is accepted because it is not older than 2.0.13,
    // and the 2.0.13 parsers still decide what its output means.
    assert_unified_capture(&UnifiedCapture {
        version: LATER_UNIFIED_VERSION,
        session: "3a0ca427-c7bf-4a34-83e9-76c7953764fa",
        absent: "6f767675-579c-4522-bede-e9c03fb42335",
        start: include_str!("../fixtures/grok/captured-unified-2.0.13-start.stdout.json"),
        reply: include_str!("../fixtures/grok/captured-unified-2.0.13-reply.stdout.json"),
        existing: (
            include_str!("../fixtures/grok/captured-unified-2.0.13-existing-id.stdout.json"),
            include_str!("../fixtures/grok/captured-unified-2.0.13-existing-id.stderr.txt"),
        ),
        unknown: (
            include_str!("../fixtures/grok/captured-unified-2.0.13-unknown-session.stdout.json"),
            include_str!("../fixtures/grok/captured-unified-2.0.13-unknown-session.stderr.txt"),
        ),
    });
}

#[test]
fn measured_unified_grok_2013_replays_hosted_turns() {
    // A signed-in WSL profile ran these turns on a hosted model. Only the working directory was
    // replaced in the captures.
    let start = include_str!("../fixtures/grok/captured-unified-2.0.13-hosted-start.stdout.json");
    let reply = include_str!("../fixtures/grok/captured-unified-2.0.13-hosted-reply.stdout.json");
    let native: Vec<Value> = [start, reply]
        .iter()
        .map(|text| serde_json::from_str(text).unwrap())
        .collect();
    let session = native[0]["sessionId"].as_str().unwrap().to_owned();
    let fleet = Fleet::new(&["grok"]);
    super::usage::stub_version(&fleet, "grok", UNIFIED_2013_VERSION);
    fleet.script(
        "grok",
        json!([
            {"stdout": start.replace(&session, "{{arg}}"), "stdout_arg": "--session-id"},
            // The reply capture names the session it resumed; here, the one the stub was given.
            {"stdout": reply.replace(&session, "{{arg}}"), "stdout_arg": "--resume"}
        ]),
    );
    let mut server = fleet.server("codex");
    let first = call(
        &mut server,
        "grok",
        json!({"prompt":"Reply with exactly OK","model":"grok-4.7-low-fast"}),
    );
    let chosen = recorded_session_arg(&fleet, "--session-id");
    // The reply continues the thread that the start returned, with the settings this server
    // remembered for it.
    let thread = first["reported"]["thread_id"].as_str().unwrap().to_owned();
    assert_eq!(thread, chosen);
    assert_ne!(thread, session, "the reply must not reuse the captured id");
    let second = call(
        &mut server,
        "grok-reply",
        json!({"prompt":"Reply with exactly OK again","thread_id":thread}),
    );
    assert_eq!(recorded_session_arg(&fleet, "--resume"), thread);
    for (result, native) in [(&first, &native[0]), (&second, &native[1])] {
        assert_eq!(result["observed"]["state"], "finished", "{result}");
        assert!(result["failure"].is_null(), "{result}");
        assert_eq!(result["reported"]["thread_id"], thread.as_str());
        assert_eq!(result["reported"]["content"], "OK");
        assert_eq!(result["reported"]["model"], "grok-4.7");
        let usage = &native["usage"];
        assert_eq!(
            result["reported"]["usage"],
            json!({
                "input_tokens":usage["input_tokens"],
                "output_tokens":usage["output_tokens"],
                "total_tokens":usage["total_tokens"],
                "cache_read_input_tokens":usage["cache_read_input_tokens"],
                "cache_creation_input_tokens":usage["cache_creation_input_tokens"],
                "reasoning_tokens":usage["reasoning_tokens"],
            })
        );
    }
    fleet.assert_steps_remaining("grok", 0);
}

struct UnifiedCapture {
    version: &'static str,
    session: &'static str,
    absent: &'static str,
    start: &'static str,
    reply: &'static str,
    existing: (&'static str, &'static str),
    unknown: (&'static str, &'static str),
}

fn assert_unified_capture(capture: &UnifiedCapture) {
    let fleet = Fleet::new(&["grok"]);
    super::usage::stub_version(&fleet, "grok", capture.version);
    fleet.script(
        "grok",
        json!([
            {"stdout": capture.start.replace(capture.session, "{{arg}}"), "stdout_arg": "--session-id"},
            {"stdout": capture.reply},
            {"code": 1, "stdout": capture.existing.0, "stderr": capture.existing.1},
            {"code": 1, "stdout": capture.unknown.0, "stderr": capture.unknown.1}
        ]),
    );
    let mut server = fleet.server("codex");
    let start = call(
        &mut server,
        "grok",
        json!({"prompt":"Start.","model":"proxenos-local"}),
    );
    let chosen = recorded_session_arg(&fleet, "--session-id");
    assert_eq!(Uuid::parse_str(&chosen).unwrap().get_version_num(), 4);
    let reply = call(
        &mut server,
        "grok-reply",
        json!({"prompt":"Reply.","thread_id":capture.session,"cwd":fleet.root,"mode":"advisory","access":"full","model":"proxenos-local"}),
    );
    assert_eq!(recorded_session_arg(&fleet, "--resume"), capture.session);

    for (result, expected_id, native_output) in [
        (&start, chosen.as_str(), capture.start),
        (&reply, capture.session, capture.reply),
    ] {
        let native_output: Value = serde_json::from_str(native_output).unwrap();
        assert_eq!(result["observed"]["state"], "finished", "{result}");
        assert!(result["failure"].is_null(), "{result}");
        assert_eq!(result["reported"]["thread_id"], expected_id);
        assert_eq!(result["reported"]["content"], native_output["result"]);
        assert_eq!(result["reported"]["model"], "proxenos-local");
        assert_eq!(
            result["reported"]["usage"],
            json!({"input_tokens":10,"output_tokens":2,"total_tokens":12,"cache_read_input_tokens":0,"cache_creation_input_tokens":0,"reasoning_tokens":0})
        );
    }
    assert_eq!(
        reply["observed"]["attempts"][0]["stdout_bytes"],
        capture.reply.len()
    );

    let existing = call(&mut server, "grok", json!({"prompt":"Duplicate."}));
    let unknown = call(
        &mut server,
        "grok-reply",
        json!({"prompt":"Missing.","thread_id":capture.absent,"cwd":fleet.root,"mode":"advisory","access":"full"}),
    );
    for (result, diagnostic, detail) in [
        (&existing, capture.existing.1, "is already in use"),
        (&unknown, capture.unknown.1, "No session found"),
    ] {
        assert_reported_failure(
            result,
            Some(("abnormal_exit", "exit code 1")),
            "unknown",
            detail,
        );
        assert_eq!(result["reported"]["diagnostic"], diagnostic);
        assert!(result["reported"]["thread_id"].is_null(), "{result}");
        assert!(result["reported"]["content"].is_null(), "{result}");
    }
    fleet.assert_steps_remaining("grok", 0);
}

#[test]
fn only_grok_turns_get_the_iris_no_wake_override() {
    const NO_WAKE: &str = "IRIS_GROK_NO_WAKE";
    let fleet = Fleet::new(&["grok", "codex"]);
    fleet.script(
        "grok",
        json!([
            echo_session(serde_json::from_str(START).unwrap(), "--session-id"),
            echo_session(serde_json::from_str(REPLY).unwrap(), "--resume")
        ]),
    );
    fleet.script(
        "codex",
        json!([{"stdout": include_str!("../fixtures/codex/finished.jsonl")}]),
    );
    let mut command = fleet.command("claude");
    command.env_remove(NO_WAKE);
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");

    let start = call(&mut server, "grok", json!({"prompt": "Start."}));
    assert!(start["failure"].is_null(), "{start}");
    let reply = call(
        &mut server,
        "grok-reply",
        json!({"prompt": "Reply.", "thread_id": start["reported"]["thread_id"]}),
    );
    assert!(reply["failure"].is_null(), "{reply}");
    let codex = call(&mut server, "codex", json!({"prompt": "Check."}));
    assert!(codex["failure"].is_null(), "{codex}");

    let records = fleet.records();
    for (cli, arg, expected) in [
        ("grok", "--session-id", json!("1")),
        ("grok", "--resume", json!("1")),
        ("grok", "--version", Value::Null),
        ("codex", "exec", Value::Null),
    ] {
        let record = records
            .iter()
            .find(|r| r["cli"] == cli && r["args"].as_array().unwrap().contains(&json!(arg)))
            .unwrap_or_else(|| panic!("missing invocation for {cli} {arg}: {records:?}"));
        assert_eq!(record["env"][NO_WAKE], expected, "{record}");
    }
}

#[test]
fn start_and_reply_report_per_invocation_usage_and_confirm_the_session() {
    let fleet = Fleet::new(&["grok"]);
    fleet.script(
        "grok",
        json!([
            echo_session(serde_json::from_str(START).unwrap(), "--session-id"),
            echo_session(serde_json::from_str(REPLY).unwrap(), "--resume"),
            {"stdout": REPLY}
        ]),
    );
    let mut server = fleet.server("codex");
    let start = call(
        &mut server,
        "grok",
        json!({"prompt":"--detail","model":"proxenos-local","effort":"medium","cwd":fleet.root,"instructions":"Check the example."}),
    );
    let session = start["reported"]["thread_id"].as_str().unwrap();
    let parsed = Uuid::parse_str(session).unwrap();
    assert_eq!(parsed.get_version_num(), 4);
    assert_eq!(session, parsed.to_string());
    let reply = call(
        &mut server,
        "grok-reply",
        json!({"prompt":"Review it again.","thread_id":session}),
    );
    for (result, n) in [(&start, 1), (&reply, 2)] {
        assert_eq!(result["observed"]["state"], "finished", "{result}");
        assert_eq!(result["reported"]["thread_id"], session);
        assert_eq!(result["reported"]["model"], "proxenos-local");
        assert_eq!(
            result["reported"]["content"],
            format!("Proxenos fixture answer {n}.")
        );
        assert_eq!(
            result["reported"]["usage"],
            json!({"input_tokens":10*n,"output_tokens":2*n,"total_tokens":12*n,"cache_read_input_tokens":0,"cache_creation_input_tokens":0,"reasoning_tokens":0})
        );
        assert!(result["reported"].get("session_cost_usd").is_none());
        assert!(
            !result["not_claimed"]
                .as_array()
                .unwrap()
                .contains(&json!(INTERRUPTED_TURN_HISTORY)),
            "{result}"
        );
    }
    let turns: Vec<_> = fleet
        .records()
        .into_iter()
        .filter(|r| r["args"][0] == "--output-format")
        .collect();
    assert_eq!(turns.len(), 2);
    for (i, invocation) in turns.iter().enumerate() {
        let args: Vec<_> = invocation["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap())
            .collect();
        let mut expected = vec!["--output-format", "json", "--always-approve"];
        expected.extend([if i == 0 { "--session-id" } else { "--resume" }, session]);
        expected.extend([
            "--model",
            "proxenos-local",
            "--reasoning-effort",
            "medium",
            "-p",
        ]);
        let (prompt, flags) = args.split_last().unwrap();
        assert_eq!(flags, expected.as_slice());
        assert!(prompt.contains("Check the example."));
        assert!(prompt.ends_with(if i == 0 {
            "--detail"
        } else {
            "Review it again."
        }));
        assert_eq!(invocation["env"]["CLAUDE_DELEGATOR_GROK_DEPTH"], "1");
    }

    let captured = call(
        &mut server,
        "grok-reply",
        json!({"prompt":"check","thread_id":SESSION,"cwd":fleet.root,"mode":"advisory","access":"full"}),
    );
    assert!(captured["failure"].is_null(), "{captured}");
    assert_eq!(captured["reported"]["thread_id"], SESSION);
    assert_eq!(
        captured["reported"]["content"],
        reply["reported"]["content"]
    );
    assert_eq!(captured["reported"]["usage"], reply["reported"]["usage"]);
    assert_eq!(
        captured["observed"]["attempts"][0]["stdout_bytes"],
        REPLY.len()
    );
}

#[test]
fn silent_timeout_suggests_mcp_startup_and_returns_the_id_for_a_reply_attempt() {
    let fleet = Fleet::new(&["grok"]);
    fleet.script(
        "grok",
        json!([
            {"sleep_ms": 60_000},
            echo_session(serde_json::from_str(REPLY).unwrap(), "--resume")
        ]),
    );
    let mut server = fleet.server("codex");
    server.request(1, "tools/list", json!({}));
    let timed = call(
        &mut server,
        "grok",
        json!({"prompt": "check", "cwd": fleet.root, "timeout_ms": 4_000}),
    );
    assert_observed_failure(&timed, "timeout", TIMEOUT_MESSAGE);
    assert_interrupted_start(&fleet, &timed, 0);
    assert_mcp_startup_hint(&timed, true);

    let id = &timed["reported"]["thread_id"];
    let reply = call(
        &mut server,
        "grok-reply",
        json!({"prompt": "try to resume", "thread_id": id, "cwd": fleet.root, "mode": "advisory", "access": "full"}),
    );
    assert!(reply["failure"].is_null(), "{reply}");
    assert_eq!(reply["reported"]["thread_id"], *id);
    assert_eq!(reply["reported"]["content"], "Proxenos fixture answer 2.");
    fleet.assert_steps_remaining("grok", 0);
}

#[test]
fn timeout_with_one_stdout_byte_omits_the_mcp_startup_hint() {
    let fleet = Fleet::new(&["grok"]);
    fleet.script("grok", json!([{"stdout": " ", "sleep_ms": 60_000}]));
    let mut server = fleet.server("codex");
    server.request(1, "tools/list", json!({}));
    let timed = call(
        &mut server,
        "grok",
        json!({"prompt": "check", "timeout_ms": 4_000}),
    );
    assert_observed_failure(&timed, "timeout", TIMEOUT_MESSAGE);
    assert_interrupted_start(&fleet, &timed, 1);
    assert_mcp_startup_hint(&timed, false);
}

#[test]
fn timeout_reading_output_after_exit_keeps_the_grok_session() {
    let fleet = Fleet::new(&["grok"]);
    fleet.script(
        "grok",
        json!([
            echo_session(serde_json::from_str(START).unwrap(), "--session-id"),
            {"stdout": "exited"}
        ]),
    );
    let (command, failure_file) = fleet.supervision_test_command("codex");
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");
    let warm = call(&mut server, "grok", json!({"prompt": "warm the probe"}));
    assert!(warm["failure"].is_null(), "{warm}");
    std::fs::write(failure_file, "turn-exit").unwrap();

    let timed = call(
        &mut server,
        "grok",
        json!({"prompt": "exit before reading output"}),
    );
    assert_observed_failure(
        &timed,
        "timeout",
        "Reading the provider output file exceeded the call's deadline.",
    );
    assert_eq!(timed["observed"]["attempts"][0]["exit_code"], 0, "{timed}");
    assert!(
        timed["observed"]["attempts"][0]["signal"].is_null(),
        "{timed}"
    );
    assert_interrupted_start(&fleet, &timed, 6);
    assert_ne!(
        timed["reported"]["thread_id"],
        warm["reported"]["thread_id"]
    );
}

#[test]
fn silent_reply_timeout_returns_the_requested_id_and_the_mcp_startup_hint() {
    let fleet = Fleet::new(&["grok"]);
    fleet.script("grok", json!([{"sleep_ms": 60_000}]));
    let mut server = fleet.server("codex");
    server.request(1, "tools/list", json!({}));
    let timed = call(
        &mut server,
        "grok-reply",
        json!({"prompt": "check", "thread_id": SESSION, "cwd": fleet.root, "mode": "advisory", "access": "full", "timeout_ms": 4_000}),
    );
    assert_observed_failure(&timed, "timeout", TIMEOUT_MESSAGE);
    assert_interrupted_reply(&fleet, &timed);
    assert_mcp_startup_hint(&timed, true);
}

#[test]
fn cancelled_background_start_returns_its_chosen_id_without_a_timeout_hint() {
    let fleet = Fleet::new(&["grok"]);
    let result = cancel_background_grok(&fleet, "grok", json!({"prompt": "check"}));
    assert_interrupted_start(&fleet, &result, 0);
    assert_mcp_startup_hint(&result, false);
}

#[test]
fn cancelled_background_reply_returns_the_requested_id_without_a_timeout_hint() {
    let fleet = Fleet::new(&["grok"]);
    let result = cancel_background_grok(
        &fleet,
        "grok-reply",
        json!({"prompt": "check", "thread_id": SESSION, "cwd": fleet.root, "mode": "advisory", "access": "full"}),
    );
    assert_interrupted_reply(&fleet, &result);
    assert_mcp_startup_hint(&result, false);
}

fn cancel_background_grok(fleet: &Fleet, tool: &str, mut args: Value) -> Value {
    let ready = fleet.root.join("grok.ready");
    fleet.script(
        "grok",
        json!([{"ready": ready, "wait_for": fleet.root.join("never created")}]),
    );
    let mut server = fleet.server("codex");
    let mut control = |id, tool, args| {
        let response = server.call(id, tool, args);
        assert_ne!(response["result"]["isError"], true, "{response}");
        serde_json::from_str::<Value>(text(&response)).unwrap()
    };
    args["wait"] = json!(false);
    let started = control(1, tool, args);
    let handle = started["handle"].as_str().unwrap();
    let until = Instant::now() + WAIT;
    while !ready.exists() {
        assert!(Instant::now() < until, "Grok stub did not start: {started}");
        std::thread::sleep(Duration::from_millis(10));
    }
    let cancelled = control(2, "cancel", json!({"handle": handle}));
    assert_eq!(cancelled["cancel_requested"], true, "{cancelled}");
    let mut done = control(3, "await", json!({"handles": [handle]}));
    let result = done["results"][0]["result"].take();
    assert_observed_failure(&result, "cancellation", "was cancelled");
    result
}

fn assert_mcp_startup_hint(result: &Value, present: bool) {
    let message = result["failure"]["message"].as_str().unwrap();
    for detail in [
        "Grok may be waiting on user MCP servers that are still starting.",
        "grok mcp list",
        "disabled_mcp_servers",
        "~/.grok/config.toml",
    ] {
        assert_eq!(message.contains(detail), present, "{detail:?}: {result}");
    }
}

fn assert_interrupted_start(fleet: &Fleet, result: &Value, stdout_bytes: u64) {
    assert_interrupted_turn(result, "start", stdout_bytes);
    let message = result["failure"]["message"].as_str().unwrap();
    for detail in [
        "Proxenos chose the session UUID.",
        "In a WSL run killed after three seconds, Grok reopened the session without the interrupted turn in its history.",
        "Treat any saved history as completed turns only.",
        "Proxenos cannot verify that this session can be reopened.",
        "Session persistence after a later interruption is unmeasured.",
    ] {
        assert!(message.contains(detail), "missing {detail:?}: {result}");
    }
    let id = recorded_session_arg(fleet, "--session-id");
    let parsed = Uuid::parse_str(&id).unwrap();
    assert_eq!(parsed.get_version_num(), 4);
    assert_eq!(result["reported"]["thread_id"], id, "{result}");
}

fn assert_interrupted_reply(fleet: &Fleet, result: &Value) {
    assert_interrupted_turn(result, "reply", 0);
    let message = result["failure"]["message"].as_str().unwrap();
    for detail in [
        "The session UUID came from the reply request.",
        "Proxenos cannot verify that the session can be reopened.",
        "The interrupted turn may be missing from its history.",
    ] {
        assert!(message.contains(detail), "missing {detail:?}: {result}");
    }
    assert!(
        !message.contains("Proxenos chose the session UUID."),
        "{result}"
    );
    assert_eq!(recorded_session_arg(fleet, "--resume"), SESSION);
    assert_eq!(result["reported"]["thread_id"], SESSION, "{result}");
}

fn assert_interrupted_turn(result: &Value, operation: &str, stdout_bytes: u64) {
    let attempt = &result["observed"]["attempts"][0];
    assert_eq!(attempt["operation"], operation, "{result}");
    assert_eq!(attempt["stdout_bytes"], stdout_bytes, "{result}");
    let message = result["failure"]["message"].as_str().unwrap();
    assert_eq!(
        result["observed"]["failure"]["message"], message,
        "{result}"
    );
    assert!(
        message.contains("Send the task again with grok-reply using the original settings."),
        "{result}"
    );
    assert!(result["reported"]["content"].is_null(), "{result}");
    assert!(
        result["not_claimed"]
            .as_array()
            .unwrap()
            .contains(&json!(INTERRUPTED_TURN_HISTORY)),
        "{result}"
    );
}

fn recorded_session_arg(fleet: &Fleet, flag: &str) -> String {
    let records = fleet.records();
    let turn = records
        .iter()
        .rev()
        .find(|record| record["args"][0] == "--output-format")
        .expect("Grok stub was not invoked for the turn");
    turn["args"]
        .as_array()
        .unwrap()
        .windows(2)
        .find(|pair| pair[0] == flag)
        .and_then(|pair| pair[1].as_str())
        .unwrap_or_else(|| panic!("Grok stub received no session ID for {flag}: {turn}"))
        .to_owned()
}

#[test]
fn grok_is_hidden_from_itself_and_validates_access_and_session_before_dispatch() {
    let fleet = Fleet::new(&["grok"]);
    let mut own = fleet.server("grok");
    let tools = own.request(12, "tools/list", json!({}));
    assert!(
        !tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"].as_str().unwrap().starts_with("grok"))
    );
    let mut server = fleet.server("codex");
    let tools = server.request(14, "tools/list", json!({}));
    for name in ["grok", "grok-reply"] {
        let tool = tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap();
        let props = &tool["inputSchema"]["properties"];
        assert_eq!(props["access"]["enum"], json!(["full"]));
        assert_eq!(
            props["model"]["examples"],
            json!(["grok-4.7", "grok-4.7-build-fast"])
        );
        assert_eq!(
            props["model"]["description"],
            "Example model IDs include grok-4.7, grok-4.7-build-fast. The CLI may accept other IDs."
        );
        assert!(props["effort"].get("description").is_none());
    }
    let denied = call(
        &mut server,
        "grok",
        json!({"prompt":"inspect","access":"read-only"}),
    );
    assert_observed_failure(&denied, "invalid_request", "read-only");
    for id in ["previous title", "01a21907", "--continue"] {
        let denied = call(
            &mut server,
            "grok-reply",
            json!({"prompt":"inspect","thread_id":id,"cwd":fleet.root,"access":"full","mode":"advisory"}),
        );
        assert_observed_failure(
            &denied,
            "invalid_request",
            "Grok thread_id must be a canonical session UUID.",
        );
    }
    assert!(
        fleet
            .records()
            .iter()
            .all(|r| r["args"] == json!(["--version"]))
    );
}

#[test]
fn native_failure_json_preserves_the_difference_between_login_and_unsearched_remote_sessions() {
    let fleet = Fleet::new(&["grok"]);
    fleet.script("grok",json!([{"code":1,"stdout":LOGIN,"stderr":LOGIN_ERR},{"code":1,"stdout":MISSING,"stderr":MISSING_ERR},{"code":1,"stdout":"{\"type\":\"error\"}","stderr":"Grok exited"}]));
    let mut server = fleet.server("codex");
    let login = call(&mut server, "grok", json!({"prompt":"check"}));
    assert_reported_failure(
        &login,
        Some(("abnormal_exit", "exit code 1")),
        "authentication",
        AUTHENTICATION_FAILURE_MESSAGE,
    );
    assert_eq!(login["reported"]["diagnostic"], AUTHENTICATION_DIAGNOSTIC);
    for raw in ["Not signed in", "grok login --device-code", "XAI_API_KEY"] {
        assert!(
            !login.to_string().contains(raw),
            "login text {raw:?} leaked: {login}"
        );
    }
    let missing = call(
        &mut server,
        "grok-reply",
        json!({"prompt":"check","thread_id":ABSENT,"cwd":fleet.root,"mode":"advisory","access":"full"}),
    );
    assert_reported_failure(
        &missing,
        Some(("abnormal_exit", "exit code 1")),
        "unknown",
        "weren't searched",
    );
    assert_eq!(missing["reported"]["diagnostic"], MISSING_ERR);
    assert!(missing["reported"]["thread_id"].is_null());
    let empty = call(&mut server, "grok", json!({"prompt":"check"}));
    assert_observed_failure(&empty, "abnormal_exit", "exit code 1");
}

#[test]
fn an_existing_session_id_is_reported_as_a_rejected_start() {
    let fleet = Fleet::new(&["grok"]);
    fleet.script(
        "grok",
        json!([{"code":1, "stdout":ID_IN_USE, "stderr":ID_IN_USE_ERR}]),
    );
    let mut server = fleet.server("codex");
    let result = call(&mut server, "grok", json!({"prompt": "check"}));
    assert_reported_failure(
        &result,
        Some(("abnormal_exit", "exit code 1")),
        "unknown",
        "Session ID 9b3408e7-947b-4abd-b653-c6744772c908 is already in use.",
    );
    assert_eq!(result["reported"]["diagnostic"], ID_IN_USE_ERR, "{result}");
    assert!(result["reported"]["thread_id"].is_null(), "{result}");
    assert!(result["reported"]["content"].is_null(), "{result}");
    fleet.assert_steps_remaining("grok", 0);
}

fn altered(field: &str, replacement: Value) -> Value {
    let mut event: Value = serde_json::from_str(START).unwrap();
    event[field] = replacement;
    event
}

#[test]
fn a_json_object_in_a_truncated_stream_cannot_confirm_a_turn() {
    const LIMIT: usize = 4 << 20;
    let fleet = Fleet::new(&["grok"]);
    let oversized = altered("text", json!("x".repeat(LIMIT)));
    let bytes = oversized.to_string().len();
    fleet.script(
        "grok",
        json!([
            echo_session(oversized.clone(), "--session-id"),
            {"code":9,"stdout":oversized.to_string()}
        ]),
    );
    let mut server = fleet.server("codex");
    let result = call(&mut server, "grok", json!({"prompt":"check"}));
    assert_observed_failure(&result, "capture", "capture limit");
    let attempt = &result["observed"]["attempts"][0];
    assert_eq!(attempt["stdout_bytes"], bytes);
    assert_eq!(attempt["stdout_captured"], LIMIT);
    assert_eq!(attempt["stdout_middle_elided"], true);
    assert_eq!(attempt["stdout_elided_bytes"], bytes - LIMIT);
    assert!(result["reported"]["content"].is_null());
    assert!(result["reported"]["thread_id"].is_null());
    let failed = call(&mut server, "grok", json!({"prompt":"check"}));
    assert_observed_failure(&failed, "abnormal_exit", "exit code 9");
    assert!(failed["reported"]["content"].is_null());
}

#[test]
fn incomplete_foreign_and_nonzero_results_never_return_candidate_answer_bytes() {
    let fleet = Fleet::new(&["grok"]);
    fleet.script(
        "grok",
        json!([
            {"stdout":altered("sessionId",json!("any title")).to_string()},
            {"stdout":START},
            {"stdout":REPLY},
            echo_session(altered("stopReason",json!("max_tokens")), "--session-id"),
            echo_session(altered("num_turns",json!(0)), "--session-id"),
            echo_session(altered("text",json!("   ")), "--session-id"),
            {"code":9,"stdout":START},
            {"stdout":"not a JSON result"}
        ]),
    );
    let mut server = fleet.server("codex");
    for _ in 0..2 {
        let unmatched = call(&mut server, "grok", json!({"prompt":"check"}));
        assert_reported_failure(&unmatched, None, "unknown", "confirm the session");
        assert!(unmatched["reported"]["thread_id"].is_null());
        assert!(unmatched["reported"]["content"].is_null());
    }
    let foreign = call(
        &mut server,
        "grok-reply",
        json!({"prompt":"check","thread_id":ABSENT,"cwd":fleet.root,"mode":"advisory","access":"full"}),
    );
    assert_reported_failure(&foreign, None, "unknown", "confirm the session");
    assert!(foreign["reported"]["thread_id"].is_null());
    assert!(foreign["reported"]["content"].is_null());
    assert!(
        !foreign["not_claimed"]
            .as_array()
            .unwrap()
            .contains(&json!(INTERRUPTED_TURN_HISTORY)),
        "{foreign}"
    );
    for expected in ["completed turn", "completed turn", "without an answer"] {
        let result = call(&mut server, "grok", json!({"prompt":"check"}));
        assert_reported_failure(&result, None, "unknown", expected);
        assert!(result["reported"]["content"].is_null());
    }
    let failed = call(&mut server, "grok", json!({"prompt":"check"}));
    assert_observed_failure(&failed, "abnormal_exit", "exit code 9");
    assert!(failed["reported"]["content"].is_null());
    let incomplete = call(&mut server, "grok", json!({"prompt":"check"}));
    assert_observed_failure(&incomplete, "unknown", "without evidence");
    let invocations = fleet.records();
    let args = invocations
        .iter()
        .find(|r| r["args"][0] == "--output-format")
        .unwrap()["args"]
        .as_array()
        .unwrap();
    assert!(
        !args
            .iter()
            .any(|v| v == "--model" || v == "--reasoning-effort")
    );
}

#[test]
fn model_breakdowns_are_attributed_only_to_one_named_model_and_counts_are_allowlisted() {
    let fleet = Fleet::new(&["grok"]);
    let mut mixed: Value = serde_json::from_str(START).unwrap();
    mixed["usage"] =
        json!({"input_tokens":3,"reasoning_tokens":-7,"output_tokens":"2","private":"no"});
    mixed["modelUsage"] = json!({"a":{"modelCalls":1},"b":{"modelCalls":3}});
    fleet.script(
        "grok",
        json!([
            echo_session(mixed, "--session-id"),
            echo_session(altered("modelUsage", json!({})), "--session-id"),
            echo_session(
                altered("modelUsage", json!({"a":{"modelCalls":0}})),
                "--session-id"
            ),
            echo_session(altered("modelUsage", Value::Null), "--session-id"),
            echo_session(
                altered("usage", json!({"unrelated":"field"})),
                "--session-id"
            )
        ]),
    );
    let mut server = fleet.server("codex");
    let several = call(
        &mut server,
        "grok",
        json!({"prompt":"check", "model":"requested"}),
    );
    assert_eq!(several["reported"]["usage"], json!({"input_tokens":3}));
    assert!(several["reported"]["model"].is_null());
    for _ in 0..3 {
        let result = call(
            &mut server,
            "grok",
            json!({"prompt":"check","model":"requested"}),
        );
        assert_eq!(result["observed"]["state"], "finished");
        assert!(result["reported"]["model"].is_null());
    }
    let no_counts = call(&mut server, "grok", json!({"prompt":"check"}));
    assert!(no_counts["reported"]["usage"].is_null());
    assert_ne!(
        no_counts["reported"]["thread_id"],
        several["reported"]["thread_id"]
    );
}
