//! Copilot print mode emits events followed by a result for the session.

use std::path::Path;

use serde_json::{Value, json};

use super::version::{VersionFormat, VersionSignature};
use super::{CommandLine, Failure, Provider, Report, Stdout, Turn, is_canonical_uuid, is_valid_model};
use crate::envelope::FailureKind;
use crate::supervise::Finished;

pub(super) const SPEC: Provider = super::full_access_print! {
    name: "copilot",
    version: VersionFormat {
        product: "GitHub Copilot CLI",
        signature: Some(VersionSignature::Prefixes(&["GitHub Copilot CLI "])),
        bare_semver: false,
    },
    unix_dirs: &[("HOME", ".local/bin")],
    efforts: &["none", "minimal", "low", "medium", "high", "xhigh", "max"],
    full_access: "Copilot runs with --allow-all. CLI deny rules and organization policy still apply. No read-only configuration has been verified across its tools.",
    completion_evidence: Tail,
    handlers: (prepare, argv, parse),
};

fn prepare(turn: &mut Turn) -> Result<(), String> {
    turn.require_session_uuid("Copilot")
}

fn argv(turn: &Turn, _output: &Path) -> CommandLine {
    let resume = turn
        .thread_id
        .as_ref()
        .map(|id| format!("--resume={id}").into());
    CommandLine::for_print_turn(
        turn,
        &["--stream", "off", "--no-custom-instructions", "--allow-all"],
        resume,
    )
}

fn cli_failure(stderr: &[u8], expected: Option<&str>) -> Option<Failure> {
    let text = String::from_utf8_lossy(stderr);
    let line = text.lines().next()?;
    let kind = if line == "Error: No authentication information found." {
        FailureKind::Authentication
    } else if expected
        .is_some_and(|id| line == format!("Error: No session, task, or name matched '{id}'."))
    {
        FailureKind::InvalidRequest
    } else {
        return None;
    };
    Some(Failure::new(kind, line))
}

fn premium_usage(terminal: &Value) -> Option<Value> {
    let premium = &terminal["usage"]["premiumRequests"];
    premium
        .as_f64()
        .filter(|n| *n >= 0.0)
        .map(|_| json!({"premium_requests": premium}))
}

fn session_error_message(
    data: &Value,
    error_type: Option<&str>,
    error_code: Option<&str>,
    status_code: Option<u64>,
) -> String {
    if let Some(message) = data["message"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return message.to_owned();
    }
    let details: Vec<String> = [
        error_type.map(str::to_owned),
        error_code.map(str::to_owned),
        status_code.map(|status| format!("status {status}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    if details.is_empty() {
        "Copilot emitted an empty session error.".to_owned()
    } else {
        format!("Copilot session error ({}).", details.join(", "))
    }
}

fn extract_reset_at(message: &str, lower: &str) -> Option<String> {
    ["resets at ", "reset at ", "resets ", "try again at "]
        .into_iter()
        .find_map(|marker| {
            let start = lower.find(marker)? + marker.len();
            let when = message[start..].trim().trim_end_matches('.');
            (!when.is_empty()).then(|| when.to_owned())
        })
}

fn is_transport_error(
    error_type: Option<&str>,
    error_code: Option<&str>,
    status_code: Option<u64>,
    lower: &str,
) -> bool {
    matches!(error_type, Some("transport" | "network"))
        || matches!(
            error_code,
            Some(
                "transport"
                    | "network_error"
                    | "connection_error"
                    | "upstream_error"
                    | "service_unavailable"
            )
        )
        || matches!(status_code, Some(408 | 500..=599))
        || [
            "failed to get response from the ai model",
            "error sending request for url",
            "client error (connect)",
            "etimedout",
            "econnreset",
            "econnrefused",
            "enotfound",
            "eai_again",
            "enetunreach",
            "ehostunreach",
            "socket hang up",
            "connection reset",
            "connection refused",
            "connection timed out",
            "operation timed out",
            "bad gateway",
            "service unavailable",
            "gateway timeout",
            "internal server error",
            "capierror: 500",
            "capierror: 502",
            "capierror: 503",
            "capierror: 504",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
}

// Only CLI error events reach this classifier, never assistant answers or tool output.
fn classify_session_error(data: &Value) -> Failure {
    let error_type = data["errorType"].as_str().map(str::to_ascii_lowercase);
    let error_code = data["errorCode"].as_str().map(str::to_ascii_lowercase);
    let status_code = data["statusCode"].as_u64();
    let message = session_error_message(
        data,
        error_type.as_deref(),
        error_code.as_deref(),
        status_code,
    );
    let lower = message.to_ascii_lowercase();
    let kind = if matches!(
        error_type.as_deref(),
        Some("authorization" | "authentication")
    ) || status_code == Some(401)
        || [
            "authorization error",
            "you may need to run /login",
            "authentication failed",
            "401 unauthorized",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
    {
        FailureKind::Authentication
    } else if error_type.as_deref() == Some("quota")
        || error_code.as_deref() == Some("quota_exceeded")
        || status_code == Some(402)
        || [
            "exceeded your monthly quota",
            "quota_exceeded",
            "usage limit",
            "rate limit",
            "too many requests",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
    {
        FailureKind::Quota
    } else if error_type.as_deref() == Some("refusal")
        || matches!(
            error_code.as_deref(),
            Some("content_filter" | "content_policy_violation")
        )
        || [
            "content filtering",
            "content policy",
            "content_policy_violation",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
    {
        FailureKind::Refusal
    } else if is_transport_error(
        error_type.as_deref(),
        error_code.as_deref(),
        status_code,
        &lower,
    ) {
        FailureKind::Transport
    } else {
        FailureKind::Unknown
    };
    let mut failure = Failure::new(kind, message);
    if kind == FailureKind::Quota {
        failure.reset_at = extract_reset_at(&failure.message, &lower);
        failure.reset_at_from_text = failure.reset_at.is_some();
    }
    failure
}

struct ParsedStream {
    result: Option<Value>,
    start_id: Option<String>,
    answer: Option<(String, Option<String>)>,
    ended: bool,
    turn_interrupted: bool,
    last_error: Option<Failure>,
}

fn scan_stream(bytes: &[u8]) -> ParsedStream {
    let mut parsed = ParsedStream {
        result: None,
        start_id: None,
        answer: None,
        ended: false,
        turn_interrupted: false,
        last_error: None,
    };
    let mut turn_id = None;
    for event in bytes
        .split(|b| *b == b'\n')
        .filter(|line| !line.iter().all(u8::is_ascii_whitespace))
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
    {
        if event["type"] == "result" {
            parsed.result = Some(event);
            continue;
        }
        let data = &event["data"];
        if !event["agentId"].is_null() || !data["parentToolCallId"].is_null() {
            continue;
        }
        let next_id = data["turnId"].as_str();
        match event["type"].as_str() {
            Some("session.start") => {
                parsed.start_id = data["sessionId"].as_str().map(str::to_owned);
            }
            Some("assistant.turn_start") => {
                turn_id = next_id.map(str::to_owned);
                parsed.answer = None;
                parsed.ended = false;
                parsed.turn_interrupted = false;
            }
            Some("assistant.message")
                if next_id.is_some() && next_id == turn_id.as_deref() && !parsed.ended =>
            {
                parsed.answer = data["toolRequests"]
                    .as_array()
                    .filter(|tools| tools.is_empty())
                    .and_then(|_| data["content"].as_str())
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| {
                        (
                            s.to_owned(),
                            data["model"]
                                .as_str()
                                .filter(|m| is_valid_model(m))
                                .map(str::to_owned),
                        )
                    });
            }
            Some("assistant.turn_end") if next_id.is_some() && next_id == turn_id.as_deref() => {
                parsed.ended = true;
            }
            Some("session.error") => {
                parsed.last_error = Some(classify_session_error(data));
                parsed.turn_interrupted = true;
            }
            Some("abort") => {
                parsed.turn_interrupted = true;
            }
            _ => {}
        }
    }
    parsed
}

fn confirm_session_id<'a>(
    start_id: Option<&'a str>,
    result_id: Option<&'a str>,
    expected: Option<&str>,
) -> Result<&'a str, Failure> {
    if start_id.is_some() && result_id.is_some() && start_id != result_id {
        return Err(Failure::new(
            FailureKind::Unknown,
            "Copilot reported conflicting session UUIDs.",
        ));
    }
    result_id
        .or(start_id)
        .filter(|id| is_canonical_uuid(id) && expected.is_none_or(|wanted| wanted == *id))
        .ok_or_else(|| {
            Failure::new(
                FailureKind::Unknown,
                "Copilot did not confirm the session UUID.",
            )
        })
}

fn finish_completed(
    report: &mut Report,
    id: &str,
    content: String,
    model: Option<String>,
    result: Option<&Value>,
) {
    report.completed = true;
    report.thread_id = Some(id.to_owned());
    report.content = Some(content);
    report.model = model;
    report.usage = result.and_then(premium_usage);
}

fn apply_session_error(report: &mut Report, failure: Failure, confirmed_id: Option<&str>) {
    if failure.kind != FailureKind::Authentication {
        report.thread_id = confirmed_id.map(str::to_owned);
        report.diagnostic = Some(failure.message.clone());
    }
    report.failure = Some(failure);
}

fn parse(run: &Finished, stdout: Stdout<'_>, _output: &str, expected: Option<&str>) -> Report {
    let mut report = Report::default();
    if run.stdout.truncated() {
        if run.code != Some(0) {
            report.failure = cli_failure(run.stderr.head(), expected);
        }
        return report;
    }

    let stream = scan_stream(stdout.completion);
    let result_status = stream
        .result
        .as_ref()
        .and_then(|event| event["exitCode"].as_i64());
    let result_id = stream
        .result
        .as_ref()
        .and_then(|event| event["sessionId"].as_str());
    let confirmed = confirm_session_id(stream.start_id.as_deref(), result_id, expected);
    let completed_answer = stream
        .answer
        .filter(|_| stream.ended && !stream.turn_interrupted);

    if run.code != Some(0) || result_status != Some(0) {
        if let Some(failure) = cli_failure(run.stderr.head(), expected) {
            report.failure = Some(failure);
            return report;
        }
        if let Some(failure) = stream.last_error.filter(|_| completed_answer.is_none()) {
            apply_session_error(&mut report, failure, confirmed.ok());
            return report;
        }
        if let Some(code) = result_status.filter(|&code| code != 0) {
            report.failure = Some(Failure::new(
                FailureKind::Unknown,
                format!("Copilot reported exit code {code}."),
            ));
            return report;
        }
        if let (Some(exit_code), Some((content, model))) =
            (run.code.filter(|&code| code != 0), completed_answer)
        {
            match confirmed {
                Ok(session_id) => {
                    finish_completed(
                        &mut report,
                        session_id,
                        content,
                        model,
                        stream.result.as_ref(),
                    );
                    report.accept_nonzero_exit = true;
                    report.diagnostic = Some(format!(
                        "Copilot exited with status {exit_code} after completing the turn; post-answer cleanup or side effects cannot be verified."
                    ));
                }
                Err(failure) => report.failure = Some(failure),
            }
        }
        return report;
    }

    let session_id = match confirmed {
        Ok(id) => id,
        Err(failure) => {
            report.failure = Some(failure);
            return report;
        }
    };
    if let Some((content, model)) = completed_answer {
        finish_completed(
            &mut report,
            session_id,
            content,
            model,
            stream.result.as_ref(),
        );
    } else if let Some(failure) = stream.last_error {
        apply_session_error(&mut report, failure, Some(session_id));
    } else {
        report.failure = Some(Failure::new(
            FailureKind::Unknown,
            "Copilot did not report a completed assistant answer.",
        ));
    }
    report
}
