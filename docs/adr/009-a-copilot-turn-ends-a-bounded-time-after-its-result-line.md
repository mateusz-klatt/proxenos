# 009: A Copilot turn ends a bounded time after its result line

Status: proposed on 2026-12-06 with the change that implements it
([#133](https://github.com/mateusz-klatt/proxenos/issues/133)).

## Problem

D6 waits for the child to exit, or for the call's deadline. On 2026-12-01 a Copilot delegation
on macOS (Proxenos 0.1.3) wrote its whole session, ending with Copilot's terminal `result` line,
about 613 seconds into the call. Copilot then stayed alive. The delegation reported `running`
for almost five more minutes, until the caller cancelled it. The process group still held the
MCP servers that Copilot had started from the user's configuration.

D6 already bounds descendants that hold the pipes after the leader exits (two seconds). Here the
leader itself did not exit, so that bound never started. Every Copilot call whose CLI lingers
after its answer costs the caller the rest of `timeout_ms`.

## Decision

A provider can declare a terminal line: one complete stdout line that its CLI writes last, after
the answer. Only Copilot declares one. Its terminal line is a JSON object whose top-level `type`
is `result` and that belongs to the main session, as in the captured Copilot streams: a result
with an `agentId` or a `parentToolCallId` comes from a subagent or a tool, and is not the end of
the turn. The grace starts on the first main-session result line.

Once the supervisor reads the declared line, the leader gets `TERMINAL_EXIT_GRACE` (ten seconds)
to exit. If it is still running when the grace ends, the supervisor stops the group or job as
D6 does on a deadline, and records that the stop followed the terminal line. The call's own
deadline and cancellation keep their meaning. Whichever comes first ends the wait.

A stop after the grace counts as a finished turn only when the evidence that a late exit needs
([#197](https://github.com/mateusz-klatt/proxenos/pull/197)) holds:
- the final main turn completed with an answer;
- the terminal `result` is the main session's and reports `exitCode: 0`;
- the final turn has no main-session error, including one that names no turn;
- stdout is intact;
- stderr matches no recognized error;
- the memory limit was not exceeded.

Otherwise the stop is an observed `abnormal_exit`: Proxenos stopped a child that did not exit by
itself, and a failure that Copilot reported stays in `reported`. When the turn is kept, the
diagnostic says that Copilot was stopped after its result line. The attempt keeps what the stop
produced: on Unix the signal, or an exit code without a signal when the CLI handles SIGTERM and
exits by itself; on Windows the exit code that the job termination set.

Providers that declare no terminal line keep today's behaviour, and a test checks that.

## What it cannot do

- Nothing measured shows Copilot writing anything useful after its main result line. If a
  release does, output after the grace is lost.
- A leader that is still doing useful work after its result line is stopped when the grace
  ends: for example, while it writes its session files or shuts down its MCP servers.
  Proxenos cannot tell useful work from a hang.
- The stop reaches the process group on Unix and the job on Windows. A descendant that left the
  group (D6) is still outside it.
- The line is recognized only when it is complete and short enough to inspect: lines longer than
  64 KiB are not checked. A CLI that writes its terminal line without a newline, or changes its
  shape, falls back to today's behaviour.
- The grace is fixed. A caller who needs a different bound uses `timeout_ms` or `cancel`.

## Alternatives

- Accept the limit and rely on `timeout_ms` and `cancel`. Rejected because the caller pays the
  whole deadline for an answer that already arrived.
- Stop the group as soon as the terminal line arrives. Rejected because Copilot usually exits on
  its own within moments, and an exit keeps its real exit status.
- Close Proxenos's ends of the pipes after the line. Rejected because the leader would stay alive
  and hold its resources, and a later write would fail with a broken pipe.
