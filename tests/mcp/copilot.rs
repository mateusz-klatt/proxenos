use serde_json::{Value, json};

use crate::common::text;
use crate::provider_support::{
    AUTHENTICATION_DIAGNOSTIC, AUTHENTICATION_FAILURE_MESSAGE, Fleet, WITHHELD_DIAGNOSTIC,
    WITHHELD_FAILURE_MESSAGE, assert_observed_failure, assert_reported_failure, call,
};

const START: &str = include_str!("../fixtures/copilot/captured-start-suffix.stdout.jsonl");
const REPLY: &str = include_str!("../fixtures/copilot/captured-reply-suffix.stdout.jsonl");
const LOGIN_OUT: &str = include_str!("../fixtures/copilot/captured-missing-login.stdout.jsonl");
const LOGIN_ERR: &str = include_str!("../fixtures/copilot/captured-missing-login.stderr.txt");
const UNKNOWN_ERR: &str = include_str!("../fixtures/copilot/captured-unknown-session.stderr.txt");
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
    let answer = START.trim_end_matches('\n').rsplit_once('\n').unwrap().0;
    let only_terminal_retained = format!(
        "{}\n{answer}\n{}\n{terminal}\n",
        " ".repeat(1 << 20),
        " ".repeat(3 << 20),
    );
    fleet.script(
        "copilot",
        json!([
            {"stdout":stdout},
            {"code":1,"stdout":stdout,"stderr":stderr},
            {"stdout":format!("{stdout}{terminal}\n")},
            {"stdout":only_terminal_retained}
        ]),
    );
    let mut server = fleet.server("codex");
    let result = call(&mut server, "copilot", json!({"prompt":"check"}));
    assert_observed_failure(&result, "capture", "capture limit");
    let attempt = &result["observed"]["attempts"][0];
    assert_eq!(attempt["stdout_bytes"], stdout.len());
    assert_eq!(attempt["stdout_captured"], 4 << 20);
    assert!(result["reported"]["content"].is_null());
    assert!(result["reported"]["thread_id"].is_null());
    let failed = call(&mut server, "copilot", json!({"prompt":"check"}));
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

    let missing = call(&mut server, "copilot", json!({"prompt":"answer elided"}));
    assert_observed_failure(&missing, "capture", "capture limit");
    assert!(missing["reported"]["content"].is_null());

    let missing = call(
        &mut server,
        "copilot",
        json!({"prompt":"single terminal result"}),
    );
    assert_observed_failure(&missing, "capture", "capture limit");
    assert!(missing["reported"]["content"].is_null());
    assert!(missing["reported"]["thread_id"].is_null());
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
        {"code":8,"stdout":stream(&[start,message,result])}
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
    fleet.assert_steps_remaining("copilot", 0);
}

#[test]
fn copilot_completion_requires_one_terminal_main_session_result() {
    let fleet = Fleet::new(&["copilot"]);
    let session_start = json!({"type":"session.start","data":{"sessionId":SESSION}});
    let answer = stream(&[
        session_start,
        json!({"type":"assistant.turn_start","data":{"turnId":"main"}}),
        json!({"type":"assistant.message","data":{"turnId":"main","content":"Final answer.","toolRequests":[]}}),
        json!({"type":"assistant.turn_end","data":{"turnId":"main"}}),
    ]);
    let result = json!({"type":"result","exitCode":0,"sessionId":SESSION});
    let subagent_result =
        json!({"type":"result","exitCode":0,"sessionId":SESSION,"agentId":"subagent"});
    let child_result =
        json!({"type":"result","exitCode":0,"sessionId":SESSION,"parentToolCallId":"tool"});
    let nested_child_result = json!({"type":"result","exitCode":0,"sessionId":SESSION,"data":{"parentToolCallId":"tool"}});
    let unidentified_result = json!({"type":"result","exitCode":0});
    let idle = json!({"type":"assistant.idle"});
    let invalid_streams = [
        format!("{result}\n{answer}"),
        format!("{answer}\n{result}\n{idle}"),
        format!("{answer}\n{result}\n{result}"),
        format!("{answer}\n{subagent_result}"),
        format!("{answer}\n{child_result}"),
        format!("{answer}\n{nested_child_result}"),
        format!("{answer}\n{unidentified_result}"),
    ];
    let steps: Vec<_> = [0, 1]
        .into_iter()
        .flat_map(|code| {
            invalid_streams
                .iter()
                .map(move |stdout| json!({"stdout": stdout, "code": code}))
        })
        .collect();
    fleet.script("copilot", json!(steps));
    let mut server = fleet.server("codex");

    for (index, _) in steps.iter().enumerate() {
        let response = call(
            &mut server,
            "copilot",
            json!({"prompt": "Verify terminal result"}),
        );
        assert_eq!(
            response["observed"]["state"], "failed",
            "{index}: {response}"
        );
        assert!(
            response["reported"]["content"].is_null(),
            "{index}: {response}"
        );
        assert!(
            response["reported"]["thread_id"].is_null(),
            "{index}: {response}"
        );
    }
    fleet.assert_steps_remaining("copilot", 0);
}

#[test]
fn captured_local_backend_503_reports_a_transport_failure() {
    let stdout = include_str!("../fixtures/copilot/captured-local-503-suffix.stdout.jsonl");
    let fleet = Fleet::new(&["copilot"]);
    fleet.script("copilot", json!([{"stdout": stdout, "code": 1}]));
    let mut server = fleet.server("codex");

    let response = call(
        &mut server,
        "copilot",
        json!({"prompt": "Return the fixed answer."}),
    );
    assert_reported_failure(
        &response,
        Some(("abnormal_exit", "exit code 1")),
        "transport",
        "503 Local fixture service unavailable",
    );
    assert_eq!(
        response["reported"]["thread_id"],
        "0db61a65-d7f8-493d-89f6-8f2bca30c79c"
    );
    assert!(response["reported"]["content"].is_null(), "{response}");
    assert!(
        response["reported"]["diagnostic"]
            .as_str()
            .is_some_and(|diagnostic| diagnostic.contains("retried 5 times")),
        "{response}"
    );
}

#[test]
fn session_error_classifies_transport_and_backend_failures_and_surfaces_diagnostic() {
    let fleet = Fleet::new(&["copilot"]);
    let session_start = json!({"type":"session.start","data":{"sessionId":SESSION}});
    let turn0_start = json!({"type":"assistant.turn_start","data":{"turnId":"0"}});
    let turn0_tool = json!({"type":"assistant.message","data":{"turnId":"0","content":"","toolRequests":[{"name":"view"}]}});
    let turn0_end = json!({"type":"assistant.turn_end","data":{"turnId":"0"}});
    let turn1_start = json!({"type":"assistant.turn_start","data":{"turnId":"1"}});
    let turn1_end = json!({"type":"assistant.turn_end","data":{"turnId":"1"}});
    let fail_result = json!({"type":"result","exitCode":1,"sessionId":SESSION});
    let ok_result = json!({"type":"result","exitCode":0,"sessionId":SESSION});

    // Synthetic JSONL event sequences matching the session.error shapes observed in Copilot
    // 1.0.105–1.0.117 session stores (transport timeout, 502/503, quota, auth, refusal, 400).
    let transport_timeout_msg = "Execution failed: Failed to get response from the AI model; retried 5 times (total retry wait time: 23.00 seconds) Last error: error sending request for url (https://api.individual.githubcopilot.com/chat/completions): client error (Connect): operation timed out [ETIMEDOUT]";
    let transport_timeout = stream(&[
        session_start.clone(),
        turn0_start.clone(),
        turn0_tool.clone(),
        turn0_end.clone(),
        turn1_start.clone(),
        turn1_end.clone(),
        json!({"type":"session.error","data":{"errorType":"query","message":transport_timeout_msg,"turnId":"1"}}),
        fail_result.clone(),
    ]);
    let transport_structured = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_end.clone(),
        json!({"type":"session.error","data":{"errorType":"transport","statusCode":502}}),
    ]);
    let transport_503 = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_end.clone(),
        json!({"type":"session.error","data":{"errorType":"query","errorCode":"service_unavailable","statusCode":503,"message":"Upstream gateway 503 Service Unavailable"}}),
        fail_result.clone(),
    ]);
    let quota_error = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_end.clone(),
        json!({"type":"session.error","data":{"errorType":"quota","errorCode":"quota_exceeded","statusCode":402,"message":"You have exceeded your monthly quota. Resets at 2030-05-01T00:00:00Z."}}),
        fail_result.clone(),
    ]);
    let auth_error = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_end.clone(),
        json!({"type":"session.error","data":{"errorType":"authorization","statusCode":401,"message":"Authorization error, you may need to run /login (Request ID: EB03:0000)"}}),
        fail_result.clone(),
    ]);
    let refusal_error = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_end.clone(),
        json!({"type":"session.error","data":{"errorType":"query","errorCode":"content_policy_violation","message":"Output blocked by content policy."}}),
        fail_result.clone(),
    ]);
    let effort_400 = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_end.clone(),
        json!({"type":"session.error","data":{"errorType":"network","statusCode":400,"message":"Execution failed: Reasoning effort 'none' is not supported for model 'gemini-3.8-flash'."}}),
        fail_result.clone(),
    ]);
    let empty_error = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_end.clone(),
        json!({"type":"session.error","data":{}}),
        ok_result,
    ]);
    let tainted_transport = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_end.clone(),
        json!({"type":"session.error","data":{"errorType":"transport","message":"Connect failed via https://proxy.example.invalid/login?token=secret-tok-123 [ECONNREFUSED]"}}),
        fail_result.clone(),
    ]);
    let wrapped_400 = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_end.clone(),
        json!({"type":"session.error","data":{"errorType":"query","message":"Execution failed: CAPIError: 400 Bad Request [ECONNREFUSED]"}}),
        fail_result.clone(),
    ]);
    let capi_502 = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_end.clone(),
        json!({"type":"session.error","data":{"errorType":"query","message":"Execution failed: Failed to get response from the AI model; CAPIError: 502 Bad Gateway"}}),
        fail_result.clone(),
    ]);
    let status_429 = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_end.clone(),
        json!({"type":"session.error","data":{"statusCode":429,"message":"Limit hit"}}),
        fail_result.clone(),
    ]);
    let type_rate_limit = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_end.clone(),
        json!({"type":"session.error","data":{"errorType":"rate_limit","message":"Slow down"}}),
        fail_result.clone(),
    ]);
    let status_403 = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_end.clone(),
        json!({"type":"session.error","data":{"statusCode":403,"message":"Access denied"}}),
        fail_result.clone(),
    ]);
    let text_rate_limit = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_end.clone(),
        json!({"type":"session.error","data":{"message":"You hit the rate limit. Try again at 2030-06-01T00:00:00Z."}}),
        fail_result.clone(),
    ]);
    let tainted_fields_only = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_end.clone(),
        json!({"type":"session.error","data":{"errorType":"AKIAIOSFODNN7EXAMPLE","errorCode":"AIzaSySecret123456"}}),
        fail_result.clone(),
    ]);
    let cased_fields_only = stream(&[
        session_start,
        turn1_start,
        turn1_end,
        json!({"type":"session.error","data":{"errorType":"CustomError","errorCode":"BadTokenFormat"}}),
        fail_result.clone(),
    ]);
    let capi_408 = stream(&[
        json!({"type":"session.error","data":{"message":"CAPIError: 408 Request Timeout"}}),
        fail_result,
    ]);

    fleet.script(
        "copilot",
        json!([
            {"code": 1, "stdout": transport_timeout},
            {"code": 1, "stdout": transport_structured},
            {"code": 1, "stdout": transport_503, "stderr": "Warning: proxy reset\n"},
            {"code": 1, "stdout": quota_error},
            {"code": 1, "stdout": auth_error},
            {"code": 1, "stdout": refusal_error},
            {"code": 1, "stdout": effort_400},
            {"code": 0, "stdout": empty_error},
            {"code": 1, "stdout": transport_timeout},
            {"code": 1, "stdout": tainted_transport, "stderr": "Bearer copilot-secret-bearer-999\n"},
            {"code": 1, "stdout": transport_timeout},
            {"code": 1, "stdout": wrapped_400},
            {"code": 1, "stdout": capi_502},
            {"code": 1, "stdout": status_429},
            {"code": 1, "stdout": type_rate_limit},
            {"code": 1, "stdout": status_403},
            {"code": 1, "stdout": text_rate_limit},
            {"code": 1, "stdout": tainted_fields_only},
            {"code": 1, "stdout": cased_fields_only},
            {"code": 1, "stdout": capi_408}
        ]),
    );

    let mut server = fleet.server("codex");

    // 1. Observed Copilot transport failure shape sets failure.kind=transport, thread_id, and diagnostic.
    let timeout_res = call(&mut server, "copilot", json!({"prompt": "review"}));
    assert_reported_failure(
        &timeout_res,
        Some(("abnormal_exit", "exit code 1")),
        "transport",
        "ETIMEDOUT",
    );
    assert_eq!(
        timeout_res["reported"]["thread_id"], SESSION,
        "{timeout_res}"
    );
    assert!(
        timeout_res["reported"]["content"].is_null(),
        "{timeout_res}"
    );
    assert_eq!(
        timeout_res["reported"]["diagnostic"], transport_timeout_msg,
        "{timeout_res}"
    );
    assert_eq!(timeout_res["observed"]["redacted"], false, "{timeout_res}");

    // 2. Transport failure without terminal `result` uses `session.start` ID and structured details.
    let structured_res = call(&mut server, "copilot", json!({"prompt": "502"}));
    assert_reported_failure(
        &structured_res,
        Some(("abnormal_exit", "exit code 1")),
        "transport",
        "transport, status 502",
    );
    assert_eq!(structured_res["reported"]["thread_id"], SESSION);
    assert_eq!(
        structured_res["reported"]["diagnostic"],
        "Copilot session error (transport, status 502)."
    );

    // 3. Non-empty stderr appends to the session.error diagnostic rather than overwriting it.
    let err_503 = call(&mut server, "copilot", json!({"prompt": "503"}));
    assert_reported_failure(
        &err_503,
        Some(("abnormal_exit", "exit code 1")),
        "transport",
        "503 Service Unavailable",
    );
    let diag_503 = err_503["reported"]["diagnostic"].as_str().unwrap();
    assert!(
        diag_503.contains("503 Service Unavailable") && diag_503.contains("Warning: proxy reset"),
        "{err_503}"
    );

    // 4. Quota session.error classifies as quota with reset_at.
    let quota_res = call(&mut server, "copilot", json!({"prompt": "quota"}));
    assert_reported_failure(
        &quota_res,
        Some(("abnormal_exit", "exit code 1")),
        "quota",
        "monthly quota",
    );
    assert_eq!(quota_res["failure"]["reset_at"], "2030-05-01T00:00:00Z");
    assert!(
        quota_res["reported"]["diagnostic"]
            .as_str()
            .unwrap()
            .contains("monthly quota")
    );

    // 5. Authorization session.error uses fixed authentication messages and omits thread_id.
    let auth_res = call(&mut server, "copilot", json!({"prompt": "auth"}));
    assert_reported_failure(
        &auth_res,
        Some(("abnormal_exit", "exit code 1")),
        "authentication",
        AUTHENTICATION_FAILURE_MESSAGE,
    );
    assert!(auth_res["reported"]["thread_id"].is_null(), "{auth_res}");
    assert_eq!(
        auth_res["reported"]["diagnostic"],
        AUTHENTICATION_DIAGNOSTIC
    );
    assert!(!auth_res.to_string().contains("EB03:0000"), "{auth_res}");

    // 6. Refusal session.error classifies as refusal.
    let refusal_res = call(&mut server, "copilot", json!({"prompt": "refusal"}));
    assert_reported_failure(
        &refusal_res,
        Some(("abnormal_exit", "exit code 1")),
        "refusal",
        "content policy",
    );

    // 7. A structured 400 remains unknown even when the error type is network.
    let bad_req = call(&mut server, "copilot", json!({"prompt": "effort"}));
    assert_reported_failure(
        &bad_req,
        Some(("abnormal_exit", "exit code 1")),
        "unknown",
        "Reasoning effort 'none'",
    );
    assert!(
        bad_req["reported"]["diagnostic"]
            .as_str()
            .unwrap()
            .contains("gemini-3.8-flash")
    );

    // 8. Empty session.error still surfaces even if Copilot exited 0 with result exitCode=0.
    let empty_res = call(&mut server, "copilot", json!({"prompt": "empty error"}));
    assert_reported_failure(&empty_res, None, "unknown", "empty session error");
    assert_eq!(empty_res["reported"]["thread_id"], SESSION);
    assert_eq!(
        empty_res["reported"]["diagnostic"],
        "Copilot emitted an empty session error."
    );

    // 9. Foreign session UUID on reply does not leak into reported.thread_id on session.error.
    let foreign_res = call(
        &mut server,
        "copilot-reply",
        json!({"prompt": "reply", "thread_id": ABSENT, "cwd": fleet.root, "mode": "advisory", "access": "full"}),
    );
    assert_reported_failure(
        &foreign_res,
        Some(("abnormal_exit", "exit code 1")),
        "transport",
        "ETIMEDOUT",
    );
    assert!(
        foreign_res["reported"]["thread_id"].is_null(),
        "{foreign_res}"
    );

    // 10. Secret-bearing session.error and stderr are withheld through D2 redaction.
    let redacted_res = call(&mut server, "copilot", json!({"prompt": "tainted"}));
    assert_reported_failure(
        &redacted_res,
        Some(("abnormal_exit", "exit code 1")),
        "transport",
        WITHHELD_FAILURE_MESSAGE,
    );
    assert_eq!(redacted_res["reported"]["diagnostic"], WITHHELD_DIAGNOSTIC);
    assert_eq!(redacted_res["observed"]["redacted"], true, "{redacted_res}");
    let raw = redacted_res.to_string();
    assert!(
        !raw.contains("secret-tok-123") && !raw.contains("copilot-secret-bearer-999"),
        "{raw}"
    );

    // 11. Background wait:false + await preserves transport kind and diagnostic.
    let started = server.call(
        20,
        "copilot",
        json!({"prompt": "bg transport", "wait": false}),
    );
    assert_ne!(started["result"]["isError"], true, "{started}");
    let handle = serde_json::from_str::<Value>(text(&started)).unwrap()["handle"]
        .as_str()
        .unwrap()
        .to_owned();
    let awaited = server.call(
        21,
        "await",
        json!({"handles": [handle], "condition": "all"}),
    );
    let item = &serde_json::from_str::<Value>(text(&awaited)).unwrap()["results"][0]["result"];
    assert_reported_failure(
        item,
        Some(("abnormal_exit", "exit code 1")),
        "transport",
        "ETIMEDOUT",
    );
    assert_eq!(item["reported"]["diagnostic"], transport_timeout_msg);

    // 12. Wrapped CAPIError: 400 stays unknown despite a network marker.
    let wrapped_400_res = call(&mut server, "copilot", json!({"prompt": "wrapped 400"}));
    assert_reported_failure(
        &wrapped_400_res,
        Some(("abnormal_exit", "exit code 1")),
        "unknown",
        "CAPIError: 400",
    );

    // 13. Text fallback classifies explicit CAPIError 5xx as transport.
    let capi_502_res = call(&mut server, "copilot", json!({"prompt": "capi 502"}));
    assert_reported_failure(
        &capi_502_res,
        Some(("abnormal_exit", "exit code 1")),
        "transport",
        "CAPIError: 502",
    );

    // 14. Structured statusCode 429 classifies as quota.
    let res_429 = call(&mut server, "copilot", json!({"prompt": "429"}));
    assert_reported_failure(
        &res_429,
        Some(("abnormal_exit", "exit code 1")),
        "quota",
        "Limit hit",
    );

    // 15. Structured errorType rate_limit classifies as quota.
    let res_rate_limit = call(&mut server, "copilot", json!({"prompt": "rate_limit"}));
    assert_reported_failure(
        &res_rate_limit,
        Some(("abnormal_exit", "exit code 1")),
        "quota",
        "Slow down",
    );

    // 16. A bare 403 has no authentication evidence.
    let res_403 = call(&mut server, "copilot", json!({"prompt": "403"}));
    assert_reported_failure(
        &res_403,
        Some(("abnormal_exit", "exit code 1")),
        "unknown",
        "Access denied",
    );
    assert_eq!(res_403["reported"]["thread_id"], SESSION);
    assert_eq!(res_403["reported"]["diagnostic"], "Access denied");

    // 17. Text-only quota wording classifies as quota and extracts reset_at.
    let res_text_rate = call(&mut server, "copilot", json!({"prompt": "text rate"}));
    assert_reported_failure(
        &res_text_rate,
        Some(("abnormal_exit", "exit code 1")),
        "quota",
        "rate limit",
    );
    assert_eq!(res_text_rate["failure"]["reset_at"], "2030-06-01T00:00:00Z");

    // 18. Secret-looking errorType/errorCode values keep original case so D2 redaction catches them.
    let res_tainted_fields = call(&mut server, "copilot", json!({"prompt": "secret fields"}));
    assert_reported_failure(
        &res_tainted_fields,
        Some(("abnormal_exit", "exit code 1")),
        "unknown",
        WITHHELD_FAILURE_MESSAGE,
    );
    assert_eq!(
        res_tainted_fields["reported"]["diagnostic"],
        WITHHELD_DIAGNOSTIC
    );
    assert_eq!(
        res_tainted_fields["observed"]["redacted"], true,
        "{res_tainted_fields}"
    );
    let fields_raw = res_tainted_fields.to_string();
    assert!(
        !fields_raw.contains("AKIAIOSFODNN7EXAMPLE") && !fields_raw.contains("AIzaSySecret123456"),
        "{fields_raw}"
    );

    // 19. Untainted errorType/errorCode fallback diagnostics preserve their original casing.
    let res_cased_fields = call(&mut server, "copilot", json!({"prompt": "cased fields"}));
    assert_reported_failure(
        &res_cased_fields,
        Some(("abnormal_exit", "exit code 1")),
        "unknown",
        "CustomError, BadTokenFormat",
    );
    assert_eq!(
        res_cased_fields["reported"]["diagnostic"],
        "Copilot session error (CustomError, BadTokenFormat)."
    );

    let wrapped_timeout = call(&mut server, "copilot", json!({"prompt": "wrapped 408"}));
    assert_reported_failure(
        &wrapped_timeout,
        Some(("abnormal_exit", "exit code 1")),
        "transport",
        "CAPIError: 408",
    );

    fleet.assert_steps_remaining("copilot", 0);
}

#[test]
fn completed_turn_with_late_nonzero_exit_returns_answer_preserves_exit_code_and_redacts_diagnostic()
{
    let fleet = Fleet::new(&["copilot"]);
    let session_start = json!({"type":"session.start","data":{"sessionId":SESSION}});
    let turn0_start = json!({"type":"assistant.turn_start","data":{"turnId":"0"}});
    let turn0_tool = json!({"type":"assistant.message","data":{"turnId":"0","content":"working","toolRequests":[{"name":"bash"}]}});
    let turn0_end = json!({"type":"assistant.turn_end","data":{"turnId":"0"}});
    let turn1_start = json!({"type":"assistant.turn_start","data":{"turnId":"1"}});
    let turn1_msg = |answer: &str| json!({"type":"assistant.message","data":{"turnId":"1","model":"gpt-6.2-sol","content":answer,"toolRequests":[]}});
    let turn1_end = json!({"type":"assistant.turn_end","data":{"turnId":"1"}});
    let ok_result =
        json!({"type":"result","exitCode":0,"sessionId":SESSION,"usage":{"premiumRequests":1}});
    let fail_result = json!({"type":"result","exitCode":1,"sessionId":SESSION});

    let completed_with_result = stream(&[
        session_start.clone(),
        turn0_start.clone(),
        turn0_tool.clone(),
        turn0_end.clone(),
        turn1_start.clone(),
        turn1_msg("Done and pushed."),
        turn1_end.clone(),
        ok_result.clone(),
    ]);
    let completed_without_result = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_msg("Reply verified."),
        turn1_end.clone(),
    ]);
    let recovered_after_prior_error = stream(&[
        session_start.clone(),
        turn0_start,
        turn0_end,
        json!({"type":"session.error","data":{"errorType":"transport","message":"transient drop"}}),
        turn1_start.clone(),
        turn1_msg("Recovered answer."),
        turn1_end.clone(),
        ok_result.clone(),
    ]);
    let completed_clean_stderr = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_msg("Clean stderr answer."),
        turn1_end.clone(),
        ok_result.clone(),
    ]);
    let completed_secret_stderr = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_msg("Secret stderr answer."),
        turn1_end.clone(),
        ok_result.clone(),
    ]);
    let completed_truncated_stderr = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_msg("Truncated stderr answer."),
        turn1_end.clone(),
        ok_result.clone(),
    ]);
    let completed_bg = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_msg("Background late exit answer."),
        turn1_end.clone(),
        ok_result.clone(),
    ]);

    // Negative boundaries that must not be treated as a completed turn on non-zero exit.
    let subagent_only = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        json!({"type":"assistant.message","agentId":"sub","data":{"turnId":"1","content":"subagent answer","toolRequests":[]}}),
        turn1_end.clone(),
        ok_result.clone(),
    ]);
    let post_answer_error = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_msg("Premature answer."),
        turn1_end.clone(),
        json!({"type":"session.error","data":{"errorType":"transport","message":"Late transport failure"}}),
        ok_result.clone(),
    ]);
    let aborted_turn = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_msg("Partial answer before abort."),
        json!({"type":"abort","data":{"reason":"user_initiated"}}),
        turn1_end.clone(),
        ok_result.clone(),
    ]);
    let missing_turn_end = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_msg("Unclosed turn."),
        ok_result.clone(),
    ]);
    let tool_only = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        json!({"type":"assistant.message","data":{"turnId":"1","content":"running tool","toolRequests":[{"name":"bash"}]}}),
        turn1_end.clone(),
        ok_result.clone(),
    ]);
    let result_exit_one = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_msg("Answer before result exit 1."),
        turn1_end.clone(),
        fail_result.clone(),
    ]);
    let result_float_exit = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_msg("Float result exit code."),
        turn1_end.clone(),
        json!({"type":"result","exitCode":0.0,"sessionId":SESSION}),
    ]);
    let result_null_exit = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_msg("Null result exit code."),
        turn1_end.clone(),
        json!({"type":"result","exitCode":null,"sessionId":SESSION}),
    ]);
    let (completed_turn, terminal) = completed_with_result.rsplit_once('\n').unwrap();
    let malformed_after_answer = format!("{completed_turn}\n{{malformed json\n{terminal}\n");
    let conflicting_results_fail_first = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_msg("Conflicting results fail first."),
        turn1_end.clone(),
        fail_result.clone(),
        ok_result.clone(),
    ]);
    let conflicting_results_ok_first = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_msg("Conflicting results ok first."),
        turn1_end.clone(),
        ok_result.clone(),
        fail_result,
    ]);
    let conflicting_ids = stream(&[
        json!({"type":"session.start","data":{"sessionId":ABSENT}}),
        turn1_start.clone(),
        turn1_msg("Conflicting id answer."),
        turn1_end.clone(),
        ok_result.clone(),
    ]);
    let duplicate_start_conflict = stream(&[
        session_start,
        json!({"type":"session.start","data":{"sessionId":ABSENT}}),
        turn1_start,
        turn1_msg("Duplicate start conflict."),
        turn1_end,
        ok_result,
    ]);

    let truncated_stderr = format!("Warning before flood\n{}", "x".repeat((4 << 20) + 64));

    fleet.script(
        "copilot",
        json!([
            {"code": 1, "stdout": completed_with_result.clone()},
            {"code": 1, "stdout": completed_without_result.clone()},
            {"code": 1, "stdout": completed_with_result.clone()},
            {"code": 8, "stdout": completed_with_result.clone()},
            {"code": 1, "stdout": recovered_after_prior_error},
            {"code": 1, "stdout": completed_clean_stderr, "stderr": "Telemetry endpoint unreachable\n"},
            {"code": 1, "stdout": completed_secret_stderr, "stderr": "Sign in at https://github.com/login/device and enter code: ABCD-1234\n"},
            {"code": 1, "stdout": completed_truncated_stderr, "stderr": truncated_stderr},
            {"code": 1, "stdout": completed_bg},
            {"code": 1, "stdout": subagent_only},
            {"code": 1, "stdout": post_answer_error},
            {"code": 1, "stdout": aborted_turn},
            {"code": 1, "stdout": missing_turn_end},
            {"code": 1, "stdout": tool_only},
            {"code": 1, "stdout": result_exit_one},
            {"code": 1, "stdout": result_float_exit},
            {"code": 0, "stdout": result_null_exit},
            {"code": 1, "stdout": malformed_after_answer},
            {"code": 1, "stdout": conflicting_results_fail_first},
            {"code": 0, "stdout": conflicting_results_ok_first},
            {"code": 1, "stdout": conflicting_ids},
            {"code": 1, "stdout": duplicate_start_conflict},
            {"code": 1, "stdout": completed_with_result},
            {"code": 1, "stdout": completed_without_result}
        ]),
    );

    let mut server = fleet.server("codex");

    // 1. Late exit 1 with completed final answer and result(exitCode=0) finishes and persists D19 start.
    let late1 = call(
        &mut server,
        "copilot",
        json!({"prompt": "finish task", "cwd": fleet.root, "mode": "implementation", "access": "full"}),
    );
    assert_eq!(late1["observed"]["state"], "finished", "{late1}");
    assert!(late1["failure"].is_null(), "{late1}");
    assert!(late1["observed"]["failure"].is_null(), "{late1}");
    assert_eq!(late1["observed"]["attempts"][0]["exit_code"], 1, "{late1}");
    assert_eq!(late1["reported"]["thread_id"], SESSION);
    assert_eq!(late1["reported"]["content"], "Done and pushed.");
    assert_eq!(late1["reported"]["model"], "gpt-6.2-sol");
    assert_eq!(late1["reported"]["usage"], json!({"premium_requests": 1}));
    assert_eq!(late1["observed"]["redacted"], false);
    assert!(
        late1["reported"]["diagnostic"]
            .as_str()
            .unwrap()
            .contains("status 1"),
        "{late1}"
    );
    assert!(
        late1["not_claimed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item
                .as_str()
                .is_some_and(|s| s.contains("late non-zero exit"))),
        "{late1}"
    );

    // 2. Reply omits cwd/access/mode (proving D19 saved the start): completed turn without
    // terminal `result` fails as abnormal_exit, whereas one with result(exitCode=0) succeeds.
    let reply_no_result = call(
        &mut server,
        "copilot-reply",
        json!({"prompt": "confirm", "thread_id": SESSION}),
    );
    assert_observed_failure(&reply_no_result, "abnormal_exit", "exit code 1");
    assert!(reply_no_result["reported"]["content"].is_null());

    let reply_with_result = call(
        &mut server,
        "copilot-reply",
        json!({"prompt": "confirm with result", "thread_id": SESSION}),
    );
    assert_eq!(
        reply_with_result["observed"]["state"], "finished",
        "{reply_with_result}"
    );
    assert_eq!(reply_with_result["observed"]["attempts"][0]["exit_code"], 1);
    assert_eq!(reply_with_result["reported"]["content"], "Done and pushed.");
    assert_eq!(
        reply_with_result["reported"]["usage"],
        json!({"premium_requests": 1})
    );
    assert!(
        reply_with_result["reported"]["diagnostic"]
            .as_str()
            .unwrap()
            .contains("status 1"),
        "{reply_with_result}"
    );

    // 3. Exit code 8 is preserved in observed and diagnostic.
    let late8 = call(&mut server, "copilot", json!({"prompt": "exit 8"}));
    assert_eq!(late8["observed"]["state"], "finished", "{late8}");
    assert_eq!(late8["observed"]["attempts"][0]["exit_code"], 8);
    assert!(
        late8["reported"]["diagnostic"]
            .as_str()
            .unwrap()
            .contains("status 8"),
        "{late8}"
    );

    // 4. Prior turn error recovered by a subsequent completed turn still finishes on late exit 1.
    let recovered = call(&mut server, "copilot", json!({"prompt": "recovered"}));
    assert_eq!(recovered["observed"]["state"], "finished", "{recovered}");
    assert_eq!(recovered["reported"]["content"], "Recovered answer.");

    // 5. Clean stderr appends to the late-exit diagnostic without withholding.
    let clean_diag = call(&mut server, "copilot", json!({"prompt": "clean stderr"}));
    assert_eq!(clean_diag["observed"]["state"], "finished", "{clean_diag}");
    assert_eq!(clean_diag["observed"]["redacted"], false);
    let diag_text = clean_diag["reported"]["diagnostic"].as_str().unwrap();
    assert!(
        diag_text.contains("status 1") && diag_text.contains("Telemetry endpoint unreachable"),
        "{clean_diag}"
    );

    // 6. Secret-bearing stderr withholds diagnostic while preserving completed content.
    let secret_diag = call(&mut server, "copilot", json!({"prompt": "secret stderr"}));
    assert_eq!(
        secret_diag["observed"]["state"], "finished",
        "{secret_diag}"
    );
    assert_eq!(secret_diag["reported"]["content"], "Secret stderr answer.");
    assert_eq!(secret_diag["reported"]["diagnostic"], WITHHELD_DIAGNOSTIC);
    assert_eq!(secret_diag["observed"]["redacted"], true);
    let secret_raw = secret_diag.to_string();
    assert!(
        !secret_raw.contains("ABCD-1234") && !secret_raw.contains("github.com/login/device"),
        "{secret_raw}"
    );

    // 7. Truncated stderr withholds diagnostic conservatively while preserving completed content.
    let trunc_diag = call(
        &mut server,
        "copilot",
        json!({"prompt": "truncated stderr"}),
    );
    assert_eq!(trunc_diag["observed"]["state"], "finished", "{trunc_diag}");
    assert_eq!(
        trunc_diag["reported"]["content"],
        "Truncated stderr answer."
    );
    assert_eq!(trunc_diag["reported"]["diagnostic"], WITHHELD_DIAGNOSTIC);
    assert_eq!(trunc_diag["observed"]["redacted"], true);

    // 8. Background wait:false + await preserves finished state and late exit code.
    let started = server.call(30, "copilot", json!({"prompt": "bg late", "wait": false}));
    assert_ne!(started["result"]["isError"], true, "{started}");
    let handle = serde_json::from_str::<Value>(text(&started)).unwrap()["handle"]
        .as_str()
        .unwrap()
        .to_owned();
    let awaited = server.call(
        31,
        "await",
        json!({"handles": [handle], "condition": "all"}),
    );
    let bg_item = &serde_json::from_str::<Value>(text(&awaited)).unwrap()["results"][0]["result"];
    assert_eq!(bg_item["observed"]["state"], "finished", "{bg_item}");
    assert!(bg_item["failure"].is_null(), "{bg_item}");
    assert_eq!(bg_item["observed"]["attempts"][0]["exit_code"], 1);
    assert_eq!(
        bg_item["reported"]["content"],
        "Background late exit answer."
    );
    assert!(
        bg_item["reported"]["diagnostic"]
            .as_str()
            .unwrap()
            .contains("status 1"),
        "{bg_item}"
    );

    // 9. Negative boundaries: subagent-only, post-answer session.error, abort, missing turn_end, tool-only.
    let subagent_res = call(&mut server, "copilot", json!({"prompt": "subagent"}));
    assert_observed_failure(&subagent_res, "abnormal_exit", "exit code 1");
    assert!(subagent_res["reported"]["content"].is_null());

    let post_err_res = call(&mut server, "copilot", json!({"prompt": "post error"}));
    assert_reported_failure(
        &post_err_res,
        Some(("abnormal_exit", "exit code 1")),
        "transport",
        "Late transport failure",
    );
    assert!(post_err_res["reported"]["content"].is_null());

    for label in ["abort", "missing end", "tool only"] {
        let res = call(&mut server, "copilot", json!({"prompt": label}));
        assert_observed_failure(&res, "abnormal_exit", "exit code 1");
        assert!(res["reported"]["content"].is_null(), "{label}: {res}");
    }

    // 10. Non-zero/non-integer result, malformed tail, conflicting results, and foreign IDs fail.
    let res_exit1 = call(&mut server, "copilot", json!({"prompt": "result exit 1"}));
    assert_reported_failure(
        &res_exit1,
        Some(("abnormal_exit", "exit code 1")),
        "unknown",
        "reported exit code 1",
    );
    assert!(res_exit1["reported"]["content"].is_null());

    let res_float = call(&mut server, "copilot", json!({"prompt": "result float"}));
    assert_observed_failure(&res_float, "abnormal_exit", "exit code 1");
    assert!(res_float["reported"]["content"].is_null());

    let res_null = call(&mut server, "copilot", json!({"prompt": "result null"}));
    assert_observed_failure(&res_null, "unknown", "without evidence");
    assert!(res_null["reported"]["content"].is_null());

    let malformed_res = call(&mut server, "copilot", json!({"prompt": "malformed tail"}));
    assert_observed_failure(&malformed_res, "abnormal_exit", "exit code 1");
    assert!(malformed_res["reported"]["content"].is_null());

    let conflict_res_fail_first = call(
        &mut server,
        "copilot",
        json!({"prompt": "conflicting results fail first"}),
    );
    assert_reported_failure(
        &conflict_res_fail_first,
        Some(("abnormal_exit", "exit code 1")),
        "unknown",
        "conflicting result",
    );
    assert!(conflict_res_fail_first["reported"]["content"].is_null());

    let conflict_res_ok_first = call(
        &mut server,
        "copilot",
        json!({"prompt": "conflicting results ok first"}),
    );
    assert_reported_failure(
        &conflict_res_ok_first,
        None,
        "unknown",
        "conflicting result",
    );
    assert!(conflict_res_ok_first["reported"]["content"].is_null());

    let conflict_res = call(&mut server, "copilot", json!({"prompt": "conflicting"}));
    assert_reported_failure(
        &conflict_res,
        Some(("abnormal_exit", "exit code 1")),
        "unknown",
        "conflicting session",
    );
    assert!(conflict_res["reported"]["content"].is_null());

    let dup_start_res = call(&mut server, "copilot", json!({"prompt": "dup start"}));
    assert_reported_failure(
        &dup_start_res,
        Some(("abnormal_exit", "exit code 1")),
        "unknown",
        "conflicting session",
    );
    assert!(dup_start_res["reported"]["content"].is_null());

    let foreign_late = call(
        &mut server,
        "copilot-reply",
        json!({"prompt": "foreign", "thread_id": ABSENT, "cwd": fleet.root, "mode": "advisory", "access": "full"}),
    );
    assert_reported_failure(
        &foreign_late,
        Some(("abnormal_exit", "exit code 1")),
        "unknown",
        "confirm the session",
    );
    assert!(foreign_late["reported"]["content"].is_null());
    assert!(foreign_late["reported"]["thread_id"].is_null());

    let foreign_no_res = call(
        &mut server,
        "copilot-reply",
        json!({"prompt": "foreign no result", "thread_id": ABSENT, "cwd": fleet.root, "mode": "advisory", "access": "full"}),
    );
    assert_observed_failure(&foreign_no_res, "abnormal_exit", "exit code 1");
    assert!(foreign_no_res["reported"]["content"].is_null());
    assert!(foreign_no_res["reported"]["thread_id"].is_null());

    fleet.assert_steps_remaining("copilot", 0);
}

#[test]
fn late_exit_outside_the_ordinary_range_is_rejected() {
    let fleet = Fleet::new(&["copilot"]);
    let ok_stream = stream(&[
        json!({"type":"session.start","data":{"sessionId":SESSION}}),
        json!({"type":"assistant.turn_start","data":{"turnId":"1"}}),
        json!({"type":"assistant.message","data":{"turnId":"1","content":"Crashed tail.","toolRequests":[]}}),
        json!({"type":"assistant.turn_end","data":{"turnId":"1"}}),
        json!({"type":"result","exitCode":0,"sessionId":SESSION}),
    ]);
    fleet.script("copilot", json!([{"code": 137, "stdout": ok_stream}]));
    let mut server = fleet.server("codex");
    let res = call(&mut server, "copilot", json!({"prompt": "crash"}));
    assert_observed_failure(&res, "abnormal_exit", "exit code 137");
    assert!(res["reported"]["content"].is_null());
    fleet.assert_steps_remaining("copilot", 0);
}

#[test]
fn exit_zero_requires_a_completed_answer_without_a_final_abort_or_authentication_error() {
    let fleet = Fleet::new(&["copilot"]);
    let session_start = json!({"type":"session.start","data":{"sessionId":SESSION}});
    let turn0_start = json!({"type":"assistant.turn_start","data":{"turnId":"0"}});
    let turn0_end = json!({"type":"assistant.turn_end","data":{"turnId":"0"}});
    let turn1_start = json!({"type":"assistant.turn_start","data":{"turnId":"1"}});
    let turn1_end = json!({"type":"assistant.turn_end","data":{"turnId":"1"}});
    let ok_result = json!({"type":"result","exitCode":0,"sessionId":SESSION});
    let turn1_msg = |answer: &str| json!({"type":"assistant.message","data":{"turnId":"1","content":answer,"toolRequests":[]}});

    let prior_err = stream(&[
        session_start.clone(),
        turn0_start,
        json!({"type":"session.error","data":{"errorType":"transport","message":"transient upstream reset"}}),
        turn0_end,
        turn1_start.clone(),
        turn1_msg("Recovered exit-zero answer."),
        turn1_end.clone(),
        ok_result.clone(),
    ]);
    let same_turn_post_err = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_msg("Completed despite post error."),
        turn1_end.clone(),
        json!({"type":"session.error","data":{"errorType":"transport","message":"Post-answer warning [ETIMEDOUT]"}}),
        ok_result.clone(),
    ]);
    let aborted = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_msg("Partial answer before abort."),
        json!({"type":"abort","data":{"reason":"user_initiated"}}),
        turn1_end.clone(),
        ok_result.clone(),
    ]);
    let auth_event = json!({"type":"session.error","data":{"statusCode":401,"message":"Sign-in challenge: PRIVATE-AUTH-MARKER"}});
    let final_auth = stream(&[
        session_start.clone(),
        turn1_start.clone(),
        turn1_msg("Partial answer before sign-in."),
        turn1_end.clone(),
        auth_event.clone(),
        json!({"type":"session.error","data":{"errorType":"transport","message":"Later network warning"}}),
        ok_result.clone(),
    ]);
    let recovered_auth = stream(&[
        session_start.clone(),
        json!({"type":"assistant.turn_start","data":{"turnId":"0"}}),
        auth_event,
        turn1_start.clone(),
        turn1_msg("Recovered after sign-in."),
        turn1_end.clone(),
        ok_result.clone(),
    ]);
    let secret_err = stream(&[
        session_start,
        turn1_start,
        turn1_msg("Secret diagnostic answer."),
        turn1_end,
        json!({"type":"session.error","data":{"errorType":"transport","message":"Auth failed with Bearer copilot-secret-999"}}),
        ok_result,
    ]);

    fleet.script(
        "copilot",
        json!([
            {"code": 0, "stdout": prior_err},
            {"code": 0, "stdout": same_turn_post_err},
            {"code": 0, "stdout": aborted},
            {"code": 0, "stdout": final_auth},
            {"code": 0, "stdout": recovered_auth},
            {"code": 0, "stdout": secret_err}
        ]),
    );
    let mut server = fleet.server("codex");

    let prior_res = call(&mut server, "copilot", json!({"prompt": "prior err"}));
    assert_eq!(prior_res["observed"]["state"], "finished", "{prior_res}");
    assert!(prior_res["failure"].is_null(), "{prior_res}");
    assert_eq!(
        prior_res["reported"]["content"],
        "Recovered exit-zero answer."
    );
    assert_eq!(
        prior_res["reported"]["diagnostic"],
        "transient upstream reset"
    );
    assert_eq!(prior_res["observed"]["redacted"], false);

    let post_res = call(&mut server, "copilot", json!({"prompt": "post err"}));
    assert_eq!(post_res["observed"]["state"], "finished", "{post_res}");
    assert!(post_res["failure"].is_null(), "{post_res}");
    assert_eq!(
        post_res["reported"]["content"],
        "Completed despite post error."
    );
    assert_eq!(
        post_res["reported"]["diagnostic"],
        "Post-answer warning [ETIMEDOUT]"
    );
    assert_eq!(post_res["observed"]["redacted"], false);

    let abort_res = call(&mut server, "copilot", json!({"prompt": "aborted"}));
    assert_reported_failure(&abort_res, None, "unknown", "completed assistant answer");
    assert!(abort_res["reported"]["content"].is_null());
    assert!(abort_res["reported"]["diagnostic"].is_null());

    let authentication = call(&mut server, "copilot", json!({"prompt": "sign-in"}));
    assert_reported_failure(
        &authentication,
        None,
        "authentication",
        AUTHENTICATION_FAILURE_MESSAGE,
    );
    assert!(authentication["reported"]["content"].is_null());
    assert!(authentication["reported"]["thread_id"].is_null());
    assert!(!authentication.to_string().contains("PRIVATE-AUTH-MARKER"));

    let recovered = call(&mut server, "copilot", json!({"prompt": "signed in"}));
    assert_eq!(recovered["observed"]["state"], "finished", "{recovered}");
    assert_eq!(recovered["reported"]["content"], "Recovered after sign-in.");
    assert!(recovered["reported"]["diagnostic"].is_null());
    assert!(!recovered.to_string().contains("PRIVATE-AUTH-MARKER"));

    let secret_res = call(&mut server, "copilot", json!({"prompt": "secret err"}));
    assert_eq!(secret_res["observed"]["state"], "finished", "{secret_res}");
    assert!(secret_res["failure"].is_null(), "{secret_res}");
    assert_eq!(
        secret_res["reported"]["content"],
        "Secret diagnostic answer."
    );
    assert_eq!(secret_res["reported"]["diagnostic"], WITHHELD_DIAGNOSTIC);
    assert_eq!(secret_res["observed"]["redacted"], true);
    assert!(!secret_res.to_string().contains("copilot-secret-999"));

    fleet.assert_steps_remaining("copilot", 0);
}

#[test]
fn malformed_line_before_final_answer_is_ignored() {
    let fleet = Fleet::new(&["copilot"]);
    let session_start = json!({"type":"session.start","data":{"sessionId":SESSION}});
    let turn1_start = json!({"type":"assistant.turn_start","data":{"turnId":"1"}});
    let turn1_end = json!({"type":"assistant.turn_end","data":{"turnId":"1"}});
    let ok_result = json!({"type":"result","exitCode":0,"sessionId":SESSION});

    let exit_zero_with_noise = format!(
        "Notice: non-json preamble\n{session_start}\n{turn1_start}\n{{malformed before answer\n{}\n",
        stream(&[
            json!({"type":"assistant.message","data":{"turnId":"1","model":"gpt-6.2-sol","content":"Pre-answer noise ignored.","toolRequests":[]}}),
            turn1_end.clone(),
            ok_result.clone(),
        ]),
    );
    let late_exit_with_pre_answer_noise = format!(
        "{session_start}\n{{malformed before turn\n{}\n",
        stream(&[
            turn1_start,
            json!({"type":"assistant.message","data":{"turnId":"1","content":"Late exit with pre-answer noise.","toolRequests":[]}}),
            turn1_end,
            ok_result,
        ]),
    );

    fleet.script(
        "copilot",
        json!([
            {"code": 0, "stdout": exit_zero_with_noise},
            {"code": 1, "stdout": late_exit_with_pre_answer_noise}
        ]),
    );
    let mut server = fleet.server("codex");

    let zero_res = call(&mut server, "copilot", json!({"prompt": "noise exit 0"}));
    assert_eq!(zero_res["observed"]["state"], "finished", "{zero_res}");
    assert!(zero_res["failure"].is_null(), "{zero_res}");
    assert_eq!(zero_res["reported"]["thread_id"], SESSION);
    assert_eq!(zero_res["reported"]["content"], "Pre-answer noise ignored.");
    assert_eq!(zero_res["reported"]["model"], "gpt-6.2-sol");

    let late_res = call(&mut server, "copilot", json!({"prompt": "noise late exit"}));
    assert_eq!(late_res["observed"]["state"], "finished", "{late_res}");
    assert!(late_res["failure"].is_null(), "{late_res}");
    assert_eq!(late_res["observed"]["attempts"][0]["exit_code"], 1);
    assert_eq!(late_res["reported"]["thread_id"], SESSION);
    assert_eq!(
        late_res["reported"]["content"],
        "Late exit with pre-answer noise."
    );

    fleet.assert_steps_remaining("copilot", 0);
}
