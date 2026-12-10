use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::common::{EXIT_WAIT, Server, WAIT, spawning, text};
use crate::provider_support::{
    AUTHENTICATION_DIAGNOSTIC, AUTHENTICATION_FAILURE_MESSAGE, Fleet, assert_observed_failure,
    assert_reported_failure, call, turn,
};

const FINISHED: &str = include_str!("../fixtures/antigravity/finished.json");
const PRINT_TIMEOUT: &str = include_str!("../fixtures/antigravity/timeout.json");
const CAPTURED_AUTH_FAILED: &str =
    include_str!("../fixtures/antigravity/captured-auth-failed.stdout.json");
const ID: &str = "paper-crane";
const SIGN_IN_PROMPT: &str = "Authentication required. Please visit the URL to log in:";

fn failed_json(error: &str) -> String {
    json!({"status": "ERROR", "response": "", "error": error}).to_string()
}

#[track_caller]
fn assert_sign_in_failure(result: &Value) {
    assert_reported_failure(
        result,
        Some(("abnormal_exit", "exit code 1")),
        "authentication",
        AUTHENTICATION_FAILURE_MESSAGE,
    );
    assert_eq!(
        result["reported"]["diagnostic"], AUTHENTICATION_DIAGNOSTIC,
        "{result}"
    );
    assert_eq!(result["observed"]["redacted"], true, "{result}");
}

fn store(fleet: &Fleet) -> PathBuf {
    fleet.root.join(".gemini/antigravity-cli/conversations")
}

fn argument<'a>(record: &'a Value, flag: &str) -> Option<&'a str> {
    record["args"]
        .as_array()
        .unwrap_or_else(|| panic!("missing args array in invocation record: {record}"))
        .windows(2)
        .find(|pair| pair[0] == flag)
        .and_then(|pair| pair[1].as_str())
}

fn delegated(fleet: &Fleet) -> Vec<Value> {
    fleet
        .records()
        .into_iter()
        .filter(|record| argument(record, "--print").is_some())
        .collect()
}

#[test]
fn start_and_reply_pass_the_model_workspace_permissions_and_new_guidance() {
    let fleet = Fleet::new(&["agy"]);
    let directory = store(&fleet);
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join(format!("{ID}.db")), []).unwrap();
    fleet.script(
        "agy",
        json!([
            {"stdout": FINISHED},
            {"stdout": FINISHED},
            {"stdout": FINISHED}
        ]),
    );
    let mut server = fleet.server("claude");
    let list = server.request(2, "tools/list", json!({}));
    let schema = |name| {
        &list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap()["inputSchema"]
    };
    let start_schema = schema("antigravity");
    let reply_schema = schema("antigravity-reply");
    let start_model = &start_schema["properties"]["model"];
    let reply_model = &reply_schema["properties"]["model"];
    let model_hint = start_model["description"].as_str().unwrap();
    assert!(model_hint.contains("gemini-4-hydrogen-xhigh"));
    assert_eq!(
        reply_model["description"],
        format!(
            "Required unless the start passed a model or the provider reported one that this server remembers. {model_hint}"
        )
    );
    assert_eq!(reply_model["examples"], start_model["examples"]);
    assert!(
        !start_model["examples"]
            .as_array()
            .unwrap()
            .contains(&json!("fixture-model"))
    );
    let access = start_schema["properties"]["access"]["description"]
        .as_str()
        .unwrap();
    assert!(access.contains("still write files"), "{access}");
    assert!(start_schema["properties"].get("effort").is_none());
    assert!(reply_schema["properties"].get("effort").is_none());
    let unsupported = call(
        &mut server,
        "antigravity",
        json!({"prompt":"Use a tier.", "effort":"high"}),
    );
    assert_observed_failure(&unsupported, "invalid_request", "effort");
    fleet.assert_steps_remaining("agy", 3);
    let start = call(
        &mut server,
        "antigravity",
        json!({
            "prompt": "/settings\nmeasure the fold", "mode": "advisory", "instructions": "Use the marked edge.",
            "cwd": fleet.root, "model": "fixture-model", "access": "read-only", "timeout_ms": 90_000
        }),
    );
    assert_eq!(start["observed"]["state"], "finished", "{start}");
    assert_eq!(
        start["reported"]["content"],
        "The fold aligns with the mark."
    );
    assert_eq!(start["reported"]["thread_id"], ID);
    assert!(start["reported"]["model"].is_null());
    assert!(start["observed"]["requested"].get("expert").is_none());
    assert!(start["observed"]["passed"]["expert"].is_null());
    fleet.assert_steps_remaining("agy", 2);
    let reply = call(
        &mut server,
        "antigravity-reply",
        json!({
            "thread_id": ID, "mode": "implementation", "prompt": "Move the mark."
        }),
    );
    assert_eq!(reply["observed"]["state"], "finished", "{reply}");
    assert_eq!(reply["observed"]["passed"]["model"], "fixture-model");
    fleet.assert_steps_remaining("agy", 1);
    let override_reply = call(
        &mut server,
        "antigravity-reply",
        json!({
            "thread_id": ID, "model": "another-model", "access": "full", "prompt": "Recheck."
        }),
    );
    assert_eq!(
        override_reply["observed"]["state"], "finished",
        "{override_reply}"
    );
    fleet.assert_steps_remaining("agy", 0);
    let records = delegated(&fleet);
    assert_eq!(records.len(), 3);
    assert!(
        !records[0]["args"]
            .as_array()
            .unwrap()
            .contains(&json!("--conversation"))
    );
    assert_eq!(argument(&records[0], "--print-timeout"), Some("60000ms"));
    assert_eq!(argument(&records[1], "--print-timeout"), Some("3570000ms"));
    assert!(
        reply["observed"]["attempts"][0]["deadline_ms"]
            .as_u64()
            .unwrap_or_else(|| panic!("missing deadline_ms in envelope: {reply}"))
            > 90_000,
        "reply inherited the start timeout: {reply}"
    );
    assert_eq!(
        argument(&records[0], "--print"),
        Some(
            "Answer the request. Do not change files or run commands that change state.\n\nUse the marked edge.\n\n/settings\nmeasure the fold"
        )
    );
    for record in &records[..2] {
        assert_eq!(argument(record, "--model"), Some("fixture-model"));
        assert!(
            !record["args"]
                .as_array()
                .unwrap()
                .contains(&json!("--dangerously-skip-permissions"))
        );
    }
    for record in &records {
        assert_eq!(
            fs::canonicalize(record["cwd"].as_str().unwrap()).unwrap(),
            fs::canonicalize(&fleet.root).unwrap()
        );
        assert!(
            record["args"]
                .as_array()
                .unwrap()
                .contains(&json!("--disable-slash-commands"))
        );
        assert_eq!(argument(record, "--output-format"), Some("json"));
        assert!(Path::new(argument(record, "--log-file").unwrap()).is_absolute());
        assert_eq!(record["env"]["CLAUDE_DELEGATOR_AGY_DEPTH"], "1");
        assert_eq!(record["env"]["PROXENOS_DEPTH"], "1");
        assert!(record["env"]["IRIS_EXECUTION"].is_null());
        assert!(
            !record["args"]
                .as_array()
                .unwrap()
                .contains(&json!("--add-dir"))
        );
    }
    assert_ne!(
        argument(&records[0], "--log-file"),
        argument(&records[1], "--log-file")
    );
    assert_eq!(argument(&records[1], "--conversation"), Some(ID));
    assert!(
        argument(&records[1], "--print")
            .unwrap()
            .contains("Use the marked edge.")
    );
    assert!(
        argument(&records[1], "--print")
            .unwrap()
            .ends_with("Move the mark.")
    );
    assert_eq!(argument(&records[2], "--model"), Some("another-model"));
    assert!(
        records[2]["args"]
            .as_array()
            .unwrap()
            .contains(&json!("--dangerously-skip-permissions"))
    );
}

#[test]
fn a_model_free_start_requires_the_caller_to_name_a_reply_model() {
    let fleet = Fleet::new(&["agy"]);
    fs::create_dir_all(store(&fleet)).unwrap();
    fs::write(store(&fleet).join(format!("{ID}.pb")), []).unwrap();
    fleet.script("agy", json!([{"stdout": FINISHED}, {"stdout": FINISHED}]));
    let mut server = fleet.server("claude");
    let start = call(&mut server, "antigravity", json!({"prompt": "Start."}));
    assert_eq!(start["observed"]["state"], "finished");
    fleet.assert_steps_remaining("agy", 1);
    let reply = json!({"prompt": "Continue.", "thread_id": ID});
    let refused = call(&mut server, "antigravity-reply", reply.clone());
    assert_observed_failure(&refused, "invalid_request", "model");
    fleet.assert_steps_remaining("agy", 1);
    let mut explicit = reply;
    explicit["model"] = json!("user-choice");
    let ok = call(&mut server, "antigravity-reply", explicit);
    assert_eq!(ok["observed"]["state"], "finished");
    fleet.assert_steps_remaining("agy", 0);
    let records = delegated(&fleet);
    assert_eq!(records.len(), 2);
    assert!(argument(&records[0], "--model").is_none());
    assert_eq!(argument(&records[1], "--model"), Some("user-choice"));
}

fn resume(server: &mut Server, id: &str, cwd: &Path) -> Value {
    call(
        server,
        "antigravity-reply",
        json!({
            "thread_id": id, "prompt": "Resume.", "model": "named", "access": "full",
            "mode": "implementation", "cwd": cwd
        }),
    )
}

#[test]
fn unknown_conversations_cannot_reach_any_child_even_on_a_first_call() {
    let fleet = Fleet::new(&["agy"]);
    let mut server = fleet.server("claude");
    let missing = resume(&mut server, ID, &fleet.root);
    assert_observed_failure(&missing, "invalid_request", "Cannot inspect");
    let directory = store(&fleet);
    fs::create_dir_all(directory.join("folder.db")).unwrap();
    fs::write(directory.join("Case-Sensitive.db"), []).unwrap();
    fs::write(directory.join("sidecar.db-wal"), []).unwrap();
    for (id, detail) in [
        ("case-sensitive", "No exact regular conversation file"),
        ("folder", "No exact regular conversation file"),
        ("sidecar", "No exact regular conversation file"),
        ("unknown-id", "No exact regular conversation file"),
        ("a/b", "conversation identifier"),
        ("../escape", "conversation identifier"),
    ] {
        let failed = resume(&mut server, id, &fleet.root);
        assert_observed_failure(&failed, "invalid_request", detail);
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            directory.join("Case-Sensitive.db"),
            directory.join("alias.db"),
        )
        .unwrap();
        let failed = resume(&mut server, "alias", &fleet.root);
        assert_observed_failure(
            &failed,
            "invalid_request",
            "No exact regular conversation file",
        );
    }
    assert!(
        fleet.records().is_empty(),
        "a rejected ID must not reach discovery or the provider"
    );
}

#[test]
fn both_directory_overrides_are_honoured_with_the_proxenos_one_first() {
    let fleet = Fleet::new(&["agy"]);
    let legacy_store = fleet.root.join("legacy store");
    let new_store = fleet.root.join("new store");
    fs::create_dir(&legacy_store).unwrap();
    fs::write(legacy_store.join(format!("{ID}.pb")), []).unwrap();
    fs::create_dir(&new_store).unwrap();
    fleet.script("agy", json!([{"stdout": FINISHED}, {"stdout": FINISHED}]));
    for (own, found, remaining) in [
        ("  ".into(), true, 1),
        (new_store.clone(), false, 1),
        (legacy_store.clone(), true, 0),
    ] {
        let mut command = fleet.command("claude");
        command
            .env("CLAUDE_DELEGATOR_AGY_CONVERSATIONS_DIR", &legacy_store)
            .env("PROXENOS_AGY_CONVERSATIONS_DIR", own);
        let mut server = Server::start_command(command);
        server.initialize("2025-11-25");
        let result = resume(&mut server, ID, &fleet.root);
        if found {
            assert_eq!(result["observed"]["state"], "finished", "{result}");
        } else {
            assert_observed_failure(
                &result,
                "invalid_request",
                "No exact regular conversation file",
            );
        }
        fleet.assert_steps_remaining("agy", remaining);
    }
    assert_eq!(delegated(&fleet).len(), 2);
}

#[test]
fn print_status_and_permission_diagnostics_classify_only_the_failed_turn() {
    let fleet = Fleet::new(&["agy"]);
    let mut server = fleet.server("claude");
    let denial = "jetski: no output produced — a tool required the \"command\" permission";
    let quota = "Quota exhausted. Quota resets at 2030-04-02T15:00:00Z.";
    let quota_with_timeout_reason = json!({
        "status": "ERROR", "response": "", "error": quota, "finished_reason": "print_timeout"
    });
    let success_with_timeout_reason = json!({
        "status": "SUCCESS", "response": "quota exceeded", "conversation_id": ID,
        "finished_reason": "print_timeout"
    });
    fleet.script("agy", json!([
        {"stdout": PRINT_TIMEOUT, "code":1},
        {"stdout":quota_with_timeout_reason.to_string(), "code":1},
        {"stdout":failed_json("Authentication required"), "code":1},
        {"stdout":failed_json("Invalid model selection"), "code":1},
        {"stdout":failed_json(""), "code":1},
        {"stdout":r#"{"status":"SUCCESS","response":""}"#, "stderr":denial},
        {"stdout":r#"{"status":"SUCCESS","response":"  "}"#},
        {"stdout":format!("terminal noise {{with braces}}\n{success_with_timeout_reason}\n{{}}"), "stderr":"authentication required"},
        {"stdout":"{\"response\":\"An answer without a status.\"}"},
        {"stderr":"Unauthenticated", "code":1}
    ]));
    for (i, (observed, kind, detail)) in [
        (
            Some(("abnormal_exit", "exit code 1")),
            "timeout",
            "timeout waiting for response",
        ),
        (
            Some(("abnormal_exit", "exit code 1")),
            "quota",
            "Quota exhausted",
        ),
        (
            Some(("abnormal_exit", "exit code 1")),
            "authentication",
            AUTHENTICATION_FAILURE_MESSAGE,
        ),
        (
            Some(("abnormal_exit", "exit code 1")),
            "unknown",
            "Invalid model selection",
        ),
        (
            Some(("abnormal_exit", "exit code 1")),
            "unknown",
            "unsuccessful status",
        ),
        (None, "refusal", "command\" permission"),
        (None, "unknown", "empty response"),
    ]
    .into_iter()
    .enumerate()
    {
        let result = call(
            &mut server,
            "antigravity",
            json!({"prompt":"Check classification."}),
        );
        assert_reported_failure(&result, observed, kind, detail);
        if i == 0 {
            assert_eq!(result["reported"]["thread_id"], ID);
        }
        if i == 1 {
            assert_eq!(
                result["reported"]["failure"]["reset_at"],
                "2030-04-02T15:00:00Z"
            );
        }
        fleet.assert_steps_remaining("agy", 9 - i);
    }
    let success = call(
        &mut server,
        "antigravity",
        json!({"prompt":"Report errors as text."}),
    );
    assert_eq!(success["observed"]["state"], "finished");
    assert_eq!(success["reported"]["content"], "quota exceeded");
    assert!(success["reported"]["failure"].is_null(), "{success}");
    fleet.assert_steps_remaining("agy", 2);
    let no_status = call(
        &mut server,
        "antigravity",
        json!({"prompt":"Missing status."}),
    );
    assert_observed_failure(
        &no_status,
        "unknown",
        "without evidence of a completed turn",
    );
    fleet.assert_steps_remaining("agy", 1);
    let unconfirmed = call(&mut server, "antigravity", json!({"prompt":"Login."}));
    assert_observed_failure(&unconfirmed, "abnormal_exit", "exit code 1");
    assert_eq!(unconfirmed["reported"]["diagnostic"], "Unauthenticated");
    fleet.assert_steps_remaining("agy", 0);
    assert_eq!(delegated(&fleet).len(), 10);
}

#[test]
fn captured_antigravity_success_and_print_timeout_keep_their_distinct_outcomes() {
    let success_stdout =
        include_str!("../fixtures/antigravity/captured-hydrogen-success.stdout.json");
    let success_stderr =
        include_str!("../fixtures/antigravity/captured-hydrogen-success.stderr.txt");
    let timeout_stdout =
        include_str!("../fixtures/antigravity/captured-hydrogen-print-timeout.stdout.json");
    let timeout_stderr =
        include_str!("../fixtures/antigravity/captured-hydrogen-print-timeout.stderr.txt");
    let fleet = Fleet::new(&["agy"]);
    fleet.script(
        "agy",
        json!([
            {"stdout": success_stdout, "stderr": success_stderr, "code": 0},
            {"stdout": timeout_stdout, "stderr": timeout_stderr, "code": 3}
        ]),
    );
    let mut server = fleet.server("claude");

    let success = call(&mut server, "antigravity", json!({"prompt": "Reply OK"}));
    assert_eq!(success["observed"]["state"], "finished", "{success}");
    assert!(success["failure"].is_null(), "{success}");
    assert_eq!(
        success["reported"]["thread_id"],
        "196f6bf7-3414-4596-ad1d-b8fc8369d24c"
    );
    assert_eq!(
        success["reported"]["content"],
        "PROXENOS_NATIVE_AGY_SUCCESS\n"
    );
    assert!(success["reported"]["model"].is_null(), "{success}");

    let timeout = call(&mut server, "antigravity", json!({"prompt": "Reply OK"}));
    assert_reported_failure(
        &timeout,
        Some(("abnormal_exit", "exit code 3")),
        "timeout",
        "print timeout after 1s with the turn still in progress; the response is partial",
    );
    assert_eq!(
        timeout["reported"]["thread_id"],
        "fa4b0c06-9011-4f6e-8142-056e48d462ff"
    );
    assert_eq!(timeout["reported"]["diagnostic"], timeout_stderr);
    assert!(timeout["reported"]["content"].is_null(), "{timeout}");
    fleet.assert_steps_remaining("agy", 0);
}

#[test]
fn structured_print_timeout_without_error_text_omits_partial_content() {
    let fleet = Fleet::new(&["agy"]);
    let stdout = json!({
        "status": "ERROR",
        "response": "A partial answer",
        "finished_reason": "print_timeout",
        "conversation_id": ID
    })
    .to_string();
    fleet.script("agy", json!([{"stdout": stdout, "code": 3}]));
    let mut server = fleet.server("claude");

    let timeout = call(&mut server, "antigravity", json!({"prompt": "Reply OK"}));
    assert_reported_failure(
        &timeout,
        Some(("abnormal_exit", "exit code 3")),
        "timeout",
        "Antigravity print timeout",
    );
    assert_eq!(timeout["reported"]["thread_id"], ID);
    assert!(timeout["reported"]["content"].is_null(), "{timeout}");
    fleet.assert_steps_remaining("agy", 0);
}

#[test]
fn a_reply_checks_the_confirmed_id_as_well_as_the_store() {
    let fleet = Fleet::new(&["agy"]);
    fs::create_dir_all(store(&fleet)).unwrap();
    fs::write(store(&fleet).join("old-thread.db"), []).unwrap();
    let long_other = json!({
        "status": "SUCCESS",
        "conversation_id": ID,
        "response": "s".repeat((16 << 10) + 64)
    })
    .to_string();
    let error_other = json!({
        "status": "ERROR",
        "conversation_id": ID,
        "response": "foreign conversation text",
        "error": "failed"
    })
    .to_string();
    let success_missing_id = json!({
        "status": "SUCCESS",
        "response": "unconfirmed conversation text"
    })
    .to_string();
    let quota_without_id = json!({
        "status": "ERROR",
        "response": "must not leak without id",
        "error": "Quota exhausted. Resets at 2030-04-02T15:00:00Z."
    })
    .to_string();
    fleet.script(
        "agy",
        json!([
            {"stdout": FINISHED},
            {"stdout": long_other},
            {"stdout": error_other},
            {"stdout": success_missing_id},
            {"stdout": quota_without_id, "code": 1}
        ]),
    );
    let mut server = fleet.server("claude");
    for (index, expect_id) in [Some(ID), Some(ID), Some(ID), None].into_iter().enumerate() {
        let result = resume(&mut server, "old-thread", &fleet.root);
        assert_reported_failure(&result, None, "unknown", "conversation ID");
        assert_eq!(
            result["reported"]["thread_id"].as_str(),
            expect_id,
            "{result}"
        );
        assert!(
            result["reported"]["content"].is_null(),
            "mismatched reply leaked foreign content: {result}"
        );
        assert!(
            result["observed"]["content_file"].is_null(),
            "mismatched reply archived foreign content: {result}"
        );
        assert!(
            result["observed"]["content_captured_bytes"].is_null(),
            "{result}"
        );
        fleet.assert_steps_remaining("agy", 4 - index);
    }
    let quota = resume(&mut server, "old-thread", &fleet.root);
    assert_reported_failure(
        &quota,
        Some(("abnormal_exit", "exit code 1")),
        "quota",
        "Quota exhausted",
    );
    assert!(quota["reported"]["thread_id"].is_null(), "{quota}");
    assert!(
        quota["reported"]["content"].is_null(),
        "error reply without id must not populate content: {quota}"
    );
    assert_eq!(
        quota["reported"]["failure"]["reset_at"], "2030-04-02T15:00:00Z",
        "{quota}"
    );
    fleet.assert_steps_remaining("agy", 0);
    assert_eq!(delegated(&fleet).len(), 5);
}

#[test]
fn invalid_or_oversized_antigravity_conversation_ids_are_dropped() {
    let fleet = Fleet::new(&["agy"]);
    let oversized = "a".repeat(200);
    let bad_start = json!({"status": "SUCCESS", "conversation_id": "../escape", "response": "ok"});
    let long_start = json!({"status": "SUCCESS", "conversation_id": oversized, "response": "ok"});
    fleet.script(
        "agy",
        json!([
            {"stdout": bad_start.to_string()},
            {"stdout": long_start.to_string()}
        ]),
    );
    let mut server = fleet.server("claude");
    let rejected = resume(&mut server, &oversized, &fleet.root);
    assert_observed_failure(&rejected, "invalid_request", "conversation identifier");
    assert!(fleet.records().is_empty());
    fleet.assert_steps_remaining("agy", 2);
    for index in 0..2 {
        let start = call(&mut server, "antigravity", json!({"prompt": "start"}));
        assert_eq!(start["observed"]["state"], "finished", "{start}");
        assert!(
            start["reported"]["thread_id"].is_null(),
            "invalid/oversized conversation_id was not dropped: {start}"
        );
        fleet.assert_steps_remaining("agy", 1 - index);
    }
    assert_eq!(delegated(&fleet).len(), 2);
}

#[test]
fn a_conversation_removed_during_discovery_never_receives_the_reply() {
    use std::time::{Duration, Instant};

    let fleet = Fleet::new(&["agy"]);
    let directory = store(&fleet);
    fs::create_dir_all(&directory).unwrap();
    let history = directory.join(format!("{ID}.db"));
    fs::write(&history, []).unwrap();
    let ready = fleet.root.join("probe.ready");
    let release = fleet.root.join("probe.release");
    fs::write(
        fleet.root.join("agy.version"),
        json!({"stdout": "1.2.3", "ready": ready, "wait_for": release}).to_string(),
    )
    .unwrap();
    fleet.script("agy", json!([{"stdout": FINISHED}]));
    let mut server = fleet.server("claude");
    server.start_call(
        41,
        "antigravity-reply",
        json!({
            "thread_id": ID, "prompt": "Resume.", "model": "named", "access": "full",
            "mode": "implementation", "cwd": fleet.root
        }),
    );
    let until = Instant::now() + crate::common::WAIT;
    while !ready.exists() {
        assert!(Instant::now() < until, "the version probe did not start");
        std::thread::sleep(Duration::from_millis(10));
    }
    fs::remove_file(history).unwrap();
    fs::write(&release, []).unwrap();
    let answer = server.response(41);
    let result: Value = serde_json::from_str(crate::common::text(&answer)).unwrap();
    assert_observed_failure(
        &result,
        "invalid_request",
        "No exact regular conversation file",
    );
    fleet.assert_steps_remaining("agy", 1);
    let records = fleet.records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["args"], json!(["--version"]));
}

#[test]
fn an_ssh_file_token_store_line_in_agys_log_explains_a_sign_in_failure() {
    // The line agy 1.5.25 wrote to --log-file on macOS when SSH_* variables were set.
    let record = "I1206 10:57:27.282050      70 composite_token_storage.go:149] Using file-based token storage because SSH session detected\n";
    let ssh_log = format!("agy starting\n{record}");
    let hint = "Antigravity CLI logged that it detected an SSH session and keeps its sign-in in a file store separate from the OS keyring, so a sign-in made outside SSH may not apply here.";
    // Each of these repeats the words, but none is agy's own record of its token store.
    let lookalikes = [
        // Another source file.
        record.replace("composite_token_storage.go", "agent.go"),
        // A continuation line with no glog header.
        "See composite_token_storage.go:x] Using file-based token storage because SSH session detected\n".to_owned(),
        // A header with a non-numeric source line.
        record.replace(".go:149]", ".go:x]"),
        // A header with a malformed clock.
        record.replace("10:57:27", "10-57-27"),
        // An indented copy of the record.
        format!("  {record}"),
        // A different message from the right source.
        record.replace("SSH session detected", "SSH session detected, or not"),
    ];
    let fleet = Fleet::new(&["agy"]);
    let mut steps = vec![
        json!({"stdout": CAPTURED_AUTH_FAILED, "code": 1, "log": ssh_log}),
        // The record on standard error is not agy's log file.
        json!({"stdout": CAPTURED_AUTH_FAILED, "code": 1, "stderr": record}),
        json!({"stdout": PRINT_TIMEOUT, "code": 3, "log": ssh_log}),
        json!({"stdout": FINISHED, "log": ssh_log}),
    ];
    steps.extend(
        lookalikes
            .iter()
            .map(|log| json!({"stdout": CAPTURED_AUTH_FAILED, "code": 1, "log": log})),
    );
    fleet.script("agy", Value::Array(steps));
    let mut server = fleet.server("claude");
    let mut run = || call(&mut server, "antigravity", json!({"prompt": "Reply OK"}));

    // Only the hint is added: the failure, its redaction and the omitted content are unchanged.
    let hinted = run();
    assert_eq!(
        hinted["reported"]["failure"]["kind"], "authentication",
        "{hinted}"
    );
    assert_eq!(hinted["failure"]["source"], "reported", "{hinted}");
    assert_eq!(
        hinted["failure"]["message"], AUTHENTICATION_FAILURE_MESSAGE,
        "{hinted}"
    );
    assert_eq!(hinted["observed"]["redacted"], true, "{hinted}");
    assert_eq!(
        hinted["reported"]["failure"]["message"], AUTHENTICATION_FAILURE_MESSAGE,
        "{hinted}"
    );
    assert!(hinted["reported"]["content"].is_null(), "{hinted}");
    assert_eq!(
        hinted["reported"]["diagnostic"],
        format!("{AUTHENTICATION_DIAGNOSTIC} {hint}"),
        "{hinted}"
    );

    let from_stderr = run();
    assert_sign_in_failure(&from_stderr);
    assert_eq!(
        from_stderr["reported"]["diagnostic"], AUTHENTICATION_DIAGNOSTIC,
        "{from_stderr}"
    );

    // A failure of another kind, and a signed-in turn, get no hint.
    let timed_out = run();
    assert_eq!(
        timed_out["reported"]["failure"]["kind"], "timeout",
        "{timed_out}"
    );
    assert!(!timed_out.to_string().contains(hint), "{timed_out}");
    let finished = run();
    assert_eq!(finished["observed"]["state"], "finished", "{finished}");
    assert!(finished["reported"]["diagnostic"].is_null(), "{finished}");

    for log in &lookalikes {
        let plain = run();
        assert_sign_in_failure(&plain);
        assert_eq!(
            plain["reported"]["diagnostic"], AUTHENTICATION_DIAGNOSTIC,
            "{log}: {plain}"
        );
    }
    fleet.assert_steps_remaining("agy", 0);
}

#[test]
fn captured_auth_failed_fixture_classifies_as_authentication() {
    let fleet = Fleet::new(&["agy"]);
    let quoted_success = json!({
        "conversation_id": ID,
        "status": "SUCCESS",
        "response": "The log recorded authentication failed or timed out."
    })
    .to_string();
    let empty_success = r#"{"status":"SUCCESS","response":""}"#;
    fleet.script(
        "agy",
        json!([
            {"stdout": CAPTURED_AUTH_FAILED, "code": 1},
            {"stdout": quoted_success},
            {"stdout": empty_success, "stderr": r#"mcp "github": 401 Unauthorized"#},
            {"stdout": empty_success, "stderr": "git push: invalid credentials"}
        ]),
    );
    let mut server = fleet.server("claude");

    let failed = call(&mut server, "antigravity", json!({"prompt": "Reply OK"}));
    assert_sign_in_failure(&failed);
    assert!(failed["reported"]["thread_id"].is_null(), "{failed}");
    assert!(failed["reported"]["content"].is_null(), "{failed}");
    fleet.assert_steps_remaining("agy", 3);

    let quoted = call(
        &mut server,
        "antigravity",
        json!({"prompt": "Quote the log line."}),
    );
    assert_eq!(quoted["observed"]["state"], "finished", "{quoted}");
    assert!(quoted["observed"]["failure"].is_null(), "{quoted}");
    assert!(quoted["reported"]["failure"].is_null(), "{quoted}");
    assert_eq!(quoted["reported"]["thread_id"], ID, "{quoted}");
    assert_eq!(
        quoted["reported"]["content"], "The log recorded authentication failed or timed out.",
        "{quoted}"
    );
    fleet.assert_steps_remaining("agy", 2);

    for (index, prompt) in ["Check MCP error.", "Check git error."]
        .into_iter()
        .enumerate()
    {
        let result = call(&mut server, "antigravity", json!({"prompt": prompt}));
        assert_reported_failure(&result, None, "unknown", "empty response");
        fleet.assert_steps_remaining("agy", 1 - index);
    }
    assert_eq!(delegated(&fleet).len(), 4);
}

#[test]
fn delayed_auth_failure_with_stderr_and_real_argv_classifies_as_authentication() {
    let fleet = Fleet::new(&["agy"]);
    let oauth_prompt = format!(
        "{SIGN_IN_PROMPT}\n  https://example.invalid/oauth?code=fake\n\nWaiting for authentication (timeout 60s)...\n"
    );
    let oauth_error =
        "Error: authentication timed out.\nerror: authentication failed or timed out\n";
    fleet.script(
        "agy",
        json!([{
            "stderr": oauth_prompt,
            "sleep_ms": 2000,
            "after_sleep_stderr": oauth_error,
            "after_sleep_stdout": CAPTURED_AUTH_FAILED,
            "code": 1
        }]),
    );
    let mut server = fleet.server("claude");
    let delayed = call(&mut server, "antigravity", json!({"prompt": "Reply OK"}));

    assert_sign_in_failure(&delayed);
    let attempt = &delayed["observed"]["attempts"][0];
    assert_eq!(attempt["cli_timeout_ms"], 3_570_000, "{delayed}");
    assert_eq!(
        attempt["stdout_bytes"],
        CAPTURED_AUTH_FAILED.len(),
        "{delayed}"
    );
    assert_eq!(
        attempt["stderr_bytes"],
        oauth_prompt.len() + oauth_error.len(),
        "{delayed}"
    );
    assert!(
        attempt["elapsed_ms"].as_u64().unwrap() >= 1500,
        "expected delayed auth failure to take ~2s: {delayed}"
    );
    fleet.assert_steps_remaining("agy", 0);

    let records = delegated(&fleet);
    assert_eq!(records.len(), 1);
    assert_eq!(argument(&records[0], "--output-format"), Some("json"));
    assert_eq!(argument(&records[0], "--print-timeout"), Some("3570000ms"));
    assert!(
        records[0]["args"]
            .as_array()
            .unwrap()
            .contains(&json!("--disable-slash-commands"))
    );
    assert!(Path::new(argument(&records[0], "--log-file").unwrap()).is_absolute());
}

#[test]
fn third_party_stderr_does_not_turn_an_unknown_json_error_into_authentication() {
    let fleet = Fleet::new(&["agy"]);
    let third_party_errors = [
        r#"mcp "github": authentication failed"#.to_owned(),
        r#"mcp "github": rpc error: code = Unauthenticated"#.to_owned(),
        format!(r#"mcp "github": {SIGN_IN_PROMPT}"#),
        format!("  {SIGN_IN_PROMPT}"),
        SIGN_IN_PROMPT.to_ascii_lowercase(),
    ];
    let steps: Vec<_> = third_party_errors
        .iter()
        .map(
            |stderr| json!({"stdout": failed_json("request aborted"), "stderr": stderr, "code": 1}),
        )
        .collect();
    fleet.script("agy", json!(steps));
    let mut server = fleet.server("claude");

    for stderr in third_party_errors {
        let failure = call(&mut server, "antigravity", json!({"prompt": "Reply OK"}));
        assert_reported_failure(
            &failure,
            Some(("abnormal_exit", "exit code 1")),
            "unknown",
            "request aborted",
        );
        assert_eq!(failure["reported"]["diagnostic"], stderr, "{failure}");
    }
    fleet.assert_steps_remaining("agy", 0);
}

#[test]
fn authentication_omits_a_wrapped_sign_in_url_from_the_envelope() {
    let fleet = Fleet::new(&["agy"]);
    let stderr = format!(
        "{SIGN_IN_PROMPT}\n  https://example.invalid/oauth?client_id=fake\n&state=wrapped&code_challenge=xyz to continue.\n"
    );
    fleet.script(
        "agy",
        json!([{"stdout": CAPTURED_AUTH_FAILED, "stderr": stderr, "code": 1}]),
    );
    let mut server = fleet.server("claude");
    let failure = call(&mut server, "antigravity", json!({"prompt": "Reply OK"}));

    let envelope = failure.to_string();
    for sensitive in ["https://example.invalid", "state=wrapped", "code_challenge"] {
        assert!(
            !envelope.contains(sensitive),
            "sign-in URL leaked: {failure}"
        );
    }
    assert_sign_in_failure(&failure);
    fleet.assert_steps_remaining("agy", 0);
}

#[test]
fn only_authentication_replaces_stderr_with_fixed_sign_in_diagnostic() {
    let fleet = Fleet::new(&["agy"]);
    let stderr = "Please see https://example.invalid/support\nECONNREFUSED\n";
    fleet.script(
        "agy",
        json!([
            {"stdout": CAPTURED_AUTH_FAILED, "stderr": stderr, "code": 1},
            {"stdout": failed_json("Invalid model selection"), "stderr": stderr, "code": 1}
        ]),
    );
    let mut server = fleet.server("claude");

    let authentication = call(&mut server, "antigravity", json!({"prompt": "Reply OK"}));
    assert_sign_in_failure(&authentication);
    let other_failure = call(&mut server, "antigravity", json!({"prompt": "Reply OK"}));
    assert_reported_failure(
        &other_failure,
        Some(("abnormal_exit", "exit code 1")),
        "unknown",
        "Invalid model selection",
    );
    assert_eq!(
        other_failure["reported"]["diagnostic"], stderr,
        "{other_failure}"
    );
    assert_eq!(
        other_failure["observed"]["redacted"], false,
        "{other_failure}"
    );
    fleet.assert_steps_remaining("agy", 0);
}

#[test]
fn exact_sign_in_line_fills_in_an_unclassified_or_missing_json_error() {
    let fleet = Fleet::new(&["agy"]);
    let stderr = format!(
        "Starting agy\r\n{SIGN_IN_PROMPT}\r\n  https://example.invalid/oauth?code=fake\r\n"
    );
    let quota_stderr = "Quota exhausted. Quota resets at 2030-04-02T15:00:00Z.\n";
    let mixed_stderr = format!("{stderr}{quota_stderr}");
    fleet.script(
        "agy",
        json!([
            {"stdout": failed_json("request aborted"), "stderr": stderr, "code": 1},
            {"stdout": r#"{"status":"ERROR","response":""}"#, "stderr": mixed_stderr, "code": 1},
            {"stdout": failed_json(" \t "), "stderr": mixed_stderr, "code": 1},
            {"stderr": stderr, "code": 1},
            {"stdout": r#"{"status":"SUCCESS","response":""}"#, "stderr": stderr, "code": 1},
            {"stdout": r#"{"status":"ERROR","response":"","error":"request aborted","finished_reason":"print_timeout"}"#, "stderr": stderr, "code": 1},
            {"stdout": PRINT_TIMEOUT, "stderr": SIGN_IN_PROMPT, "code": 1},
            {"stderr": quota_stderr, "code": 1}
        ]),
    );
    let mut server = fleet.server("claude");

    for _ in 0..6 {
        let failure = call(&mut server, "antigravity", json!({"prompt": "Reply OK"}));
        assert_sign_in_failure(&failure);
        assert!(!failure.to_string().contains("code=fake"), "{failure}");
    }

    let timeout = call(&mut server, "antigravity", json!({"prompt": "Reply OK"}));
    assert_reported_failure(
        &timeout,
        Some(("abnormal_exit", "exit code 1")),
        "timeout",
        "timeout waiting for response",
    );
    assert_eq!(
        timeout["reported"]["diagnostic"], SIGN_IN_PROMPT,
        "{timeout}"
    );

    let quota = call(&mut server, "antigravity", json!({"prompt": "Reply OK"}));
    assert_reported_failure(
        &quota,
        Some(("abnormal_exit", "exit code 1")),
        "quota",
        "Quota exhausted",
    );
    assert_eq!(quota["reported"]["diagnostic"], quota_stderr, "{quota}");
    assert_eq!(
        quota["reported"]["failure"]["reset_at"], "2030-04-02T15:00:00Z",
        "{quota}"
    );
    fleet.assert_steps_remaining("agy", 0);
}

fn state_dir_for(fleet: &Fleet) -> PathBuf {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        fleet.root.join(".local/state/proxenos")
    }
    #[cfg(target_os = "macos")]
    {
        fleet.root.join("Library/Application Support/proxenos")
    }
    #[cfg(windows)]
    {
        fleet.root.join("proxenos")
    }
}

fn server_with_host_lock_markers(fleet: &Fleet, client: &str) -> Server {
    let mut command = fleet.command(client);
    command.env("PROXENOS_TEST_HOST_LOCK_MARKERS", "1");
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");
    server
}

fn shared_state_server(fleet: &Fleet, client: &str, shared_root: &Path) -> Server {
    let mut command = fleet.command(client);
    command
        .env("HOME", shared_root)
        .env("LOCALAPPDATA", shared_root)
        .env("PROXENOS_TEST_HOST_LOCK_MARKERS", "1");
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");
    server
}

/// Removes `path`, retrying while another handle still denies its deletion.
fn remove_when_released(path: &Path) {
    let deadline = Instant::now() + WAIT;
    while let Err(error) = fs::remove_file(path) {
        assert!(Instant::now() < deadline, "{}: {error}", path.display());
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The holder age a queued failure states, as written (#211).
fn holder_age(result: &Value) -> String {
    let message = result["observed"]["failure"]["message"].as_str().unwrap();
    message
        .split_once(", which took it ")
        .and_then(|(_, rest)| rest.split_once(" s ago"))
        .map(|(age, _)| age.to_owned())
        .unwrap_or_else(|| panic!("no holder age in {message}"))
}

fn wait_until_path(path: &Path, what: &str) {
    let deadline = Instant::now() + WAIT;
    while !path.exists() {
        assert!(Instant::now() < deadline, "{what}: {}", path.display());
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn is_lock_free(path: &Path) -> bool {
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    match file.try_lock() {
        Ok(()) => {
            file.unlock().unwrap();
            true
        }
        Err(fs::TryLockError::WouldBlock) => false,
        Err(fs::TryLockError::Error(error)) => panic!("unexpected lock check error: {error}"),
    }
}

#[test]
fn antigravity_serializes_concurrent_runs_across_processes_and_reports_queue_time() {
    let fleet1 = Fleet::new(&["agy"]);
    let fleet2 = Fleet::new(&["agy", "kimi"]);

    let lock_1 = fleet1.root.join("first.lock");
    let lock_1_ready = fleet1.root.join("first.lock.ready");
    let go_1 = fleet1.root.join("first.go");
    let second_started = fleet2.root.join("second.started");

    let lock_a = fleet1.root.join("inproc-a.lock");
    let lock_a_ready = fleet1.root.join("inproc-a.lock.ready");
    let go_a = fleet1.root.join("inproc-a.go");
    let inproc_b_started = fleet1.root.join("inproc-b.started");

    let mut step1 = turn("first");
    step1["hold_file"] = json!(lock_1);
    step1["wait_for"] = json!(go_1);
    let mut step_inproc_a = turn("inproc-a");
    step_inproc_a["hold_file"] = json!(lock_a);
    step_inproc_a["wait_for"] = json!(go_a);
    let mut step_inproc_b = turn("inproc-b");
    step_inproc_b["require_unlocked"] = json!(lock_a);
    step_inproc_b["ready"] = json!(inproc_b_started);
    fleet1.script("agy", json!([step1, step_inproc_a, step_inproc_b]));

    let mut step2 = turn("second");
    step2["require_unlocked"] = json!(lock_1);
    step2["ready"] = json!(second_started);
    fleet2.script("agy", json!([step2]));
    fleet2.script(
        "kimi",
        json!([{
            "stdout": format!(
                "{}\n{}\n",
                json!({"role": "assistant", "content": "other provider ok"}),
                json!({"role": "meta", "type": "session.resume_hint", "session_id": "kimi-ok"})
            )
        }]),
    );

    let mut server1 = server_with_host_lock_markers(&fleet1, "claude");
    let mut server2 = shared_state_server(&fleet2, "codex", &fleet1.root);

    server1.start_call(1, "antigravity", json!({"prompt": "first"}));
    wait_until_path(&lock_1_ready, "first agy stub did not start");

    let state_dir = state_dir_for(&fleet1);
    let host_lock = state_dir.join("antigravity.lock");
    assert!(
        host_lock.is_file(),
        "missing host lock {}",
        host_lock.display()
    );
    assert!(
        !is_lock_free(&host_lock),
        "host lock must be held while agy runs"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::symlink_metadata(&state_dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            fs::symlink_metadata(&host_lock)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    #[cfg(windows)]
    {
        assert!(
            fs::remove_file(&host_lock).is_err(),
            "held Windows host lock must deny delete sharing"
        );
        assert!(
            fs::rename(&host_lock, state_dir.join("antigravity.lock.renamed")).is_err(),
            "held Windows host lock must deny rename via delete sharing"
        );
    }

    // Background antigravity on a second Proxenos process returns its handle immediately and queues.
    let started_bg = server2.call(
        2,
        "antigravity",
        json!({"prompt": "second", "wait": false, "timeout_ms": 45_000}),
    );
    assert_ne!(started_bg["result"]["isError"], true, "{started_bg}");
    let bg_body: Value = serde_json::from_str(text(&started_bg)).unwrap();
    assert_eq!(bg_body["state"], "running", "{bg_body}");
    let handle2 = bg_body["handle"].as_str().unwrap().to_owned();

    // Discovery --version probe runs even while another Proxenos process holds the host lock,
    // and server2 deterministically enters the file-lock wait.
    server2.wait_for_stderr("proxenos test host lock: waiting for file lock");
    assert!(
        fleet2
            .records()
            .iter()
            .any(|r| r["cli"] == "agy" && r["args"] == json!(["--version"])),
        "expected cold --version probe before host-lock wait: {:?}",
        fleet2.records()
    );
    // Hold the lock long enough after queue entry that queue time visibly reduces --print-timeout.
    std::thread::sleep(Duration::from_millis(350));
    assert!(
        !second_started.exists(),
        "queued agy started before the first agy exited"
    );
    assert!(
        delegated(&fleet2).is_empty(),
        "queued agy spawned a turn while the host lock was held: {:?}",
        fleet2.records()
    );

    // Other providers are unaffected while antigravity holds the host lock.
    let other = call(&mut server2, "kimi", json!({"prompt": "other provider"}));
    assert_eq!(other["observed"]["state"], "finished", "{other}");
    assert_eq!(other["reported"]["content"], "other provider ok", "{other}");
    assert!(
        other["observed"].get("queued_ms").is_none(),
        "non-antigravity delegation must not report queued_ms: {other}"
    );

    fs::write(&go_1, []).unwrap();
    let r1: Value = serde_json::from_str(text(&server1.response(1))).unwrap();
    assert_eq!(r1["observed"]["state"], "finished", "{r1}");
    assert_eq!(r1["reported"]["content"], "first", "{r1}");
    assert!(r1["observed"]["queued_ms"].as_u64().is_some(), "{r1}");

    let awaited = server2.call(
        4,
        "await",
        json!({"handles": [handle2], "condition": "all"}),
    );
    assert_ne!(awaited["result"]["isError"], true, "{awaited}");
    let await_body: Value = serde_json::from_str(text(&awaited)).unwrap();
    assert_eq!(
        await_body["results"][0]["state"], "finished",
        "{await_body}"
    );
    let r2 = &await_body["results"][0]["result"];
    assert_eq!(r2["reported"]["content"], "second", "{r2}");
    assert!(
        r2["observed"]["queued_ms"].as_u64().unwrap() >= 200,
        "expected queued_ms >= 200 for queued cross-process run: {r2}"
    );
    let second_records = delegated(&fleet2);
    assert_eq!(second_records.len(), 1);
    let cli_timeout_ms = r2["observed"]["attempts"][0]["cli_timeout_ms"]
        .as_u64()
        .expect("cli_timeout_ms present");
    assert!(
        (5_000..15_000).contains(&cli_timeout_ms),
        "queued --print-timeout should reflect remaining budget (< 15000ms): {r2}"
    );
    let expected_flag = format!("{cli_timeout_ms}ms");
    assert_eq!(
        argument(&second_records[0], "--print-timeout"),
        Some(expected_flag.as_str())
    );
    assert!(second_started.exists());
    assert!(is_lock_free(&host_lock));

    // In-process concurrent antigravity calls also serialize and report queue time.
    let ha = serde_json::from_str::<Value>(text(&server1.call(
        10,
        "antigravity",
        json!({"prompt": "inproc a", "wait": false}),
    )))
    .unwrap()["handle"]
        .as_str()
        .unwrap()
        .to_owned();
    wait_until_path(&lock_a_ready, "in-process first agy stub did not start");

    let hb = serde_json::from_str::<Value>(text(&server1.call(
        11,
        "antigravity",
        json!({"prompt": "inproc b", "wait": false}),
    )))
    .unwrap()["handle"]
        .as_str()
        .unwrap()
        .to_owned();
    server1.wait_for_stderr("proxenos test host lock: waiting for in-process lock");
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        !inproc_b_started.exists(),
        "in-process queued agy started before the first exited"
    );
    assert_eq!(delegated(&fleet1).len(), 2);

    fs::write(&go_a, []).unwrap();
    let awaited_inproc = server1.call(
        12,
        "await",
        json!({"handles": [ha, hb], "condition": "all"}),
    );
    assert_ne!(
        awaited_inproc["result"]["isError"], true,
        "{awaited_inproc}"
    );
    let inproc_body: Value = serde_json::from_str(text(&awaited_inproc)).unwrap();
    assert_eq!(
        inproc_body["results"][0]["state"], "finished",
        "{inproc_body}"
    );
    assert_eq!(
        inproc_body["results"][1]["state"], "finished",
        "{inproc_body}"
    );
    let rb = &inproc_body["results"][1]["result"];
    assert_eq!(rb["reported"]["content"], "inproc-b", "{rb}");
    assert!(
        rb["observed"]["queued_ms"].as_u64().unwrap() >= 100,
        "expected queued_ms >= 100 for in-process queued run: {rb}"
    );
    assert!(inproc_b_started.exists());
    assert_eq!(delegated(&fleet1).len(), 3);
    assert!(is_lock_free(&host_lock));

    fleet1.assert_steps_remaining("agy", 0);
    fleet2.assert_steps_remaining("agy", 0);
    fleet2.assert_steps_remaining("kimi", 0);
    assert!(server2.finish().0.success());
    assert!(server1.finish().0.success());
}

#[test]
fn queued_antigravity_call_times_out_within_its_deadline_without_starting_agy() {
    let fleet1 = Fleet::new(&["agy"]);
    let fleet2 = Fleet::new(&["agy"]);

    let lock_1_ready = fleet1.root.join("holder.lock.ready");
    let go_1 = fleet1.root.join("holder.go");
    let mut step1 = turn("holder");
    step1["hold_file"] = json!(fleet1.root.join("holder.lock"));
    step1["wait_for"] = json!(go_1);
    fleet1.script("agy", json!([step1]));
    fleet2.script("agy", json!([turn("warmup")]));

    // Warm up discovery on server2 before the holder takes the host lock so the short timeout
    // spends its budget waiting on the host lock rather than the --version probe. Leave host-lock
    // test markers unset here so the default non-marker path is exercised under contention too.
    let mut cmd2 = fleet2.command("codex");
    cmd2.env("HOME", &fleet1.root)
        .env("LOCALAPPDATA", &fleet1.root);
    let mut server2 = Server::start_command(cmd2);
    server2.initialize("2025-11-25");
    let warm = call(&mut server2, "antigravity", json!({"prompt": "warmup"}));
    assert_eq!(warm["observed"]["state"], "finished", "{warm}");
    fleet2.assert_steps_remaining("agy", 0);

    let mut server1 = fleet1.server("claude");
    server1.start_call(1, "antigravity", json!({"prompt": "holder"}));
    wait_until_path(&lock_1_ready, "holder agy stub did not start");

    let fg_timed = call(
        &mut server2,
        "antigravity",
        json!({"prompt": "fg queued timeout", "timeout_ms": 1_500}),
    );
    assert_observed_failure(
        &fg_timed,
        "timeout",
        "Waiting for another agy run on this host",
    );
    assert!(
        !fg_timed["observed"]["failure"]["message"]
            .as_str()
            .unwrap()
            .contains("Edits on disk"),
        "queued timeout must not claim agy started: {fg_timed}"
    );
    assert_eq!(fg_timed["observed"]["attempts"], json!([]));
    assert!(fg_timed["observed"]["passed"].is_null());
    assert!(fg_timed["observed"]["git"].is_null());
    assert!(
        fg_timed["observed"]["queued_ms"].as_u64().unwrap() >= 50,
        "{fg_timed}"
    );
    // The message says how long the call waited, matching queued_ms, and why it had to.
    let message = fg_timed["observed"]["failure"]["message"].as_str().unwrap();
    let waited: f64 = message
        .split_once("It had waited ")
        .and_then(|(_, rest)| rest.split_once(" s."))
        .map(|(seconds, _)| seconds.parse().unwrap())
        .unwrap_or_else(|| panic!("no wait in {message}"));
    let queued = fg_timed["observed"]["queued_ms"].as_u64().unwrap() as f64 / 1000.0;
    assert!(
        (waited - queued).abs() <= 0.051,
        "{waited} vs {queued}: {fg_timed}"
    );
    assert!(
        message.contains(
            "The Proxenos servers on this host that use the same state directory share this lock, whichever client each one serves."
        ),
        "{fg_timed}"
    );
    // The holder wrote a record in the shared state directory while holding the lock, and the
    // queued call read it. server2 took the lock for its warm-up, so a stale observation would
    // name server2 (#211).
    let holder_pid = server1.pid();
    assert_eq!(
        fg_timed["observed"]["queue_holder"]["pid"], holder_pid,
        "{fg_timed}"
    );
    assert_eq!(fg_timed["observed"]["queue_holder"]["client"], "claude");
    assert_eq!(fg_timed["observed"]["queue_waiting_here"], 0);
    let age = holder_age(&fg_timed);
    assert!(
        (0.0..60.0).contains(&age.parse::<f64>().unwrap()),
        "{fg_timed}"
    );
    assert!(
        message.ends_with(&format!(
            " This server last observed the lock held by process {holder_pid}, a Proxenos server for claude, which took it {age} s ago; that observation is not verified."
        )),
        "{fg_timed}"
    );
    // The record sits next to the lock, as private as the lock itself.
    let record_path = state_dir_for(&fleet1).join("antigravity.holder");
    let record_text = fs::read_to_string(&record_path).unwrap();
    let record: Value = serde_json::from_str(&record_text).unwrap();
    assert_eq!(record["pid"], holder_pid, "{record}");
    assert_eq!(record["client"], "claude", "{record}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&record_path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{mode:o}");
    }
    // A torn record is advice gone missing: the call still fails the same way, without a holder.
    fs::write(&record_path, "{\"pid\": 12").unwrap();

    let bg_started = server2.call(
        20,
        "antigravity",
        json!({"prompt": "bg queued timeout", "wait": false, "timeout_ms": 1_500}),
    );
    assert_ne!(bg_started["result"]["isError"], true, "{bg_started}");
    let bg_handle = serde_json::from_str::<Value>(text(&bg_started)).unwrap()["handle"]
        .as_str()
        .unwrap()
        .to_owned();
    let awaited = server2.call(
        21,
        "await",
        json!({"handles": [bg_handle], "condition": "all"}),
    );
    let bg_body: Value = serde_json::from_str(text(&awaited)).unwrap();
    assert_eq!(bg_body["results"][0]["state"], "failed", "{bg_body}");
    let bg_timed = &bg_body["results"][0]["result"];
    assert_observed_failure(
        bg_timed,
        "timeout",
        "Waiting for another agy run on this host",
    );
    assert_eq!(bg_timed["observed"]["attempts"], json!([]));
    assert!(bg_timed["observed"]["passed"].is_null());
    assert!(bg_timed["observed"]["queue_holder"].is_null(), "{bg_timed}");
    assert!(
        bg_timed["observed"]["failure"]["message"]
            .as_str()
            .unwrap()
            .ends_with("whichever client each one serves. No holder was recorded."),
        "{bg_timed}"
    );
    // A record longer than the limit counts as none, even with a valid record at its start.
    fs::write(&record_path, format!("{record_text}{}", " ".repeat(5000))).unwrap();
    let oversized = call(
        &mut server2,
        "antigravity",
        json!({"prompt": "oversized record", "timeout_ms": 1_500}),
    );
    assert_observed_failure(
        &oversized,
        "timeout",
        "Waiting for another agy run on this host",
    );
    assert!(
        oversized["observed"]["queue_holder"].is_null(),
        "{oversized}"
    );
    // A valid record is observed again, then one that cannot be opened clears that observation.
    fs::write(&record_path, &record_text).unwrap();
    let restored = call(
        &mut server2,
        "antigravity",
        json!({"prompt": "restored record", "timeout_ms": 1_500}),
    );
    assert_eq!(
        restored["observed"]["queue_holder"]["pid"], holder_pid,
        "{restored}"
    );
    // On Windows a probe still reading the record denies its deletion until it closes it.
    remove_when_released(&record_path);
    fs::create_dir(&record_path).unwrap();
    let obstructed = call(
        &mut server2,
        "antigravity",
        json!({"prompt": "obstructed record", "timeout_ms": 1_500}),
    );
    assert_observed_failure(
        &obstructed,
        "timeout",
        "Waiting for another agy run on this host",
    );
    assert!(
        obstructed["observed"]["queue_holder"].is_null(),
        "{obstructed}"
    );
    assert!(
        bg_timed["observed"]["queued_ms"].as_u64().unwrap() >= 50,
        "{bg_timed}"
    );

    assert_eq!(
        delegated(&fleet2).len(),
        1,
        "timed-out queued calls must never start agy: {:?}",
        fleet2.records()
    );

    fs::write(&go_1, []).unwrap();
    let holder: Value = serde_json::from_str(text(&server1.response(1))).unwrap();
    assert_eq!(holder["observed"]["state"], "finished", "{holder}");
    fleet1.assert_steps_remaining("agy", 0);
    assert!(server2.finish().0.success());
    assert!(server1.finish().0.success());
}

#[test]
fn queued_antigravity_delegation_can_be_cancelled_without_starting_agy() {
    let fleet1 = Fleet::new(&["agy"]);
    let fleet2 = Fleet::new(&["agy", "kimi"]);

    let lock_1_ready = fleet1.root.join("holder.lock.ready");
    let go_1 = fleet1.root.join("holder.go");
    let mut step1 = turn("holder");
    step1["hold_file"] = json!(fleet1.root.join("holder.lock"));
    step1["wait_for"] = json!(go_1);
    fleet1.script("agy", json!([turn("warmup1"), step1]));
    fleet2.script("agy", json!([turn("warmup2")]));
    fleet2.script(
        "kimi",
        json!([{
            "stdout": format!(
                "{}\n{}\n",
                json!({"role": "assistant", "content": "pool healthy"}),
                json!({"role": "meta", "type": "session.resume_hint", "session_id": "kimi-pool"})
            )
        }]),
    );

    // Constrain server2's Tokio blocking pool so repeated cancellations under contention would
    // exhaust it if each queued wait stranded a blocking File::lock worker.
    let mut cmd2 = fleet2.command("codex");
    cmd2.env("HOME", &fleet1.root)
        .env("LOCALAPPDATA", &fleet1.root)
        .env("PROXENOS_TEST_HOST_LOCK_MARKERS", "1")
        .env("PROXENOS_TEST_MAX_BLOCKING_THREADS", "4");
    let mut server2 = Server::start_command(cmd2);
    server2.initialize("2025-11-25");
    let warm2 = call(&mut server2, "antigravity", json!({"prompt": "warmup2"}));
    assert_eq!(warm2["observed"]["state"], "finished", "{warm2}");
    fleet2.assert_steps_remaining("agy", 0);

    let mut server1 = server_with_host_lock_markers(&fleet1, "claude");
    let warm1 = call(&mut server1, "antigravity", json!({"prompt": "warmup1"}));
    assert_eq!(warm1["observed"]["state"], "finished", "{warm1}");

    let holder_bg = server1.call(1, "antigravity", json!({"prompt": "holder", "wait": false}));
    assert_ne!(holder_bg["result"]["isError"], true, "{holder_bg}");
    wait_until_path(&lock_1_ready, "holder agy stub did not start");

    // Repeated cross-process cancellations under contention must not strand blocking workers.
    for round in 1..=8 {
        let base_id = 100 + round as i64 * 10;
        let queued_cross = server2.call(
            base_id,
            "antigravity",
            json!({"prompt": format!("queued cross cancel {round}"), "wait": false}),
        );
        let h_cross = serde_json::from_str::<Value>(text(&queued_cross)).unwrap()["handle"]
            .as_str()
            .unwrap()
            .to_owned();
        server2.wait_for_stderr_count("proxenos test host lock: waiting for file lock", round);

        let cancelled_cross = server2.call(base_id + 1, "cancel", json!({"handle": h_cross}));
        let cancel_body: Value = serde_json::from_str(text(&cancelled_cross)).unwrap();
        assert_eq!(cancel_body["state"], "running", "{cancel_body}");
        assert_eq!(cancel_body["cancel_requested"], true, "{cancel_body}");

        let awaited_cross = server2.call(
            base_id + 2,
            "await",
            json!({"handles": [h_cross], "condition": "all"}),
        );
        let await_body: Value = serde_json::from_str(text(&awaited_cross)).unwrap();
        assert_eq!(
            await_body["results"][0]["state"], "cancelled",
            "{await_body}"
        );
        let r_cross = &await_body["results"][0]["result"];
        assert_observed_failure(
            r_cross,
            "cancellation",
            "Waiting for another agy run on this host",
        );
        assert_eq!(r_cross["observed"]["attempts"], json!([]));
        assert!(r_cross["observed"]["passed"].is_null());
        assert!(
            r_cross["observed"]["queued_ms"].as_u64().is_some(),
            "{r_cross}"
        );
        let message = r_cross["observed"]["failure"]["message"].as_str().unwrap();
        let waited: f64 = message
            .split_once(" was cancelled. It had waited ")
            .and_then(|(_, rest)| rest.split_once(" s."))
            .map(|(seconds, _)| seconds.parse().unwrap())
            .unwrap_or_else(|| panic!("no wait in {message}"));
        let queued = r_cross["observed"]["queued_ms"].as_u64().unwrap() as f64 / 1000.0;
        assert!(
            (waited - queued).abs() <= 0.051,
            "{waited} vs {queued}: {r_cross}"
        );
        assert!(
            message.contains("share this lock, whichever client each one serves."),
            "{r_cross}"
        );
    }

    // Another provider still makes progress in the constrained blocking pool.
    let kimi = call(&mut server2, "kimi", json!({"prompt": "after cancels"}));
    assert_eq!(kimi["observed"]["state"], "finished", "{kimi}");
    assert_eq!(kimi["reported"]["content"], "pool healthy", "{kimi}");
    fleet2.assert_steps_remaining("kimi", 0);

    // Cross-process foreground call contending on antigravity.lock cancels and exits promptly on
    // EOF while server1 still holds the host lock.
    server2.start_call(290, "antigravity", json!({"prompt": "queued cross eof"}));
    server2.wait_for_stderr_count("proxenos test host lock: waiting for file lock", 9);
    let cross_eof_started = Instant::now();
    server2.close_input();
    let cross_eof: Value = serde_json::from_str(text(&server2.response(290))).unwrap();
    assert_observed_failure(
        &cross_eof,
        "cancellation",
        "Waiting for another agy run on this host",
    );
    assert_eq!(cross_eof["observed"]["attempts"], json!([]));
    assert!(cross_eof["observed"]["queued_ms"].as_u64().is_some());
    assert_eq!(
        delegated(&fleet2).len(),
        1,
        "cancelled cross-process calls must not start agy"
    );
    assert!(server2.wait_for_exit(EXIT_WAIT).0.success());
    assert!(
        cross_eof_started.elapsed() < Duration::from_secs(5),
        "cross-process queued EOF shutdown took {:?}",
        cross_eof_started.elapsed()
    );

    // In-process queued wait:false call cancelled via cancel tool.
    let queued_inproc = server1.call(
        40,
        "antigravity",
        json!({"prompt": "queued inproc cancel", "wait": false}),
    );
    let h_inproc = serde_json::from_str::<Value>(text(&queued_inproc)).unwrap()["handle"]
        .as_str()
        .unwrap()
        .to_owned();
    server1.wait_for_stderr_count("proxenos test host lock: waiting for in-process lock", 1);
    let cancel_inproc = server1.call(41, "cancel", json!({"handle": h_inproc}));
    let cancel_inproc_body: Value = serde_json::from_str(text(&cancel_inproc)).unwrap();
    assert_eq!(cancel_inproc_body["cancel_requested"], true);
    let awaited_inproc = server1.call(
        42,
        "await",
        json!({"handles": [h_inproc], "condition": "all"}),
    );
    let inproc_item = &serde_json::from_str::<Value>(text(&awaited_inproc)).unwrap()["results"][0];
    assert_eq!(inproc_item["state"], "cancelled", "{inproc_item}");
    assert_observed_failure(
        &inproc_item["result"],
        "cancellation",
        "Waiting for another agy run on this host",
    );
    assert_eq!(inproc_item["result"]["observed"]["attempts"], json!([]));
    assert!(
        inproc_item["result"]["observed"]["queued_ms"]
            .as_u64()
            .is_some(),
        "{inproc_item}"
    );

    // Queued foreground call cancelled on connection EOF without starting agy.
    server1.start_call(50, "antigravity", json!({"prompt": "queued fg eof"}));
    server1.wait_for_stderr_count("proxenos test host lock: waiting for in-process lock", 2);
    server1.close_input();
    let fg_cancelled: Value = serde_json::from_str(text(&server1.response(50))).unwrap();
    assert_observed_failure(
        &fg_cancelled,
        "cancellation",
        "Waiting for another agy run on this host",
    );
    assert_eq!(fg_cancelled["observed"]["attempts"], json!([]));
    assert!(
        fg_cancelled["observed"]["queued_ms"].as_u64().is_some(),
        "{fg_cancelled}"
    );

    assert!(server1.wait_for_exit(EXIT_WAIT).0.success());
    assert_eq!(delegated(&fleet1).len(), 2);
    fleet1.assert_steps_remaining("agy", 0);
}

#[cfg(unix)]
#[test]
fn antigravity_host_lock_held_by_reaper_until_child_exit_confirmed() {
    let fleet1 = Fleet::new(&["agy"]);
    let fleet2 = Fleet::new(&["agy"]);

    let spec = fleet1.root.join("eperm.spec");
    let lock_1 = fleet1.root.join("reap.lock");
    let lock_1_ready = fleet1.root.join("reap.lock.ready");
    let go_1 = fleet1.root.join("reap.go");
    let second_started = fleet2.root.join("second.started");

    let mut step1 = turn("reap-holder");
    step1["hold_file"] = json!(lock_1);
    step1["wait_for"] = json!(go_1);
    fleet1.script("agy", json!([turn("warmup1"), step1]));

    let mut step2 = turn("after-reap");
    step2["require_unlocked"] = json!(lock_1);
    step2["ready"] = json!(second_started);
    fleet2.script("agy", json!([turn("warmup2"), step2]));

    let mut cmd1 = fleet1.command("claude");
    cmd1.env("PROXENOS_TEST_KILL_GROUP_EPERM", &spec);
    let mut server1 = Server::start_command(cmd1);
    server1.initialize("2025-11-25");
    let mut server2 = shared_state_server(&fleet2, "codex", &fleet1.root);

    assert_eq!(
        call(&mut server1, "antigravity", json!({"prompt": "warmup1"}))["observed"]["state"],
        "finished"
    );
    assert_eq!(
        call(&mut server2, "antigravity", json!({"prompt": "warmup2"}))["observed"]["state"],
        "finished"
    );

    // Inject EPERM without delivering SIGTERM/SIGKILL across stop(), reap(), and Child::drop so
    // server1's call returns immediately while its stub remains alive and proxenos-reap waits.
    fs::write(&spec, "fail:3").unwrap();
    let started1 = server1.call(1, "antigravity", json!({"prompt": "holder", "wait": false}));
    let handle1 = serde_json::from_str::<Value>(text(&started1)).unwrap()["handle"]
        .as_str()
        .unwrap()
        .to_owned();
    wait_until_path(&lock_1_ready, "reaper-test agy stub did not start");

    let _ = server1.call(2, "cancel", json!({"handle": handle1}));
    let awaited1 = server1.call(
        3,
        "await",
        json!({"handles": [handle1], "condition": "all"}),
    );
    let body1: Value = serde_json::from_str(text(&awaited1)).unwrap();
    assert_eq!(body1["results"][0]["state"], "failed", "{body1}");
    assert_observed_failure(&body1["results"][0]["result"], "unknown", "os error 1");

    let host_lock = state_dir_for(&fleet1).join("antigravity.lock");
    assert!(
        !is_lock_free(&host_lock),
        "host lock must remain held by reaper while child exit is unconfirmed"
    );

    // A second server stays queued until the first child actually exits and is reaped.
    let started2 = server2.call(
        10,
        "antigravity",
        json!({"prompt": "queued behind reaper", "wait": false}),
    );
    let handle2 = serde_json::from_str::<Value>(text(&started2)).unwrap()["handle"]
        .as_str()
        .unwrap()
        .to_owned();
    server2.wait_for_stderr("proxenos test host lock: waiting for file lock");
    assert!(!second_started.exists());
    assert_eq!(delegated(&fleet2).len(), 1);

    fs::write(&go_1, []).unwrap();
    let awaited2 = server2.call(
        11,
        "await",
        json!({"handles": [handle2], "condition": "all"}),
    );
    let body2: Value = serde_json::from_str(text(&awaited2)).unwrap();
    assert_eq!(body2["results"][0]["state"], "finished", "{body2}");
    assert_eq!(
        body2["results"][0]["result"]["reported"]["content"],
        "after-reap"
    );
    assert!(second_started.exists());
    assert!(is_lock_free(&host_lock));

    fleet1.assert_steps_remaining("agy", 0);
    fleet2.assert_steps_remaining("agy", 0);
    assert!(server2.finish().0.success());
    assert!(server1.finish().0.success());
}

#[test]
fn antigravity_serializes_in_process_when_state_dir_is_unconfigured() {
    serializes_in_process_and_names_the_stage_of_a_queued_timeout(false);
}

/// A call queued behind another call in the same server times out before it reaches the lock
/// file, so it says so, even though a durable state directory would let other servers share the
/// file lock (#229).
#[test]
fn antigravity_queued_timeout_at_the_in_process_stage_does_not_claim_the_shared_lock() {
    serializes_in_process_and_names_the_stage_of_a_queued_timeout(true);
}

fn serializes_in_process_and_names_the_stage_of_a_queued_timeout(durable_state: bool) {
    let fleet = Fleet::new(&["agy"]);
    let lock_a = fleet.root.join("unconf-a.lock");
    let lock_a_ready = fleet.root.join("unconf-a.lock.ready");
    let go_a = fleet.root.join("unconf-a.go");
    let second_started = fleet.root.join("unconf-b.started");

    let mut step_a = turn("unconf-a");
    step_a["hold_file"] = json!(lock_a);
    step_a["wait_for"] = json!(go_a);
    let mut step_b = turn("unconf-b");
    step_b["require_unlocked"] = json!(lock_a);
    step_b["ready"] = json!(second_started);
    fleet.script("agy", json!([step_a, step_b]));

    let mut command = fleet.command("claude");
    command.env("PROXENOS_TEST_HOST_LOCK_MARKERS", "1");
    if !durable_state {
        command
            .env("HOME", "relative-home")
            .env("XDG_STATE_HOME", "relative-state")
            .env("LOCALAPPDATA", "relative-local");
    }
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");

    let ha = serde_json::from_str::<Value>(text(&server.call(
        1,
        "antigravity",
        json!({"prompt": "unconf a", "wait": false}),
    )))
    .unwrap()["handle"]
        .as_str()
        .unwrap()
        .to_owned();
    wait_until_path(&lock_a_ready, "first agy stub did not start");
    let in_process_only = "antigravity host lock unavailable because no durable state directory is configured; serializing within this process only.";
    if !durable_state {
        server.wait_for_stderr(in_process_only);
    }

    let hb = serde_json::from_str::<Value>(text(&server.call(
        2,
        "antigravity",
        json!({"prompt": "unconf b", "wait": false}),
    )))
    .unwrap()["handle"]
        .as_str()
        .unwrap()
        .to_owned();
    server.wait_for_stderr("proxenos test host lock: waiting for in-process lock");
    assert!(!second_started.exists());
    assert_eq!(delegated(&fleet).len(), 1);

    // A call that gives up while queued behind this server's own call does not claim a lock
    // shared with other servers, with or without a durable state directory.
    let timed = call(
        &mut server,
        "antigravity",
        json!({"prompt": "unconf c", "timeout_ms": 600}),
    );
    assert_observed_failure(
        &timed,
        "timeout",
        "Waiting for another agy run on this host",
    );
    // The timed call itself queued behind this server's first call, like the second one.
    server.wait_for_stderr_count("proxenos test host lock: waiting for in-process lock", 2);
    assert!(
        timed["observed"]["failure"]["message"]
            .as_str()
            .unwrap()
            .contains("It had not reached any lock shared with other servers."),
        "{timed}"
    );
    // The holder is this server's first call, and the second call is still waiting (#211).
    let pid = server.pid();
    assert_eq!(timed["observed"]["queue_holder"]["pid"], pid, "{timed}");
    assert_eq!(timed["observed"]["queue_holder"]["client"], "claude");
    assert_eq!(timed["observed"]["queue_waiting_here"], 1, "{timed}");
    assert!(
        timed["observed"]["failure"]["message"]
            .as_str()
            .unwrap()
            .ends_with(&format!(
                " This server last observed the lock held by process {pid}, a Proxenos server for claude, which took it {} s ago; that observation is not verified. Other calls in this server waiting too: 1.",
                holder_age(&timed)
            )),
        "{timed}"
    );
    assert_eq!(delegated(&fleet).len(), 1);

    fs::write(&go_a, []).unwrap();
    let awaited = server.call(3, "await", json!({"handles": [ha, hb], "condition": "all"}));
    let body: Value = serde_json::from_str(text(&awaited)).unwrap();
    assert_eq!(body["results"][0]["state"], "finished", "{body}");
    assert_eq!(body["results"][1]["state"], "finished", "{body}");
    assert_eq!(
        body["results"][0]["result"]["reported"]["content"],
        "unconf-a"
    );
    assert_eq!(
        body["results"][1]["result"]["reported"]["content"],
        "unconf-b"
    );
    assert!(second_started.exists());
    fleet.assert_steps_remaining("agy", 0);
    assert!(server.finish().0.success());
    // With a durable state directory the first call took the shared lock file.
    assert_eq!(
        server.stderr().contains(in_process_only),
        !durable_state,
        "{}",
        server.stderr()
    );
}

#[test]
fn antigravity_captures_git_after_before_releasing_host_lock() {
    let git = env::split_paths(&env::var_os("PATH").unwrap())
        .filter(|p| p.is_absolute())
        .map(|p| p.join(format!("git{}", env::consts::EXE_SUFFIX)))
        .find(|p| p.is_file())
        .expect("Git is required for git.after lock test");

    let fleet1 = Fleet::new(&["agy"]);
    let fleet2 = Fleet::new(&["agy"]);
    let repo = fleet1.root.join("repo");
    fs::create_dir(&repo).unwrap();
    let run_git = |args: &[&str]| {
        let _spawning = spawning();
        let mut cmd = Command::new(&git);
        for (key, _) in env::vars_os() {
            if key
                .to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("GIT_")
            {
                cmd.env_remove(key);
            }
        }
        let out = cmd
            .current_dir(&repo)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", fleet1.root.join("empty-config"))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{:?}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(&["init", "-q", "--template="]);
    fs::write(repo.join("tracked.txt"), "base\n").unwrap();
    run_git(&["add", "tracked.txt"]);
    run_git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
        "commit",
        "-qm",
        "init",
    ]);

    let lock_1 = fleet1.root.join("git.lock");
    let go_1 = fleet1.root.join("git.go");
    let from_first = repo.join("from-first.txt");
    let from_second = repo.join("from-second.txt");

    let mut step1 = turn("git-first");
    step1["hold_file"] = json!(lock_1);
    step1["ready"] = json!(from_first);
    step1["wait_for"] = json!(go_1);
    fleet1.script("agy", json!([step1]));

    let mut step2 = turn("git-second");
    step2["require_unlocked"] = json!(lock_1);
    step2["ready"] = json!(from_second);
    fleet2.script("agy", json!([step2]));

    let git_after_gate = fleet1.root.join("git-after-gate");
    fs::create_dir(&git_after_gate).unwrap();
    let start_git_server = |fleet: &Fleet, client: &str, gate: Option<&Path>| {
        let mut cmd = fleet.command(client);
        let path =
            env::join_paths([fleet.root.join("bin"), git.parent().unwrap().to_owned()]).unwrap();
        cmd.env("PATH", path)
            .env("HOME", &fleet1.root)
            .env("LOCALAPPDATA", &fleet1.root)
            .env("PROXENOS_TEST_HOST_LOCK_MARKERS", "1");
        if let Some(gate_dir) = gate {
            cmd.env("PROXENOS_TEST_GIT_AFTER_GATE", gate_dir);
        }
        let mut server = Server::start_command(cmd);
        server.initialize("2025-11-25");
        server
    };
    let mut server1 = start_git_server(&fleet1, "claude", Some(&git_after_gate));
    let mut server2 = start_git_server(&fleet2, "codex", None);

    server1.start_call(1, "antigravity", json!({"prompt": "first", "cwd": repo}));
    wait_until_path(&from_first, "first git agy stub did not write repo file");

    let started2 = server2.call(
        2,
        "antigravity",
        json!({"prompt": "second", "cwd": repo, "wait": false}),
    );
    let handle2 = serde_json::from_str::<Value>(text(&started2)).unwrap()["handle"]
        .as_str()
        .unwrap()
        .to_owned();
    server2.wait_for_stderr("proxenos test host lock: waiting for file lock");

    let host_lock = state_dir_for(&fleet1).join("antigravity.lock");
    fs::write(&go_1, []).unwrap();
    // Pause right after the first child exits and before `git.after` runs so we deterministically
    // verify the per-host lock stays held across `git.after` rather than relying on timing luck.
    wait_until_path(
        &git_after_gate.join("entered"),
        "git.after gate not reached",
    );
    std::thread::sleep(Duration::from_millis(150));
    assert!(
        !is_lock_free(&host_lock),
        "host lock must remain held until git.after completes"
    );
    assert!(
        !from_second.exists(),
        "second agy turn must not start before first turn's git.after completes"
    );
    fs::write(git_after_gate.join("go"), []).unwrap();

    let r1: Value = serde_json::from_str(text(&server1.response(1))).unwrap();
    assert_eq!(r1["observed"]["state"], "finished", "{r1}");
    let awaited2 = server2.call(
        3,
        "await",
        json!({"handles": [handle2], "condition": "all"}),
    );
    let body2: Value = serde_json::from_str(text(&awaited2)).unwrap();
    assert_eq!(body2["results"][0]["state"], "finished", "{body2}");
    let r2 = &body2["results"][0]["result"];

    assert_eq!(
        r1["observed"]["git"]["after"]["untracked"],
        json!(["from-first.txt"]),
        "first turn's git.after must not include the queued second turn's edits: {r1}"
    );
    assert_eq!(
        r2["observed"]["git"]["before"]["untracked"],
        json!(["from-first.txt"]),
        "second turn's git.before should observe first turn's edits: {r2}"
    );
    assert_eq!(
        r2["observed"]["git"]["after"]["untracked"],
        json!(["from-first.txt", "from-second.txt"]),
        "{r2}"
    );
    assert!(is_lock_free(&host_lock));

    fleet1.assert_steps_remaining("agy", 0);
    fleet2.assert_steps_remaining("agy", 0);
    assert!(server2.finish().0.success());
    assert!(server1.finish().0.success());
}

/// The holder record is advice (#211): one that cannot be opened leaves the call to run exactly
/// as it would without it, and the lock beside it still works.
#[test]
fn antigravity_runs_when_the_holder_record_cannot_be_opened() {
    let fleet = Fleet::new(&["agy"]);
    fleet.script("agy", json!([turn("no record")]));
    let state_dir = state_dir_for(&fleet);
    fs::create_dir_all(state_dir.join("antigravity.holder")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut server = fleet.server("claude");
    let done = call(&mut server, "antigravity", json!({"prompt": "no record"}));
    assert_eq!(done["observed"]["state"], "finished", "{done}");
    assert_eq!(done["reported"]["content"], "no record", "{done}");
    assert!(done["observed"].get("queue_holder").is_none(), "{done}");
    assert!(state_dir.join("antigravity.lock").is_file());
    assert!(state_dir.join("antigravity.holder").is_dir());
    fleet.assert_steps_remaining("agy", 0);
    assert!(server.finish().0.success());
}

/// A holder record that another name also links to is refused, so writing the record never
/// truncates that other file, and the call runs as it would without a record (#211).
#[test]
fn antigravity_never_writes_through_a_hard_linked_holder_record() {
    let fleet = Fleet::new(&["agy"]);
    fleet.script("agy", json!([turn("linked record")]));
    let state_dir = state_dir_for(&fleet);
    fs::create_dir_all(&state_dir).unwrap();
    let other = state_dir.join("other-data");
    fs::write(&other, "keep me").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&other, fs::Permissions::from_mode(0o600)).unwrap();
    }
    fs::hard_link(&other, state_dir.join("antigravity.holder")).unwrap();
    let mut server = fleet.server("claude");
    let done = call(
        &mut server,
        "antigravity",
        json!({"prompt": "linked record"}),
    );
    assert_eq!(done["observed"]["state"], "finished", "{done}");
    assert_eq!(done["reported"]["content"], "linked record", "{done}");
    assert_eq!(fs::read_to_string(&other).unwrap(), "keep me");
    fleet.assert_steps_remaining("agy", 0);
    assert!(server.finish().0.success());
}

#[test]
fn antigravity_host_lock_fails_closed_on_unsafe_state_dir_or_lock_path() {
    let fleet = Fleet::new(&["agy"]);
    fleet.script("agy", json!([turn("recovered")]));
    let mut server = fleet.server("claude");

    let state_dir = state_dir_for(&fleet);
    let state_dir_text = state_dir.to_string_lossy().into_owned();
    let assert_refused = |server: &mut Server, prompt: &str| {
        let refused = call(server, "antigravity", json!({"prompt": prompt}));
        assert_observed_failure(&refused, "launch", "host lock");
        let message = refused["observed"]["failure"]["message"].as_str().unwrap();
        assert!(
            !message.contains(&state_dir_text),
            "MCP failure diagnostic must stay path-free: {refused}"
        );
        // A lock that could not be opened is not a wait: no queue time is claimed.
        assert!(!message.contains("It had waited"), "{refused}");
        assert_eq!(refused["observed"]["attempts"], json!([]));
        assert!(refused["observed"]["queued_ms"].as_u64().is_some());
        assert!(delegated(&fleet).is_empty());
        fleet.assert_steps_remaining("agy", 1);
    };

    fs::create_dir_all(state_dir.parent().unwrap()).unwrap();
    fs::write(&state_dir, "not a directory").unwrap();
    assert_refused(&mut server, "state dir is file");
    fs::remove_file(&state_dir).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let real_target = fleet.root.join("real-state-target");
        fs::create_dir(&real_target).unwrap();
        fs::set_permissions(&real_target, fs::Permissions::from_mode(0o700)).unwrap();
        symlink(&real_target, &state_dir).unwrap();
        assert_refused(&mut server, "state dir is symlink");
        fs::remove_file(&state_dir).unwrap();

        fs::create_dir(&state_dir).unwrap();
        fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert_refused(&mut server, "state dir has loose permissions");
        fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[cfg(windows)]
    {
        let real_target = fleet.root.join("real-state-target");
        fs::create_dir(&real_target).unwrap();
        let status = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&state_dir)
            .arg(&real_target)
            .status()
            .expect("cmd mklink /J runs");
        assert!(status.success(), "mklink /J failed: {status}");
        assert_refused(&mut server, "state dir is junction");
        fs::remove_dir(&state_dir).unwrap();
        fs::create_dir(&state_dir).unwrap();
    }

    let lock_path = state_dir.join("antigravity.lock");
    fs::create_dir(&lock_path).unwrap();
    assert_refused(&mut server, "lock path is dir");
    fs::remove_dir(&lock_path).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let decoy = fleet.root.join("lock-decoy");
        fs::write(&decoy, "decoy").unwrap();
        symlink(&decoy, &lock_path).unwrap();
        assert_refused(&mut server, "lock path is symlink");
        fs::remove_file(&lock_path).unwrap();

        let fifo_status = Command::new("mkfifo")
            .arg(&lock_path)
            .status()
            .expect("mkfifo runs");
        assert!(fifo_status.success(), "mkfifo failed: {fifo_status}");
        assert_refused(&mut server, "lock path is fifo");
        fs::remove_file(&lock_path).unwrap();

        fs::write(&lock_path, "").unwrap();
        fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_refused(&mut server, "lock path has loose permissions");
        fs::remove_file(&lock_path).unwrap();
    }

    #[cfg(windows)]
    {
        let decoy = fleet.root.join("lock-decoy");
        fs::write(&decoy, "decoy").unwrap();
        if std::os::windows::fs::symlink_file(&decoy, &lock_path).is_ok() {
            assert_refused(&mut server, "lock path is symlink");
            fs::remove_file(&lock_path).unwrap();
        }
    }

    let ok = call(&mut server, "antigravity", json!({"prompt": "recovered"}));
    assert_eq!(ok["observed"]["state"], "finished", "{ok}");
    assert_eq!(ok["reported"]["content"], "recovered");
    fleet.assert_steps_remaining("agy", 0);
    assert!(server.finish().0.success());
}

#[test]
fn antigravity_host_lock_errors_do_not_block_or_starve_pool_when_stderr_is_full() {
    let fleet = Fleet::new(&["agy", "kimi"]);
    fleet.script("agy", json!([turn("warmup")]));
    fleet.script(
        "kimi",
        json!([{
            "stdout": format!(
                "{}\n{}\n",
                json!({"role": "assistant", "content": "still responsive"}),
                json!({"role": "meta", "type": "session.resume_hint", "session_id": "kimi-stderr"})
            )
        }]),
    );

    let (stderr_read, mut stderr_fill, child_stderr) = {
        let _spawning = spawning();
        let (read, write) = std::io::pipe().unwrap();
        let child = write.try_clone().unwrap();
        (read, write, child)
    };

    let mut cmd = fleet.command("claude");
    cmd.env("PROXENOS_TEST_MAX_BLOCKING_THREADS", "4")
        .stderr(Stdio::from(child_stderr));
    let mut server = Server::start_command(cmd);
    server.initialize("2025-11-25");

    // Warm up discovery and Git lookup before filling stderr and obstructing state_dir, so the
    // short-timeout failing calls below exercise only host-lock acquisition and diagnostic logging.
    let warm = call(&mut server, "antigravity", json!({"prompt": "warmup"}));
    assert_eq!(warm["observed"]["state"], "finished", "{warm}");
    fleet.assert_steps_remaining("agy", 0);

    let state_dir = state_dir_for(&fleet);
    fs::remove_dir_all(&state_dir).unwrap();
    fs::write(&state_dir, "obstructed state dir").unwrap();

    // Fill the shared stderr pipe until writes block so every subsequent diagnostic experiences
    // kernel pipe backpressure.
    let chunks = Arc::new(AtomicUsize::new(0));
    let chunks_written = Arc::clone(&chunks);
    let filler = std::thread::spawn(move || {
        // Use a small chunk so Windows's 4 KiB default anonymous pipe buffer accepts multiple
        // writes before blocking on saturation.
        let buf = [b'x'; 256];
        while stderr_fill.write_all(&buf).is_ok() {
            chunks_written.fetch_add(1, Ordering::Relaxed);
        }
    });
    let fill_deadline = Instant::now() + WAIT;
    let mut last = 0;
    let mut stable_ticks = 0;
    while Instant::now() < fill_deadline {
        std::thread::sleep(Duration::from_millis(20));
        let current = chunks.load(Ordering::Relaxed);
        if current > 0 && current == last {
            stable_ticks += 1;
            if stable_ticks >= 5 {
                break;
            }
        } else {
            last = current;
            stable_ticks = 0;
        }
    }
    assert!(
        chunks.load(Ordering::Relaxed) > 0 && stable_ticks >= 5,
        "failed to saturate stderr pipe buffer"
    );

    // Issue more failing calls than both the 4-thread blocking pool and the 64-entry diagnostic
    // queue, each with a short timeout (< 500 ms) so blocking on stderr would turn `launch` into
    // `timeout` or exhaust Tokio's blocking pool.
    for round in 1..=70 {
        let refused = call(
            &mut server,
            "antigravity",
            json!({"prompt": format!("blocked stderr {round}"), "timeout_ms": 400}),
        );
        assert_observed_failure(&refused, "launch", "host lock");
        assert_eq!(refused["observed"]["attempts"], json!([]));
    }

    // Another provider still completes cleanly inside the 4-thread blocking pool.
    let kimi = call(&mut server, "kimi", json!({"prompt": "pool still healthy"}));
    assert_eq!(kimi["observed"]["state"], "finished", "{kimi}");
    assert_eq!(kimi["reported"]["content"], "still responsive", "{kimi}");
    fleet.assert_steps_remaining("kimi", 0);

    // Server shuts down cleanly on EOF even while stderr remains unread and full.
    let shutdown_started = Instant::now();
    assert!(server.finish().0.success());
    assert!(
        shutdown_started.elapsed() < Duration::from_secs(5),
        "server shutdown stalled on full stderr: {:?}",
        shutdown_started.elapsed()
    );

    drop(stderr_read);
    filler.join().unwrap();
}

#[cfg(windows)]
#[test]
fn antigravity_windows_host_lock_opens_relative_to_verified_dir_handle() {
    let fleet = Fleet::new(&["agy"]);
    fleet.script("agy", json!([turn("handle-relative")]));

    let ancestor_a = fleet.root.join("ancestor-a");
    let ancestor_b = fleet.root.join("ancestor-b");
    fs::create_dir_all(ancestor_a.join("proxenos")).unwrap();
    fs::create_dir_all(ancestor_b.join("proxenos")).unwrap();

    let localappdata_link = fleet.root.join("localappdata-link");
    let mk_junction = |target: &Path| {
        let status = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&localappdata_link)
            .arg(target)
            .status()
            .expect("cmd mklink /J runs");
        assert!(status.success(), "mklink /J failed: {status}");
    };
    mk_junction(&ancestor_a);

    let gate = fleet.root.join("dir-verify-gate");
    fs::create_dir(&gate).unwrap();

    let mut cmd = fleet.command("claude");
    cmd.env("LOCALAPPDATA", &localappdata_link)
        .env("PROXENOS_TEST_HOST_LOCK_AFTER_DIR_VERIFY", &gate);
    let mut server = Server::start_command(cmd);
    server.initialize("2025-11-25");

    server.start_call(1, "antigravity", json!({"prompt": "retarget race"}));
    wait_until_path(&gate.join("verified"), "dir verify gate not reached");

    // Retarget the ancestor junction between verifying `dir_handle` and opening `antigravity.lock`.
    fs::remove_dir(&localappdata_link).unwrap();
    mk_junction(&ancestor_b);
    fs::write(gate.join("go"), []).unwrap();

    let reply: Value = serde_json::from_str(text(&server.response(1))).unwrap();
    assert_eq!(reply["observed"]["state"], "finished", "{reply}");
    assert_eq!(reply["reported"]["content"], "handle-relative");
    assert!(
        ancestor_a
            .join("proxenos")
            .join("antigravity.lock")
            .is_file(),
        "lock must be opened inside the originally verified directory handle"
    );
    assert!(
        !ancestor_b
            .join("proxenos")
            .join("antigravity.lock")
            .exists(),
        "lock must not follow a retargeted ancestor junction"
    );
    fleet.assert_steps_remaining("agy", 0);
    assert!(server.finish().0.success());
}
