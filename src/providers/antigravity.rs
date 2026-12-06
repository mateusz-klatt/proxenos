//! Antigravity's print command returns one JSON result for the turn.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::version::{VersionFormat, VersionSignature};
use super::{
    CommandLine, CompletionEvidence, Failure, Provider, Report, Stdout, Turn, is_valid_model,
};
use crate::envelope::FailureKind;
use crate::supervise::Finished;

pub(super) const SPEC: Provider = Provider {
    name: "antigravity",
    cli: "agy",
    version: VersionFormat {
        product: "Antigravity",
        signature: Some(VersionSignature::Prefixes(&["agy "])),
        bare_semver: true,
    },
    #[cfg(unix)]
    install_dirs: &[("HOME", ".local/bin")],
    #[cfg(windows)]
    install_dirs: &[("LOCALAPPDATA", "agy/bin")],
    delegation_env: &[],
    efforts: &[],
    access: &[
        (
            "full",
            "Antigravity approves tools without an interactive prompt.",
        ),
        (
            "read-only",
            "Antigravity denies shell permission in print mode. It can still write files, search the web and fetch URLs.",
        ),
    ],
    fixed_instructions: false,
    reply_model: true,
    not_claimed: &[],
    read_only_not_claimed: &[],
    empty_stdout_timeout_hint: None,
    host_lock: Some("antigravity"),
    stderr_notices: &[],
    completion_evidence: CompletionEvidence::Whole,
    interrupted_start_notes: None,
    interrupted_reply_notes: None,
    terminal_line: None,
    prepare,
    argv,
    parse,
};

fn conversations() -> Option<PathBuf> {
    [
        "PROXENOS_AGY_CONVERSATIONS_DIR",
        "CLAUDE_DELEGATOR_AGY_CONVERSATIONS_DIR",
    ]
    .into_iter()
    .filter_map(std::env::var_os)
    .map(|raw| PathBuf::from(raw.to_str().map(str::trim).map(OsStr::new).unwrap_or(&raw)))
    .find(|path| !path.as_os_str().is_empty())
    .or_else(|| std::env::home_dir().map(|home| home.join(".gemini/antigravity-cli/conversations")))
}

const MAX_CONVERSATION_ID_LEN: usize = 128;

fn is_valid_id(id: &str) -> bool {
    (1..=MAX_CONVERSATION_ID_LEN).contains(&id.len())
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

fn prepare(turn: &mut Turn) -> Result<(), String> {
    let Some(id) = &turn.thread_id else {
        return Ok(());
    };
    // agy can deliver a prompt addressed to an unknown ID to a different conversation.
    // Check the spelling from the directory listing even on case-insensitive filesystems.
    if !is_valid_id(id) {
        return Err("thread_id must be an Antigravity conversation identifier".into());
    }
    let directory =
        conversations().ok_or("Set PROXENOS_AGY_CONVERSATIONS_DIR to the conversation store")?;
    let mut entries = std::fs::read_dir(&directory)
        .map_err(|error| format!("Cannot inspect {}: {error}", directory.display()))?;
    let names = [
        OsString::from(format!("{id}.db")),
        OsString::from(format!("{id}.pb")),
    ];
    let held = entries.any(|entry| {
        entry.is_ok_and(|entry| {
            names.contains(&entry.file_name()) && entry.file_type().is_ok_and(|kind| kind.is_file())
        })
    });
    if !held {
        return Err(format!(
            "No exact regular conversation file for {id} in {}",
            directory.display()
        ));
    }
    Ok(())
}

fn argv(turn: &Turn, log: &Path) -> CommandLine {
    // agy starts its own timer after it sends the turn. Leave room for startup under
    // the supervisor's deadline so the CLI can report a resumable print timeout.
    let print_ms = turn.timeout_ms.saturating_sub(30_000).max(5_000);
    let mut args = vec![
        "--output-format".into(),
        "json".into(),
        "--disable-slash-commands".into(),
        "--print-timeout".into(),
        format!("{print_ms}ms").into(),
        "--log-file".into(),
        log.into(),
    ];
    if let Some(id) = &turn.thread_id {
        args.extend(["--conversation".into(), id.into()]);
    }
    if let Some(model) = &turn.settings.model {
        args.extend(["--model".into(), model.into()]);
    }
    if turn.settings.access == "full" {
        args.push("--dangerously-skip-permissions".into());
    }
    args.extend([
        "--print".into(),
        format!("{}\n\n{}", turn.guidance, turn.prompt).into(),
    ]);
    CommandLine {
        args,
        cli_timeout_ms: Some(print_ms),
    }
}

fn response(bytes: &[u8]) -> Option<Value> {
    fn object(bytes: &[u8]) -> Option<Value> {
        serde_json::from_slice::<Value>(bytes).ok().filter(|v| {
            v["status"].is_string() && (v.get("response").is_some() || v.get("error").is_some())
        })
    }
    object(bytes).or_else(|| bytes.rsplit(|b| *b == b'\n').find_map(object))
}

const SIGN_IN_PROMPT: &str = "Authentication required. Please visit the URL to log in";

fn authentication_failure() -> Failure {
    Failure::new(FailureKind::Authentication, "Antigravity requires sign-in")
}

// Only CLI error channels reach this classifier, never agent-authored `response` text.
fn classify(message: &str, from_json: bool) -> Option<Failure> {
    let lower = message.to_ascii_lowercase();
    let kind = if lower.contains("quota")
        && ["exhaust", "exceed", "quota limit reached"]
            .iter()
            .any(|s| lower.contains(s))
    {
        FailureKind::Quota
    } else if from_json
        && [
            "unauthenticated",
            "authentication required",
            "authentication failed",
            "not authenticated",
        ]
        .iter()
        .any(|s| lower.contains(s))
    {
        return Some(authentication_failure());
    } else if lower.contains("timeout waiting for response") {
        FailureKind::Timeout
    } else if lower.contains("a tool required the \"command\" permission") {
        FailureKind::Refusal
    } else {
        return None;
    };
    let mut failure = Failure::new(kind, message);
    if kind == FailureKind::Quota {
        failure.reset_at = ["resets at ", "reset at "].into_iter().find_map(|marker| {
            let start = lower.find(marker)? + marker.len();
            Some(message[start..].trim().trim_end_matches('.').to_owned())
        });
        failure.reset_at_from_text = failure.reset_at.is_some();
    }
    Some(failure)
}

fn turn_failure(
    error: Option<&str>,
    finished_reason: Option<&str>,
    stderr: &str,
) -> Option<Failure> {
    if let Some(failure) = error.and_then(|message| classify(message, true)) {
        return Some(failure);
    }
    if stderr.lines().any(|line| line.starts_with(SIGN_IN_PROMPT)) {
        return Some(authentication_failure());
    }
    if finished_reason == Some("print_timeout") {
        return Some(Failure::new(
            FailureKind::Timeout,
            error.unwrap_or("Antigravity print timeout"),
        ));
    }
    if error.is_none() {
        return classify(stderr.trim(), false);
    }
    None
}

/// The message agy 1.5.25 logs when it keeps tokens in a file store because it detects an SSH
/// session (measured on macOS, 2026-12-06), and what that means for a sign-in (#116).
const FILE_TOKEN_STORE: &str = "Using file-based token storage because SSH session detected";
const FILE_TOKEN_STORE_SOURCE: &str = "composite_token_storage.go";
const FILE_TOKEN_STORE_HINT: &str = "Antigravity CLI logged that it detected an SSH session and keeps its sign-in in a file store separate from the OS keyring, so a sign-in made outside SSH may not apply here.";

/// Whether `line` is agy's own glog record of the file token store:
/// `I1206 10:57:27.282050      70 composite_token_storage.go:149] <message>`.
fn is_file_token_store_record(line: &str) -> bool {
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let Some((header, message)) = line.split_once("] ") else {
        return false;
    };
    // agy starts its records at the line's first byte; an indented copy is a quote.
    if message != FILE_TOKEN_STORE || header.trim_ascii() != header {
        return false;
    }
    let mut fields = header.split_ascii_whitespace();
    let (Some(level_date), Some(time), Some(pid), Some(source), None) = (
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
    ) else {
        return false;
    };
    let date = level_date.strip_prefix(['I', 'W', 'E', 'F']).unwrap_or("");
    let (clock, micros) = time.split_once('.').unwrap_or_default();
    date.len() == 4
        && digits(date)
        && clock.len() == 8
        && clock.split(':').all(|part| part.len() == 2 && digits(part))
        && digits(micros)
        && digits(pid)
        && source
            .strip_prefix(FILE_TOKEN_STORE_SOURCE)
            .and_then(|rest| rest.strip_prefix(':'))
            .is_some_and(digits)
}

fn parse(finished: &Finished, stdout: Stdout<'_>, log: &str, expected: Option<&str>) -> Report {
    let stderr = String::from_utf8_lossy(finished.stderr.head());
    let mut report = parse_report(response(stdout.completion), &stderr, expected);
    // Only agy's own --log-file counts, never stdout or stderr.
    let file_store = log.lines().any(is_file_token_store_record);
    if file_store
        && report
            .failure
            .as_ref()
            .is_some_and(|failure| failure.kind == FailureKind::Authentication)
    {
        report.authentication_hint = Some(FILE_TOKEN_STORE_HINT);
    }
    report
}

fn parse_report(value: Option<Value>, stderr: &str, expected: Option<&str>) -> Report {
    let Some(value) = value else {
        return Report {
            failure: turn_failure(None, None, stderr),
            ..Report::default()
        };
    };
    let text = |key: &str| value[key].as_str().filter(|s| !s.trim().is_empty());
    let raw_id = text("conversation_id");
    let mut report = Report {
        thread_id: raw_id.filter(|id| is_valid_id(id)).map(String::from),
        ..Report::default()
    };
    let success = value["status"] == "SUCCESS";
    let id_matches = expected.is_none() || expected == report.thread_id.as_deref();
    let foreign_id = expected.is_some() && raw_id.is_some() && expected != raw_id;
    if foreign_id || (success && !id_matches) {
        report.failure = Some(Failure::new(
            FailureKind::Unknown,
            "Antigravity did not confirm the requested conversation ID",
        ));
        return report;
    }
    if id_matches {
        report.model = text("model")
            .filter(|s| is_valid_model(s))
            .map(|s| s.trim().to_owned());
    }
    if !success {
        let error = text("error");
        let failure = turn_failure(error, text("finished_reason"), stderr);
        report.failure = Some(failure.unwrap_or_else(|| {
            let reason = error.unwrap_or_else(|| stderr.trim());
            let reason = if reason.is_empty() {
                "Antigravity returned an unsuccessful status"
            } else {
                reason
            };
            Failure::new(FailureKind::Unknown, reason)
        }));
    } else {
        // Failed Antigravity turns omit `reported.content` (matching the other providers) so
        // `ERROR` records carrying sign-in prompts in `response` never surface or archive.
        report.content = text("response").map(String::from);
        if report.content.is_none() {
            report.failure = Some(turn_failure(None, None, stderr).unwrap_or_else(|| {
                Failure::new(
                    FailureKind::Unknown,
                    "Antigravity returned an empty response",
                )
            }));
        } else {
            report.completed = true;
        }
    }
    report
}
