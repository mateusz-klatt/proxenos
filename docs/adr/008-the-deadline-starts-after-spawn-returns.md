# 008: A call's deadline is checked after native spawn returns

Status: accepted on 2026-12-06. It records a limit that has been on main since the first
supervised launch, and replaces the plan for an interruptible spawn tracked in
[#76](https://github.com/mateusz-klatt/proxenos/issues/76).

## Problem

Supervision (D6) checks cancellation and the deadline immediately before the native spawn call,
and starts the deadline wait only after spawn returns. If the operating system does not return
from spawn, the call stays pending past its `timeout_ms`, and launches serialized behind it
return late. This was reproduced once, in the review of #61, with an exec held by a Linux lease.
It has not been seen in production.

## Decision

Keep the deadline wait after spawn returns, and say so wherever deadlines are described. The
statements on the first-call version check and in D6 stay. They now point to this record instead
of an open issue.

## Why the limit is kept

An interruptible spawn would run the native call on a blocking thread and race it against the
deadline and cancellation. The call could then return `timeout` while the spawn is still pending,
and the child can appear later:

- On Unix, Rust's `Command::spawn` returns only after the exec handshake. A late child needs its
  process group signalled and reaped by an owner that outlives the call, including during D4's
  shutdown.
- On Windows, the child is created suspended and then assigned to the call's job. A late child
  must still be placed in a job that kills it on close, or it runs unsupervised.
- A bound on spawns stuck in the operating system would need its own admission rule (D17), and
  would interact with the Antigravity host lock (D5) and with usage reads that launch CLIs.

Each of these moves the cleanup guarantee from the call to a new owner, for a stall seen once in
a constructed test. Doing that without making D6's cleanup weaker is larger than the problem.

## What this cannot do

A call whose spawn does not return can exceed its deadline by the duration of the stall, and
cancellation is not seen until spawn returns. Launches that share the serialized spawn section
wait for it. D4's ten-second shutdown limit still bounds the server's own exit; an orphan left
by a stalled exec can run the CLI if exec later succeeds.

## Revisit

Reopen this decision if a stalled spawn is observed outside a constructed test, with the
platform, the CLI and the duration of the stall.
