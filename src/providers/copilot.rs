//! Copilot print mode emits events followed by a result for the session.

use std::path::Path;

use serde_json::{Value, json};

use super::version::{VersionFormat, VersionSignature};
use super::{
    CommandLine, Failure, Provider, Report, Stdout, Turn, is_canonical_uuid, is_valid_model,
    jsonl_events,
};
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

fn is_main_event(event: &Value) -> bool {
    event["agentId"].is_null()
        && event["parentToolCallId"].is_null()
        && event["data"]["parentToolCallId"].is_null()
}

fn unavailable_query(events: impl Iterator<Item = Value>, session_id: &str) -> Option<String> {
    let mut matching_session = true;
    let mut turn_id = None;
    let mut message = None;
    for event in events.filter(is_main_event) {
        let data = &event["data"];
        let kind = event["type"].as_str();
        let event_turn_id = data["turnId"].as_str();
        match kind {
            Some("session.start" | "result") => {
                matching_session =
                    kind == Some("result") || data["sessionId"].as_str() == Some(session_id);
                turn_id = None;
                message = None;
            }
            Some("assistant.turn_start") => {
                turn_id = event_turn_id.map(str::to_owned);
                message = None;
            }
            Some("session.error")
                if matching_session
                    && turn_id
                        .as_deref()
                        .zip(event_turn_id)
                        .is_none_or(|(current, reported)| current == reported) =>
            {
                message = data["message"]
                    .as_str()
                    .filter(|text| !text.trim().is_empty())
                    .filter(|_| data["errorType"] == "query" && data["statusCode"] == 503)
                    .map(str::to_owned);
            }
            _ => {}
        }
    }
    message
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
    let id = terminal["sessionId"]
        .as_str()
        .filter(|id| is_canonical_uuid(id));
    if run.code != Some(0) || status != Some(0) {
        report.failure = cli_failure(run.stderr.head(), expected).or_else(|| {
            status.filter(|&code| code != 0).map(|code| {
                if !run.stdout.truncated()
                    && is_main_event(&terminal)
                    && let Some(id) = id
                    && expected.is_none_or(|expected| expected == id)
                    && let Some(message) = unavailable_query(
                        lines.filter_map(|line| serde_json::from_slice(line).ok()),
                        id,
                    )
                {
                    report.diagnostic = Some(message);
                    return Failure::new(FailureKind::Unknown, "Copilot reported HTTP 503.");
                }
                Failure::new(
                    FailureKind::Unknown,
                    format!("Copilot reported exit code {code}."),
                )
            })
        });
        return report;
    }
    if id.is_none() || expected.is_some() && expected != id {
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
    for event in start_events.chain(lines.filter_map(|line| serde_json::from_slice(line).ok())) {
        let data = &event["data"];
        if !event["agentId"].is_null() || !data["parentToolCallId"].is_null() {
            continue;
        }
        let next_id = data["turnId"].as_str();
        match event["type"].as_str() {
            Some("session.start") if data["sessionId"].as_str() != id => {
                report.failure = Some(Failure::new(
                    FailureKind::Unknown,
                    "Copilot reported conflicting session UUIDs.",
                ));
                return report;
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
    } else if !run.stdout.truncated() {
        report.failure = Some(Failure::new(
            FailureKind::Unknown,
            "Copilot did not report a completed assistant answer.",
        ));
    }
    report
}
