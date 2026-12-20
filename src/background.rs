//! Process-local background delegations, concurrency admission, `await` and `cancel` (D17).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{Map, Value, json};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::envelope::{Failure, FailureKind, FailureReason, FinalizedEnvelope};
use crate::mcp::{Activity, ToolOutcome, ToolSpec};

pub const MAX_CONCURRENT: usize = 3;
/// Final server-side `await` limit (owner decision, 2026-11-25).
pub const AWAIT_LIMIT: Duration = Duration::from_secs(20);
const MAX_AWAIT_HANDLES: usize = 16;
const MAX_RETAINED_RESULTS: usize = 16;
const MAX_RETAINED_BYTES: usize = 1 << 20;
/// How long a finished result nobody has read yet is kept, from completion (ADR 011).
pub(crate) const UNREAD_TTL: Duration = Duration::from_secs(4 * 60 * 60);
/// How long a result stays readable after the first `await` returned it (ADR 011).
pub(crate) const READ_TTL: Duration = Duration::from_secs(30 * 60);
const MAX_TOMBSTONES: usize = 4096;
const MAX_TOMBSTONE_THREAD_BYTES: usize = 256 << 10;
const TOMBSTONE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const HANDLE_PREFIX_LEN: usize = 12;
#[cfg(feature = "test-tools")]
const TEST_EPOCH_MS: u64 = 1_800_000_000_000;

pub struct Background {
    state: Mutex<State>,
    changed: watch::Sender<u64>,
    handle_prefix: [u8; HANDLE_PREFIX_LEN],
    limits: Limits,
}

#[derive(Default)]
struct State {
    running: usize,
    last_issued: u32,
    running_entries: HashMap<u32, Running>,
    finished_order: VecDeque<Retained>,
    retained_bytes: usize,
    tombstones: HashMap<u32, Tombstone>,
    tombstone_order: VecDeque<Retention>,
    tombstone_thread_bytes: usize,
    clock: RetentionClock,
}

struct Running {
    provider: &'static str,
    cancel: CancellationToken,
    cancel_requested: bool,
}

struct Retained {
    retention: Retention,
    /// When an `await` first returned this result, on the retention clock.
    read_at: Option<Duration>,
    provider: &'static str,
    finished_at_ms: u64,
    result: FinalizedEnvelope,
}

struct Retention {
    sequence: u32,
    finished_at: Duration,
    bytes: usize,
}

#[derive(Serialize)]
struct Tombstone {
    provider: &'static str,
    terminal_state: &'static str,
    failure_kind: Option<FailureKind>,
    failure_reason: Option<FailureReason>,
    finished_at_ms: u64,
    thread_id: Option<Box<str>>,
    reason: TombstoneReason,
    /// For `reason: "age"`, which retention ran out: `read` or `unread` (ADR 011).
    age_rule: Option<AgeRule>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum AgeRule {
    /// Read by an `await`, then kept for [`READ_TTL`].
    Read,
    /// Never read, and [`UNREAD_TTL`] has passed since completion.
    Unread,
}

/// Whether a snapshot's results go back to the caller.
enum Deliver {
    /// Only if the await's condition holds, so that it returns now.
    IfSatisfied,
    /// The await returns now in any case.
    Always,
}

enum EvictionReason {
    /// A retention time ran out.
    Age(AgeRule),
    /// Evicted under the count or byte limit.
    Capacity,
}

/// The tombstone's `reason`, with the values of schema version 1.
#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum TombstoneReason {
    Age,
    Capacity,
}

struct Limits {
    last_sequence: u32,
    tombstones: usize,
    tombstone_thread_bytes: usize,
}

impl Limits {
    fn new() -> Self {
        #[cfg(feature = "test-tools")]
        if std::env::var_os("PROXENOS_TEST_BACKGROUND_SMALL_LIMITS").is_some() {
            return Self {
                last_sequence: 4,
                tombstones: 2,
                tombstone_thread_bytes: 32,
            };
        }
        Self {
            last_sequence: u32::MAX,
            tombstones: MAX_TOMBSTONES,
            tombstone_thread_bytes: MAX_TOMBSTONE_THREAD_BYTES,
        }
    }
}

enum RetentionClock {
    System(Instant),
    #[cfg(feature = "test-tools")]
    Virtual(u64),
}

impl Default for RetentionClock {
    fn default() -> Self {
        #[cfg(feature = "test-tools")]
        if std::env::var_os("PROXENOS_TEST_BACKGROUND_CLOCK").is_some() {
            return Self::Virtual(0);
        }
        Self::System(Instant::now())
    }
}

impl RetentionClock {
    fn elapsed(&self) -> Duration {
        match self {
            Self::System(started) => started.elapsed(),
            #[cfg(feature = "test-tools")]
            Self::Virtual(ms) => Duration::from_millis(*ms),
        }
    }

    fn unix_millis(&self) -> u64 {
        match self {
            Self::System(_) => {
                let elapsed = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default();
                u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
            }
            #[cfg(feature = "test-tools")]
            Self::Virtual(ms) => TEST_EPOCH_MS.saturating_add(*ms),
        }
    }
}

/// Concurrency slot guard that releases the slot on drop unless transferred to a
/// [`BackgroundTask`] via [`start`](Self::start).
pub struct SlotGuard {
    background: Arc<Background>,
    transferred: bool,
}

impl SlotGuard {
    /// Transfers this admitted slot to a background task while the request is still live.
    pub fn start(
        &mut self,
        provider: &'static str,
        background_cancel: CancellationToken,
        activity: Activity,
        request_cancel: &CancellationToken,
        deadline: Instant,
    ) -> Result<BackgroundTask, Failure> {
        assert!(!self.transferred, "slot already transferred");
        let mut state = lock(&self.background.state);
        // Check after taking the lock so time spent waiting for it counts against the call.
        if request_cancel.is_cancelled() {
            return Err(Failure::new(
                FailureKind::Cancellation,
                "Starting the background delegation was cancelled.",
            ));
        }
        if Instant::now() >= deadline {
            return Err(Failure::new(
                FailureKind::Timeout,
                "Starting the background delegation exceeded the call's deadline.",
            ));
        }
        if state.last_issued == self.background.limits.last_sequence {
            return Err(Failure::new(
                FailureKind::Busy,
                "This server has issued all of its background handles.",
            ));
        }
        let sequence = state.last_issued + 1;
        let handle = self.background.format_handle(sequence);
        state.running_entries.insert(
            sequence,
            Running {
                provider,
                cancel: background_cancel,
                cancel_requested: false,
            },
        );
        state.last_issued = sequence;
        drop(state);
        let task = BackgroundTask {
            background: Arc::clone(&self.background),
            handle,
            sequence,
            provider,
            finished: false,
            _activity: activity,
        };
        self.transferred = true;
        task.background.notify();
        Ok(task)
    }
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        if !self.transferred {
            lock(&self.background.state).running -= 1;
        }
    }
}

/// Owns a running background delegation's handle, concurrency slot and shutdown activity.
/// Dropping it without calling [`finish`](Self::finish) (for instance on a panic unwind)
/// releases the slot and completes the handle with an internal failure so it never stays stuck
/// in `"running"`. Keeps `activity` alive until `complete` has returned.
pub struct BackgroundTask {
    background: Arc<Background>,
    handle: String,
    sequence: u32,
    provider: &'static str,
    finished: bool,
    _activity: Activity,
}

impl BackgroundTask {
    pub fn handle(&self) -> &str {
        &self.handle
    }

    pub(crate) fn finish(mut self, result: FinalizedEnvelope) {
        self.background
            .complete(self.sequence, self.provider, result);
        self.finished = true;
    }
}

impl Drop for BackgroundTask {
    fn drop(&mut self) {
        if !self.finished {
            let result = crate::envelope::panic_envelope(
                self.provider,
                format!(
                    "The background {} delegation failed unexpectedly; the server is still running.",
                    self.provider
                ),
            );
            self.background
                .complete(self.sequence, self.provider, result);
        }
    }
}

#[derive(Clone, Copy)]
enum Condition {
    Any,
    All,
}

impl Condition {
    fn name(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::All => "all",
        }
    }
}

impl Background {
    pub fn new() -> Arc<Self> {
        let (changed, _) = watch::channel(0_u64);
        let mut handle_prefix = [0; HANDLE_PREFIX_LEN];
        handle_prefix.copy_from_slice(&Uuid::new_v4().as_bytes()[..HANDLE_PREFIX_LEN]);
        // The UUIDv8 version and RFC variant fields are both in the prefix.
        handle_prefix[6] = (handle_prefix[6] & 0x0f) | 0x80;
        handle_prefix[8] = (handle_prefix[8] & 0x3f) | 0x80;
        Arc::new(Self {
            state: Mutex::default(),
            changed,
            handle_prefix,
            limits: Limits::new(),
        })
    }

    fn format_handle(&self, sequence: u32) -> String {
        let mut bytes = [0; 16];
        bytes[..HANDLE_PREFIX_LEN].copy_from_slice(&self.handle_prefix);
        bytes[HANDLE_PREFIX_LEN..].copy_from_slice(&sequence.to_be_bytes());
        Uuid::from_bytes(bytes).to_string()
    }

    fn issued_sequence(&self, handle: &str, last_issued: u32) -> Option<u32> {
        let id = Uuid::try_parse(handle).ok()?;
        let mut buffer = Uuid::encode_buffer();
        let canonical: &str = id.hyphenated().encode_lower(&mut buffer);
        if handle != canonical {
            return None;
        }
        let (prefix, sequence) = id.as_bytes().split_at(HANDLE_PREFIX_LEN);
        if prefix != self.handle_prefix.as_slice() {
            return None;
        }
        let sequence = u32::from_be_bytes(sequence.try_into().unwrap());
        (1..=last_issued).contains(&sequence).then_some(sequence)
    }

    pub fn try_acquire_slot(self: &Arc<Self>) -> Option<SlotGuard> {
        let mut state = lock(&self.state);
        if state.running >= MAX_CONCURRENT {
            return None;
        }
        state.running += 1;
        Some(SlotGuard {
            background: Arc::clone(self),
            transferred: false,
        })
    }

    fn complete(&self, sequence: u32, provider: &'static str, result: FinalizedEnvelope) {
        let bytes = result.value.to_string().len();
        let mut state = lock(&self.state);
        let now = state.clock.elapsed();
        let finished_at_ms = state.clock.unix_millis();
        state.running -= 1;
        state.running_entries.remove(&sequence);
        state.retained_bytes += bytes;
        state.finished_order.push_back(Retained {
            retention: Retention {
                sequence,
                finished_at: now,
                bytes,
            },
            read_at: None,
            provider,
            finished_at_ms,
            result,
        });
        state.prune(now, &self.limits);
        #[cfg(feature = "test-tools")]
        if std::env::var_os("PROXENOS_TEST_BACKGROUND_COMPLETED").is_some() {
            // Lets a test wait for a completion without an await, which would read the result.
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr().lock(),
                "proxenos test background: completed {}",
                self.format_handle(sequence)
            );
        }
        // A snapshot that sees this completion must also see its notification as published.
        self.notify();
    }

    #[cfg(feature = "test-tools")]
    pub(crate) fn call_test_advance_clock(&self, args: &Map<String, Value>) -> ToolOutcome {
        let Some(delta) = args
            .get("ms")
            .and_then(Value::as_u64)
            .filter(|_| args.len() == 1)
        else {
            return invalid_request("Expected only a nonnegative millisecond delta in ms.");
        };
        let mut state = lock(&self.state);
        let RetentionClock::Virtual(ms) = &mut state.clock else {
            return invalid_request("The virtual background clock is disabled.");
        };
        *ms = ms.saturating_add(delta);
        ToolOutcome {
            is_error: false,
            text: json!({"elapsed_ms": *ms}).to_string(),
        }
    }

    pub async fn call_await(
        &self,
        args: &Map<String, Value>,
        cancel: &CancellationToken,
        client_wait_limit: Option<Duration>,
    ) -> ToolOutcome {
        let (handles, condition) = match parse_await_args(args) {
            Ok(parsed) => parsed,
            Err(message) => return invalid_request(message),
        };
        let wait_limit = client_wait_limit.map_or(AWAIT_LIMIT, |limit| AWAIT_LIMIT.min(limit));
        let mut updates = self.changed.subscribe();
        let deadline = tokio::time::sleep(wait_limit);
        tokio::pin!(deadline);
        let timed_out = loop {
            updates.mark_unchanged();
            if let (results, true) = self.snapshot(&handles, condition, Deliver::IfSatisfied) {
                return await_outcome(condition, true, false, wait_limit, results);
            }
            #[cfg(feature = "test-tools")]
            {
                let deadline_on_update =
                    std::env::var_os("PROXENOS_TEST_AWAIT_DEADLINE_ON_UPDATE").is_some();
                if deadline_on_update || std::env::var_os("PROXENOS_TEST_AWAIT_WAITING").is_some() {
                    use std::io::Write;
                    let _ = writeln!(
                        std::io::stderr().lock(),
                        "proxenos test await: waiting for update {handles:?}"
                    );
                }
                if deadline_on_update {
                    // Model the next state change coinciding with the deadline.
                    let _ = updates.changed().await;
                    deadline.as_mut().reset(tokio::time::Instant::now());
                }
            }
            tokio::select! {
                biased;
                () = cancel.cancelled() => break false,
                () = &mut deadline => break true,
                _ = updates.changed() => {}
            }
        };
        // Every answer this returns counts as a read, including one rmcp then drops because the
        // request was cancelled: Proxenos cannot tell whether an answer reached the caller.
        let (results, satisfied) = self.snapshot(&handles, condition, Deliver::Always);
        #[cfg(feature = "test-tools")]
        if std::env::var_os("PROXENOS_TEST_AWAIT_WAITING").is_some() {
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr().lock(),
                "proxenos test await: snapshot complete {handles:?}"
            );
        }
        await_outcome(
            condition,
            satisfied,
            timed_out && !satisfied,
            wait_limit,
            results,
        )
    }

    pub fn call_cancel(&self, args: &Map<String, Value>) -> ToolOutcome {
        let handle = match parse_cancel_args(args) {
            Ok(handle) => handle,
            Err(message) => return invalid_request(message),
        };
        let mut state = lock(&self.state);
        let now = state.clock.elapsed();
        state.prune(now, &self.limits);
        let sequence = self.issued_sequence(&handle, state.last_issued);
        let (status, cancel_requested, token) = match sequence {
            Some(sequence) => {
                if let Some(running) = state.running_entries.get_mut(&sequence) {
                    running.cancel_requested = true;
                    ("running", true, Some(running.cancel.clone()))
                } else {
                    let status = state
                        .retained(sequence)
                        .map_or("expired", |retained| retained.result.state.as_str());
                    (status, false, None)
                }
            }
            None => ("unknown", false, None),
        };
        drop(state);
        if let Some(token) = token {
            token.cancel();
            self.notify();
        }
        ToolOutcome {
            is_error: false,
            text: json!({
                "schema_version": 1,
                "handle": handle,
                "state": status,
                "cancel_requested": cancel_requested,
            })
            .to_string(),
        }
    }

    /// Each handle's state, and whether `condition` holds, under one lock. Results that `deliver`
    /// sends back to the caller start their [`READ_TTL`] if nobody had read them yet.
    fn snapshot(
        &self,
        handles: &[String],
        condition: Condition,
        deliver: Deliver,
    ) -> (Vec<Value>, bool) {
        let mut state = lock(&self.state);
        let now = state.clock.elapsed();
        state.prune(now, &self.limits);
        let mut results = Vec::with_capacity(handles.len());
        let mut any_done = false;
        let mut all_done = true;
        let mut shown = Vec::new();
        for handle in handles {
            let item = if let Some(sequence) = self.issued_sequence(handle, state.last_issued) {
                if let Some(running) = state.running_entries.get(&sequence) {
                    all_done = false;
                    json!({
                        "handle": handle,
                        "state": "running",
                        "provider": running.provider,
                        "cancel_requested": running.cancel_requested,
                    })
                } else {
                    any_done = true;
                    if let Some(retained) = state.retained(sequence) {
                        shown.push(sequence);
                        json!({
                            "handle": handle,
                            "state": retained.result.state.as_str(),
                            "provider": retained.provider,
                            "result": retained.result.value,
                        })
                    } else {
                        json!({
                            "handle": handle,
                            "state": "expired",
                            "tombstone": state.tombstones.get(&sequence),
                        })
                    }
                }
            } else {
                any_done = true;
                json!({"handle": handle, "state": "unknown"})
            };
            results.push(item);
        }
        let satisfied = match condition {
            Condition::Any => any_done,
            Condition::All => all_done,
        };
        if satisfied || matches!(deliver, Deliver::Always) {
            let shown = state
                .finished_order
                .iter_mut()
                .filter(|retained| shown.contains(&retained.retention.sequence));
            for retained in shown {
                retained.read_at.get_or_insert(now);
            }
        }
        (results, satisfied)
    }

    fn notify(&self) {
        self.changed.send_modify(|version| *version += 1);
    }
}

impl State {
    fn retained(&self, sequence: u32) -> Option<&Retained> {
        self.finished_order
            .iter()
            .find(|result| result.retention.sequence == sequence)
    }

    fn prune(&mut self, now: Duration, limits: &Limits) {
        let mut index = 0;
        while let Some(retained) = self.finished_order.get(index) {
            let reason = match retained.read_at {
                Some(read_at) if now.saturating_sub(read_at) >= READ_TTL => {
                    EvictionReason::Age(AgeRule::Read)
                }
                None if now.saturating_sub(retained.retention.finished_at) >= UNREAD_TTL => {
                    EvictionReason::Age(AgeRule::Unread)
                }
                _ => {
                    index += 1;
                    continue;
                }
            };
            self.evict(index, reason);
        }
        // Read results go first, oldest first; an unread one only once none is left.
        while self.finished_order.len() > MAX_RETAINED_RESULTS
            || (self.retained_bytes > MAX_RETAINED_BYTES && self.finished_order.len() > 1)
        {
            let index = self
                .finished_order
                .iter()
                .position(|retained| retained.read_at.is_some())
                .unwrap_or(0);
            self.evict(index, EvictionReason::Capacity);
        }
        while let Some(oldest) = self.tombstone_order.front() {
            let expired = now.saturating_sub(oldest.finished_at) >= TOMBSTONE_TTL;
            let too_many = self.tombstone_order.len() > limits.tombstones;
            let too_large = self.tombstone_thread_bytes > limits.tombstone_thread_bytes;
            if !(expired || too_many || too_large) {
                break;
            }
            let evicted = self.tombstone_order.pop_front().unwrap();
            self.tombstone_thread_bytes -= evicted.bytes;
            self.tombstones.remove(&evicted.sequence);
        }
    }

    fn evict(&mut self, index: usize, reason: EvictionReason) {
        let evicted = self.finished_order.remove(index).unwrap();
        self.retained_bytes -= evicted.retention.bytes;
        let thread_id = evicted.result.value["reported"]["thread_id"].as_str();
        let thread_bytes = thread_id.map_or(0, str::len);
        self.tombstone_thread_bytes += thread_bytes;
        self.tombstones.insert(
            evicted.retention.sequence,
            Tombstone {
                provider: evicted.provider,
                terminal_state: evicted.result.state.as_str(),
                failure_kind: evicted.result.failure_kind,
                failure_reason: evicted.result.failure_reason,
                finished_at_ms: evicted.finished_at_ms,
                thread_id: thread_id.map(Box::from),
                reason: match reason {
                    EvictionReason::Age(_) => TombstoneReason::Age,
                    EvictionReason::Capacity => TombstoneReason::Capacity,
                },
                age_rule: match reason {
                    EvictionReason::Age(rule) => Some(rule),
                    EvictionReason::Capacity => None,
                },
            },
        );
        // Results no longer leave in completion order, so keep tombstones in it: their age limit
        // is measured from completion and checked at the front.
        let at = self
            .tombstone_order
            .partition_point(|tombstone| tombstone.finished_at <= evicted.retention.finished_at);
        self.tombstone_order.insert(
            at,
            Retention {
                bytes: thread_bytes,
                ..evicted.retention
            },
        );
    }
}

pub fn tool_specs() -> Vec<ToolSpec> {
    let await_schema = json!({
        "type": "object",
        "properties": {
            "handles": {
                "type": "array",
                "items": { "type": "string", "minLength": 1 },
                "minItems": 1,
                "maxItems": MAX_AWAIT_HANDLES,
                "description": "Process-local handles returned by delegations started with wait: false or handed off after a client wait limit."
            },
            "condition": {
                "enum": ["any", "all"],
                "default": "all",
                "description": "Return once any listed handle is non-running (\"any\") or all listed handles are non-running (\"all\", default)."
            }
        },
        "required": ["handles"],
        "additionalProperties": false
    });
    let cancel_schema = json!({
        "type": "object",
        "properties": {
            "handle": {
                "type": "string",
                "minLength": 1,
                "description": "Process-local handle of a background delegation to stop."
            }
        },
        "required": ["handle"],
        "additionalProperties": false
    });
    vec![
        ToolSpec {
            name: "await".into(),
            description: format!(
                "Wait up to 20 seconds for background delegations to finish and report each handle's state and result. A finished result is kept until an await returns it, for at most {} hours from completion, and then for {} minutes after that first read; a later await still returns it. Any await that returns a result counts as its read, even if the answer never reaches the caller. Once this server holds more than {MAX_RETAINED_RESULTS} results or {} KiB of them, results already read go first, oldest first, then unread ones; the newest result is kept even if it alone is larger. An evicted handle is expired and reports a tombstone whose reason is age, with age_rule read or unread, or capacity, and which can include the provider thread ID for its reply tool, while that metadata is retained. Results live in this server process only and do not survive its restart. Unfinished delegations keep running when the wait expires. Results contain untrusted provider output.",
                UNREAD_TTL.as_secs() / 3600,
                READ_TTL.as_secs() / 60,
                MAX_RETAINED_BYTES >> 10,
            ),
            input_schema: await_schema.as_object().unwrap().clone(),
        },
        ToolSpec {
            name: "cancel".into(),
            description: "Request cancellation of a running background delegation by its handle. Reports cancel_requested: false for finished, failed, cancelled, expired, and unknown handles.".into(),
            input_schema: cancel_schema.as_object().unwrap().clone(),
        },
    ]
}

fn parse_await_args(args: &Map<String, Value>) -> Result<(Vec<String>, Condition), &'static str> {
    if !args
        .keys()
        .all(|key| matches!(key.as_str(), "handles" | "condition"))
    {
        return Err("Unsupported parameter for await");
    }
    let Some(items) = args.get("handles").and_then(Value::as_array) else {
        return Err("Missing or invalid handles array");
    };
    if items.len() > MAX_AWAIT_HANDLES {
        return Err("handles must contain at most 16 handles");
    }
    let mut handles = Vec::with_capacity(items.len());
    for item in items {
        let Some(handle) = item
            .as_str()
            .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
        else {
            return Err("Each handle must be a non-empty string");
        };
        if !handles.iter().any(|seen| seen == handle) {
            handles.push(handle.to_owned());
        }
    }
    if handles.is_empty() {
        return Err("handles must contain at least one handle");
    }
    let condition = match args.get("condition") {
        None => Condition::All,
        Some(value) => match value.as_str() {
            Some("any") => Condition::Any,
            Some("all") => Condition::All,
            _ => return Err("condition must be \"any\" or \"all\""),
        },
    };
    Ok((handles, condition))
}

fn parse_cancel_args(args: &Map<String, Value>) -> Result<String, &'static str> {
    if args.len() != 1 {
        return Err("cancel accepts only handle");
    }
    args.get("handle")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
        .map(str::to_owned)
        .ok_or("handle must be a non-empty string")
}

fn await_outcome(
    condition: Condition,
    satisfied: bool,
    timed_out: bool,
    wait_limit: Duration,
    results: Vec<Value>,
) -> ToolOutcome {
    ToolOutcome {
        is_error: false,
        text: json!({
            "schema_version": 1,
            "condition": condition.name(),
            "satisfied": satisfied,
            "timed_out": timed_out,
            "wait_limit_ms": wait_limit.as_millis(),
            "results": results,
        })
        .to_string(),
    }
}

pub(crate) fn invalid_request(message: &str) -> ToolOutcome {
    ToolOutcome {
        is_error: true,
        text: json!({
            "schema_version": 1,
            "failure": Failure::new(FailureKind::InvalidRequest, message),
        })
        .to_string(),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
