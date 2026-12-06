//! Codex runs one turn with `exec`. Both start and resume accept config overrides.
use std::ffi::OsString;
use std::path::Path;

use serde_json::Value;

use super::version::{VersionFormat, VersionSignature};
use super::{
    CommandLine, CompletionEvidence, Failure, Provider, Report, Stdout, Turn, is_canonical_uuid,
    jsonl_events,
};
use crate::envelope::{FailureKind, FailureReason};
use crate::supervise::Finished;

/// `codex exec` prints this on every start without a terminal, including successful ones, as
/// the captured starts show. Delegations close stdin, so Codex reads end-of-file at once.
const STDERR_NOTICES: &[&str] = &["Reading additional input from stdin..."];

pub(crate) const SPEC: Provider = Provider {
    name: "codex",
    cli: "codex",
    version: VersionFormat {
        product: "Codex",
        signature: Some(VersionSignature::Prefixes(&["codex-cli ", "codex "])),
        bare_semver: false,
    },
    #[cfg(unix)]
    install_dirs: &[("HOME", ".local/bin")],
    #[cfg(windows)]
    install_dirs: &[
        ("LOCALAPPDATA", "Programs/OpenAI/Codex/bin"),
        ("APPDATA", "npm"),
    ],
    delegation_env: &[],
    efforts: &["low", "medium", "high", "xhigh", "max", "ultra"],
    access: &[
        (
            "full",
            "Codex disables sandbox restrictions and approval prompts.",
        ),
        (
            "read-only",
            "Codex requests its OS read-only sandbox. Writes, including build caches, can fail.",
        ),
    ],
    fixed_instructions: true,
    reply_model: false,
    not_claimed: &[],
    read_only_not_claimed: &[],
    empty_stdout_timeout_hint: None,
    host_lock: None,
    stderr_notices: STDERR_NOTICES,
    completion_evidence: CompletionEvidence::Tail,
    interrupted_start_notes: None,
    interrupted_reply_notes: None,
    terminal_line: None,
    prepare,
    argv,
    parse,
};

fn prepare(turn: &mut Turn) -> Result<(), String> {
    if turn.prompt == "-" {
        return Err("Codex interprets a lone dash as a request to read stdin.".into());
    }
    if let Some(id) = &turn.thread_id
        && !is_canonical_uuid(id)
    {
        return Err("Codex thread_id must be a canonical UUID.".into());
    }
    Ok(())
}

// Codex's -c takes a TOML basic string. JSON's escapes are valid here and DEL needs one too.
fn quoted(value: &str) -> String {
    Value::from(value).to_string().replace('\u{7f}', "\\u007f")
}

fn argv(turn: &Turn, output: &Path) -> CommandLine {
    let mut args = vec!["exec".into()];
    if turn.thread_id.is_some() {
        args.push("resume".into());
    }
    let sandbox = if turn.settings.access == "read-only" {
        "read-only"
    } else {
        "danger-full-access"
    };
    args.extend(["--json".into(), "--skip-git-repo-check".into(), "-c".into()]);
    args.push(format!("sandbox_mode=\"{sandbox}\"").into());
    args.extend(["-c".into(), "approval_policy=\"never\"".into()]);
    if let Some(model) = &turn.settings.model {
        args.extend(["-m".into(), model.into()]);
    }
    if let Some(effort) = &turn.settings.effort {
        args.extend([
            "-c".into(),
            format!("model_reasoning_effort={}", quoted(effort)).into(),
        ]);
    }
    if turn.thread_id.is_none() {
        args.extend([
            "-c".into(),
            format!("developer_instructions={}", quoted(&turn.guidance)).into(),
        ]);
    }
    args.extend(["-o".into(), output.into(), "--".into()]);
    args.extend(turn.thread_id.iter().map(OsString::from));
    args.push((&turn.prompt).into());
    CommandLine {
        args,
        cli_timeout_ms: None,
    }
}

fn nonempty(value: &str) -> Option<&str> {
    (!value.trim().is_empty()).then_some(value)
}

const MAX_RESET_TIMESTAMP_LEN: usize = 40;
const MIN_EPOCH_DIGITS: usize = 10;

fn two_digits(bytes: &[u8]) -> Option<u8> {
    match bytes {
        [a @ b'0'..=b'9', b @ b'0'..=b'9'] => Some((a - b'0') * 10 + (b - b'0')),
        _ => None,
    }
}

fn is_valid_reset_timestamp(value: &str) -> bool {
    if value.is_empty() || value.len() > MAX_RESET_TIMESTAMP_LEN {
        return false;
    }
    let bytes = value.as_bytes();
    // An all-digit reset is an epoch in seconds or milliseconds, so it has at least ten digits.
    // A shorter number has the shape of a numeric device code and is not trusted as a timestamp.
    if bytes.iter().all(u8::is_ascii_digit) {
        return bytes.len() >= MIN_EPOCH_DIGITS;
    }
    // Strict RFC 3339 datetime: YYYY-MM-DDTHH:MM:SS[.digits](Z|+HH:MM|-HH:MM).
    if bytes.len() < 20
        || !bytes[..4].iter().all(u8::is_ascii_digit)
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return false;
    }
    let (Some(month), Some(day), Some(hour), Some(minute), Some(second)) = (
        two_digits(&bytes[5..7]),
        two_digits(&bytes[8..10]),
        two_digits(&bytes[11..13]),
        two_digits(&bytes[14..16]),
        two_digits(&bytes[17..19]),
    ) else {
        return false;
    };
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return false;
    }
    let mut rest = &bytes[19..];
    if let Some(after_dot) = rest.strip_prefix(b".") {
        let frac_len = after_dot.iter().take_while(|b| b.is_ascii_digit()).count();
        if frac_len == 0 {
            return false;
        }
        rest = &after_dot[frac_len..];
    }
    match rest {
        [b'Z'] => true,
        [b'+' | b'-', h1, h2, b':', m1, m2] => {
            two_digits(&[*h1, *h2]).is_some_and(|h| h <= 23)
                && two_digits(&[*m1, *m2]).is_some_and(|m| m <= 59)
        }
        _ => false,
    }
}

/// A refusal read from text needs one of the whole messages found in the Codex CLI 0.174.0
/// binary, so a phrase quoted inside some other error body never counts.
///
/// Limit: the 0.174.0 JSONL stream drops the structured cause of a failed turn and keeps only
/// its text. A policy refusal worded differently from these messages therefore reports
/// `unknown` with reason `turn_failed`. It is missed, never reported as a false refusal.
fn policy_flag(lower: &str) -> Option<FailureReason> {
    let text = lower.trim().trim_end_matches('.');
    let incomplete = [
        "stream disconnected before completion: ",
        "stream error: ",
        "",
    ]
    .iter()
    .filter_map(|prefix| text.strip_prefix(prefix))
    .any(|rest| rest == "incomplete response returned, reason: content_filter");
    match text {
        "this request has been flagged for possible cybersecurity risk" => {
            Some(FailureReason::CyberPolicy)
        }
        "this request has been flagged for possible biological risk"
        | "this content was flagged for possible biological risk" => Some(FailureReason::BioPolicy),
        _ => incomplete.then_some(FailureReason::ContentFilter),
    }
}

/// Codex's generic note that a turn produced no answer, which names no cause of its own.
fn is_missing_answer(message: &str) -> bool {
    matches!(
        message
            .trim()
            .trim_end_matches('.')
            .to_ascii_lowercase()
            .as_str(),
        "turn ended without a final message" | "codex completed the turn without a final message"
    )
}

// The backend sometimes serializes its error object into the event's message.
// Only CLI diagnostic channels reach this classifier, never agent text or tool results.
fn diagnostic(raw: &str) -> Failure {
    let backend: Value = serde_json::from_str(raw).unwrap_or(Value::Null);
    let error = &backend["error"];
    let message = error["message"].as_str().unwrap_or(raw);
    let lower = message.to_ascii_lowercase();
    let code = error["code"].as_str().or_else(|| error["type"].as_str());
    let (kind, reason) = match code {
        Some("insufficient_quota" | "usage_limit_reached") => (FailureKind::Quota, None),
        Some("invalid_api_key" | "authentication_error") => (FailureKind::Authentication, None),
        Some("content_filter" | "content_policy_violation") => {
            (FailureKind::Refusal, Some(FailureReason::ContentFilter))
        }
        Some("cyber_policy") => (FailureKind::Refusal, Some(FailureReason::CyberPolicy)),
        Some("bio_policy") => (FailureKind::Refusal, Some(FailureReason::BioPolicy)),
        _ if backend["status"] == 401 || lower.contains("401 unauthorized") => {
            (FailureKind::Authentication, None)
        }
        _ if lower.contains("you've hit your usage limit") => (FailureKind::Quota, None),
        _ => match policy_flag(&lower) {
            Some(reason) => (FailureKind::Refusal, Some(reason)),
            None => (FailureKind::Unknown, None),
        },
    };
    let mut failure = Failure::new(kind, message);
    failure.reason = reason;
    if kind == FailureKind::Quota {
        // Drop invalid `error.resets_at` strings unconditionally rather than keeping them as
        // text-derived resets, so a bare token there cannot survive even in an untainted report.
        let reset = match &error["resets_at"] {
            Value::Number(timestamp) if is_valid_reset_timestamp(&timestamp.to_string()) => {
                Some(timestamp.to_string())
            }
            Value::String(value) if is_valid_reset_timestamp(value) => Some(value.clone()),
            _ => None,
        };
        if let Some(reset) = reset {
            failure.reset_at = Some(reset);
        } else {
            failure.reset_at = message
                .rsplit_once("try again at ")
                .and_then(|(_, when)| nonempty(when.trim_end_matches('.')).map(str::to_owned));
            failure.reset_at_from_text = failure.reset_at.is_some();
        }
    }
    failure
}

fn parse(
    run: &Finished,
    stdout: Stdout<'_>,
    final_message: &str,
    expected: Option<&str>,
) -> Report {
    let mut report = Report::default();
    let mut streamed = None;
    let mut last_error = None;
    let thread_events = jsonl_events(stdout.head).filter(|event| event["type"] == "thread.started");
    for event in thread_events.chain(jsonl_events(stdout.completion)) {
        match event["type"].as_str() {
            Some("thread.started") => {
                report.thread_id = event["thread_id"]
                    .as_str()
                    .map(str::trim)
                    .filter(|id| is_canonical_uuid(id))
                    .map(str::to_owned);
            }
            Some("item.completed") if event["item"]["type"] == "agent_message" => {
                streamed = event["item"]["text"]
                    .as_str()
                    .and_then(nonempty)
                    .map(str::to_owned);
            }
            Some("turn.completed") => {
                report.completed = true;
                report.usage = super::token_usage(
                    &event["usage"],
                    &[
                        "input_tokens",
                        "cached_input_tokens",
                        "cache_write_input_tokens",
                        "output_tokens",
                        "reasoning_output_tokens",
                        "total_tokens",
                    ],
                );
            }
            Some("error") => last_error = event["message"].as_str().map(diagnostic),
            Some("turn.failed") => {
                let terminal = event["error"]["message"]
                    .as_str()
                    .and_then(nonempty)
                    .map(diagnostic);
                // A specific cause in the event ending the turn wins over an earlier `error`
                // event, which explains the turn only when the end names no cause of its own.
                let mut failure = match (terminal, last_error.take()) {
                    (Some(summary), Some(detail))
                        if summary.kind == FailureKind::Unknown
                            && is_missing_answer(&summary.message)
                            && detail.kind != FailureKind::Unknown =>
                    {
                        detail
                    }
                    (summary, detail) => summary.or(detail).unwrap_or_else(|| {
                        Failure::new(FailureKind::Unknown, "Codex reported an unsuccessful turn.")
                    }),
                };
                failure.reason.get_or_insert(FailureReason::TurnFailed);
                // An unsuccessful turn can mention a missing answer while reporting another
                // cause. Only an explicit missing-answer diagnostic permits a follow-up.
                report.retry_missing_final =
                    failure.kind == FailureKind::Unknown && is_missing_answer(&failure.message);
                report.failure = Some(failure);
            }
            _ => {}
        }
    }
    report.completed &= !run.stdout.truncated() || report.thread_id.is_some();
    if expected.is_some() && expected != report.thread_id.as_deref() && report.completed {
        report.failure = Some(Failure::new(
            FailureKind::Unknown,
            "Codex did not confirm the requested thread.",
        ));
        report.retry_missing_final = false;
    } else if report.completed && report.failure.is_none() {
        report.content = nonempty(final_message).map(str::to_owned).or(streamed);
        if report.content.is_none() {
            report.completed = !run.stdout.truncated();
            if report.completed {
                report.failure = Some(Failure::new(
                    FailureKind::Unknown,
                    "Codex completed the turn without a final message.",
                ));
                report.retry_missing_final = true;
            }
        }
    } else if report.failure.is_none() {
        // Without `turn.failed` the CLI never said why the turn ended, so a refusal stays an
        // explicit verdict: an earlier `error` event keeps its text as an unknown failure, and
        // stderr can still name a quota or sign-in problem but never a refusal.
        let stderr = String::from_utf8_lossy(run.stderr.head());
        report.failure = last_error
            .map(|mut failure| {
                if failure.kind == FailureKind::Refusal {
                    failure.kind = FailureKind::Unknown;
                }
                failure.reason = Some(FailureReason::ErrorWithoutTurnEnd);
                failure
            })
            .or_else(|| {
                let mut parsed = diagnostic(&stderr);
                parsed.reason = Some(FailureReason::Stderr);
                matches!(
                    parsed.kind,
                    FailureKind::Quota | FailureKind::Authentication
                )
                .then_some(parsed)
            });
    }
    report
}
