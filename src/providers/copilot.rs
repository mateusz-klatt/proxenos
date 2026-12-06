//! Copilot print mode emits events followed by a result for the session.

use std::path::Path;

use serde_json::{Value, json};

use super::version::{VersionFormat, VersionSignature};
use super::{
    CommandLine, Failure, Provider, Report, Stdout, Turn, is_canonical_uuid, is_valid_model,
    jsonl_events,
};
use crate::envelope::FailureKind;
use crate::supervise::{Ending, Finished};

pub(super) const SPEC: Provider = Provider {
    terminal_line: Some(is_terminal_line),
    ..super::full_access_print! {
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
    }
};

/// Copilot ends its stream with a `result` object for the main session. A subagent's or a
/// tool's nested result is not the end of the turn.
fn is_terminal_line(line: &[u8]) -> bool {
    serde_json::from_slice::<Value>(line)
        .is_ok_and(|event| event["type"] == "result" && is_main_event(&event))
}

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

fn is_main_event(event: &Value) -> bool {
    event["agentId"].is_null()
        && event["parentToolCallId"].is_null()
        && event["data"]["parentToolCallId"].is_null()
}

/// The last main-session error with text in the final turn of `session_id`, if any, and whether
/// that turn also had a main-session error with text that names no turn.
fn final_session_errors<'a>(events: &'a [Value], session_id: &str) -> (Option<&'a Value>, bool) {
    let mut matching_session = true;
    let mut turn_id = None;
    let mut error = None;
    let mut unattributed = false;
    for event in events.iter().filter(|event| is_main_event(event)) {
        let data = &event["data"];
        let kind = event["type"].as_str();
        let event_turn_id = data["turnId"].as_str();
        match kind {
            Some("session.start" | "result") => {
                matching_session =
                    kind == Some("result") || data["sessionId"].as_str() == Some(session_id);
                turn_id = None;
                error = None;
                unattributed = false;
            }
            Some("assistant.turn_start") => {
                turn_id = event_turn_id.map(str::to_owned);
                error = None;
                unattributed = false;
            }
            // An error without text neither classifies nor clears an earlier one.
            Some("session.error")
                if matching_session
                    && data["message"]
                        .as_str()
                        .is_some_and(|text| !text.trim().is_empty()) =>
            {
                match (turn_id.as_deref(), event_turn_id) {
                    (Some(current), Some(other)) if current != other => {}
                    // Not attributed to the open turn, so it does not classify the failure, but
                    // it is still an error during that turn.
                    (Some(_), None) => unattributed = true,
                    _ => error = Some(data),
                }
            }
            _ => {}
        }
    }
    (error, unattributed)
}

/// Text that starts `Model "<name>" is not available`, with a non-empty name and no quote in it.
fn is_unavailable_model(text: &str) -> bool {
    text.strip_prefix("Model \"")
        .and_then(|rest| rest.split_once('"'))
        .is_some_and(|(name, rest)| !name.is_empty() && rest.starts_with(" is not available"))
}

/// Maps the structured fields of a Copilot `session.error` onto an existing failure kind.
///
/// The field values are those Copilot 1.0.105–1.0.118 recorded: `errorType` `authorization`,
/// `quota` and `query`, `errorCode` `quota_exceeded`, and HTTP status codes. The text of an
/// authentication error is never kept. Other text goes to the diagnostic, where D2 redaction and
/// its length limit apply.
fn session_failure(data: &Value) -> (Failure, Option<String>) {
    let status = data["statusCode"].as_i64();
    let error_type = data["errorType"].as_str();
    let text = data["message"].as_str().unwrap_or_default();
    if status == Some(401) || error_type == Some("authorization") {
        let failure = Failure::new(
            FailureKind::Authentication,
            "Copilot reported an authentication error.",
        );
        return (failure, None);
    }
    let (kind, message) = if matches!(status, Some(402 | 429))
        || error_type == Some("quota")
        || data["errorCode"] == "quota_exceeded"
    {
        (
            FailureKind::Quota,
            "Copilot reported that a quota or rate limit was reached.".to_owned(),
        )
    } else if is_unavailable_model(text) {
        (
            FailureKind::InvalidRequest,
            "Copilot reported that the requested model is not available.".to_owned(),
        )
    } else if let Some(status) = status {
        (
            FailureKind::Unknown,
            format!("Copilot reported HTTP {status}."),
        )
    } else {
        (
            FailureKind::Unknown,
            "Copilot reported a session error.".to_owned(),
        )
    };
    (Failure::new(kind, message), Some(text.to_owned()))
}

/// Whether a run that ended this way can be a late exit: when the process exited by itself, or
/// was stopped after the grace that its result line started (ADR 009).
fn ending_allows_late_exit(ending: &Ending) -> bool {
    matches!(ending, Ending::Exited | Ending::AfterTerminalLine)
}

fn parse(run: &Finished, stdout: Stdout<'_>, _output: &str, expected: Option<&str>) -> Report {
    let mut report = Report::default();
    if run.stdout.truncated() && run.code != Some(0) {
        report.failure = cli_failure(run.stderr.head(), expected);
        return report;
    }
    let mut lines = stdout
        .completion
        .split(|b| *b == b'\n')
        .filter(|line| !line.iter().all(u8::is_ascii_whitespace));
    let terminal: Value = lines
        .next_back()
        .and_then(|line| serde_json::from_slice(line).ok())
        .unwrap_or(Value::Null);
    let result = (terminal["type"] == "result").then_some(&terminal);
    let status = result.and_then(|event| event["exitCode"].as_i64());
    let id = result
        .and_then(|event| event["sessionId"].as_str())
        .filter(|id| is_canonical_uuid(id));
    let events: Vec<Value> = lines
        .filter_map(|line| serde_json::from_slice(line).ok())
        .collect();
    // Only an intact stream whose last line is this session's main terminal event can speak for
    // the final turn: attribute an error to it, or report that it succeeded.
    let confirmed = id.filter(|id| {
        !run.stdout.truncated()
            && status.is_some()
            && is_main_event(&terminal)
            && expected.is_none_or(|expected| expected == *id)
    });
    let (session_error, unattributed) =
        confirmed.map_or((None, false), |id| final_session_errors(&events, id));
    let cli = cli_failure(run.stderr.head(), expected);
    // A late exit: Copilot's own result says the turn succeeded, but the process then exited by
    // itself with an ordinary non-zero status, or was stopped after the grace that its result
    // line started (ADR 009). Any other stop by Proxenos is never one, even when the stopped
    // process reports such a status. The answer is checked below like any other.
    let late_exit = if matches!(run.ending, Ending::AfterTerminalLine) {
        Some(None)
    } else {
        run.code.filter(|code| (1..=128).contains(code)).map(Some)
    }
    .filter(|_| {
        ending_allows_late_exit(&run.ending)
            && !run.accounting.memory_limit_exceeded
            && status == Some(0)
            && confirmed.is_some()
            && session_error.is_none()
            && !unattributed
            && cli.is_none()
    });
    if (run.code != Some(0) && late_exit.is_none()) || status != Some(0) {
        report.failure = cli.or_else(|| match session_error {
            Some(data) => {
                let (failure, diagnostic) = session_failure(data);
                report.diagnostic = diagnostic;
                Some(failure)
            }
            None => status.filter(|&code| code != 0).map(|code| {
                Failure::new(
                    FailureKind::Unknown,
                    format!("Copilot reported exit code {code}."),
                )
            }),
        });
        return report;
    }
    if id.is_none() || !is_main_event(&terminal) || expected.is_some() && expected != id {
        report.failure = Some(Failure::new(
            FailureKind::Unknown,
            "Copilot did not confirm the session UUID.",
        ));
        return report;
    }

    let mut turn_id = None;
    let mut answer = None;
    let mut ended = false;
    // Session and turn IDs can come from the head. The answer and turn end must be in the suffix.
    let start_events = jsonl_events(stdout.head).filter(|event| {
        matches!(
            event["type"].as_str(),
            Some("session.start" | "assistant.turn_start")
        )
    });
    for event in start_events.chain(events) {
        if !is_main_event(&event) {
            continue;
        }
        let data = &event["data"];
        let next_id = data["turnId"].as_str();
        match event["type"].as_str() {
            Some("session.start") if data["sessionId"].as_str() != id => {
                report.failure = Some(Failure::new(
                    FailureKind::Unknown,
                    "Copilot reported conflicting session UUIDs.",
                ));
                return report;
            }
            // A session boundary ends the turn before it, as it does for error attribution.
            Some("session.start" | "result") => {
                turn_id = None;
                answer = None;
                ended = false;
            }
            Some("assistant.turn_start") => {
                turn_id = next_id.map(str::to_owned);
                answer = None;
                ended = false;
            }
            Some("assistant.message")
                if next_id.is_some() && next_id == turn_id.as_deref() && !ended =>
            {
                answer = data["toolRequests"]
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
                ended = true
            }
            _ => {}
        }
    }
    if let Some((content, model)) = answer.filter(|_| ended) {
        report.completed = true;
        report.thread_id = id.map(str::to_owned);
        report.content = Some(content);
        report.model = model;
        let premium = &terminal["usage"]["premiumRequests"];
        report.usage = premium
            .as_f64()
            .filter(|n| *n >= 0.0)
            .map(|_| json!({"premium_requests":premium}));
        if let Some(code) = late_exit {
            report.accept_nonzero_exit = true;
            let mut diagnostic = match code {
                Some(code) => {
                    format!("Copilot exited with status {code} after it reported a completed turn.")
                }
                None => "Copilot was still running after its result line reported a completed turn, so Proxenos stopped it.".to_owned(),
            };
            // A truncated capture can cut a secret where no detector matches it, so its excerpt
            // is left out instead of having it withhold the sentence above.
            if run.stderr.truncated() {
                diagnostic
                    .push_str(" Its standard error exceeded the capture limit and is not shown.");
            } else {
                let stderr = String::from_utf8_lossy(run.stderr.head());
                if !stderr.trim().is_empty() {
                    diagnostic.push('\n');
                    diagnostic.push_str(&stderr);
                }
            }
            report.diagnostic = Some(diagnostic);
        }
    // After a late exit without a completed answer, the exit stays the observed failure.
    } else if late_exit.is_none() && !run.stdout.truncated() {
        report.failure = Some(Failure::new(
            FailureKind::Unknown,
            "Copilot did not report a completed assistant answer.",
        ));
    }
    report
}
