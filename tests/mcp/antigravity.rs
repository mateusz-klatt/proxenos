use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::common::{EXIT_WAIT, Server, WAIT, text};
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
            "Advise the caller and leave the workspace as you found it.\n\nUse the marked edge.\n\n/settings\nmeasure the fold"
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
    fleet.script("agy", json!([
        {"stdout": PRINT_TIMEOUT, "code":1},
        {"stdout":failed_json(quota), "code":1},
        {"stdout":failed_json("Authentication required"), "code":1},
        {"stdout":failed_json("Invalid model selection"), "code":1},
        {"stdout":failed_json(""), "code":1},
        {"stdout":r#"{"status":"SUCCESS","response":""}"#, "stderr":denial},
        {"stdout":r#"{"status":"SUCCESS","response":"  "}"#},
        {"stdout":"terminal noise {with braces}\n{\"status\":\"SUCCESS\",\"response\":\"quota exceeded\",\"conversation_id\":\"paper-crane\"}\n{}", "stderr":"authentication required"},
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
            {"stdout": PRINT_TIMEOUT, "stderr": SIGN_IN_PROMPT, "code": 1},
            {"stderr": quota_stderr, "code": 1}
        ]),
    );
    let mut server = fleet.server("claude");

    for _ in 0..5 {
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

fn shared_state_server(fleet: &Fleet, client: &str, shared_root: &Path) -> Server {
    let mut command = fleet.command(client);
    command
        .env("HOME", shared_root)
        .env("LOCALAPPDATA", shared_root);
    let mut server = Server::start_command(command);
    server.initialize("2025-11-25");
    server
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

    let mut server1 = fleet1.server("claude");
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

    // Background antigravity on a second Proxenos process returns its handle immediately and queues.
    let started_bg = server2.call(2, "antigravity", json!({"prompt": "second", "wait": false}));
    assert_ne!(started_bg["result"]["isError"], true, "{started_bg}");
    let bg_body: Value = serde_json::from_str(text(&started_bg)).unwrap();
    assert_eq!(bg_body["state"], "running", "{bg_body}");
    let handle2 = bg_body["handle"].as_str().unwrap().to_owned();

    // Discovery --version probe runs even while another Proxenos process holds the host lock.
    let until = Instant::now() + WAIT;
    while !fleet2
        .records()
        .iter()
        .any(|r| r["cli"] == "agy" && r["args"] == json!(["--version"]))
    {
        assert!(Instant::now() < until, "second server never probed agy");
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(250));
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
    assert!(second_started.exists());
    assert_eq!(delegated(&fleet2).len(), 1);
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
    std::thread::sleep(Duration::from_millis(250));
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
        rb["observed"]["queued_ms"].as_u64().unwrap() >= 200,
        "expected queued_ms >= 200 for in-process queued run: {rb}"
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
    // spends its budget waiting on the host lock rather than the --version probe.
    let mut server2 = shared_state_server(&fleet2, "codex", &fleet1.root);
    let warm = call(&mut server2, "antigravity", json!({"prompt": "warmup"}));
    assert_eq!(warm["observed"]["state"], "finished", "{warm}");
    fleet2.assert_steps_remaining("agy", 0);

    let mut server1 = fleet1.server("claude");
    server1.start_call(1, "antigravity", json!({"prompt": "holder"}));
    wait_until_path(&lock_1_ready, "holder agy stub did not start");

    let fg_timed = call(
        &mut server2,
        "antigravity",
        json!({"prompt": "fg queued timeout", "timeout_ms": 400}),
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
        fg_timed["observed"]["queued_ms"].as_u64().unwrap() >= 250,
        "{fg_timed}"
    );

    let bg_started = server2.call(
        20,
        "antigravity",
        json!({"prompt": "bg queued timeout", "wait": false, "timeout_ms": 400}),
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
    assert!(
        bg_timed["observed"]["queued_ms"].as_u64().unwrap() >= 250,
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
    let fleet2 = Fleet::new(&["agy"]);

    let lock_1_ready = fleet1.root.join("holder.lock.ready");
    let go_1 = fleet1.root.join("holder.go");
    let mut step1 = turn("holder");
    step1["hold_file"] = json!(fleet1.root.join("holder.lock"));
    step1["wait_for"] = json!(go_1);
    fleet1.script("agy", json!([turn("warmup1"), step1]));
    fleet2.script("agy", json!([turn("warmup2")]));

    let mut server2 = shared_state_server(&fleet2, "codex", &fleet1.root);
    let warm2 = call(&mut server2, "antigravity", json!({"prompt": "warmup2"}));
    assert_eq!(warm2["observed"]["state"], "finished", "{warm2}");
    fleet2.assert_steps_remaining("agy", 0);

    let mut server1 = fleet1.server("claude");
    let warm1 = call(&mut server1, "antigravity", json!({"prompt": "warmup1"}));
    assert_eq!(warm1["observed"]["state"], "finished", "{warm1}");

    let holder_bg = server1.call(1, "antigravity", json!({"prompt": "holder", "wait": false}));
    assert_ne!(holder_bg["result"]["isError"], true, "{holder_bg}");
    wait_until_path(&lock_1_ready, "holder agy stub did not start");

    // Cross-process background call queued on antigravity.lock is cancelled without starting agy.
    let queued_cross = server2.call(
        30,
        "antigravity",
        json!({"prompt": "queued cross cancel", "wait": false}),
    );
    let h_cross = serde_json::from_str::<Value>(text(&queued_cross)).unwrap()["handle"]
        .as_str()
        .unwrap()
        .to_owned();
    std::thread::sleep(Duration::from_millis(150));

    let cancelled_cross = server2.call(31, "cancel", json!({"handle": h_cross}));
    let cancel_body: Value = serde_json::from_str(text(&cancelled_cross)).unwrap();
    assert_eq!(cancel_body["state"], "running", "{cancel_body}");
    assert_eq!(cancel_body["cancel_requested"], true, "{cancel_body}");

    let awaited_cross = server2.call(
        32,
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
    assert_eq!(
        delegated(&fleet2).len(),
        1,
        "cancelled cross-process call must not start agy"
    );

    // Server2 shuts down cleanly even while server1 still holds the host lock.
    assert!(server2.finish().0.success());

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
    std::thread::sleep(Duration::from_millis(150));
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
    std::thread::sleep(Duration::from_millis(150));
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

#[test]
fn antigravity_host_lock_fails_closed_on_unsafe_state_dir_or_lock_path() {
    let fleet = Fleet::new(&["agy"]);
    fleet.script("agy", json!([turn("recovered")]));
    let mut server = fleet.server("claude");

    let state_dir = state_dir_for(&fleet);
    fs::create_dir_all(state_dir.parent().unwrap()).unwrap();
    fs::write(&state_dir, "not a directory").unwrap();

    let bad_dir = call(
        &mut server,
        "antigravity",
        json!({"prompt": "bad state dir"}),
    );
    assert_observed_failure(&bad_dir, "launch", "host lock");
    assert_eq!(bad_dir["observed"]["attempts"], json!([]));
    assert!(bad_dir["observed"]["queued_ms"].as_u64().is_some());
    assert!(delegated(&fleet).is_empty());
    fleet.assert_steps_remaining("agy", 1);

    fs::remove_file(&state_dir).unwrap();
    fs::create_dir(&state_dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let lock_path = state_dir.join("antigravity.lock");
    fs::create_dir(&lock_path).unwrap();

    let bad_lock = call(
        &mut server,
        "antigravity",
        json!({"prompt": "bad lock path"}),
    );
    assert_observed_failure(&bad_lock, "launch", "host lock");
    assert_eq!(bad_lock["observed"]["attempts"], json!([]));
    assert!(bad_lock["observed"]["queued_ms"].as_u64().is_some());
    assert!(delegated(&fleet).is_empty());
    fleet.assert_steps_remaining("agy", 1);

    fs::remove_dir(&lock_path).unwrap();
    let ok = call(&mut server, "antigravity", json!({"prompt": "recovered"}));
    assert_eq!(ok["observed"]["state"], "finished", "{ok}");
    assert_eq!(ok["reported"]["content"], "recovered");
    fleet.assert_steps_remaining("agy", 0);
}
