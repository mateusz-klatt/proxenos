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

    let late_exit = call(&mut server, "copilot", json!({"prompt":"check"}));
    assert_observed_failure(&late_exit, "abnormal_exit", "exit code 1");
}

#[test]
fn an_unrelated_query_error_does_not_replace_the_exit_diagnostic() {
    let fleet = Fleet::new(&["copilot"]);
    let earlier = json!({"type":"session.error","data":{"turnId":"prior","errorType":"query","statusCode":503,"message":"earlier outage"}});
    let start = json!({"type":"assistant.turn_start","data":{"turnId":"current"}});
    let child = json!({"type":"session.error","agentId":"subagent","data":{"turnId":"current","errorType":"query","statusCode":503,"message":"child outage"}});
    let nested = json!({"type":"session.error","parentToolCallId":"tool","data":{"turnId":"current","errorType":"query","statusCode":503,"message":"nested outage"}});
    let unidentified = json!({"type":"session.error","data":{"errorType":"query","statusCode":503,"message":"unidentified turn outage"}});
    let other_status = json!({"type":"session.error","data":{"turnId":"current","errorType":"query","statusCode":404,"message":"model not found"}});
    let terminal = json!({"type":"result","exitCode":1,"sessionId":SESSION});
    let unrelated = stream(&[
        earlier.clone(),
        start.clone(),
        other_status,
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
    let exit = call(&mut server, "copilot", json!({"prompt":"check"}));
    assert_observed_failure(&exit, "abnormal_exit", "exit code 8");
    assert!(exit["reported"]["content"].is_null());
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
