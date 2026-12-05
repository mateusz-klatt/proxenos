//! Subscription information from account-only reads (D9).
mod antigravity;
mod claude;
mod codex;
mod copilot;
mod grok;
mod kimi;
mod rpc;

use std::collections::BTreeMap;
use std::io;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use crate::discovery::{self, Executable};
use crate::envelope::{FailureKind, redact_observed_failure};
use crate::mcp::{Activity, ToolOutcome, ToolSpec};
use crate::providers::{self, Provider, VersionFormat, VersionSignature};
use crate::supervise::cleanup::DirectoryLease;
use crate::supervise::{self, CAPTURE_LIMIT, CaptureMode, Ending, Finished, Launch};

const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// How long this server returns its last Kimi report instead of starting Kimi again (#186).
const KIMI_REUSE: Duration = Duration::from_secs(60);
const REPORT_LIMIT: usize = 256 << 10;
const UNMEASURED_UNIFIED_USAGE: &str = "unmeasured_unified_usage";
const GH_VERSION: VersionFormat = VersionFormat {
    product: "GitHub CLI",
    signature: Some(VersionSignature::Prefixes(&["gh version "])),
    bare_semver: false,
};
type CommandReport = fn(&[u8]) -> Result<Value, &'static str>;

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Source {
    Codex,
    Claude,
    Antigravity,
    Kimi,
    Grok,
    Copilot,
}

impl Source {
    const ALL: [Self; 6] = [
        Self::Codex,
        Self::Claude,
        Self::Antigravity,
        Self::Kimi,
        Self::Grok,
        Self::Copilot,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Antigravity => "antigravity",
            Self::Kimi => "kimi",
            Self::Grok => "grok",
            Self::Copilot => "copilot",
        }
    }

    async fn read(
        self,
        deadline: Instant,
        cancel: &CancellationToken,
        activity: Activity,
    ) -> Result<Value, ReadError> {
        match self {
            Self::Codex => {
                let (exe, _) = CommandRead::new(&providers::CODEX, &[])
                    .checked_cli(deadline, cancel, activity.clone())
                    .await?;
                let snapshot = codex::read(exe, deadline, cancel, activity).await?;
                Ok(codex_report(snapshot)?)
            }
            Self::Claude | Self::Antigravity => {
                let spec = providers::ALL
                    .iter()
                    .find(|spec| spec.name == self.name())
                    .expect("usage command has a delegation provider");
                let (args, report, minimum): (_, CommandReport, _) = if self == Self::Claude {
                    (claude::COMMAND, claude::report, [2, 1, 332])
                } else {
                    (antigravity::COMMAND, antigravity::report, [1, 5, 20])
                };
                let mut command = CommandRead::new(spec, args);
                command.isolated_cwd = true;
                command.minimum_version = Some(minimum);
                if self == Self::Claude {
                    command.env_set = &[("TZ", "UTC")];
                    command.env_remove = &["CLAUDECODE"];
                }
                command.read(deadline, cancel, activity, report).await
            }
            Self::Copilot => {
                CommandRead {
                    cli: "gh",
                    dirs: &[],
                    version: &GH_VERSION,
                    args: copilot::COMMAND,
                    env_set: &[("GH_PROMPT_DISABLED", "1"), ("NO_COLOR", "1")],
                    env_remove: &["GH_DEBUG"],
                    isolated_cwd: false,
                    minimum_version: None,
                }
                .read(deadline, cancel, activity, copilot::report)
                .await
            }
            Self::Kimi => {
                if let Some(report) = reusable_kimi_report() {
                    return Ok(report);
                }
                let mut command = CommandRead::new(&providers::KIMI, &[]);
                command.isolated_cwd = true;
                command.minimum_version = Some(kimi::MINIMUM_VERSION);
                let exe = command
                    .measured_cli(deadline, cancel, activity.clone())
                    .await?;
                let scratch = scratch_directory(deadline, cancel, activity.clone()).await?;
                let read = kimi::read(exe, &scratch, deadline, cancel, activity).await;
                scratch.finish().await;
                let (mut report, arrived) = read?;
                report["reused"] = json!(false);
                if let Some(reading) = KimiReading::new(arrived, &report) {
                    let mut last = last_kimi_report();
                    // Of two reads that both missed, the later response is kept.
                    *last = last
                        .take()
                        .into_iter()
                        .chain([reading])
                        .max_by_key(|kept| kept.arrived);
                }
                Ok(report)
            }
            Self::Grok => {
                let (exe, version) = CommandRead::new(&providers::GROK, &[])
                    .checked_cli(deadline, cancel, activity.clone())
                    .await?;
                if providers::GROK_UNIFIED_VERSIONS.contains(&version.as_str()) {
                    return Err(UNMEASURED_UNIFIED_USAGE.into());
                }
                Ok(grok::read(exe, deadline, cancel, activity).await?)
            }
        }
    }
}

/// The last successful Kimi report of this server process. Failures are not kept.
struct KimiReading {
    /// When the response arrived, on the monotonic clock.
    arrived: Instant,
    /// The wall-clock read time, and the end of reuse: a minute later or the earliest reset.
    read_at: i64,
    reuse_until: i64,
    report: Value,
}

impl KimiReading {
    /// Nothing is kept for a stale reading or one whose earliest reset has already passed.
    fn new(arrived: Instant, report: &Value) -> Option<Self> {
        let read_at = report["read_at_unix_seconds"]
            .as_i64()
            .filter(|_| report["status"] != "stale")?;
        let window = kimi_reuse_window();
        let reuse_until = report["windows"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|window| window["resets_at_unix_seconds"].as_i64())
            .fold(read_at + window.as_secs_f64().ceil() as i64, i64::min);
        (reuse_until > read_at).then(|| Self {
            arrived,
            read_at,
            reuse_until,
            report: report.clone(),
        })
    }

    /// Both clocks must agree that the reading is in its window: the monotonic clock can skip
    /// a suspend, and the wall clock can be set back.
    fn reusable(&self) -> bool {
        let (elapsed, now) = (self.arrived.elapsed(), unix_now());
        #[cfg(feature = "test-tools")]
        let (elapsed, now) = (
            elapsed + test_clock::monotonic(),
            now + test_clock::wall_seconds(),
        );
        elapsed < kimi_reuse_window() && (self.read_at..self.reuse_until).contains(&now)
    }
}

static LAST_KIMI_REPORT: Mutex<Option<KimiReading>> = Mutex::new(None);

/// Offsets that tests add to the clocks of the reuse decision.
#[cfg(feature = "test-tools")]
mod test_clock {
    use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
    use std::time::Duration;

    static MONOTONIC_MS: AtomicU64 = AtomicU64::new(0);
    static WALL_MS: AtomicI64 = AtomicI64::new(0);

    pub(super) fn shift(monotonic_ms: u64, wall_ms: i64) {
        MONOTONIC_MS.fetch_add(monotonic_ms, Ordering::SeqCst);
        WALL_MS.fetch_add(wall_ms, Ordering::SeqCst);
    }

    pub(super) fn monotonic() -> Duration {
        Duration::from_millis(MONOTONIC_MS.load(Ordering::SeqCst))
    }

    pub(super) fn wall_seconds() -> i64 {
        WALL_MS.load(Ordering::SeqCst).div_euclid(1000)
    }
}

#[cfg(feature = "test-tools")]
pub(crate) fn call_test_shift_clocks(args: &Map<String, Value>) -> ToolOutcome {
    let monotonic = args.get("monotonic_ms").and_then(Value::as_u64);
    let wall = args.get("wall_ms").and_then(Value::as_i64);
    let (Some(monotonic), Some(wall)) = (monotonic, wall) else {
        return crate::background::invalid_request(
            "Expected a nonnegative monotonic_ms and an integer wall_ms.",
        );
    };
    test_clock::shift(monotonic, wall);
    ToolOutcome {
        is_error: false,
        text: json!({"monotonic_ms": test_clock::monotonic().as_millis(), "wall_seconds": test_clock::wall_seconds()}).to_string(),
    }
}

fn last_kimi_report() -> std::sync::MutexGuard<'static, Option<KimiReading>> {
    LAST_KIMI_REPORT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn kimi_reuse_window() -> Duration {
    #[cfg(feature = "test-tools")]
    if let Some(ms) = std::env::var("PROXENOS_TEST_KIMI_USAGE_REUSE_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
    {
        return Duration::from_millis(ms);
    }
    KIMI_REUSE
}

/// The kept Kimi report while it is reusable. Once it is not, it is dropped.
fn reusable_kimi_report() -> Option<Value> {
    let mut last = last_kimi_report();
    if !last.as_ref().is_some_and(KimiReading::reusable) {
        *last = None;
        return None;
    }
    let mut report = last.as_ref()?.report.clone();
    report["reused"] = json!(true);
    Some(report)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    providers: Vec<Source>,
    #[serde(default)]
    full: bool,
}

/// Claude and Antigravity depend on the CLI handling `/usage` as a built-in command.
/// The version check rejects known older releases. An older CLI that misreports its
/// version or a changed CLI can still spend a turn before output validation runs.
/// The Kimi read depends on the CLI's local server and makes one loopback request to it. A
/// successful Kimi report is returned again for up to a minute unless a reset passes.
pub fn tool() -> ToolSpec {
    let schema = json!({
        "type":"object",
        "properties":{
            "providers":{"type":"array","items":{"enum":Source::ALL.map(Source::name)},
                "minItems":1,"maxItems":Source::ALL.len(),"uniqueItems":true},
            "full":{"type":"boolean","default":false,
                "description":"Include per-model pricing when supplied by the source. Currently model_prices is null."}
        },
        "required":["providers"],"additionalProperties":false
    });
    ToolSpec {
        name: "usage".into(),
        description: "Read subscription windows or plan information. Reset times are Unix seconds. Claude and Antigravity depend on the CLI handling /usage locally. The Grok read may start configured MCP servers. The Kimi read starts Kimi's local server for one loopback request and stops it; a successful Kimi report is reused by this server for up to 60 seconds unless a reset passes (reused: true; read_at_unix_seconds gives the read time).".into(),
        input_schema: schema.as_object().unwrap().clone(),
    }
}

pub async fn call(
    args: Map<String, Value>,
    cancel: &CancellationToken,
    activity: Activity,
) -> ToolOutcome {
    let Ok(request) = serde_json::from_value::<Request>(Value::Object(args)) else {
        return crate::background::invalid_request(
            "Expected providers from codex, claude, antigravity, kimi, grok and copilot, and an optional boolean full.",
        );
    };
    if request.providers.is_empty()
        || request
            .providers
            .iter()
            .enumerate()
            .any(|(index, source)| request.providers[..index].contains(source))
    {
        return crate::background::invalid_request("Select one or more distinct usage providers.");
    }
    // Every provider keeps its requested place in the reply.
    let mut reports: Map<String, Value> = request
        .providers
        .iter()
        .map(|source| (source.name().to_owned(), Value::Null))
        .collect();
    // Kimi is read last, so a reused report is checked just before the reply is sent and
    // cannot outlive its window while other providers are read.
    let (kimi, others): (Vec<_>, Vec<_>) = request
        .providers
        .into_iter()
        .partition(|source| *source == Source::Kimi);
    for source in others.into_iter().chain(kimi) {
        let deadline = Instant::now() + READ_TIMEOUT;
        let report = match source.read(deadline, cancel, activity.clone()).await {
            Ok(mut value) => {
                if request.full {
                    value["model_prices"] = Value::Null;
                }
                value
            }
            Err(error) => {
                let mut report = error.report(source);
                if source == Source::Kimi {
                    // The time of the failed attempt; a failure is never reused.
                    report["read_at_unix_seconds"] = json!(unix_now());
                }
                report
            }
        };
        reports.insert(source.name().to_owned(), report);
    }
    ToolOutcome {
        is_error: false,
        text: json!({"schema_version":1,"providers":reports}).to_string(),
    }
}

enum ReadError {
    Discovery(discovery::DiscoveryError),
    Reason(&'static str),
}

impl From<&'static str> for ReadError {
    fn from(reason: &'static str) -> Self {
        Self::Reason(reason)
    }
}

impl ReadError {
    fn report(mut self, source: Source) -> Value {
        let reason = match &self {
            Self::Discovery(error) => match error.failure.kind {
                FailureKind::Cancellation => json!("cancelled"),
                other => json!(other),
            },
            Self::Reason(reason) => json!(reason),
        };
        let mut report = json!({"status":"unavailable","reason":reason});
        if source != Source::Codex {
            report["routable"] = json!(false);
        }
        let detail = match (source, &mut self) {
            (_, Self::Discovery(error)) if error.failure.kind == FailureKind::Launch => {
                redact_observed_failure(&mut error.failure);
                Some(error.failure.message.as_str())
            }
            (Source::Grok, Self::Reason(grok::AUTHENTICATION)) => {
                Some("Sign in to Grok to read subscription usage.")
            }
            (Source::Grok, Self::Reason(grok::METHOD_NOT_FOUND)) => {
                Some("The installed Grok CLI does not expose ACP billing.")
            }
            (Source::Grok, Self::Reason(UNMEASURED_UNIFIED_USAGE)) => {
                Some("Grok Unified subscription usage is unmeasured, see #104.")
            }
            (Source::Kimi, Self::Reason(kimi::AUTHENTICATION)) => {
                Some("Sign in to Kimi Code to read subscription usage.")
            }
            _ => None,
        };
        if let Some(detail) = detail {
            report["detail"] = json!(detail);
        }
        #[cfg(windows)]
        if matches!(self, Self::Discovery(error) if error.failure.kind == FailureKind::UnsupportedLauncher)
        {
            report["hint"] = json!(
                "If a native executable exists, point PATH at its directory ahead of the shim (or set PROXENOS_NODE_BIN for a JavaScript launcher)."
            );
        }
        report
    }
}

#[derive(Clone, Copy)]
struct CommandRead {
    cli: &'static str,
    dirs: &'static [(&'static str, &'static str)],
    version: &'static VersionFormat,
    args: &'static [&'static str],
    env_set: &'static [(&'static str, &'static str)],
    env_remove: &'static [&'static str],
    isolated_cwd: bool,
    minimum_version: Option<[u32; 3]>,
}

impl CommandRead {
    fn new(provider: &'static Provider, args: &'static [&'static str]) -> Self {
        Self {
            cli: provider.cli,
            dirs: provider.install_dirs,
            version: &provider.version,
            args,
            env_set: &[],
            env_remove: &[],
            isolated_cwd: false,
            minimum_version: None,
        }
    }

    async fn checked_cli(
        self,
        deadline: Instant,
        cancel: &CancellationToken,
        activity: Activity,
    ) -> Result<(Executable, String), ReadError> {
        let exe = discovery::locate_for_usage(self.cli, self.dirs, cancel, deadline)
            .await
            .map_err(ReadError::Discovery)?;
        let probe = Self {
            args: &["--version"],
            ..self
        };
        let run = run_command(&exe, probe, deadline, cancel, activity, CAPTURE_LIMIT).await?;
        let version = discovery::probe_result(
            self.cli,
            self.version,
            &exe.program,
            Some(deadline),
            deadline,
            run,
        )
        .map_err(ReadError::Discovery)?;
        Ok((exe, version.matched_line))
    }

    /// The identity check, then the release floor of the reads that have one.
    async fn measured_cli(
        self,
        deadline: Instant,
        cancel: &CancellationToken,
        activity: Activity,
    ) -> Result<Executable, ReadError> {
        let (exe, version) = self.checked_cli(deadline, cancel, activity).await?;
        if let Some(minimum) = self.minimum_version
            && cli_version(&version).is_none_or(|version| version < minimum)
        {
            return Err("unmeasured_cli_version".into());
        }
        Ok(exe)
    }

    async fn read(
        self,
        deadline: Instant,
        cancel: &CancellationToken,
        activity: Activity,
        report: CommandReport,
    ) -> Result<Value, ReadError> {
        let exe = self
            .measured_cli(deadline, cancel, activity.clone())
            .await?;
        let run = run_command(&exe, self, deadline, cancel, activity, REPORT_LIMIT).await?;
        let stdout = usage_stdout(run)?;
        Ok(report(&stdout)?)
    }
}

fn cli_version(text: &str) -> Option<[u32; 3]> {
    let text = text.strip_prefix("agy ").unwrap_or(text);
    let version = text
        .split_once(" (Claude Code)")
        .map_or(text, |(version, _)| version);
    // SemVer build metadata does not order releases. A prerelease still fails to parse.
    let version = version
        .split_once('+')
        .map_or(version, |(version, _)| version);
    let (major, remainder) = version.split_once('.')?;
    let (minor, patch) = remainder.split_once('.')?;
    Some([
        major.parse().ok()?,
        minor.parse().ok()?,
        patch.parse().ok()?,
    ])
}

async fn read_interruption(deadline: Instant, cancel: &CancellationToken) -> &'static str {
    tokio::select! {
        biased;
        () = cancel.cancelled() => "cancelled",
        () = tokio::time::sleep_until(deadline.into()) => "timeout",
    }
}

/// An empty private directory for a read that must not run in the client's directory.
async fn scratch_directory(
    deadline: Instant,
    cancel: &CancellationToken,
    activity: Activity,
) -> Result<DirectoryLease, &'static str> {
    let setup = tokio::task::spawn_blocking(move || DirectoryLease::create_blocking(activity));
    supervise::until_interrupted(setup, read_interruption(deadline, cancel))
        .await?
        .expect("usage scratch setup worker finished")
        .map_err(|_| "temp_dir_unavailable")
}

async fn run_command(
    exe: &Executable,
    command: CommandRead,
    deadline: Instant,
    cancel: &CancellationToken,
    activity: Activity,
    capture_limit: usize,
) -> Result<io::Result<Finished>, &'static str> {
    let mut args = exe.prefix.clone();
    args.extend(command.args.iter().map(|arg| (*arg).into()));
    let scratch = if command.isolated_cwd {
        Some(scratch_directory(deadline, cancel, activity.clone()).await?)
    } else {
        None
    };
    let launch = || Launch {
        program: exe.program.clone(),
        args,
        cwd: scratch.as_ref().map(|scratch| scratch.path().to_path_buf()),
        env_set: command
            .env_set
            .iter()
            .map(|&(name, value)| (name.into(), value.into()))
            .collect(),
        env_remove: command
            .env_remove
            .iter()
            .map(|name| (*name).into())
            .collect(),
        deadline,
        memory_limit_bytes: None,
        capture: CaptureMode::Head(capture_limit),
        temporary_files: scratch.iter().map(DirectoryLease::for_child).collect(),
        host_lock: None,
    };
    let run = supervise::run_with_interruptible_spawn(
        launch,
        cancel,
        activity,
        read_interruption(deadline, cancel),
    )
    .await;
    if let Some(scratch) = scratch {
        scratch.finish().await;
    }
    run
}

fn usage_stdout(run: io::Result<Finished>) -> Result<Vec<u8>, &'static str> {
    let run = run.map_err(|_| "unavailable")?;
    match run.ending {
        Ending::TimedOut => return Err("timeout"),
        Ending::Cancelled => return Err("cancelled"),
        _ if run.error.is_some() || run.code != Some(0) => return Err("unavailable"),
        _ => {}
    }
    if !run.stdout.eof {
        return Err("timeout");
    }
    if run.stdout.total > run.stdout.bytes.len() as u64 {
        return Err("capture");
    }
    Ok(run.stdout.bytes)
}

fn unix_seconds(timestamp: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(timestamp)
        .ok()
        .map(|timestamp| timestamp.timestamp())
}

fn unix_now() -> i64 {
    chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).timestamp()
}

#[derive(Deserialize, Serialize)]
struct Window {
    #[serde(rename(deserialize = "usedPercent"))]
    used_percent: u32,
    #[serde(rename(deserialize = "windowDurationMins"))]
    duration_minutes: Option<u64>,
    #[serde(rename(deserialize = "resetsAt"))]
    resets_at_unix_seconds: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    limit_id: Option<String>,
    plan_type: Option<String>,
    primary: Option<Window>,
    secondary: Option<Window>,
    rate_limit_reached_type: Option<String>,
    spend_control_reached: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RateLimits {
    rate_limits: Snapshot,
    rate_limits_by_limit_id: Option<BTreeMap<String, Snapshot>>,
    ordinary_usage_allowed: Option<bool>,
}

fn map_known(raw: &str, known: &[&'static str]) -> Option<&'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(
        known
            .iter()
            .copied()
            .find(|entry| entry.eq_ignore_ascii_case(trimmed))
            .unwrap_or("other"),
    )
}

fn codex_plan(raw: &str) -> Option<&'static str> {
    const PLANS: &[&str] = &[
        "free",
        "go",
        "plus",
        "pro",
        "prolite",
        "promax",
        "team",
        "self_serve_business_prolite",
        "self_serve_business_usage_based",
        "business",
        "ent26",
        "enterprise_cbp_automation",
        "enterprise_cbp_usage_based",
        "enterprise",
        "edu",
        "edu_plus",
        "edu_pro",
        "sci",
        "sci_plus",
        "unknown",
    ];
    map_known(raw, PLANS)
}

fn codex_limit_reached_type(raw: &str) -> Option<&'static str> {
    const TYPES: &[&str] = &[
        "rate_limit_reached",
        "workspace_owner_credits_depleted",
        "workspace_member_credits_depleted",
        "workspace_owner_usage_limit_reached",
        "workspace_member_usage_limit_reached",
    ];
    map_known(raw, TYPES)
}

const CODEX_BUCKETS: &[&str] = &["codex", "codex_bengalfox", "codex_other", "codex_secondary"];

fn known_codex_bucket(raw: &str) -> Option<&'static str> {
    CODEX_BUCKETS.iter().copied().find(|&known| known == raw)
}

struct BucketLabeler {
    multiple_unknown: bool,
    next_unknown: usize,
}

impl BucketLabeler {
    fn new<'a>(keys: impl Iterator<Item = &'a String>) -> Self {
        let unknown_count = keys
            .filter(|id| !id.is_empty() && known_codex_bucket(id).is_none())
            .count();
        Self {
            multiple_unknown: unknown_count > 1,
            next_unknown: 0,
        }
    }

    fn label(&mut self, id: &str) -> Option<String> {
        if id.is_empty() {
            return None;
        }
        if let Some(known) = known_codex_bucket(id) {
            return Some(known.to_owned());
        }
        if self.multiple_unknown {
            self.next_unknown += 1;
            Some(format!("other_{}", self.next_unknown))
        } else {
            Some(String::from("other"))
        }
    }
}

fn codex_report(value: Value) -> Result<Value, &'static str> {
    let limits: RateLimits = serde_json::from_value(value).map_err(|_| "invalid_report")?;
    let plan = limits.rate_limits.plan_type.as_deref().and_then(codex_plan);
    let top_reached = limits
        .rate_limits
        .rate_limit_reached_type
        .as_deref()
        .and_then(codex_limit_reached_type);
    let top_spend = limits.rate_limits.spend_control_reached;
    let mut windows = Vec::new();
    let mut bucket_limits = Vec::new();
    let mut push_windows = |bucket: Option<&str>, snapshot: &Snapshot| {
        for (period, window) in [
            ("primary", &snapshot.primary),
            ("secondary", &snapshot.secondary),
        ] {
            if let Some(window) = window {
                let mut entry = json!(window);
                entry["bucket"] = json!(bucket);
                entry["period"] = json!(period);
                windows.push(entry);
            }
        }
    };
    match &limits.rate_limits_by_limit_id {
        Some(buckets) if !buckets.is_empty() => {
            let mut labeler = BucketLabeler::new(buckets.keys());
            for (id, snapshot) in buckets {
                let bucket = labeler.label(id);
                push_windows(bucket.as_deref(), snapshot);
                let reached = snapshot
                    .rate_limit_reached_type
                    .as_deref()
                    .and_then(codex_limit_reached_type);
                if reached.is_some() || snapshot.spend_control_reached.is_some() {
                    bucket_limits.push(json!({
                        "bucket": bucket,
                        "rate_limit_reached_type": reached,
                        "spend_control_reached": snapshot.spend_control_reached,
                    }));
                }
            }
        }
        _ => {
            let mut labeler = BucketLabeler {
                multiple_unknown: false,
                next_unknown: 0,
            };
            let bucket = limits
                .rate_limits
                .limit_id
                .as_deref()
                .and_then(|id| labeler.label(id));
            push_windows(bucket.as_deref(), &limits.rate_limits);
        }
    }
    let any_bucket_exhausted = bucket_limits.iter().any(|entry| {
        !entry["rate_limit_reached_type"].is_null()
            || entry["spend_control_reached"] == Value::Bool(true)
    });
    let exhausted = top_reached.is_some()
        || top_spend == Some(true)
        || limits.ordinary_usage_allowed == Some(false)
        || any_bucket_exhausted;
    let status = if !windows.is_empty() {
        "available"
    } else if exhausted {
        "limit_reached"
    } else {
        "no_windows"
    };
    let mut report = json!({
        "status": status,
        "plan": plan,
        "windows": windows,
        "ordinary_usage_allowed": limits.ordinary_usage_allowed,
        "rate_limit_reached_type": top_reached,
        "spend_control_reached": top_spend,
    });
    if !bucket_limits.is_empty() {
        report["bucket_limits"] = Value::Array(bucket_limits);
    }
    Ok(report)
}
