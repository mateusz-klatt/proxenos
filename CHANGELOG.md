# Changelog

## [v1.3.1](https://github.com/mateusz-klatt/proxenos/releases/tag/v1.3.1) (2026-12-20)

- Fixed: `usage` accepts an Antigravity report in which an unused bucket has no `reset_time`, as `agy` 1.5.30 and 1.6.1 print it, and gives that window `resets_at_unix_seconds: null`. It used to refuse the whole report as `invalid_report`. A `reset_time` that is present but is not a valid timestamp is still refused ([#249](https://github.com/mateusz-klatt/proxenos/issues/249), [#256](https://github.com/mateusz-klatt/proxenos/pull/256)).
- Fixed: `usage` accepts the `day N of 7` field Claude Code 2.1.353 prints before a weekly reset. An unfamiliar field still leaves the reset unknown ([#258](https://github.com/mateusz-klatt/proxenos/issues/258)).
- Fixed: the Claude `usage` read has up to 30 seconds for CLI discovery, the version probe and the usage report. Other providers keep their ten-second read budget ([#134](https://github.com/mateusz-klatt/proxenos/issues/134)).
- Changed: the MCP SDK (`rmcp`) is updated to 3.13.0. A `tools/call` without `params` or `name`, or with an explicit `null` for `arguments`, `inputResponses` or `requestState`, is now answered with Invalid Params (`-32602`) instead of "method not found". An omitted `arguments` still passes an empty object. Proxenos also refuses any `tools/list` cursor with Invalid Params, because it serves one page and issues none. An oversized line that `rmcp` identifies as a response now ends serving when it arrives before a lifecycle is selected, as a smaller response already did (D4, [#255](https://github.com/mateusz-klatt/proxenos/pull/255)).
- Changed: `serde` is updated to 1.0.230, `serde_json` to 1.0.157, `jiff` to 1.1.1 and `chrono` to 0.4.46 ([#254](https://github.com/mateusz-klatt/proxenos/pull/254), [#251](https://github.com/mateusz-klatt/proxenos/pull/251), [#252](https://github.com/mateusz-klatt/proxenos/pull/252), [#253](https://github.com/mateusz-klatt/proxenos/pull/253)).
- Tests: new tests cover a lone background result over 1 MiB, and reads by an `await` that timed out or was cancelled ([#245](https://github.com/mateusz-klatt/proxenos/issues/245), [#257](https://github.com/mateusz-klatt/proxenos/pull/257)).
- Docs: the README no longer lists [#36](https://github.com/mateusz-klatt/proxenos/issues/36) as planned, and the architecture document says which release and signing runs have been measured.

## [v1.3.0](https://github.com/mateusz-klatt/proxenos/releases/tag/v1.3.0) (2026-12-10)

- Changed: a background result is kept until an `await` returns it, for at most four hours from completion, and then for 30 minutes after that first read. Over the count or byte limit, results already read are evicted first. A tombstone with `reason: "age"` also carries `age_rule`, `read` or `unread`, and a `wait: false` handoff also returns `read_result_retention_ms`; `result_retention_ms` grows to four hours ([ADR 011](docs/adr/011-background-results-are-kept-until-read.md), [#199](https://github.com/mateusz-klatt/proxenos/issues/199), [#226](https://github.com/mateusz-klatt/proxenos/issues/226)).
- Added: an Antigravity call that times out or is cancelled while queued for the host lock also names the holder this server last observed (process ID, client and since when) and, when there are any, how many other calls in this server were still waiting, as `observed.queue_holder` and `observed.queue_waiting_here`. The holder record is advice: it can be stale, its process ID may be reused, its age uses the wall clock, and the count covers this server only. A record that cannot be opened, read or parsed counts as no record. Reading it happens inside the blocking lock probe, so a record on a stalled filesystem can delay the wait like the lock file itself, and the probe can outlive the caller's deadline ([#211](https://github.com/mateusz-klatt/proxenos/issues/211), [#246](https://github.com/mateusz-klatt/proxenos/pull/246)).
- Fixed: the diagnostic of a queued Antigravity failure names the lock stage the call actually reached, so a call still queued behind another call in the same server is no longer told that it shared a lock with other servers ([#229](https://github.com/mateusz-klatt/proxenos/issues/229), [#239](https://github.com/mateusz-klatt/proxenos/pull/239)).
- Changed: the MCP SDK (`rmcp`) is updated to 3.12.1. During bootstrap, until `initialize` succeeds or a supported request with inline metadata selects the lifecycle, a notification is now dropped while the server keeps waiting, where it used to end the connection as a failure. A request line over 16 MiB is still skipped, and once its newline arrives it is now answered with an Invalid Request error by ID, but only when `rmcp` can identify a request, with a complete ID and method, from its first 8 KiB. A malformed or response-shaped prefix gets no answer (D4, [#236](https://github.com/mateusz-klatt/proxenos/pull/236), [#242](https://github.com/mateusz-klatt/proxenos/pull/242)).
- Changed: `windows-sys` is updated to 0.101 and `sha2` to 0.11.3 ([#237](https://github.com/mateusz-klatt/proxenos/pull/237), [#235](https://github.com/mateusz-klatt/proxenos/pull/235)).
- Tests: the cold Git watchdog test gives the CLI version probe more room, and the test harness's frame loops reject frames that arrive after their deadline ([#238](https://github.com/mateusz-klatt/proxenos/pull/238), [#244](https://github.com/mateusz-klatt/proxenos/pull/244)).
- Docs: the Kimi notes record that a measured `usage` read rewrote the credential file and rotated the token where keys were compared, and that no sign-out was observed ([#189](https://github.com/mateusz-klatt/proxenos/issues/189), [#233](https://github.com/mateusz-klatt/proxenos/pull/233)).

## [v1.2.0](https://github.com/mateusz-klatt/proxenos/releases/tag/v1.2.0) (2026-12-06)

- Added: `usage` reads the weekly plan window of Grok Unified 2.0.13 through `grok usage --json`, as `source: "grok_usage_json"`. Other Unified builds report that their usage is unmeasured ([#104](https://github.com/mateusz-klatt/proxenos/issues/104), [#217](https://github.com/mateusz-klatt/proxenos/pull/217)).
- Changed: Grok Unified 2.0.13 and every later release are accepted for delegation and `usage`, compared by release number, instead of only the exact measured builds. A later release is read by the rules measured on 2.0.13, so a change in meaning that keeps the same output shape is not detected. 2.0.7 and 2.0.9 stay accepted on their exact builds ([ADR 010](docs/adr/010-grok-unified-releases-from-the-last-measured-one.md), [#232](https://github.com/mateusz-klatt/proxenos/pull/232)).
- Added: each server reuses a successful Kimi `usage` report for up to 60 seconds, or until the earliest reset it names if that comes sooner, and marks it `reused: true`. Every Kimi report carries `read_at_unix_seconds` ([#186](https://github.com/mateusz-klatt/proxenos/issues/186), [#194](https://github.com/mateusz-klatt/proxenos/pull/194)).
- Added: the `await` description states how long results are kept, and a `wait: false` handoff returns `result_retention_ms` ([#176](https://github.com/mateusz-klatt/proxenos/issues/176), [#209](https://github.com/mateusz-klatt/proxenos/pull/209)).
- Fixed: a Copilot turn that ends in a main-session error reports `authentication`, `quota` or another existing kind instead of `unknown`. A turn Copilot reported as complete is kept when the CLI then exits non-zero, and `not_claimed` says that any later work is unknown ([#110](https://github.com/mateusz-klatt/proxenos/issues/110), [#197](https://github.com/mateusz-klatt/proxenos/pull/197)).
- Fixed: a Copilot that keeps running after its main-session result line is stopped after a 10-second grace, and the completed turn is kept ([#133](https://github.com/mateusz-klatt/proxenos/issues/133), [#206](https://github.com/mateusz-klatt/proxenos/pull/206)). When its stderr is over the capture limit, the diagnostic keeps the late-exit sentence and leaves the excerpt out ([#208](https://github.com/mateusz-klatt/proxenos/issues/208), [#213](https://github.com/mateusz-klatt/proxenos/issues/213), [#221](https://github.com/mateusz-klatt/proxenos/pull/221)).
- Fixed: `usage` reads Claude reset labels in the zone the CLI names, which on Windows is the local zone. Zones resolve with jiff's bundled time zone database, which replaces the unmaintained chrono-tz (RUSTSEC-2026-0555) ([#200](https://github.com/mateusz-klatt/proxenos/issues/200), [#212](https://github.com/mateusz-klatt/proxenos/issues/212), [#205](https://github.com/mateusz-klatt/proxenos/pull/205), [#222](https://github.com/mateusz-klatt/proxenos/pull/222)).
- Fixed: Kimi staleness is judged no earlier than the read plus the monotonic time since it, so a wall clock that steps back cannot make a passed reset look current ([#207](https://github.com/mateusz-klatt/proxenos/issues/207), [#224](https://github.com/mateusz-klatt/proxenos/issues/224), [#219](https://github.com/mateusz-klatt/proxenos/pull/219), [#231](https://github.com/mateusz-klatt/proxenos/pull/231)).
- Fixed: Codex's `Reading additional input from stdin...` notice is left out of diagnostics and failure messages. A complete stderr that held only the notice gives no diagnostic ([#56](https://github.com/mateusz-klatt/proxenos/issues/56), [#216](https://github.com/mateusz-klatt/proxenos/pull/216)).
- Fixed: an Antigravity sign-in failure explains agy's separate file token store when agy logs that it uses one, as it does in SSH sessions ([#116](https://github.com/mateusz-klatt/proxenos/issues/116), [#210](https://github.com/mateusz-klatt/proxenos/pull/210)).
- Fixed: an Antigravity call that times out or is cancelled while queued for the host lock says how long it waited, and that every Proxenos server on the host using the same state directory shares the lock ([#211](https://github.com/mateusz-klatt/proxenos/issues/211), [#228](https://github.com/mateusz-klatt/proxenos/pull/228)).
- Changed: the `advisory` mode sentence asks for an answer without changing files or running commands that change state. With the old wording, a measured Grok turn acted on workspace notices ([#54](https://github.com/mateusz-klatt/proxenos/issues/54), [#214](https://github.com/mateusz-klatt/proxenos/pull/214)).
- Docs: [ADR 008](docs/adr/008-the-deadline-starts-after-spawn-returns.md) is accepted: a call's deadline starts after spawn returns ([#75](https://github.com/mateusz-klatt/proxenos/issues/75), [#204](https://github.com/mateusz-klatt/proxenos/pull/204)). The Grok section says `reported.model` is the CLI's claim ([#63](https://github.com/mateusz-klatt/proxenos/issues/63), [#215](https://github.com/mateusz-klatt/proxenos/pull/215)). The [agent guide](docs/agent-guide.md) covers delegation slots, memory limits, `usage` and `not_claimed` ([#79](https://github.com/mateusz-klatt/proxenos/issues/79), [#223](https://github.com/mateusz-klatt/proxenos/pull/223)). The Kimi notes record that its server can rewrite its credential file and that local processes can reach its port during a read ([#193](https://github.com/mateusz-klatt/proxenos/pull/193), [#195](https://github.com/mateusz-klatt/proxenos/pull/195)).

## [v1.1.1](https://github.com/mateusz-klatt/proxenos/releases/tag/v1.1.1) (2026-12-05)

- Fixed: on Windows, a footprint sample no longer fails with "Access denied" when a linked process (often a reused PID) refuses to open. It is counted as `unreadable` and skipped ([#127](https://github.com/mateusz-klatt/proxenos/issues/127), [#183](https://github.com/mateusz-klatt/proxenos/pull/183)).
- Fixed: Codex reports `refusal` only from a failed turn that carries a policy code or an exact measured message. Tombstones of expired results keep a `failure_reason` code from a closed set and no provider text. A policy refusal worded differently from the measured messages reports `unknown` ([#178](https://github.com/mateusz-klatt/proxenos/issues/178), [#184](https://github.com/mateusz-klatt/proxenos/pull/184)).
- Changed: [ADR 007](docs/adr/007-the-kimi-usage-read-makes-one-loopback-request.md) (the Kimi usage read) is accepted ([#188](https://github.com/mateusz-klatt/proxenos/pull/188)).
- Tests: load-sensitive bounds are steadier ([#181](https://github.com/mateusz-klatt/proxenos/pull/181)).

## [v1.1.0](https://github.com/mateusz-klatt/proxenos/releases/tag/v1.1.0) (2026-12-05)

- Added: `usage` reads Kimi Code subscription windows (five-hour, weekly and monthly) from Kimi's local server, for Kimi Code 2.9.0 and later ([#164](https://github.com/mateusz-klatt/proxenos/issues/164), [#167](https://github.com/mateusz-klatt/proxenos/pull/167)). For the length of the read, `kimi web` listens on a loopback port that its own token protects. Proxenos sends one request there and then stops the server. The response must match the framing of the captured answers. The design is [ADR 007](docs/adr/007-the-kimi-usage-read-makes-one-loopback-request.md), still proposed and awaiting the owner's decision.

## [v1.0.1](https://github.com/mateusz-klatt/proxenos/releases/tag/v1.0.1) (2026-12-05)

- Fixed: `usage` read no reset time from Claude Code 2.1.336 on Linux, which joins date and time with a comma (`resets Dec 11, 7am (UTC)`), so a Claude report could never become `stale`. The reset label is now read field by field, and a label the CLI does not print still yields no reset ([#165](https://github.com/mateusz-klatt/proxenos/issues/165), [#166](https://github.com/mateusz-klatt/proxenos/pull/166)).
- Accepts the measured Grok Unified 2.0.13 build (`c886b8920efa`). Start, reply and session errors were verified on WSL x86_64 against a local endpoint, and hosted turns on a signed-in profile ([#106](https://github.com/mateusz-klatt/proxenos/issues/106), [#172](https://github.com/mateusz-klatt/proxenos/pull/172)).

## [v1.0.0](https://github.com/mateusz-klatt/proxenos/releases/tag/v1.0.0) (2026-12-03)

- First stable release. The [compatibility policy](README.md#compatibility) covers documented CLI commands, MCP tools and versioned results. The [agent guide](docs/agent-guide.md#migrate-an-existing-client) gives start and reply examples for migrating from claude-delegator.
- Accepts two measured Grok Unified builds, 2.0.7 (`11c359439e88`) and 2.0.9 (`a43f92cc35ed`). Start, reply and session errors were verified on WSL x86_64 against a local endpoint. Unified subscription usage reports as unavailable until that interface is measured.
- Copilot preserves a redacted diagnostic for the measured HTTP 503 event when it belongs to the failing session and turn. Diagnostics render as plain text in delegation results and version probes.
- After registering an MCP client, `proxenos integrate` links to the [agent guide](docs/agent-guide.md). The README includes a recorded delegation demo.
- Updated the MCP SDK (`rmcp`) to 3.12.0 and moved from the yanked `pin-project-lite` 0.2.18 to 0.2.19. The footprint benchmark reports which sampling stage failed.
- CI measures line coverage across the release and test-tools configurations and exercises the PE icon verifier.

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
