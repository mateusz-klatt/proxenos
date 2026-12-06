use serde_json::{Value, json};

use crate::provider_support::{
    AUTHENTICATION_DIAGNOSTIC, AUTHENTICATION_FAILURE_MESSAGE, Fleet, assert_observed_failure,
    assert_reported_failure, call, call_within,
};

const START: &str = include_str!("../fixtures/copilot/captured-start-suffix.stdout.jsonl");
const REPLY: &str = include_str!("../fixtures/copilot/captured-reply-suffix.stdout.jsonl");
const LOGIN_OUT: &str = include_str!("../fixtures/copilot/captured-missing-login.stdout.jsonl");
const LOGIN_ERR: &str = include_str!("../fixtures/copilot/captured-missing-login.stderr.txt");
const UNKNOWN_ERR: &str = include_str!("../fixtures/copilot/captured-unknown-session.stderr.txt");
const UNAVAILABLE_OUT: &str =
    include_str!("../fixtures/copilot/captured-local-503-suffix.stdout.jsonl");
const SESSION: &str = "862fd7f3-7ae3-47d6-b775-a11817f3dc50";
const ABSENT: &str = "00000000-0000-4000-8000-000000000001";

#[test]
fn start_and_explicit_resume_use_the_native_turn_and_keep_the_start_settings() {
    let fleet = Fleet::new(&["copilot"]);
    fleet.script("copilot", json!([{"stdout": START},{"stdout": REPLY}]));
    let mut server = fleet.server("codex");
    let start = call(
        &mut server,
        "copilot",
        json!({
            "prompt":"--explain this", "cwd":fleet.root, "model":"proxenos-local",
            "effort":"medium", "instructions":"Keep the answer brief."
        }),
    );
    let reply = call(
        &mut server,
        "copilot-reply",
        json!({"prompt":"Check again.", "thread_id":SESSION}),
    );
    for response in [&start, &reply] {
        assert_eq!(response["observed"]["state"], "finished", "{response}");
        assert_eq!(response["reported"]["thread_id"], SESSION);
        assert_eq!(response["reported"]["model"], "proxenos-local");
        assert_eq!(
            response["reported"]["content"],
            "Deterministic fixture answer."
        );
        assert_eq!(response["reported"]["usage"], json!({"premium_requests":0}));
    }
    let invocations: Vec<_> = fleet
        .records()
        .into_iter()
        .filter(|r| r["args"][0] == "--output-format")
        .collect();
    assert_eq!(invocations.len(), 2);
    let resume_argument = format!("--resume={SESSION}");
    for (i, record) in invocations.iter().enumerate() {
        let argv: Vec<_> = record["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap())
            .collect();
        let mut expected = vec![
            "--output-format",
            "json",
            "--stream",
            "off",
            "--no-custom-instructions",
            "--allow-all",
        ];
        if i == 1 {
            expected.push(&resume_argument);
        }
        expected.extend([
            "--model",
            "proxenos-local",
            "--reasoning-effort",
            "medium",
            "-p",
        ]);
        let (prompt, flags) = argv.split_last().unwrap();
        assert_eq!(flags, expected.as_slice());
        assert!(prompt.contains("Keep the answer brief."));
        assert!(prompt.ends_with(if i == 0 {
            "--explain this"
        } else {
            "Check again."
        }));
        assert_eq!(record["env"]["CLAUDE_DELEGATOR_COPILOT_DEPTH"], "1");
    }
}

#[test]
fn listing_and_access_validation_match_copilots_available_interface() {
    let fleet = Fleet::new(&["copilot"]);
    let mut own = fleet.server("copilot");
    let listed = own.request(12, "tools/list", json!({}));
    assert!(
        !listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"].as_str().unwrap().starts_with("copilot"))
    );
    let mut server = fleet.server("codex");
    let listed = server.request(14, "tools/list", json!({}));
    for name in ["copilot", "copilot-reply"] {
        let tool = listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap();
        let props = &tool["inputSchema"]["properties"];
        assert_eq!(props["model"]["examples"], json!(["gpt-5.6-sol"]));
        assert_eq!(
            props["model"]["description"],
            "Example model IDs include gpt-5.6-sol. The CLI may accept other IDs."
        );
        assert!(props["effort"].get("description").is_none());
        assert_eq!(props["access"]["enum"], json!(["full"]));
        assert!(
            props["effort"]["enum"]
                .as_array()
                .unwrap()
                .contains(&json!("xhigh"))
        );
    }
    for id in ["name", "862fd7f3", "--continue"] {
        let result = call(
            &mut server,
            "copilot-reply",
            json!({"prompt":"resume","thread_id":id,"cwd":fleet.root,"mode":"advisory","access":"full"}),
        );
        assert_observed_failure(
            &result,
            "invalid_request",
            "Copilot thread_id must be a canonical session UUID.",
        );
    }
    let denied = call(
        &mut server,
        "copilot",
        json!({"prompt":"check","access":"read-only"}),
    );
    assert_observed_failure(&denied, "invalid_request", "read-only");
    assert!(
        fleet
            .records()
            .iter()
            .all(|r| r["args"] == json!(["--version"]))
    );
}

#[test]
fn native_failures_remain_separate_from_process_status_and_requested_session() {
    let fleet = Fleet::new(&["copilot"]);
    fleet.script(
        "copilot",
        json!([
            {"code":1,"stdout":LOGIN_OUT,"stderr":LOGIN_ERR},
            {"code":1,"stderr":UNKNOWN_ERR},
            {"code":1,"stderr":"tool printed: Error: No authentication information found."},
            {"code":1,"stdout":LOGIN_OUT,"stderr":"a different failure"},
            {"code":1,"stderr":UNKNOWN_ERR}
        ]),
    );
    let mut server = fleet.server("codex");
    let auth = call(&mut server, "copilot", json!({"prompt":"check"}));
    assert_reported_failure(
        &auth,
        Some(("abnormal_exit", "exit code 1")),
        "authentication",
        AUTHENTICATION_FAILURE_MESSAGE,
    );
    assert!(auth["reported"]["content"].is_null());
    assert!(auth["reported"]["thread_id"].is_null());
    assert_eq!(auth["reported"]["diagnostic"], AUTHENTICATION_DIAGNOSTIC);
    assert!(
        !auth
            .to_string()
            .contains("No authentication information found")
    );
    assert!(!auth.to_string().contains("COPILOT_GITHUB_TOKEN"));
    let missing = call(
        &mut server,
        "copilot-reply",
        json!({"prompt":"check","thread_id":ABSENT,"cwd":fleet.root,"access":"full","mode":"advisory"}),
    );
    assert_reported_failure(
        &missing,
        Some(("abnormal_exit", "exit code 1")),
        "invalid_request",
        ABSENT,
    );
    let other = call(&mut server, "copilot", json!({"prompt":"check"}));
    assert_observed_failure(&other, "abnormal_exit", "exit code 1");
    let json_error = call(&mut server, "copilot", json!({"prompt":"check"}));
    assert_reported_failure(
        &json_error,
        Some(("abnormal_exit", "exit code 1")),
        "unknown",
        "reported exit code 1",
    );
    let wrong = call(
        &mut server,
        "copilot-reply",
        json!({"prompt":"check","thread_id":SESSION,"cwd":fleet.root,"access":"full","mode":"advisory"}),
    );
    assert_observed_failure(&wrong, "abnormal_exit", "exit code 1");
}

fn stream(events: &[Value]) -> String {
    events
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_native_query_failure_supplies_a_redacted_diagnostic_and_keeps_the_exit_code() {
    let fleet = Fleet::new(&["copilot"]);
    let private = "Authorization: Bearer abcdefghijklmnopqrs12345";
    let redacted = stream(&[
        json!({"type":"session.error","data":{"errorType":"query","statusCode":503,"message":private}}),
        json!({"type":"result","exitCode":1,"sessionId":SESSION}),
    ]);
    fleet.script(
        "copilot",
        json!([
            {"code":1,"stdout":UNAVAILABLE_OUT,"stderr":"unclassified stderr"},
            {"code":1,"stdout":UNAVAILABLE_OUT,"stderr":LOGIN_ERR},
            {"code":1,"stdout":redacted},
            {"code":1,"stdout":START}
        ]),
    );
    let mut server = fleet.server("codex");
    let failed = call(&mut server, "copilot", json!({"prompt":"check"}));
    assert_reported_failure(
        &failed,
        Some(("abnormal_exit", "exit code 1")),
        "unknown",
        "Copilot reported HTTP 503.",
    );
    assert_eq!(failed["observed"]["attempts"][0]["exit_code"], 1);
    assert!(failed["reported"]["content"].is_null());
    assert!(
        failed["reported"]["diagnostic"]
            .as_str()
            .unwrap()
            .contains("503 Local fixture service unavailable")
    );
    assert!(!failed.to_string().contains("unclassified stderr"));

    let auth = call(&mut server, "copilot", json!({"prompt":"check"}));
    assert_reported_failure(
        &auth,
        Some(("abnormal_exit", "exit code 1")),
        "authentication",
        AUTHENTICATION_FAILURE_MESSAGE,
    );
    assert_eq!(auth["reported"]["diagnostic"], AUTHENTICATION_DIAGNOSTIC);

    let withheld = call(&mut server, "copilot", json!({"prompt":"check"}));
    assert_reported_failure(
        &withheld,
        Some(("abnormal_exit", "exit code 1")),
        "unknown",
        "withheld because it may contain sign-in material",
    );
    assert!(
        withheld["reported"]["diagnostic"]
            .as_str()
            .unwrap()
            .contains("withheld because it may contain sign-in material")
    );
    assert!(!withheld.to_string().contains("abcdefghijklmnopqrs12345"));

    // The captured start reports a completed turn and exitCode 0, so a late exit 1 keeps it.
    let late_exit = call(&mut server, "copilot", json!({"prompt":"check"}));
    assert!(late_exit["failure"].is_null(), "{late_exit}");
    assert_eq!(late_exit["observed"]["attempts"][0]["exit_code"], 1);
}

#[test]
fn an_unrelated_query_error_does_not_replace_the_exit_diagnostic() {
    let fleet = Fleet::new(&["copilot"]);
    let earlier = json!({"type":"session.error","data":{"turnId":"prior","errorType":"query","statusCode":503,"message":"earlier outage"}});
    let start = json!({"type":"assistant.turn_start","data":{"turnId":"current"}});
    let child = json!({"type":"session.error","agentId":"subagent","data":{"turnId":"current","errorType":"query","statusCode":503,"message":"child outage"}});
    let nested = json!({"type":"session.error","parentToolCallId":"tool","data":{"turnId":"current","errorType":"query","statusCode":503,"message":"nested outage"}});
    let unidentified = json!({"type":"session.error","data":{"errorType":"query","statusCode":503,"message":"unidentified turn outage"}});
    let terminal = json!({"type":"result","exitCode":1,"sessionId":SESSION});
    let unrelated = stream(&[
        earlier.clone(),
        start.clone(),
        earlier,
        child,
        nested,
        unidentified,
        terminal.clone(),
    ]);
    let empty = stream(&[
        start,
        json!({"type":"session.error","data":{"turnId":"current","errorType":"query","statusCode":503,"message":" "}}),
        terminal,
    ]);
    let child_result = stream(&[
        json!({"type":"session.error","data":{"errorType":"query","statusCode":503,"message":"query outage"}}),
        json!({"type":"result","exitCode":1,"sessionId":SESSION,"parentToolCallId":"tool"}),
    ]);
    fleet.script(
        "copilot",
        json!([
            {"code":1,"stdout":unrelated,"stderr":"ordinary stderr"},
            {"code":1,"stdout":empty},
            {"code":1,"stdout":child_result},
            {"code":1,"stdout":UNAVAILABLE_OUT}
        ]),
    );
    let mut server = fleet.server("codex");
    let unrelated = call(&mut server, "copilot", json!({"prompt":"check"}));
    let empty = call(&mut server, "copilot", json!({"prompt":"check"}));
    let child_result = call(&mut server, "copilot", json!({"prompt":"check"}));
    let other_session = call(
        &mut server,
        "copilot-reply",
        json!({"prompt":"check","thread_id":ABSENT,"cwd":fleet.root,"access":"full","mode":"advisory"}),
    );
    for result in [&unrelated, &empty, &child_result, &other_session] {
        assert_reported_failure(
            result,
            Some(("abnormal_exit", "exit code 1")),
            "unknown",
            "Copilot reported exit code 1.",
        );
    }
    assert_eq!(unrelated["reported"]["diagnostic"], "ordinary stderr");
    assert!(empty["reported"]["diagnostic"].is_null());
    assert!(child_result["reported"]["diagnostic"].is_null());
    assert!(other_session["reported"]["diagnostic"].is_null());
}

#[test]
fn a_query_diagnostic_belongs_to_the_session_that_produced_the_terminal_result() {
    let fleet = Fleet::new(&["copilot"]);
    let foreign_start = json!({"type":"session.start","data":{"sessionId":ABSENT}});
    let foreign_result = json!({"type":"result","exitCode":1,"sessionId":ABSENT});
    let old_error = json!({"type":"session.error","data":{"errorType":"query","statusCode":503,"message":"earlier outage"}});
    let terminal = json!({"type":"result","exitCode":1,"sessionId":SESSION});
    let wrong_session = stream(&[foreign_start.clone(), old_error.clone(), terminal.clone()]);
    let earlier_result = stream(&[old_error.clone(), foreign_result.clone(), terminal.clone()]);
    let new_session = stream(&[
        foreign_start,
        old_error,
        foreign_result,
        json!({"type":"session.start","data":{"sessionId":SESSION}}),
        json!({"type":"assistant.turn_start","data":{"turnId":"current"}}),
        json!({"type":"session.error","data":{"turnId":"current","errorType":"query","statusCode":503,"message":"current outage"}}),
        terminal,
    ]);
    fleet.script(
        "copilot",
        json!([
            {"code":1,"stdout":wrong_session},
            {"code":1,"stdout":earlier_result},
            {"code":1,"stdout":new_session}
        ]),
    );
    let mut server = fleet.server("codex");
    for _ in 0..2 {
        let failed = call(&mut server, "copilot", json!({"prompt":"check"}));
        assert_reported_failure(
            &failed,
            Some(("abnormal_exit", "exit code 1")),
            "unknown",
            "Copilot reported exit code 1.",
        );
        assert!(failed["reported"]["diagnostic"].is_null());
    }

    let failed = call(&mut server, "copilot", json!({"prompt":"check"}));
    assert_reported_failure(
        &failed,
        Some(("abnormal_exit", "exit code 1")),
        "unknown",
        "Copilot reported HTTP 503.",
    );
    assert_eq!(failed["reported"]["diagnostic"], "current outage");
}

#[test]
fn an_elided_stream_does_not_supply_query_diagnostics() {
    let fleet = Fleet::new(&["copilot"]);
    let stdout = format!("{}\n{UNAVAILABLE_OUT}", " ".repeat(4 << 20));
    fleet.script("copilot", json!([{"stdout":stdout}]));
    let mut server = fleet.server("codex");
    let failed = call(&mut server, "copilot", json!({"prompt":"check"}));
    let attempt = &failed["observed"]["attempts"][0];
    assert_eq!(attempt["exit_code"], 0);
    assert_eq!(attempt["stdout_middle_elided"], true);
    assert_eq!(failed["failure"]["kind"], "unknown");
    assert_eq!(failed["failure"]["source"], "reported");
    assert!(failed["reported"]["diagnostic"].is_null());
}

#[test]
fn a_long_jsonl_turn_keeps_its_final_answer_and_resumable_session() {
    const LIMIT: usize = 4 << 20;
    let fleet = Fleet::new(&["copilot"]);
    let start = json!({"type":"assistant.turn_start","data":{"turnId":"main"}});
    let noise = format!(
        "{}\n",
        json!({"type":"tool.execution_complete","data":{"output":"x".repeat(8 << 10)}})
    );
    let suffix = stream(&[
        json!({"type":"assistant.message","data":{"turnId":"main","content":"Final answer.","toolRequests":[]}}),
        json!({"type":"assistant.turn_end","data":{"turnId":"main"}}),
        json!({"type":"result","exitCode":0,"sessionId":SESSION}),
    ]);
    let stdout = format!(
        "{start}\n{}{suffix}\n",
        noise.repeat(2 * LIMIT / noise.len() + 1)
    );
    fleet.script("copilot", json!([{"stdout":stdout},{"stdout":REPLY}]));

    let mut server = fleet.server("codex");
    let result = call(&mut server, "copilot", json!({"prompt":"check"}));
    assert_eq!(result["observed"]["state"], "finished", "{result}");
    assert!(result["failure"].is_null());
    assert_eq!(result["reported"]["content"], "Final answer.");
    assert_eq!(result["reported"]["thread_id"], SESSION);
    let attempt = &result["observed"]["attempts"][0];
    assert_eq!(attempt["stdout_bytes"], stdout.len());
    assert_eq!(attempt["stdout_captured"], LIMIT);
    assert_eq!(attempt["stdout_middle_elided"], true);
    assert_eq!(attempt["stdout_elided_bytes"], stdout.len() - LIMIT);

    let reply = call(
        &mut server,
        "copilot-reply",
        json!({"thread_id":SESSION,"prompt":"check again"}),
    );
    assert_eq!(reply["observed"]["state"], "finished", "{reply}");
    assert_eq!(reply["reported"]["thread_id"], SESSION);
    let attempt = &reply["observed"]["attempts"][0];
    assert_eq!(attempt["stdout_captured"], REPLY.len());
    assert_eq!(attempt["stdout_middle_elided"], false);
    assert_eq!(attempt["stdout_elided_bytes"], 0);
}

#[test]
fn a_result_in_a_truncated_stream_cannot_confirm_a_turn() {
    let fleet = Fleet::new(&["copilot"]);
    let stdout = format!(
        "{START}{}\n{{\"type\":\"assistant.idle\"}}\n",
        " ".repeat(4 << 20)
    );
    let stderr = format!("{LOGIN_ERR}{}", "x".repeat(4 << 20));
    let terminal = START.lines().last().unwrap();
    fleet.script(
        "copilot",
        json!([
            {"stdout":stdout},
            {"code":1,"stdout":stdout,"stderr":stderr},
            {"stdout":format!("{stdout}{terminal}\n")}
        ]),
    );
    let mut server = fleet.server("codex");
    // Each call moves more than 8 MiB through the stub's pipes.
    let call = |server: &mut crate::common::Server, args: Value| {
        call_within(server, "copilot", args, 3 * crate::common::WAIT)
    };
    let result = call(&mut server, json!({"prompt":"check"}));
    assert_observed_failure(&result, "capture", "capture limit");
    let attempt = &result["observed"]["attempts"][0];
    assert_eq!(attempt["stdout_bytes"], stdout.len());
    assert_eq!(attempt["stdout_captured"], 4 << 20);
    assert!(result["reported"]["content"].is_null());
    assert!(result["reported"]["thread_id"].is_null());
    let failed = call(&mut server, json!({"prompt":"check"}));
    assert_reported_failure(
        &failed,
        Some(("abnormal_exit", "exit code 1")),
        "authentication",
        AUTHENTICATION_FAILURE_MESSAGE,
    );
    assert!(failed["reported"]["content"].is_null());
    let attempt = &failed["observed"]["attempts"][0];
    assert_eq!(attempt["stderr_bytes"], stderr.len());
    assert_eq!(attempt["stderr_captured"], 4 << 20);
    assert_eq!(attempt["stderr_middle_elided"], true);
    assert_eq!(attempt["stderr_elided_bytes"], LOGIN_ERR.len());

    let missing = call(&mut server, json!({"prompt":"answer elided"}));
    assert_observed_failure(&missing, "capture", "capture limit");
    assert!(missing["reported"]["content"].is_null());
}

#[test]
fn only_the_final_completed_main_turn_can_supply_answer_bytes() {
    let fleet = Fleet::new(&["copilot"]);
    let start = json!({"type":"assistant.turn_start","data":{"turnId":"main"}});
    let message = json!({"type":"assistant.message","data":{"turnId":"main","content":"answer","toolRequests":[]}});
    let end = json!({"type":"assistant.turn_end","data":{"turnId":"main"}});
    let result = json!({"type":"result","exitCode":0,"sessionId":SESSION});
    let tool = json!({"type":"assistant.message","data":{"turnId":"main","content":"tool preamble","toolRequests":[{"name":"view"}]}});
    let agent = json!({"type":"assistant.message","agentId":"other","data":{"turnId":"main","content":"foreign","toolRequests":[]}});
    let premature = json!({"type":"assistant.turn_end","data":{"turnId":"other"}});
    let wrong_id = json!({"type":"result","sessionId":"not-a-uuid","exitCode":0});
    fleet.script("copilot",json!([
        {"stdout":stream(&[start.clone(),message.clone(),agent.clone(),end.clone(),result.clone()])},
        {"stdout":stream(&[start.clone(),message.clone(),tool,end.clone(),result.clone()])},
        {"stdout":stream(&[start.clone(),message.clone(),premature,result.clone()])},
        {"stdout":stream(&[start.clone(),message.clone(),end.clone(),start.clone(),result.clone()])},
        {"stdout":stream(&[start.clone(),message.clone(),end.clone(),wrong_id])},
        {"stdout":stream(&[json!({"type":"session.start","data":{"sessionId":ABSENT}}),start.clone(),message.clone(),end.clone(),result.clone()])},
        {"stdout":stream(&[start.clone(),message.clone(),end.clone(),result.clone()])},
        {"stdout":stream(&[start.clone(),message.clone(),end.clone()])},
        {"code":8,"stdout":stream(&[start,message,end,result])}
    ]));
    let mut server = fleet.server("codex");
    let ok = call(&mut server, "copilot", json!({"prompt":"check"}));
    assert_eq!(ok["reported"]["content"], "answer");
    assert!(ok["reported"]["usage"].is_null());
    for text in [
        "completed assistant",
        "completed assistant",
        "completed assistant",
        "confirm the session",
        "conflicting session",
    ] {
        let value = call(&mut server, "copilot", json!({"prompt":"check"}));
        assert_reported_failure(&value, None, "unknown", text);
        assert!(value["reported"]["content"].is_null());
    }
    let foreign = call(
        &mut server,
        "copilot-reply",
        json!({"prompt":"check","thread_id":ABSENT,"cwd":fleet.root,"mode":"advisory","access":"full"}),
    );
    assert_reported_failure(&foreign, None, "unknown", "confirm the session");
    assert!(foreign["reported"]["thread_id"].is_null());
    let incomplete = call(&mut server, "copilot", json!({"prompt":"check"}));
    assert_observed_failure(&incomplete, "unknown", "without evidence");
    // Copilot reported success for the completed turn, so a late non-zero exit keeps it and the
    // envelope says what that cannot show.
    let exit = call(&mut server, "copilot", json!({"prompt":"check"}));
    assert!(exit["failure"].is_null(), "{exit}");
    assert_eq!(exit["observed"]["attempts"][0]["exit_code"], 8);
    assert_eq!(exit["reported"]["content"], "answer");
    assert!(
        exit["not_claimed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|claim| claim
                .as_str()
                .unwrap()
                .contains("after it reported a completed turn")),
        "{exit}"
    );
    let records = fleet.records();
    let args = records
        .iter()
        .find(|r| r["args"][0] == "--output-format")
        .unwrap()["args"]
        .as_array()
        .unwrap();
    assert!(
        !args
            .iter()
            .any(|a| a == "--model" || a == "--reasoning-effort")
    );
}

fn failed_turn(error: Value) -> String {
    stream(&[
        json!({"type":"assistant.turn_start","data":{"turnId":"current"}}),
        error,
        json!({"type":"result","exitCode":1,"sessionId":SESSION}),
    ])
}

#[test]
fn final_turn_session_errors_map_onto_existing_failure_kinds() {
    let error = |data: Value| {
        let mut data = data;
        data["turnId"] = json!("current");
        failed_turn(json!({"type":"session.error","data":data}))
    };
    let secret_text = "Sign in at https://github.com/login/device with code ABCD-1234";
    let cases = [
        (
            error(json!({"errorType":"query","statusCode":401,"message":secret_text})),
            "authentication",
            AUTHENTICATION_FAILURE_MESSAGE,
            None,
        ),
        (
            error(json!({"errorType":"authorization","statusCode":403,"message":secret_text})),
            "authentication",
            AUTHENTICATION_FAILURE_MESSAGE,
            None,
        ),
        (
            error(json!({"errorType":"query","statusCode":429,"message":"Too many requests"})),
            "quota",
            "quota or rate limit",
            Some("Too many requests"),
        ),
        (
            error(json!({"errorType":"query","statusCode":402,"message":"Payment required"})),
            "quota",
            "quota or rate limit",
            Some("Payment required"),
        ),
        (
            error(json!({"errorType":"quota","message":"Monthly limit reached"})),
            "quota",
            "quota or rate limit",
            Some("Monthly limit reached"),
        ),
        (
            error(
                json!({"errorType":"query","statusCode":400,"errorCode":"quota_exceeded","message":"Quota exceeded"}),
            ),
            "quota",
            "quota or rate limit",
            Some("Quota exceeded"),
        ),
        (
            error(json!({"errorType":"query","message":"Model \"gpt-6.2-sol\" is not available"})),
            "invalid_request",
            "requested model is not available",
            Some("Model \"gpt-6.2-sol\" is not available"),
        ),
        (
            error(
                json!({"errorType":"query","statusCode":503,"message":"Model \"gpt-5\" failed and the fallback \"other\" is not available"}),
            ),
            "unknown",
            "Copilot reported HTTP 503.",
            Some("Model \"gpt-5\" failed and the fallback \"other\" is not available"),
        ),
        (
            error(json!({"errorType":"query","message":"Model list refresh failed"})),
            "unknown",
            "Copilot reported a session error.",
            Some("Model list refresh failed"),
        ),
        (
            error(json!({"errorType":"query","statusCode":404,"message":"model not found"})),
            "unknown",
            "Copilot reported HTTP 404.",
            Some("model not found"),
        ),
        (
            error(json!({"errorType":"query","statusCode":502,"message":"Bad gateway"})),
            "unknown",
            "Copilot reported HTTP 502.",
            Some("Bad gateway"),
        ),
    ];
    let fleet = Fleet::new(&["copilot"]);
    let script: Vec<_> = cases
        .iter()
        .map(|(stdout, ..)| json!({"code":1,"stdout":stdout,"stderr":"ordinary stderr"}))
        .collect();
    fleet.script("copilot", json!(script));
    let mut server = fleet.server("codex");
    for (_, kind, message, diagnostic) in cases {
        let failed = call(&mut server, "copilot", json!({"prompt":"check"}));
        assert_reported_failure(
            &failed,
            Some(("abnormal_exit", "exit code 1")),
            kind,
            message,
        );
        assert_eq!(failed["observed"]["attempts"][0]["exit_code"], 1);
        match diagnostic {
            Some(text) => assert_eq!(failed["reported"]["diagnostic"], text, "{failed}"),
            None => {
                assert_eq!(failed["reported"]["diagnostic"], AUTHENTICATION_DIAGNOSTIC);
                assert!(!failed.to_string().contains("ABCD-1234"), "{failed}");
            }
        }
        assert!(!failed.to_string().contains("ordinary stderr"), "{failed}");
    }
}

fn completed_turn(extra: &[Value], exit_code: i64) -> String {
    let mut events = vec![
        json!({"type":"assistant.turn_start","data":{"turnId":"current"}}),
        json!({"type":"assistant.message","data":{"turnId":"current","content":"Done.","toolRequests":[]}}),
    ];
    events.extend_from_slice(extra);
    events.push(json!({"type":"assistant.turn_end","data":{"turnId":"current"}}));
    events.push(json!({"type":"result","exitCode":exit_code,"sessionId":SESSION}));
    stream(&events)
}

#[test]
fn a_late_exit_keeps_a_completed_turn_only_when_copilot_reported_success() {
    let in_turn_error = json!({"type":"session.error","data":{"turnId":"current","errorType":"query","statusCode":503,"message":"outage"}});
    let unattributed_error = json!({"type":"session.error","data":{"errorType":"query","statusCode":503,"message":"outage"}});
    let unanswered = stream(&[
        json!({"type":"assistant.turn_start","data":{"turnId":"current"}}),
        json!({"type":"assistant.turn_end","data":{"turnId":"current"}}),
        json!({"type":"result","exitCode":0,"sessionId":SESSION}),
    ]);
    // A nested result as the last line does not speak for the main session, even when it
    // reports success and names the session.
    let nested_success = stream(&[
        json!({"type":"assistant.turn_start","data":{"turnId":"current"}}),
        json!({"type":"assistant.message","data":{"turnId":"current","content":"Done.","toolRequests":[]}}),
        in_turn_error.clone(),
        json!({"type":"assistant.turn_end","data":{"turnId":"current"}}),
        json!({"type":"result","exitCode":0,"sessionId":SESSION,"parentToolCallId":"tool"}),
    ]);
    let fleet = Fleet::new(&["copilot"]);
    fleet.script(
        "copilot",
        json!([
            {"code":1,"stdout":completed_turn(&[], 0),"stderr":"shutdown warning"},
            {"code":128,"stdout":completed_turn(&[], 0)},
            {"code":129,"stdout":completed_turn(&[], 0)},
            {"code":1,"stdout":completed_turn(&[], 1)},
            {"code":1,"stdout":completed_turn(&[in_turn_error], 0)},
            {"code":1,"stdout":completed_turn(&[unattributed_error], 0)},
            {"code":1,"stdout":nested_success},
            {"code":1,"stdout":completed_turn(&[], 0),"stderr":LOGIN_ERR},
            {"code":1,"stdout":unanswered}
        ]),
    );
    let mut server = fleet.server("codex");

    let kept = call(&mut server, "copilot", json!({"prompt":"check"}));
    assert!(kept["failure"].is_null(), "{kept}");
    assert_eq!(kept["observed"]["state"], "finished");
    assert_eq!(kept["observed"]["attempts"][0]["exit_code"], 1);
    assert_eq!(kept["reported"]["content"], "Done.");
    assert_eq!(kept["reported"]["thread_id"], SESSION);
    assert_eq!(
        kept["reported"]["diagnostic"],
        "Copilot exited with status 1 after it reported a completed turn.\nshutdown warning"
    );
    let not_claimed = kept["not_claimed"].to_string();
    assert!(
        not_claimed.contains("Whether it did any work after that turn"),
        "{not_claimed}"
    );

    let highest = call(&mut server, "copilot", json!({"prompt":"check"}));
    assert!(highest["failure"].is_null(), "{highest}");
    assert_eq!(
        highest["reported"]["diagnostic"],
        "Copilot exited with status 128 after it reported a completed turn."
    );

    let out_of_range = call(&mut server, "copilot", json!({"prompt":"check"}));
    assert_observed_failure(&out_of_range, "abnormal_exit", "exit code 129");
    assert!(out_of_range["reported"]["content"].is_null());

    let reported_failure = call(&mut server, "copilot", json!({"prompt":"check"}));
    assert_reported_failure(
        &reported_failure,
        Some(("abnormal_exit", "exit code 1")),
        "unknown",
        "Copilot reported exit code 1.",
    );

    let mut refused = Vec::new();
    for case in [
        "final-turn error",
        "error without a turn",
        "nested result",
        "sign-in stderr",
        "no answer",
    ] {
        let failed = call(&mut server, "copilot", json!({"prompt":"check"}));
        assert!(failed["reported"]["content"].is_null(), "{case}: {failed}");
        assert!(
            !failed["not_claimed"]
                .to_string()
                .contains("after that turn"),
            "{case}"
        );
        assert_eq!(failed["observed"]["attempts"][0]["exit_code"], 1, "{case}");
        assert_eq!(failed["observed"]["state"], "failed", "{case}");
        refused.push(failed);
    }
    // An error attributed to the final turn still classifies the failure when Copilot's result
    // claimed success.
    assert_reported_failure(
        &refused[0],
        Some(("abnormal_exit", "exit code 1")),
        "unknown",
        "Copilot reported HTTP 503.",
    );
    assert_eq!(refused[0]["reported"]["diagnostic"], "outage");
    for failed in &refused[1..3] {
        assert!(failed["reported"]["failure"].is_null(), "{failed}");
        assert_observed_failure(failed, "abnormal_exit", "exit code 1");
    }
    assert_reported_failure(
        &refused[3],
        Some(("abnormal_exit", "exit code 1")),
        "authentication",
        AUTHENTICATION_FAILURE_MESSAGE,
    );
    assert!(
        refused[4]["reported"]["failure"].is_null(),
        "{}",
        refused[4]
    );
    assert_observed_failure(&refused[4], "abnormal_exit", "exit code 1");
}

#[test]
fn a_late_exit_needs_the_main_session_to_answer_and_stay_error_free() {
    let main = |kind: &str, data: Value| json!({"type":kind,"data":data});
    let nested =
        |kind: &str, data: Value| json!({"type":kind,"parentToolCallId":"tool","data":data});
    let turn = json!({"turnId":"current"});
    let answer = json!({"turnId":"current","content":"Done.","toolRequests":[]});
    let succeeded = json!({"type":"result","exitCode":0,"sessionId":SESSION});
    let outage = json!({"errorType":"query","statusCode":503,"message":"outage"});
    let blank = json!({"turnId":"current","errorType":"query","message":" "});
    // A nested turn with a top-level parentToolCallId is not the main session's answer.
    let nested_answer = stream(&[
        nested("assistant.turn_start", turn.clone()),
        nested("assistant.message", answer.clone()),
        nested("assistant.turn_end", turn.clone()),
        succeeded.clone(),
    ]);
    // A later error without text does not clear an earlier one.
    let mut attributed = outage.clone();
    attributed["turnId"] = json!("current");
    let cleared = completed_turn(
        &[
            main("session.error", attributed),
            main("session.error", blank.clone()),
        ],
        0,
    );
    let cleared_failed = completed_turn(
        &[
            main(
                "session.error",
                json!({"turnId":"current","statusCode":429,"message":"slow down"}),
            ),
            main("session.error", blank),
        ],
        1,
    );
    // A session boundary after the answer leaves no answer in the final turn.
    let boundary = stream(&[
        main("assistant.turn_start", turn.clone()),
        main("assistant.message", answer.clone()),
        main("assistant.turn_end", turn.clone()),
        json!({"type":"result","exitCode":0,"sessionId":SESSION}),
        succeeded.clone(),
    ]);
    // Only a result carries the session for error attribution.
    let no_result = stream(&[
        main("session.error", outage.clone()),
        json!({"type":"assistant.turn_end","sessionId":SESSION,"data":{"turnId":"current"}}),
    ]);
    let fleet = Fleet::new(&["copilot"]);
    fleet.script(
        "copilot",
        json!([
            {"code":1,"stdout":nested_answer},
            {"code":0,"stdout":nested_answer},
            {"code":1,"stdout":cleared},
            {"code":1,"stdout":cleared_failed},
            {"code":1,"stdout":boundary},
            {"code":0,"stdout":boundary},
            {"code":1,"stdout":no_result}
        ]),
    );
    let mut server = fleet.server("codex");
    let mut next = || call(&mut server, "copilot", json!({"prompt":"check"}));

    let late_nested = next();
    assert_observed_failure(&late_nested, "abnormal_exit", "exit code 1");
    assert!(
        late_nested["reported"]["content"].is_null(),
        "{late_nested}"
    );
    let clean_nested = next();
    assert_reported_failure(&clean_nested, None, "unknown", "completed assistant");
    assert!(
        clean_nested["reported"]["content"].is_null(),
        "{clean_nested}"
    );

    let late_cleared = next();
    assert_reported_failure(
        &late_cleared,
        Some(("abnormal_exit", "exit code 1")),
        "unknown",
        "Copilot reported HTTP 503.",
    );
    assert_eq!(late_cleared["reported"]["diagnostic"], "outage");
    let failed_cleared = next();
    assert_reported_failure(
        &failed_cleared,
        Some(("abnormal_exit", "exit code 1")),
        "quota",
        "quota or rate limit",
    );

    let late_boundary = next();
    assert_observed_failure(&late_boundary, "abnormal_exit", "exit code 1");
    assert!(
        late_boundary["reported"]["content"].is_null(),
        "{late_boundary}"
    );
    let clean_boundary = next();
    assert_reported_failure(&clean_boundary, None, "unknown", "completed assistant");

    let unconfirmed = next();
    assert_observed_failure(&unconfirmed, "abnormal_exit", "exit code 1");
    assert!(
        unconfirmed["reported"]["failure"].is_null(),
        "{unconfirmed}"
    );
    assert!(
        unconfirmed["reported"]["diagnostic"].is_null(),
        "{unconfirmed}"
    );
}

#[test]
fn a_stopped_process_is_never_a_late_exit() {
    let fleet = Fleet::new(&["copilot"]);
    // The stopped stub reports status 1: on Unix by exiting 1 on SIGTERM, and on Windows because
    // Proxenos ends the job with that status.
    #[cfg(unix)]
    let mut step = json!({"exit_on_term":fleet.root.join("term.ready")});
    #[cfg(windows)]
    let mut step = json!({"sleep_ms":60_000});
    step["stdout"] = json!(completed_turn(&[], 0));
    step["code"] = json!(1);
    fleet.script("copilot", json!([step]));
    let mut server = fleet.server("codex");
    let stopped = call(
        &mut server,
        "copilot",
        json!({"prompt":"check","timeout_ms":3_000}),
    );
    assert_observed_failure(&stopped, "timeout", "deadline");
    assert_eq!(
        stopped["observed"]["attempts"][0]["exit_code"], 1,
        "{stopped}"
    );
    assert!(stopped["reported"]["content"].is_null(), "{stopped}");
    assert!(
        !stopped["reported"]["diagnostic"]
            .to_string()
            .contains("after it reported a completed turn"),
        "{stopped}"
    );
    assert!(
        !stopped["not_claimed"]
            .to_string()
            .contains("after that turn"),
        "{stopped}"
    );
}

#[test]
fn only_a_main_result_with_a_status_confirms_the_session() {
    let main_turn = [
        json!({"type":"assistant.turn_start","data":{"turnId":"current"}}),
        json!({"type":"assistant.message","data":{"turnId":"current","content":"Done.","toolRequests":[]}}),
        json!({"type":"assistant.turn_end","data":{"turnId":"current"}}),
    ];
    // A nested result cannot confirm the session, even when the process exits 0.
    let mut nested = main_turn.to_vec();
    nested
        .push(json!({"type":"result","exitCode":0,"sessionId":SESSION,"parentToolCallId":"tool"}));
    // A result without an exitCode cannot attribute a final-turn error.
    let unstated = stream(&[
        json!({"type":"assistant.turn_start","data":{"turnId":"current"}}),
        json!({"type":"session.error","data":{"turnId":"current","errorType":"query","statusCode":503,"message":"outage"}}),
        json!({"type":"result","sessionId":SESSION}),
    ]);
    let fleet = Fleet::new(&["copilot"]);
    fleet.script(
        "copilot",
        json!([
            {"code":0,"stdout":stream(&nested)},
            {"code":1,"stdout":unstated}
        ]),
    );
    let mut server = fleet.server("codex");
    let nested = call(&mut server, "copilot", json!({"prompt":"check"}));
    assert_reported_failure(&nested, None, "unknown", "confirm the session");
    assert!(nested["reported"]["content"].is_null(), "{nested}");
    let unstated = call(&mut server, "copilot", json!({"prompt":"check"}));
    assert_observed_failure(&unstated, "abnormal_exit", "exit code 1");
    assert!(unstated["reported"]["failure"].is_null(), "{unstated}");
    assert!(unstated["reported"]["diagnostic"].is_null(), "{unstated}");
}

#[test]
fn a_memory_limit_stop_after_a_reported_success_is_never_a_late_exit() {
    let fleet = Fleet::new(&["copilot"]);
    let baseline = json!({
        "stdout":completed_turn(&[], 0),
        "alloc_after_output_bytes":1_u64 << 20,
        "sleep_ms":200
    });
    // The stub reports the completed turn, then exceeds the limit: on Windows the job refuses the
    // allocation and the stub exits 1 by itself; elsewhere a sample stops it.
    let over = json!({
        "stdout":completed_turn(&[], 0),
        "alloc_after_output_bytes":64_u64 << 20,
        "sleep_ms":10_000,
        "code":1
    });
    fleet.script("copilot", json!([baseline, over]));
    let mut server = fleet.server("codex");
    let baseline = call(&mut server, "copilot", json!({"prompt":"check"}));
    assert!(baseline["failure"].is_null(), "{baseline}");
    let tight = baseline["observed"]["accounting"]["peak_memory_bytes"]
        .as_u64()
        .unwrap()
        + (16 << 20);
    let over = call(
        &mut server,
        "copilot",
        json!({"prompt":"check","memory_limit_bytes":tight}),
    );
    assert_observed_failure(&over, "memory_limit", "");
    assert_eq!(
        over["observed"]["accounting"]["memory_limit_exceeded"], true,
        "{over}"
    );
    assert!(over["reported"]["content"].is_null(), "{over}");
    assert!(
        !over["not_claimed"].to_string().contains("after that turn"),
        "{over}"
    );
}

/// A server whose grace after a terminal line is short, so the tests below stay quick.
fn server_with_short_grace(fleet: &Fleet, client: &str) -> crate::common::Server {
    let mut command = fleet.command(client);
    command.env("PROXENOS_TEST_TERMINAL_EXIT_GRACE_MS", "300");
    let mut server = crate::common::Server::start_command(command);
    server.initialize("2025-11-25");
    server
}

fn assert_released(lock: &std::path::Path) {
    let witness = std::fs::File::options().write(true).open(lock).unwrap();
    let until = std::time::Instant::now() + crate::common::WAIT;
    while witness.try_lock().is_err() {
        assert!(
            std::time::Instant::now() < until,
            "{} stayed locked",
            lock.display()
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Copilot writes its result line and stays alive, with a descendant that holds the pipes, as
/// it did while MCP servers it had started were still running (#133).
fn lingering_step(fleet: &Fleet, stdout: &str) -> (Value, [std::path::PathBuf; 2]) {
    let leader = fleet.root.join("leader.lock");
    let descendant = fleet.root.join("descendant.lock");
    let step = json!({
        "stdout": stdout,
        "hold_file": leader,
        "pipe_holding_descendant": descendant,
        "sleep_ms": 60_000
    });
    (step, [leader, descendant])
}

#[test]
fn a_copilot_that_lingers_after_a_successful_result_is_stopped_and_keeps_its_turn() {
    let fleet = Fleet::new(&["copilot"]);
    let (step, locks) = lingering_step(&fleet, START);
    fleet.script("copilot", json!([step]));
    let mut server = server_with_short_grace(&fleet, "codex");
    let started = std::time::Instant::now();
    let result = call(&mut server, "copilot", json!({"prompt":"check"}));
    assert!(
        started.elapsed() < std::time::Duration::from_secs(30),
        "the call waited for the stub's minute"
    );
    assert_eq!(result["observed"]["state"], "finished", "{result}");
    assert!(result["failure"].is_null(), "{result}");
    assert_eq!(result["reported"]["thread_id"], SESSION);
    assert_eq!(
        result["reported"]["content"],
        "Deterministic fixture answer."
    );
    let diagnostic = result["reported"]["diagnostic"].as_str().unwrap();
    assert!(
        diagnostic.starts_with("Copilot was still running after its result line"),
        "{result}"
    );
    assert!(
        result["not_claimed"]
            .to_string()
            .contains("or was stopped while still running, after it reported a completed turn"),
        "{result}"
    );
    // The group or job was stopped: the leader and its descendant are gone.
    let attempt = &result["observed"]["attempts"][0];
    #[cfg(unix)]
    assert!(attempt["signal"].is_number(), "{result}");
    #[cfg(windows)]
    assert_ne!(attempt["exit_code"], 0, "{result}");
    for lock in &locks {
        assert_released(lock);
    }
    assert!(server.finish().0.success());
}

#[test]
fn a_copilot_that_lingers_after_a_failed_result_is_stopped_as_an_abnormal_exit() {
    let fleet = Fleet::new(&["copilot"]);
    let failed = START.replace("\"exitCode\":0", "\"exitCode\":1");
    let (step, locks) = lingering_step(&fleet, &failed);
    fleet.script("copilot", json!([step]));
    let mut server = server_with_short_grace(&fleet, "codex");
    let result = call(&mut server, "copilot", json!({"prompt":"check"}));
    // Copilot's own failure stays in `reported`; the stop is the observed failure.
    assert_eq!(result["observed"]["state"], "failed", "{result}");
    assert_eq!(
        result["observed"]["failure"],
        json!({"kind":"abnormal_exit","message":"The provider was still running after its result line, so Proxenos stopped it."})
    );
    assert_eq!(
        result["reported"]["failure"],
        json!({"kind":"unknown","message":"Copilot reported exit code 1."})
    );
    for lock in &locks {
        assert_released(lock);
    }
    assert!(server.finish().0.success());
}

#[test]
fn a_provider_without_a_terminal_line_still_runs_to_its_deadline() {
    // Codex declares no terminal line, so a result-shaped line does not start the grace.
    let fleet = Fleet::new(&["codex"]);
    fleet.script(
        "codex",
        json!([{"stdout": "{\"type\":\"result\",\"exitCode\":0}\n", "sleep_ms": 60_000}]),
    );
    let mut server = server_with_short_grace(&fleet, "claude");
    let started = std::time::Instant::now();
    let result = call(
        &mut server,
        "codex",
        json!({"prompt":"check", "timeout_ms": 2_000}),
    );
    assert!(started.elapsed() >= std::time::Duration::from_millis(2_000));
    assert_observed_failure(&result, "timeout", "deadline");
    assert!(server.finish().0.success());
}

#[test]
fn a_cancelled_copilot_after_its_result_line_is_not_a_late_exit() {
    // The default grace outlasts the test, so only the cancellation can end the run.
    let fleet = Fleet::new(&["copilot"]);
    let ready = fleet.root.join("result.ready");
    fleet.script(
        "copilot",
        json!([{"stdout": completed_turn(&[], 0), "ready": ready, "sleep_ms": 60_000}]),
    );
    let mut server = fleet.server("codex");
    let started = server.call(7, "copilot", json!({"prompt":"check", "wait": false}));
    let handle = serde_json::from_str::<Value>(crate::common::text(&started)).unwrap()["handle"]
        .as_str()
        .unwrap()
        .to_owned();
    let until = std::time::Instant::now() + crate::common::WAIT;
    while !ready.exists() {
        assert!(std::time::Instant::now() < until, "the stub did not start");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let cancel = server.call(8, "cancel", json!({"handle": handle}));
    let cancel: Value = serde_json::from_str(crate::common::text(&cancel)).unwrap();
    assert_eq!(cancel["cancel_requested"], true, "{cancel}");
    let awaited = server.call(9, "await", json!({"handles": [handle]}));
    let item = &serde_json::from_str::<Value>(crate::common::text(&awaited)).unwrap()["results"][0];
    assert_eq!(item["state"], "cancelled", "{item}");
    assert_observed_failure(&item["result"], "cancellation", "");
    assert!(item["result"]["reported"]["content"].is_null(), "{item}");
}

#[test]
fn a_nested_result_does_not_start_the_grace() {
    // A subagent's result arrives mid-turn, and the main turn goes on past the grace.
    let fleet = Fleet::new(&["copilot"]);
    let before = stream(&[
        json!({"type":"assistant.turn_start","data":{"turnId":"current"}}),
        json!({"type":"result","exitCode":0,"sessionId":SESSION,"parentToolCallId":"tool"}),
    ]) + "\n";
    let after = stream(&[
        json!({"type":"assistant.message","data":{"turnId":"current","content":"Done.","toolRequests":[]}}),
        json!({"type":"assistant.turn_end","data":{"turnId":"current"}}),
        json!({"type":"result","exitCode":0,"sessionId":SESSION}),
    ]);
    fleet.script(
        "copilot",
        json!([{"stdout": before, "sleep_ms": 1_500, "after_sleep_stdout": after}]),
    );
    let mut server = server_with_short_grace(&fleet, "codex");
    let result = call(&mut server, "copilot", json!({"prompt":"check"}));
    assert_eq!(result["observed"]["state"], "finished", "{result}");
    assert_eq!(
        result["observed"]["attempts"][0]["exit_code"], 0,
        "{result}"
    );
    assert_eq!(result["reported"]["content"], "Done.");
    assert!(result["reported"]["diagnostic"].is_null(), "{result}");
    assert!(server.finish().0.success());
}

#[test]
fn a_late_exit_with_oversized_stderr_keeps_its_sentence_and_leaves_the_excerpt_out() {
    let fleet = Fleet::new(&["copilot"]);
    let stderr = "shutdown noise\n".repeat((4 << 20) / 15 + 64);
    fleet.script(
        "copilot",
        json!([{"code":1,"stdout":completed_turn(&[], 0),"stderr":stderr}]),
    );
    let mut server = fleet.server("codex");
    let kept = call(&mut server, "copilot", json!({"prompt":"check"}));
    assert!(kept["failure"].is_null(), "{kept}");
    assert_eq!(kept["observed"]["state"], "finished", "{kept}");
    assert_eq!(kept["reported"]["content"], "Done.", "{kept}");
    assert_eq!(
        kept["reported"]["diagnostic"],
        "Copilot exited with status 1 after it reported a completed turn. Its standard error exceeded the capture limit and is not shown.",
        "{kept}"
    );
    assert_eq!(kept["observed"]["redacted"], false, "{kept}");
    assert!(
        kept["observed"]["attempts"][0]["stderr_bytes"]
            .as_u64()
            .unwrap()
            > 4 << 20,
        "{kept}"
    );
    assert!(
        kept["not_claimed"]
            .to_string()
            .contains("Whether it did any work after that turn"),
        "{kept}"
    );
}
