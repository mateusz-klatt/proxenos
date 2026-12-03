# Changelog

## Unreleased

- After registering an MCP client, `proxenos integrate` links to the [agent guide](docs/agent-guide.md). The README includes a recorded delegation demo.
- Updated the MCP SDK (`rmcp`) to 3.12.0. The footprint benchmark now reports which sampling stage failed.

## [v0.1.5](https://github.com/mateusz-klatt/proxenos/releases/tag/v0.1.5) (2026-12-02)

- Added registration and diagnostic checks for Antigravity as an MCP client. Under `--client antigravity`, a `wait: true` call can return a handle at 170 seconds so the client can retrieve the result with `await`.
- The Antigravity provider recognizes structured print timeouts and reports the CLI exit status alongside the reason.

## [v0.1.4](https://github.com/mateusz-klatt/proxenos/releases/tag/v0.1.4) (2026-12-02)

- Added the `expert` parameter to select `code_reviewer`, `debugger`, or `claim_verifier` for a delegation.
- Proxenos instances sharing a state directory queue their Antigravity delegations. Git snapshots now respect the repository's `info/exclude`, including in linked worktrees.

## [v0.1.3](https://github.com/mateusz-klatt/proxenos/releases/tag/v0.1.3) (2026-12-01)

- Removed the Cursor provider following the upstream CLI merger. This removed `cursor` and `cursor-reply`, the `--client cursor` profile, and the Cursor entry in `usage`.
- Published Proxenos on crates.io for installation with `cargo install proxenos --locked`. Output capture now keeps both the beginning and the end of long provider responses.

## [v0.1.2](https://github.com/mateusz-klatt/proxenos/releases/tag/v0.1.2) (2026-12-01)

- Added Cursor Agent as the seventh delegation provider. Tool schemas gained model and effort suggestions from an offline catalogue.
- After a completed background result is evicted, `await` can report `expired` and return its terminal state.

## [v0.1.1](https://github.com/mateusz-klatt/proxenos/releases/tag/v0.1.1) (2026-11-30)

- `tools/list` returns once provider executables are located. Each provider's version check runs on its first call.
- Proxenos reserves a delegation slot before provider preflight and records the session UUID it chose for a Grok start, including when that start times out.

## [v0.1.0](https://github.com/mateusz-klatt/proxenos/releases/tag/v0.1.0) (2026-11-27)

- First release with start and reply tools for Claude Code, Codex CLI, Antigravity, Kimi Code, GitHub Copilot CLI, and Grok Build.
- Added background calls with `await` and `cancel`, process-tree supervision, and a result format that distinguishes what Proxenos observed from what the provider reported.
