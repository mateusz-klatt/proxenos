//! Resolve provider CLIs once per server. The tool list publishes each location and does not
//! probe. A call probes that provider when no successful check is remembered. The probe uses
//! the same process ownership and cancellation as a turn. A failed check is not remembered, so
//! the next call probes again.

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::future::Future;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::client::Client;
use crate::envelope::{Failure, FailureKind};
use crate::mcp::Activity;
use crate::providers::{self, Provider, VersionFormat, VersionMismatch};
use crate::supervise::{self, CAPTURE_LIMIT, CaptureMode, Captured, Ending, Finished, Launch};

/// Own limit of a version probe. A caller's deadline may be sooner; the probe stops at the
/// earlier of the two. The result is cached only when the probe succeeds.
const PROBE_LIMIT: Duration = Duration::from_secs(10);

fn probe_limit() -> Duration {
    #[cfg(feature = "test-tools")]
    if let Some(ms) = env::var("PROXENOS_TEST_PROBE_LIMIT_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
    {
        return Duration::from_millis(ms);
    }
    PROBE_LIMIT
}

#[cfg(windows)]
mod windows;

#[derive(Clone)]
pub struct Executable {
    pub program: PathBuf,
    pub prefix: Vec<OsString>,
}

#[derive(Clone)]
pub(crate) struct ProbeVersion {
    pub(crate) excerpt: String,
    pub(crate) matched_line: String,
}

#[derive(Clone)]
pub struct DiscoveryError {
    pub failure: Failure,
    pub diagnostic: Option<String>,
    pub redacted: bool,
    pub scanned: bool,
}

pub enum CliStatus {
    Ready {
        program: PathBuf,
        version: String,
    },
    NotFound(Failure),
    #[cfg(windows)]
    UnsupportedLauncher(Failure),
    ProbeFailed {
        program: PathBuf,
        error: DiscoveryError,
    },
}

pub async fn inspect(
    provider: &'static Provider,
    cancel: &CancellationToken,
    activity: Activity,
) -> CliStatus {
    let located = tokio::task::spawn_blocking(move || locate(provider))
        .await
        .expect("resolver finished");
    let exe = match located {
        Ok(exe) => exe,
        Err(failure) => {
            #[cfg(windows)]
            if failure.kind == FailureKind::UnsupportedLauncher {
                return CliStatus::UnsupportedLauncher(failure);
            }
            return CliStatus::NotFound(failure);
        }
    };
    match probe(provider, &exe, cancel, None, activity).await {
        Ok(version) => CliStatus::Ready {
            program: exe.program,
            version: version.excerpt,
        },
        Err(error) => CliStatus::ProbeFailed {
            program: exe.program,
            error,
        },
    }
}

impl From<Failure> for DiscoveryError {
    fn from(failure: Failure) -> Self {
        Self {
            failure,
            diagnostic: None,
            redacted: false,
            scanned: false,
        }
    }
}

impl DiscoveryError {
    fn scanned_probe(mut failure: Failure, diagnostic: Option<String>, redacted: bool) -> Self {
        failure.message_redacted = Some(redacted);
        Self {
            failure,
            diagnostic,
            redacted,
            scanned: true,
        }
    }
}

fn absolute_env(key: &str) -> Option<PathBuf> {
    env::var_os(key).map(PathBuf::from).filter(|path| {
        path.is_absolute() && !path.components().any(|part| part == Component::ParentDir)
    })
}

fn search_path() -> Vec<PathBuf> {
    env::var_os("PATH")
        .map(|path| {
            env::split_paths(&path)
                .filter(|dir| dir.is_absolute())
                .collect()
        })
        .unwrap_or_default()
}

fn locate(provider: &Provider) -> Result<Executable, Failure> {
    // A test holds this lock so it can cancel a tool list while locating is still blocked.
    // The lock is taken only long enough to wait; the search itself runs after it is released.
    #[cfg(feature = "test-tools")]
    if let Some(gate) = env::var_os("PROXENOS_TEST_DISCOVERY_LOCATE_LOCK") {
        let file = std::fs::File::open(gate).expect("discovery locate gate exists");
        eprintln!("proxenos: discovery locate waiting on test gate");
        file.lock_shared()
            .expect("discovery locate gate can be locked");
    }
    locate_cli(provider.cli, provider.install_dirs)
}

fn locate_cli(cli: &str, install_dirs: &[(&str, &str)]) -> Result<Executable, Failure> {
    let mut directories = search_path();
    #[cfg(windows)]
    let path_end = directories.len();
    directories.extend(
        install_dirs
            .iter()
            .filter_map(|(key, subdir)| absolute_env(key).map(|root| root.join(subdir))),
    );

    #[cfg(unix)]
    let executable = {
        directories
            .into_iter()
            .map(|dir| dir.join(cli))
            .find(|path| path.is_file())
            .map(|program| {
                Ok(Executable {
                    program,
                    prefix: Vec::new(),
                })
            })
    };
    #[cfg(windows)]
    let executable = windows::locate(cli, &directories, path_end);
    executable.unwrap_or_else(|| {
        Err(Failure::new(
            FailureKind::NotFound,
            format!("Could not find {cli} on PATH or in its install directories."),
        ))
    })
}

/// A shared account read also works for the calling client's own CLI.
pub async fn locate_for_usage(
    cli: &'static str,
    install_dirs: &'static [(&'static str, &'static str)],
    cancel: &CancellationToken,
    deadline: Instant,
) -> Result<Executable, DiscoveryError> {
    let lookup = tokio::task::spawn_blocking(move || locate_cli(cli, install_dirs));
    wait_for(lookup, cancel, Some(deadline))
        .await?
        .expect("CLI lookup worker finished")
        .map_err(DiscoveryError::from)
}

struct Located {
    executable: Result<Executable, Failure>,
    /// Set only after the probe succeeds and its output matches the provider. The next call
    /// retries a failed probe. Concurrent callers may each probe.
    verified: AtomicBool,
}

type ProviderSlot = watch::Receiver<Option<Arc<Located>>>;
type Slots = BTreeMap<&'static str, ProviderSlot>;

pub struct Discovery {
    client: Client,
    slots: StdMutex<Option<Slots>>,
}

impl Discovery {
    pub fn new(client: Client) -> Self {
        Self {
            client,
            slots: StdMutex::new(None),
        }
    }

    fn slots(&self, activity: Activity) -> Slots {
        let mut guard = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(slots) = &*guard {
            return slots.clone();
        }
        let mut slots = BTreeMap::new();
        for provider in providers::ALL
            .iter()
            .filter(|provider| provider.name != self.client.name())
        {
            let (publish, done) = watch::channel(None);
            let activity = activity.clone();
            tokio::spawn(async move {
                let executable = tokio::task::spawn_blocking(move || locate(provider))
                    .await
                    .expect("resolver finished");
                // Publish the location and stop. The call that needs this provider probes it.
                // Nothing unfinished is shared between callers.
                let _ = publish.send(Some(Arc::new(Located {
                    executable,
                    verified: AtomicBool::new(false),
                })));
                drop(activity);
            });
            slots.insert(provider.name, done);
        }
        *guard = Some(slots.clone());
        slots
    }

    pub async fn listed(
        &self,
        cancel: &CancellationToken,
        activity: Activity,
    ) -> Vec<&'static str> {
        let slots = self.slots(activity);
        let mut visible = Vec::new();
        for (name, slot) in slots {
            let Ok(entry) = await_slot(slot, cancel, None).await else {
                #[cfg(feature = "test-tools")]
                eprintln!("proxenos: discovery list cancelled before locate finished");
                return Vec::new();
            };
            if !matches!(&entry.executable, Err(error) if error.kind == FailureKind::NotFound) {
                visible.push(name);
            }
        }
        visible
    }

    pub async fn resolve(
        &self,
        provider: &Provider,
        cancel: &CancellationToken,
        deadline: Instant,
        activity: Activity,
    ) -> Result<Executable, DiscoveryError> {
        // The registry has already matched this tool against the visible provider declarations.
        let slot = self.slots(activity.clone())[provider.name].clone();
        let entry = await_slot(slot, cancel, Some(deadline)).await?;
        let executable = entry
            .executable
            .as_ref()
            .map_err(|error| DiscoveryError::from(error.clone()))?
            .clone();
        if entry.verified.load(Ordering::Acquire) {
            return Ok(executable);
        }
        match probe(provider, &executable, cancel, Some(deadline), activity).await {
            Ok(_) => {
                entry.verified.store(true, Ordering::Release);
                Ok(executable)
            }
            Err(error) => Err(error),
        }
    }
}

async fn await_slot(
    mut done: ProviderSlot,
    cancel: &CancellationToken,
    deadline: Option<Instant>,
) -> Result<Arc<Located>, DiscoveryError> {
    wait_for(
        async {
            done.wait_for(Option::is_some)
                .await
                .expect("provider discovery completed")
                .clone()
                .expect("provider entry published")
        },
        cancel,
        deadline,
    )
    .await
}

async fn wait_for<T>(
    fut: impl Future<Output = T>,
    cancel: &CancellationToken,
    deadline: Option<Instant>,
) -> Result<T, DiscoveryError> {
    let timeout = async {
        match deadline {
            Some(at) => tokio::time::sleep_until(tokio::time::Instant::from_std(at)).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(DiscoveryError::from(Failure::new(
            FailureKind::Cancellation,
            "Version check was cancelled.",
        ))),
        () = timeout => Err(DiscoveryError::from(Failure::new(
            FailureKind::Timeout,
            "Version check exceeded its deadline.",
        ))),
        value = fut => Ok(value),
    }
}

async fn probe(
    provider: &Provider,
    exe: &Executable,
    cancel: &CancellationToken,
    deadline: Option<Instant>,
    activity: Activity,
) -> Result<ProbeVersion, DiscoveryError> {
    let mut args = exe.prefix.clone();
    args.push("--version".into());
    let limit = Instant::now() + probe_limit();
    let launch = Launch {
        program: exe.program.clone(),
        args,
        cwd: None,
        env_set: crate::delegation::env_set(),
        env_remove: crate::delegation::env_remove(),
        deadline: deadline.map_or(limit, |call| call.min(limit)),
        memory_limit_bytes: None,
        capture: CaptureMode::Head(CAPTURE_LIMIT),
        temporary_files: Vec::new(),
        host_lock: None,
    };
    let outcome = supervise::run(launch, cancel, activity).await;
    probe_result(
        provider.cli,
        &provider.version,
        &exe.program,
        deadline,
        limit,
        outcome,
    )
}

pub(crate) fn probe_result(
    cli: &str,
    format: &VersionFormat,
    program: &Path,
    deadline: Option<Instant>,
    limit: Instant,
    outcome: io::Result<Finished>,
) -> Result<ProbeVersion, DiscoveryError> {
    let outcome = outcome
        .and_then(|mut done| {
            if matches!(done.ending, Ending::TimedOut) {
                return Ok(done);
            }
            done.error.take().map_or(Ok(done), Err)
        })
        .map_err(|err| {
            DiscoveryError::from(Failure::new(
                FailureKind::Launch,
                format!("Version check could not run {}: {err}", program.display()),
            ))
        })?;
    match outcome.ending {
        Ending::TimedOut => {
            let (kind, reason) = if deadline.is_some_and(|call| call <= limit) {
                (FailureKind::Timeout, "Version check exceeded its deadline.")
            } else {
                (
                    FailureKind::Launch,
                    "Version check exceeded the ten-second probe limit.",
                )
            };
            let mut message = format!(
                "{reason} On macOS, first-run Gatekeeper (AppleSystemPolicy) evaluation can exceed this limit."
            );
            if let Some(error) = outcome.error {
                let _ = write!(message, " Supervision failed: {error}");
            }
            Err(DiscoveryError::from(Failure::new(kind, message)))
        }
        Ending::Cancelled => {
            #[cfg(feature = "test-tools")]
            eprintln!("proxenos: discovery version check cancelled");
            Err(DiscoveryError::from(Failure::new(
                FailureKind::Cancellation,
                "Version check was cancelled.",
            )))
        }
        Ending::Exited if outcome.code == Some(0) => {
            verify_version(cli, format, &outcome.stdout, &outcome.stderr)
        }
        _ => {
            let detail = if outcome.stderr.bytes.is_empty() {
                &outcome.stdout
            } else {
                &outcome.stderr
            };
            let raw = String::from_utf8_lossy(&detail.bytes);
            let (diagnostic, redacted) =
                crate::envelope::diagnostic_excerpt(raw.trim(), 2048, detail.truncated());
            let status = exit_description(outcome.code, outcome.signal);
            let message = format!("Version check for {} failed ({status}).", program.display());
            let mut failure = Failure::new(FailureKind::Launch, message);
            let message_redacted = crate::envelope::redact_observed_failure(&mut failure);
            Err(DiscoveryError::scanned_probe(
                failure,
                (!diagnostic.is_empty()).then_some(diagnostic),
                redacted || message_redacted,
            ))
        }
    }
}

fn verify_version(
    cli: &str,
    format: &VersionFormat,
    stdout: &Captured,
    stderr: &Captured,
) -> Result<ProbeVersion, DiscoveryError> {
    for stream in [stdout, stderr] {
        let raw = String::from_utf8_lossy(&stream.bytes);
        let stripped = strip_ansi_csi(&raw);
        let Some(line) = stripped
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
        else {
            continue;
        };
        let (version, redacted) =
            crate::envelope::probe_version_excerpt(&raw, &stripped, line, 2048, stream.truncated());
        let Err(mismatch) = providers::identify_version(format, line) else {
            return Ok(ProbeVersion {
                excerpt: version,
                matched_line: line.to_owned(),
            });
        };
        let expected = format.product;
        let hint = match mismatch {
            VersionMismatch::OtherProduct(product) => {
                format!("another product answered (looks like {product})")
            }
            VersionMismatch::UnmeasuredGeneration => {
                "a new, unmeasured CLI generation, unsupported until captured, see #106".to_owned()
            }
            VersionMismatch::Unrecognised => "unrecognised format".to_owned(),
        };
        return Err(DiscoveryError::scanned_probe(
            Failure::new(
                FailureKind::Launch,
                format!("{cli} version check for {expected} failed ({hint}: {version:?})."),
            ),
            Some(version.replace('\x1b', "\\u{1b}")),
            redacted,
        ));
    }
    Err(Failure::new(
        FailureKind::Launch,
        format!("{cli} did not report a version."),
    )
    .into())
}

fn strip_ansi_csi(mut text: &str) -> String {
    let mut plain = String::new();
    while let Some((before, after_escape)) = text.split_once("\x1b[") {
        plain.push_str(before);
        // A CSI sequence has optional parameter and intermediate bytes, then one final byte.
        let suffix = after_escape
            .trim_start_matches(|c| matches!(c, '\x30'..='\x3f'))
            .trim_start_matches(|c| matches!(c, '\x20'..='\x2f'));
        text = if let Some(after_csi) = suffix.strip_prefix(|c| matches!(c, '\x40'..='\x7e')) {
            after_csi
        } else {
            plain.push_str("\x1b[");
            after_escape
        };
    }
    plain.push_str(text);
    plain
}

pub(crate) fn exit_description(code: Option<i32>, signal: Option<i32>) -> String {
    #[cfg(unix)]
    if let Some(sig) = signal {
        return format!("signal {sig}");
    }
    #[cfg(not(unix))]
    let _ = signal;
    format!("exit code {}", code.unwrap_or_default())
}
