//! The Grok ACP agent serves an account billing read without opening a session.
mod report;

pub(super) use report::unified as unified_report;

/// The Unified plan read. It names no session, so it reports the plan limit.
pub(super) const UNIFIED_COMMAND: &[&str] = &["usage", "--json"];

/// The only Unified build whose `usage --json` output was measured.
pub(super) const UNIFIED_USAGE_VERSION: &str =
    "grok 2.0.13 (c886b8920efa, public 1.0.104) [unified]";

use std::process::{Command, Stdio};
use std::time::Instant;

use serde_json::Value;
use tokio::io::{self, AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio_util::sync::CancellationToken;

use crate::discovery::Executable;
use crate::mcp::Activity;
use crate::platform::Input;
use crate::supervise::write_stdin;

use super::rpc::{self, Output, ReadResult, bounded, unavailable};

pub(super) const AUTHENTICATION: &str = "authentication";
pub(super) const METHOD_NOT_FOUND: &str = "method_not_found";

const REQUESTS: &str = concat!(
    r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}}"#,
    "\n",
    r#"{"jsonrpc":"2.0","id":2,"method":"_x.ai/billing","params":{}}"#,
    "\n"
);

async fn billing_response(reader: &mut Output) -> ReadResult<Value> {
    let mut line = Vec::new();
    loop {
        line.clear();
        let size = reader
            .read_until(b'\n', &mut line)
            .await
            .map_err(unavailable)?;
        if reader.limit() == 0 {
            return Err("capture");
        }
        if size == 0 || !line.ends_with(b"\n") {
            return Err("invalid_report");
        }
        let Ok(mut frame) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if frame["jsonrpc"] != "2.0" || frame["id"] != 2 || frame.get("method").is_some() {
            continue;
        }
        return match (frame.get("result"), frame.get("error")) {
            (Some(result), None) if result.is_object() => Ok(frame["result"].take()),
            (None, Some(error)) if error.is_object() => match error["code"].as_i64() {
                Some(-32000) => Err(AUTHENTICATION),
                Some(-32601) => Err(METHOD_NOT_FOUND),
                Some(_) => Err("unavailable"),
                None => Err("invalid_report"),
            },
            _ => Err("invalid_report"),
        };
    }
}

pub(super) async fn read(
    exe: Executable,
    deadline: Instant,
    cancel: &CancellationToken,
    activity: Activity,
) -> ReadResult<Value> {
    let mut command = Command::new(exe.program);
    command
        .args(exe.prefix)
        .args(["agent", "stdio"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = rpc::spawn(
        command,
        Input::Piped,
        Vec::new(),
        deadline,
        cancel,
        activity,
    )
    .await?;
    let mut writer = child.stdin.take();
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout was piped"))
        .take(super::REPORT_LIMIT as u64 + 1);
    let mut stderr = child.stderr.take().expect("stderr was piped");
    let result = bounded(deadline, cancel, async {
        let exchange = async {
            write_stdin(&mut writer, REQUESTS.to_owned())
                .await
                .map_err(unavailable)?;
            billing_response(&mut stdout).await
        };
        tokio::pin!(exchange);
        let mut sink = io::sink();
        tokio::select! {
            result = &mut exchange => result,
            _ = io::copy(&mut stderr, &mut sink) => exchange.await,
        }
    })
    .await;

    // A matching response ends the exchange even when the server keeps its streams open.
    // The group may contain MCP helpers started by the agent.
    drop(writer);
    drop(stdout);
    drop(stderr);
    let stopped = child.stop().await;
    let (status, _) = child.finish().await;
    stopped.and(status).map_err(|_| "cleanup_failed")?;
    result.and_then(report::report)
}
