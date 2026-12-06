//! Grok Build writes one JSON object for a headless turn.

use std::path::Path;

use serde_json::Value;
use uuid::Uuid;

use super::version::{VersionFormat, VersionSignature};
use super::{
    CommandLine, Failure, InterruptedSessionNotes, Provider, Report, Stdout, Turn, is_valid_model,
    token_usage,
};
use crate::envelope::FailureKind;
use crate::supervise::Finished;

const INTERRUPTED_TURN_HISTORY: &str = "Grok keeps the interrupted turn in the session history.";

pub(crate) const SPEC: Provider = Provider {
    delegation_env: &[("IRIS_GROK_NO_WAKE", "1")],
    empty_stdout_timeout_hint: Some(concat!(
        "Grok may be waiting on user MCP servers that are still starting. Check `grok mcp list`. ",
        "An operator can disable servers with `disabled_mcp_servers` in ~/.grok/config.toml.",
    )),
    interrupted_start_notes: Some(&InterruptedSessionNotes {
        message: concat!(
            "Proxenos chose the session UUID. ",
            "In a WSL run killed after three seconds, Grok reopened the session without the interrupted turn in its history. ",
            "Treat any saved history as completed turns only. ",
            "Proxenos cannot verify that this session can be reopened. ",
            "Send the task again with grok-reply using the original settings. ",
            "Omit expert and include any needed role guidance in instructions. ",
            "Session persistence after a later interruption is unmeasured.",
        ),
        not_claimed: INTERRUPTED_TURN_HISTORY,
    }),
    interrupted_reply_notes: Some(&InterruptedSessionNotes {
        message: concat!(
            "The session UUID came from the reply request. ",
            "Proxenos cannot verify that the session can be reopened. ",
            "The interrupted turn may be missing from its history. ",
            "Send the task again with grok-reply using the original settings.",
        ),
        not_claimed: INTERRUPTED_TURN_HISTORY,
    }),
    terminal_line: None,
    ..super::full_access_print! {
        name: "grok",
        version: VersionFormat {
            product: "Grok",
            signature: Some(VersionSignature::Prefixes(&["grok "])),
            bare_semver: false,
        },
        unix_dirs: &[("HOME", ".local/bin"), ("HOME", ".grok/bin")],
        efforts: &["low", "medium", "high", "xhigh"],
        full_access: "Grok auto-approves tool executions with --always-approve. We have not verified a read-only configuration across its tools.",
        completion_evidence: Whole,
        handlers: (prepare, argv, parse),
    }
};

fn prepare(turn: &mut Turn) -> Result<(), String> {
    turn.require_session_uuid("Grok")?;
    if turn.thread_id.is_none() {
        turn.starting_session_id = Some(Uuid::new_v4().to_string());
    }
    Ok(())
}

fn argv(turn: &Turn, _output: &Path) -> CommandLine {
    let (flag, id) = match &turn.thread_id {
        Some(id) => ("--resume", id),
        None => (
            "--session-id",
            turn.starting_session_id
                .as_ref()
                .expect("Grok start preflight chose a session UUID"),
        ),
    };
    CommandLine::for_print_turn(turn, &["--always-approve"], [flag.into(), id.into()])
}

// A model usage entry records model calls. Multiple entries do not identify one answer model.
fn sole_model(usage: &Value) -> Option<String> {
    let mut entries = usage.as_object()?.iter();
    let (model, counts) = entries.next()?;
    (entries.next().is_none()
        && is_valid_model(model)
        && counts["modelCalls"].as_u64().is_some_and(|n| n > 0))
    .then(|| model.clone())
}

fn parse(run: &Finished, stdout: Stdout<'_>, _output: &str, expected: Option<&str>) -> Report {
    let mut report = Report::default();
    let Ok(value) = serde_json::from_slice::<Value>(stdout.completion) else {
        return report;
    };
    if value["type"] == "error" {
        if let Some(message) = value["message"].as_str().filter(|s| !s.trim().is_empty()) {
            let kind = if message.lines().next()
                == Some("Not signed in. To authenticate without a browser, run:")
            {
                FailureKind::Authentication
            } else {
                FailureKind::Unknown
            };
            report.failure = Some(Failure::new(kind, message));
        }
        return report;
    }
    if run.code != Some(0) {
        return report;
    }
    let Some(id) = value["sessionId"]
        .as_str()
        .filter(|id| Some(*id) == expected)
    else {
        report.failure = Some(Failure::new(
            FailureKind::Unknown,
            "Grok did not confirm the session UUID.",
        ));
        return report;
    };
    if value["stopReason"] != "end_turn" || value["num_turns"].as_u64().is_none_or(|n| n == 0) {
        report.failure = Some(Failure::new(
            FailureKind::Unknown,
            "Grok did not report a completed turn.",
        ));
        return report;
    }
    let Some(text) = value["text"].as_str().filter(|s| !s.trim().is_empty()) else {
        report.failure = Some(Failure::new(
            FailureKind::Unknown,
            "Grok completed the turn without an answer.",
        ));
        return report;
    };
    report.completed = true;
    report.thread_id = Some(id.to_owned());
    report.content = Some(text.to_owned());
    report.model = sole_model(&value["modelUsage"]);
    report.usage = token_usage(
        &value["usage"],
        &[
            "input_tokens",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
            "output_tokens",
            "reasoning_tokens",
            "total_tokens",
        ],
    );
    report
}
