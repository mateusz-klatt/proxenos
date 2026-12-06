use serde_json::{Value, json};
use std::path::Path;

use crate::provider_support::{
    AUTHENTICATION_FAILURE_MESSAGE, Fleet, WITHHELD_DIAGNOSTIC, assert_observed_failure,
    assert_reported_failure, call,
};

const FINISHED: &str = include_str!("../fixtures/codex/finished.jsonl");
const EMPTY: &str = include_str!("../fixtures/codex/empty.jsonl");
const THREAD: &str = "eeb3a731-d53a-4444-8a6a-4d9d89e76073";

#[test]
fn an_elided_codex_stream_keeps_the_startup_id_and_requires_tail_completion_and_answer() {
    let fleet = Fleet::new(&["codex"]);
    let (startup, _) = FINISHED.split_once('\n').unwrap();
    let noise = format!(
        "{}\n",
        json!({"type":"item.completed","item":{"type":"command_execution","aggregated_output":"x".repeat(8 << 10)}})
    );
    let middle = noise.repeat((4 << 20) / noise.len() + 1);
    let earlier = json!({
        "type":"item.completed",
        "item":{"type":"agent_message","text":"Earlier step."}
    });
    let prefix = format!("{startup}\n{earlier}\n{middle}");
    let completion = "{\"type\":\"turn.completed\"}";
    fleet.script(
        "codex",
        json!([
            {"stdout":format!("{prefix}{completion}\n"),"final_message":"Final answer."},
            {"stdout":format!("{prefix}{completion}\n")},
            {"stdout":prefix,"final_message":"Unconfirmed answer."}
        ]),
    );
    let mut server = fleet.server("claude");
    let result = call(&mut server, "codex", json!({"prompt":"check"}));
    assert_eq!(result["observed"]["state"], "finished", "{result}");
    assert_eq!(result["reported"]["thread_id"], THREAD);
    assert_eq!(result["reported"]["content"], "Final answer.");
    assert_eq!(
        result["observed"]["attempts"][0]["stdout_middle_elided"],
        true
    );
    for prompt in ["missing answer", "missing completion"] {
        let missing = call(&mut server, "codex", json!({"prompt":prompt}));
        assert_observed_failure(&missing, "capture", "capture limit");
        assert_eq!(missing["reported"]["thread_id"], THREAD);
        assert!(missing["reported"]["content"].is_null());
        assert_eq!(missing["observed"]["attempts"].as_array().unwrap().len(), 1);
    }
}

fn invocations(fleet: &Fleet) -> Vec<Value> {
    fleet
        .records()
        .into_iter()
        .filter(|record| record["args"][0] == "exec")
        .collect()
}

fn argv(record: &Value) -> Vec<&str> {
    record["args"]
        .as_array()
        .unwrap_or_else(|| panic!("missing args array in invocation record: {record}"))
        .iter()
        .map(|arg| {
            arg.as_str()
                .unwrap_or_else(|| panic!("non-string arg in invocation record: {record}"))
        })
        .collect()
}

#[test]
fn codex_starts_and_resumes_with_the_same_settings_and_exact_prompt() {
    let fleet = Fleet::new(&["codex"]);
    let cwd = fleet.root.join("chosen workspace");
    std::fs::create_dir(&cwd).unwrap();
    fleet.script(
        "codex",
        json!([
            {"stdout":FINISHED, "final_message":"  Recovered from the completed turn.\n"},
            {"stdout":FINISHED},
            {"stdout":FINISHED}
        ]),
    );
    let mut server = fleet.server("claude");
    let task = "--analyze\nthis \"argument\"";
    let instructions = "Keep the delimiters.\n\"Quoted\" \\ \u{007f}";
    let start = call(
        &mut server,
        "codex",
        json!({
            "prompt":task, "mode":"advisory", "model":"test-model", "effort":"high",
            "cwd":cwd, "access":"read-only", "expert":"code_reviewer",
            "instructions":instructions, "timeout_ms":5_000
        }),
    );
    assert_eq!(start["observed"]["state"], "finished", "{start}");
    assert_eq!(start["reported"]["thread_id"], THREAD);
    assert_eq!(
        start["reported"]["content"],
        "  Recovered from the completed turn.\n"
    );
    assert_eq!(start["reported"]["usage"]["input_tokens"], 17);
    assert!(start["reported"]["model"].is_null());
    assert_eq!(start["observed"]["passed"]["model"], "test-model");
    assert_eq!(start["observed"]["requested"]["expert"], "code_reviewer");
    assert_eq!(start["observed"]["passed"]["expert"], "code_reviewer");
    fleet.assert_steps_remaining("codex", 2);

    let reply = call(
        &mut server,
        "codex-reply",
        json!({"thread_id":THREAD, "prompt":"--more", "expert":"code_reviewer"}),
    );
    assert_eq!(reply["observed"]["state"], "finished", "{reply}");
    assert_eq!(reply["reported"]["content"], "The two paragraphs agree.");
    assert_eq!(reply["observed"]["requested"]["expert"], "code_reviewer");
    assert!(reply["observed"]["passed"].get("expert").is_none());
    assert!(
        reply["observed"]["attempts"][0]["deadline_ms"]
            .as_u64()
            .unwrap_or_else(|| panic!("missing deadline_ms in envelope: {reply}"))
            > 5_000,
        "reply inherited the start timeout: {reply}"
    );
    fleet.assert_steps_remaining("codex", 1);
    let refused = call(
        &mut server,
        "codex-reply",
        json!({
            "thread_id":THREAD, "prompt":"act", "mode":"implementation"
        }),
    );
    assert_observed_failure(&refused, "invalid_request", "mode");
    fleet.assert_steps_remaining("codex", 1);
    let amended = call(
        &mut server,
        "codex-reply",
        json!({"thread_id":THREAD,"prompt":"explain","instructions":"Different instructions"}),
    );
    assert_observed_failure(&amended, "invalid_request", "Omit instructions on a reply");
    fleet.assert_steps_remaining("codex", 1);
    let changed = call(
        &mut server,
        "codex-reply",
        json!({
            "thread_id":THREAD, "prompt":"again", "access":"full", "effort":"low", "model":"next"
        }),
    );
    assert_eq!(changed["observed"]["state"], "finished", "{changed}");
    fleet.assert_steps_remaining("codex", 0);

    let records = invocations(&fleet);
    assert_eq!(records.len(), 3);
    for (i, record) in records.iter().enumerate() {
        let args = argv(record);
        assert_eq!(args[0], "exec");
        assert!(args.contains(&"--json") && args.contains(&"--skip-git-repo-check"));
        assert!(
            args.windows(2)
                .any(|w| w == ["-c", "approval_policy=\"never\""])
        );
        let (model, effort, sandbox) = if i < 2 {
            (
                "test-model",
                "model_reasoning_effort=\"high\"",
                "sandbox_mode=\"read-only\"",
            )
        } else {
            (
                "next",
                "model_reasoning_effort=\"low\"",
                "sandbox_mode=\"danger-full-access\"",
            )
        };
        assert!(args.windows(2).any(|w| w == ["-m", model]));
        assert!(args.windows(2).any(|w| w == ["-c", effort]));
        assert!(args.windows(2).any(|w| w == ["-c", sandbox]));
        assert_eq!(
            Path::new(record["cwd"].as_str().unwrap())
                .canonicalize()
                .unwrap(),
            cwd.canonicalize().unwrap()
        );
        assert_eq!(record["env"]["CLAUDE_DELEGATOR_CODEX_DEPTH"], "1");
        let guidance = args
            .iter()
            .find_map(|arg| arg.strip_prefix("developer_instructions="));
        if i == 0 {
            assert!(args.ends_with(&["--", task]));
            let guidance: String = serde_json::from_str(guidance.unwrap()).unwrap();
            let role = include_str!("../../data/roles/code_reviewer.md").trim();
            assert_eq!(
                guidance,
                format!(
                    "Answer the request. Do not change files or run commands that change state.\n\n{role}\n\n{instructions}"
                )
            );
        } else {
            assert_eq!(args[1], "resume");
            assert!(guidance.is_none());
            assert!(args.ends_with(&["--", THREAD, if i == 1 { "--more" } else { "again" }]));
        }
    }
}

#[test]
fn codex_requires_a_completion_and_confirms_the_id_on_resume() {
    let fleet = Fleet::new(&["codex"]);
    fleet.script("codex", json!([
        {"stdout":"this is not JSON\n{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"finished!\"}}\n"},
        {"stdout":FINISHED},
        {"stdout":FINISHED.replace(THREAD, "unrelated-thread")}
    ]));
    let mut server = fleet.server("claude");
    let dash = call(&mut server, "codex", json!({"prompt":"-"}));
    assert_observed_failure(&dash, "invalid_request", "lone dash");
    fleet.assert_steps_remaining("codex", 3);
    let incomplete = call(&mut server, "codex", json!({"prompt":"check"}));
    assert_observed_failure(
        &incomplete,
        "unknown",
        "without evidence of a completed turn",
    );
    assert!(incomplete["reported"]["content"].is_null());
    fleet.assert_steps_remaining("codex", 2);
    let started = call(&mut server, "codex", json!({"prompt":"--help"}));
    assert_eq!(started["observed"]["state"], "finished", "{started}");
    fleet.assert_steps_remaining("codex", 1);
    let mismatch = call(
        &mut server,
        "codex-reply",
        json!({"prompt":"continue","thread_id":THREAD}),
    );
    assert_reported_failure(
        &mismatch,
        None,
        "unknown",
        "did not confirm the requested thread",
    );
    assert!(mismatch["reported"]["content"].is_null());
    fleet.assert_steps_remaining("codex", 0);
    let records = invocations(&fleet);
    assert_eq!(records.len(), 3);
    assert!(!argv(&records[0]).contains(&"-m"));
    assert!(
        !argv(&records[0])
            .iter()
            .any(|arg| arg.starts_with("model_reasoning_effort"))
    );
}

fn failed(message: &str) -> String {
    json!({"type":"turn.failed","error":{"message":message}}).to_string()
}

#[test]
fn captured_start_and_resume_report_distinct_answers_and_thread_usage() {
    let start_stdout = include_str!("../fixtures/codex/captured-start-ok.stdout.jsonl");
    let start_stderr = include_str!("../fixtures/codex/captured-start-ok.stderr.txt");
    let start_file = include_str!("../fixtures/codex/captured-start-ok.last-message.txt");
    let resume_stdout = include_str!("../fixtures/codex/captured-resume-ok.stdout.jsonl");
    let resume_stderr = include_str!("../fixtures/codex/captured-resume-ok.stderr.txt");
    let resume_file = include_str!("../fixtures/codex/captured-resume-ok.last-message.txt");
    let fleet = Fleet::new(&["codex"]);
    fleet.script(
        "codex",
        json!([
            {"stdout":start_stdout,"stderr":start_stderr,"final_message":start_file},
            {"stdout":resume_stdout,"stderr":resume_stderr,"final_message":resume_file}
        ]),
    );
    let mut server = fleet.server("claude");
    let start = call(
        &mut server,
        "codex",
        json!({"prompt":"Return the first fixture answer.","model":"proxenos-local","access":"read-only"}),
    );
    let thread = start["reported"]["thread_id"].as_str().unwrap();
    assert_eq!(thread, "01a21913-d6f6-7432-81cc-171517698e9e");
    let reply = call(
        &mut server,
        "codex-reply",
        json!({"thread_id":thread,"prompt":"Return the second fixture answer."}),
    );
    for (result, answer, stderr, input, output, cached, reasoning) in [
        (&start, start_file, start_stderr, 10, 3, 2, 1),
        (&reply, resume_file, resume_stderr, 30, 9, 6, 3),
    ] {
        assert_eq!(result["observed"]["state"], "finished", "{result}");
        assert_eq!(
            result["observed"]["attempts"][0]["stderr_bytes"],
            stderr.len()
        );
        assert_eq!(result["reported"]["thread_id"], thread);
        assert_eq!(result["reported"]["content"], answer);
        assert!(result["reported"]["model"].is_null());
        assert_eq!(
            result["reported"]["usage"],
            json!({
                "input_tokens":input, "output_tokens":output,"cached_input_tokens":cached,
                "cache_write_input_tokens":0, "reasoning_output_tokens":reasoning
            })
        );
    }
    let records = invocations(&fleet);
    assert_eq!(records.len(), 2);
    assert!(argv(&records[1]).ends_with(&["--", thread, "Return the second fixture answer."]));
}

#[test]
fn captured_missing_provider_key_reports_the_terminal_error_without_an_answer() {
    let stdout = include_str!("../fixtures/codex/captured-missing-provider-key.stdout.jsonl");
    let stderr = include_str!("../fixtures/codex/captured-missing-provider-key.stderr.txt");
    let fleet = Fleet::new(&["codex"]);
    fleet.script(
        "codex",
        json!([{"stdout":stdout, "stderr":stderr, "code":1}]),
    );
    let mut server = fleet.server("claude");
    let result = call(&mut server, "codex", json!({"prompt":"Reply with OK."}));

    assert_reported_failure(
        &result,
        Some(("abnormal_exit", "exit code 1")),
        "unknown",
        "Missing environment variable: `PROXENOS_D5_EMPTY_TEST_KEY`.",
    );
    assert_eq!(
        result["reported"]["thread_id"], "01a21898-0d84-70a1-b61f-e5dcec9a06b1",
        "{result}"
    );
    assert!(result["reported"]["content"].is_null(), "{result}");
    // The captured stderr holds only the stdin notice, which names no cause.
    assert!(stderr.starts_with("Reading additional input from stdin..."));
    assert!(result["reported"]["diagnostic"].is_null(), "{result}");
    assert_eq!(invocations(&fleet).len(), 1, "{result}");
}

#[test]
fn captured_unknown_resume_reports_the_exit_and_keeps_the_cli_diagnostic() {
    let stderr = include_str!("../fixtures/codex/captured-unknown-session.stderr.txt");
    let fleet = Fleet::new(&["codex"]);
    fleet.script("codex", json!([{"stderr":stderr, "code":1}]));
    let mut server = fleet.server("claude");
    let result = call(
        &mut server,
        "codex-reply",
        json!({
            "thread_id":"00000000-0000-4000-8000-000000000001", "prompt":"Reply with OK.",
            "cwd":fleet.root, "access":"read-only", "mode":"advisory"
        }),
    );

    assert_observed_failure(&result, "abnormal_exit", "exit code 1");
    assert!(result["reported"]["thread_id"].is_null(), "{result}");
    assert!(result["reported"]["content"].is_null(), "{result}");
    assert_eq!(result["reported"]["diagnostic"], stderr, "{result}");
    assert_eq!(invocations(&fleet).len(), 1, "{result}");
}

#[test]
fn codex_classifies_diagnostics_without_treating_a_status_or_a_model_answer_as_quota() {
    let fleet = Fleet::new(&["codex"]);
    let backend = |status: u32, error: Value| {
        failed(&json!({"type":"error","status":status,"error":error}).to_string())
    };
    let cases = [
        (
            backend(
                429,
                json!({"code":"usage_limit_reached","resets_at":1234567890,"message":"Window closed"}),
            ),
            "quota",
            Some("1234567890"),
            "Window closed",
        ),
        (
            backend(
                429,
                json!({"type":"insufficient_quota","resets_at":"2030-01-01T00:00:00Z","message":"No capacity"}),
            ),
            "quota",
            Some("2030-01-01T00:00:00Z"),
            "No capacity",
        ),
        (
            backend(429, json!({"message":"Try later"})),
            "unknown",
            None,
            "Try later",
        ),
        (
            backend(401, json!({"message":"Session expired"})),
            "authentication",
            None,
            AUTHENTICATION_FAILURE_MESSAGE,
        ),
        (
            backend(
                403,
                json!({"code":"invalid_api_key","message":"Invalid credentials"}),
            ),
            "authentication",
            None,
            AUTHENTICATION_FAILURE_MESSAGE,
        ),
        (
            backend(
                400,
                json!({"code":"content_filter","message":"Request rejected"}),
            ),
            "refusal",
            None,
            "Request rejected",
        ),
        (
            failed("This request has been flagged for possible cybersecurity risk."),
            "refusal",
            None,
            "cybersecurity risk",
        ),
        (
            backend(400, json!({"code":"cyber_policy","message":"Blocked"})),
            "refusal",
            None,
            "Blocked",
        ),
        (
            backend(400, json!({"code":"bio_policy","message":"Blocked"})),
            "refusal",
            None,
            "Blocked",
        ),
        (
            failed("This content was flagged for possible biological risk."),
            "refusal",
            None,
            "biological risk",
        ),
        (
            failed(
                "stream disconnected before completion: Incomplete response returned, reason: content_filter",
            ),
            "refusal",
            None,
            "content_filter",
        ),
        (
            failed("stream error: Incomplete response returned, reason: content_filter"),
            "refusal",
            None,
            "content_filter",
        ),
        (
            failed("Incomplete response returned, reason: max_output_tokens"),
            "unknown",
            None,
            "max_output_tokens",
        ),
        (
            backend(
                502,
                json!({"message":"<html>Proxy error: upstream said this request has been flagged for possible cybersecurity risk.</html>"}),
            ),
            "unknown",
            None,
            "Proxy error",
        ),
        (
            failed("You've hit your usage limit. Please try again at 3:00 PM."),
            "quota",
            Some("3:00 PM"),
            "usage limit",
        ),
        (
            failed("The turn failed"),
            "unknown",
            None,
            "The turn failed",
        ),
        (
            "{\"type\":\"turn.failed\"}".to_owned(),
            "unknown",
            None,
            "unsuccessful turn",
        ),
        (
            format!(
                "{}\n{}",
                json!({"type":"error","message":"401 Unauthorized"}),
                json!({"type":"turn.failed"})
            ),
            "authentication",
            None,
            AUTHENTICATION_FAILURE_MESSAGE,
        ),
    ];
    let mut script: Vec<_> = cases
        .iter()
        .map(|(stdout, _, _, _)| json!({"stdout":stdout,"code":1}))
        .collect();
    script.push(json!({"stderr":"unexpected status 401 Unauthorized", "code":1}));
    script.push(json!({"stdout":FINISHED.replace("The two paragraphs agree.", "You've hit your usage limit.")}));
    fleet.script("codex", json!(script));
    let mut server = fleet.server("claude");
    for (index, (_, kind, reset, detail)) in cases.iter().enumerate() {
        let result = call(&mut server, "codex", json!({"prompt":"check"}));
        assert_reported_failure(
            &result,
            Some(("abnormal_exit", "exit code 1")),
            kind,
            detail,
        );
        assert_eq!(result["reported"]["failure"]["reset_at"].as_str(), *reset);
        fleet.assert_steps_remaining("codex", cases.len() + 1 - index);
    }
    let stderr = call(&mut server, "codex", json!({"prompt":"check"}));
    assert_reported_failure(
        &stderr,
        Some(("abnormal_exit", "exit code 1")),
        "authentication",
        AUTHENTICATION_FAILURE_MESSAGE,
    );
    assert!(!stderr.to_string().contains("401 Unauthorized"), "{stderr}");
    fleet.assert_steps_remaining("codex", 1);
    let answer = call(&mut server, "codex", json!({"prompt":"check"}));
    assert_eq!(answer["observed"]["state"], "finished", "{answer}");
    assert_eq!(
        answer["reported"]["content"],
        "You've hit your usage limit."
    );
    assert!(answer["reported"]["failure"].is_null());
    fleet.assert_steps_remaining("codex", 0);
    assert_eq!(invocations(&fleet).len(), cases.len() + 2);
}

#[test]
fn codex_counts_a_refusal_only_from_a_failed_turn() {
    let fleet = Fleet::new(&["codex"]);
    let started = json!({"type":"thread.started","thread_id":THREAD}).to_string();
    let flagged = "This request has been flagged for possible cybersecurity risk.";
    let error = json!({"type":"error","message":flagged});
    let quota = json!({"type":"error","message":"You've hit your usage limit."});
    fleet.script(
        "codex",
        json!([
            {"stdout":format!("{started}\n{quota}"),"code":1},
            {"stdout":format!("{started}\n{error}"),"code":1},
            {"stdout":started,"stderr":format!("{flagged}\n"),"code":1},
            {"stdout":format!("{started}\n{error}\n{}", failed("Turn ended without a final message.")),"code":1},
            {"stdout":format!("{started}\n{error}\n{}", failed("Command failed: sandbox denied the write.")),"code":1},
            {"stdout":format!("{started}\n{error}\n{}", failed(&json!({"error":{"code":"invalid_api_key","message":"Turn ended without a final message."}}).to_string())),"code":1}
        ]),
    );
    let mut server = fleet.server("claude");
    let limited = call(&mut server, "codex", json!({"prompt":"check"}));
    assert_reported_failure(
        &limited,
        Some(("abnormal_exit", "exit code 1")),
        "quota",
        "usage limit",
    );
    let unterminated = call(&mut server, "codex", json!({"prompt":"check"}));
    assert_reported_failure(
        &unterminated,
        Some(("abnormal_exit", "exit code 1")),
        "unknown",
        "cybersecurity risk",
    );
    let stderr = call(&mut server, "codex", json!({"prompt":"check"}));
    assert_eq!(
        stderr["observed"]["failure"]["kind"], "abnormal_exit",
        "{stderr}"
    );
    assert!(stderr["reported"]["failure"].is_null(), "{stderr}");
    assert_eq!(stderr["failure"]["kind"], "abnormal_exit", "{stderr}");
    let terminated = call(&mut server, "codex", json!({"prompt":"check"}));
    assert_reported_failure(
        &terminated,
        Some(("abnormal_exit", "exit code 1")),
        "refusal",
        "cybersecurity risk",
    );
    // A cause named by the event ending the turn wins over the earlier flagged `error` event.
    let specific = call(&mut server, "codex", json!({"prompt":"check"}));
    assert_reported_failure(
        &specific,
        Some(("abnormal_exit", "exit code 1")),
        "unknown",
        "sandbox denied",
    );
    // A coded terminal cause keeps its kind even when its text reports a missing answer.
    let coded = call(&mut server, "codex", json!({"prompt":"check"}));
    assert_reported_failure(
        &coded,
        Some(("abnormal_exit", "exit code 1")),
        "authentication",
        AUTHENTICATION_FAILURE_MESSAGE,
    );
    fleet.assert_steps_remaining("codex", 0);
}

#[test]
fn codex_requests_a_missing_final_answer_once_in_the_original_thread() {
    let fleet = Fleet::new(&["codex"]);
    fleet.script(
        "codex",
        json!([{"stdout":EMPTY}, {"stdout":FINISHED}, {"stdout":EMPTY},{"stdout":EMPTY}]),
    );
    let mut server = fleet.server("claude");
    let answered = call(
        &mut server,
        "codex",
        json!({"prompt":"Change one paragraph."}),
    );
    assert_eq!(answered["observed"]["state"], "finished", "{answered}");
    assert_eq!(
        answered["observed"]["attempts"].as_array().unwrap().len(),
        2
    );
    assert_eq!(answered["reported"]["content"], "The two paragraphs agree.");
    fleet.assert_steps_remaining("codex", 2);
    let empty = call(
        &mut server,
        "codex-reply",
        json!({"thread_id":THREAD, "prompt":"Check my edit."}),
    );
    assert_reported_failure(&empty, None, "unknown", "final message");
    assert_eq!(empty["observed"]["attempts"].as_array().unwrap().len(), 2);
    fleet.assert_steps_remaining("codex", 0);
    let records = invocations(&fleet);
    assert_eq!(records.len(), 4);
    for index in [1, 3] {
        let args = argv(&records[index]);
        assert!(args.starts_with(&["exec", "resume"]));
        assert!(args.windows(2).any(|w| w == ["--", THREAD]));
        assert_ne!(args.last(), argv(&records[index - 1]).last());
    }
}

#[test]
fn codex_retries_only_an_explicit_missing_answer_diagnostic() {
    let fleet = Fleet::new(&["codex"]);
    let started = json!({"type":"thread.started","thread_id":THREAD}).to_string();
    let filter = "This request has been flagged for possible cybersecurity risk.";
    let missing = "Turn ended without a final message.";
    let previous = json!({"type":"error","message":filter});
    let step = |terminal: String| json!({"stdout":format!("{started}\n{terminal}"),"code":1});
    fleet.script(
        "codex",
        json!([
            step(failed(&format!("{filter}; the turn ended without a final message."))),
            step(format!("{previous}\n{}",failed(missing))),
            step(failed("Transport closed without a final message.")),
            step(failed(missing)),{"stdout":FINISHED}
        ]),
    );
    let mut server = fleet.server("claude");
    for (index, (kind, detail)) in [
        ("unknown", "cybersecurity risk"),
        ("refusal", "cybersecurity risk"),
        ("unknown", "Transport closed"),
    ]
    .into_iter()
    .enumerate()
    {
        let result = call(
            &mut server,
            "codex",
            json!({"prompt":"Check the paragraph."}),
        );
        assert_reported_failure(
            &result,
            Some(("abnormal_exit", "exit code 1")),
            kind,
            detail,
        );
        assert_eq!(result["observed"]["attempts"].as_array().unwrap().len(), 1);
        fleet.assert_steps_remaining("codex", 4 - index);
    }
    let retried = call(
        &mut server,
        "codex",
        json!({"prompt":"Check the paragraph."}),
    );
    assert_eq!(retried["observed"]["state"], "finished", "{retried}");
    assert_eq!(retried["observed"]["attempts"].as_array().unwrap().len(), 2);
    fleet.assert_steps_remaining("codex", 0);
    assert_eq!(invocations(&fleet).len(), 5);
}

#[test]
fn codex_rejects_non_uuid_thread_ids_on_reply_and_retry() {
    let fleet = Fleet::new(&["codex"]);
    let named_empty = EMPTY.replace(THREAD, "named-session");
    fleet.script("codex", json!([{"stdout": named_empty}]));
    let mut server = fleet.server("claude");
    for bad_id in [
        "named-session",
        "EEB3A731-D53A-4444-8A6A-4D9D89E76073",
        "eeb3a731d53a44448a6a4d9d89e76073",
    ] {
        let rejected = call(
            &mut server,
            "codex-reply",
            json!({
                "thread_id": bad_id, "prompt": "resume", "cwd": fleet.root,
                "access": "read-only", "mode": "advisory"
            }),
        );
        assert_observed_failure(&rejected, "invalid_request", "canonical UUID");
    }
    assert!(
        fleet.records().is_empty(),
        "non-UUID reply IDs must fail before discovery or dispatch"
    );
    fleet.assert_steps_remaining("codex", 1);
    let no_retry = call(&mut server, "codex", json!({"prompt": "work"}));
    assert_reported_failure(&no_retry, None, "unknown", "without a final message");
    assert_eq!(
        no_retry["observed"]["attempts"]
            .as_array()
            .unwrap_or_else(|| panic!("missing attempts: {no_retry}"))
            .len(),
        1
    );
    assert!(
        no_retry["reported"]["thread_id"].is_null(),
        "non-UUID thread_id must not be returned or cached: {no_retry}"
    );
    fleet.assert_steps_remaining("codex", 0);
    assert_eq!(invocations(&fleet).len(), 1);
}

#[test]
fn codex_filters_usage_to_expected_scalar_fields_and_drops_invalid_thread_ids() {
    let fleet = Fleet::new(&["codex"]);
    let bloated_usage = format!(
        "{}\n{}\n{}\n",
        json!({"type": "thread.started", "thread_id": "x".repeat(200)}),
        json!({"type": "item.completed", "item": {"type": "agent_message", "text": "done"}}),
        json!({
            "type": "turn.completed",
            "usage": {
                "input_tokens": "not-a-number",
                "output_tokens": 9,
                "reasoning_output_tokens": 4,
                "junk": "z".repeat(50_000),
                "nested": {"a": 1}
            }
        })
    );
    let only_junk_usage = format!(
        "{}\n{}\n{}\n",
        json!({"type": "thread.started", "thread_id": THREAD}),
        json!({"type": "item.completed", "item": {"type": "agent_message", "text": "done"}}),
        json!({"type": "turn.completed", "usage": {"junk": 1}})
    );
    fleet.script(
        "codex",
        json!([{"stdout": bloated_usage}, {"stdout": only_junk_usage}]),
    );
    let mut server = fleet.server("claude");
    let first = call(&mut server, "codex", json!({"prompt": "first"}));
    assert_eq!(first["observed"]["state"], "finished", "{first}");
    assert!(first["reported"]["thread_id"].is_null(), "{first}");
    assert_eq!(
        first["reported"]["usage"],
        json!({"output_tokens": 9, "reasoning_output_tokens": 4}),
        "{first}"
    );
    fleet.assert_steps_remaining("codex", 1);
    let second = call(&mut server, "codex", json!({"prompt": "second"}));
    assert_eq!(second["observed"]["state"], "finished", "{second}");
    assert_eq!(second["reported"]["thread_id"], THREAD, "{second}");
    assert!(second["reported"]["usage"].is_null(), "{second}");
    fleet.assert_steps_remaining("codex", 0);
    assert_eq!(invocations(&fleet).len(), 2);
}

#[test]
fn codex_reads_an_atomically_replaced_final_message_file() {
    let fleet = Fleet::new(&["codex"]);
    let replaced = "Replaced atomically.\n";
    fleet.script(
        "codex",
        json!([{"stdout": FINISHED, "replace_final_message": replaced}]),
    );
    let mut server = fleet.server("claude");
    let result = call(&mut server, "codex", json!({"prompt": "write answer"}));
    assert_eq!(result["observed"]["state"], "finished", "{result}");
    assert_eq!(result["reported"]["content"], replaced);
    assert_eq!(
        result["observed"]["attempts"][0]["provider_file_bytes"],
        replaced.len()
    );
    assert_eq!(
        result["observed"]["attempts"][0]["provider_file_captured"],
        replaced.len()
    );
    fleet.assert_steps_remaining("codex", 0);
}

#[test]
fn codex_retry_keeps_confirmed_thread_id_when_second_attempt_fails_early() {
    let fleet = Fleet::new(&["codex"]);
    fleet.script(
        "codex",
        json!([
            {"stdout": EMPTY},
            {"code": 1, "stderr": "transport dropped"}
        ]),
    );
    let mut server = fleet.server("claude");
    let result = call(&mut server, "codex", json!({"prompt": "check"}));
    assert_observed_failure(&result, "abnormal_exit", "exit code 1");
    assert_eq!(
        result["observed"]["attempts"]
            .as_array()
            .unwrap_or_else(|| panic!("missing attempts: {result}"))
            .len(),
        2
    );
    assert_eq!(result["reported"]["thread_id"], THREAD, "{result}");
    assert_eq!(result["reported"]["diagnostic"], "transport dropped");
    fleet.assert_steps_remaining("codex", 0);
    assert_eq!(invocations(&fleet).len(), 2);
}

#[test]
fn codex_leaves_its_stdin_notice_out_of_a_diagnostic() {
    // The notice is the whole stderr of a captured successful start.
    let notice = include_str!("../fixtures/codex/captured-start-ok.stderr.txt");
    let fleet = Fleet::new(&["codex", "grok"]);
    let ready = fleet.root.join("notice.ready");
    fleet.script(
        "codex",
        json!([
            {"stderr":notice, "ready":ready, "sleep_ms":30_000},
            {"stderr":format!("{notice}transport dropped\n"), "code":1},
            {"stderr":"Reading additional input from stdin...\r\ntransport dropped\r\n", "code":1},
            {"stderr":"transport dropped\nReading additional input from stdin...", "code":1},
            {"stdout":format!("{{\"type\":\"thread.started\",\"thread_id\":\"{THREAD}\"}}"),
             "stderr":format!("{notice}You've hit your usage limit.\n"), "code":1},
            {"stderr":notices_past_the_head(notice), "code":1},
            {"stderr":"Reading additional input from stdin... then the pipe closed\n", "code":1},
        ]),
    );
    // Only Codex declares the notice, so another provider keeps the same line.
    fleet.script("grok", json!([{"stderr":notice, "code":1}]));
    let mut server = fleet.server("claude");

    // Stopped at its deadline after the notice alone: nothing on stderr names a cause.
    let stopped = call(
        &mut server,
        "codex",
        json!({"prompt":"Reply with OK.", "timeout_ms":5_000}),
    );
    assert_observed_failure(&stopped, "timeout", "deadline");
    // The stub wrote the notice before its deadline, so the missing diagnostic is the filter's.
    assert!(ready.exists(), "{stopped}");
    assert_eq!(
        stopped["observed"]["attempts"][0]["stderr_bytes"],
        notice.len(),
        "{stopped}"
    );
    assert!(stopped["reported"]["diagnostic"].is_null(), "{stopped}");

    // Other stderr lines are kept as written.
    let failed = call(&mut server, "codex", json!({"prompt":"Reply with OK."}));
    assert_observed_failure(&failed, "abnormal_exit", "exit code 1");
    assert_eq!(
        failed["reported"]["diagnostic"], "transport dropped\n",
        "{failed}"
    );

    // CRLF line ends, and a notice on a last line without a newline, are recognized too.
    let crlf = call(&mut server, "codex", json!({"prompt":"Reply with OK."}));
    // The CRLF notice is dropped; D2's plain-text pass then removes the remaining CR.
    assert_eq!(
        crlf["reported"]["diagnostic"], "transport dropped\n",
        "{crlf}"
    );
    let unterminated = call(&mut server, "codex", json!({"prompt":"Reply with OK."}));
    assert_eq!(
        unterminated["reported"]["diagnostic"], "transport dropped\n",
        "{unterminated}"
    );

    // A failure read from stderr leaves the notice out of its message as well.
    let quota = call(&mut server, "codex", json!({"prompt":"Reply with OK."}));
    assert_eq!(quota["reported"]["failure"]["kind"], "quota", "{quota}");
    let message = quota["reported"]["failure"]["message"].as_str().unwrap();
    assert!(
        message.starts_with("You've hit your usage limit."),
        "{quota}"
    );
    assert!(
        !quota.to_string().contains("Reading additional input"),
        "{quota}"
    );

    // A cut stderr may hide other lines, so even notices alone in its head are withheld (D2).
    let cut = call(&mut server, "codex", json!({"prompt":"Reply with OK."}));
    assert_eq!(
        cut["observed"]["attempts"][0]["stderr_middle_elided"], true,
        "{cut}"
    );
    assert_eq!(cut["reported"]["diagnostic"], WITHHELD_DIAGNOSTIC, "{cut}");

    // Only a whole line is a notice: one that goes on after it is kept.
    let longer = call(&mut server, "codex", json!({"prompt":"Reply with OK."}));
    assert_eq!(
        longer["reported"]["diagnostic"],
        "Reading additional input from stdin... then the pipe closed\n",
        "{longer}"
    );
    fleet.assert_steps_remaining("codex", 0);

    let grok = call(&mut server, "grok", json!({"prompt":"Reply with OK."}));
    assert_eq!(grok["reported"]["diagnostic"], notice, "{grok}");
    fleet.assert_steps_remaining("grok", 0);
}

/// A stderr of whole notices whose kept 1 MiB head ends on a line boundary, and that runs past
/// the 4 MiB capture limit so the middle is cut.
fn notices_past_the_head(notice: &str) -> String {
    let crlf = notice.replace('\n', "\r\n");
    // Lines of 40 and 39 bytes fill the head exactly: 22 * 40 + 26_864 * 39 = 1 MiB.
    assert_eq!((crlf.len(), notice.len()), (40, 39));
    let head = crlf.repeat(22) + &notice.repeat(26_864);
    assert_eq!(head.len(), 1 << 20);
    head + &notice.repeat((4 << 20) / notice.len())
}
