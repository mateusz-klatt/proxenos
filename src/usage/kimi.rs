//! Kimi Code's local server answers an account read with the subscription windows.
use std::net::Ipv4Addr;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{self, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;

use crate::discovery::Executable;
use crate::mcp::Activity;
use crate::platform::Input;
use crate::supervise::cleanup::DirectoryLease;

use super::rpc::{self, Output, ReadResult, bounded, unavailable};

pub(super) const MINIMUM_VERSION: [u32; 3] = [2, 9, 0];
pub(super) const AUTHENTICATION: &str = "authentication";

const COMMAND: [&str; 4] = ["web", "--json", "--port", "0"];
const SOURCE: &str = "kimi_server_usage";

#[derive(Deserialize)]
struct Ready {
    origin: String,
    token: String,
}

#[derive(Deserialize)]
struct Answer {
    data: Account,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum Account {
    Ok { quota: Quota },
    Error { status: Option<u16> },
}

#[derive(Deserialize)]
struct Quota {
    usages: Usages,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Usages {
    limit5h: Option<Limit>,
    limit7d: Option<Limit>,
    month_total: Option<Limit>,
    month_code: Option<Limit>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Limit {
    used_ratio: f64,
    reset_at: Option<String>,
}

/// The server prints one line once it listens. The line names its loopback origin and the
/// bearer token it generated for this run.
async fn ready(stdout: &mut Output) -> ReadResult<(u16, String)> {
    let mut line = Vec::new();
    let size = stdout
        .read_until(b'\n', &mut line)
        .await
        .map_err(unavailable)?;
    if stdout.limit() == 0 {
        return Err("capture");
    }
    if size == 0 {
        return Err("unavailable");
    }
    // The measured line is one JSON object ended by a newline. A line cut off by the end of
    // the stream, or another JSON shape that serde would also map onto `Ready`, is refused.
    if line.last() != Some(&b'\n') {
        return Err("invalid_report");
    }
    let object: serde_json::Map<String, Value> =
        serde_json::from_slice(&line).map_err(|_| "invalid_report")?;
    let Ready { origin, token } =
        serde_json::from_value(Value::Object(object)).map_err(|_| "invalid_report")?;
    // The request goes to the loopback address whatever the line says, and the token goes
    // into a header line, so the line supplies a port and a token without line breaks.
    let port = origin
        .strip_prefix("http://127.0.0.1:")
        .filter(|port| port.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|port| port.parse::<u16>().ok())
        .filter(|port| *port != 0);
    let sendable = !token.is_empty()
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-._~+/=".contains(&byte));
    port.filter(|_| sendable)
        .map(|port| (port, token))
        .ok_or("invalid_report")
}

/// One GET on a fresh connection. The server closes the connection after its response.
async fn account(port: u16, token: &str) -> ReadResult<Vec<u8>> {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
        .await
        .map_err(unavailable)?;
    let request = format!(
        "GET /api/v1/oauth/usage HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(unavailable)?;
    let mut response = Vec::new();
    stream
        .take(super::REPORT_LIMIT as u64 + 1)
        .read_to_end(&mut response)
        .await
        .map_err(unavailable)?;
    (response.len() <= super::REPORT_LIMIT)
        .then_some(response)
        .ok_or("capture")
}

/// `read_at_ms` is the Unix millisecond the response arrived, and `since` the time since then on
/// the monotonic clock. Staleness is judged no earlier than the second their sum falls in, even if
/// the wall clock is set back while the server stops.
fn report(response: &[u8], read_at_ms: i64, since: Duration) -> ReadResult<Value> {
    let response = std::str::from_utf8(response).map_err(|_| "invalid_report")?;
    let (head, body) = response.split_once("\r\n\r\n").ok_or("invalid_report")?;
    // The captured head separates its lines with CRLF only. A bare CR or LF could hide a
    // status or a header from this reader and show it to one that splits on either byte.
    if head.split("\r\n").any(|line| line.contains(['\r', '\n'])) {
        return Err("invalid_report");
    }
    let mut lines = head.split("\r\n");
    // The status comes from the status line alone, so a code on a later line is not read.
    let status = lines
        .next()
        .and_then(|line| line.strip_prefix("HTTP/"))
        .and_then(|line| line.split(' ').nth(1))
        .ok_or("invalid_report")?;
    // The captured responses declare their length and close the connection. A body that
    // does not match the declared length, or a transfer coding, is not that response.
    let mut length = None;
    for line in lines {
        let (name, value) = line.split_once(':').ok_or("invalid_report")?;
        // A name with space or a control byte, such as `content-length :`, is not a field
        // name. Refusing it means a framing header cannot go unread under another spelling.
        if name.is_empty()
            || name
                .bytes()
                .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
        {
            return Err("invalid_report");
        }
        if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err("invalid_report");
        }
        if name.eq_ignore_ascii_case("content-length") {
            let declared = value
                .trim_matches([' ', '\t'])
                .parse::<usize>()
                .map_err(|_| "invalid_report")?;
            if length
                .replace(declared)
                .is_some_and(|earlier| earlier != declared)
            {
                return Err("invalid_report");
            }
        }
    }
    if length.is_some_and(|length| length != body.len()) {
        return Err("invalid_report");
    }
    if status != "200" {
        return Err("unavailable");
    }
    let answer: Answer = serde_json::from_str(body).map_err(|_| "invalid_report")?;
    let usages = match answer.data {
        Account::Ok { quota } => quota.usages,
        // A signed-out profile answers with this status inside a successful response.
        Account::Error { status: Some(401) } => return Err(AUTHENTICATION),
        Account::Error { .. } => return Err("unavailable"),
    };

    // Both parts are added in milliseconds and floored once, so fractions of a second carry.
    let since = i64::try_from(since.as_millis()).unwrap_or(i64::MAX);
    let floor = read_at_ms.saturating_add(since).div_euclid(1000);
    let now = super::unix_now().max(floor);
    let mut stale = false;
    let mut windows = Vec::new();
    for (limit, bucket, period, duration) in [
        (usages.limit5h, "all", "five_hour", Some(300)),
        (usages.limit7d, "all", "weekly", Some(10_080)),
        (usages.month_total, "all", "monthly", None),
        (usages.month_code, "kimi_code", "monthly", None),
    ] {
        let Some(limit) = limit else {
            continue;
        };
        if !(0.0..=1.0).contains(&limit.used_ratio) {
            return Err("invalid_report");
        }
        let reset = limit
            .reset_at
            .map(|at| super::unix_seconds(&at).ok_or("invalid_report"))
            .transpose()?;
        stale |= reset.is_some_and(|reset| reset <= now);
        windows.push(json!({
            "bucket": bucket,
            "period": period,
            "duration_minutes": duration,
            "used_percent": limit.used_ratio * 100.0,
            "resets_at_unix_seconds": reset,
        }));
    }

    let status = if windows.is_empty() {
        "no_windows"
    } else if stale {
        "stale"
    } else {
        "freshness_unknown"
    };
    Ok(json!({
        "status": status,
        "source": SOURCE,
        "routable": false,
        "windows": windows,
    }))
}

/// The report with `read_at_unix_seconds`, the instant its response arrived on the monotonic
/// clock, and the wall-clock read time in Unix milliseconds.
pub(super) async fn read(
    exe: Executable,
    scratch: &DirectoryLease,
    deadline: Instant,
    cancel: &CancellationToken,
    activity: Activity,
) -> ReadResult<(Value, Instant, i64)> {
    let mut command = Command::new(exe.program);
    command
        .args(exe.prefix)
        .args(COMMAND)
        .current_dir(scratch.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let files = vec![scratch.for_child()];
    let mut child = rpc::spawn(command, Input::Closed, files, deadline, cancel, activity).await?;
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout was piped"))
        .take(super::REPORT_LIMIT as u64 + 1);
    let mut stderr = child.stderr.take().expect("stderr was piped");
    let result = bounded(deadline, cancel, async {
        let exchange = async {
            let (port, token) = ready(&mut stdout).await?;
            let response = account(port, &token).await?;
            Ok((response, Instant::now(), super::unix_now_ms()))
        };
        tokio::pin!(exchange);
        let mut sink = io::sink();
        tokio::select! {
            result = &mut exchange => result,
            _ = io::copy(&mut stderr, &mut sink) => exchange.await,
        }
    })
    .await;

    // The server runs until it is stopped, whatever the exchange returned. Its token was
    // valid for this process only.
    drop(stdout);
    drop(stderr);
    let stopped = child.stop().await;
    let (status, _) = child.finish().await;
    stopped.and(status).map_err(|_| "cleanup_failed")?;
    result.and_then(|(response, arrived, read_at)| {
        let read_at_seconds = read_at.div_euclid(1000);
        let mut report = report(&response, read_at, arrived.elapsed())?;
        report["read_at_unix_seconds"] = json!(read_at_seconds);
        Ok((report, arrived, read_at))
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::report;

    /// A captured-shape response with one five-hour window that resets at `reset`.
    fn response(reset: i64) -> Vec<u8> {
        let reset = chrono::DateTime::from_timestamp(reset, 0)
            .unwrap()
            .to_rfc3339();
        let body = format!(
            r#"{{"data":{{"kind":"ok","quota":{{"usages":{{"limit5h":{{"usedRatio":0.5,"resetAt":"{reset}"}}}}}}}}}}"#
        );
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    #[test]
    fn staleness_is_judged_no_earlier_than_the_read() {
        let now = crate::usage::unix_now();
        // The wall clock reads earlier than the read second, as after it was set back: a reset
        // between the two has already passed for the reading.
        let read_later = report(&response(now + 60), (now + 3_600) * 1000, Duration::ZERO);
        assert_eq!(read_later.unwrap()["status"], "stale");
        // A read second behind the clock leaves a future reset open.
        let read_earlier = report(&response(now + 60), (now - 3_600) * 1000, Duration::ZERO);
        assert_eq!(read_earlier.unwrap()["status"], "freshness_unknown");
    }

    #[test]
    fn staleness_counts_the_monotonic_time_since_the_read() {
        // The read is an hour ahead of the wall clock, as after the clock was set back, so only
        // the read time and the monotonic span decide.
        let base = crate::usage::unix_now() + 3_600;
        let status = |reset: i64, read_at_ms: i64, since: Duration| {
            report(&response(reset), read_at_ms, since).unwrap()["status"].clone()
        };
        // A reset one minute after the read has passed once a minute has passed, and not before.
        let read_at_ms = base * 1000;
        assert_eq!(
            status(base + 60, read_at_ms, Duration::from_secs(60)),
            "stale"
        );
        assert_eq!(
            status(base + 60, read_at_ms, Duration::from_secs(59)),
            "freshness_unknown"
        );
        // Fractions carry: 800 ms into a second plus 400 ms reaches the next second.
        let late_ms = base * 1000 + 800;
        assert_eq!(
            status(base + 1, late_ms, Duration::from_millis(400)),
            "stale"
        );
        assert_eq!(
            status(base + 1, late_ms, Duration::from_millis(100)),
            "freshness_unknown"
        );
        // A monotonic span too long for the clock saturates instead of wrapping.
        assert_eq!(status(base + 60, read_at_ms, Duration::MAX), "stale");
    }
}
