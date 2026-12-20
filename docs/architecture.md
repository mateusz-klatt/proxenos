# Architecture

Proxenos lets one coding agent consult another. This document records what has been decided, why,
what was measured, and what is still unknown. A decision here stands until a record in `docs/adr/`
changes it. [ADR 001](adr/001-decisions-by-the-families-that-can-answer.md) says how decisions are
taken, and [votes.md](votes.md) records who proposed and who supported each one.

**D13 milestone 2 is in progress.** `proxenos mcp --client <client>` serves the MCP layer of D4.
Codex, Antigravity, Kimi, Claude Code, GitHub Copilot CLI and Grok Build
run through the D6 supervisor. They support D17 background delegations (`wait: false`,
`await`, `cancel`, at most three concurrent delegations), D18 resource accounting and optional
memory limits, and D19 persisted session settings. The shared `usage` MCP tool (D9) accepts all
six providers and reports where their subscription windows can be read. `proxenos
integrate` (currently `claude-code`, `codex` and `antigravity`) and `proxenos doctor` (D10) are implemented.
Provider tool schemas include offline model and effort hints and support a user catalogue
overlay (D8, D13). Starts can select an embedded role with `expert` (D15).
`proxenos catalog refresh` is future work.
Behavioural tests install the crate’s stub in a private search path. The full comparison with
claude-delegator (beyond the `compare_init` initialization benchmark) remains in this
milestone. Releases run through the D11 workflows and Proxenos is installed on the four hosts.
The remaining client integrations are later D13 work.

## 1. Terms

- **Client**: the agent CLI that asks. Claude Code, Codex CLI, Antigravity CLI, Kimi Code, Grok
  CLI and GitHub Copilot CLI are the six supported.
- **Provider**: the agent CLI that is asked. The same six.
- **Delegation**: one request from a client to a provider, started through an MCP tool and run by
  spawning the provider's CLI once.
- **Role**: a text that tells the provider how to act in a delegation, such as reviewing code or
  judging a plan.

Proxenos replaces claude-delegator, a Node.js project that did the same job with one MCP server
process per provider. What that project measured is carried over provider by
provider, as each is ported, and stays the reason for most of the rules below.

## 2. Decisions

### D1. One binary, and one MCP server for each client

`proxenos mcp --client <client>` serves every provider's tools to that client from one process.
The binary currently implements `--version` (`version`), `mcp --client <client>`, `integrate`
(currently `claude-code`, `codex` and `antigravity`), and
`doctor [--json]`. The shared MCP tool `usage` (D9) accepts all six providers. The embedded
catalogue (D8, D13) supplies hints through `tools/list`. CLI subcommands for usage and catalogue
refresh and automatic integration for the remaining three clients are future work.

`proxenos mcp --client cursor` exits with status 2 and reports an unsupported MCP client
on standard error. [ADR 006](adr/006-drop-cursor-after-the-unified-merge.md)

- The server leaves out the client's own provider, so no client delegates to itself.
- It lists a provider only when that provider's CLI is found. A CLI that is found but fails its
  version check stays listed, and a call to it answers with the reason.
- Finding the CLIs never delays the MCP handshake. Locating starts in parallel, once, when a
  tool list or a call first needs discovery. The tool list waits only until each CLI has been
  found or ruled out, and it does not start a version check. A found CLI is listed before it
  has been version-checked. A call runs that provider's check when no successful check is
  remembered, bounded by the call's deadline and by a ten-second cap. If the call deadline
  bounds the check and expires, the result is an observed `timeout`. If the ten-second cap
  bounds the check and expires first, the result is an observed `launch` failure that names
  the probe limit. The earlier deadline keeps its meaning during D6 cleanup. The probe checks
  for deadline expiry and cancellation after native spawn returns (D6). A check that succeeds is
  remembered for the life of the process. A check that fails, times out, or is cancelled is not
  remembered, so the next call runs it again. Concurrent calls that find no remembered success
  may each run the check. On Windows an npm shim's check starts Node, which can take hundreds
  of milliseconds; that cost is paid by the call, not by the list. What was found holds until
  the server restarts.
- "Not found", "found but its check failed" and "found behind a launcher Proxenos cannot follow"
  are three different answers. Calling an installed CLI missing sends its user looking in the
  wrong place.

What this cannot do: the list can name a CLI that has not been version-checked. The first call
to that provider pays for the check and can still learn that it failed. A failed check is not
remembered, so later calls run it again until one succeeds. A call's deadline and cancellation
are checked after native spawn returns, so if the operating system does not return from spawn
the call can stay pending past its deadline and past the probe's ten-second cap.
[ADR 008](adr/008-the-deadline-starts-after-spawn-returns.md) accepts this limit for delegations,
probes and git snapshots. Usage reads and doctor's handshake do not wait for spawn.

When no stop reason has been recorded, supervision attributes a probe error to the effective
launch deadline if `Instant::now() >= launch.deadline` when it observes the error. A pipe or reap
error observed after a normal probe exit uses the deadline's classification if cleanup has
crossed that deadline. An error observed just before the deadline is a `launch` failure.

Why: one registration for each client instead of seven or eight, and nothing to repair when a CLI
is installed or removed. A crash now takes every provider's tools with it for that session, which
the per-provider processes of claude-delegator avoided; a panic in one call is therefore caught
and turned into that call's error (see D4).

### D2. The tool surface uses Proxenos's own names

Each provider has two tools, `<provider>` to start a delegation and `<provider>-reply` to continue
one. Three tools are shared: `await` and `cancel` (D17), and `usage` (D9). Parameters are in snake_case:

| Parameter | Meaning |
|---|---|
| `prompt` | The task. |
| `expert` | An optional role name on a start, one of `code_reviewer`, `debugger` or `claim_verifier`. A reply may omit it or repeat the remembered role (D19). The embedded role text gives advice and grants no permissions (D15). |
| `mode` | `advisory` or `implementation`. It adds a sentence of instruction. It is advice to the provider, never a permission. |
| `instructions` | Free text from the caller, added after the `mode` sentence and any role text, before the task. |
| `access` | `full` or `read-only`. What `read-only` enforces differs by provider and is stated in each tool's schema. |
| `cwd`, `model`, `effort`, `timeout_ms`, `memory_limit_bytes` | As named. Which of `cwd`, `model` and `effort` a provider accepts differs. `memory_limit_bytes` is optional, with no limit by default (D18). |
| `thread_id` | On a reply: the session to continue. The reply inherits the settings of its start (D19). |
| `wait` | `true` by default. With `false`, a call that starts a background delegation returns its handle after preflight (D17). |
| `coordination` | Optional progress reporting through Iris (D16). |

The answer is a JSON object sent as the text of the result, because MCP clients show a model the
text; whether any of them also shows structured content has not been measured (section 5). It
carries a schema version from the first release, a top-level `failure` field (`null` on success,
otherwise `{"kind", "message", "reset_at"?, "source": "observed" | "reported"}`), and it keeps
three kinds of statement apart:

- **What Proxenos observed**: the state (finished, failed, cancelled, still running), a failure of
  a kind it can see for itself (`not_found`, `unsupported_launcher` on Windows, `launch`, `busy`,
  `timeout`, `cancellation`, `memory_limit`, `abnormal_exit`, `invalid_request`, `depth_limit`,
  `capture`, or `unknown`), the provider, the settings requested and the settings actually passed,
  the access mechanism Proxenos selected, the duration (plus `observed.queued_ms` when a
  provider's runs are serialised per host, recording milliseconds spent waiting for the per-host
  lock after discovery, including when timed out or cancelled while queued; omitted for other
  providers and for calls rejected before queuing; a call that times out or is cancelled while
  queued also gets `observed.queue_holder`, this server's last observation of the lock holder or
  `null`, and `observed.queue_waiting_here`, the other calls in this server still waiting), the exit status, how much output there was
  and when the last of it arrived, memory and CPU with the way they were measured (D18), and,
  where it could look, the commit before and after and the changed and untracked paths it saw,
  also after a timeout.
- **What the provider reported**: the `thread_id`, the content, and where it says so the model it
  ran and the tokens it used. An interrupted Grok attempt can also return the UUID Proxenos chose
  for a start or the caller supplied for a reply as `reported.thread_id`. The failure message
  identifies its source and `not_claimed` records that Proxenos makes no claim that the interrupted
  turn is in the session history (D5).
- **What is not claimed**: that `advisory` or a role was obeyed, which instruction files the CLI
  loaded, or what a review concluded. Snapshots of git cannot establish who changed a path, and
  do not show every edit made during the run.

`observed.requested.expert` records the role value supplied by the caller when present.
`observed.passed.expert` records the role name when Proxenos sends its text to the provider,
including on replies that resend guidance (D19).

A delegation failure has a kind: `not_found`, `unsupported_launcher` (on Windows), `launch`, `busy`,
`timeout`, `cancellation`, `memory_limit`, `abnormal_exit`, `invalid_request`, `depth_limit`,
`capture`, `authentication`, `refusal`, `quota`, or `unknown`. Busy is Proxenos's own answer to
a delegation above its server concurrency limit (D17); a refusal is the provider's. When a call
is admitted and waits in the per-host Antigravity lock queue past its own `timeout_ms` deadline
(D5), it fails with observed `timeout` rather than `busy`, with a diagnostic noting it waited for
another `agy` run on this host, and never starts an `agy` turn (a cold `agy --version` discovery
probe still runs before lock acquisition). Authentication, refusal and quota
are read from what the provider printed, so they are a classification and not an observation.
Quota carries the reset time when the provider gives one. A CLI that exits with success without
having run a turn is a failure.

After a successful delegation, `observed.session_save_failure` can report an issue saving the
session settings (D19). This field also allows `durability_unconfirmed` on Unix.

A client should read the top-level `failure` to determine whether and why a delegation failed;
`observed` and `reported` are for diagnosis. The same rule applies to results delivered by `await`
for `wait: false` calls, and a panicked background task yields a top-level `failure` with kind
`unknown` and source `observed`. Only a tool result carries the full D2 envelope. At the MCP error
boundary, a panicked foreground delegation returns JSON-RPC `-32603` with the
`{"schema_version": 1, "failure": {"kind": "unknown", "message", "source": "observed"}}` summary
in `error.data`, while other protocol-level errors carry no D2 summary.

When `await` reports `expired`, the `result` field is absent. If the tombstone is still retained,
`tombstone.failure_kind` is the kind from the original top-level `failure`, or `null` if the
delegation succeeded. `tombstone.failure_reason` is a code from a closed set naming
what the provider adapter read to classify that failure: `content_filter`, `cyber_policy`,
`bio_policy`, `turn_failed`, `error_without_turn_end` or `stderr`. It is `null` when the
delegation succeeded, when Proxenos observed the failure itself, or when the adapter records no
reason; today only Codex records one. The tombstone keeps no provider text.
`tombstone.thread_id` is copied from the original `reported.thread_id`.

| Priority | Condition | Top-level `failure` | `source` |
|---|---|---|---|
| 1 | `observed.failure` prevents or interrupts the turn (`not_found`, `unsupported_launcher` on Windows, `launch`, `busy`, `invalid_request`, `depth_limit`, `timeout`, `cancellation`, `memory_limit`, or `capture`) | `observed.failure` | `"observed"` |
| 2 | Otherwise, `reported.failure` is present (including when `observed.failure` is `abnormal_exit`) | `reported.failure` (with fixed `message` when `kind` is `authentication`) | `"reported"` |
| 3 | Otherwise, `observed.failure` is present (`abnormal_exit` or any remaining kind) | `observed.failure` | `"observed"` |
| 4 | Otherwise (`observed.state` is `"finished"`) | `null` | — |

Before any envelope is serialized (and before `reported.failure.message` is excerpted or archived
to `observed.failure_file`), a shared all-or-nothing redaction pass (`envelope::redact`) runs
centrally over `Report` (after `diagnostic_excerpt` inspects failed version-probe diagnostics before
their 2 KiB truncation. The detector also applies to `observed.failure.message`,
`observed.session_save_failure`, and zero-exit version-probe excerpts as single fields):

- When `reported.failure.kind` is `authentication`, both `reported.failure.message` and top-level
  `failure.message` (when `source` is `"reported"`) become the fixed sentence `"The provider
  reported that it is not signed in."`, any `reset_at` is removed, `reported.content` is omitted
  (whenever a provider reports `reported.failure` across the six adapters, including Antigravity
  `ERROR` records and `authentication`, it does not populate `reported.content`), the raw stderr
  fallback into `reported.diagnostic` is skipped, and `reported.diagnostic` becomes the unified
  provider-neutral sentence `"The provider CLI is not signed in. Its sign-in output was omitted
  because it can contain one-time login URLs or codes."` (replacing Antigravity's earlier
  provider-specific sign-in diagnostic). An Antigravity turn whose own log records the SSH file
  token store gets one more fixed sentence after it, described under the Antigravity turn below. By contrast, when a provider reports a completed turn
  without `reported.failure` (for example Antigravity `status == "SUCCESS"` with a non-empty
  `response`) and supervision later records an observed failure such as `abnormal_exit` or
  `timeout`, the final envelope has `observed.state == "failed"` with `reported.content` (and any
  `observed.content_file`) intact.
- Otherwise, `redact_report` makes one all-or-nothing taint decision per `Report`. A `Report` is
  tainted if **any** of the following holds:
  - the linear-time heuristic detector matches anywhere in `reported.failure.message` (cue
    required), anywhere in a text-derived `reported.failure.reset_at` (`no-cue mode`), or anywhere
    in the full captured `reported.diagnostic` source in its raw or plain-text form (cue
    required). Both checks run before the 2 KiB excerpt. Discovery marks prechecked probe
    excerpts `diagnostic_scanned` so cut identifiers are never rescanned at finalization; or
  - `from_truncated_capture` is `true` — set by delegation whenever `stdout` or `stderr` was cut at
    the 4 MiB capture limit (`total > captured`) and the turn failed (`finished.code != Some(0)`
    without `report.accept_nonzero_exit`, `!report.completed`, or `report.failure.is_some()`) — or
    a failed version-probe stream was truncated at the capture limit. A turn whose adapter
    accepted a non-zero exit is not covered by this flag, so that adapter must leave a truncated
    stream out of `reported.diagnostic`; the Copilot late exit does.
  Detector rules:
  - `http://` and `https://` URLs (including non-whitespace non-ASCII characters in the URL body,
    terminating at any Unicode whitespace) whose path or query contains `auth`, `login`, `oauth`,
    `device`, `token`, `code`, `session`, or `verify` (case-insensitive), or that carry any query
    string;
  - device-code shapes (`XXXX-XXXX` 4-4 uppercase alphanumeric groups and 6–9 character uppercase
    alphanumeric codes) when `code` or `enter` appears within one short paragraph (up to 160 bytes
    before or after, across line breaks and sentence punctuation, stopping at blank lines), or
    without requiring a cue (`no-cue mode`) in text-derived `reported.failure.reset_at`;
  - well-known secret prefixes (`sk-`, `sk-ant-`, `ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_`,
    `github_pat_`, `xai-`, `AIza`) and `Bearer <token>` (including any opaque token of 16 or more
    characters regardless of case).
- When a `Report` is tainted:
  - `reported.failure.message` (and top-level `failure.message` when `source` is `"reported"`)
    becomes the fixed sentence `"The provider's failure text was withheld because it may contain
    sign-in material; run the CLI directly to see it."`;
  - `reported.diagnostic` (when present) becomes `"The provider CLI's diagnostic output was
    withheld because it may contain sign-in material; run the CLI directly to see it."`;
  - `reported.failure.reset_at` (and top-level `failure.reset_at`) is removed when it was derived
    from provider free text (such as `"resets at ..."` or `"try again at ..."` suffixes); Codex
    keeps a structured `error.resets_at` only when it passes a shape check, which is not a calendar
    validation: a JSON number or an all-digit string of 10 to 40 digits, read as an epoch (six to
    nine digits have the shape of a numeric device code), or a string of at most 40 bytes shaped as
    an RFC 3339 datetime `YYYY-MM-DDTHH:MM:SS[.fraction](Z|±HH:MM)`, whose month is checked as 1–12,
    day as 1–31, hour as 0–23, minute as 0–59 and second as 0–60. An impossible date such as
    February 31 passes that check (invalid `error.resets_at` values are dropped
    unconditionally at parse time so token-like strings never survive even in untainted reports);
  - `failure.kind`, `reported.thread_id`, `reported.model`, `reported.usage`,
    `reported.session_cost_usd`, and all `observed` metadata are kept;
  - `observed.redacted` becomes `true` (when any failure or diagnostic field was withheld);
  - because the decision runs before excerpting and archiving, `observed.failure_file` is written
    from the post-decision failure text (so tainted failures stay within the 16 KiB inline excerpt
    and never write secret-bearing text to disk).
- Outside `Report`, single-field decisions apply the same heuristic detector (`cue required`):
  - if `observed.failure.message` matches, the whole field becomes `"Failure details were withheld
    because they matched a sign-in or secret pattern; check the configuration and environment
    directly."` (affecting both `observed.failure.message` and top-level `failure.message` when
    `source` is `"observed"`) and `observed.redacted` becomes `true`. Failure messages already
    checked by discovery retain that redaction decision so a truncated identifier is never
    rescanned as a device code;
  - if `observed.session_save_failure.message` matches, both the envelope message and the message
    in the stderr diagnostic become `"Session-save failure details were withheld because they may
    contain sign-in or secret material; inspect the state directory directly."` and
    `observed.redacted` becomes `true`;
  - if the selected zero-exit version-probe stream was truncated at the capture limit or the
    detector matches the raw, CSI-stripped, or plain-text stream, the version excerpt becomes
    `"Provider version output was withheld because it may contain sign-in material; run the CLI
    directly to see it."`. This applies to versions shown by `doctor` and to the excerpt in an
    identity failure message.
- Clean diagnostics and zero-exit version excerpts drop CSI and OSC in ESC or UTF-8 C1 form.
  They drop control characters except newlines and tabs before the UTF-8-safe 2 KiB cut.
  OSC ends at BEL or ST (`ESC \` or U+009C) and consumes the remaining text if unterminated.
  An incomplete CSI loses its control character and keeps printable text. Formatting removal
  leaves `observed.redacted` false. Clean failure messages, text-derived `reset_at`, and
  `>16 KiB` failure archives (`observed.failure_file`) retain their original text.

What this cannot do: detection is still a heuristic filter, not a guarantee:
- undetected token formats, login URLs without query strings or the listed path words, wrapped or
  encoded secrets, and sign-in prompts outside these patterns pass through whole and verbatim;
- a truncated failed capture (`total > captured`) loses its failure and diagnostic text
  conservatively even when no sign-in material was present, and conservative detector hits (such
  as `"error code EACCES"`, code-like tokens near `"code"` or `"enter"`, or non-auth URLs with
  query strings) withhold the entire affected failure/diagnostic field;
- `reported.content` when populated without `reported.failure` (on finished turns, as well as on
  turns that fail later in observed supervision such as `abnormal_exit` or `timeout`, plus any
  `observed.content_file` archive) is not inspected or withheld;
- `doctor` runs the same heuristic detector on version-probe output when a provider exits 0, so
  unknown sign-in prompts outside those patterns still pass through verbatim;
- provider output files on disk (including logs or session files written by the provider CLI itself,
  as well as `observed.content_file` for successful provider-reported turns) remain untouched.

A long answer is returned as an excerpt with the path of a file that holds what was captured, up
to the capture limit. That file is kept apart from the child's temporary files, which D6 removes
once the child is reaped. How long it is kept, where, and who may read it are not decided. A
client that cannot read the path, from inside a sandbox for example, has the excerpt and nothing
more. Voters of vote 6 raised both limits.

The version field was a provisional choice of vote 4, and vote 6 backed it: eight of nine
positions are for it, and one is for additive change without a version. The file for a long answer
is still provisional. Claude (Fable 5.2, max) chose it in vote 4; over votes 4 and 6 six of nine
positions are for it, one of them only if D2 defines a retention that is secure and stable, which
it does not do yet. Two would have the rest read in pages, and one would keep the file only if a
tool of Proxenos can read it back.

In step 3 the server sends schema version 1. Each attempt records its process status, elapsed
time, deadline, last output, total and captured byte counts, including the private CLI output
file. In `observed.attempts`, `stdout_bytes` and `stderr_bytes` count all bytes drained from the
pipes. `stdout_captured` and `stderr_captured` count the bytes retained, including any boundary
fragments skipped by the parser. `stdout_elided_bytes` and `stderr_elided_bytes` give the
difference. `stdout_middle_elided` and `stderr_middle_elided` are true when the respective count
is nonzero (D6). The request's timeout covers discovery, workspace inspection and both attempts
of a retry.
Version probes have a ten-second cap (D1) and git commands two seconds each. Their cleanup
budgets also apply, so the response can arrive later. Each limit is fixed before the launch,
but the wait for it starts only after native spawn returns, so a stalled spawn lengthens it
([ADR 008](adr/008-the-deadline-starts-after-spawn-returns.md)). A cancelled MCP request has no response.
A connection whose input ends can still receive the cancellation result during the drain
described in D4.

The supervisor keeps up to 4 MiB from each delegation stream (D6) and reads the first 4 MiB of
the Codex final-message file. An elision can still hide completion evidence. If stdout was elided
and a zero-exit call has neither enough evidence to confirm a turn nor a recognized provider
failure, the result reports an observed `capture` failure. Answers and provider-controlled failure
messages longer than 16 KiB have a UTF-8 excerpt and an archive path. On a version-probe failure,
`observed` includes the executable and exit status, and `reported.diagnostic` carries the
captured CLI text subject to D2 redaction. This step keeps the eight most recent long answers per
server, up to 4 MiB apiece, in a separate temporary directory.
An orderly exit removes its files where permitted. An abrupt exit or a denied deletion can leave
them behind. Unix directories use mode 0700 and answer files 0600. Windows inherits the user's
temporary directory permissions. A caller inside another sandbox may only be able to read the
excerpt. This is the current implementation, pending a durable retention decision.

Git observations use a private configuration with the worktree, index, object database, effective
`core.ignoreCase` boolean (queried from the delegation's working directory so the same repository
is inspected even when `core.worktree` points elsewhere), and, when present, a bounded copy of the
repository's `info/exclude` (under `--git-common-dir`, so from the common directory in a linked
worktree without dereferencing symlinks on `info` or `info/exclude`: `info` is opened without
following links or reparse points and `exclude` is opened relative to that held directory handle
via `openat` on Unix and `NtCreateFile` with `RootDirectory` on Windows, accepting a regular
non-symlink, non-reparse-point directory and file only, up to 256 KiB; ancestor directories above
`info` are not pinned atomically). This avoids executing repository-configured filters and hooks
while honouring worktree `.gitignore` files and `info/exclude` with Git's normal precedence and
case folding. The two samples can still differ from the user's own status, including configured
filters, configured `core.excludesFile` entries (while Git's default XDG ignore path still applies
when present), and submodule changes. Paths are relative to the worktree root. If Git is
unavailable, the directory is outside a worktree, `core.ignoreCase` is invalid, an existing `info`
directory or `info/exclude` is a symlink (including a dangling link), a Windows reparse point, or
another non-regular entry, `info/exclude` exceeds 256 KiB or cannot be read, or a bounded, UTF-8
listing cannot be obtained, that sample is absent. The server searches `PATH` for Git once, on a
blocking worker. Each delegation waits for the search for up to two seconds, within its call
deadline, and stops waiting on cancellation. It uses that result for both snapshots. Preparing the
private Git directory and copying `info/exclude` likewise runs on a blocking worker whose wait is
capped at two seconds (within the call deadline on the pre-turn sample) and stops on cancellation.
A stalled filesystem lookup or view-setup worker can outlive the caller (and when temporary scratch
lives inside the worktree, an outliving view directory can appear as untracked in a later snapshot
until that worker finishes and cleans up its lease). The worker remains tracked until it finishes
or the server reaches D4's shutdown limit.

The same object as MCP structured content is left out until it has been measured on the six
clients: sent twice, a long answer could cost its reader twice.

Why: `workspace-write`, the old name for the default, meant full unattended access and said
otherwise. The registration had to be renamed anyway, so the names change once. The result was
`{thread_id, content}` and could not say why a delegation failed; a provider at its quota answered
only that the turn had failed.

### D3. Tokio, and a supervisor that owns each child

Every delegation has a deadline and a cancellation token. A separate task owns the child process,
its pipes and its temporary files. A background delegation (D17) therefore outlives the request
that started it, and is still stopped and reaped on its deadline, on `cancel`, or when the client
closes the connection, within D6's limits. A delegation whose native spawn stalls is stopped only
once spawn returns ([ADR 008](adr/008-the-deadline-starts-after-spawn-returns.md)).

### D4. MCP through `rmcp`, pinned and kept behind one module

The MCP revision of 2026-07-28 removed the `initialize` handshake: each request now carries its
protocol version, and a server must answer `server/discover`. Clients of the earlier revisions
still open with `initialize`. Proxenos serves both. Until `initialize` succeeds or a request with
complete inline metadata naming a supported version selects the lifecycle, a decoded notification
is dropped and the server keeps waiting, and a decoded response or error ends serving with a
failure. A `ping` or a `server/discover` answered in that window leaves it open, and input that
ends in it is a clean exit. Since `rmcp` 3.12.1, a newline-terminated line over 16 MiB is not
decoded as a normal frame: when `rmcp` can identify a request (an ID and a complete method) from
its first 8 KiB, it answers with an Invalid Request error by ID and serving continues; since
`rmcp` 3.13.0, when `rmcp` identifies a response (`result` or `error` and a top-level ID,
including an ID after the discarded payload), it surfaces an internal error for that ID, which
ends serving in the pre-lifecycle window just like an in-bounds response and is ignored once a
lifecycle is active because Proxenos sends no requests to the client; any other oversized line is
skipped and serving continues. `tools/list` serves a single unpaginated page and refuses any
pagination `cursor` with Invalid Params.

It uses the official Rust SDK, `rmcp`, pinned to an exact version and reached only through the
`mcp` module, so that it can be replaced without touching the providers. No `rmcp` type leaves
that module, and the tests of the protocol send raw frames to the compiled binary, so they hold
for whatever is behind it.

This choice is provisional. In vote 4 one of the two reviewers argued for an owned module of about
three hundred lines instead of 65 crates with four gaps to patch; the owner kept `rmcp` for now.

Measured on 2026-11-24 with a throwaway server on Linux, `rmcp` 3.11.0, features `server` and
`transport-io`, 190 scripted checks with hand-written frames:

- One process served `initialize` clients (2024-11-05 to 2025-11-25) and clients of 2026-07-28,
  with a tool list built at run time and schemas passed through unchanged.
- An unsupported version got the error the specification asks for in the new lifecycle, and the
  newest supported version in the old one.
- 65 crates, none of which needs a C compiler. A stripped release binary of that server was 3.4 MB.

What the `mcp` module has to do itself, because the library does not:

- **End of input.** Proxenos reads ahead on standard input and signals running calls as soon as
  it sees the input end. Up to 16 chunks of at most 64 KiB each can wait in the input queue.
  When rmcp falls further behind, the reader waits for space before reading again. Only that
  backpressure delays its observation of the end of input.
- **Read and write failures.** The library ends quietly when it cannot read or write. Proxenos
  takes the library's answers from it frame by frame as they are written, and writes them to
  standard output itself, so that a failure in either direction stops serving and ends it with
  exit status 1 and the first reason recorded. Exit status 0 means the client closed the
  connection. On failure Proxenos stops forwarding bytes into the library. If the library
  dispatches a buffered tool call after the halt, the handler returns an internal error without
  invoking the tool. A failed connection may be unable to deliver that error.
- **A client that does not read.** Up to 64 MiB of output can wait for the client, including the
  frame being collected and the frame being written. The collector passes complete frames to the
  writer in order. Crossing the limit or reaching the end of the library's output partway through
  a frame fails the connection. After a failure, serving can end even if standard output is blocked.
- **Cancellation.** The library signals a token and does not stop the handler. Every handler
  waits on that token.
- **Panics.** A handler that panics is never answered. Proxenos catches the panic and answers
  with an error.
- **Identity.** The server name, version and `icons` are set; the default is the library's own.
  The `initialize` result carries icons in `serverInfo.icons`. The `server/discover` result
  carries the same icons in `_meta["io.modelcontextprotocol/serverInfo"].icons`. Both embed
  two compact offline base64 data URIs (~1.2 KiB combined, generated at build time from
  `assets/proxenos.svg` and the 64×64 PNG frame inside `assets/proxenos.ico`): `image/svg+xml`
  (`sizes: ["any"]`) and `image/png` (`sizes: ["64x64"]`). Whether any of the seven clients renders
  these icons has not been measured.
- **Batches.** The revision of 2025-03-26 requires a server to accept JSON-RPC batches, and the
  library refuses them. Proxenos does not offer that revision: a client that asks for it is
  offered 2025-11-25, which it may accept or not.
- **Calls still running when the connection ends.** When rmcp sees the end of its input it gives
  handlers five seconds to finish. A call cancelled by the end of input gets a reply if it
  finishes within that drain. A call that finishes later gets no reply. Proxenos still waits for
  running calls and the workers that reap their children and remove their files. Ten seconds
  after Proxenos sees the end of input, the first failure, or the library stopping, it abandons
  any remaining work and output and exits with a failure. When a failure was already recorded,
  that failure is the one reported.

Known difference from claude-delegator, accepted: a line that is not JSON is ignored instead of
answered with a parse error. Since `rmcp` 3.13.0, a `tools/call` with missing `params` or `name`,
or with explicit `null` for `arguments`, `inputResponses`, or `requestState`, is answered with
Invalid Params (`-32602`), while an omitted `arguments` field still passes an empty object.

Not measured: Windows, macOS, and any real client.

### D5. Six providers, each with the same four seams

The set of providers is closed. Each provider module decides four things and nothing else: its
tool schemas, the command line it builds, how it reads the CLI's output, and how it tells failure
from success. It spawns nothing and speaks no MCP.

Each provider also declares, in one place, what it supports: which settings it takes, what a
reply must repeat, and by what means `read-only` is enforced, if at all. The schemas and the
validation are both derived from that declaration. A provider says a delegation succeeded only on
evidence that a turn completed, not on a plausible answer or a zero exit status.

Proxenos leaves the CLI's MCP configuration in place under every access mode. The CLI's own MCP
policy decides which configured tools are reachable. Proxenos's depth guard applies to nested
Proxenos requests that carry a supported marker. Another delegator applies its own policy.
Section 4 describes these limits and what has been measured.

The interface is fixed only after two providers with unlike reply rules, Codex and Antigravity,
have been built against it. Building both in the first milestone was a provisional choice of vote
4, and vote 6 backed it: eight of nine positions are for both, and one would start with Codex
alone.

Where providers differ, each one's tests assert its own behaviour through the compiled binary.
Antigravity's reply must name a model, for example.

For Codex, a completed turn and a final answer are separate evidence. Codex accepts a thread name
as well as a UUID in the resume position, so Proxenos requires a canonical UUID before dispatch,
including on the automatic missing-final retry. A turn that explicitly
lacks its answer can be asked once for that answer in the same confirmed thread. The server
does not repeat the original task. On explicit resume, Codex CLI 0.172.0 reported cumulative
thread token counts. Proxenos returns the CLI's counters in `reported.usage`.
See the [measured Codex start and resume](../tests/fixtures/codex/README.md#captured-start-and-resume).

For Antigravity, Proxenos invokes `agy --output-format json --disable-slash-commands
--print-timeout <print_ms>ms --log-file <path>` (plus `--conversation <id>` on reply, optional
`--model`, `--dangerously-skip-permissions` under `access: full`, and `--print <guidance>\n\n<prompt>`).
The Antigravity print timer `print_ms` is `budget_ms − 30 s` with a `5 s` floor
(`budget_ms.saturating_sub(30_000).max(5_000)`), recorded in `observed.attempts[].cli_timeout_ms`,
where `budget_ms` is `timeout_ms` on an uncontended call and the remaining deadline budget when
the call waited in the per-host lock queue.
Because `agy` starts that timer after sending the turn, subtracting 30 s leaves room for startup
under the supervisor's deadline so `agy` can emit a resumable timeout result; when `budget_ms`
is below 35 s the 5 s floor shrinks that margin (and at or below 5 s the supervisor's deadline
fires first), and startup slower than 30 s can still exhaust it. Antigravity's print command can direct an unknown ID to a
different conversation. The server requires an exact regular `<id>.db` or `<id>.pb` entry,
checks again after discovery and the initial git snapshot, and compares the ID the CLI reports
before accepting or archiving any response content (returning no content on a mismatch).
These checks cannot make the store lookup atomic with Antigravity's own lookup.
`PROXENOS_AGY_CONVERSATIONS_DIR` takes precedence over `CLAUDE_DELEGATOR_AGY_CONVERSATIONS_DIR`
(kept as intentional migration compatibility; see D13) and the default
`~/.gemini/antigravity-cli/conversations`.

Until concurrent `agy` token-store behaviour is measured across platforms, Proxenos serialises
Antigravity provider turns per user per host via an in-process async mutex and non-blocking
exclusive OS advisory lock polling (`std::fs::File::try_lock`: `flock` on Unix, `LockFileEx` on
Windows, executed via `spawn_blocking` while holding the in-process mutex so async workers never
block and stalled mounts cannot accumulate blocking workers, with 25 ms cancellable async backoff
so timed-out or cancelled waits never strand blocking pool threads) on `<state_dir>/antigravity.lock`.
On Unix, Proxenos opens `<state_dir>` with `O_DIRECTORY | O_NOFOLLOW`, verifies via `fstat` that
it is owned by the current effective UID with mode `0700`, opens `antigravity.lock` relative to
that directory handle via `openat` (`O_RDWR | O_CREAT | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC`, mode
`0600`), and verifies via `fstat` that it is a regular file owned by the current effective UID with
no group or other permission bits (`mode & 0o077 == 0`). On Windows, Proxenos opens `<state_dir>`
without following reparse points and without `FILE_SHARE_DELETE`, verifies it is a real
non-reparse directory, and opens `antigravity.lock` relative to that verified directory handle via
`NtCreateFile` (`FILE_OPEN_IF`, `FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT |
FILE_NON_DIRECTORY_FILE`, without `FILE_SHARE_DELETE`, denying rename or deletion while open),
verifying it is a regular non-reparse file. Placing the lock in `<state_dir>` keeps Proxenos's own
lock inside a directory it owns and verifies rather than creating files inside Antigravity's
`~/.gemini/antigravity-cli/` configuration and credential directory. After discovery (`--version`)
and Git lookup, both foreground (`wait: true`) and background (`wait: false`, after returning its
handle) Antigravity delegations acquire the lock before taking the initial workspace snapshot and
hold it through the provider turn (shared with the launch worker and D6 reaper until the child
leader's exit is confirmed, even if a reap times out, a stop fails, or the call unwinds), D19
session-settings persistence, and the post-run workspace snapshot, releasing it immediately after
the post-run snapshot. The lock guard drops the OS file lock before releasing the
in-process mutex. A queued call waits within its own `timeout_ms` deadline and obeys cancellation
(`cancel`, request cancellation, or connection close): if the deadline expires or cancellation
arrives while queued, Proxenos records `observed.queued_ms` and fails with observed `timeout` or
`cancellation` without starting an `agy` turn. Its diagnostic names the wait for another `agy` run
on this host and says how long the call waited (#211). The last sentence names the stage the call
was queued at, as recorded by the wait itself (#229). From the moment a call resolves a durable
state directory and starts opening the lock file, it says that the Proxenos servers using the
same state directory share the lock, whichever client each serves. Any earlier stop (queued
behind another call in this server, or before the wait began) says only that the call had not
reached any lock shared with other servers, with or without a durable state directory. It then
says what this server last observed of the queue (#211). A call that takes the file lock writes a
holder record, `<state_dir>/antigravity.holder`, as one JSON line (`pid`, the server's `client`,
`since_unix_ms`), opened with the same private-directory and private-file checks as
`antigravity.lock`, and refused when its link count is not one at open, so an existing hard
link never makes the write truncate another file (a link a same-user process adds between that
check and the write is not detected). It writes inside the same guarded blocking probe that took the lock and while
it holds the lock, so the record adds no blocking worker and a later holder's record is never
overwritten by an earlier one. A call polling the file lock rereads the record in that probe when
it first finds the lock taken and about once a second after that; a lock error returns before the
record is touched. A call that takes the lock records itself in the server before writing the file
and leaves the waiting count. With no durable state directory, or for a call queued behind another
call in this server, the observation is the latest this server made: its own call taking the
lock, or the record read by the call ahead of it while that call waited for the file lock. The
failure gains one sentence naming the observed process, its client and how long ago it took the
lock, or saying that no holder was recorded, and, when there are any, the number of other calls in
this server still waiting; `observed.queue_holder` and `observed.queue_waiting_here` carry the same
facts. A record that cannot be opened, read or parsed, or is longer than 4096 bytes, counts as no
record and never changes the call's outcome. If `<state_dir>` is unconfigured (missing, relative, or `..` state environment
variables), Proxenos logs a diagnostic to standard error and serialises Antigravity within the
running server process only; if `<state_dir>` or `<state_dir>/antigravity.lock` is unsafe or
obstructed (wrong mode or owner, symlink, reparse point, special file, or directory), Proxenos
logs the OS error to standard error and fails closed with `launch` and a fixed, path-free client
diagnostic without starting an `agy` turn. Antigravity (`agy` 1.5.21 measured on macOS) chooses
its OAuth token store per process from `SSH_*` variables in its environment (file store when
`SSH_*` is set; OS keyring with file fallback on exit status 36 otherwise); Proxenos forwards the
caller's environment including `SSH_*` unchanged and never rewrites `SSH_*` without a measured
reason and an ADR.

What this cannot do: this advisory lock coordinates only `agy` turns started by Proxenos
processes sharing the same `<state_dir>`. Cross-process `try_lock` polling with 25 ms backoff is
not FIFO: a newly arriving Proxenos process can acquire the lock ahead of an older waiting
process. Cold `agy --version` discovery probes run before lock
acquisition and can overlap a running turn. The lock has no effect on `agy` processes that
Proxenos did not start (such as an interactive `agy` session or another tool), so the per-host
rule (at most one delegated `agy` run per host) still applies to external `agy` runs. Processes
with different `<state_dir>` configurations (such as differing `XDG_STATE_HOME` values on Linux,
or an unconfigured state directory) do not share the lock file. On Unix, a same-user process can
still rename or unlink `<state_dir>` or `<state_dir>/antigravity.lock`, which can split callers
across two inodes; on Windows, directory privacy depends on `<state_dir>`'s ACL and delete
sharing is denied only while handles remain open. If the holding Proxenos process itself dies or
exits at D4's shutdown bound while a Unix child could not be signalled or reaped, the OS closes
its file descriptor and releases the advisory lock even if a surviving `agy` child or descendant
is still running. Forwarding `SSH_*` unchanged means an `agy` process started by Proxenos under
an SSH session uses the file store while a local non-SSH seat uses the keyring until fallback;
Proxenos does not unify or inspect Antigravity's token stores. The holder record is advice, not
proof: the OS releases the lock of a holder that died, but its record stays until the next holder
overwrites it; a write that fails before truncating leaves the previous holder's record in place, and one that
fails after it leaves an empty or partial record, which reads as no record; nothing checks that
the recorded process is alive, and its PID may have been reused. Record I/O runs in the lock's own
blocking probe, so a state directory that stalls delays the record and the lock alike. The age is
wall-clock time, so a clock step between the write and the read skews it. The waiting count covers
only this server: calls queued in other servers on the host are not counted, and no tool reports
the queue before a call gives up.

For Claude Code, Proxenos runs `claude --print --output-format json --disable-slash-commands`
with `--permission-mode plan --setting-sources user` for `read-only`, `--permission-mode
bypassPermissions` for `full` (because `acceptEdits` leaves non-allowlisted shell commands denied
in non-interactive print mode), `--append-system-prompt` on starts, `--resume <uuid>` on replies
(never `--continue`), optional `--model` and `--effort` (`low`, `medium`, `high`, `xhigh`, `max`),
and `-- <prompt>`. Under `read-only`, because `--setting-sources user` omits project and local
settings files, Proxenos reads `.claude/settings.json` and `.claude/settings.local.json` in `cwd`
as untrusted data (regular files only, capped at 64 KiB each, at most 128 `permissions.deny` string
entries of at most 512 bytes each, rejecting control characters including NUL and entries starting
with `-`, and failing closed with `invalid_request` if a file is unreadable, non-regular,
oversized, or malformed) and forwards those deny rules as repeated `--disallowedTools <rule>`
arguments. Because `--resume` accepts session titles as well as UUIDs, Proxenos requires a
canonical UUID before dispatch and confirms the returned `session_id` before accepting response
content, model, usage, or cost. Because Claude Code retains the initial `--append-system-prompt`
across `--resume`, `fixed_instructions` is `true` and Proxenos refuses mode or instructions changes
on a reply. Because Claude Code's documentation states `claude --resume` retains the session's
model when `--model` is omitted, `reply_model` is `false` (D19 reapplies an explicit start model
and passes no `--model` on a model-less start). With `--print`, Claude Code skips workspace trust;
without `--setting-sources user`, project `.claude/settings.json` and `.claude/settings.local.json`
`SessionStart` hooks and `.mcp.json` servers execute even under `--permission-mode plan`. Passing
`--setting-sources user` under `read-only` excludes project and local settings sources (including
project and local sandbox settings), does not create an OS sandbox, and does not prevent user or
managed settings, hooks, or permission allow-lists from interacting with plan mode (and under
`full`, project settings still load). Both non-claims are stated in `not_claimed`—that project settings in the working directory
(hooks, env, MCP servers) were withheld (with `--print` Claude Code skips workspace trust), plus
under `read-only` only that plan mode enforced an OS sandbox, applied project or local sandbox
settings, or prevented user and managed settings or permission allow-lists from interacting with
it—and in the tool schema.
Self-delegation is stopped by D1 (a client never sees its own provider tools), and recursive
delegation by the D13 depth guard, as far as the guard's variables reach the nested server: for every provider turn and discovery
`--version` probe, Proxenos sets `PROXENOS_DEPTH=1` and the six supported providers' legacy
`CLAUDE_DELEGATOR_*_DEPTH=1` variables, strips `CLAUDECODE`, `IRIS_EXECUTION`, and `CODEX_DELEGATOR_CODEX_BIN`
case-insensitively from those children, and refuses before discovery when any of the seven depth
variables has a present, non-empty value other than `"0"` (unset, `""`, and `"0"` are treated as
depth 0 and allowed; any other value, including `"yes"`, `"00"`, whitespace, or non-UTF-8 bytes,
fails closed as `depth_limit`). A provider with full access can still invoke another CLI directly
or clear environment variables. The JSON result object is mapped into `reported` (`thread_id`, `content`,
single-entry `modelUsage` model, allowlisted `usage` token counters, and `session_cost_usd` from
`total_cost_usd`, which is cumulative for the session rather than per-turn). `is_error: true`
(emitted even alongside `subtype: "success"` on API and login errors), non-`"success"` subtypes
(preferring the `errors` array, falling back to `result` only when `is_error: true` and otherwise
classifying from `stderr` or reporting `unknown` with the subtype so agent draft text in `result`
cannot set failure kind or `reset_at`), empty results, and zero-turn exits (`num_turns: 0`, such as
local slash commands) are reported as failures.

Measured on 2026-11-26 on Linux x86_64 against Claude Code `2.1.332`:
- Live model captures (4 turns with `--model haiku` and `--permission-mode plan` in empty `/tmp`
  directories; all four reported `claude-sonnet-5-5` in `modelUsage`): start and resume JSON shape
  and cumulative session `total_cost_usd` / `modelUsage` (`captured-start-ok.stdout.json`,
  `captured-resume-ok.stdout.json`), and persistence of `--append-system-prompt` across `--resume`
  without re-passing it (`captured-canary-start.stdout.json`, `captured-canary-resume.stdout.json`,
  returning the codeword `ZEBRA-41`).
- Zero-model CLI measurements: `is_error: true` with `subtype: "success"` on unknown model and
  unauthenticated `--bare` (`captured-unknown-model.stdout.json`, `captured-unknown-model.stderr.txt`,
  `captured-not-logged-in.stdout.json`), unknown `--resume` UUID and session-title lookup
  (`captured-bogus-resume.stderr.txt`), `num_turns: 0` local slash command exit
  (`captured-local-command.stdout.json`) and `--disable-slash-commands` blocking `/cost` execution,
  `--effort` valid values (`low`, `medium`, `high`, `xhigh`, `max`), project
  `.claude/settings.json` / `.claude/settings.local.json` `SessionStart` hooks plus `.mcp.json`
  executing under default settings in `--permission-mode plan` but not under `--setting-sources user`,
  and `--disallowedTools` accepted with `--print` and `--setting-sources user` (repeated
  `--disallowedTools` flags unioning and removing denied tool names from the `stream-json --verbose`
  init tool list, including right before `-- <prompt>`).
- Documented only (not live-measured): model persistence across `--resume` when `--model` is
  omitted, `--effort` effect on live turns, `--disable-slash-commands` on non-canary tool turns,
  path-scoped `--disallowedTools` rule enforcement (e.g. `Read(./.env)`) on a live tool call,
  `--permission-mode bypassPermissions` vs `acceptEdits` tool approval behavior, `error_max_turns` /
  `error_during_execution` / `permission_denials` JSON payloads (synthetic fixtures), managed
  settings and `CLAUDE.md` behavior under `--setting-sources user`, and Windows/macOS execution.

Measured on 2026-11-26 with `agy` 1.5.18 on macOS `x86_64` while logged out:
`agy --output-format json --disable-slash-commands --print ...` exits with code 1 after about
60 s, writes an OAuth prompt (`"Authentication required. Please visit the URL to log in:"` plus
URL) to standard error, and writes a single JSON object to standard output with fields
`conversation_id` (`""`), `status` (`"ERROR"`), `response` (`""`), `error`
(`"authentication failed or timed out"`), `duration_seconds` (`0` despite the ~60 s wait),
`num_turns`, `usage` (`input_tokens`, `output_tokens`, `thinking_tokens`, `cache_read_tokens`,
`total_tokens`), and `finished_reason` (`"error"`).

On 2026-11-26, a Linux `x86_64` run of `agy` 1.5.18 with `gemini-4-hydrogen-xhigh` and
`--print-timeout 180s` exited 0 with empty stderr. Its JSON result carried `status: "SUCCESS"`,
a conversation ID and the response including its trailing newline. A run with `--print-timeout 1s`
exited 3. Its JSON result carried `status: "ERROR"`, a conversation ID, an empty response and
`finished_reason: "print_timeout"`. Stderr included `DEADLINE_EXCEEDED` and `reason: "print_timeout"`.
See the [Antigravity fixtures](../tests/fixtures/antigravity/README.md) for the raw captures.

When an Antigravity turn fails with `authentication` and the CLI's own `--log-file` holds a
glog record from `composite_token_storage.go` (level, date, time, PID and `file.go:line`, then
`] `) whose message is exactly `Using file-based token storage because SSH session detected`, the
fixed D2 diagnostic gains one fixed sentence: agy detected an SSH session and keeps its sign-in
in a file store separate from the OS keyring, so a sign-in made outside SSH may not apply. The
sentence is static text; no log, token file or provider output is copied into it. agy 1.5.25
wrote that record on macOS when `SSH_*` variables were set, measured on 2026-12-06 with
`agy --log-file <path> models`, which needs no model call. Linux, Windows and `--print` turns
were not measured.

What this cannot do: Proxenos reads no token file, so it cannot tell whether the file store is
empty, expired or held by another account (#116). The log file is read only when `agy` exits on
its own, and only its first 4 MiB; a turn stopped by a deadline, a cancel or the memory limit, or
a record past that cap, gets the plain diagnostic. An agy version that words or places the
record differently gets the plain diagnostic too.

For a failed Antigravity turn, a classified top-level JSON `error` takes precedence. Standard
error can establish an authentication failure when that field is absent, blank or unclassified
and a line starts with the exact `agy` sign-in prompt above. If neither source classifies the failure
and `finished_reason` is `"print_timeout"`, Proxenos reports `timeout`, preserving the observed exit
and the conversation ID when the usual checks allow it. The timeout message uses a non-blank JSON
`error` when present and a fixed message otherwise. If the JSON error, sign-in prompt and timeout
reason are absent, Proxenos reads other failure kinds from standard error. It never classifies
agent-authored `response` text, and every Antigravity
record whose reported status is not `"SUCCESS"` (including `authentication`) or whose `response` is
empty omits `reported.content` (matching the other five providers' handling of provider-reported
failures; an Antigravity `SUCCESS` record paired with an observed non-zero exit or timeout still
retains `reported.content`). On a non-zero exit or incomplete turn, captured standard error
is inspected before truncating up to 2 KiB into `reported.diagnostic` (omitted when the turn
classifies as `authentication`, or when a complete stderr holds nothing but lines the provider
declares it prints whatever the outcome, such as Codex's `Reading additional input from
stdin...` on every start without a terminal; a cut stderr keeps a diagnostic even then, so the
withholding below applies; if either capture was truncated or a failure field or kept
diagnostic matches the detector, all-or-nothing D2 withholding replaces them with the fixed
messages). An authentication failure uses the unified fixed
`reported.failure.message` and provider-neutral `reported.diagnostic` text from D2 that omits the
CLI's sign-in output. The observed byte counts still include the captured output.

Two offline failures were captured with Codex CLI 0.172.0 on Linux x86_64. With a missing
credential for a local custom provider, `codex exec --json` emitted a thread ID and
`turn.started`, then `error` and `turn.failed`. It exited 1 before inference. With an unknown
UUID in an empty profile, `codex exec resume --json` exited 1 with an empty stdout and a
diagnostic on stderr. The [Codex fixtures](../tests/fixtures/codex/README.md) record the
arguments and raw streams. Native Codex start and resume captures are recorded above.

Codex reports a `refusal` only when a `turn.failed` event ends the turn and it, or the `error`
event before it, carries policy evidence. That evidence is a `content_filter`,
`content_policy_violation`, `cyber_policy` or `bio_policy` code, or a whole message found in the
Codex CLI 0.174.0 binary: the cybersecurity or biological-risk flag, or `Incomplete response
returned, reason: content_filter` after `stream error: ` or `stream disconnected before
completion: `. The phrase inside a longer error body does not count. An earlier `error` event
decides the failure only when `turn.failed` names no cause or only reports a missing answer. When
the CLI exits without `turn.failed`, a flagged `error` event keeps its text as an `unknown`
failure, and standard error can name a quota or sign-in failure but never a refusal (#178).
This cannot catch every refusal. The 0.174.0 JSONL stream drops the structured cause of a failed
turn and keeps only its text, so a policy refusal worded differently from the measured messages is
reported as `unknown` with reason `turn_failed`. It is missed, not reported as a false refusal.

Measured for Kimi (`kimi 2.8.0` on Linux x86_64, 2026-11-26):

- **Captured (`tests/fixtures/kimi/`, unedited raw bytes):** non-interactive start
  (`captured-start.stdout.jsonl`), explicit `-S <id>` reply (`captured-reply.stdout.jsonl`), and a
  multi-step file-read tool turn (`captured-tool-turn.stdout.jsonl`) run with
  `--output-format stream-json [-S <id>] [-m <model>] -p <prompt>`. Each `stream-json` line is a
  whole message per step: `system.version`, `assistant` messages carrying either `tool_calls` (with
  no `content`) or string `content` (no content-array parts were observed), `tool` result messages,
  and a terminal `session.resume_hint` carrying `session_id` (and neither a model name nor token
  usage in 2.8.0). Zero-cost error captures record `--plan` rejected with `-p`
  (`captured-plan-rejected.stderr.txt`), unknown model alias, unknown session ID, and missing login.
- **Probed without saved capture (`kimi 2.8.0`, Linux x86_64, 2026-11-26):** `--yolo` and `--auto`
  are likewise rejected when combined with `-p`; resuming `-S <id>` from another working directory
  exits 1 with a directory-mismatch error (the live capture was discarded because `See log:`
  contained a `/home/` path), confirming sessions are directory-bound; and `-S <id>` does not
  require `-m`, so model-less starts omit `-m` on reply (D19) while named models are reapplied from
  `StartStore` or the persisted session file.
- **Documented by Kimi Code, not measured here:** Kimi Code auto-loads `AGENTS.md` from the working
  directory with no switch to disable it. Proxenos states this in `access`'s description and as a
  non-claim in `not_claimed`.
- **Behaviour and limits (what this cannot do):** because Kimi print mode has no permission tier,
  Proxenos advertises only `access: full` and refuses `access: read-only` with `invalid_request`
  before dispatch. Replies resume only by explicit `-S <id>` (never `--continue` / `-c`) and repeat
  `cwd`. Proxenos ignores non-string or blank `assistant` messages (such as tool-call steps) and
  joins multiple non-empty `assistant` messages with `"\n\n"`. Because `session.resume_hint` shows
  only that a session exists and is not a turn-completed event, Proxenos treats a run as completed
  only when exit status is `0` and `session.resume_hint` is present alongside non-empty assistant
  content; on any non-zero exit it always classifies stderr and reports no completed content. It
  also fails without returning or archiving content if `session.resume_hint` records disagree on
  `session_id` or if a reply's reported `session_id` does not match the requested ID. If Kimi exits
  `0` on an interrupted or step-limited turn after printing assistant text and
  `session.resume_hint`, Proxenos has no wire evidence to distinguish that from a completed turn.

GitHub Copilot CLI 1.0.116 was measured on Linux with its documented local-provider mode.
A deterministic loopback endpoint answered one start and one explicit UUID resume. Copilot
emitted a completed assistant turn, the answer's model and a terminal session result for both.
Proxenos runs Copilot with `--output-format json --stream off --no-custom-instructions --allow-all`
(plus `--resume=<uuid>` on reply, optional `--model` and `--reasoning-effort`, and `-p`), requires
matching turn IDs, a canonical session UUID and success in the terminal record, and passes a named model and reasoning effort again on reply. `--no-custom-instructions`
disables custom instruction files; `--allow-all` requests full access, though Copilot's deny rules
and organization policy still apply. The adapter offers no read-only mode because we have not
verified restrictions across all Copilot tools. The CLI also accepts names and prefixes in its
resume option; checking the returned UUID can detect a different session only after the CLI runs.
The capture method and its limits are recorded with the
[Copilot fixtures](../tests/fixtures/copilot/README.md).

Copilot CLI 1.0.118 reported a `session.error` with `errorType: "query"` and HTTP 503
after a local endpoint failed. Copilot's session logs from 1.0.105 to 1.0.117 also recorded
`errorType` values `authorization`, `quota` and `query`, the `errorCode` `quota_exceeded`, and
HTTP status codes. When a turn fails, the last line of an intact capture is the main session's
`result` with an `exitCode`, confirming the session UUID, and a main-session error with text names
the final turn (or arrives before any turn starts), Proxenos classifies the latest such error using
only the existing failure kinds. An error without text is ignored. That holds whether the terminal result reported a failure or the process
exited non-zero after a result that reported success:

- HTTP 401 or `errorType: "authorization"` is `authentication`. Its text is never kept, and the
  fixed sign-in diagnostic above replaces it.
- HTTP 402 or 429, `errorType: "quota"` or `errorCode: "quota_exceeded"` is `quota`.
- A message that starts `Model "<name>" is not available`, with one quoted name, is
  `invalid_request`. It was seen on
  2026-12-05 when an account's plan did not include the named model.
- Anything else, including HTTP 5xx and transport errors, stays `unknown`, with the HTTP status in
  the failure message when the event has one.

Except for authentication, the event's text becomes `reported.diagnostic`, where the shared
redaction and its 2 KiB limit apply. Recognized stderr errors still take precedence. Telling a
transport outage apart through a failure kind of its own would change the documented values of
`failure.kind`, and waits for the owner's decision
([#196](https://github.com/mateusz-klatt/proxenos/issues/196)).

A late exit is accepted. The final main turn must have completed with an answer, and only
main-session events count toward it. A `session.start` or `result` ends the turn before it. The
last line of intact stdout must be the main session's `result`, confirming the session UUID with
`exitCode: 0`. The final turn must have no main-session error with text, including one that names
no turn, and an error without text never clears an earlier one. Stderr must match no recognized
error. The process must then exit by itself with an ordinary non-zero status from 1 to 128, or be
stopped by Proxenos when the grace after its result line ends (D6,
[ADR 009](adr/009-a-copilot-turn-ends-a-bounded-time-after-its-result-line.md)). A stop for a
deadline, a cancellation or the memory limit is never a late exit. The turn then
finishes with its answer and `failure: null`. The exit status stays in `observed.attempts`, the
diagnostic says that Copilot exited after the turn and includes any stderr. When stderr exceeded
the capture limit, the diagnostic says so and leaves the excerpt out, because a truncated capture
can cut a secret where no detector matches it; the sentence itself stays. `not_claimed`
says that whether Copilot did any work after the turn is not known. In production runs the
Copilot process was seen to exit 1 after the requested work, commits included, had been done. No
native stdout of those runs was kept, so whether their terminal `result` reported `exitCode: 0`,
and so whether this rule covers them, is not known. The rule is tested with constructed streams.

Grok Build 1.0.92 completed a Linux headless start and an explicit UUID resume using its
documented custom-model configuration and an isolated local endpoint. On start, Proxenos chooses
a random UUID and passes it as `--session-id <uuid>`. A reply uses `--resume <uuid>` and requires
a canonical UUID because Grok also accepts titles. A successful turn requires a successful process
exit and a single JSON result with `stopReason: "end_turn"`, a positive turn count, nonblank answer
text and the exact UUID passed on start or reply. The return check happens after the CLI runs.
Proxenos exposes per-invocation token counters whenever the result carries them, and a model
only when exactly one model-usage entry reports a positive call count. With several models,
`reported.usage` can be set while `reported.model` is `null`. The adapter passes full access through `--always-approve`;
enforcement of read-only access across Grok tools is unverified. The
[Grok fixtures](../tests/fixtures/grok/README.md) record the local measurement and its limits.

On 2026-12-02, Grok Build Unified 2.0.7 build `11c359439e88` accepted the same JSON print
and UUID flags against a deterministic local model on WSL x86_64. A start with `--session-id`
and a reply with `--resume` both echoed the selected UUID, reported `end_turn`, and returned
one turn with token and model data. A duplicate start UUID and an unknown resume UUID each
exited 1 with a structured error. Proxenos applies the same command construction, completion
checks, and full access mode to this build. The experiment used a fresh signed-out profile,
a loopback-only network namespace, and disabled updates, memory, and subagents. Hosted models,
read-only enforcement, and account usage for this build remain outside the measurement.
[Unified captures](../tests/fixtures/grok/README.md#local-model-start-and-resume-on-unified-207)

On 2026-12-03, Unified 2.0.9 build `a43f92cc35ed` also completed start and reply against a
local endpoint on WSL x86_64. The reply sent the previous prompt and answer and the new
prompt to the endpoint. Both UUID error cases still returned structured errors at exit 1.
Proxenos applies the same command and result checks to this exact build.
[Unified 2.0.9 captures](../tests/fixtures/grok/README.md#local-model-start-and-resume-on-unified-209)

On 2026-12-05, Unified 2.0.13 build `c886b8920efa` completed the same start, reply and UUID
error cases against a local endpoint on WSL x86_64, with the same JSON keys and error texts as
2.0.9. Proxenos applies the same checks to this build and to every later release, which were
not captured ([ADR 010](adr/010-grok-unified-releases-from-the-last-measured-one.md)). A signed-in hosted start and
reply on `grok-4.7-low-fast` also completed with the same result fields plus a `thought`
field that Proxenos ignores. `usage` reads its `grok usage --json` output (D9).
[Unified 2.0.13 captures](../tests/fixtures/grok/README.md#local-model-start-and-resume-on-unified-2013)

`reported.model` is the CLI's own claim and can differ from `observed.requested.model`. It is the
sole `modelUsage` key of a completed turn, and only when that key is a valid model name with
`modelCalls` above 0. On 2026-11-30 the Grok CLI on WSL served a request for `grok-4.7` under the
id `grok-4.7-build`, and with no `--reasoning-effort` its session store recorded
`reasoning_effort: "xhigh"` (#63). The checked-in Unified 2.0.13 hosted start, requested as
`grok-4.7-low-fast`, reports `grok-4.7`
([capture](../tests/fixtures/grok/README.md#hosted-turns-and-usage-on-unified-2013)). On
2026-12-06, `grok.exe` 2.0.13 run directly on Windows, outside Proxenos, reported `grok-4.7` both
for `--model grok-4.7` and with no model, and `grok models` listed `grok-4.7` as the default. That
check was not kept as a capture. The effort that 2.0.13 uses without `--reasoning-effort` was not
measured.

Windows launcher resolution still follows D7. The Unified wrapper behavior on Windows remains
unmeasured.

Proxenos sets `IRIS_GROK_NO_WAKE=1` in the child environment on Grok starts and replies.
In Iris 0.1.18 or later, the Grok Stop hook skips its wake-monitor requirement. Iris and other
MCP servers still follow the user's configuration. Hosts running Iris 0.1.17 or earlier ignore
the variable, so a finished headless turn can still wait until the deadline.
See [Iris #492](https://github.com/mateusz-klatt/iris/pull/492),
[issue #70](https://github.com/mateusz-klatt/proxenos/issues/70), and
[issue #46](https://github.com/mateusz-klatt/proxenos/issues/46).

On 2026-11-30, a headless Grok Build 1.0.92 start on WSL with `grok-4.7-build-fast` and
`--session-id` exited 0 and echoed the chosen UUID. Starting again with that UUID exited 1 and
reported that it was already in use in both JSON and stderr. The
[WSL captures](../tests/fixtures/grok/README.md#chosen-session-id-with-a-hosted-model) preserve both
results.

Grok's `--output-format json` writes its result at the end of the turn. On 2026-11-30 a production
run on macOS reached its one-hour deadline with zero stdout bytes and left an uncommitted merge
in the worktree. Proxenos had no session ID to return. The cause of that timeout is unknown.
On a start that ran and was interrupted, Proxenos can include its chosen UUID for a
`grok-reply` attempt even without a JSON result. D19 saves settings only from confirmed successful
starts, so a reply after an interrupted start needs explicit `cwd`, `access` and `mode`, plus the
applicable model, effort and instructions. Omit `expert` and include any needed role guidance
in `instructions`. A timeout does not roll back edits on disk.
See [issue #62](https://github.com/mateusz-klatt/proxenos/issues/62).

A separate WSL start killed with SIGKILL after three seconds produced zero stdout bytes and left
a session directory. `--resume` exited 0 with the same UUID. It returned `NONE` when asked for a
codeword from the interrupted prompt. Treat any saved history as completed turns only and send the
task again with `grok-reply`. Session persistence after a later interruption is unmeasured.
Proxenos cannot verify that an individual interrupted session can be reopened. A turn that never
built its request may have no session to resume.
See the [WSL run report](https://github.com/mateusz-klatt/proxenos/pull/67#issuecomment-7280446555).

If a dispatched Grok reply is interrupted by a deadline, cancellation, a reported process signal
or a memory limit before Grok confirms the UUID, Proxenos returns the UUID from the reply request.
It gives the caller the ID to try with `grok-reply`, together with the same caveat about interrupted
history. The request alone cannot verify that Grok reopened the session. Errors before dispatch
follow the regular preflight and discovery rules. Other providers continue to report IDs according
to their own CLI output and continuity rules, such as streamed resume hints or conversation store
checks. See the [interrupted reply report](https://github.com/mateusz-klatt/proxenos/pull/67#issuecomment-7280893254).

On 2026-11-30, direct Grok Build 1.0.92 runs on Windows 11 build 26300 asked
`grok-4.7-build-fast` to reply `OK`, with a 120 s deadline. With 0, 5 or 6 user MCP servers enabled,
Grok replied in 5.2, 6.9 and 6.8 s respectively. With 8, 9 or 11 servers starting concurrently,
the startup wait in `~/.grok/logs/unified.jsonl` (`mcp_wait_ms`) reached about 2 s. Grok never
logged `shell.turn.build_request_done` and stdout stayed empty through the deadline. A plain
direct launch and the claude-delegator bridge also hung on that host. The runs reproduced a
Grok MCP startup race outside Proxenos. The server counts describe the measured configuration.
See [issue #45](https://github.com/mateusz-klatt/proxenos/issues/45#issuecomment-7279835076).

When a launched Grok process reaches its deadline with zero stdout bytes, Proxenos mentions
still-starting MCP servers as one possible cause. Empty stdout cannot establish the cause or
show whether Grok did work. `grok mcp list` and `grok inspect` show which servers Grok loads,
including servers from `~/.claude.json` and Claude Code plugins. An operator can use
`disabled_mcp_servers` in `~/.grok/config.toml` to reduce the servers Grok starts. Proxenos
leaves the user's MCP configuration in place and cannot repair the startup race.

Across the six providers, `reported.model`, `reported.usage`, and `reported.session_cost_usd`
(omitted on every provider except Claude when present) are populated as follows:

| Provider | `reported.model` | `reported.usage` |
|---|---|---|
| `codex` | Never set (`null`). | On `turn.completed`: allowlisted non-negative integer (`u64`) fields from `usage` (`input_tokens`, `cached_input_tokens`, `cache_write_input_tokens`, `output_tokens`, `reasoning_output_tokens`, `total_tokens`), or `null` if none match. Cumulative across the thread on resume in Codex CLI 0.172.0. |
| `antigravity` | Validated trimmed `model` string when the conversation ID matches (or is unrequested); otherwise `null`. | Never set (`null`). |
| `claude` | Sole valid key in `modelUsage` when `session_id` matches (or is unrequested); `null` if zero, multiple, or invalid keys. Also populates `reported.session_cost_usd` from finite non-negative `total_cost_usd` (cumulative for the session). | When `session_id` matches or no session was requested (a start): allowlisted `u64` fields from `usage` (`input_tokens`, `cache_creation_input_tokens`, `cache_read_input_tokens`, `output_tokens`, plus `output_tokens_details.thinking_tokens` as `thinking_tokens`), or `null` if none match. |
| `kimi` | Never set (`null`). (`kimi 2.8.0` emits none in `stream-json`.) | Never set (`null`). (`kimi 2.8.0` emits none in `stream-json`.) |
| `copilot` | On a completed turn: validated `data.model` from the final main `assistant.message`; otherwise `null`. | On a completed turn: `{"premium_requests": <number>}` when terminal `result.usage.premiumRequests` is a non-negative number; otherwise `null` (no token counters). |
| `grok` | On a completed turn: sole valid key in `modelUsage` with `modelCalls > 0`; otherwise `null` (also when several models contributed). | On a completed turn, independently of `reported.model`: allowlisted per-invocation `u64` fields from `usage` (`input_tokens`, `cache_read_input_tokens`, `cache_creation_input_tokens`, `output_tokens`, `reasoning_tokens`, `total_tokens`), or `null` if none match. |

### D6. Children are supervised to the end

- **Unix**: the child calls `setsid` before it executes the CLI. It leads its own session and
  process group and starts without a controlling terminal. On a stop, Proxenos sends SIGTERM to
  the group and gives it up to three seconds before SIGKILL, ending the grace early only when
  `waitid` confirms the leader has exited and two consecutive process-group scans separated by one
  poll interval positively confirm that the unreaped zombie leader is present and no non-zombie
  member remains in the group (falling back to the full three seconds on any enumeration error,
  non-`NotFound` read error, or full 4096-entry buffer), and still sending the final SIGKILL while
  the leader PID stays reserved. Even when the leader exits first, live descendants keep the
  remainder of the grace; a descendant that left the group (`setsid`) is still outside this
  mechanism.
  Proxenos observes the leader's exit with `waitid` and keeps its PID reserved until the last
  group signal, so a reused PID cannot take that signal to another group. Launches run on
  blocking workers. Their pipe setup and native spawn are serialized. Cancellation and the
  deadline are checked under the lock immediately before the native spawn call. Delegations,
  version probes and git snapshots start their deadline wait only after native spawn returns;
  usage reads and doctor's handshake race the spawn against their deadline
  ([ADR 008](adr/008-the-deadline-starts-after-spawn-returns.md)). If the operating system does
  not return from spawn, a waiting call stays pending past its deadline. A launch queued behind
  the lock starts late if the stall clears before its deadline and before any cancellation. If
  the stall clears after either, the check before spawn skips it. A usage read still returns on its own deadline. Other calls keep
  their timers.
  After the fork, Rust's `Command::spawn` waits for the exec handshake before returning a child
  handle. If the handshake is still stalled when D4's ten-second shutdown limit expires,
  Proxenos exits without that handle. The orphan can run the CLI if exec later succeeds.
- **Windows**: Proxenos creates a job with kill-on-close and starts the CLI suspended with
  `CREATE_NO_WINDOW`. The child has a hidden console. Proxenos assigns the process to the job
  and checks cancellation and the deadline again immediately before resuming its primary thread.
  A stop terminates the job. The job handle belongs to Proxenos alone, so its members also die
  when Proxenos dies. The Windows behavioural test proves containment by making the stub request
  breakaway as it spawns a grandchild. It checks that Windows denies the request and that the
  same grandchild, started inside the job, dies when the job is stopped. It also checks whether
  the child's console window is visible.
- **Everywhere**: the child reads EOF from the null device on standard input. Proxenos captures
  output as bytes up to a limit per stream and removes temporary files only after reaping the
  child. Past the limit it still drains the pipes, or the child would block. Once the child exits,
  a descendant gets up to two more seconds to finish writing. Proxenos then closes its readers
  and kills the remaining group or job members. The result keeps the child's exit status and
  the time of the last read from either stream, including bytes beyond the capture limit.
  A provider can declare the complete stdout line its CLI writes last. Only Copilot does, with
  the `result` object of its main session; a subagent's or a tool's nested result does not
  count. Once that line is read, the leader has ten seconds to exit, after which
  Proxenos stops the group or job as on a deadline. The turn is finished only if Copilot's own
  evidence shows a completed answer and a successful result; otherwise the stop is an abnormal
  exit. A leader still doing useful work after its result line is stopped all the same
  ([ADR 009](adr/009-a-copilot-turn-ends-a-bounded-time-after-its-result-line.md)).

  For provider turns, each stream is contiguous through 4 MiB. Above that limit, a ring buffer
  keeps the last 3 MiB alongside the first 1 MiB. The result records the elision for each stream
  (D2). Version probes keep the first 4 MiB of each stream. Git snapshots and usage commands
  retain their own prefix limits. Stderr diagnostics use the contiguous prefix, which is 1 MiB
  when stderr was elided.
  Each adapter declares where it reads its completion evidence. Copilot, Codex and Kimi use the
  JSONL suffix when stdout was elided. The parser drops a cut line at the end of the head and
  skips the first tail line if the byte before it was inside a line. Copilot can recover session
  and turn-start records from the head, and requires a matching answer and turn end in the tail
  with the terminal result. Codex can recover the thread ID from the head and requires a tail
  completion event with an answer from the final-message file or the tail. Kimi requires the
  resume hint and assistant content in the tail. An elision can omit earlier Kimi messages.
  Antigravity, Claude and Grok require an intact stdout capture for their JSON objects.

  After the final group signal or job close, the caller waits up to two seconds for the leader's
  status and file cleanup together. Once reaped, the status can be returned while a worker
  finishes cleanup. Failed and skipped launches also report their outcome before cleanup.
  A deadline stop keeps its timeout classification if stopping, reaping, or reading the pipes
  also fails. With no earlier stop reason, a supervision error observed at or after the launch
  deadline is attributed to that deadline. A native spawn error still counts as a launch error.
  When an exit and the deadline are ready on the same watch poll, the supervisor uses the exit
  status because the wait does not tell it when the CLI exited.
  D4 counts these workers toward its shutdown deadline. A temporary input's pathname stays
  reserved until cleanup ends, even if the CLI unlinks it. A sibling directory reserves the
  name for cooperating launches that use a stable parent directory. Both names must fit the
  filesystem's name limit.
  On Windows volumes that generate 8.3 aliases, this reserves only the requested name. If a
  CLI unlinks an input with a short name and Windows assigns that name as another file's
  short alias, cleanup can delete the other file.

What this cannot do: a call's deadline and cancellation are checked after native spawn returns.
If the operating system does not return from spawn, the call can stay pending past its deadline.
[ADR 008](adr/008-the-deadline-starts-after-spawn-returns.md) accepts this limit and lists
what a stalled delegation keeps held: its D17 slot, the D5 Antigravity host lock and, on Unix, the
process-wide spawn lock. On Unix, if
Proxenos itself is killed outright, its children survive, and a descendant that leaves the process group is not reached. Process-group
enumeration is not atomic; requiring two consecutive confirmed-empty scans makes a miss unlikely
but cannot rule out a descendant that forks and exits between them, in which case that
descendant is killed early by SIGKILL instead of receiving the full grace (the same outcome as
a descendant that outlives the grace; the grace is a courtesy, not a guarantee). If the OS denies
a group signal,
Proxenos reports the error. On macOS, XNU skips exiting and zombie processes when signalling a
group and returns `EPERM` when the group still exists without any live member that Proxenos can
signal—for example, when only an exiting or zombie leader remains, or when every remaining live
descendant is one Proxenos lacks permission to signal; if a signalable descendant remains
alongside an exiting leader, `kill` signals that descendant and succeeds. This exception applies
only when `kill` returns `EPERM` on macOS: Proxenos waits up to about 100 ms on a cooperative timer
for the SIGCHLD-driven notification and then makes one `waitid` check, so the actual wait can be
longer under load. If that `waitid` check confirms the leader has exited, Proxenos accepts that
result; otherwise, `EPERM` is reported as a cleanup failure. A live descendant that Proxenos lacks
permission to signal beside an exited leader can still go undetected in that case.
The reaper retains the child's files until the leader exits. If the reaper is still running
when D4's shutdown deadline expires, the server exits with a failure. An abrupt exit can leave
the temporary input and its reservation directory behind.
On Windows a CLI that opens `CONIN$` directly can wait on the hidden console until its deadline.
If Proxenos dies between creating the suspended process and assigning it to the job, the process
can remain suspended before it runs any CLI code. Stopping a child does not undo what it wrote.

When no stop reason has been recorded, supervision decides deadline attribution using
`Instant::now() >= launch.deadline` when it observes the error. A pipe or reap error can be
observed after a normal exit and after cleanup has crossed the deadline. The turn then reports
`timeout`. The same error observed before the deadline is `unknown` for a turn or `launch` for a
version probe. A version probe whose own cap controls uses the classification in D1.

After a normal exit, delegation checks the call deadline again when reading the provider output
file. The turn can still report `timeout` if its exit won the same supervisor poll as the deadline.
When that output read times out or is cancelled, Grok keeps the dispatched session UUID and the
interrupted-session notes described in D5.

### D7. A CLI is found by reading `PATH`, and a batch file is never run

Proxenos reads `PATH` as data, directory by directory, skipping every non-absolute entry (empty
segments, `.`, and relative paths on both Unix and Windows), and takes the first directory that
holds the CLI. Known install locations are tried only after `PATH`. It never asks `which` or
`where`.

On Windows a `.cmd` or `.bat` shim is read and followed to the program it starts: an executable, a
JavaScript loader, or a PowerShell script. Wrappers whose full behaviour cannot be established—for
example those containing control flow or environment changes outside the recognized wrapper
shapes—are reported as `unsupported_launcher` and never run. When a recognized wrapper forwards to
a `.ps1` script, Proxenos checks only the batch wrapper's shape and passes that script path to
`powershell.exe` without inspecting the `.ps1` body. The shim itself is never started:
Rust would run it through `cmd.exe` and refuses any argument it cannot escape safely for that
shell, a line break among them, and every real prompt has one. When the loader is JavaScript,
`node` is looked for in this order: an explicit override, beside the shim, on `PATH`, then stable
install locations.

Delegation, `doctor` and command-backed `usage` reads run `--version` on the located executable.
After exit 0 they remove ANSI CSI sequences and check the first non-empty trimmed line of stdout,
falling back to stderr if stdout has no such line. Later lines can carry update notices and are
ignored for identity. The six provider recognisers match case-sensitive shapes across releases.

| Provider | Recognised version line |
|---|---|
| Codex | `codex-cli ` followed by a digit (captured in `codex-cli 0.172.0`), or the unmeasured `codex ` prefix exercised by doctor tests, followed by a digit |
| Antigravity | Three dot-separated decimal components with optional prerelease and build suffixes (captured `1.5.20`; prerelease/build shapes unmeasured), or the unmeasured `agy ` prefix exercised by doctor tests, followed by a digit |
| Kimi | Three dot-separated decimal components (captured `2.8.1`) with optional prerelease and build suffixes (unmeasured) |
| Claude Code | Three dot-separated decimal components with ` (Claude Code)` suffix (captured `2.1.333 (Claude Code)`; prerelease/build suffixes unmeasured) |
| GitHub Copilot CLI | `GitHub Copilot CLI ` followed by a digit (captured `GitHub Copilot CLI 1.0.117.`) |
| Grok | `grok ` followed by a digit without `[unified]` (such as `1.0.92`), the measured `grok 2.0.7 (11c359439e88, public 1.0.98) [unified]` and `grok 2.0.9 (a43f92cc35ed, public 1.0.100) [unified]` lines, or a `[unified]` line whose `X.Y.Z` release is 2.0.13 or later (measured `grok 2.0.13 (c886b8920efa, public 1.0.104) [unified]`; ADR 010) |

A match for another provider's distinctive signature takes priority over an ambiguous bare
version. Grok version lines with a standalone `[unified]` token require one of the two exact
measured lines above, or a plain `X.Y.Z` release of 2.0.13 or later, compared as numbers
([ADR 010](adr/010-grok-unified-releases-from-the-last-measured-one.md)). A later release is read by
the rules measured on 2.0.13. A later release that keeps that output shape but changes its meaning
is not detected. Other recognised Unified build lines, including earlier releases and
prereleases, fail as unmeasured CLI generations (issue #106).
A missing, unmeasured-generation, or mismatched version fails with kind `launch`. The failure names
the expected CLI and identifies the other product when a foreign signature matches (or `#106` for
the unified CLI generation), with an excerpt subject to D2 redaction. Delegation does not remember
the failed probe. Doctor reports the same reason as `[fail]`, and `usage` reports
`reason: "launch"` with that detail before it runs the account command.

The check relies on self-reported text. A bare version cannot distinguish Antigravity from Kimi
or from another program printing the same shape. A program can copy any of the signatures, and
a valid response cannot authenticate the executable or detect replacement after the check.
The recognisers check text shapes without validating semantic version syntax or establishing
command compatibility. A release that changes the first version line to a new shape needs a
recogniser update.

What this cannot do: on macOS, a newly installed or updated CLI binary can incur first-run
Gatekeeper (`AppleSystemPolicy`) verification on its initial `exec`, which may take several
seconds or exceed the ten-second version-probe deadline. A failed probe is not remembered, so
the next call runs the check again and can succeed once macOS caches the verification.

### D8. Data ships inside the binary and can be overlaid

The binary embeds a model catalogue for all six providers with [source records](../data/README.md).
In `tools/list`, start and reply schemas include sorted model IDs in `examples` and `description`.
Descriptions also carry the known model and effort pairings for tools that accept effort. The list needs no
additional CLI invocation or network request. Clients may ignore hints or strip `examples`
while keeping the descriptions. A client that rejects the annotation may omit the tool.
Embedded snapshots can age between CLI releases.

The optional `catalog.json` lives under the user's configuration directory. On Linux and
other non-macOS Unix systems this is `$XDG_CONFIG_HOME/proxenos`, falling back to
`~/.config/proxenos`. On macOS it is `~/Library/Preferences/proxenos`. On Windows it is
`%APPDATA%\proxenos`. Roots must be absolute and free of `..` components. The directory
is separate from D19 state, so the state directory's private permissions do not apply.
`catalog.json` must be a regular file of at most 64 KiB. The reader rejects a symlink or
reparse point at the file itself.

The overlay has `schema_version: 1`, a `providers` array, and an optional nonnegative
`generated_at_epoch_s`. Each provider row names a known `id` and may include `default_model`
and `models`. Each model row contains an `id` and optional `efforts`. An omitted effort
list leaves the pairing unknown. An empty list records that no effort applies. Model IDs
follow the tool's syntax and have no surrounding whitespace. Duplicate IDs or effort levels,
unknown keys or schema versions, and levels outside the provider's enum invalidate the file.
Overlay rows add or replace whole model rows, and built-in models cannot be removed. The
merged roster holds at most 32 models per provider. Each schema field gets up to 2 KiB of
added description. Longer lists omit whole entries from the end of the sorted list and say
that entries were omitted.

- Validation checks model syntax and membership in the provider's effort enum independently
  of the catalogue. The CLI decides which models and model-effort combinations it accepts, and
  may accept IDs outside the snapshot. The catalogue cannot establish account entitlements,
  quota, compatibility with the installed CLI version, or live availability (section 4).
- On a start, an explicit model takes precedence over the user's configured default, which
  can be outside the catalogue. When both are absent, Proxenos omits the model flag and the
  CLI decides what to run. The start schema names a configured default in its description.
  Replies follow D19. The result shows what was passed and, where the provider reports it,
  which model ran (D2).
- A catalogue entry never widens what a provider is declared to enforce (D5).

Listing tools or starting a delegation without a model first loads the overlay on a shared
worker. A cancelled or timed-out request leaves that read running for other callers.
Initialization and discovery require no overlay I/O. Invalid or unreadable files fall back
to the embedded catalogue and cause one warning on MCP standard error. Older valid files
still apply and warn only in `doctor` (D10). Restart the server to pick up edits.

A later `proxenos catalog refresh` would collect models from CLIs that can list them without
inference and keep generated data apart from user-written data.

The point on the model is [ADR 002](adr/002-proxenos-chooses-no-model.md), which the owner accepted
on 2026-11-25. Until vote 6 it read "the default model of each provider is the strongest one it
offers", a provisional choice of vote 4. In vote 6 seven of nine positions opposed that default.
Five of them said to pass no model unless one is named, and three of those let the user's
configuration name it.

### D9. Usage reads subscription metadata

`usage` reports subscription windows from account reads and CLI commands that were measured
without a model turn. It accepts one or more distinct names from `codex`, `claude`,
`antigravity`, `kimi`, `grok`, and `copilot`, including the calling client's provider.
The result uses the schema-versioned `providers` map and reports each provider's status
independently. Window percentages are used
percentages. Reset times are Unix seconds when known. `full: true` asks for per-model prices.
The sources below supply none, so successful full reports include `model_prices: null`.
Proxenos uses child pipes and leaves account authentication and network access to the CLIs.
The Kimi read is the one exception to the pipes: it also sends one request over loopback to the
server that Kimi starts. [ADR 007](adr/007-the-kimi-usage-read-makes-one-loopback-request.md)

Each read has a deadline of 30 seconds for Claude and ten seconds for each other provider.
The deadline includes CLI lookup and the D7 version probe, and D6 process cleanup follows it.
Claude Code 2.1.353 took up to 20.9 seconds on a busy Linux host
([#134](https://github.com/mateusz-klatt/proxenos/issues/134)). Each read probes and runs its CLI
under the same deadline, except that a reused Kimi report (below) starts nothing. Copilot's
account reader checks `gh --version` for the `gh version ` prefix because its command runs
through GitHub CLI.
Reads in one call run in sequence, so requesting all six gives the reads up to 80 seconds
in total before process cleanup. The client can time out before the provider map is returned.
Failure to read one account leaves the other result available. If the OS stalls while creating a process, the
account read can return while the launch worker still waits for a handle. D6 cleans up a handle
that arrives while Proxenos is still running, subject to D6's Unix exception: if Proxenos exits
before a stalled `exec` returns (such as when D4's ten-second shutdown limit expires), it exits
without that handle and the CLI can run afterwards if `exec` later succeeds. On Unix, a read that
gives up while its launch is stalled in spawn, or queued behind the process-wide spawn lock, leaves
its blocked worker threads behind until the stall ends, with no cap across calls
([#75](https://github.com/mateusz-klatt/proxenos/issues/75)). On Windows, an invalid
executable can trigger an OS loader dialog during that wait.

Claude and Antigravity's usage commands use prompt mode. After the identity check, and before
sending `/usage`, Proxenos requires a numeric release at or above 2.1.332 for Claude and 1.5.20
for Antigravity. An older release or a matching version line without a usable release number
yields `unavailable` with reason `unmeasured_cli_version`. An older executable that misreports
its version or a changed CLI can still spend a model turn before output validation runs, because
the version check cannot establish how the CLI will handle `/usage`. The Kimi read has the same
check with 2.9.0, the release it was measured on, and starts no server for an older one.

- Codex CLI 0.172.0 accepts `account/rateLimits/read` over `app-server --listen stdio://`
  after initialization. Proxenos asks for windows without reset credit details. It prefers the
  per-bucket map and falls back to the single bucket on older responses. Window percentages
  are used percentages. Resets are Unix seconds. Explicit permission and limit signals
  (`ordinary_usage_allowed`, `rate_limit_reached_type`, `spend_control_reached`, and per-bucket
  `bucket_limits` when present) are preserved in every Codex report independently of `windows`:
  when no windows are present and an explicit limit or `ordinary_usage_allowed: false` is
  reported, `status` is `limit_reached` rather than `no_windows`. Documented `planType`,
  `rateLimitReachedType`, and bucket IDs (`codex`, `codex_bengalfox`, `codex_other`,
  `codex_secondary`) are matched exactly; every other non-empty bucket ID (including near-matches
  such as `codex-other` or differently cased variants) goes through the unknown path (`other` when
  at most one unknown bucket appears, or distinct indexed `other_1`, `other_2`, … when multiple
  unknown buckets appear), and unrecognized non-empty plans or reached types map to `other`, so
  no two buckets in one report share a label and raw provider strings never reach the client. A
  signed-out profile returned an
  authentication error. [Codex app-server protocol](https://developers.openai.com/codex/app-server/)
- Claude Code 2.1.333 on macOS ran its built-in `claude -p /usage --output-format json` from an
  empty temporary directory with `--setting-sources '' --strict-mcp-config --no-session-persistence`.
  With the same flags and `TZ=UTC`, it reports UTC reset labels. Proxenos clears `CLAUDECODE` so
  the calling Claude integration can use the reader. Both captures identify the local `usage`
  command and report zero turns, API duration, cost, and tokens. The reader checks those
  fields and accepts only known subscription window labels and percentages. That capture joins
  a reset's date and time with ` at ` (`Dec 4 at 6:59am`). Claude Code 2.1.336 on Linux printed
  `Dec 11, 7am`: a comma, and no minutes for a reset on the hour. The 2.1.336 program asks its
  runtime for an en-US date whatever the user's locale is, and adds the year when the reset
  falls in another calendar year. Both points were read from the installed program. The year
  form has not been captured, and the two captures differ in platform and in release, so
  which of the two decides the join is not established. The reader accepts each of these
  shapes. Claude Code 2.1.353 printed an intervening ` · day 3 of 7` before the all-models
  weekly reset ([#258](https://github.com/mateusz-klatt/proxenos/issues/258)). Before a
  weekly reset the reader accepts this field with an unpadded day from 1 to 7. Other
  intervening text leaves the reset unknown. Each label ends with the zone the CLI used,
  in parentheses. Claude Code 2.1.337 on
  Windows ignored `TZ=UTC` on 2026-12-06 and named the host's IANA zone
  (`Dec 11, 8am (Europe/Budapest)`), while the same release on Linux printed `(UTC)`. That
  Windows output was measured but not kept as a capture. A Windows measurement on 2.1.353
  with `TZ=UTC` printed `(UTC)`. The reader resolves the named zone with
  the `jiff` crate and its bundled copy of the IANA time zone database (`jiff-tzdb`), compiled
  into the binary on every platform, so it never reads the host's zone files. The earlier
  `chrono-tz` was flagged unmaintained (RUSTSEC-2026-0555). A zone name the database does not know
  leaves the reset null, and so do `Etc/Unknown` and `Factory`, which name no place and would
  otherwise read as UTC. A local time that a daylight-saving change repeats is read as its earlier
  instant, and a local time the change skips is null. The zone rules are those of the `jiff-tzdb`
  release that `Cargo.lock` pins for the build, so a zone whose rules changed after that release
  can be read with the old offset. For a reset label with no year, it infers a year only if the
  resulting instant is within one window of the current time, with minute precision. A named year
  must pass the same bound. A reset beyond this bound, or a label in another shape, is reported as
  null.
  The earlier Windows capture reported session cost alone, which yields `no_windows`.
  The output gives no snapshot age, plan tier, or model prices.
  Proxenos discards the local activity breakdown and keeps the read inside the CLI, so it
  has no OAuth token access or private HTTP client for Claude.
- Antigravity 1.5.20 on macOS ran its standalone `agy --output-format json --print /usage`
  from an empty temporary directory. The capture identifies the local command and reports
  zero turns and zero tokens, with no cost field. Proxenos reads the structured Gemini and
  Claude/GPT shared buckets for the week and five-hour window, converts remaining fractions
  to used percentages, and treats both an omitted `reset_time` (measured on `agy` 1.5.30 and
  1.6.1 on Linux for an unused bucket) and a Unix-epoch `reset_time` as unknown (`null`), while
  a present `reset_time` that is not a valid timestamp fails the report as `invalid_report`.
  These windows give shared percentages; they give no per-model quota, plan tier, or snapshot age.
- Copilot uses an explicit account GET through `gh api --hostname github.com --method GET
  --include --header "Cache-Control: no-cache" /copilot_internal/user`. This is an undocumented
  GitHub endpoint, and the account selected by `gh` can differ from the one used by Copilot.
  The GET has no request body, Copilot session, or model call. Copilot CLI 1.0.117 documents
  `/usage` in its interactive commands and exposes no stand-alone subscription read in help.
  The GET returns monthly premium interactions when the account has a finite quota, including
  used and remaining amounts and reported overage fields. The endpoint can report unlimited
  quotas or omit windows, and it gives no per-model limits or prices. Proxenos does not open a
  local Copilot cache. Its parser emits only allowlisted plan names and structured quota fields.
- Grok 1.0.96 on signed-in Linux returned a weekly credit percentage, period start and end,
  and subscription tier over `grok agent stdio` with ACP `initialize` followed by
  `_x.ai/billing`. The two requests open no session and submit no prompt. The stand-alone
  `grok usage` commands returned no plan on that host. Proxenos uses only the billing
  response (id 2), closes stdin at that response or the usage deadline, and stops and reaps
  the process group through D6. Starting the ACP agent may start the user's configured
  MCP servers. Proxenos ignores every notification and other response, including server
  configurations and paths in startup messages. Proxenos never stores or returns those
  notifications. D6 cleanup can only reach processes that stay in its supervised group.
  The report contains only allowlisted tier names, percentage and period fields. The
  response has no observation timestamp or cache indicator, so a live ACP exchange reports
  `freshness_unknown` while the period remains open, and `stale` once the reported end
  has elapsed. Both set `source: "grok_acp_billing"` and `routable: false`. ACP errors
  -32000 and -32601 return `unavailable` with reasons `authentication` and
  `method_not_found` and fixed diagnostics. `usage` checks the Grok build with `--version`.
  On Unified 2.0.13 and later releases (ADR 010) it runs `grok usage --json` from an empty temporary
  directory with standard input closed, under D6 and the usage deadline. On WSL on 2026-12-05
  and 2026-12-06 that command exited 0 in about 3.4 seconds with an empty stderr, without a
  model turn. It printed one JSON object with status `ok`, the plan name, a `weekly` period, the
  used percentage, the reset time and a null partial failure. No Grok process and no
  `~/.grok/leader.sock` remained after it exited. Proxenos reads only that shape and reports one
  weekly `credits` window with `source: "grok_usage_json"` and `routable: false`. Another
  status or period, a partial failure, a percentage outside 0 to 100 or an unreadable reset
  time returns `invalid_report`, and a failed command returns `unavailable`. A plan name other
  than the measured `Super` is reported as `other`. The output has no observation timestamp, so the
  window is `freshness_unknown` until its reset passes and `stale` after. Only 2.0.13 build
  `c886b8920efa` was measured. Later releases are read with the same parser, so a changed shape
  returns `invalid_report`, but a changed meaning would not be noticed. The other measured
  Unified builds, 2.0.7 and 2.0.9, return `unavailable` with reason `unmeasured_unified_usage` without launching
  an account command ([issue #104](https://github.com/mateusz-klatt/proxenos/issues/104)).
  [Grok CLI reference](https://docs.x.ai/build/cli/reference)
- Kimi Code 2.9.0 on Linux printed one ready line for `kimi web --json --port 0`, run from an
  empty temporary directory with standard input closed. The line names a loopback origin with the
  port the system assigned and a bearer token that Kimi mints in memory for that process. One
  `GET /api/v1/oauth/usage` on that port with that token returned the account's five-hour entry
  and two monthly entries, and the server closed the connection. Proxenos reads the line, sends
  that one request to 127.0.0.1, and stops and reaps the process group through D6. It refuses a
  line whose origin is not `http://127.0.0.1:<port>` or whose token could end a header line, and
  it never logs, stores or returns the token. It reads no Kimi credential, but the server it
  starts writes to Kimi's data directory: it appended to Kimi's log, touched a lock file and, on
  one measured run, rewrote Kimi's credential file. In the measured reads (ADR 007), the first
  read on each host rewrote the per-environment credential file. Where the changed keys were
  compared, that was Kimi refreshing its OAuth token and rotating its refresh token. No read
  signed Kimi out. A concurrent Kimi process that still holds the old refresh token
  was not measured ([#189](https://github.com/mateusz-klatt/proxenos/issues/189), ADR 007).
  Kimi authenticates and
  makes the request to its own service. The entries `limit5h`, `limit7d` and `monthTotal` become
  the `all` bucket's `five_hour`, `weekly` and `monthly` windows, and `monthCode` becomes the
  `kimi_code` bucket's `monthly` window. The capture had no `limit7d`. That name comes from the
  route's description in the server's own OpenAPI document. The source published for that release
  subtracts `monthCode` from `monthTotal` for Kimi's own display of one monthly figure in two
  parts, so the `kimi_code` window is a part of the `all` one and no second allowance. A ratio
  outside zero to one or an unreadable reset time refuses the report. A month has no fixed length,
  so its `duration_minutes` is null. Every other entry is ignored, and so is the booster wallet in
  `extraUsage`, which was null in the capture. A signed-out profile answered with an error of
  status 401 inside a successful response, which yields `unavailable` with reason `authentication`
  and a fixed diagnostic. Any other error or HTTP status yields `unavailable`. The response has no
  observation time, plan tier or model prices. A window is judged stale against the wall clock,
  but never earlier than the second in which the arrival time plus the time since then on the
  monotonic clock falls, added in milliseconds, so a clock set back while the server stops
  cannot reopen a reset that passed before that second.
  Starting the server starts more of Kimi than the
  read needs, and the port is open to local processes for the length of the read. ADR 007 lists
  both. Each Proxenos server process keeps its last successful Kimi report and returns it,
  with `reused: true`, to calls for up to 60 seconds unless a reset it names passes, instead of
  starting Kimi again, because every start repeats Kimi's own start-up work
  ([#186](https://github.com/mateusz-klatt/proxenos/issues/186)). A fresh read reports
  `reused: false`. The reuse period is the minute, or the time from the read to the earliest
  reset if that is shorter. It is measured from the arrival of the response on both the
  monotonic and the wall clock, and reuse ends when either leaves it, so neither a suspend nor
  a clock set back extends it. A stale reading and failures are not kept. Every Kimi report,
  failures included, carries `read_at_unix_seconds`: when the response arrived, or for a
  failure when the attempt ended. Kimi is read after the other requested providers, so a kept
  report is checked just before the reply. The kept report belongs to the server process: after
  switching or signing out of the Kimi account, a call can return the old quota until the
  minute ends, and restarting the server discards it. Two calls that both find no report to
  reuse each start Kimi, and the later response is kept. A response that arrived before the
  latest one is discarded even after the latest reading was dropped, so a slow read cannot bring
  back older data. A later stale response drops the kept report. Kimi Code 2.8.1 on macOS listed configured providers, model counts and a default model
  with `kimi provider list`, which takes no prompt and exposes no quota. Help documents `-p` as
  model prompt mode, and the CLI documents `/usage` in the interactive UI. The Windows draft's
  account GET with the saved token received HTTP 401. Moonshot API-key balance does not answer the
  Kimi Code subscription question.
  [Kimi command reference](https://github.com/MoonshotAI/kimi-code/blob/914549ff404ade6c8ff5d55ad23c8d9c4fbf3e58/docs/en/reference/kimi-command.md)

Claude and Antigravity report `source: "cli_usage"`, `stale` when a known reset has elapsed,
`freshness_unknown` when quota windows are present without a verified observation time, and
`no_windows` when the CLI supplies none that can be read. Their reports are unroutable.
Kimi reports `source: "kimi_server_usage"` with the same three statuses, and its reports are
unroutable too.
Copilot reports `source: "github_account_get"`. It marks a past reset or a snapshot older than
60 seconds `stale`. The repeated Mac GET returned the same snapshot timestamp with a later
HTTP date and no `Age` header. An `Age` header or a snapshot older than the HTTP date therefore
yields `cached` for a reading that has yet to become stale, even if the local clock lags.
Copilot reports `available` and `routable: true` only with a future reset and a recent snapshot
that matches the HTTP date to the second and is no later than the local clock.
It reports `freshness_unknown` for other readings and `plan_only` when
only the plan is usable. Same-second reuse without an `Age` header is indistinguishable from
a fresh response. Unavailable readings for Claude, Antigravity, Kimi, Grok and Copilot set
`routable: false`. Copilot also sets it for other statuses besides `available`. Codex exposes
reset times directly.
These statuses describe the evidence for the reading. They do not predict whether the next
delegation will be accepted or how much quota it will need.

What this cannot do: on Windows, D7 inspects only `.exe`, `.cmd`, and `.bat` entries on `PATH` and
in install directories, and for `.cmd` or `.bat` shims checks only the batch wrapper's own lines
(it does not inspect the body of a `.ps1` script that a recognized wrapper forwards to). A
wrapper with control flow or syntax outside the recognized shapes is refused as
`unsupported_launcher`. A standalone `.ps1` needs a recognized `.cmd` or `.bat` forwarding
wrapper to be discovered. When `usage` fails with `unsupported_launcher`, it includes a
fixed, path-free `hint` advising the caller to point `PATH` at a native executable's directory
ahead of the shim (if one exists) or set `PROXENOS_NODE_BIN` for a JavaScript launcher.
The CLI captures establish behavior for the versions measured. A CLI upgrade can change its built-in
commands or output. Each reader validates the expected command result or account response
before returning windows.

### D10. Proxenos registers itself with each client

`proxenos integrate <client>` writes the registration and `--remove` takes it out. It changes only
entries it wrote, refuses to take over one it did not, and keeps a record of what it wrote.

- TOML files are edited in place, keeping comments, because other tools, Iris among them, mark
  their own blocks with comments.
- For Claude Code it generates a local marketplace and a plugin that names the binary by absolute
  path, as Iris does.
- `proxenos doctor` reads the registrations back, checks the CLIs, and runs a handshake.

At milestone 1 step 5, `proxenos integrate claude-code [--remove]` and `proxenos doctor [--json]`
implement the Claude Code registration and health check:

- **State directory.** Proxenos stores its integration state in the user state directory defined in
  D19 (`<state_dir>`). Directories created by Proxenos use mode `0700` on Unix and
  files owned by Proxenos use mode `0600`. All writes go through a unique temporary file in the same
  directory, call `File::sync_all()` before an atomic rename, and on Unix open and `sync_all()` the
  parent directory after the rename, propagating any directory sync error.
- **Claude Code marketplace layout.** `proxenos integrate claude-code` writes a local marketplace
  under `<state_dir>/claude-marketplace`:
  - `.claude-plugin/marketplace.json` naming marketplace `proxenos`, owner `Proxenos`, and plugin
    `proxenos` at `./plugins/proxenos`.
  - `plugins/proxenos/.claude-plugin/plugin.json` carrying name, description, crate version and
    author `Proxenos`.
  - `plugins/proxenos/.mcp.json` defining `mcpServers.proxenos` with `command` set to the invoked
    absolute path of the running `proxenos` binary (preserving package-manager symlinks via
    `argv[0]` or a matching executable `PATH` entry, falling back to `current_exe()` without
    resolving links and normalizing Windows `\\?\` drive and `\\?\UNC\` prefixes) and `args` set to
    `["mcp", "--client", "claude"]`.
- **Claude Code settings.** When `CLAUDE_CONFIG_DIR` is set in the process environment and
  non-empty, Proxenos requires it to be an absolute path without `..` components (refusing relative
  paths or `..` rather than silently falling back) and uses `<CLAUDE_CONFIG_DIR>/settings.json`
  directly, matching Claude Code's documented user configuration directory. When `CLAUDE_CONFIG_DIR`
  is unset or empty, Proxenos uses `<HOME>/.claude/settings.json`
  (`%USERPROFILE%\.claude\settings.json` on Windows). Both `integrate` (including `--remove`) and
  `doctor` apply the same rule. In that `settings.json`, Proxenos writes
  `extraKnownMarketplaces.proxenos` (with
  `source: { source: "directory", path: "<marketplace_dir>" }`) and
  `enabledPlugins."proxenos@proxenos": true`, preserving all unrelated keys and key ordering (via
  `serde_json`'s pure-Rust `preserve_order` feature) and preserving an existing file's Unix
  permissions. When `settings.json` is a symlink, Proxenos resolves the final target and writes
  atomically in the target's directory so the symlink stays a symlink; dangling or looping symlinks
  are refused without modifying anything. If `settings.json` (or its symlink target) already
  existed, a verbatim backup is saved to `<state_dir>/integrate/backups/claude-code-settings.json`
  (mode `0600` on Unix) before the first edit; an existing original backup file is never overwritten
  while an integration has not been removed.
- **Manifest and ownership rules.** `<state_dir>/integrate/manifest.json` (`schema_version: 1`)
  records per-client ownership under `clients."claude-code"`: `pending` (set while an integrate is
  in flight), `marketplace_dir`, `binary_path`, `settings_path`, whether Proxenos created
  `settings.json` and the two container objects, whether `settings.json` was a symlink
  (`settings_is_symlink` and `settings_symlink_target`), the optional `backup_path`, the optional
  `settings_written_sha256`, the exact JSON values written under `entries`, the generated `files`,
  and the list of directories created by the integration, `created_dirs`.
  - After ensuring only `<state_dir>/integrate` exists to hold the manifest, `integrate` records
    every directory about to be created (`<state_dir>/integrate`, the settings parent directory, the
    marketplace tree, and `backups` when a backup is needed) in `created_dirs` and writes
    `manifest.json` with `pending: true` before taking any backup, creating the settings or
    marketplace directories, or writing plugin files or `settings.json`. It then takes the backup
    (if needed), creates the planned directories, writes the plugin files and `settings.json`, and
    finally commits `manifest.json` with `pending: false`. A failure during the pending manifest
    write therefore leaves no backup, settings directory, or marketplace directory behind, and a
    failure afterwards leaves every planned directory owned by the pending manifest so both
    `--remove` and a later `integrate` recover cleanly without stranding entries or directories as
    foreign.
  - Re-running `integrate claude-code` is idempotent and updates `.mcp.json` and `binary_path` when
    the binary moves, keeping the original backup and creation flags. If a rerun rewrites
    `settings.json` (for example to heal a deleted managed entry), byte-exact restore eligibility
    (`settings_written_sha256`) is cleared so a later `--remove` edits semantically and never
    overwrites later edits with an older backup.
  - If `extraKnownMarketplaces.proxenos` or `enabledPlugins."proxenos@proxenos"` already exists
    without a matching manifest record, or if `<state_dir>/claude-marketplace` already exists and is
    not recorded as ours, `integrate` refuses with exit code 1 and changes nothing. It also refuses
    to overwrite an entry the user edited after `integrate`, and both rerun and `--remove` refuse
    with exit code 1 without modifying anything if the current resolved settings path differs from
    `settings_path` recorded in the manifest (for example when `HOME`, `USERPROFILE`, or
    `CLAUDE_CONFIG_DIR` changes under the same `<state_dir>`), or if `settings.json` now resolves
    to a different symlink target than the one recorded at integrate time.
  - `integrate claude-code --remove` restores the original backup bytes verbatim only when
    `settings.json` is still byte-for-byte identical to what the backup-taking `integrate` wrote
    (matching `settings_written_sha256` in the manifest) and a backup exists; otherwise it edits
    semantically, removing only entries that still match the manifest's recorded values so newer
    user edits are preserved. `integrate` normalises the file's formatting when writing; `--remove`
    restores the original bytes when nothing has changed since. It removes only files recorded in
    the manifest and its backup, deletes `settings.json` only if Proxenos created it, it is not a
    symlink, and no keys remain, deletes recorded directories in reverse order only when empty, and
    is idempotent when already removed. If the user modified a managed entry in `settings.json`,
    `--remove` refuses to delete that entry, reports it on stderr, and exits 1.
- **`proxenos doctor [--json]`.** Reads back the Claude Code registration (`settings.json` through
  `marketplace.json`, `plugin.json` and `.mcp.json`), fails if the registered executable does not
  exist, and warns if an executable `proxenos` on `PATH` resolves to a different binary (each
  hinting to re-run `proxenos integrate claude-code`); checks `<state_dir>` with the same
  `state::is_private_dir` predicate as D19 (via `fs::symlink_metadata`: a real directory and not a
  symlink, owned by the current effective UID with exact mode `0700` on Unix; a real directory and
  not a reparse point on Windows), warning when it does not exist yet and failing otherwise;
  inspects each provider CLI using D7 discovery and reports the recognised version or the
  probe failure; and runs an MCP stdio handshake (`initialize`,
  `notifications/initialized`, `tools/list`) against the registered command and args. The handshake
  spawns the child via D6's platform layer (Unix session/process group, Windows kill-on-close job)
  and caps each response line at 1 MiB, with spawn and exchange bounded by one deadline (10 seconds
  by default). Doctor ends the handshake by closing standard input and waiting briefly (up to 2
  seconds, inside the same deadline) for the server to exit on its own before using D6's stop
  signals and `finish_reap`'s 2-second reap limit so the child and its descendants are stopped. Output is text by default or
  schema-versioned JSON with `--json`, with each check reported as `ok`, `warn`, or `fail`; exit
  status is 0 when no check fails and 1 otherwise.
  The `cli.<provider>` checks run the D1 version probe, which waits for native spawn to return
  ([ADR 008](adr/008-the-deadline-starts-after-spawn-returns.md)), and doctor waits for all six
  before any handshake, so a stalled spawn delays the report past the probe's ten-second cap. On
  Unix, if doctor exits while its handshake child's `exec` is stalled, the server can start
  afterwards, as for D9's reads.

After `state_dir.permissions`, `catalog.overlay` checks the separate user configuration
file (D8). It reports `ok` for a missing, current or undated valid file. It reports `warn`
for an unavailable configuration root, an invalid or unreadable file, or a valid file older
than the embedded snapshot. Older valid files still apply. The diagnostic explains that
`catalog.json` must be a regular file when the leaf is a symlink or reparse point.
Doctor lists the embedded role names (D15), in the `roles` array with `--json`.

Codex CLI registration uses `proxenos integrate codex [--remove]`. It works on the user
`config.toml` under `CODEX_HOME` or the default `~/.codex` directory. Proxenos registers the
absolute path of the invoked binary as `mcp_servers.proxenos.command` and the arguments
`["mcp", "--client", "codex"]` as `mcp_servers.proxenos.args`, the stdio configuration described
in the [Codex MCP documentation](https://learn.chatgpt.com/docs/extend/mcp?surface=cli#configure-with-configtoml).
Codex CLI 0.172.0 read back these fields from isolated profiles on macOS and Windows, including
paths with spaces and non-ASCII characters. On Linux it resolved a relative `CODEX_HOME` from
the working directory and refused an explicit directory that did not exist. These checks
loaded the configuration without starting a provider turn.

The integration uses the existing manifest schema and keeps Codex ownership separately under
`clients.codex`. A shared advisory lock serializes updates to the manifest by this version of
Proxenos. It lives beside `<state_dir>` when the parent permits creation. With a pre-existing
state directory under a read-only parent, Proxenos creates the lock inside that directory and
reuses it on later runs. The lock file remains after the last removal. Proxenos updates or removes
the Codex entry only while it matches the recorded command and arguments. Proxenos preserves other MCP registrations and
their comments, and keeps a symlinked `config.toml` in place while editing its resolved target.
It records the resolved configuration directory and refuses later operations if that path
changes. Each client keeps a record of any integration-created directories
shared with the other, allowing the last removal to clean up the empty directories.
It saves the original configuration to `<state_dir>/integrate/backups/codex-config.toml`
when taking ownership of an existing file. Removal restores that backup if the configuration
still matches the bytes written when the backup was taken. Otherwise it removes the owned entry
pointwise. An interrupted write is recoverable using the pending manifest.

Antigravity CLI registration uses `proxenos integrate antigravity [--remove]`. Measured on `agy`
1.5.21 on macOS (2026-12-01), `agy mcp` persists global stdio server entries in
`<HOME>/.gemini/config/mcp_config.json` (inferred `%USERPROFILE%\.gemini\config\mcp_config.json`
on Windows from `USERPROFILE`; not measured with `agy` on Windows). Legacy
`~/.gemini/antigravity/mcp_config.json` is not read or migrated by Proxenos.
`~/.gemini/antigravity-cli/mcp/<server>/` caches per-session tool schemas when a session connects.
`HOME=/nonexistent-... agy mcp list` confirmed that `agy mcp` reads the home directory directly and
ignores `ANTIGRAVITY_GEMINI_DIR`.

Proxenos edits `mcpServers.proxenos` directly in `mcp_config.json` rather than shelling out to
`agy mcp add/remove/list` because the CLI route cannot satisfy D10's ownership and backup rules:

- `agy mcp add` ("Add or update an MCP server configuration") overwrites an existing entry and
  creates no backup in `<state_dir>/integrate/backups/`, so Proxenos could neither save original
  bytes before the first edit nor restore them verbatim on `--remove` without already coupling to
  the file path.
- `agy mcp list` exposes no `--json` flag and prints a space-aligned table (`NAME`, `TYPE`,
  `STATUS`, `COMMAND/URL`) that omits server fields such as `env`, `disabledTools`,
  `timeoutSeconds`, and `tools`, and concatenates `command` and `args` with spaces (making
  space-containing executable paths ambiguous). It therefore cannot detect post-integrate edits or
  foreign fields before overwriting or removing an entry.
- Direct file management keeps the same atomic write, symlink-target preservation, file mode
  preservation, pending manifest recovery, and `PATH`-independence as `claude-code` and `codex`.

Proxenos resolves `<HOME>/.gemini/config` and `<HOME>/.gemini/antigravity-cli` through existing
directory links (matching Codex's default-directory binding). Install and removal check both
paths against their ownership records and reject retargeted or dangling directory links.
They compare existing files by filesystem identity to reject aliases, including hard links and
alternate path spellings on case-insensitive volumes. They read Antigravity settings as bounded regular files (up to
1 MiB, non-blocking on Unix so special files such as FIFOs fail closed instead of hanging), checks
that serialized output stays within 1 MiB before writing, and requires strict, value-lossless JSON
(refusing JSONC comments, trailing commas, UTF-8 BOMs, duplicate keys, and numbers that do not
round-trip losslessly before writing anything; semantic edits may reformat whitespace while
preserving key order and all JSON values, and verbatim byte restoration uses the verified backup
when unchanged). Both files and their recorded backups are validated before either file is modified
during install or `--remove`. The shared `manifest.json` keeps its existing unrestricted size.
Proxenos checks private state directories and opens the manifest without following symlinks or
Windows reparse points. On Unix it checks the open file's ownership and mode before reading.
The Antigravity integration writes
`mcpServers.proxenos` in `mcp_config.json` with `command` set to the invoked absolute binary path
and `args` set to `["mcp", "--client", "antigravity"]`, records ownership under
`clients.antigravity`, saves any pre-existing `mcp_config.json` verbatim via atomic no-clobber
creation to `<state_dir>/integrate/backups/antigravity-mcp-config.json`, preserves unrelated keys
and key order, and restores the verified non-symlink backup verbatim on `--remove` while the file matches the
bytes Proxenos wrote when taking the backup. Otherwise it edits semantically and removes at most
one owned `"mcp(proxenos/*)"` rule copy. Install and removal refuse a recorded Antigravity backup
with changed contents or one replaced by a symlink or directory. The Claude Code and Codex
backup protocols above still apply to those clients.

For headless `agy -p`, Proxenos also manages `"mcp(proxenos/*)"` in `permissions.allow` inside
`~/.gemini/antigravity-cli/settings.json` (inferred `%USERPROFILE%\.gemini\antigravity-cli\settings.json`
on Windows; not measured with `agy` on Windows). Measured on macOS `agy` 1.5.21 (2026-12-01),
headless `agy -p` without `"mcp(proxenos/*)"` in `permissions.allow` reports `"auto-denied …
headless mode cannot prompt"` with empty output, exit code 0, and status `SUCCESS` (a silent false
success). `integrate antigravity` backs up any pre-existing `settings.json` verbatim to
`<state_dir>/integrate/backups/antigravity-cli-settings.json` with a recorded SHA-256 digest, adds
`"mcp(proxenos/*)"` idempotently without claiming ownership when the rule already existed, refuses
non-object `permissions` or non-array `permissions.allow`, and removes only the owned rule and
created containers (`allow`, `permissions`, `settings.json`, and empty directories) on `--remove`.
Proxenos writes a pending ownership record with the expected SHA-256 digests before publishing
either new backup. If backup creation is interrupted, install or `--remove` can identify a backup
that already matches the pending record. Proxenos stages and flushes both replacement files before
revalidating their logical parent links, leaf targets, bytes, and Unix file mode. It publishes only after those checks
pass. Each replacement is atomic on its own. The two configuration files cannot be committed
together, and edits by another process can still race the final checks. If a commit fails, one
file may already have changed. The error says so and the ownership record stays available for
a retry of install or `--remove`. When a check fails before either commit, Proxenos rolls back
the pending install and removes new backups whose contents it can verify. Antigravity backup
operations use a real directory with private ownership and permissions on Unix. On Windows the
directory check rejects reparse points.

Before removing its CLI permission rule, Proxenos records the expected contents before and after
the change as digests, with an absent destination recorded for deletion. A retry applies the
same planned change when the original file is still in place. If the file already matches the
result, it proceeds to cleanup and preserves any separate copy of the permission rule. A different
file causes the retry to refuse the operation. Finish the pending removal before reinstalling.

When Antigravity is integrated, `doctor` checks the recorded MCP configuration path for the
handshake. Its read-only `antigravity.permissions` check inspects the current CLI settings path.
The permissions check reports `ok` when `"mcp(proxenos/*)"` is present in
`permissions.allow` (noting that a matching `permissions.deny` rule can still block MCP tools) and
warns (never failing the run and never printing the settings file's contents) when that file is
missing, unreadable, a non-regular file, malformed JSON, or lacks `"mcp(proxenos/*)"`. Antigravity
enforces a 3-minute (180 s) MCP tool-call cutoff; callers running longer delegations from `agy`
should pass `wait: false` and poll with `await` (issue #123).

Doctor checks `<state_dir>` privacy and integration state/manifest safety before trusting recorded
clients or launching any MCP handshake; if `<state_dir>` or `<state_dir>/integrate` fails privacy
checks or `manifest.json` is not a private regular file, `doctor` fails `integration.manifest` and
skips handshake execution. Otherwise it reports registration and handshake checks for each recorded
supported client (`claude-code`, `codex`, `antigravity`), checks the catalogue overlay, and probes
provider CLIs once (probing `agy --version` separately under `cli.antigravity`). Without any
recorded `codex` or `antigravity` client, it still checks the legacy Claude Code registration.
Managed Codex and Antigravity registrations must match their ownership records before doctor
launches the configured MCP server binary directly for the handshake (`antigravity.handshake` runs
`proxenos mcp --client antigravity` directly rather than starting `agy`).

What this cannot do:

- Claude Code reads `settings.json` and local marketplace plugins only when it starts; running
  `integrate` or `--remove` does not reload a Claude Code session that is already open.
- Replacing the binary at its registered path leaves the running MCP server on its old version.
  Restart the client or reconnect that server if the client supports it. A running Windows
  server can prevent replacing `proxenos.exe`. Close the clients using it first, or, if Windows
  permits renaming the running file, keep it under a backup name and install the new file at the
  registered path. The client needs a new server process to pick up the replacement.
- Proxenos reads `CLAUDE_CONFIG_DIR` from the process environment only, not from an `env` block
  inside another Claude Code settings file (such as user or managed settings).
- A registration follows the `CLAUDE_CONFIG_DIR` it was made with. If the variable changes between
  `integrate` and `--remove`, both refuse because the settings path changed; run `--remove` again
  with the value used at `integrate` time to take the registration out.
- Claude Code can rewrite `settings.json` during a session, so Proxenos's read-modify-rename can
  lose a change Claude Code made concurrently; Proxenos does not lock `settings.json`, because Claude
  Code would not honour our lock.
- Preserving the invoked symlink path keeps package-manager shims working across upgrades only when
  `proxenos integrate <client>` was run through that stable symlink; invoking a versioned binary
  directly still pins that versioned path until `integrate` is run again (which `doctor` warns about
  when `proxenos` on `PATH` diverges).
- `doctor`'s handshake proves that the registered binary starts and speaks MCP with the configured
  arguments; it does not prove that the client CLI itself loaded the plugin or configuration or
  that its own discovery and policy checks will accept it.
- For Codex, the handshake starts the command directly from the inspected user configuration.
  It cannot establish the effective registration after trusted project configuration, command
  line overrides, or managed policy are applied.
- For Antigravity, an already-open `agy` session does not reload `mcp_config.json` or
  `settings.json` when `integrate` or `--remove` runs, and Proxenos neither reads nor migrates
  legacy `~/.gemini/antigravity/mcp_config.json`. `proxenos integrate antigravity` and `--remove`
  require strict, value-lossless JSON in `mcp_config.json` and `settings.json`: although `agy`
  1.5.21 accepts JSONC comments (`//`, `/* */`), trailing commas, and a UTF-8 BOM, Proxenos refuses
  non-strict JSON, duplicate keys, and non-round-tripping numbers cleanly with a strict-JSON error
  hint rather than stripping comments or losing values (semantic edits may reformat whitespace,
  whereas unchanged files restore the verified backup verbatim). An otherwise exact owned
  `mcpServers.proxenos` entry with `"disabled": false` or without `"disabled"` (`agy mcp enable
  proxenos`) is treated as owned; an otherwise exact owned entry with `"disabled": true` (`agy mcp
  disable proxenos`) is refused by `integrate` and reported by `doctor` as a distinct disabled
  registration failure, while `integrate antigravity --remove` still removes it. `doctor` inspects
  only the global `<HOME>/.gemini/config/mcp_config.json` and read-only
  `~/.gemini/antigravity-cli/settings.json` (and cannot rule out a matching `permissions.deny`
  entry overriding `permissions.allow`); it starts Proxenos directly for the handshake while
  separately probing `agy --version`, so it does not start `agy` itself and cannot detect conflicts
  with plugin or workspace MCP configurations or verify whether `agy` forwards depth markers
  (`PROXENOS_DEPTH`, `CLAUDE_DELEGATOR_*_DEPTH`) to stdio servers.
- External writers (`agy`, Codex, or manual editors) do not honour Proxenos's integration lock.
  For Antigravity, revalidating logical parent links, leaf symlink targets, and file bytes
  immediately before replacing or unlinking (after staging replacement bytes) closes the window
  across inspection and serialization, but a residual race remains between that final check and the
  atomic `rename` or `unlink`. For `config.toml` and `settings.json`, an external edit can race the
  read and atomic replacement. The integration lock coordinates Proxenos processes
  sharing a state directory while its path and permissions are stable.
- An entry edited by hand after `integrate` is reported and left untouched by
  both `integrate` and `--remove`, never forced or overwritten.
- On Windows, Unix mode bits do not apply; `<state_dir>` relies on the user profile's `%LOCALAPPDATA%`
  ACLs rather than `0700`/`0600` modes.

### D11. Releases are built and signed as Iris's are

Six targets: `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl` (statically linked),
`x86_64-apple-darwin` and `aarch64-apple-darwin`, and `x86_64-pc-windows-gnu` and
`aarch64-pc-windows-gnullvm`. GoReleaser v2.20.0 builds them with its Rust builder through Cargo's
alias `auditablezigbuild` (`cargo auditable zigbuild --release --locked`, without
`--features test-tools`, using pinned Zig 0.17.1, `cargo-zigbuild` 0.24.1 and `cargo-auditable`
0.7.7). `Cargo.toml` strips release symbols and enables thin LTO while keeping `panic = "unwind"`,
so handler panic catching (D4) stays intact. On `aarch64-pc-windows-gnullvm`, `libunwind` is linked
explicitly for that unwind runtime. `cargo-auditable` embeds each target's linked crate graph inside
the binary so that Syft 1.54.0 catalogs target-specific Rust crates into each archive's SPDX JSON
SBOM. On Windows targets (`windows-msvc`, `windows-gnu` and `windows-gnullvm`), `build.rs` uses
the pure-Rust COFF writer in `src/winres.rs` (no `rc.exe`, `windres`, or C compiler) to link a
deterministic `.rsrc` object into `proxenos.exe` only (`RT_ICON` and `RT_GROUP_ICON` from
`assets/proxenos.ico`, plus `RT_VERSION` `VS_VERSION_INFO` with version and description from
`Cargo.toml` and `LegalCopyright` from the copyright line in `NOTICE`) before Authenticode signing.
The binary pulls that object in with a `#[link]` attribute compiled only
for the real executable (`cfg(not(test))`). `cargo::rustc-link-arg-bin` is not used, because it
also links the object into the bin's unit-test executable. `proxenos-stub` and `compare_init` do
not receive it. The build script tracks `NOTICE` and `Cargo.toml` as input files. Cargo does not
treat an edit to `description` as a change to the variables named by `rerun-if-env-changed`, so a
manifest-only description edit would otherwise leave the version resource stale.
The writer rejects a count, length or offset that does not fit in its field, including more than
65535 relocations. It checks that count (one relocation per icon image, plus the group and version
resources) and the COFF sizes before it allocates the `.rsrc` section. It does not emit the COFF
extended relocation record, so an icon set that needs more relocations fails the build instead of
being truncated. Each archive holds
`proxenos` (or `proxenos.exe`), `LICENSE` and `NOTICE` with fixed
`root:root` ownership and the commit timestamp. `.goreleaser.yaml` sets `release: disable: true` and
defines no `signs:` block so a local `goreleaser release` with a personal token cannot create a
release or sign outside the workflow.

Compilation and signing are separated across jobs so Cargo build scripts never see signing
credentials or GitHub write tokens. There is **no `v*` tag-push trigger**: a pushed tag executes the
workflow YAML from the tagged commit, so an unmerged tagged commit could skip tag checks and request
signing secrets. Instead, a release starts only via `workflow_dispatch` on branch `main` with a
non-empty `version` input (e.g. `0.1.0`). Branch `main` is guarded by GitHub ruleset `28030033`
(pull request, the four required CI checks, no force push, no deletion); tag ruleset `release tags`
(`28073662`) blocks updating and deleting `refs/tags/v*` with no bypass, and tag ruleset
`release tag creation` (`28075912`) blocks creating `refs/tags/v*` with a bypass for the repository
admin role (which the owner's publication of the draft uses to create the tag). All seven Certum and
Apple secrets live in the GitHub `release` environment, whose deployment policy allows **only branch
`main`** and requires review by the owner. The four signing jobs (`sign-macos` and `sign-windows`
in `release.yml`, and `sign` in each signing proof) and `publish-crate` use `environment: release`.
One release needs **three** approvals in sequence. The owner approves `sign-macos`, then
`sign-windows` after Apple notarization and `verify-macos`, then `publish-crate` after making the
GitHub release public.

Downloaded release tools (`goreleaser` v2.20.0 for Linux x86-64 and macOS universal `Darwin_all`,
`syft` v1.54.0 for Linux amd64 and macOS arm64, and `cosign` v3.1.4 for Linux amd64) are fetched
directly via `curl --proto '=https' --tlsv1.2` without third-party installer actions and verified
against repository-pinned SHA-256 digests for both the downloaded tarball (before unpacking) and the
extracted binary (before execution). `ssign` is built from a pinned commit (`Le-Syl21/ssign`, `--locked`) in a
credential-free job; its SHA-256 is recorded there and re-checked in `sign-windows` as a **transit
integrity** check across the artifact handoff within the same workflow run, not a pre-established
reproducible digest.

The pipeline **never pushes a git tag**. Because no tag exists when the release builds run, the build
jobs set `GORELEASER_CURRENT_TAG=v<version>`, verify a clean working tree explicitly
(`git status --porcelain`), and run `goreleaser build --clean --parallelism=1 --skip=validate`.
GoReleaser reads `GORELEASER_CURRENT_TAG` for its release metadata while `--skip=validate` skips
only the exact-tag `git describe` check without introducing snapshot version suffixes. `publish`
creates a **draft** GitHub release with `tag_name: v<version>` and `target_commitish` set to the
dispatched commit SHA; GitHub creates the git tag only when the owner publishes that draft.

In `.github/workflows/release.yml`, a `workflow_dispatch` on `main` in `mateusz-klatt/proxenos` with
a non-empty `version` input runs:

- **Release check (`check-release`, `ubuntu-latest`, `contents: read`)**: verifies exact
  case-sensitive repository and `refs/heads/main`, validates SemVer `version` against `Cargo.toml`,
  and fails early if tag `v<version>` or any published release visible to `contents: read` already
  exists.
- **Certum signer (`signer`, `ubuntu-latest`, `contents: read`)**: builds pinned `Le-Syl21/ssign`
  from source with `--locked` and no credentials, recording and outputting its SHA-256 for transit
  integrity.
- **Credential-free builds (`build-macos` on `macos-latest`, `build-linux-windows` on
  `ubuntu-latest`, `contents: read`)**: verify the pinned `goreleaser` tarball and binary SHA-256
  digests, pin `GORELEASER_CURRENT_TAG=v<version>`, check tree cleanliness, build the binaries with
  `goreleaser build --clean --parallelism=1 --skip=validate` and no secrets, check Mach-O/ELF/PE
  architectures, static Linux linking and `--version`, upload unsigned binaries as 1-day artifacts,
  and output every binary's SHA-256 digest.
- **macOS signing and notarization (`sign-macos`, `macos-latest`, `environment: release`,
  `contents: read`)**: checks exact repo and `refs/heads/main`, verifies the unsigned macOS binary
  digests from `build-macos` before signing without running Cargo, writes decoded `developer-id.p12`
  and `AuthKey.p8` with mode `0600` at creation time and deletes both files alongside the temporary
  keychain in an `EXIT` trap, signs both binaries with native `codesign` (hardened runtime and
  secure timestamp), submits each to Apple with `xcrun notarytool --wait`, requires JSON
  `status == "Accepted"`, and outputs both signed binary SHA-256 digests.
- **Pre-packaging macOS verification (`verify-macos`, `macos-latest`, no permissions, no secrets)**:
  verifies the signed macOS binary digests from `sign-macos`, checks both bare binaries with
  `codesign` and `spctl` against the pinned Developer ID identity, and runs the arm64 binary with
  `--version` before `sign-windows` runs.
- **Windows signing (`sign-windows`, `ubuntu-latest`, `environment: release`, `contents: read`)**:
  runs only after `verify-macos` passes, checks exact repo and `refs/heads/main`, verifies the
  `ssign` transit digest and both unsigned Windows binary digests from `build-linux-windows`, runs
  `ssign` with `XDG_RUNTIME_DIR` pointing at a step-private directory under `$RUNNER_TEMP` (removed
  by an `EXIT` trap on step exit, including on failure, so `ssign`'s reusable OAuth session cache is
  not left on disk), signs both Windows executables in separate `ssign` processes with a
  five-variable environment allowlist, suppressed stdio and a five-minute timeout without running
  Cargo, and outputs both signed Windows binary SHA-256 digests.
- **Packaging and SBOMs (`package`, `ubuntu-latest`, `contents: read`, no secrets)**: verifies the
  pinned `syft` tarball and binary digests and all six binary SHA-256 digests (two Linux, two signed
  macOS, two signed Windows), packs all six archives deterministically (`root:root`, commit
  timestamp, `LICENSE` and `NOTICE`), generates a Syft SPDX JSON SBOM for each archive asserting
  the `rmcp` version from `Cargo.lock` and target-specific `windows-sys`, writes the 12-subject `checksums.txt`, and
  uploads **one** shared `release-bundle` artifact together with `checksums.txt`'s SHA-256.
- **Final archive verification (`verify-macos-archives` on `macos-latest` and `verify-windows` on
  `windows-latest`, parallel, no secrets)**: `verify-macos-archives` has no permissions.
  `verify-windows` has `contents: read` only so it can load `assets/proxenos.ico`; that token
  cannot write. Both jobs download that same shared
  `release-bundle` artifact ID, reject any extra files, subdirectories or symlinks, check
  `checksums.txt`'s SHA-256, verify their platform's final archives against `checksums.txt`, inspect
  archive members and headers, enforce exact tar member metadata on macOS (`0755` for `proxenos`,
  `0644` for `LICENSE` and `NOTICE`, `root:root`, uid/gid `0`, no setuid/setgid/sticky bits, and no
  PAX extended headers or attributes), compare each embedded executable's SHA-256 against its own
  signing job (`sign-macos` or `sign-windows`), check `lipo -archs` (`x86_64` for amd64 and `arm64`
  for arm64) on macOS and PE machine types on Windows, natively verify signatures (`codesign` and
  `spctl` against the pinned Developer ID on macOS; `signtool` and `Get-AuthenticodeSignature`
  against the pinned Certum thumbprint on Windows), check the Windows version strings, and require
  the extracted executable's `GRPICONDIR` to name every frame of `assets/proxenos.ico` with the
  same width, height, colour count, planes and bit count, a zero reserved byte, and matching
  `RT_ICON` bytes. Windows selects a frame from that group metadata. They run the native binary
  with `--version` and output the verified
  `checksums.txt` SHA-256. Both jobs must pass before publication runs.
- **Checksum signing, provenance and draft release (`publish`, `ubuntu-latest`, `contents: write`,
  `id-token: write`, `attestations: write`, no Cargo, no `environment: release`)**: runs isolated
  Python (`python3 -I`) from outside the downloaded bundle directory, downloads the same shared
  `release-bundle` artifact ID, rejects any unexpected entry (including subdirectories and symlinks),
  asserts `checksums.txt`'s SHA-256 equals both `verify-macos-archives` and `verify-windows` outputs
  and matches all 12 subject files, inspects all six final archives before signing to enforce the
  packager's member metadata (on all four `ustar` `.tar.gz` archives: mode `0755` for `proxenos`,
  `0644` for `LICENSE` and `NOTICE`, `root:root`, uid/gid `0`, no setuid/setgid/sticky bits, and no
  PAX extended headers or attributes; on both `.zip` archives: exact `external_attr` mode metadata
  `0755` for `proxenos.exe` and `0644` for `LICENSE` and `NOTICE`, with no special or symlink bits)
  and to confirm each embedded executable's SHA-256 matches its own build or signing job
  (`build-linux-windows`, `sign-macos`, or `sign-windows`) so any cross-architecture or target swap
  is caught before signing, checks **before** `cosign` signing and provenance attestation that
  neither tag `v<version>` nor any release (draft or published) exists, verifies the pinned `cosign`
  SHA-256, signs `checksums.txt` keylessly (`checksums.txt.sigstore.json`), records GitHub build
  provenance (`actions/attest-build-provenance` with `subject-checksums`) for the **12 archive and
  SBOM files listed in `checksums.txt`** (not `checksums.txt` itself), creates a new **draft**
  release (`tag_name: v<version>`, `target_commitish: <dispatched sha>`, `prerelease` when `version`
  contains a SemVer pre-release part), verifies draft state by numeric release ID, uploads all 14
  assets to that numeric draft ID, re-verifies draft state, `prerelease` flag and all 14 uploaded
  asset SHA-256 digests, and prints the expected 14-asset `(name, sha256:<digest>)` list together
  with the copy-ready verification and `PATCH` publication commands (real release ID, tag,
  `prerelease` value and dispatched commit SHA) in the run summary.
- **Source crate publication (`publish-crate`, `ubuntu-latest`, `environment: release`,
  `contents: read`, `id-token: write`)**: waits for `publish` to succeed and for the owner's
  approval. It verifies that the exact GitHub release ID is public under `v<version>`, checks out
  that tag and verifies its commit equals the dispatched SHA. It reads the crates.io sparse index
  and fails if `proxenos` already has that exact version, including a yanked version, or if the
  lookup fails. The official crates.io auth action exchanges GitHub's OIDC identity
  (`mateusz-klatt/proxenos`, `release.yml`, environment `release`) for a short-lived publish token.
  With the toolchain pinned in `rust-toolchain.toml`, `cargo publish --locked` uploads the
  `proxenos` source package selected by `Cargo.toml`'s `include` allowlist. Only the publish step
  receives the token as `CARGO_REGISTRY_TOKEN`.

Publishing the draft: the owner does **not** click **Publish** in the GitHub UI (a writer could have
changed a pending draft's `target_commitish`, `prerelease` flag, or assets without creating the tag
ref). Before publishing, the owner runs three checks:

1. `git ls-remote origin 'refs/tags/v<version>'` — must return **empty** (do not compare SHAs: an
   annotated tag returns the tag object's SHA rather than the commit SHA).
2. `gh api repos/mateusz-klatt/proxenos/releases/<draft-id>` — must show `"draft": true`, the
   expected `"prerelease"` (`true` iff `<version>` has a SemVer pre-release part), `"tag_name":
   "v<version>"`, and `"target_commitish": "<dispatched-sha>"`.
3. Fetch all remote asset digests via `gh api --paginate
   repos/mateusz-klatt/proxenos/releases/<draft-id>/assets --jq '.[] | "\(.name)  \(.digest)"' |
   LC_ALL=C sort` and diff against the 14 expected `(name, sha256:<digest>)` pairs printed in
   `publish`'s summary (including `checksums.txt` and `checksums.txt.sigstore.json`); the diff must
   be empty.

Publication is then one owner-authorised API request that sets every field explicitly (`<true|false>`
derived from whether the validated SemVer has a pre-release part):

```sh
gh api -X PATCH repos/mateusz-klatt/proxenos/releases/<draft-id> -F draft=false -F prerelease=<true|false> -f tag_name=v<version> -f target_commitish=<dispatched-sha>
```

After the `PATCH` succeeds, the owner approves **Publish crate to crates.io** in the same run.
If the crate job fails for a transient reason, the owner can rerun the failed job. A fresh dispatch
for the same version would fail because the GitHub tag and release already exist.

Consumer verification: verify `checksums.txt` with:

```sh
cosign verify-blob \
  --bundle checksums.txt.sigstore.json \
  --certificate-identity=https://github.com/mateusz-klatt/proxenos/.github/workflows/release.yml@refs/heads/main \
  --certificate-oidc-issuer=https://token.actions.githubusercontent.com \
  checksums.txt
```

Then verify downloaded archives and SBOMs against `checksums.txt`, and verify build provenance of
any of the 12 listed archive or SBOM files with `gh attestation verify <file> --repo
mateusz-klatt/proxenos`.

Partial-draft recovery: if `publish` fails after creating the draft release (leaving fewer than 14
assets), subsequent dispatches for that version fail closed because a draft for `v<version>` already
exists. Recover by finding the draft's exact numeric `<draft-id>` in the failed `publish` log or via
`gh api repos/mateusz-klatt/proxenos/releases`, confirming `"draft": true` and `"tag_name":
"v<version>"`, deleting only that draft with `gh api -X DELETE
repos/mateusz-klatt/proxenos/releases/<draft-id>`, and re-dispatching `release.yml` on `main`.

Pull requests touching the release files and manual `workflow_dispatch` runs of `release.yml` with
an empty `version` input exercise the six-target snapshot path across `macos-latest` and
`ubuntu-latest` with no secrets and read-only permissions, checking pinned tool tarball and binary
digests, static ELF linking, Mach-O and PE architectures, Windows `GRPICONDIR` icon groups,
archive members, target-specific SPDX crate metadata (including the version of `rmcp` pinned in
`Cargo.lock`) and the 12-subject `checksums.txt`. Two manual-only
signing-proof workflows (`.github/workflows/signing-proof.yml` for Windows/Certum and
`.github/workflows/macos-signing-proof.yml` for macOS) run only on `workflow_dispatch` on `main`,
separate compilation from signing, chain unsigned and signed SHA-256 digests across build, sign and
verify jobs, enforce exact case-sensitive `refs/heads/main` before signing in `environment:
release`, verify the signed binaries natively, retain artifacts for one day, and never publish.
Proxenos never updates itself.

What this cannot do:

- The Windows `GRPICONDIR` check compares each entry's width, height, colour count, planes, bit
  count and reserved byte, plus the image bytes, with `assets/proxenos.ico`. It does not ask
  Windows to paint the icon, and it cannot see a byte changed after the job has read the
  executable. The COFF writer refuses more than 65535 relocations before allocating `.rsrc` and
  cannot emit an extended relocation record, so an icon set that needs one fails the build. An
  icon set that fits in those fields is still written in full: the check is not a memory budget.
- The macOS binary is a bare Mach-O command-line executable, not an `.app` bundle: Finder shows
  the default Unix executable icon rather than a custom Proxenos icon (custom `com.apple.ResourceFork`
  extended attributes cannot travel inside D11's strict `ustar` tarballs and interfere with
  bare-binary `codesign` seals). For the same reason, the macOS binary is notarized but cannot be
  stapled: `stapler` accepts only `.app`, `.pkg` and `.dmg`, not a bare Mach-O executable. A first
  launch of a quarantined binary while offline may therefore be unable to confirm the notarization.
  On a real Mac `spctl -t install` reported "accepted, source=Notarized Developer ID";
  `spctl -t exec` rejects any bare command-line tool as "not an app", which is expected and says
  nothing about the signature.
- Ruleset `28030033` on `main` requires a pull request and the four CI checks, but
  `required_approving_review_count` is `0`. A session holding the owner's token can open a pull
  request, wait for green checks, merge it into `main` and dispatch `release.yml`. Saying `main` is
  protected therefore means protected by pull requests and CI checks, not by an independent
  approving reviewer.
- The `release` environment restricts deployments to branch `main` (enforced by GitHub) and names
  the owner as required reviewer, but the fleet's agents hold the owner's `gh` token and
  `can_admins_bypass` is enabled on the environment. Deployment approval is therefore an agreement,
  not an enforcement mechanism against a session holding the owner's token.
- Ruleset `release tag creation` (`28075912`) blocks other accounts and the Actions `GITHUB_TOKEN`
  from creating `refs/tags/v*`, but its repository-admin bypass also covers the owner's token, which
  the fleet's agents hold. Against sessions holding the owner's token, tag creation is therefore an
  agreement rather than enforcement.
- Between the owner's pre-publication checks (`git ls-remote`, `gh api .../<draft-id>`, and the
  14-asset digest diff) and the `PATCH` publication request there is no lock. Because the `PATCH`
  request sets `tag_name`, `target_commitish` and `prerelease` explicitly, an edit to those fields
  made in between is overwritten rather than inherited (and `release tag creation` blocks non-admin
  creation of the tag ref in between). However, the `PATCH` has no asset precondition: edits to
  draft assets made after the 14-asset digest comparison and before the `PATCH` executes remain a
  trust assumption.
- If `main` advances while a release is waiting on signing or approval and a newer commit modifies
  workflow files, creating the draft release targeting the earlier dispatched commit SHA with the
  Actions `GITHUB_TOKEN` can fail (operational limit). Recovery is to dispatch `release.yml` on
  `main` again (deleting any partial draft by numeric ID first if one was created).
- Because GitHub hides draft releases from tokens with only `contents: read`, `check-release`
  detects existing tags and published releases before compilation, whereas an existing draft for
  `v<version>` is detected only in `publish` (`contents: write`) — still before `cosign` signing and
  provenance attestation, though after compilation and platform signing.
- Checking `ssign`'s SHA-256 between `signer` and `sign-windows` verifies transit integrity of the
  artifact built in the same workflow run; it does not compare against a pre-established
  reproducible digest.
- Workflow logs, Rekor transparency entries for `checksums.txt`, GitHub build provenance
  attestations for the 12 listed files and one-day handoff artifacts are public before the draft
  release is published (the git tag itself is created only when the owner publishes the draft).
- GitHub release publication and crates.io upload are separate operations. A crate upload failure
  can leave the GitHub release public without a matching crate version. The sparse index check
  cannot reserve a version against a concurrent publisher. Once published, a crate version cannot
  be replaced or deleted by the publisher. Yanking it changes normal future dependency resolution
  while leaving existing lockfiles and downloads usable.
- Trusted Publishing verifies the workflow identity for the token exchange. It cannot certify that
  the crate reproduces the signed binaries. Cargo's package verification can run build scripts
  in the publish step while the short-lived registry token is in the environment.
- Restricting `ssign`'s child environment to five variables filters environment variables on a
  shared runner; it is not a process sandbox.
- Native signature verification checks valid signatures from the pinned identities; it does not
  establish Windows SmartScreen reputation, quarantined browser startup under macOS Gatekeeper, or
  execution of the Windows arm64 or macOS x86-64 binaries on runners of the other architecture.

Measured on 2026-11-25:

- CI on commits `1defff9` and `c2ab048` (following `45605931105` on `f98eed2` and CI on `6733350`):
  all seven CI checks passed — Linux, macOS and Windows CI, Sonar, and both `snapshot-darwin`
  (`macos-latest`) and `snapshot-linux-windows` (`ubuntu-latest`) — building all six targets with
  direct verified `goreleaser` and `syft` downloads over `--proto '=https' --tlsv1.2`, verifying
  static ELF output, Mach-O and PE architectures, archive contents, target-specific `cargo-auditable`
  SPDX crate metadata (including `rmcp 3.11.0`), native execution of the Linux x86-64 and macOS
  arm64 binaries, and a 12-subject `checksums.txt`.
- Locally on Linux x86-64 after the round-5 fixes: `actionlint` passed on all three release and
  signing-proof workflows; `goreleaser check` validated `.goreleaser.yaml` across all build-group
  settings; tagless `GORELEASER_CURRENT_TAG=v0.0.0 goreleaser build --clean --single-target
  --skip=validate` succeeded; a 4-target `PROXENOS_BUILD_GROUP=linux-windows` GoReleaser snapshot
  passed with verified static ELF/PE outputs, SPDX SBOMs listing `rmcp 3.11.0` and an 8-subject
  `checksums.txt`; `ustar` tar and ZIP metadata verification passed positively and rejected unsafe
  permissions, non-root ownership and both global and member PAX extended headers/ACLs; and the
  14-asset digest diff and `PATCH` summary commands were syntax- and behavior-checked locally.

Measured later, on GitHub from `main`: `macos-signing-proof.yml` (run 45805388849) and
`signing-proof.yml` for Windows (run 45806514690) succeeded on 2026-11-26, and the
`workflow_dispatch` release of 1.3.0 through `release.yml` (run 48595739451) on 2026-12-10.

Not measured: quarantined macOS Gatekeeper startup, and Windows SmartScreen.

### D12. Every line is tested, through the binary

- Line coverage is 100% on each platform for the code that platform compiles, enforced in CI.
- Behavioural tests start the compiled binary and speak MCP to it. Providers run against a stub
  CLI built from this crate, which records what it was started with.
- The `test-tools` feature enables tools used by the MCP tests, including a tool that panics.
  CI lints both feature configurations and combines their line coverage on each platform.
  Release binaries use the default feature configuration.
- During the migration, the same scenarios are replayed against claude-delegator 3.5.0 and the
  results compared, apart from a short list of intended differences.
- No test starts a real agent CLI or spends a model call.
- On an Intel Mac, local runs of the provider tests can fail because the stub under a provider
  name is killed with SIGKILL during exec while macOS AppleSystemPolicy is evaluating it. Which
  component sends the signal was not determined. It was measured on 2026-11-25 at
  14 to 21 failing runs in 30 to 50, with the stub unsigned or signed ad hoc, and was not
  reproduced outside `cargo test`. Proxenos does send SIGKILL in three cases: when it stops a child
  after a deadline, a cancellation or the grace after a terminal line, which ends as
  `timed_out`, `cancelled` or `after_terminal_line`; when it clears a
  group whose leader has already exited; and when a supervision is abandoned, which returns no
  result at all. None of these applies to the failures: the stub died 3 to 561 ms after spawn, as
  `exited` with signal 9, well before any deadline. Adding the terminal to System Settings →
  Privacy & Security → Developer Tools is expected to stop the evaluation, but that is not yet measured. CI on arm64
  macOS is unaffected. Tests that expect a failure assert its kind, so an unexpected kill cannot
  pass as an expected failure.

### D13. Migration

The order of work:

1. The contract, proven before it is multiplied. Both MCP lifecycles; the supervisor on Linux,
   macOS and Windows, with a test in which a grandchild tries to outlive its delegation; the
   result of D2; background delegations (D17) and accounting (D18); remembered settings (D19);
   the Codex and Antigravity providers; the Claude Code registration. All of it through the
   compiled binary against stub CLIs, at full coverage on three platforms.
2. The other four providers, and the comparison with claude-delegator.
3. `usage`, the catalogue and roles. The embedded catalogue and user overlay supply provider schema
   hints, optional user defaults and diagnostics. The implementation ships embedded roles with
   persisted replies (D15, D19). This staging remains pending owner acceptance under
   [ADR 001](adr/001-decisions-by-the-families-that-can-answer.md).
   Catalogue refresh follows once no-cost CLI discovery has been measured.
4. Registration for the other five clients, and `doctor`.
5. Releases.
6. The four hosts, one at a time.

The first version of this section ported all seven providers before the contract was proven. Both
reviewers of vote 4 wanted the contract tested before the remaining providers are ported; one
added that otherwise every provider would be written twice.

While both projects run on one host, Proxenos reads and sets claude-delegator's delegation-depth
variables for the six supported providers as well as its own, so that a chain passing through both
can stop when one of those markers reaches the nested server. For the same
migration compatibility, Antigravity's conversation-store lookup falls back to
`CLAUDE_DELEGATOR_AGY_CONVERSATIONS_DIR` when `PROXENOS_AGY_CONVERSATIONS_DIR` is unset or blank
(D5).

### D14. One crate

One crate, edition 2024, a pinned toolchain. Errors are typed at the boundaries and turned into an
exit status or an MCP result in one place. Diagnostics go to standard error. `unsafe` is denied
except in the platform modules of D6.

### D15. Roles are Proxenos's own text

Role texts are written for Proxenos, model-neutral, one per role, and embedded from `data/roles/`.
The optional `expert` field on every provider tool lists the available role names. A start may
omit `expert` and carry only `instructions`.

Guidance starts with the `mode` sentence, followed by the role text if selected, then any caller
`instructions`. Blank lines separate these sections. The task follows the guidance in the same
prompt for providers that take one argument, or in the task argument for providers with a separate
guidance channel (D5).

The `advisory` sentence is "Answer the request. Do not change files or run commands that change
state." It says what the mode asks of the work, not who receives the answer. The earlier sentence,
"Advise the caller and leave the workspace as you found it.", read to Grok like a task step in one
run. On 2026-12-06, Grok Unified 2.0.13 on Windows was given the prompt `Reply OK` once under each
sentence, with this repository as its working directory. Under the old sentence it first said it
would check what an Iris notice meant and then answered `OK`, after 23.5 s with 16,010 input,
71,424 cached input and 1,047 output tokens. Under the new sentence it answered `OK` after 8 s with
115 input, 19,968 cached input and 33 output tokens. The cached input differed, so the token counts
are not a same-context comparison. The run does not show which instruction files Grok loaded. It
was one smoke prompt per sentence on one provider, not a review task, and Codex was not
re-measured. The `implementation` sentence is unchanged.

The first three roles are the code reviewer (`code_reviewer`), the debugger (`debugger`) and the
claim verifier (`claim_verifier`), as the owner accepted for v0.2 on 2026-11-25. The rest of the
roster is undecided. Three families, in four answers, agreed in vote 2 on code review, debugging,
verification of claims, architecture, security and plan review, and on a redesigned
cross-discipline role. The strongest model of each family would ship the code reviewer, the
debugger and the claim verifier first. They did not agree on a scope analyst, a challenger or a
separate test role.

A role's text says what to do in `implementation` mode. The claim verifier is instructed to stay
advisory even in that mode, so it can assess the evidence independently of any fix. Proxenos cannot
enforce that independence or use role text to prevent writes and commands. The provider's `access`
mechanism applies as described in D5.

### D16. Progress is reported through Iris, when the caller asks

A caller may pass `coordination` with its Iris agent name. Proxenos then adds a reporting contract
to the delegation, and the provider reports its start, progress and end to that agent through its
own Iris session. Proxenos holds no Iris session and sends nothing itself. Without `coordination`,
or without Iris on the provider's side, the delegation runs the same and reports nothing. Iris
needs no knowledge of Proxenos.

A provider's message that it has finished is a cue to collect the result, not proof of it: a
provider can send it before it exits, or die without sending it. The result comes from Proxenos
(D17). The reporting contract asks for a line of status without the answer, so that the answer
need not reach the caller twice. A provider may still omit the message, or repeat the answer in
it.

### D17. A delegation can run in the background

With claude-delegator a client waits for a delegation to finish, so asking three providers means
three waits in a row, or a subagent for each that does nothing but wait. Claude Code now moves a
call that runs past two minutes to the background by itself, but as a task that its users found
opaque, that puts the whole answer into the context, and that dies with the session.

- An admitted start or reply with `wait: false` returns a handle after preflight succeeds and
  the server checks request cancellation and the call deadline at the handoff to a background
  task. A call with `wait: true` waits for the delegation's result, subject to the Antigravity
  client limit below. `wait` is true by default.
- `await` takes handles and a condition, any or all, and waits up to a limit set by the server:
  20 seconds. A client may give up sooner. When a wait runs out, no unfinished delegation is
  cancelled, and waiting longer is another call. `await` reports one state per handle: `running`,
  `finished`, `failed`, `cancelled`, `expired`, or `unknown`. A handle in any state other than
  `running` counts towards `any` and `all`. Reading an answer leaves it available for later calls
  within the retention limits.
- `cancel` requests a stop only for a running delegation. For an expired handle it returns
  `state: "expired"` and `cancel_requested: false`. Cancelling an `await` only stops the waiting.
- On a delegation's deadline, on `cancel`, or when the client closes the connection, the
  supervisor starts the stop that D6 describes, within D6's limits. On Linux and macOS a sampled
  crossing of a memory limit starts it too. On Windows the system refuses an allocation above the
  job's limit instead, and the CLI may carry on (D18).
- A server has three delegation slots. Each admitted start or reply occupies a slot from the
  start of preflight, including any wait to load saved session settings for a reply or to acquire
  a provider's per-host lock (D5; an admitted Antigravity background delegation waiting on
  `antigravity.lock` keeps its slot and reports `state: "running"` on `await`). Three replies
  blocked in preflight, or one running and two queued Antigravity delegations, can fill all three
  slots and cause a fourth start or reply (for any provider) to immediately receive `busy` (D2)
  for either value of `wait`. There is no general admission queue above the three server slots:
  such a queue would add a handle state and a wait hidden from the caller.

The refusal follows the count over votes 3 and 6: eight of nine positions chose it, and one a
short queue. Owner decision (2026-11-25): `await` waits up to 20 seconds; this limit is now final.
Earlier, vote 6 had four positions for 20 seconds alongside longer proposals from 45 to 120 seconds,
starting at the low end because a longer wait can run past the limit that a client is configured
with for one call (the shortest default that a client's documentation gives is 60 seconds).

Full background results are kept in process memory, up to 16 results and 1 MiB of serialized
result JSON ([ADR 011](adr/011-background-results-are-kept-until-read.md)). A result nobody has
read yet is kept for at most four hours from completion. Once an `await` has returned it, it is
kept for 30 minutes from that first read, and a later `await` returns it again without extending
that. `cancel` reads nothing. The `await`
tool description states these limits, and a `wait: false` handoff returns `result_retention_ms`
(14,400,000), the longest time from completion to collect the result, and
`read_result_retention_ms` (1,800,000), the time it stays readable after its first read. Capacity
can shorten both (#176). Over a limit, results already read are evicted first, oldest first, and
an unread result only when no read one is left. The newest result can exceed the byte limit on its
own, and is kept. The server applies these rules on completion and on lookup. When a result is evicted, `await`
reports `expired` with a tombstone containing `provider`, `terminal_state`, `failure_kind`,
`failure_reason`, `finished_at_ms`, `thread_id`, `reason`, and `age_rule`. `finished_at_ms` is the
completion time in milliseconds since the Unix epoch. `reason` is `age` if a retention time ran
out and `capacity` if the result was evicted under the limits. For `age`, `age_rule` is `read` if
the result had been read and its 30 minutes had passed, and `unread` if it was never read and four
hours had passed since completion; for `capacity` it is `null`. Any `await` that returned an
answer counts as a read, even if the answer never reached the caller, for example because its
request was cancelled. Results and tombstones live in this server process only: a restart loses
all of them, read or not.

Tombstones are kept for up to 24 hours from completion, with a limit of 4,096 tombstones and
256 KiB of combined UTF-8 thread ID bytes. After the tombstone is evicted, the issuing process
still returns `expired` with `tombstone: null`. A caller can use an available `thread_id` to try
the provider's reply tool or look for the result in the provider's session store. Recovery depends
on what that provider saved.

Background handles are opaque UUIDv8 strings issued by one server process. Use the lowercase
hyphenated spelling returned by the server. A random process prefix and a nonzero issuance
sequence let the server recognize its handles after eviction. This check is for recognition only.
The client can construct other handles for the same process, and handles provide no authentication
or access control. `unknown` means the current process never issued the supplied ID. After a server
restart, old handles return `unknown`, and any bodies and tombstones the previous process held are
gone. A process that uses all of its sequence numbers returns `busy` on new background handoffs.

On server shutdown (end of stdin or transport failure), running background delegations receive the
server's shutdown token and drain inside D4's ten-second shutdown limit. Nothing reliably wakes a
client that does not call `await`: an Iris message that a provider has finished (D16) is voluntary.
A request cancellation observed after the handoff can leave the background task running even if
the caller misses the handle response.

Antigravity CLI cuts MCP tool calls at three minutes (measured on `agy` 1.5.21). Under
`--client antigravity`, the foreground wait limit for a `wait: true` start or reply is 170
seconds from call start, including preflight. If preflight is still pending at the limit, the
call reports a timeout without launching the provider. A blocking preflight worker may finish
later under the server's shutdown budget. Once preflight has finished, a delegation that
completes within the foreground wait returns its full envelope directly. It never uses the
background result cache. At the limit, a live delegation takes a background handle
(`schema_version`, `handle`, `state: "running"`, `provider`, `wait_limit_ms`,
`result_retention_ms`, `read_result_retention_ms`, and `reason`) and continues under its original `timeout_ms` deadline. A rejected handoff cancels and drains
the delegation before reporting the failure.

The request's cancellation and foreground panic handling apply until handoff. The client can
then use `await` or `cancel` on the same connection. Closing stdio or ending the MCP session
cancels and drains that background work within D4's shutdown limit. `await` itself waits up to
`min(20 s, client wait limit)` and the caller keeps its handles after it times out. Later
Antigravity versions may change the client cutoff.

If another client times out a `wait: true` call before it receives a result, it has no
handle. Kimi Code documents a default of 60 seconds, as Kimi pointed out in vote 6. Whether
the client also sends a cancellation has not been measured for all six clients (section 5).

MCP defines a task mechanism of its own for long calls. Not every client implements it, so
Proxenos uses plain tool calls, which all of them do.

### D18. What a delegation used is accounted, and may be limited

Memory grows in the delegated CLIs, not in Proxenos, so Proxenos accounts for the memory and CPU
time of each delegation and returns them with the result, saying how they were measured: totals of
the job on Windows, samples of the supervised process group on Linux and macOS.

- **Windows**: the job object of D6 reports the peak of committed memory and the CPU time of the
  job (`windows_job_totals`, read via `QueryInformationJobObject`). With `memory_limit_bytes` set,
  Proxenos sets `JOB_OBJECT_LIMIT_JOB_MEMORY` on the job and observes
  `JOB_OBJECT_MSG_JOB_MEMORY_LIMIT` via an associated completion port. The system refuses an
  allocation that would exceed the limit; the CLI may fail on that refusal (reported as
  `memory_limit`) or carry on. Job IOCP memory-limit notifications are best effort and may be
  missed under memory pressure, in which case a memory-limit failure may surface as
  `abnormal_exit`.
- **Linux and macOS**: the processes of the supervised process group are sampled every 50 ms
  (`linux_proc_group_sample` from `/proc/<pid>/stat` RSS pages, CPU ticks, and start ticks on
  Linux; `macos_proc_group_sample` from `proc_listpgrppids` and
  `proc_pidinfo(PROC_PIDTASKALLINFO)` scaled with `mach_timebase_info` on macOS). Both methods
  verify the process group from the same record as CPU and RSS. Samples can miss a brief peak,
  a short-lived child, and a descendant that has left the group. Summed RSS across
  group members double-counts pages shared between processes. Retained per-PID CPU state keys each
  PID by its OS start identity (`starttime` ticks on Linux; `pbi_start_tvsec` / `pbi_start_tvusec`
  on macOS) and last-seen sample so temporary PID omissions preserve prior CPU without
  double-counting while PID reuse with a different start identity folds the earlier process's CPU
  even when the new counter is higher. Both per-sample tracking and the retained per-PID table are
  bounded at 4096 entries on Unix (and on macOS only the first 4096 members of the group are
  sampled). The per-sample cap can omit enough RSS to miss a memory-limit crossing. At capacity,
  the stalest unseen entry is folded and evicted, so an evicted live PID that later reappears can
  still double-count CPU time. PID reuse with an identical start timestamp or
  within the same start tick can instead undercount CPU time. These limits keep totals approximate. With
  `memory_limit_bytes` set, a sample above it starts a single D6 stop (`Ending::MemoryLimit`) without
  reading the provider output file and reports `memory_limit`. That is a threshold checked between
  samples, not a hard allocation ceiling.

No memory limit applies unless the caller sets `memory_limit_bytes`.

### D19. A session remembers how it was started

A reply uses the start's model, effort, directory, access, role and mode as supported by the
provider (D5). It may override a setting where the reply tool allows it. Proxenos reapplies
settings from the start, including a model supplied by the overlay (D8).
Changing the overlay after a restart affects new starts. Which model actually ran is
what the provider reports.
With claude-delegator each provider needed different settings repeated, and a forgotten one
silently changed the model.

Where the start passed no model (D8), there is none to reapply. Owner decision (2026-11-25): if
the start named no model and the reply must name one (D5), the reply repeats the model the provider
reported at the start. If the provider reported none, the reply is refused with a request for a
model. Proxenos never guesses a model.

The settings of a session are kept in a file in the user's state directory, without secrets, for a
limited time (7 days in milestone 1 step 4). When a session is not found there or has expired,
Proxenos asks for the settings and supplies no defaults of its own. It cannot check that
the settings a caller then gives match the forgotten start.
A reply may change the mode where the CLI accepts it. Codex and Claude keep the start's developer
instructions, including its mode, for the session. Proxenos refuses a change before dispatch.

The role is chosen on the start. Reply tools inherit the remembered role name. A supplied
`expert` must match that name. Proxenos refuses it before dispatch if the name differs, or if
the start had no role or is no longer remembered. Only the name is persisted. A reply that
resends guidance uses the role text embedded in the running Proxenos binary, so an upgrade can
change the wording for an existing session. Codex and Claude replies omit guidance from the CLI
invocation and rely on the provider to retain the original instructions from the start. A new
delegation is needed to select a different role or to send updated role text to either provider.

In milestone 1 step 4, the server pairs its bounded in-memory `StartStore` cache (at most 1024
entries, evicting the oldest entry first) with session files on disk. Both record only
confirmed, successful starts; failed or unconfirmed starts are ignored. `timeout_ms` is initialized
per request on the turn and is never stored or inherited by a reply. A reply looks up `(provider,
thread_id)` in `StartStore` first and falls back to the session file on a cache miss (such
as after a server restart or cache eviction), populating the cache on a hit. If two confirmed starts
report the same `thread_id` with conflicting settings—either in the same server process or across a
restart—Proxenos marks that ID ambiguous in both `StartStore` and the session file and refuses
replies for it, even after a restart.

Proxenos's user state directory (`<state_dir>`, shared by D10 integration state, `doctor`, and D19
session files) is `$XDG_STATE_HOME/proxenos` when `XDG_STATE_HOME` is an absolute path without `..`
components, otherwise `$HOME/.local/state/proxenos`, on Linux and other non-macOS Unix;
`~/Library/Application Support/proxenos` on macOS; and `%LOCALAPPDATA%\proxenos` on Windows. When
the platform's environment variables are unset, relative, or contain `..`, no durable state
directory is configured: D19 treats the store as unconfigured (`SaveOutcome::Unconfigured`), while
`integrate` and `doctor` report an error.

Session files hold versioned, typed JSON (`schema_version: 2`, unknown fields rejected) keyed by
provider and a SHA-256-encoded thread ID under `<state_dir>/sessions`. Each file stores the save
timestamp, an `ambiguous` flag, and for non-ambiguous entries the validated start settings
(`cwd`, `mode`, `access`, `model`, `effort` and optional `expert`) and any validated start model
the provider reported. Version 1 records remain readable and contain no `expert` field. Older
binaries refuse version 2 records. Proxenos does not store role text, prompts, caller instructions,
environment, `timeout_ms`, or provider answers.
Confirmed-start saves and reply lookups serialize per `(provider, thread_id)` inside the process
and coordinate across server processes through an advisory lock file (`<key>.lock`) alongside the
session file. Both reply loads and confirmed-start saves are bounded by the call deadline and
cancellation. `StartStore` holds three states per key (`Known`, `Unverified`, and `Ambiguous`): a
confirmed start records `Unverified` (or `Ambiguous` on conflict) synchronously before saving, and
an entry reaches the dispatchable `Known` state only after a confirmed save (`Saved` or
`Unconfigured`) under the key lock or a matching disk load on reply; in the rare unverified case
this costs a disk read and can refuse replies until the save lands or the server restarts. A reply
waits (bounded by its call deadline and cancellation) while a save for the same ID is in flight.
The blocking save worker takes ownership of the per-`(provider, thread_id)` lock guard and a
shutdown `Activity` handle, keeping both until disk persistence and cache promotion complete even
if the waiting caller times out or is cancelled. A save issue after the provider finishes preserves
the finished provider answer (`observed.state == "finished"` and top-level `failure` is `null`).
Proxenos reports the issue in `observed.session_save_failure` and on standard error, with kind
`unknown` for an error before installation completes and `timeout` or `cancellation` for an
interrupted wait. An ambiguity tombstone (`ambiguous: true`) is sticky and is never downgraded to
`false`.

Before writing, Proxenos checks that each component under the state base (`proxenos`, `sessions`,
`<provider>`) is a real directory. On Unix, those directories must have mode `0700` and be owned
by the current effective UID. On Windows, the check also rejects reparse points. Proxenos creates
a staged file in the provider directory, flushes it with `File::sync_all()`, and atomically renames
it into place. The staged file uses mode `0600` on Unix. On Windows it inherits any inheritable
entries from the directory's ACL, including permissive entries. Windows saves skip directory
sync, leaving crash durability of the directory entry unconfirmed.

On Unix, after rename, Proxenos attempts to sync each directory from `<provider>` up through the
state base (the parent of `<state_dir>`). This covers the new file entry and every private
directory entry, including those created by another process. If any components of the state base
were missing at the check before creation, Proxenos extends the sync through their nearest
existing ancestor, even if another process creates those components first. Proxenos assumes that
external ancestors already visible at that check have durable entries, including any that a
concurrent process created before the check.

Any error opening or syncing those directories leaves the file installed with its crash
durability unconfirmed. Proxenos attempts the remaining syncs and reports
`observed.session_save_failure.kind` as `durability_unconfirmed`. An `EINVAL`, `ENOTSUP`,
`EOPNOTSUPP`, or `ENOSYS` from opening or syncing a directory is reported as unsupported directory
sync. The report includes the operating-system diagnostic for each error, subject to D2 redaction.
A fresh server can load the installed session. The save leaves matching settings `Unverified`
in the cache and marks any installed ambiguity tombstone `Ambiguous`.

Reads open with `O_NONBLOCK | O_NOFOLLOW` on Unix and
`FILE_FLAG_OPEN_REPARSE_POINT` on Windows, re-check the open descriptor's type, enforce the 64 KiB
size cap, and run under the call deadline and cancellation. An expired file is treated as missing
on load and is never deleted during load. A corrupt, oversized, non-regular, or unreadable session
file fails closed on both load and save—never overwritten on save, never reaching discovery or
launch on reply, and executing nothing from the file. Because `instructions` text is never
persisted to disk, a reply served from the file after a server restart or cache eviction does not
reapply start `instructions` text; within the same server process while cached in `StartStore`,
start instructions remain available in memory only.

What this cannot do: Proxenos cannot verify explicit reply settings supplied for a forgotten or
expired start. Because the session file does not store `instructions` text, a reply to Codex or
Claude (`fixed_instructions: true`) served from disk after a server restart or `StartStore` cache
eviction is refused with `invalid_request` before dispatch if it supplies `instructions` again;
the caller should omit `instructions` on such a reply, because the CLI keeps the start's
instructions for the session (issue #36; ADR 003, deferred). Parent-directory checks cover the
directories Proxenos creates under the state base (`proxenos`, `sessions`, `<provider>`) and cannot
prevent symlinks or permissive permissions on ancestor directories outside that base (such as `$HOME`, `$XDG_STATE_HOME`, or `%LOCALAPPDATA%`),
nor close a path-swap race on those parent directories by another process running as the same user
without descriptor-relative traversal. The per-session lock file is an advisory lock and relies on
cooperating Proxenos processes. When a load or save times out or is cancelled while blocked on an
external lock holder, the underlying blocking worker remains detached until the OS lock is
released (bounded on server exit by D4's ten-second shutdown limit).

The file was a provisional choice of vote 4, where one reviewer would keep the settings only in
the server's memory, and vote 6 backed it: eight of nine positions are for a file. How long it is
kept is not fixed long-term: three positions named seven days, and one 24 hours without use; step 4
uses seven days.

## 3. Later, and not at all

Later, each when it can be shown to work: a warning before a delegation starts on a provider that
is at its quota; a throwaway worktree for reviews, which is not read-only and will not be called
that; file inputs; checks for a stale daemon of a provider. File inputs stay here provisionally.
Over votes 4 and 6, four families are for adding them later and three for leaving them out
altogether; counted by answers it is four to five.

Not Proxenos's job: choosing another provider when one fails; prompt templates and fan-out, which
a caller composes from starts and `await`; refusing a review by the family that wrote the code; the
scope of Iris claims.

## 4. What Proxenos cannot guarantee

- `mode: advisory` and role instructions are prompt text. Under `access: full` the provider
  can still write and run commands, even when the claim verifier is asked to stay advisory.
- `access: read-only` is only what each CLI enforces, from an operating-system sandbox on one to
  nothing at all on another, where Proxenos refuses the value instead of pretending.
- The delegation-depth guard stops accidental loops. A provider with full access can start
  another CLI by itself.
- Some CLIs load instruction files from the working directory with no way to turn that off.
  Delegating into a repository you do not trust exposes the provider to what is written there.
- A delegated CLI keeps the MCP servers from the user's own configuration. This is intended: a
  delegate can then open a browser or report progress through Iris. Proxenos leaves that
  configuration in place and applies no blanket restriction to MCP tools. Whether a given MCP tool
  is reachable depends on the provider's own policy: a `read-only` mode, where a provider has one,
  is built for that CLI's built-in tools, so a browser, Iris or another delegator generally stays
  reachable under `read-only` too. A deny rule can still block one. Claude's `read-only`, for
  example, forwards project and local `permissions.deny` entries as `--disallowedTools`, which
  can name an MCP tool. `not_claimed` carries this caveat in every result. `observed.access_mechanism` describes the CLI's own permission flags only. On
  2026-11-27, Grok launched by Proxenos on Windows started every server from the user's Claude Code
  configuration, including one that drives a signed-in browser and one that can start further
  agents. D5 records the 2026-11-30 Grok startup measurements. The configuration sources of the
  other CLIs remain to be measured (issue #46).
- If the user's MCP configuration includes Proxenos or another delegator, a delegated agent can
  delegate further. The depth guard (D5, D13) refuses a nested Proxenos call only when
  one of its seven markers (`PROXENOS_DEPTH` or a supported `CLAUDE_DELEGATOR_*_DEPTH` variable, set to any
  non-empty value other than `"0"`) reaches that nested server. A CLI does not necessarily pass its environment on
  to the MCP servers it starts. Codex 0.172.0, for one, leaves these variables out of a stdio MCP
  server's environment by default, and `proxenos integrate codex` registers only the command and
  its arguments. A nested Proxenos started that way sees no marker and accepts the call. Nor can
  the guard stop a nested call made through a different delegator that does not check these
  variables.
- Under `--client antigravity`, the 170-second `wait: true` handoff limit targets the
  three-minute MCP tool-call cutoff measured on `agy` 1.5.21. Proxenos cannot read or control the
  client's actual timeout: if a future `agy` release lowers its cutoff below 170 seconds, or if
  preflight stalls past the client's cutoff before the background handoff runs, `agy` can still
  drop the tool call without returning a handle.
- A start without an explicit model or a user-configured default leaves selection to the
  provider's CLI (D8). The CLI may run its own default or refuse to start. A CLI update or
  configuration change can change the default. Replies follow D19. A named model is a request,
  and the result identifies the model that ran
  only where the provider reports it. The offline catalogue can't tell which models or effort
  levels are available to a particular account, CLI version or quota window.
- A call with `wait: true` lasts as long as its delegation. A client that limits the time of one
  call may end it first and leave the caller without a handle (D17).
- Diagnostic redaction (D2) is a heuristic all-or-nothing detector over failure messages,
  `reset_at`, diagnostics, `observed.session_save_failure`, failure archives, session-save stderr
  lines, and zero-exit version-probe text, never a guarantee: unknown token formats and unrecognised
  sign-in prompts pass through verbatim, conservative triggers (such as `"error code EACCES"` or
  any truncated failed capture) withhold text that may not contain secrets, `reported.content` (of
  turns without `reported.failure`, including `observed.content_file`) is not inspected, and files
  written on disk by provider CLIs remain unchanged.
- A delegation's `timeout_ms` and `cancel` take effect only once native spawn has returned. If
  the operating system stalls in spawn, the call, its D17 slot and any lock it holds stay taken
  until spawn returns ([ADR 008](adr/008-the-deadline-starts-after-spawn-returns.md)).
- The Antigravity per-host lock (`<state_dir>/antigravity.lock`, D5) serialises only `agy` turns
  (not cold `--version` discovery probes) across Proxenos processes sharing the same `<state_dir>`,
  with non-FIFO 25 ms polling across processes; it has no effect on `agy` processes that Proxenos
  did not start (such as an interactive `agy` session), surviving `agy` children if the holding
  Proxenos process dies or exits at D4's shutdown bound, or same-user renames/unlinks on Unix, and
  Proxenos forwards `SSH_*` unchanged without reconciling Antigravity's file vs keyring token
  stores.

## 5. Not yet known

- An end-to-end check of the depth markers under Codex. Codex 0.172.0 passes a variable to a
  local stdio MCP server when the server's registration lists it in `env_vars` and the variable
  is set. The registration that `proxenos integrate codex` writes today lists none, so a Proxenos
  nested under Codex does not see the markers (section 4). Listing them in that registration should
  close the gap; this has not been verified end to end.
- How Grok treats a Claude Code plugin it loads by itself, and whether that offers it its own
  provider.
- How the six clients run several tool calls from one message, and how long each lets one call
  last. Three of them described their own CLI, two in vote 3 and one in vote 6, from source and
  documentation: one lets calls overlap only when a tool declares itself read-only or the
  registration opts in, one runs them in parallel, and the documentation of the third does not
  say. The default limits they gave for one call run from 60 to 300 seconds, and each can be
  changed. None of this has been measured.
- Whether a client that ends a call at its own limit also sends a cancellation. What becomes of a
  delegation whose call was waiting depends on it (D17).
- Whether a client shows a model the structured content of a result as well as its text. The
  documentation of one says that it does, and that it leaves the structured copy out when the
  text holds the same value. That has not been measured either.
