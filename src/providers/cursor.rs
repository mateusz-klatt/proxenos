//! Cursor documents one JSON object on a successful print-mode turn.
use std::path::Path;

use serde::Deserialize;

use super::{CommandLine, Failure, Provider, Report, Turn, is_canonical_uuid};
use crate::envelope::FailureKind;
use crate::supervise::Finished;

pub(crate) const SPEC: Provider = Provider {
    name: "cursor",
    cli: "cursor-agent",
    #[cfg(unix)]
    install_dirs: &[("HOME", ".local/bin")],
    #[cfg(windows)]
    install_dirs: &[],
    delegation_env: &[],
    efforts: &[],
    start_settings: &["model", "cwd", "access", "mode", "instructions"],
    reply_settings: &["cwd", "access", "mode", "instructions"],
    access: &[(
        "full",
        "Proxenos passes --force to accept workspace trust and request unattended command execution subject to Cursor's deny rules. Cursor controls MCP approval and sandboxing. Read-only is unavailable.",
    )],
    fixed_instructions: false,
    reply_model: false,
    missing_reply_session: Some(
        "Proxenos has no saved start for this thread. Cursor would silently start an empty session under the same ID if that ID is unknown to Cursor.",
    ),
    not_claimed: &["Cursor retained the earlier conversation behind a matching reply UUID."],
    read_only_not_claimed: &[],
    empty_stdout_timeout_hint: None,
    interrupted_start_notes: None,
    interrupted_reply_notes: None,
    prepare,
    argv,
    parse,
};

fn prepare(turn: &mut Turn) -> Result<(), String> {
    turn.require_session_uuid("Cursor")
}

fn argv(turn: &Turn, _output: &Path) -> CommandLine {
    let mut args = vec![
        "--print".into(),
        "--output-format".into(),
        "json".into(),
        "--force".into(),
    ];
    if let Some(id) = &turn.thread_id {
        args.push(format!("--resume={id}").into());
    } else if let Some(model) = &turn.settings.model {
        args.extend(["--model".into(), model.into()]);
    }
    args.extend([
        "--".into(),
        format!("{}\n\n{}", turn.guidance, turn.prompt).into(),
    ]);
    CommandLine {
        args,
        cli_timeout_ms: None,
    }
}

#[derive(Deserialize)]
struct Terminal {
    #[serde(rename = "type")]
    kind: String,
    subtype: String,
    is_error: bool,
    result: String,
    session_id: String,
}

fn parse(run: &Finished, _output: &str, expected: Option<&str>) -> Report {
    const AUTH: &str = "Error: Authentication required. Please run 'agent login' first, or set CURSOR_API_KEY environment variable.";
    let mut report = Report::default();
    if run.code != Some(0) {
        if run.code == Some(1)
            && run.stdout.total == 0
            && !run.stderr.truncated()
            && run.stderr.bytes.trim_ascii_end() == AUTH.as_bytes()
        {
            report.failure = Some(Failure::new(FailureKind::Authentication, AUTH));
        }
        return report;
    }
    // Serde also permits a positional array when deserializing a struct. Cursor specifies an object.
    if run.stdout.truncated() || !run.stdout.bytes.trim_ascii_start().starts_with(b"{") {
        return report;
    }
    let Ok(terminal) = serde_json::from_slice::<Terminal>(&run.stdout.bytes) else {
        return report;
    };
    if terminal.kind != "result"
        || terminal.subtype != "success"
        || terminal.is_error
        || terminal.result.trim().is_empty()
    {
        return report;
    }
    if !is_canonical_uuid(&terminal.session_id)
        || expected.is_some_and(|id| id != terminal.session_id)
    {
        report.failure = Some(Failure::new(
            FailureKind::Unknown,
            "Cursor did not confirm the session UUID.",
        ));
        return report;
    }
    report.completed = true;
    report.thread_id = Some(terminal.session_id);
    report.content = Some(terminal.result);
    report
}
