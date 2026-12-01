# 007. Transport failure kind

On 2026-12-01, GitHub Copilot CLI 1.0.117 exited with code 1 after repeated model-provider
connection timeouts (`[ETIMEDOUT]`), emitting `session.error` events in its session stream with
empty standard error. Proxenos reported `failure.kind = "unknown"` (`"Copilot reported exit code
1."`) and `reported.diagnostic: null`, leaving callers unable to distinguish a transient
transport or upstream outage from a bug.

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
exhaustively sees a value it did not know before; runs that used to report `unknown` or
`abnormal_exit` for these errors now report `transport`. A client that branches only on whether
the top-level `failure` is `null` is unaffected. In the same change, a Copilot run that completed
its final answer and then exited non-zero now reports success instead of `abnormal_exit`, with the
exit code kept in `observed`.
