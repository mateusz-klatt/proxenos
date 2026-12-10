//! D2 wire result. A CLI can supply only fields in `reported`.

mod content;
mod redact;

pub use content::AnswerArchive;
pub(crate) use redact::{
    after_csi, diagnostic_excerpt, probe_version_excerpt, redact_observed_failure,
};

use std::time::Instant;

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::delegation::Attempt;
use crate::mcp::ToolOutcome;
use crate::providers::{InterruptedSessionNotes, Provider, Report, Turn};
use crate::supervise::Accounting;

const AUTHENTICATION_FAILURE_MESSAGE: &str = "The provider reported that it is not signed in.";

const BASE_NOT_CLAIMED: &[&str] = &[
    "The provider followed its requested mode.",
    "The provider followed its expert role or acted independently.",
    "Role text restricted writes or commands.",
    "The CLI loaded particular instruction files.",
    "A review established a verdict.",
    "A git snapshot identifies the author of a change or captures every edit.",
    "Proxenos restricted the tools of MCP servers that the CLI loaded from the user's configuration.",
];

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    NotFound,
    #[cfg(windows)]
    UnsupportedLauncher,
    Launch,
    Busy,
    Timeout,
    Cancellation,
    MemoryLimit,
    AbnormalExit,
    InvalidRequest,
    DepthLimit,
    Capture,
    Authentication,
    Refusal,
    Quota,
    Unknown,
}

impl FailureKind {
    fn prevents_or_interrupts_turn(self) -> bool {
        match self {
            Self::NotFound
            | Self::Launch
            | Self::Busy
            | Self::InvalidRequest
            | Self::DepthLimit
            | Self::Timeout
            | Self::Cancellation
            | Self::MemoryLimit
            | Self::Capture => true,
            #[cfg(windows)]
            Self::UnsupportedLauncher => true,
            Self::AbnormalExit
            | Self::Authentication
            | Self::Refusal
            | Self::Quota
            | Self::Unknown => false,
        }
    }
}

/// What a provider adapter read to classify a reported failure (#178). The set is closed and
/// carries no provider text, so a tombstone can keep it after the result's body is gone.
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureReason {
    /// A content-filter code, or the CLI's incomplete-response text naming `content_filter`.
    ContentFilter,
    /// A `cyber_policy` code or the backend's exact cybersecurity flag.
    CyberPolicy,
    /// A `bio_policy` code or the backend's exact biological-risk flag.
    BioPolicy,
    /// Another failure that the CLI reported with the event ending the turn.
    TurnFailed,
    /// An error event, with no event ending the turn before the CLI exited.
    ErrorWithoutTurnEnd,
    /// The CLI's standard error.
    Stderr,
}

/// Which half of the envelope supplied the top-level `failure`.
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureSource {
    Observed,
    Reported,
}

/// Top-level D2 failure summary selecting the primary cause across `observed` and `reported`.
#[derive(Clone, Serialize)]
pub struct TopLevelFailure {
    pub kind: FailureKind,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_at: Option<String>,
    pub source: FailureSource,
    #[serde(skip)]
    pub reason: Option<FailureReason>,
}

impl TopLevelFailure {
    fn new(failure: &Failure, source: FailureSource) -> Self {
        let message =
            if source == FailureSource::Reported && failure.kind == FailureKind::Authentication {
                AUTHENTICATION_FAILURE_MESSAGE.to_owned()
            } else {
                failure.message.clone()
            };
        Self {
            kind: failure.kind,
            message,
            reset_at: failure.reset_at.clone(),
            source,
            reason: failure.reason,
        }
    }
}

#[derive(Clone, Serialize)]
pub struct Failure {
    pub kind: FailureKind,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_at: Option<String>,
    #[serde(skip)]
    pub reset_at_from_text: bool,
    #[serde(skip)]
    pub reason: Option<FailureReason>,
    /// Discovery scans full probe text before excerpting it.
    #[serde(skip)]
    pub(crate) message_redacted: Option<bool>,
}

impl Failure {
    pub fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            reset_at: None,
            reset_at_from_text: false,
            reason: None,
            message_redacted: None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TerminalState {
    Finished,
    Failed,
    Cancelled,
}

impl TerminalState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Finished => "finished",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

pub(crate) struct FinalizedEnvelope {
    pub(crate) state: TerminalState,
    pub(crate) failure_kind: Option<FailureKind>,
    pub(crate) failure_reason: Option<FailureReason>,
    pub(crate) value: Value,
}

pub struct Envelope {
    started: Instant,
    state: TerminalState,
    observed_failure: Option<Failure>,
    observed: Value,
    pub report: Report,
    pub unconfirmed_session: Option<(String, &'static InterruptedSessionNotes)>,
    report_redacted: bool,
    redacted: bool,
    attempts: Vec<Value>,
    accounting: Option<Accounting>,
    not_claimed: Vec<&'static str>,
    access_not_claimed: &'static [&'static str],
}

impl Envelope {
    pub fn new(provider: &Provider, args: &Map<String, Value>) -> Self {
        let requested: Map<_, _> = args
            .iter()
            .filter(|(key, _)| !matches!(key.as_str(), "prompt" | "coordination"))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        Self {
            started: Instant::now(),
            state: TerminalState::Finished,
            observed_failure: None,
            report: Report::default(),
            unconfirmed_session: None,
            report_redacted: false,
            redacted: false,
            attempts: Vec::new(),
            accounting: None,
            not_claimed: [BASE_NOT_CLAIMED, provider.not_claimed].concat(),
            access_not_claimed: &[],
            observed: json!({
                "provider": provider.name,
                "requested": requested,
                "state": TerminalState::Finished.as_str(),
                "failure": null,
                "passed": null,
                "access_mechanism": null,
                "accounting": null,
                "redacted": false
            }),
        }
    }

    pub fn started(&self) -> Instant {
        self.started
    }

    pub fn elapsed(&self) -> std::time::Duration {
        self.started.elapsed()
    }

    pub fn observe(&mut self, attempt: &Attempt, provider: &Provider, turn: &Turn) {
        let result = &attempt.finished;
        let reply = turn.thread_id.is_some();
        let mut passed = json!(turn.settings);
        if provider.efforts.is_empty() {
            passed.as_object_mut().unwrap().remove("effort");
        }
        if reply && provider.fixed_instructions {
            passed.as_object_mut().unwrap().remove("mode");
            passed.as_object_mut().unwrap().remove("instructions");
            passed.as_object_mut().unwrap().remove("expert");
        }
        if result.spawned {
            if self.observed["passed"].is_null() {
                self.observed["passed"] = passed;
            }
            let mechanism = provider
                .access
                .iter()
                .find(|(name, _)| *name == turn.settings.access)
                .map(|(_, text)| text);
            self.observed["access_mechanism"] = json!(mechanism);
            if turn.settings.access == "read-only" {
                self.access_not_claimed = provider.read_only_not_claimed;
            }
        }
        self.accounting = Some(merge_accounting(self.accounting.take(), &result.accounting));
        self.attempts.push(json!({
            "exit_code": result.code,
            "signal": result.signal,
            "elapsed_ms": result.elapsed.as_millis(),
            "stdout_bytes": result.stdout.total,
            "stderr_bytes": result.stderr.total,
            "operation": if reply { "reply" } else { "start" },
            "deadline_ms": attempt.deadline.as_millis(),
            "cli_timeout_ms": attempt.cli_timeout_ms,
            "provider_file_bytes": attempt.file_bytes,
            "provider_file_captured": attempt.file_captured,
            "stdout_captured": result.stdout.bytes.len(),
            "stdout_middle_elided": result.stdout.truncated(),
            "stdout_elided_bytes": result.stdout.dropped_bytes(),
            "stderr_captured": result.stderr.bytes.len(),
            "stderr_middle_elided": result.stderr.truncated(),
            "stderr_elided_bytes": result.stderr.dropped_bytes(),
            "last_output_ms": result.last_output.map(|at| at.as_millis()),
            "accounting": result.accounting,
        }));
    }

    pub fn snapshot(&mut self, when: &str, value: Value) {
        self.observed["git"][when] = value;
    }

    /// Records milliseconds spent waiting to acquire a per-host provider lock.
    pub fn queued(&mut self, duration: std::time::Duration) {
        self.observed["queued_ms"] = json!(duration.as_millis());
    }

    /// Records what a queued call last saw of the host lock's holder and of the calls waiting
    /// with it in this server (#211). The holder record is advice, not a verified fact.
    pub fn queue_seen(&mut self, holder: Option<&crate::tools::HolderRecord>, others: usize) {
        self.observed["queue_holder"] = json!(holder);
        self.observed["queue_waiting_here"] = json!(others);
    }

    pub fn session_save_failure(&mut self, mut failure: Failure) -> String {
        if redact::redact_session_save_failure(&mut failure) {
            self.redacted = true;
        }
        self.observed["session_save_failure"] = json!(&failure);
        failure.message
    }

    pub fn fail(&mut self, mut failure: Failure) {
        if let Some((id, notes)) = self.unconfirmed_session.take() {
            self.report.thread_id = Some(id);
            self.not_claimed.push(notes.not_claimed);
            failure.message.push(' ');
            failure.message.push_str(notes.message);
        }
        self.state = if failure.kind == FailureKind::Cancellation {
            TerminalState::Cancelled
        } else {
            TerminalState::Failed
        };
        self.observed["state"] = json!(self.state.as_str());
        self.observed["failure"] = json!(&failure);
        self.observed_failure = Some(failure);
    }

    fn top_level_failure(&self) -> Option<TopLevelFailure> {
        if let Some(observed) = &self.observed_failure
            && observed.kind.prevents_or_interrupts_turn()
        {
            return Some(TopLevelFailure::new(observed, FailureSource::Observed));
        }
        if let Some(reported) = &self.report.failure {
            return Some(TopLevelFailure::new(reported, FailureSource::Reported));
        }
        self.observed_failure
            .as_ref()
            .map(|observed| TopLevelFailure::new(observed, FailureSource::Observed))
    }

    pub(super) fn redact_report(&mut self) {
        if !self.report_redacted {
            // The timing test measures the scan independently of CLI replay and response I/O.
            #[cfg(feature = "test-tools")]
            let started = std::env::var_os("PROXENOS_TEST_REDACTION_TIMING").map(|_| {
                redact::work::take();
                Instant::now()
            });
            self.redacted |= redact::redact_report(&mut self.report);
            #[cfg(feature = "test-tools")]
            if let Some(started) = started {
                eprintln!(
                    "proxenos test redaction elapsed_us={}",
                    started.elapsed().as_micros()
                );
                eprintln!(
                    "proxenos test redaction work_bytes={}",
                    redact::work::take()
                );
            }
            self.report_redacted = true;
        }
    }

    pub(crate) fn finalize(mut self) -> FinalizedEnvelope {
        self.redact_report();
        if let Some(failure) = &mut self.observed_failure
            && redact::redact_observed_failure(failure)
        {
            self.redacted = true;
            self.observed["failure"] = json!(&*failure);
        }
        if self.report.failure.is_some() && self.state == TerminalState::Finished {
            self.state = TerminalState::Failed;
            self.observed["state"] = json!(self.state.as_str());
        }
        self.observed["duration_ms"] = json!(self.elapsed().as_millis());
        self.observed["attempts"] = json!(self.attempts);
        self.observed["accounting"] = json!(self.accounting);
        self.observed["redacted"] = json!(self.redacted);
        if self.report.accept_nonzero_exit && self.state == TerminalState::Finished {
            self.not_claimed.push(
                "The provider exited with a non-zero status, or was stopped while still running, after it reported a completed turn. Whether it did any work after that turn, such as hooks, cleanup or saving its session, is not known.",
            );
        }
        self.not_claimed.extend_from_slice(self.access_not_claimed);
        let failure = self.top_level_failure();
        let failure_kind = failure.as_ref().map(|failure| failure.kind);
        let failure_reason = failure.as_ref().and_then(|failure| failure.reason);
        let value = json!({
            "schema_version": 1,
            "failure": failure,
            "observed": self.observed,
            "reported": self.report,
            "not_claimed": self.not_claimed
        });
        FinalizedEnvelope {
            state: self.state,
            failure_kind,
            failure_reason,
            value,
        }
    }

    pub fn outcome(self) -> ToolOutcome {
        let result = self.finalize();
        ToolOutcome {
            is_error: result.state != TerminalState::Finished,
            text: result.value.to_string(),
        }
    }
}

/// Builds the compact D2 `failure` summary placed in `error.data` when a foreground
/// delegation panics before returning a tool result.
pub fn panic_summary(message: &str) -> Value {
    let mut failure = Failure::new(FailureKind::Unknown, panic_text(message.to_owned()));
    redact::redact_observed_failure(&mut failure);
    let top_failure = TopLevelFailure::new(&failure, FailureSource::Observed);
    json!({
        "schema_version": 1,
        "failure": top_failure,
    })
}

/// The message a panic envelope or summary carries. Today every caller passes a fixed Proxenos
/// sentence. Tests can substitute text with sign-in material to prove that it is withheld.
fn panic_text(message: String) -> String {
    #[cfg(feature = "test-tools")]
    if let Some(text) = std::env::var_os("PROXENOS_TEST_PANIC_MESSAGE") {
        return text.to_string_lossy().into_owned();
    }
    message
}

/// Builds a D2 failure envelope when a background delegation task unwinds on panic.
pub(crate) fn panic_envelope(provider: &str, message: String) -> FinalizedEnvelope {
    let mut failure = Failure::new(FailureKind::Unknown, panic_text(message));
    let redacted = redact::redact_observed_failure(&mut failure);
    let top_failure = TopLevelFailure::new(&failure, FailureSource::Observed);
    let failure_kind = Some(top_failure.kind);
    let state = TerminalState::Failed;
    let value = json!({
        "schema_version": 1,
        "failure": top_failure,
        "observed": {
            "provider": provider,
            "state": state.as_str(),
            "failure": failure,
            "passed": null,
            "access_mechanism": null,
            "accounting": null,
            "redacted": redacted,
            "attempts": [],
        },
        "reported": Report::default(),
        "not_claimed": BASE_NOT_CLAIMED,
    });
    FinalizedEnvelope {
        state,
        failure_kind,
        failure_reason: None,
        value,
    }
}

fn combine_opt(left: Option<u64>, right: Option<u64>, join: fn(u64, u64) -> u64) -> Option<u64> {
    left.zip(right).map(|(a, b)| join(a, b)).or(left).or(right)
}

fn merge_accounting(existing: Option<Accounting>, next: &Accounting) -> Accounting {
    let Some(mut acc) = existing else {
        return next.clone();
    };
    acc.peak_memory_bytes = combine_opt(acc.peak_memory_bytes, next.peak_memory_bytes, u64::max);
    acc.cpu_time_ms = combine_opt(acc.cpu_time_ms, next.cpu_time_ms, u64::saturating_add);
    acc.samples = combine_opt(acc.samples, next.samples, u64::saturating_add);
    acc.memory_limit_exceeded |= next.memory_limit_exceeded;
    acc
}
