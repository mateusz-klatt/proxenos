# 008: A delegation's deadline is checked after native spawn returns

Status: accepted on 2026-12-06. It records a limit of the delegation path that has been on main
since the first supervised launch, and closes
[#76](https://github.com/mateusz-klatt/proxenos/issues/76).

## Scope

Proxenos has two ways to wait for a launch.

- Some waits are raced against the deadline and cancellation. Usage reads (D9) run their version
  checks and CLI commands through `supervise::run_with_interruptible_spawn`. `usage::rpc`, the
  shared launcher for the Codex, Grok and Kimi account processes, bounds its own spawn worker the
  same way. Doctor's MCP handshake (D10) races its
  `platform::spawn` worker against one `timeout_at` deadline. An interrupted wait returns at once.
  It cannot tell whether native process creation had already started.
- `supervise::run` waits until native spawn returns. Delegation turns use it (D5, D6), and so do
  the first-call version probe (D1), the git snapshot commands (D2) and the `cli.<provider>`
  checks of `proxenos doctor` (D10).

This record is about the second group. On Linux, two tests reproduce the stall on every run: an
executable held under an `F_SETLEASE` write lease blocks `execve`
(`tests/mcp/supervisor/unix.rs`, `tests/usage_spawn.rs`). No stall outside such a test has been
reported.

## Decision

The delegation path keeps waiting for native spawn to return. The statements in D1, D2, D3, D6,
D10 and section 4 say so and point to this record.

## Why the delegation path keeps the limit

Platform cleanup is not the obstacle. On Windows the kill-on-close job exists before the child
is created, and cancellation and the deadline are checked again before its primary thread
resumes. On Unix a child handle that arrives after its waiter left is dropped, its process group
gets `SIGKILL`, and the reaper's `Activity` keeps the server alive until it is reaped. The usage
path depends on this.

Delegation results promise more than a usage read, and an interrupted wait would break them:

- Supervision records whether the child started, and the D2 result depends on it.
  `observed.passed` and `observed.access_mechanism` are filled in only for a started child. A
  timeout message says whether edits on disk may need attention. An interrupted Grok turn reports
  its unconfirmed `thread_id`. An interrupted wait cannot know whether the child started, so each
  of these would have to become "unknown".
- D2 takes `observed.git.after` after the child exits. A late child on Unix can run between its
  `exec` and the `SIGKILL`, after the snapshot was taken.
- D6 gives a stopped child `SIGTERM` and a grace period, and reports a signal refused with
  `EPERM`. A dropped late handle on Unix gets `SIGKILL` at once and nothing is reported.

Moving delegations to the interruptible path means designing those three results again, for a
stall seen only under a constructed lease. That is a larger change than the limit.

## What this cannot do

When native spawn does not return, a delegation stays pending past its `timeout_ms`, and a
cancellation is not seen until spawn returns. Meanwhile:

- its D17 slot stays taken, past `timeout_ms` and past `cancel`;
- an Antigravity turn keeps the D5 host lock, which other Proxenos processes on the host wait for;
- on Unix, the `SPAWNING` mutex serializes pipe setup and native spawn for the whole process.
  Usage reads, version probes and git snapshot commands queue behind the stalled spawn. A usage
  read that times out while queued returns on time, but it leaves blocked threads behind until
  the stall ends ([#75](https://github.com/mateusz-klatt/proxenos/issues/75));
- the ten-second version probe cap (D1) and the two-second git command budget (D2) can be
  overrun by the length of the stall;
- `proxenos doctor` waits for all six `cli.<provider>` checks before its handshakes, so a stalled
  probe spawn delays the whole report past the probe cap.

The orphan case is Unix-only. If the server exits while `exec` is stalled, for example when D4's
ten-second shutdown limit expires, it exits without the handle, and the CLI can run if `exec`
later succeeds. On Windows the child is created suspended, so no CLI code runs while creation is
stalled. It is then assigned to a job that closes with the server, and D6 describes the gap
between creation and assignment.

## Revisit

Reopen this decision if a stalled spawn is reported outside a constructed test, with the
platform, the CLI and the length of the stall. The interruptible path above is the starting
point, together with the three delegation results it would have to redesign.
