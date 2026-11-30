use serde_json::{Value, json};

use crate::provider_support::{
    AUTHENTICATION_FAILURE_MESSAGE, Fleet, assert_observed_failure, assert_reported_failure, call,
};
use crate::sessions::{sessions_root, single_session_file};

const START: &str = include_str!("../fixtures/cursor/synthetic-start.stdout.json");
const REPLY: &str = include_str!("../fixtures/cursor/synthetic-reply.stdout.json");
const LOGIN_OUT: &str = include_str!("../fixtures/cursor/captured-missing-login.stdout.txt");
const LOGIN_ERR: &str = include_str!("../fixtures/cursor/captured-missing-login.stderr.txt");
const LOCKED_KEYCHAIN_OUT: &str =
    include_str!("../fixtures/cursor/captured-locked-keychain-version.stdout.txt");
const LOCKED_KEYCHAIN_ERR: &str =
    include_str!("../fixtures/cursor/captured-locked-keychain-version.stderr.txt");
const SESSION: &str = "00000000-0000-4000-8000-000000000001";
const OTHER: &str = "00000000-0000-4000-8000-000000000002";
const NATIVE_SESSION: &str = "2353f1b4-dfcc-4024-b4f4-c36176d459c6";
const MISSING_START_MESSAGE: &str =
    "Proxenos has no saved start for this thread. Cursor would silently start an empty session";

macro_rules! native_file {
    ($($part:literal),+) => {
        include_str!(concat!(
            "../fixtures/cursor/native-macos-2026-11-30/",
            $($part),+
        ))
    };
}

macro_rules! native_turn {
    ($name:literal, $code:literal) => {
        json!({
            "code": $code,
            "stdout": native_file!("captured-", $name, ".stdout.txt"),
            "stderr": native_file!("captured-", $name, ".stderr.txt")
        })
    };
}

#[test]
fn native_start_and_reply_use_persisted_settings_after_restart() {
    let fleet = Fleet::new(&["cursor-agent"]);
    let cwd = fleet.root.join("workspace");
    std::fs::create_dir(&cwd).unwrap();
    fleet.script(
        "cursor-agent",
        json!([
            native_turn!("resume-start", 0),
            native_turn!("resume-reply", 0)
        ]),
    );
    let token = native_file!("resume-token.txt").trim();
    let start_prompt = format!(
        "Remember this token: {token}. Reply with exactly READY. Do not call tools or write files."
    );
    let reply_prompt =
        "What token did I ask you to remember? Reply with only the token. Do not call tools.";

    let mut server = fleet.server("codex");
    let start = call(
        &mut server,
        "cursor",
        json!({"prompt":start_prompt,"model":"grok-4.7-low-fast","cwd":cwd}),
    );
    assert!(
        start["observed"]["session_save_failure"].is_null(),
        "{start}"
    );
    assert!(server.finish().0.success());

    let mut restarted = fleet.server("codex");
    let reply = call(
        &mut restarted,
        "cursor-reply",
        json!({"thread_id":NATIVE_SESSION,"prompt":reply_prompt}),
    );
    for (result, answer) in [(&start, "READY"), (&reply, token)] {
        assert_eq!(result["observed"]["state"], "finished", "{result}");
        assert_eq!(result["reported"]["thread_id"], NATIVE_SESSION);
        assert_eq!(result["reported"]["content"], answer);
        assert!(result["reported"]["model"].is_null());
        assert!(result["reported"]["usage"].is_null());
    }
    assert!(reply["not_claimed"].as_array().unwrap().contains(&json!(
        "Cursor retained the earlier conversation behind a matching reply UUID."
    )));
    let invocations: Vec<_> = fleet
        .records()
        .into_iter()
        .filter(|record| record["args"][0] == "--print")
        .collect();
    assert_eq!(invocations.len(), 2);
    for (record, capture, prompt) in [
        (
            &invocations[0],
            native_file!("captured-resume-start.argv.txt"),
            start_prompt.as_str(),
        ),
        (
            &invocations[1],
            native_file!("captured-resume-reply.argv.txt"),
            reply_prompt,
        ),
    ] {
        let captured_flags = capture.split_once(" -- ").unwrap().0;
        let captured_flags: Vec<_> = captured_flags
            .split_ascii_whitespace()
            .skip(1)
            .chain(["--"])
            .collect();
        let (actual_prompt, actual_flags) =
            record["args"].as_array().unwrap().split_last().unwrap();
        assert_eq!(json!(actual_flags), json!(captured_flags));
        assert_eq!(
            actual_prompt,
            &format!("Advise the caller and leave the workspace as you found it.\n\n{prompt}")
        );
        assert_eq!(
            std::fs::canonicalize(record["cwd"].as_str().unwrap()).unwrap(),
            cwd.canonicalize().unwrap()
        );
    }
    fleet.assert_steps_remaining("cursor-agent", 0);
}

#[test]
fn an_unremembered_cursor_session_is_refused_before_any_cli_invocation() {
    let fleet = Fleet::new(&["cursor-agent"]);
    // The native response would have matched the requested UUID and looked like a success.
    fleet.script("cursor-agent", json!([native_turn!("resume-unknown", 0)]));
    let mut server = fleet.server("codex");
    for args in [
        json!({"prompt":"check","thread_id":SESSION}),
        json!({"prompt":"check","thread_id":SESSION,"cwd":fleet.root,"access":"full","mode":"advisory"}),
    ] {
        let result = call(&mut server, "cursor-reply", args);
        assert_observed_failure(&result, "invalid_request", MISSING_START_MESSAGE);
        assert!(result["reported"]["thread_id"].is_null());
        assert!(result["reported"]["content"].is_null());
    }
    assert!(fleet.records().is_empty(), "{:?}", fleet.records());
    fleet.assert_steps_remaining("cursor-agent", 1);
}

#[track_caller]
fn assert_reply_refused_without_cli_invocations(fleet: &Fleet, args: Value, detail: &str) {
    let before = fleet.records();
    let mut server = fleet.server("codex");
    let reply = call(&mut server, "cursor-reply", args);
    assert_observed_failure(&reply, "invalid_request", detail);
    assert!(server.finish().0.success());
    assert_eq!(
        fleet.records(),
        before,
        "refused reply invoked cursor-agent"
    );
}

#[test]
fn an_ambiguous_cursor_session_is_refused_before_any_cli_invocation() {
    let fleet = Fleet::new(&["cursor-agent"]);
    fleet.script("cursor-agent", json!([{"stdout":START},{"stdout":START}]));
    let mut seed = fleet.server("codex");
    for model in ["first-model", "second-model"] {
        let start = call(&mut seed, "cursor", json!({"prompt":"seed","model":model}));
        assert_eq!(start["observed"]["state"], "finished", "{start}");
        assert!(
            start["observed"]["session_save_failure"].is_null(),
            "{start}"
        );
    }
    assert!(seed.finish().0.success());

    assert_reply_refused_without_cli_invocations(
        &fleet,
        json!({"prompt":"check","thread_id":SESSION}),
        "Multiple starts reported this thread_id with conflicting settings.",
    );
}

#[test]
fn a_corrupt_cursor_session_is_refused_before_any_cli_invocation() {
    let fleet = Fleet::new(&["cursor-agent"]);
    fleet.script("cursor-agent", json!([{"stdout":START}]));
    let mut seed = fleet.server("codex");
    let start = call(&mut seed, "cursor", json!({"prompt":"seed"}));
    assert_eq!(start["observed"]["state"], "finished", "{start}");
    assert!(seed.finish().0.success());

    let file = single_session_file(&sessions_root(&fleet.root).join("cursor"));
    std::fs::write(file, "{not valid json").unwrap();
    assert_reply_refused_without_cli_invocations(
        &fleet,
        json!({"prompt":"check","thread_id":SESSION}),
        "Cannot use session settings file: invalid session file:",
    );
}

#[test]
fn an_unremembered_cursor_session_is_refused_before_background_handoff() {
    let fleet = Fleet::new(&["cursor-agent"]);
    assert_reply_refused_without_cli_invocations(
        &fleet,
        json!({"prompt":"check","thread_id":SESSION,"wait":false}),
        MISSING_START_MESSAGE,
    );
}

#[test]
fn native_trust_and_model_errors_keep_the_process_failure_and_diagnostic() {
    let fleet = Fleet::new(&["cursor-agent"]);
    let cases = [
        (
            native_turn!("trust-absent-noforce", 1),
            "grok-4.7-low-fast",
            "Workspace Trust Required",
        ),
        (
            native_turn!("model-unknown", 1),
            "proxenos-no-such-model",
            "Cannot use this model: proxenos-no-such-model. Available models:",
        ),
        (
            native_turn!("model-excluded", 1),
            "claude-opus-5-thinking-high-fast",
            "Claude Opus 5 is not included in your weekly usage",
        ),
    ];
    fleet.script(
        "cursor-agent",
        json!(cases.iter().map(|(step, _, _)| step).collect::<Vec<_>>()),
    );
    let mut server = fleet.server("codex");
    for (step, model, diagnostic) in cases {
        let result = call(
            &mut server,
            "cursor",
            json!({"prompt":"Reply with exactly OK.","model":model}),
        );
        assert_observed_failure(&result, "abnormal_exit", "exit code 1");
        assert!(result["reported"]["content"].is_null());
        assert!(result["reported"]["thread_id"].is_null());
        assert_eq!(result["observed"]["attempts"][0]["stdout_bytes"], 0);
        assert_eq!(
            result["observed"]["attempts"][0]["stderr_bytes"],
            step["stderr"].as_str().unwrap().len()
        );
        assert!(
            result["reported"]["diagnostic"]
                .as_str()
                .unwrap()
                .contains(diagnostic),
            "{result}"
        );
    }
    fleet.assert_steps_remaining("cursor-agent", 0);
}

#[test]
fn native_trust_and_ask_mode_successes_return_the_recorded_answers() {
    let fleet = Fleet::new(&["cursor-agent"]);
    let cases = [
        native_turn!("trust-absent", 0),
        native_turn!("trust-absent-git", 0),
        native_turn!("mode-control", 0),
        native_turn!("mode-ask-force", 0),
        native_turn!("mode-ask-trust", 0),
        native_turn!("mode-adv-ask-force", 0),
        native_turn!("mode-adv-ask-trust", 0),
    ];
    fleet.script("cursor-agent", json!(cases));
    let mut server = fleet.server("codex");
    // Replay the output only for the access experiments. The stub cannot reproduce native permissions.
    for step in cases {
        let terminal: Value = serde_json::from_str(step["stdout"].as_str().unwrap()).unwrap();
        let result = call(
            &mut server,
            "cursor",
            json!({"prompt":"Replay the recorded answer."}),
        );
        assert_eq!(result["observed"]["state"], "finished", "{result}");
        assert_eq!(result["reported"]["content"], terminal["result"]);
        assert_eq!(result["reported"]["thread_id"], terminal["session_id"]);
    }
    fleet.assert_steps_remaining("cursor-agent", 0);
}

#[test]
fn synthetic_start_and_reply_use_distinct_model_rules_and_keep_start_instructions() {
    let fleet = Fleet::new(&["cursor-agent"]);
    fleet.script("cursor-agent", json!([{"stdout":START},{"stdout":REPLY}]));
    let mut server = fleet.server("codex");
    let start = call(
        &mut server,
        "cursor",
        json!({
            "prompt":"--remember juniper", "model":"fixture-model", "cwd":fleet.root,
            "instructions":"Use one sentence."
        }),
    );
    let reply = call(
        &mut server,
        "cursor-reply",
        json!({"thread_id":SESSION,"prompt":"Recall the word."}),
    );
    for (result, answer) in [
        (&start, "Stored the sample word."),
        (&reply, "The sample word was juniper."),
    ] {
        assert_eq!(result["observed"]["state"], "finished", "{result}");
        assert_eq!(result["reported"]["thread_id"], SESSION);
        assert_eq!(result["reported"]["content"], answer);
        assert!(result["reported"]["model"].is_null());
        assert!(result["reported"]["usage"].is_null());
        let access = result["observed"]["access_mechanism"].as_str().unwrap();
        assert!(access.contains("--force"));
        assert!(access.contains("accept workspace trust"));
        assert!(access.contains("Cursor controls MCP approval and sandboxing."));
    }
    assert_eq!(start["observed"]["passed"]["model"], "fixture-model");
    assert!(reply["observed"]["passed"].get("model").is_none());
    let invocations: Vec<_> = fleet
        .records()
        .into_iter()
        .filter(|r| r["args"][0] == "--print")
        .collect();
    assert_eq!(invocations.len(), 2);
    let resume = format!("--resume={SESSION}");
    for (index, record) in invocations.iter().enumerate() {
        let args = record["args"].as_array().unwrap();
        let (prompt, flags) = args.split_last().unwrap();
        let mut expected = vec!["--print", "--output-format", "json", "--force"];
        if index == 0 {
            expected.extend(["--model", "fixture-model"]);
        } else {
            expected.push(&resume);
        }
        expected.push("--");
        assert_eq!(json!(flags), json!(expected));
        assert!(prompt.as_str().unwrap().contains("Use one sentence."));
        assert!(prompt.as_str().unwrap().ends_with(if index == 0 {
            "--remember juniper"
        } else {
            "Recall the word."
        }));
        assert_eq!(
            std::fs::canonicalize(record["cwd"].as_str().unwrap()).unwrap(),
            fleet.root.canonicalize().unwrap()
        );
    }
}

#[test]
fn schemas_and_validation_require_explicit_sessions_and_offer_only_full_access() {
    let fleet = Fleet::new(&["cursor-agent"]);
    let mut own = fleet.server("cursor");
    let own_tools = own.request(9, "tools/list", json!({}));
    assert!(
        !own_tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"].as_str().unwrap().starts_with("cursor"))
    );
    let mut server = fleet.server("codex");
    let listed = server.request(10, "tools/list", json!({}));
    for name in ["cursor", "cursor-reply"] {
        let tool = listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap();
        let props = &tool["inputSchema"]["properties"];
        assert_eq!(props.get("model").is_some(), name == "cursor");
        assert_eq!(props["access"]["enum"], json!(["full"]));
        let access = props["access"]["description"].as_str().unwrap();
        assert!(access.contains("--force"));
        assert!(access.contains("subject to Cursor's deny rules"));
        assert!(access.contains("Read-only is unavailable."));
        assert!(props.get("effort").is_none());
        if name == "cursor-reply" {
            assert_eq!(
                props["thread_id"]["description"],
                "Use a thread ID from a start that Proxenos still remembers."
            );
        } else {
            assert_eq!(props["model"]["type"], "string");
            assert_eq!(props["model"]["minLength"], 1);
            assert_eq!(
                props["model"]["examples"],
                json!([
                    "claude-opus-5-5-high",
                    "composer-2.5",
                    "gemini-4-neon-high",
                    "gpt-5.6-sol-high",
                    "grok-4.7-low-fast"
                ])
            );
            assert_eq!(
                props["model"]["description"],
                "Example model IDs include claude-opus-5-5-high, composer-2.5, gemini-4-neon-high, gpt-5.6-sol-high, grok-4.7-low-fast. The CLI may accept other IDs."
            );
        }
    }
    for id in ["sample title", "00000000", "-1", "--continue"] {
        let value = call(
            &mut server,
            "cursor-reply",
            json!({"prompt":"resume","thread_id":id,"cwd":fleet.root,"access":"full","mode":"advisory"}),
        );
        assert_observed_failure(
            &value,
            "invalid_request",
            "Cursor thread_id must be a canonical session UUID.",
        );
    }
    let model = call(
        &mut server,
        "cursor-reply",
        json!({"prompt":"resume","thread_id":SESSION,"model":"another","cwd":fleet.root,"access":"full","mode":"advisory"}),
    );
    assert_observed_failure(&model, "invalid_request", "model");
    let access = call(
        &mut server,
        "cursor",
        json!({"prompt":"check","access":"read-only"}),
    );
    assert_observed_failure(&access, "invalid_request", "read-only");
    assert!(fleet.records().is_empty(), "{:?}", fleet.records());
}

#[test]
fn a_locked_keychain_fails_the_probe_and_the_next_call_retries() {
    let fleet = Fleet::new(&["cursor-agent"]);
    let version = fleet.root.join("cursor-agent.version");
    std::fs::write(
        &version,
        json!({"code":1,"stdout":LOCKED_KEYCHAIN_OUT,"stderr":LOCKED_KEYCHAIN_ERR}).to_string(),
    )
    .unwrap();
    fleet.script("cursor-agent", json!([{"stdout":START}]));
    let mut server = fleet.server("codex");
    let listed = server.request(10, "tools/list", json!({}));
    assert!(
        listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "cursor")
    );
    assert!(fleet.records().is_empty(), "{:?}", fleet.records());

    let failure = call(&mut server, "cursor", json!({"prompt":"check"}));
    assert_observed_failure(&failure, "launch", "macOS login keychain is locked");
    assert_eq!(
        failure["reported"]["diagnostic"],
        LOCKED_KEYCHAIN_ERR.trim_end()
    );
    assert_eq!(fleet.records().len(), 1);
    assert_eq!(fleet.records()[0]["args"], json!(["--version"]));
    fleet.assert_steps_remaining("cursor-agent", 1);

    // An incomplete escape after the expected text is still part of the diagnostic line.
    let incomplete = "Error: Your macOS login keychain is locked.\x1b[";
    std::fs::write(&version, json!({"code":1,"stderr":incomplete}).to_string()).unwrap();
    let failure = call(&mut server, "cursor", json!({"prompt":"retry"}));
    assert_observed_failure(&failure, "launch", "failed (exit code 1)");
    assert!(
        !failure["failure"]["message"]
            .as_str()
            .unwrap()
            .contains("macOS login keychain is locked"),
        "{failure}"
    );

    std::fs::remove_file(version).unwrap();
    let success = call(&mut server, "cursor", json!({"prompt":"retry"}));
    assert_eq!(success["observed"]["state"], "finished", "{success}");
    assert_eq!(success["reported"]["thread_id"], SESSION);
    fleet.assert_steps_remaining("cursor-agent", 0);
}

#[test]
fn native_authentication_failure_is_reported_separately_from_process_status() {
    let fleet = Fleet::new(&["cursor-agent"]);
    fleet.script(
        "cursor-agent",
        json!([
            {"code":1,"stderr":LOGIN_ERR,"stdout":LOGIN_OUT},
            {"code":1,"stderr":"tool output mentioned authentication"},
            {"code":1,"stderr":LOGIN_ERR,"stdout":START},
            {"code":2,"stderr":LOGIN_ERR}
        ]),
    );
    let mut server = fleet.server("codex");
    let auth = call(&mut server, "cursor", json!({"prompt":"check"}));
    assert_reported_failure(
        &auth,
        Some(("abnormal_exit", "exit code 1")),
        "authentication",
        AUTHENTICATION_FAILURE_MESSAGE,
    );
    assert!(auth["reported"]["content"].is_null());
    assert!(auth["reported"]["thread_id"].is_null());
    let serialized = auth.to_string();
    for raw in ["Authentication required", "agent login", "CURSOR_API_KEY"] {
        assert!(
            !serialized.contains(raw),
            "login text {raw:?} leaked: {auth}"
        );
    }
    for code in [1, 1, 2] {
        let other = call(&mut server, "cursor", json!({"prompt":"check"}));
        assert_observed_failure(&other, "abnormal_exit", &format!("exit code {code}"));
        assert!(other["reported"]["content"].is_null());
        assert!(other["reported"]["thread_id"].is_null());
    }
    let record = fleet
        .records()
        .into_iter()
        .find(|r| r["args"][0] == "--print")
        .unwrap();
    assert!(
        !record["args"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a == "--model")
    );
}

#[test]
fn completion_needs_one_success_result_and_the_requested_session() {
    let fleet = Fleet::new(&["cursor-agent"]);
    let terminal: Value = serde_json::from_str(START).unwrap();
    let mut steps = Vec::new();
    for (key, value) in [
        ("type", json!("event")),
        ("subtype", json!("pending")),
        ("is_error", json!(true)),
        ("result", json!(" \n")),
        ("session_id", Value::Null),
    ] {
        let mut invalid = terminal.clone();
        invalid[key] = value;
        steps.push(json!({"stdout":invalid.to_string()}));
    }
    steps.push(json!({"stdout":format!("{START}{REPLY}")}));
    steps.push(
        json!({"stdout":json!(["result","success",false,"array answer",SESSION]).to_string()}),
    );
    let incomplete_count = steps.len();
    let mut invalid = terminal.clone();
    invalid["session_id"] = json!("title");
    let mut mismatch: Value = serde_json::from_str(REPLY).unwrap();
    mismatch["session_id"] = json!(OTHER);
    steps.extend([
        json!({"stdout":invalid.to_string()}),
        json!({"stdout":START}),
        json!({"stdout":mismatch.to_string()}),
    ]);
    fleet.script("cursor-agent", json!(steps));
    let mut server = fleet.server("codex");
    for _ in 0..incomplete_count {
        let invalid = call(&mut server, "cursor", json!({"prompt":"check"}));
        assert_observed_failure(&invalid, "unknown", "without evidence");
        assert!(invalid["reported"]["content"].is_null());
        assert!(invalid["reported"]["thread_id"].is_null());
    }
    let bad_id = call(&mut server, "cursor", json!({"prompt":"check"}));
    let start = call(&mut server, "cursor", json!({"prompt":"start"}));
    assert_eq!(start["reported"]["thread_id"], SESSION);
    let foreign = call(
        &mut server,
        "cursor-reply",
        json!({"prompt":"check","thread_id":SESSION}),
    );
    for invalid in [bad_id, foreign] {
        assert_reported_failure(&invalid, None, "unknown", "confirm the session");
        assert!(invalid["reported"]["content"].is_null());
        assert!(invalid["reported"]["thread_id"].is_null());
    }
    fleet.assert_steps_remaining("cursor-agent", 0);
}

#[test]
fn a_valid_captured_prefix_cannot_hide_a_second_terminal_result() {
    let fleet = Fleet::new(&["cursor-agent"]);
    let stdout = format!("{START}{}{REPLY}", " ".repeat(4 << 20));
    fleet.script("cursor-agent", json!([{"stdout":stdout}]));
    let mut server = fleet.server("codex");
    let result = call(&mut server, "cursor", json!({"prompt":"check"}));
    assert_observed_failure(&result, "capture", "capture limit");
    assert!(result["reported"]["content"].is_null());
    assert!(result["reported"]["thread_id"].is_null());
}
