//! Foreground and background delegations, from preflight through reaping, accounting and D19 continuity.

mod git;

use std::ffi::OsString;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

use crate::background::{BackgroundTask, MAX_CONCURRENT, READ_TTL, UNREAD_TTL};
use crate::discovery::{Executable, exit_description};
use crate::envelope::{Envelope, Failure, FailureKind};
use crate::mcp::{Activity, ToolOutcome};
use crate::providers::{DEFAULT_TIMEOUT_MS, Provider, RememberedStart, Report, Turn};
use crate::sessions::{self, SaveOutcome, SessionLookup};
use crate::supervise::cleanup::DirectoryLease;
use crate::supervise::{self, CAPTURE_LIMIT, CaptureMode, Ending, Finished, Launch};
use crate::tools::{HolderRecord, HostQueue, Registry, SeatShare, StartEntry};

const DEPTH: &[&str] = &[
    "PROXENOS_DEPTH",
    "CLAUDE_DELEGATOR_CODEX_DEPTH",
    "CLAUDE_DELEGATOR_AGY_DEPTH",
    "CLAUDE_DELEGATOR_CLAUDE_DEPTH",
    "CLAUDE_DELEGATOR_KIMI_DEPTH",
    "CLAUDE_DELEGATOR_GROK_DEPTH",
    "CLAUDE_DELEGATOR_COPILOT_DEPTH",
];
const HOST_LOCK_POLL: Duration = Duration::from_millis(25);
const ANTIGRAVITY_WAIT_REASON: &str = "Returned a running background handle before Antigravity CLI's measured 3-minute MCP tool-call cutoff (agy 1.5.21; client limits may change). The delegation is still running; call await with this handle to check progress or cancel to stop it.";

impl Registry {
    pub async fn delegate(
        self: Arc<Self>,
        p: &'static Provider,
        reply: bool,
        args: Map<String, Value>,
        cancel: CancellationToken,
        activity: Activity,
    ) -> ToolOutcome {
        let mut result = Envelope::new(p, &args);
        let Some(mut slot) = self.background.try_acquire_slot() else {
            result.fail(busy_failure());
            return result.outcome();
        };
        let started = result.started();
        let wait_limit = self.client().foreground_wait_limit().filter(|_| {
            args.get("wait")
                .is_none_or(|value| value.as_bool() == Some(true))
        });
        let prepare = self.prepare_turn(p, reply, &args, &cancel, activity.clone(), started);
        let prepared = if let Some(limit) = wait_limit {
            tokio::time::timeout_at((started + limit).into(), prepare)
                .await
                .unwrap_or_else(|_| {
                    Err(Failure::new(
                        FailureKind::Timeout,
                        "Preparing the delegation exceeded the foreground wait limit.",
                    ))
                })
        } else {
            prepare.await
        };
        let (turn, call_deadline) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                result.fail(error);
                return result.outcome();
            }
        };
        let execution_cancel = if !turn.wait || wait_limit.is_some() {
            activity.shutdown_token()
        } else {
            cancel.clone()
        };
        let task = if !turn.wait {
            #[cfg(feature = "test-tools")]
            pause_background_handoff(&cancel, call_deadline).await;
            match slot.start(
                p.name,
                execution_cancel.clone(),
                activity.clone(),
                &cancel,
                call_deadline,
            ) {
                Ok(task) => Some(task),
                Err(error) => {
                    #[cfg(feature = "test-tools")]
                    write_test_marker(&format!(
                        "proxenos test background handoff: {}",
                        error.message
                    ));
                    result.fail(error);
                    return result.outcome();
                }
            }
        } else {
            None
        };
        let worker_cancel = execution_cancel.clone();
        let worker_activity = activity.clone();
        let work = async move {
            let outcome = self
                .execute(
                    p,
                    reply,
                    turn,
                    call_deadline,
                    &worker_cancel,
                    worker_activity,
                    &mut result,
                )
                .await;
            if let Err(error) = outcome {
                result.fail(error);
            }
            result
        };
        if let Some(task) = task {
            return hand_off(p.name, task, work, None);
        }
        let Some(limit) = wait_limit else {
            let result = work.await;
            drop(slot);
            return result.outcome();
        };

        // Poll the same job here and after handoff. Until then its result and any panic
        // belong to the request, and there is no entry in the background registry.
        let mut work = Box::pin(work);
        let completed = tokio::select! {
            biased;
            result = &mut work => Some(result),
            () = cancel.cancelled() => {
                execution_cancel.cancel();
                Some(work.as_mut().await)
            }
            () = tokio::time::sleep_until((started + limit).into()) => None,
        };
        if let Some(result) = completed {
            drop(slot);
            return result.outcome();
        }
        match slot.start(
            p.name,
            execution_cancel.clone(),
            activity,
            &cancel,
            call_deadline,
        ) {
            Ok(task) => hand_off(p.name, task, work, Some(limit)),
            Err(error) => {
                // A failed handoff still owns the slot until the running job is stopped.
                execution_cancel.cancel();
                let mut result = work.await;
                result.fail(error);
                drop(slot);
                result.outcome()
            }
        }
    }

    async fn prepare_turn(
        &self,
        p: &'static Provider,
        reply: bool,
        args: &Map<String, Value>,
        cancel: &CancellationToken,
        activity: Activity,
        started: Instant,
    ) -> Result<(Turn, Instant), Failure> {
        if DEPTH
            .iter()
            .any(|key| std::env::var_os(key).is_some_and(|v| !v.is_empty() && v != "0"))
        {
            return Err(Failure::new(
                FailureKind::DepthLimit,
                "A delegated CLI cannot start another Proxenos delegation.",
            ));
        }
        let load_deadline = started
            + Duration::from_millis(
                args.get("timeout_ms")
                    .and_then(Value::as_u64)
                    .filter(|&ms| (1..=86_400_000).contains(&ms))
                    .unwrap_or(DEFAULT_TIMEOUT_MS),
            );
        let start = if reply
            && let Some(id) = args
                .get("thread_id")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
        {
            let key_lock = self.session_locks.for_key(p.name, id);
            let lookup = await_bounded(
                async {
                    let _key_guard = acquire_reply_key_lock(&key_lock).await;
                    let prior_unverified =
                        match self.starts.lock().unwrap().get(p.name, id).cloned() {
                            Some(StartEntry::Known(remembered)) => {
                                return Ok(SessionLookup::Found(remembered));
                            }
                            Some(StartEntry::Ambiguous) => return Ok(SessionLookup::Ambiguous),
                            Some(StartEntry::Unverified(expected)) => Some(expected),
                            None => None,
                        };
                    let id_owned = id.to_owned();
                    let load_activity = activity.clone();
                    let found = tokio::task::spawn_blocking(move || {
                        #[cfg(feature = "test-tools")]
                        if std::env::var_os("PROXENOS_TEST_PANIC_SESSION_LOAD").is_some() {
                            panic!("injected session loader panic");
                        }
                        let found = sessions::load(p, &id_owned);
                        drop(load_activity);
                        found
                    })
                    .await
                    .expect("session loader finished");
                    let mut starts = self.starts.lock().unwrap();
                    let entry = starts
                        .get(p.name, id)
                        .cloned()
                        .or_else(|| prior_unverified.map(StartEntry::Unverified));
                    Ok(match (entry, found) {
                        (Some(StartEntry::Unverified(expected)), SessionLookup::Found(disk))
                            if sessions::matches_persisted(&disk, &expected) =>
                        {
                            starts.promote(p.name, id, &expected);
                            SessionLookup::Found(expected)
                        }
                        (Some(StartEntry::Ambiguous), _)
                        | (Some(StartEntry::Unverified(_)), SessionLookup::Found(_))
                        | (_, SessionLookup::Ambiguous) => {
                            starts.set(p.name, id.to_owned(), StartEntry::Ambiguous);
                            SessionLookup::Ambiguous
                        }
                        (Some(StartEntry::Unverified(_)), SessionLookup::Missing) => {
                            SessionLookup::Corrupt(
                                "session settings for this thread have not been persisted".into(),
                            )
                        }
                        (_, SessionLookup::Corrupt(reason)) => SessionLookup::Corrupt(reason),
                        (None | Some(StartEntry::Known(_)), SessionLookup::Found(disk)) => {
                            starts.set(p.name, id.to_owned(), StartEntry::Known(disk.clone()));
                            SessionLookup::Found(disk)
                        }
                        (None | Some(StartEntry::Known(_)), SessionLookup::Missing) => {
                            SessionLookup::Missing
                        }
                    })
                },
                load_deadline,
                cancel,
                "Loading session settings",
            )
            .await?;
            match lookup {
                SessionLookup::Missing => None,
                SessionLookup::Found(remembered) => Some(remembered),
                SessionLookup::Ambiguous => return Err(ambiguous_thread_failure()),
                SessionLookup::Corrupt(reason) => {
                    return Err(Failure::new(
                        FailureKind::InvalidRequest,
                        format!("Cannot use session settings file: {reason}"),
                    ));
                }
            }
        } else {
            None
        };
        let mut turn = p
            .turn(args, reply, start)
            .map_err(|message| Failure::new(FailureKind::InvalidRequest, message))?;
        let call_deadline = started + Duration::from_millis(turn.timeout_ms);
        prepare(p, &mut turn, call_deadline, cancel, activity.clone()).await?;
        if !reply && turn.settings.model.is_none() {
            let catalogue = await_bounded(
                async { Ok(self.catalogue(activity).await) },
                call_deadline,
                cancel,
                "Loading the model catalogue",
            )
            .await?;
            turn.settings.model = catalogue.default_model(p.name).map(str::to_owned);
        }
        Ok((turn, call_deadline))
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute(
        &self,
        p: &'static Provider,
        reply: bool,
        mut turn: Turn,
        call_deadline: Instant,
        cancel: &CancellationToken,
        activity: Activity,
        result: &mut Envelope,
    ) -> Result<(), Failure> {
        let exe = match self
            .discovery
            .resolve(p, cancel, call_deadline, activity.clone())
            .await
        {
            Ok(exe) => exe,
            Err(error) => {
                result.report.diagnostic = error.diagnostic;
                result.report.diagnostic_redacted = error.redacted;
                result.report.diagnostic_scanned = error.scanned;
                return Err(error.failure);
            }
        };
        let git = git::find_git(cancel, call_deadline, activity.clone()).await;
        let (host_lock, contended) = self
            .acquire_host_lock(p, call_deadline, cancel, result)
            .await?;
        if contended {
            turn.timeout_ms = u64::try_from(
                call_deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis(),
            )
            .unwrap_or(u64::MAX);
        }
        if let Some(snapshot) = git::snapshot(
            git.as_deref(),
            &turn.settings.cwd,
            cancel,
            Some(call_deadline),
            activity.clone(),
        )
        .await
        {
            result.snapshot("before", snapshot);
        }

        let mut retry = false;
        let outcome = loop {
            // Discovery and workspace inspection can outlast a conversation store entry.
            if turn.thread_id.is_some()
                && let Err(error) =
                    prepare(p, &mut turn, call_deadline, cancel, activity.clone()).await
            {
                break Err(error);
            }
            let attempt = launch(
                &exe,
                p,
                &turn,
                call_deadline,
                cancel,
                activity.clone(),
                host_lock.clone(),
            )
            .await;
            let attempt = match attempt {
                Ok(done) => done,
                Err(error) => {
                    result.report = Report {
                        thread_id: result.report.thread_id.take(),
                        ..Report::default()
                    };
                    break Err(Failure::new(FailureKind::Launch, error.to_string()));
                }
            };
            result.observe(&attempt, p, &turn);
            let finished = &attempt.finished;
            // A missing-answer retry can set turn.thread_id during an original start.
            let recovery = if reply {
                turn.thread_id.as_ref().zip(p.interrupted_reply_notes)
            } else {
                turn.starting_session_id
                    .as_ref()
                    .zip(p.interrupted_start_notes)
            };
            if let Some((id, notes)) = recovery
                && finished.spawned
                && (matches!(finished.ending, Ending::TimedOut | Ending::Cancelled)
                    || attempt.error.as_ref().is_some_and(|error| {
                        matches!(error.kind, FailureKind::Timeout | FailureKind::Cancellation)
                    })
                    || finished.signal.is_some()
                    || is_memory_limit(finished))
            {
                result.unconfirmed_session = Some((id.clone(), notes));
            }
            if let Some(error) = attempt.error {
                result.report = Report {
                    thread_id: result.report.thread_id.take(),
                    ..Report::default()
                };
                break Err(if error.kind == FailureKind::Timeout {
                    after_start_timeout(p, finished, error)
                } else {
                    error
                });
            }
            let prior_thread = retry.then(|| result.report.thread_id.take()).flatten();
            let expected = turn
                .thread_id
                .as_deref()
                .or(turn.starting_session_id.as_deref());
            result.report = p.parse_turn(finished, &attempt.output, expected);
            if result.report.thread_id.is_none() {
                result.report.thread_id = prior_thread;
            } else if reply {
                result.unconfirmed_session = None;
            }
            // An accepted late exit kept its turn, and its adapter's diagnostic leaves out a
            // truncated excerpt, so neither the flag nor the raw-stderr fallback below applies.
            let unaccepted_exit = finished.code != Some(0) && !result.report.accept_nonzero_exit;
            let turn_failed =
                unaccepted_exit || !result.report.completed || result.report.failure.is_some();
            if turn_failed && (finished.stdout.truncated() || finished.stderr.truncated()) {
                result.report.from_truncated_capture = true;
            }
            if (unaccepted_exit || !result.report.completed)
                && result.report.diagnostic.is_none()
                && !result
                    .report
                    .failure
                    .as_ref()
                    .is_some_and(|failure| failure.kind == FailureKind::Authentication)
            {
                let stderr = p.stderr_text(finished.stderr.head());
                // A cut stream may hide other lines, so it keeps a diagnostic for D2 to withhold.
                result.report.diagnostic =
                    Some(stderr).filter(|stderr| !stderr.is_empty() || finished.stderr.truncated());
            }
            match finished.ending {
                #[cfg(unix)]
                Ending::MemoryLimit => {
                    break Err(Failure::new(
                        FailureKind::MemoryLimit,
                        "The provider exceeded the delegation's memory limit.",
                    ));
                }
                Ending::TimedOut => {
                    let failure = Failure::new(
                        FailureKind::Timeout,
                        if finished.spawned {
                            "The provider exceeded the call's deadline."
                        } else {
                            "The launch wait exceeded the call's deadline before the provider started."
                        },
                    );
                    break Err(if finished.spawned || retry {
                        after_start_timeout(p, finished, failure)
                    } else {
                        failure
                    });
                }
                Ending::Cancelled => {
                    break Err(Failure::new(
                        FailureKind::Cancellation,
                        "The provider call was cancelled.",
                    ));
                }
                #[cfg(windows)]
                Ending::Exited if is_memory_limit(finished) => {
                    break Err(Failure::new(
                        FailureKind::MemoryLimit,
                        "The provider exceeded the delegation's memory limit.",
                    ));
                }
                Ending::Exited => (),
                // The provider's own evidence says the turn completed (ADR 009).
                Ending::AfterTerminalLine if result.report.accept_nonzero_exit => (),
                Ending::AfterTerminalLine => {
                    break Err(Failure::new(
                        FailureKind::AbnormalExit,
                        "The provider was still running after its result line, so Proxenos stopped it.",
                    ));
                }
            }
            if !retry
                && result.report.retry_missing_final
                && matches!(finished.code, Some(0 | 1))
                && let Some(id) = &result.report.thread_id
                && turn
                    .thread_id
                    .as_ref()
                    .is_none_or(|expected| expected == id)
            {
                turn.thread_id = Some(id.clone());
                turn.prompt =
                    "Return the final answer for the preceding turn using the work already done."
                        .into();
                retry = true;
                continue;
            }
            if finished.code != Some(0)
                && !(result.report.completed
                    && result.report.failure.is_none()
                    && result.report.accept_nonzero_exit)
            {
                let status = exit_description(finished.code, finished.signal);
                break Err(Failure::new(
                    FailureKind::AbnormalExit,
                    format!("The provider process exited unsuccessfully ({status})."),
                ));
            }
            if !result.report.completed && result.report.failure.is_none() {
                if finished.stdout.truncated() {
                    break Err(Failure::new(
                        FailureKind::Capture,
                        "The CLI wrote beyond the capture limit. Its captured stdout cannot confirm a completed turn.",
                    ));
                }
                break Err(Failure::new(
                    FailureKind::Unknown,
                    "The CLI exited without evidence of a completed turn.",
                ));
            }
            break Ok(());
        };
        if outcome.is_ok()
            && !reply
            && result.report.completed
            && result.report.failure.is_none()
            && let Some(id) = &result.report.thread_id
        {
            let remembered = RememberedStart {
                settings: turn.settings.clone(),
                reported_model: result.report.model.clone(),
            };
            // Mark the confirmed start Unverified (or Ambiguous on conflict) synchronously
            // before attempting persistence. Only a confirmed Saved/Unconfigured write under
            // `key_lock` (or a matching disk load on reply) can promote Unverified to Known,
            // so timeouts, cancellations, errors, and panics fail closed without caller-side
            // reconciliation.
            self.starts
                .lock()
                .unwrap()
                .record_unverified(p.name, id.clone(), remembered.clone());
            let key_lock = self.session_locks.for_key(p.name, id);
            let saved = await_bounded(
                async {
                    // Hold an owned key guard and a shutdown Activity handle inside the
                    // blocking worker so disk persistence and promotion finish before any
                    // later reply or start takes the key lock, even after caller timeout or
                    // cancellation.
                    let key_guard = key_lock.lock_owned().await;
                    let starts = Arc::clone(&self.starts);
                    let saved_id = id.clone();
                    let save_activity = activity.clone();
                    tokio::task::spawn_blocking(move || {
                        #[cfg(feature = "test-tools")]
                        emit_lock_marker("proxenos test session save: acquired key lock");
                        let desired = (!starts.lock().unwrap().conflicts_with(
                            p.name,
                            &saved_id,
                            &remembered,
                        ))
                        .then(|| remembered.clone());
                        let outcome = sessions::save(p, &saved_id, desired);
                        let reconciled = match outcome {
                            Ok(SaveOutcome::Ambiguous) => {
                                starts
                                    .lock()
                                    .unwrap()
                                    .set(p.name, saved_id, StartEntry::Ambiguous);
                                Ok(None::<String>)
                            }
                            Ok(SaveOutcome::Saved | SaveOutcome::Unconfigured) => {
                                starts
                                    .lock()
                                    .unwrap()
                                    .promote(p.name, &saved_id, &remembered);
                                Ok(None)
                            }
                            #[cfg(unix)]
                            Ok(SaveOutcome::DurabilityUnconfirmed { ambiguous, message }) => {
                                if ambiguous {
                                    starts.lock().unwrap().set(
                                        p.name,
                                        saved_id,
                                        StartEntry::Ambiguous,
                                    );
                                }
                                Ok(Some(message))
                            }
                            Err(error) => {
                                Err(Failure::new(FailureKind::Unknown, error.to_string()))
                            }
                        };
                        #[cfg(feature = "test-tools")]
                        emit_lock_marker("proxenos test session save: releasing key lock");
                        drop(key_guard);
                        drop(save_activity);
                        reconciled
                    })
                    .await
                    .expect("session saver finished")
                },
                call_deadline,
                cancel,
                "Saving session settings",
            )
            .await;
            match saved {
                Err(failure) => {
                    let message = result.session_save_failure(failure);
                    self.diagnostics
                        .write(format!("could not save session settings: {message}"));
                }
                #[cfg(unix)]
                Ok(Some(message)) => {
                    let message = result.session_durability_warning(message);
                    self.diagnostics.write(format!(
                        "could not confirm session settings durability: {message}"
                    ));
                }
                Ok(_) => (),
            }
        }
        // Take the post-run workspace snapshot while still holding the per-host lock so the
        // next queued turn cannot modify the worktree underneath `observed.git.after`.
        #[cfg(feature = "test-tools")]
        wait_for_test_gate("PROXENOS_TEST_GIT_AFTER_GATE").await;
        if let Some(snapshot) = git::snapshot(
            git.as_deref(),
            &turn.settings.cwd,
            cancel,
            None,
            activity.clone(),
        )
        .await
        {
            result.snapshot("after", snapshot);
        }
        drop(host_lock);
        result.excerpt(&self.answers).await;
        drop(activity);
        outcome
    }

    async fn acquire_host_lock(
        &self,
        p: &'static Provider,
        deadline: Instant,
        cancel: &CancellationToken,
        result: &mut Envelope,
    ) -> Result<(Option<HostLockHold>, bool), Failure> {
        let Some(lock_key) = p.host_lock else {
            return Ok((None, false));
        };
        let queue_started = Instant::now();
        let queue = self.host_locks.for_provider(lock_key);
        let client = self.client().name();
        let what = format!("Waiting for another {} run on this host", p.cli);
        // Set by the wait itself once it turns to the lock shared through the state directory,
        // so a call that gives up says which lock it was queued on.
        let at_file = Arc::new(AtomicBool::new(false));
        let outcome = await_bounded(
            async {
                // The seat leaves the count once: when a probe takes the lock, or when a timeout
                // or cancellation drops this future, even while a probe is still running.
                let seat = queue.enter();
                let mutex = Arc::clone(&queue.mutex);
                let mut contended = false;
                let in_process = match Arc::clone(&mutex).try_lock_owned() {
                    Ok(guard) => guard,
                    Err(_) => {
                        contended = true;
                        #[cfg(feature = "test-tools")]
                        emit_host_lock_marker("proxenos test host lock: waiting for in-process lock");
                        mutex.lock_owned().await
                    }
                };
                let waiting = Waiting {
                    lock_key,
                    queue: &queue,
                    client,
                    at_file: Arc::clone(&at_file),
                    seat: seat.share(),
                };
                let (in_process, file) =
                    match lock_host_file(waiting, in_process, &mut contended).await {
                        Ok(acquired) => acquired,
                        Err(error) => {
                            self.diagnostics
                                .write(format!("could not acquire {lock_key} host lock: {error}"));
                            return Err(Failure::new(
                                FailureKind::Launch,
                                format!(
                                    "Could not acquire the {lock_key} host lock: the state directory or lock file is missing, unsafe, or unavailable."
                                ),
                            ));
                        }
                    };
                if file.is_none() {
                    self.diagnostics.write(format!(
                        "{lock_key} host lock unavailable because no durable state directory is configured; serializing within this process only."
                    ));
                }
                Ok((
                    Some(Arc::new(HostLockGuard {
                        _file: file,
                        _in_process: in_process,
                    })),
                    contended,
                ))
            },
            deadline,
            cancel,
            &what,
        )
        .await;
        let queued = queue_started.elapsed();
        result.queued(queued);
        // A queued call that gives up says how long it waited and why it had to (#211).
        outcome.map_err(|mut failure| {
            if matches!(
                failure.kind,
                FailureKind::Timeout | FailureKind::Cancellation
            ) {
                let shared = if at_file.load(Ordering::Relaxed) {
                    "The Proxenos servers on this host that use the same state directory share this lock, whichever client each one serves."
                } else {
                    "It had not reached any lock shared with other servers."
                };
                failure.message.push_str(&format!(
                    " It had waited {:.1} s. {shared}",
                    queued.as_secs_f64()
                ));
                let holder = queue.last_holder();
                let others = queue.waiting();
                failure.message.push_str(&queue_sentences(holder.as_ref(), others));
                result.queue_seen(holder.as_ref(), others);
            }
            failure
        })
    }
}

/// What a call waiting for the file lock needs besides the lock itself.
struct Waiting<'a> {
    lock_key: &'static str,
    queue: &'a Arc<HostQueue>,
    client: &'static str,
    at_file: Arc<AtomicBool>,
    /// This call's place in the waiting count; the probe retires it when the lock is taken.
    seat: Arc<SeatShare>,
}

/// Every this many lock polls (about once a second), a waiting call rereads the holder record.
const HOLDER_REFRESH_POLLS: u32 = 40;

/// Largest holder record read; a longer file counts as no record.
const HOLDER_RECORD_LIMIT: u64 = 4096;

/// What one guarded probe of the file lock found.
enum Probe {
    /// The lock was taken, and the holder record written for this server.
    Taken,
    /// The lock is held elsewhere; the holder record was reread.
    Seen(Option<HolderRecord>),
    /// The lock is held elsewhere; no reread was due.
    Held,
}

fn holder_record(client: &str) -> HolderRecord {
    HolderRecord {
        pid: std::process::id(),
        client: client.to_owned(),
        since_unix_ms: unix_ms_now(),
    }
}

fn unix_ms_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

/// The sentences a queued failure gains from this server's last observation of the holder
/// (#211). The record is advice, so the sentence says so; a missing or unreadable record only
/// changes the wording.
fn queue_sentences(holder: Option<&HolderRecord>, others: usize) -> String {
    let mut text = match holder {
        Some(holder) => {
            let age = unix_ms_now().saturating_sub(holder.since_unix_ms) as f64 / 1000.0;
            format!(
                " This server last observed the lock held by process {}, a Proxenos server for {}, which took it {age:.1} s ago; that observation is not verified.",
                holder.pid, holder.client
            )
        }
        None => " No holder was recorded.".to_owned(),
    };
    if others > 0 {
        text.push_str(&format!(
            " Other calls in this server waiting too: {others}."
        ));
    }
    text
}

/// Writes this server's holder record. Runs only while the file lock is held, so a later holder's
/// record is never overwritten by an earlier one; a record that cannot be written is left stale.
fn write_holder(lock_key: &str, record: &HolderRecord) {
    use std::io::{Seek, Write};
    let line = serde_json::to_string(record).expect("a holder record serializes");
    let _ = crate::state::open_provider_host_holder(lock_key).and_then(|mut file| {
        file.set_len(0)?;
        file.seek(io::SeekFrom::Start(0))?;
        file.write_all(line.as_bytes())
    });
}

/// Reads the holder record; anything that cannot be opened or read, is torn, or is longer than
/// the limit counts as no record.
fn read_holder(lock_key: &str) -> Option<HolderRecord> {
    use std::io::Read;
    let file = crate::state::open_provider_host_holder(lock_key).ok()?;
    let mut text = String::new();
    file.take(HOLDER_RECORD_LIMIT + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() as u64 <= HOLDER_RECORD_LIMIT)
        .then(|| serde_json::from_str(text.trim()).ok())
        .flatten()
}

async fn lock_host_file(
    waiting: Waiting<'_>,
    in_process: tokio::sync::OwnedMutexGuard<()>,
    contended: &mut bool,
) -> io::Result<(tokio::sync::OwnedMutexGuard<()>, Option<std::fs::File>)> {
    let Waiting {
        lock_key,
        queue,
        client,
        at_file,
        seat,
    } = waiting;
    // Keep the in-process mutex inside each blocking filesystem call so even a stalled mount
    // cannot spawn more than one blocking worker per host-locked provider.
    let (mut in_process, opened) = tokio::task::spawn_blocking(move || {
        let opened = crate::state::open_provider_host_lock(lock_key, || {
            at_file.store(true, Ordering::Relaxed);
        });
        (in_process, opened)
    })
    .await
    .expect("provider host lock opener finished");
    let Some(mut file) = opened? else {
        // Only this server shares the lock, so its own call is the holder.
        queue.set_last_holder(Some(holder_record(client)));
        return Ok((in_process, None));
    };
    let mut marked = false;
    let mut polls = 0u32;
    loop {
        // The holder record is read and written inside the same guarded probe as the lock, so
        // it adds no blocking worker; a lock error returns before the record is touched.
        let reread = polls.is_multiple_of(HOLDER_REFRESH_POLLS);
        let holder_queue = Arc::clone(queue);
        let place = Arc::clone(&seat);
        let (guard, handle, probe) = tokio::task::spawn_blocking(move || {
            let probe = crate::state::try_lock_host_file(&file).map(|locked| {
                if locked {
                    // Taken: this server observes itself and leaves the waiting count before
                    // the record write, so a waiter that gives up meanwhile counts correctly.
                    let record = holder_record(client);
                    holder_queue.set_last_holder(Some(record.clone()));
                    place.retire();
                    write_holder(lock_key, &record);
                    Probe::Taken
                } else if reread {
                    Probe::Seen(read_holder(lock_key))
                } else {
                    Probe::Held
                }
            });
            (in_process, file, probe)
        })
        .await
        .expect("provider host lock probe finished");
        in_process = guard;
        file = handle;
        match probe? {
            Probe::Taken => return Ok((in_process, Some(file))),
            Probe::Seen(seen) => queue.set_last_holder(seen),
            Probe::Held => {}
        }
        polls = polls.wrapping_add(1);
        *contended = true;
        if !marked {
            marked = true;
            #[cfg(feature = "test-tools")]
            emit_host_lock_marker("proxenos test host lock: waiting for file lock");
        }
        tokio::time::sleep(HOST_LOCK_POLL).await;
    }
}

pub type HostLockHold = Arc<HostLockGuard>;

/// Holds the per-host provider lock. Field order drops the OS advisory lock before releasing
/// the in-process mutex.
pub struct HostLockGuard {
    _file: Option<std::fs::File>,
    _in_process: tokio::sync::OwnedMutexGuard<()>,
}

fn is_memory_limit(finished: &Finished) -> bool {
    #[cfg(unix)]
    {
        matches!(finished.ending, Ending::MemoryLimit)
    }
    #[cfg(windows)]
    {
        finished.accounting.memory_limit_exceeded && finished.code != Some(0)
    }
}

fn after_start_timeout(provider: &Provider, finished: &Finished, mut failure: Failure) -> Failure {
    failure
        .message
        .push_str(" Edits on disk are not rolled back.");
    if let Some(hint) = provider.empty_stdout_timeout_hint
        && finished.spawned
        && finished.stdout.total == 0
    {
        failure.message.push(' ');
        failure.message.push_str(hint);
    }
    failure
}

#[cfg(feature = "test-tools")]
fn save_lock_markers_enabled() -> bool {
    std::env::var_os("PROXENOS_TEST_SAVE_LOCK_MARKERS").is_some()
}

#[cfg(feature = "test-tools")]
fn write_test_marker(marker: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr().lock(), "{marker}");
}

#[cfg(feature = "test-tools")]
async fn wait_for_test_gate(env_var: &str) {
    let Some(dir) = std::env::var_os(env_var) else {
        return;
    };
    let dir = PathBuf::from(dir);
    let _ = tokio::fs::write(dir.join("entered"), []).await;
    let go = dir.join("go");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !go.exists() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[cfg(feature = "test-tools")]
async fn pause_background_handoff(cancel: &CancellationToken, deadline: Instant) {
    let wait_for_cancellation = match std::env::var("PROXENOS_TEST_BACKGROUND_HANDOFF").as_deref() {
        Ok("cancel") => true,
        Ok("deadline") => false,
        _ => return,
    };
    write_test_marker("proxenos test background handoff: preflight complete");
    if wait_for_cancellation {
        cancel.cancelled().await;
    } else {
        tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
    }
}

#[cfg(feature = "test-tools")]
fn emit_lock_marker(marker: &str) {
    if save_lock_markers_enabled() {
        write_test_marker(marker);
    }
}

#[cfg(feature = "test-tools")]
fn emit_host_lock_marker(marker: &str) {
    if std::env::var_os("PROXENOS_TEST_HOST_LOCK_MARKERS").is_some() {
        write_test_marker(marker);
    }
}

async fn acquire_reply_key_lock(
    key_lock: &tokio::sync::Mutex<()>,
) -> tokio::sync::MutexGuard<'_, ()> {
    #[cfg(feature = "test-tools")]
    if save_lock_markers_enabled() {
        return match key_lock.try_lock() {
            Ok(guard) => guard,
            Err(_) => {
                write_test_marker("proxenos test session reply: waiting for key lock");
                let guard = key_lock.lock().await;
                write_test_marker("proxenos test session reply: acquired key lock");
                guard
            }
        };
    }
    key_lock.lock().await
}

fn ambiguous_thread_failure() -> Failure {
    Failure::new(
        FailureKind::InvalidRequest,
        "Multiple starts reported this thread_id with conflicting settings. Start a new session instead.",
    )
}

fn hand_off(
    provider: &str,
    task: BackgroundTask,
    work: impl Future<Output = Envelope> + Send + 'static,
    wait_limit: Option<Duration>,
) -> ToolOutcome {
    let response = running_handle(provider, task.handle(), wait_limit);
    tokio::spawn(async move {
        task.finish(work.await.finalize());
    });
    response
}

fn running_handle(provider: &str, handle: &str, wait_limit: Option<Duration>) -> ToolOutcome {
    let mut response = json!({
        "schema_version": 1,
        "handle": handle,
        "state": "running",
        "provider": provider,
        // Collect the result within this time of completion, and read it again within the second
        // time of the first read; capacity can shorten both (ADR 011).
        "result_retention_ms": UNREAD_TTL.as_millis(),
        "read_result_retention_ms": READ_TTL.as_millis(),
    });
    if let Some(limit) = wait_limit {
        response["wait_limit_ms"] = json!(limit.as_millis());
        response["reason"] = json!(ANTIGRAVITY_WAIT_REASON);
    }
    ToolOutcome {
        is_error: false,
        text: response.to_string(),
    }
}

fn busy_failure() -> Failure {
    Failure::new(
        FailureKind::Busy,
        format!("At most {MAX_CONCURRENT} delegations may run at once."),
    )
}

async fn await_bounded<T>(
    fut: impl Future<Output = Result<T, Failure>>,
    deadline: Instant,
    cancel: &CancellationToken,
    what: &str,
) -> Result<T, Failure> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(Failure::new(
            FailureKind::Cancellation,
            format!("{what} was cancelled."),
        )),
        () = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => Err(Failure::new(
            FailureKind::Timeout,
            format!("{what} exceeded the call's deadline."),
        )),
        result = fut => result,
    }
}

async fn prepare(
    p: &'static Provider,
    turn: &mut Turn,
    deadline: Instant,
    cancel: &CancellationToken,
    activity: Activity,
) -> Result<(), Failure> {
    let mut check = turn.clone();
    let task = tokio::task::spawn_blocking(move || {
        let result = (p.prepare)(&mut check);
        drop(activity);
        (check, result)
    });
    let prepared = await_bounded(
        async {
            let (check, result) = task.await.expect("preflight worker finished");
            result
                .map(|()| check)
                .map_err(|reason| Failure::new(FailureKind::InvalidRequest, reason))
        },
        deadline,
        cancel,
        "Provider preflight",
    )
    .await?;
    *turn = prepared;
    Ok(())
}

pub struct Attempt {
    pub finished: Finished,
    pub output: String,
    pub error: Option<Failure>,
    pub file_bytes: u64,
    pub file_captured: usize,
    pub deadline: Duration,
    pub cli_timeout_ms: Option<u64>,
}

fn require_regular(meta: &std::fs::Metadata) -> io::Result<()> {
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "provider output is not a regular file",
        ));
    }
    Ok(())
}

fn open_output_blocking(path: &Path) -> io::Result<(std::fs::File, u64)> {
    require_regular(&std::fs::symlink_metadata(path)?)?;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(
        &mut options,
        libc::O_NONBLOCK | libc::O_NOFOLLOW,
    );
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    require_regular(&metadata)?;
    Ok((file, metadata.len()))
}

async fn read_regular_file(path: PathBuf, activity: Activity) -> io::Result<(Vec<u8>, u64)> {
    let (file, total) = tokio::task::spawn_blocking(move || {
        let result = open_output_blocking(&path);
        drop(activity);
        result
    })
    .await
    .expect("output open worker finished")?;
    let mut bytes = Vec::new();
    tokio::fs::File::from_std(file)
        .take(CAPTURE_LIMIT as u64)
        .read_to_end(&mut bytes)
        .await?;
    Ok((bytes, total))
}

async fn read_output(
    path: PathBuf,
    deadline: Instant,
    cancel: &CancellationToken,
    activity: Activity,
) -> Result<(Vec<u8>, u64), Failure> {
    await_bounded(
        async {
            read_regular_file(path, activity).await.map_err(|err| {
                Failure::new(
                    FailureKind::Capture,
                    format!("Could not read the provider output file: {err}"),
                )
            })
        },
        deadline,
        cancel,
        "Reading the provider output file",
    )
    .await
}

async fn launch(
    exe: &Executable,
    p: &Provider,
    turn: &Turn,
    deadline: Instant,
    cancel: &CancellationToken,
    activity: Activity,
    host_lock: Option<HostLockHold>,
) -> io::Result<Attempt> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    let setup_activity = activity.clone();
    let (scratch, output) = tokio::task::spawn_blocking(move || {
        let scratch = DirectoryLease::create_blocking(setup_activity)?;
        let output = scratch.path().join("output");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(&output)?;
        Ok::<_, io::Error>((scratch, output))
    })
    .await
    .expect("scratch setup worker finished")?;
    let mut args = exe.prefix.clone();
    let command = (p.argv)(turn, &output);
    args.extend(command.args);
    let mut env = env_set();
    env.extend(
        p.delegation_env
            .iter()
            .map(|&(name, value)| (OsString::from(name), OsString::from(value))),
    );
    let launch = Launch {
        program: exe.program.clone(),
        args,
        cwd: Some(turn.settings.cwd.clone()),
        env_set: env,
        env_remove: env_remove(),
        deadline,
        memory_limit_bytes: turn.memory_limit_bytes,
        capture: CaptureMode::HeadAndTail,
        temporary_files: vec![scratch.for_child()],
        host_lock,
        terminal_line: p.terminal_line,
    };
    let mut done = supervise::run(launch, cancel, activity.clone()).await?;
    let read = if done.spawned
        && done.error.is_none()
        && !is_memory_limit(&done)
        && matches!(done.ending, Ending::Exited)
    {
        #[cfg(feature = "test-tools")]
        let deadline = done.test_deadline;
        read_output(output, deadline, cancel, activity).await
    } else {
        Ok((Vec::new(), 0))
    };
    scratch.finish().await;
    let (bytes, file_bytes, read_error) = match read {
        Ok((bytes, file_bytes)) => (bytes, file_bytes, None),
        Err(error) => (Vec::new(), 0, Some(error)),
    };
    let error = match done.error.take() {
        Some(error) if matches!(done.ending, Ending::TimedOut) => Some(Failure::new(
            FailureKind::Timeout,
            format!("Supervision exceeded the call's deadline: {error}."),
        )),
        Some(error) => Some(Failure::new(
            FailureKind::Unknown,
            format!("Supervision failed after starting the provider: {error}"),
        )),
        None => read_error,
    };
    Ok(Attempt {
        finished: done,
        output: String::from_utf8_lossy(&bytes).into_owned(),
        error,
        file_bytes,
        file_captured: bytes.len(),
        deadline: remaining,
        cli_timeout_ms: command.cli_timeout_ms,
    })
}

pub(crate) fn env_remove() -> Vec<OsString> {
    std::env::vars_os()
        .map(|(key, _)| key)
        .filter(|key| {
            matches!(
                key.to_string_lossy().to_ascii_uppercase().as_str(),
                "CLAUDECODE" | "IRIS_EXECUTION" | "CODEX_DELEGATOR_CODEX_BIN"
            )
        })
        .collect()
}

pub(crate) fn env_set() -> Vec<(OsString, OsString)> {
    DEPTH
        .iter()
        .map(|key| (OsString::from(key), OsString::from("1")))
        .collect()
}
