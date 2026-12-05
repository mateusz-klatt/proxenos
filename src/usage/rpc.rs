//! Bounded launch and interruption of a long-running account reader.
use std::future::Future;
use std::process::Command;
use std::time::Instant;

use tokio::io::{BufReader, Take};
use tokio::process::ChildStdout;
use tokio_util::sync::CancellationToken;

use crate::mcp::Activity;
use crate::platform;
use crate::supervise::cleanup::{TemporaryFile, remove_files_blocking};
use crate::supervise::{StartError, check_start, until_interrupted};

pub(super) type Output = Take<BufReader<ChildStdout>>;
pub(super) type ReadResult<T> = Result<T, &'static str>;

// Transport diagnostics may contain private account or installation details.
pub(super) fn unavailable(_: impl Into<StartError>) -> &'static str {
    "unavailable"
}

pub(super) async fn bounded<T>(
    deadline: Instant,
    cancel: &CancellationToken,
    operation: impl Future<Output = ReadResult<T>>,
) -> ReadResult<T> {
    let result = until_interrupted(operation, super::read_interruption(deadline, cancel)).await;
    // A worker can skip the launch before Tokio delivers the timer tick. The token and
    // monotonic clock still identify why it skipped when its result wins the select.
    if cancel.is_cancelled() {
        return Err("cancelled");
    }
    if Instant::now() >= deadline {
        return Err("timeout");
    }
    result?
}

pub(super) async fn spawn(
    command: Command,
    input: platform::Input,
    mut files: Vec<TemporaryFile>,
    deadline: Instant,
    cancel: &CancellationToken,
    activity: Activity,
) -> ReadResult<platform::Child> {
    // Recheck cancellation under the native spawn lock. If the receiver is gone when the
    // handle arrives, dropping that handle stops the process group.
    let queued = cancel.child_token();
    let _abandoned = queued.clone().drop_guard();
    let launched = tokio::task::spawn_blocking(move || {
        let child = platform::spawn(
            command,
            input,
            &mut files,
            None,
            activity.clone(),
            &mut None,
            || check_start(&queued, deadline),
        );
        // A successful spawn hands its files to the reaper. Only a failed or skipped launch
        // leaves them here, and this worker holds its shutdown handle while removing them.
        remove_files_blocking(files);
        child
    });
    bounded(deadline, cancel, async {
        launched
            .await
            .expect("usage spawn worker finished")
            .map_err(unavailable)
    })
    .await
}
