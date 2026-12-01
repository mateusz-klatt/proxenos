//! The delegation task owns the child, its output pipes and its temporary files (D3, D6).

pub(crate) mod cleanup;

use std::ffi::OsString;
use std::future::Future;
use std::io::{self, Write};
use std::path::PathBuf;
use std::pin::pin;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::io::{AsyncRead, AsyncReadExt};
#[cfg(feature = "test-tools")]
use tokio::sync::Notify;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::delegation::HostLockHold;
use crate::mcp::Activity;
use crate::platform;

/// How long a descendant may hold the pipes after the child exits or its group is stopped.
const DRAIN: Duration = Duration::from_secs(2);
pub const CAPTURE_LIMIT: usize = 4 << 20;
const CAPTURE_HEAD: usize = CAPTURE_LIMIT / 4;

/// Resource usage and limit status observed for one supervised launch (D18).
#[derive(Clone, Debug, Serialize)]
pub struct Accounting {
    pub method: &'static str,
    pub caveats: &'static [&'static str],
    pub memory_limit_bytes: Option<u64>,
    pub peak_memory_bytes: Option<u64>,
    pub cpu_time_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub samples: Option<u64>,
    pub memory_limit_exceeded: bool,
}

pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub cwd: Option<PathBuf>,
    pub env_set: Vec<(OsString, OsString)>,
    pub env_remove: Vec<OsString>,
    /// Absolute deadline checked immediately before native spawn and enforced while running.
    pub deadline: Instant,
    /// Optional memory limit in bytes (D18). None by default.
    pub memory_limit_bytes: Option<u64>,
    pub capture: CaptureMode,
    /// Files created exclusively for this launch. Their ownership passes to the supervisor.
    pub temporary_files: Vec<cleanup::TemporaryFile>,
    /// Optional per-host provider lock held by the launch worker and reaper through confirmed exit.
    pub host_lock: Option<HostLockHold>,
}

#[derive(Clone, Copy)]
pub enum CaptureMode {
    Head(usize),
    HeadAndTail,
}

#[derive(Clone, Copy)]
pub enum Ending {
    Exited,
    TimedOut,
    Cancelled,
    #[cfg(unix)]
    MemoryLimit,
}

pub(crate) enum StartError {
    Io(io::Error),
    Skipped(Ending),
}

impl From<io::Error> for StartError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

#[cfg(feature = "test-tools")]
impl Ending {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Exited => "exited",
            Self::TimedOut => "timed_out",
            Self::Cancelled => "cancelled",
            #[cfg(unix)]
            Self::MemoryLimit => "memory_limit",
        }
    }
}

#[derive(Default)]
pub struct Captured {
    /// Retained bytes in stream order, with a possible gap. Use the views below for parsing.
    pub bytes: Vec<u8>,
    pub total: u64,
    pub eof: bool,
    last_output: Option<Duration>,
    elision: Option<Elision>,
}

struct Elision {
    head_len: usize,
    tail_cursor: usize,
    before_tail: u8,
}

impl Captured {
    pub fn dropped_bytes(&self) -> u64 {
        self.total - self.bytes.len() as u64
    }

    pub fn truncated(&self) -> bool {
        self.dropped_bytes() != 0
    }

    /// Contiguous diagnostic bytes from the start of the stream.
    pub fn head(&self) -> &[u8] {
        let end = self
            .elision
            .as_ref()
            .map_or(self.bytes.len(), |elision| elision.head_len);
        &self.bytes[..end]
    }

    /// Separate complete JSONL records across a gap. With no gap, the second slice is the stream.
    pub fn jsonl_parts(&self) -> (&[u8], &[u8]) {
        let Some(elision) = &self.elision else {
            return (&[], &self.bytes);
        };
        let (head, tail) = self.bytes.split_at(elision.head_len);
        let head_end = head
            .iter()
            .rposition(|&byte| byte == b'\n')
            .map_or(0, |index| index + 1);
        let tail_start = if elision.before_tail == b'\n' {
            0
        } else {
            tail.iter()
                .position(|&byte| byte == b'\n')
                .map_or(tail.len(), |index| index + 1)
        };
        (&head[..head_end], &tail[tail_start..])
    }

    fn append(&mut self, data: &[u8], head_len: usize, limit: usize) {
        self.total += data.len() as u64;
        let keep = data.len().min(limit - self.bytes.len());
        let len = self.bytes.len() + keep;
        let capacity = self.bytes.capacity();
        if len > capacity {
            let next = capacity.saturating_mul(2).max(len).min(limit);
            self.bytes.reserve_exact(next - self.bytes.len());
        }
        let (prefix, mut overflow) = data.split_at(keep);
        self.bytes.extend_from_slice(prefix);

        if head_len < limit && !overflow.is_empty() {
            let elision = self.elision.get_or_insert(Elision {
                head_len,
                tail_cursor: 0,
                before_tail: 0,
            });
            let tail = &mut self.bytes[elision.head_len..];
            while !overflow.is_empty() {
                let count = overflow.len().min(tail.len() - elision.tail_cursor);
                let end = elision.tail_cursor + count;
                // The last displaced byte immediately precedes the oldest retained byte.
                elision.before_tail = tail[end - 1];
                tail[elision.tail_cursor..end].copy_from_slice(&overflow[..count]);
                elision.tail_cursor = end % tail.len();
                overflow = &overflow[count..];
            }
        }
    }

    fn order_tail(&mut self) {
        if let Some(elision) = &self.elision {
            self.bytes[elision.head_len..].rotate_left(elision.tail_cursor);
        }
    }

    async fn read(
        &mut self,
        mut pipe: impl AsyncRead + Unpin,
        capture: CaptureMode,
        started: Instant,
        #[cfg(feature = "test-tools")] ready: Option<&Notify>,
    ) -> io::Result<()> {
        let (head_len, limit) = match capture {
            CaptureMode::Head(limit) => (limit, limit),
            CaptureMode::HeadAndTail => (CAPTURE_HEAD, CAPTURE_LIMIT),
        };
        let mut chunk = [0; 8192];
        loop {
            let count = pipe.read(&mut chunk).await?;
            if count == 0 {
                self.eof = true;
                return Ok(());
            }
            self.last_output = Some(started.elapsed());
            self.append(&chunk[..count], head_len, limit);
            #[cfg(feature = "test-tools")]
            if let Some(ready) = ready {
                ready.notify_one();
            }
        }
    }
}

pub struct Finished {
    pub spawned: bool,
    pub ending: Ending,
    pub code: Option<i32>,
    pub signal: Option<i32>,
    pub stdout: Captured,
    pub stderr: Captured,
    pub elapsed: Duration,
    /// Time of the most recent read on either stream, relative to the start of the launch.
    pub last_output: Option<Duration>,
    /// Error raised while supervising a child that had already started.
    pub error: Option<io::Error>,
    /// Deadline to pass to the output reader, which a test can expire after observing exit.
    #[cfg(feature = "test-tools")]
    pub test_deadline: Instant,
    /// Resource usage and optional limit observations (D18).
    pub accounting: Accounting,
}

/// The worker publishes the status as soon as it reaps the leader. Give file cleanup the
/// remainder of the same budget. The worker retains the files and its shutdown handle.
pub(crate) async fn finish_reap(
    status: &mut oneshot::Receiver<io::Result<ExitStatus>>,
    cleaned: &mut oneshot::Receiver<()>,
) -> io::Result<ExitStatus> {
    let until = tokio::time::Instant::now() + Duration::from_secs(2);
    let status = tokio::time::timeout_at(until, status)
        .await?
        .map_err(io::Error::other)??;
    let _ = tokio::time::timeout_at(until, cleaned).await;
    Ok(status)
}

pub(crate) fn check_start(cancel: &CancellationToken, deadline: Instant) -> Result<(), StartError> {
    if cancel.is_cancelled() {
        return Err(StartError::Skipped(Ending::Cancelled));
    }
    if Instant::now() >= deadline {
        return Err(StartError::Skipped(Ending::TimedOut));
    }
    Ok(())
}

pub(crate) async fn write_stdin(
    writer: &mut Option<io::PipeWriter>,
    payload: String,
) -> io::Result<()> {
    let mut pipe = writer.take().expect("stdin is open");
    let (pipe, result) = tokio::task::spawn_blocking(move || {
        let result = pipe
            .write_all(payload.as_bytes())
            .and_then(|()| pipe.flush());
        (pipe, result)
    })
    .await
    .expect("child stdin writer finished");
    *writer = Some(pipe);
    result
}

pub(crate) async fn until_interrupted<T, E>(
    operation: impl Future<Output = T>,
    interrupt: impl Future<Output = E>,
) -> Result<T, E> {
    tokio::select! {
        biased;
        reason = interrupt => Err(reason),
        value = operation => Ok(value),
    }
}

/// An interrupted wait cannot say whether native process creation already started.
pub(crate) async fn run_with_interruptible_spawn<E>(
    launch: impl FnOnce() -> Launch,
    cancel: &CancellationToken,
    activity: Activity,
    interrupt: impl Future<Output = E>,
) -> Result<io::Result<Finished>, E> {
    let (accepted, received) = oneshot::channel();
    // Prepare the launch only when polled. An earlier interruption must leave its files
    // with the caller, since no worker will start to reap them.
    let mut running = pin!(async { run_inner(launch(), cancel, activity, Some(accepted)).await });
    tokio::select! {
        biased;
        // Once the supervisor owns the child, wait for its complete D6 result.
        _ = received => Ok(running.await),
        result = until_interrupted(&mut running, interrupt) => result,
    }
}

pub async fn run(
    launch: Launch,
    cancel: &CancellationToken,
    activity: Activity,
) -> io::Result<Finished> {
    run_inner(launch, cancel, activity, None).await
}

async fn run_inner(
    mut launch: Launch,
    cancel: &CancellationToken,
    activity: Activity,
    accepted: Option<oneshot::Sender<()>>,
) -> io::Result<Finished> {
    let started = Instant::now();
    #[cfg(feature = "test-tools")]
    let test_failure = match std::env::var_os("PROXENOS_TEST_SUPERVISION_FAILURE_FILE") {
        Some(path) => tokio::fs::read_to_string(path).await.ok(),
        None => None,
    };
    #[cfg(feature = "test-tools")]
    let test_failure = test_failure.as_deref().filter(|mode| {
        mode.starts_with("version-") == launch.args.last().is_some_and(|arg| arg == "--version")
    });
    let mut command = Command::new(&launch.program);
    command
        .args(&launch.args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = &launch.cwd {
        command.current_dir(cwd);
    }
    for name in &launch.env_remove {
        command.env_remove(name);
    }
    command.envs(launch.env_set.iter().map(|(name, value)| (name, value)));

    // The platform makes this check immediately before native spawn, after preparing the job
    // or acquiring the Unix spawn lock. A successful spawn transfers its files to the reaper.
    let memory_limit_bytes = launch.memory_limit_bytes;
    let queued = cancel.child_token();
    let _cancel_abandoned_launch = queued.clone().drop_guard();
    let (publish, launched) = oneshot::channel();
    tokio::task::spawn_blocking(move || {
        let child = platform::spawn(
            command,
            platform::Input::Closed,
            &mut launch.temporary_files,
            memory_limit_bytes,
            activity.clone(),
            &mut launch.host_lock,
            || check_start(&queued, launch.deadline),
        );
        let _ = publish.send(child);
        // Only failed or skipped launches have files left here. This worker holds its
        // shutdown handle while removing them, even if a diagnostic blocks on stderr.
        cleanup::remove_files_blocking(launch.temporary_files);
        drop(launch.host_lock);
    });
    let mut child = match launched.await.map_err(io::Error::other)? {
        Ok(child) => child,
        Err(reason) => {
            return match reason {
                StartError::Io(error) => Err(error),
                StartError::Skipped(ending) => Ok(Finished {
                    spawned: false,
                    ending,
                    code: None,
                    signal: None,
                    stdout: Captured::default(),
                    stderr: Captured::default(),
                    elapsed: started.elapsed(),
                    last_output: None,
                    error: None,
                    #[cfg(feature = "test-tools")]
                    test_deadline: launch.deadline,
                    accounting: platform::empty_accounting(memory_limit_bytes),
                }),
            };
        }
    };
    if let Some(accepted) = accepted {
        let _ = accepted.send(());
    }
    let out = child.stdout.take().expect("stdout was piped");
    let err = child.stderr.take().expect("stderr was piped");
    let mut stdout = Captured::default();
    let mut stderr = Captured::default();
    let note_error = |error| (Instant::now(), error);
    #[cfg(feature = "test-tools")]
    let expire_after_stdout = matches!(
        test_failure,
        Some("version-cap" | "version-stop" | "turn-stop")
    );
    #[cfg(feature = "test-tools")]
    let deadline_ready = Notify::new();
    let ((ending, watch_error), read_error) = {
        let read = async {
            let (out, err) = tokio::join!(
                stdout.read(
                    out,
                    launch.capture,
                    started,
                    #[cfg(feature = "test-tools")]
                    expire_after_stdout.then_some(&deadline_ready),
                ),
                stderr.read(
                    err,
                    launch.capture,
                    started,
                    #[cfg(feature = "test-tools")]
                    None,
                )
            );
            out.and(err).err().map(note_error)
        };
        let expires = async {
            #[cfg(feature = "test-tools")]
            if expire_after_stdout || test_failure == Some("turn-exit") {
                deadline_ready.notified().await;
                return;
            }
            tokio::time::sleep_until(launch.deadline.into()).await;
        };
        let watch = async {
            let outcome = {
                let exit = child.wait_for_exit();
                #[cfg(feature = "test-tools")]
                let mut exit = pin!(exit);
                #[cfg(feature = "test-tools")]
                let exit = {
                    // Enter the biased select with both exit and expiry ready.
                    let completed = if test_failure == Some("turn-exit") {
                        let result = exit.as_mut().await;
                        deadline_ready.notify_one();
                        Some(result)
                    } else {
                        None
                    };
                    async move {
                        match completed {
                            Some(result) => result,
                            None => exit.await,
                        }
                    }
                };
                tokio::select! {
                    biased;
                    result = exit => {
                        #[cfg(windows)]
                        let result = result.map(|()| Ending::Exited);
                        result
                    },
                    () = cancel.cancelled() => Ok(Ending::Cancelled),
                    () = expires => Ok(Ending::TimedOut),
                }
            };
            if let Ok(ending) = outcome
                && !matches!(ending, Ending::Exited)
            {
                // Tests time this line, which is before D6's grace.
                #[cfg(feature = "test-tools")]
                eprintln!("proxenos: supervisor stopping child");
                let stopped = child.stop().await;
                #[cfg(feature = "test-tools")]
                let stopped = if matches!(
                    test_failure,
                    Some("version-stop" | "turn-stop" | "turn-stop-on-disconnect")
                ) {
                    stopped.and(Err(io::Error::other("injected stop failure")))
                } else {
                    stopped
                };
                (ending, stopped.err().map(note_error))
            } else {
                (Ending::Exited, outcome.err().map(note_error))
            }
        };
        let mut read = pin!(read);
        let mut watch = pin!(watch);
        tokio::select! {
            result = &mut read => (watch.await, result),
            ending = &mut watch => (ending, tokio::time::timeout(DRAIN, read).await.unwrap_or_default()),
        }
    };
    // Ordering also runs when the drain budget cancels the readers.
    stdout.order_tail();
    stderr.order_tail();
    // Close the group or job even when a reader or the stop failed. Preserve the first error
    // alongside the dispatch evidence and accounting that were already observed.
    let (status, accounting) = child.finish().await;
    let deadline = launch.deadline;
    #[cfg(feature = "test-tools")]
    let (deadline, status) = match (test_failure, ending) {
        // Make the cleanup or output read observe expiry only after the exit has won.
        // Leave the watch's selected ending and the actual process cleanup intact.
        (Some("turn-reap"), Ending::Exited) => (
            started - Duration::from_secs(1),
            status.and(Err(io::ErrorKind::TimedOut.into())),
        ),
        (Some("turn-reap-early"), Ending::Exited) => {
            (deadline, status.and(Err(io::ErrorKind::TimedOut.into())))
        }
        (Some("turn-exit"), Ending::Exited) => (started - Duration::from_secs(1), status),
        _ => (deadline, status),
    };
    let code = status.as_ref().ok().and_then(ExitStatus::code);
    let signal = status.as_ref().ok().and_then(platform::exit_signal);
    let stop_failed = watch_error.is_some() && !matches!(ending, Ending::Exited);
    let error = watch_error
        .or_else(|| status.err().map(note_error))
        .or(read_error);
    // Keep a selected deadline stop even when it fails. For an ordinary exit or a
    // failed exit wait, distinguish errors observed past the launch deadline from
    // ones under the supervisor's own budgets.
    let ending = match ending {
        Ending::Exited if matches!(error, Some((observed, _)) if observed >= deadline) => {
            Ending::TimedOut
        }
        Ending::TimedOut => Ending::TimedOut,
        _ if stop_failed => Ending::Exited,
        ending => ending,
    };
    Ok(Finished {
        spawned: true,
        ending,
        code,
        signal,
        elapsed: started.elapsed(),
        last_output: stdout.last_output.max(stderr.last_output),
        stdout,
        stderr,
        error: error.map(|(_, error)| error),
        #[cfg(feature = "test-tools")]
        test_deadline: deadline,
        accounting,
    })
}
