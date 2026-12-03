# 007. Transport failure kind

Status: proposed; owner/coordinator decision pending.

On 2026-12-01, GitHub Copilot CLI 1.0.117 exited with code 1 after repeated model-provider
connection timeouts (`[ETIMEDOUT]`), emitting `session.error` events in its session-store log
(`~/.copilot/session-state/<id>/events.jsonl`; stdout capture was not retained) with empty standard
error. Proxenos reported `failure.kind = "unknown"` (`"Copilot reported exit code 1."`) and
`reported.diagnostic: null`, leaving callers unable to distinguish a transient transport or upstream
outage from a bug.

None of the existing D2 failure kinds fits without misleading the caller: `timeout` indicates
that the delegation's `timeout_ms` deadline (or Antigravity's `--print-timeout`) elapsed,
`abnormal_exit` hides whether a retry can help, and `unknown` conflates outages with adapter
errors.

Add `transport` to D2's `FailureKind` as a provider-reported failure (`source: "reported"`,
excluded from observed interruption precedence) for connectivity, request-transport, and
upstream service availability failures reported by a CLI, and surface the provider's redacted
error text in `reported.diagnostic`. This records what the provider CLI reported; it cannot
establish whether a retry will succeed, whether other providers or endpoints are reachable, or
whether tool calls ran earlier in the session before the transport failure.

Compatibility: the envelope keeps `schema_version: 1`. A client that matches `failure.kind`
exhaustively sees a value it did not know before (`"transport"`). For those reclassified failures,
the change preserves `failure == null` checks because runs that used to report `unknown` or
`abnormal_exit` still report a non-null failure (`transport`). Copilot's late-exit rule accepts
a completed main-agent answer when the terminal `result` carries integer `exitCode: 0` and the
process ends with an ordinary nonzero exit. These runs return `failure: null` and keep the exit
code in `observed`. The adapter tests include a byte-for-byte suffix from a local HTTP 503 and
synthetic streams for additional failures. Verbatim stdout captures of the hosted transport
timeout and late exit remain outstanding. [Copilot fixtures](../../tests/fixtures/copilot/README.md)
