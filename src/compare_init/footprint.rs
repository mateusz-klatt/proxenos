use std::env;
use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::time::{Instant as Timer, sleep_until, timeout};

use super::{
    Artifact, INITIALIZED, LIMIT, MAX_RESPONSE, REVISION, Result, initialize_request,
    server_identity, write_report,
};

use crate::tree::{TreeSample, ranked, ranked_tree};

#[cfg_attr(target_os = "linux", path = "linux.rs")]
#[cfg_attr(windows, path = "windows.rs")]
mod platform;

const USAGE: &str = "usage: compare_init footprint [--idle-seconds N] --target LABEL [--file FILE]... -- PROGRAM [ARG ...] [--target ...]";
const TOOLS_LIST: &str = "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n";
const WARM_RUNS: usize = 20;
const IDLE_INTERVAL: Duration = Duration::from_secs(1);

struct Target {
    label: String,
    executable: Artifact,
    files: Vec<Artifact>,
    program: PathBuf,
    args: Vec<OsString>,
    command: Vec<String>,
}

fn executable_candidate(path: PathBuf) -> Option<PathBuf> {
    #[cfg(windows)]
    let path = if path.extension().is_none() {
        path.with_extension("exe")
    } else {
        path
    };
    #[cfg(windows)]
    let executable = path.is_file();
    #[cfg(target_os = "linux")]
    let executable = {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    };
    executable.then_some(path)
}

fn resolve(program: &OsStr) -> Result<PathBuf> {
    let cwd = env::current_dir()?;
    let path = Path::new(program);
    let resolved = if path.file_name() == Some(program) {
        let search = env::var_os("PATH").ok_or("PATH is unset; supply an executable path")?;
        env::split_paths(&search).find_map(|dir| executable_candidate(cwd.join(dir).join(program)))
    } else {
        executable_candidate(cwd.join(path))
    };
    resolved.ok_or_else(|| format!("executable not found: {}", path.display()).into())
}

impl Target {
    fn parse(group: &[OsString]) -> Result<Self> {
        let [label, spec @ ..] = group else {
            return Err(USAGE.into());
        };
        let label = label
            .to_str()
            .filter(|label| !label.is_empty())
            .ok_or(USAGE)?;
        let mut parts = spec.splitn(2, |arg| arg == "--");
        let metadata = parts.next().expect("split includes an empty prefix");
        let Some([program, args @ ..]) = parts.next() else {
            return Err(USAGE.into());
        };
        let program = resolve(program)?;
        let mut files = Vec::new();
        for pair in metadata.chunks(2) {
            let [flag, file] = pair else {
                return Err(USAGE.into());
            };
            if flag != "--file" {
                return Err(USAGE.into());
            }
            files.push(Artifact::open(Path::new(file))?);
        }
        let executable = Artifact::open(&program)?;
        let command = std::iter::once(program.as_os_str())
            .chain(args.iter().map(OsString::as_os_str))
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        Ok(Self {
            label: label.to_owned(),
            executable,
            files,
            program,
            args: args.to_owned(),
            command,
        })
    }
}

fn parse(args: &[OsString]) -> Result<(u32, Vec<Target>)> {
    let (idle_seconds, args) = match args {
        [flag, value, rest @ ..] if flag == "--idle-seconds" => (
            value.to_str().and_then(|v| v.parse().ok()).ok_or(USAGE)?,
            rest,
        ),
        _ => (60, args),
    };
    let [flag, rest @ ..] = args else {
        return Err(USAGE.into());
    };
    if flag != "--target" {
        return Err(USAGE.into());
    }
    let mut targets: Vec<Target> = Vec::new();
    for group in rest.split(|arg| arg == "--target") {
        let target = Target::parse(group)?;
        if targets.iter().any(|other| other.label == target.label) {
            return Err(format!("duplicate target label: {}", target.label).into());
        }
        targets.push(target);
    }
    Ok((idle_seconds, targets))
}

#[derive(Serialize)]
struct Observation {
    initialize_ms: f64,
    tools_list_ms: f64,
    server_name: String,
    server_version: String,
    tool_count: usize,
    tree: TreeSample,
}

async fn response(
    output: &mut (impl AsyncBufRead + Unpin),
    start: Instant,
    id: u64,
    method: &str,
) -> Result<(f64, Value)> {
    let mut limited = output.take(MAX_RESPONSE);
    let mut line = Vec::new();
    loop {
        line.clear();
        limited.read_until(b'\n', &mut line).await?;
        let latency = start.elapsed().as_secs_f64() * 1000.0;
        if !line.ends_with(b"\n") {
            return Err(format!("{method} response missing or exceeded 1 MiB").into());
        }
        let message: Value = serde_json::from_slice(&line)?;
        if message["jsonrpc"] != "2.0" {
            return Err(format!("incorrect JSON-RPC version in {method} exchange").into());
        }
        if message.get("id").is_none() && message["method"].is_string() {
            continue;
        }
        if message["id"] != id || message.get("error").is_some() {
            return Err(format!("invalid {method} response").into());
        }
        return Ok((latency, message));
    }
}

async fn exchange(
    input: &mut ChildStdin,
    output: &mut (impl AsyncBufRead + Unpin),
    start: Instant,
    request: &str,
    root: u32,
) -> Result<Observation> {
    input.write_all(request.as_bytes()).await?;
    let (initialize_ms, initialized) = response(output, start, 1, "initialize").await?;
    let result = &initialized["result"];
    if result["protocolVersion"] != REVISION || !result["capabilities"]["tools"].is_object() {
        return Err("invalid initialize protocol revision or tools capability".into());
    }
    let (name, version) = server_identity(result)?;
    input.write_all(INITIALIZED.as_bytes()).await?;
    input.write_all(TOOLS_LIST.as_bytes()).await?;
    let (tools_list_ms, listed) = response(output, start, 2, "tools/list").await?;
    let result = &listed["result"];
    let tools = result["tools"]
        .as_array()
        .ok_or("missing tools array in tools/list response")?;
    if !result["nextCursor"].is_null() {
        return Err("paginated tools/list response cannot be counted from the first reply".into());
    }
    Ok(Observation {
        initialize_ms,
        tools_list_ms,
        server_name: name.to_owned(),
        server_version: version.to_owned(),
        tool_count: tools.len(),
        tree: at_stage("sampling startup process tree", platform::sample(root))?,
    })
}

async fn idle_samples(
    output: &mut (impl AsyncRead + Unpin),
    root: u32,
    idle: Duration,
) -> Result<[TreeSample; 3]> {
    let first = Timer::now() + idle;
    let collect = async {
        let mut samples = [TreeSample::default(); 3];
        let mut due = first;
        for sample in &mut samples {
            sleep_until(due).await;
            *sample = at_stage("sampling idle process tree", platform::sample(root))?;
            due += IDLE_INTERVAL;
        }
        Ok(samples)
    };
    let mut sink = tokio::io::sink();
    tokio::select! {
        samples = collect => samples,
        drained = tokio::io::copy(output, &mut sink) => {
            at_stage("draining idle server stdout", drained)?;
            Err("server closed stdout while idle".into())
        }
    }
}

#[derive(Debug)]
struct StageError {
    stage: &'static str,
    cause: Box<dyn Error>,
}

impl fmt::Display for StageError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}: {}", self.stage, self.cause)
    }
}

impl Error for StageError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.cause.as_ref())
    }
}

fn at_stage<T, E>(stage: &'static str, result: std::result::Result<T, E>) -> Result<T>
where
    E: Into<Box<dyn Error>>,
{
    result.map_err(|cause| {
        Box::new(StageError {
            stage,
            cause: cause.into(),
        }) as Box<dyn Error>
    })
}

async fn bounded<T>(
    stage: &'static str,
    limit: Duration,
    work: impl Future<Output = Result<T>>,
) -> Result<T> {
    let result = timeout(limit, work)
        .await
        .map_err(|_| format!("timed out during {stage}"))?;
    at_stage(stage, result)
}

async fn measure(
    target: &Target,
    request: &str,
    idle: Option<Duration>,
) -> Result<(Observation, Option<[TreeSample; 3]>)> {
    let mut command = Command::new(&target.program);
    command
        .args(&target.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let start = Instant::now();
    let mut child = at_stage("spawning server", command.spawn())?;
    let root = child.id().expect("new child has a process ID");
    let mut input = child.stdin.take().expect("piped stdin");
    let mut output = BufReader::new(child.stdout.take().expect("piped stdout"));
    let result: Result<_> = async {
        let startup = bounded(
            "MCP startup",
            LIMIT,
            exchange(&mut input, &mut output, start, request, root),
        )
        .await?;
        let samples = match idle {
            Some(idle) => Some(idle_samples(&mut output, root, idle).await?),
            None => None,
        };
        drop(input);
        bounded("server shutdown", LIMIT, async {
            tokio::io::copy(&mut output, &mut tokio::io::sink()).await?;
            if !child.wait().await?.success() {
                return Err("server exited unsuccessfully".into());
            }
            Ok(())
        })
        .await?;
        Ok((startup, samples))
    }
    .await;
    if result.is_err() {
        // A failed session only needs to reap the root. Preserve the measurement error.
        let _ = child.start_kill();
        let _ = timeout(LIMIT, child.wait()).await;
    }
    result
}

fn summary(warm: &[Observation], index: usize) -> Value {
    let trees: Vec<_> = warm.iter().map(|sample| sample.tree).collect();
    json!({
        "initialize_ms": ranked(warm.iter().map(|sample| sample.initialize_ms), index),
        "tools_list_ms": ranked(warm.iter().map(|sample| sample.tools_list_ms), index),
        "tool_count": ranked(warm.iter().map(|sample| sample.tool_count), index),
        "tree": ranked_tree(&trees, index, platform::PRIVATE_WITHIN_RSS),
    })
}

async fn measure_target(target: Target, request: &str, idle: Duration) -> Result<Value> {
    let mut observations = Vec::with_capacity(WARM_RUNS + 1);
    let mut idle_samples = None;
    for trial in 0..=WARM_RUNS {
        let session = if trial == 0 {
            "cold session".to_owned()
        } else {
            format!("warm session {trial}")
        };
        let (observation, samples) =
            measure(&target, request, (trial == WARM_RUNS).then_some(idle))
                .await
                .map_err(|error| format!("{} {session}: {error}", target.label))?;
        observations.push(observation);
        idle_samples = samples;
    }
    let cold = observations.remove(0);
    let warm = observations;
    let idle_samples = idle_samples.expect("last warm session includes idle samples");
    let (p50, p95) = ((WARM_RUNS - 1) / 2, (95 * WARM_RUNS).div_ceil(100) - 1);
    Ok(json!({
        "label": target.label, "command": target.command,
        "executable": target.executable, "files": target.files,
        "cold": cold, "warm": warm, "warm_p50": summary(&warm, p50), "warm_p95": summary(&warm, p95),
        "idle_samples": idle_samples, "idle_p50": ranked_tree(&idle_samples, 1, platform::PRIVATE_WITHIN_RSS),
    }))
}

pub(super) async fn run(args: &[OsString]) -> Result<ExitCode> {
    let (idle_seconds, targets) = parse(args)?;
    let request = initialize_request();
    let mut results = Vec::with_capacity(targets.len());
    for target in targets {
        results.push(
            measure_target(target, &request, Duration::from_secs(idle_seconds.into())).await?,
        );
    }
    let report = json!({
        "schema_version": 1, "scenario": "startup_and_idle_footprint",
        "os": env::consts::OS, "architecture": env::consts::ARCH, "protocol_revision": REVISION,
        "memory_counters": platform::COUNTERS, "idle_seconds": idle_seconds,
        "idle_sample_interval_seconds": IDLE_INTERVAL.as_secs(), "targets": results,
    });
    at_stage("writing footprint report", write_report(&report))?;
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use tokio::io::ReadBuf;

    struct BrokenStdout;

    impl AsyncRead for BrokenStdout {
        fn poll_read(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            Poll::Ready(Err(io::Error::from_raw_os_error(5)))
        }
    }

    #[tokio::test]
    async fn idle_stdout_read_failure_keeps_the_stage_and_native_error() {
        let failure = idle_samples(&mut BrokenStdout, std::process::id(), LIMIT)
            .await
            .unwrap_err();
        let source = failure
            .source()
            .unwrap()
            .downcast_ref::<io::Error>()
            .unwrap();
        assert_eq!(source.raw_os_error(), Some(5));
        assert_eq!(
            failure.to_string(),
            format!("draining idle server stdout: {source}")
        );
    }

    #[tokio::test]
    async fn bounded_io_returns_a_value_or_reports_its_stage_on_timeout() {
        let work = |stalls| async move {
            if stalls {
                std::future::pending::<()>().await;
            }
            Ok(42)
        };
        assert_eq!(
            bounded("MCP startup", LIMIT, work(false)).await.unwrap(),
            42
        );

        let failure = bounded("MCP startup", Duration::ZERO, work(true)).await;
        assert_eq!(
            failure.unwrap_err().to_string(),
            "timed out during MCP startup"
        );
    }

    #[tokio::test]
    async fn peer_that_closes_stdout_cannot_satisfy_the_idle_interval() {
        let failure = idle_samples(&mut tokio::io::empty(), std::process::id(), LIMIT).await;
        assert_eq!(
            failure.unwrap_err().to_string(),
            "server closed stdout while idle"
        );
    }
}
