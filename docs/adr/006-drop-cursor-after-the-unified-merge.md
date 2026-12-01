# 006. Drop Cursor after the unified merge

On 2026-11-30, native macOS captures showed that Cursor Agent could start and resume
a session, but could silently create an empty session when it received an unknown
UUID. ADR 005 required Proxenos to remember the start before sending a reply.
[ADR 005](005-cursor-replies-require-remembered-starts.md)

On 2026-12-01, the owner decided to remove Cursor after upstream merged its CLI
into Grok Build 2.0 "Unified". Cursor installations point `cursor-agent` at Grok's
`agent-host`, and the auto-updater recreates those links on every host. The old
Node runtime can remain on disk as a leftover. The Cursor path was already broken
on all three hosts. Both front ends share a binary and may share billing. Keeping
a second adapter duplicates the capture and test work. The native `grok` provider remains the one
front end. Its adaptation to Unified 2.x is tracked separately.
[#109](https://github.com/mateusz-klatt/proxenos/issues/109), [#98](https://github.com/mateusz-klatt/proxenos/issues/98), [#106](https://github.com/mateusz-klatt/proxenos/issues/106)

This decision supersedes ADR 005. Proxenos removes the `cursor` and `cursor-reply`
tools, including access to existing Cursor sessions through Proxenos. The
subscription tier read and catalogue rows go with them. A catalogue overlay that
still names `cursor` fails validation and falls back to the embedded catalogue.
A server started with `proxenos mcp --client cursor` exits with status 2, writes an
unsupported-client error and the supported names to standard error, and leaves
standard output empty. A `usage` request naming `cursor` fails with
`invalid_request`. Existing Cursor session files stay on disk and Proxenos no
longer opens them. A Cursor-only legacy claude-delegator depth marker no longer
stops a delegation.
