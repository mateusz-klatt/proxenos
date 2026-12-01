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

const TEXT_CLASSIFIERS: &[(FailureKind, &[&str])] = &[
    (
        FailureKind::Authentication,
        &[
            "authorization error",
            "you may need to run /login",
            "authentication failed",
            "401 unauthorized",
        ],
    ),
    (
        FailureKind::Quota,
        &[
            "exceeded your monthly quota",
            "quota_exceeded",
            "usage limit",
            "rate limit",
            "too many requests",
        ],
    ),
    (
        FailureKind::Refusal,
        &[
            "content filtering",
            "content policy",
            "content_policy_violation",
        ],
    ),
];

const TRANSPORT_NEEDLES: &[&str] = &[
    "etimedout",
    "econnreset",
    "econnrefused",
    "error sending request for url",
    "client error (connect)",
    "operation timed out",
];

fn structured_session_kind(
    error_type: Option<&str>,
    error_code: Option<&str>,
    status_code: Option<u64>,
) -> Option<FailureKind> {
    if matches!(error_type, Some("authorization" | "authentication"))
        || matches!(status_code, Some(401 | 403))
    {
        Some(FailureKind::Authentication)
    } else if matches!(error_type, Some("quota" | "rate_limit"))
        || error_code == Some("quota_exceeded")
        || matches!(status_code, Some(402 | 429))
    {
        Some(FailureKind::Quota)
    } else if error_type == Some("refusal")
        || matches!(
            error_code,
            Some("content_filter" | "content_policy_violation")
        )
    {
        Some(FailureKind::Refusal)
    } else if matches!(error_type, Some("transport" | "network"))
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
    {
        Some(FailureKind::Transport)
    } else if status_code.is_some_and(|status| (400..500).contains(&status)) {
        Some(FailureKind::Unknown)
    } else {
        None
    }
}

fn capi_error_status(lower: &str) -> Option<u16> {
    lower.match_indices("capierror:").find_map(|(pos, needle)| {
        let rest = lower[pos + needle.len()..].trim_start();
        let len = rest.bytes().take_while(u8::is_ascii_digit).count();
        (len == 3).then(|| rest[..3].parse().ok()).flatten()
    })
}

fn classify_text_error(lower: &str) -> FailureKind {
    if let Some(kind) = TEXT_CLASSIFIERS.iter().find_map(|&(kind, needles)| {
        needles
            .iter()
            .any(|needle| lower.contains(needle))
            .then_some(kind)
    }) {
        return kind;
    }
    if let Some(status) = capi_error_status(lower)
        && (400..=599).contains(&status)
    {
        return if status >= 500 {
            FailureKind::Transport
        } else {
            FailureKind::Unknown
        };
    }
    if TRANSPORT_NEEDLES
        .iter()
        .any(|needle| lower.contains(needle))
    {
        FailureKind::Transport
    } else {
        FailureKind::Unknown
    }
}

// Only CLI error events reach this classifier, never assistant answers or tool output.
fn classify_session_error(data: &Value) -> Failure {
    let raw_type = data["errorType"].as_str();
    let raw_code = data["errorCode"].as_str();
    let status_code = data["statusCode"].as_u64();
    // Preserve provider casing in Failure.message/diagnostic so case-sensitive D2 redaction detectors match.
    let message = session_error_message(data, raw_type, raw_code, status_code);
    let error_type = raw_type.map(str::to_ascii_lowercase);
    let error_code = raw_code.map(str::to_ascii_lowercase);
    let lower = message.to_ascii_lowercase();
    let kind = structured_session_kind(error_type.as_deref(), error_code.as_deref(), status_code)
        .unwrap_or_else(|| classify_text_error(&lower));
    let mut failure = Failure::new(kind, message);
    if kind == FailureKind::Quota {
        failure.reset_at = extract_reset_at(&failure.message, &lower);
        failure.reset_at_from_text = failure.reset_at.is_some();
    }
    failure
}

struct ParsedStream {
    result: Option<Value>,
    result_conflict: bool,
    start_id: Option<String>,
    start_conflict: bool,
    answer: Option<(String, Option<String>)>,
    ended: bool,
    turn_interrupted: bool,
    malformed_after_answer: bool,
    last_error: Option<Failure>,
}

fn scan_stream(bytes: &[u8]) -> ParsedStream {
    let mut parsed = ParsedStream {
        result: None,
        result_conflict: false,
        start_id: None,
        start_conflict: false,
        answer: None,
        ended: false,
        turn_interrupted: false,
        malformed_after_answer: false,
        last_error: None,
    };
    let mut turn_id = None;
    for line in bytes
        .split(|b| *b == b'\n')
        .filter(|line| !line.iter().all(u8::is_ascii_whitespace))
    {
        let Ok(event) = serde_json::from_slice::<Value>(line) else {
            if parsed.answer.is_some() {
                parsed.malformed_after_answer = true;
            }
            continue;
        };
        if event["type"] == "result" {
            if let Some(first) = &parsed.result
                && first != &event
            {
                parsed.result_conflict = true;
            }
            parsed.result.get_or_insert(event);
            continue;
        }
        let data = &event["data"];
        if !event["agentId"].is_null() || !data["parentToolCallId"].is_null() {
            continue;
        }
        let next_id = data["turnId"].as_str();
        match event["type"].as_str() {
            Some("session.start") => match data["sessionId"].as_str() {
                Some(id) if parsed.start_id.as_deref().is_none_or(|prev| prev == id) => {
                    parsed.start_id.get_or_insert_with(|| id.to_owned());
                }
                _ => parsed.start_conflict = true,
            },
            Some("assistant.turn_start") => {
                turn_id = next_id.map(str::to_owned);
                parsed.answer = None;
                parsed.ended = false;
                parsed.turn_interrupted = false;
                parsed.malformed_after_answer = false;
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
    start_conflict: bool,
    result_id: Option<&'a str>,
    result_conflict: bool,
    expected: Option<&str>,
) -> Result<&'a str, Failure> {
    if start_conflict
        || result_conflict
        || (start_id.is_some() && result_id.is_some() && start_id != result_id)
    {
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

fn is_acceptable_late_exit(code: i32) -> bool {
    #[cfg(unix)]
    {
        (1..=128).contains(&code)
    }
    #[cfg(windows)]
    {
        code != 0 && (code as u32) < 0xC000_0000
    }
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
    let confirmed = confirm_session_id(
        stream.start_id.as_deref(),
        stream.start_conflict,
        result_id,
        stream.result_conflict,
        expected,
    );
    let completed_answer = stream.answer.filter(|_| stream.ended);

    if run.code != Some(0) || result_status != Some(0) || stream.result_conflict {
        if let Some(failure) = cli_failure(run.stderr.head(), expected) {
            report.failure = Some(failure);
            return report;
        }
        let interrupted_or_incomplete = completed_answer.is_none() || stream.turn_interrupted;
        if let Some(failure) = stream.last_error.filter(|_| interrupted_or_incomplete) {
            apply_session_error(&mut report, failure, confirmed.ok());
            return report;
        }
        if stream.result_conflict {
            report.failure = Some(Failure::new(
                FailureKind::Unknown,
                "Copilot reported conflicting result records.",
            ));
            return report;
        }
        if let Some(code) = result_status.filter(|&code| code != 0) {
            report.failure = Some(Failure::new(
                FailureKind::Unknown,
                format!("Copilot reported exit code {code}."),
            ));
            return report;
        }
        if let (Some(exit_code), Some((content, model))) = (
            run.code
                .filter(|&code| code != 0 && is_acceptable_late_exit(code)),
            completed_answer.filter(|_| {
                result_status == Some(0)
                    && !stream.turn_interrupted
                    && !stream.malformed_after_answer
            }),
        ) {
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
        if let Some(failure) = stream.last_error {
            report.diagnostic = Some(failure.message);
        }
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
