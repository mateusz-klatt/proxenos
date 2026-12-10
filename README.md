# <img src="assets/proxenos-256.png" alt="Proxenos icon" width="32" height="32" align="absmiddle" /> Proxenos

Proxenos lets one coding agent consult another over MCP: an agent in Claude Code, Codex CLI,
Antigravity CLI, Kimi Code, Grok CLI or GitHub Copilot CLI hands a task to another installed
provider CLI and gets the answer back in the same conversation. (In a Greek city, a proxenos
looked after envoys from other cities.)

![Proxenos 0.1.3 doctor output and a recorded Agy response](docs/demo/proxenos.webp)

*Proxenos 0.1.3 with a direct stdio MCP client using `--client codex`. The last scene
replays a recorded Agy response.*

One Rust process per client serves every other installed provider CLI, where claude-delegator
runs one Node.js bridge per provider. Proxenos supervises each delegated process tree with a
deadline and cleanup, and separates what it `observed` from what the provider `reported`. On
Linux under WSL2 (v0.1.2, p50 of 20 warm runs; timings start at process launch and the first
`tools/list` timing includes `initialize`), one Proxenos process answered its first `tools/list`
in 2.8 ms, with 4.9 MiB RSS. One claude-delegator 3.5.1 bridge took 35.9 ms (Codex) or
554.3 ms (Antigravity) with 51.2 MiB RSS. Conditions and the Windows runs are in
[the comparison](docs/comparison.md#results-linux-wsl2-2026-12-01-v012).

## Quickstart

Download the [latest release](#install-a-release) or install from
[crates.io](https://crates.io/crates/proxenos) (Rust 1.100+), connect a client and verify:

```sh
cargo install proxenos --locked
proxenos integrate claude-code
proxenos doctor
```

For Codex or Antigravity, use `proxenos integrate codex` or `proxenos integrate antigravity`
in the same step. For Kimi, Grok or Copilot, use [manual MCP registration](#connect-a-client).
Start a new client session. Installed provider CLIs other than the client's own appear as
`<provider>` and `<provider>-reply` tools alongside `await`, `cancel` and `usage`.

## How it works

An MCP client, such as Claude Code or Codex CLI, starts one `proxenos mcp --client <client>`
process. That process offers a start tool and a `-reply` tool for every provider CLI it finds
except the client's own, plus `await`, `cancel` and `usage`. On a delegation call with the default
`wait: true`, it starts the provider CLI, supervises its process tree with a deadline,
cancellation and cleanup, and returns one result envelope to the same conversation. With `wait:
false`, once the call is admitted and its checks pass, it runs the delegation in the background
and returns a handle that the client checks with `await` or asks to stop with `cancel`. The
envelope carries a top-level `failure` (`null` on success), separates what Proxenos `observed`
(exit status, timings, resource use, git changes) from what the provider `reported` (its answer
and thread ID), and lists what it does not claim (`not_claimed`).

```mermaid
sequenceDiagram
  participant C as MCP client<br>(e.g. Claude Code)
  participant P as proxenos mcp --client …
  participant X as provider CLI<br>(codex, agy, copilot, …)
  C->>P: codex: prompt
  P->>X: start and supervise the process tree
  X-->>P: answer and thread ID
  P-->>C: envelope: failure, observed, reported, not_claimed
```

## Development status

**What works:**
- six provider adapters;
- start and reply tools for each, with remembered sessions;
- background delegations with `await` and `cancel`; a finished result whose body has been evicted reports `expired`, with a tombstone while the tombstone is retained (then `tombstone: null`), and `unknown` is kept for handles the current server process never issued;
- process-tree supervision with resource accounting;
- a result envelope with one top-level `failure`;
- heuristic withholding of sign-in material from failure and diagnostic text;
- `integrate` and `doctor` for Claude Code, Codex CLI and Antigravity CLI;
- `usage` accepts all six providers. Codex, Claude, Antigravity, Kimi, Copilot and Grok can
  report subscription windows. The Kimi read starts Kimi's local server for one loopback
  request. While the server runs, any local process can connect to its port. ADR 007 measured
  about 0.8 s to the ready line, about 1 s for the request and at most 0.6 s to stop, within a
  10-second read deadline. When measured, the usage request without the token that Kimi minted
  for that run got HTTP 401. Kimi's other routes and its WebSocket endpoint were not tested
  without a token. Each server reuses a successful Kimi report for up to 60 seconds unless a
  reset passes, so after switching Kimi accounts the old quota can show until then. Grok
  Unified 2.0.13 and later report the weekly plan window through `grok usage --json`, and
  2.0.7 and 2.0.9 report that usage is unmeasured;
- model and effort hints from an offline catalogue in the tool schemas, with an [optional user overlay](#configure-model-defaults); unlisted models are still accepted;
- optional `expert` roles on starts for code review, debugging and claim verification. Roles guide the delegate and grant no permissions.

**Still planned:**
- a read-only mode for Grok ([#44](https://github.com/mateusz-klatt/proxenos/issues/44));
- re-supplying instructions on a reply after a server restart ([#36](https://github.com/mateusz-klatt/proxenos/issues/36)).

Read [section 4 of the architecture](docs/architecture.md#4-what-proxenos-cannot-guarantee) before relying on any guarantee. It lists what Proxenos cannot enforce. For example, Proxenos leaves the provider's MCP configuration in place: the provider's own policy decides which MCP tools it can use, and a provider deny rule can block MCP tools ([#46](https://github.com/mateusz-klatt/proxenos/issues/46)).

## Why Proxenos

Proxenos compares single-server startup and memory against the Node.js bridges of
claude-delegator 3.5.1, and reports Proxenos-only process-tree cleanup trials, in
[the comparison doc](docs/comparison.md). Measurements cover Windows 11
x86-64 (v0.1.0 and v0.1.1) and Linux under WSL2 (v0.1.2, not bare metal; no macOS host was
measured); `v0.1.1` and later defer each CLI's `--version` probe to that provider's first call
rather than running it before `tools/list`.

- One Proxenos server per client exposes tools for every provider CLI it finds, except the
  client's own (up to 13 tools on current `main` with all six CLIs installed, vs 15 in v0.1.2
  before Cursor was removed). The claude-delegator design uses one Node process per provider.
  [Process counts](docs/comparison.md#footprint)
- **Linux (WSL2), v0.1.2 (20 warm runs):** timings start at process launch, so the first
  `tools/list` timing includes `initialize`. Proxenos v0.1.2 (15 tools) took 1.8 ms at p50 for
  `initialize` and 2.8 ms for the first `tools/list`, with 1.4 MiB private memory and
  4.9 MiB RSS, versus 35.6 / 35.9 ms and 11.6 MiB private / 51.2 MiB RSS for the Codex bridge
  and 554.1 / 554.3 ms and 11.5 MiB private / 51.2 MiB RSS for the Antigravity bridge (2 tools
  each). [Linux (WSL2) v0.1.2 footprint results](docs/comparison.md#results-linux-wsl2-2026-12-01-v012)
- **Windows 11 x86-64, v0.1.0 (100 paired starts):** the MCP `initialize` response took 11.1 ms
  at p50 versus 101.2 ms for the Codex bridge, about one ninth of the time.
  [Initialization results](docs/comparison.md#initialize)
- **Windows 11 x86-64, v0.1.1 (20 warm runs):** from process start through the first
  `tools/list` response, Proxenos v0.1.1 (13 tools) took 17.3 ms at p50 (4.9 MiB private,
  8.3 MiB working set), versus 114.1 ms (26.4 / 57.9 MiB) for the Codex bridge, 240.7 ms
  (26.4 / 57.8 MiB) for the Antigravity bridge and 524.5 ms for the v0.1.0 control in the same
  run. [Windows v0.1.1 footprint results](docs/comparison.md#results-windows-2026-11-30-v011)
- **Windows 11 x86-64, v0.1.0 memory (20 warm runs):** at p50 the Codex bridge had about 7× the
  working set (59.4 MiB versus 8.7 MiB) and 4.5× the private memory (26.5 MiB versus 5.9 MiB)
  of Proxenos v0.1.0. [Memory measurements](docs/comparison.md#footprint)
- **Windows 11 x86-64, v0.1.0 process cleanup (Proxenos only):** background cancellation, closure of standard
  input and forced server termination each left zero surviving descendants at 2 s and 10 s. A
  process can survive if the server dies before assigning it to the Windows job.
  [Cleanup results](docs/comparison.md#process-cleanup-proxenos-only)

## Install a release

Download the archive for your system and [checksums.txt][checksums] into the same directory.
[Proxenos v1.3.0 release](https://github.com/mateusz-klatt/proxenos/releases/tag/v1.3.0)

| System | x86-64 (amd64) | ARM64 |
| --- | --- | --- |
| Linux | [proxenos_1.3.0_linux_amd64.tar.gz][linux-amd64] | [proxenos_1.3.0_linux_arm64.tar.gz][linux-arm64] |
| macOS | [proxenos_1.3.0_darwin_amd64.tar.gz][macos-amd64] (Intel) | [proxenos_1.3.0_darwin_arm64.tar.gz][macos-arm64] (Apple silicon) |
| Windows | [proxenos_1.3.0_windows_amd64.zip][windows-amd64] | [proxenos_1.3.0_windows_arm64.zip][windows-arm64] |

From the download directory, check the archive with GNU `sha256sum` (`gsha256sum` with
Homebrew Coreutils on macOS, or `sha256sum` in Git Bash on Windows). Confirm that your archive
is listed as `OK`. [Homebrew Coreutils](https://formulae.brew.sh/formula/coreutils)

```sh
sha256sum -c --ignore-missing checksums.txt
```

Verify the archive's GitHub build provenance with an authenticated GitHub CLI that supports
attestations. Substitute the name of the archive you downloaded.
[GitHub CLI verification](https://cli.github.com/manual/gh_attestation_verify)

```sh
gh attestation verify proxenos_1.3.0_linux_amd64.tar.gz --repo mateusz-klatt/proxenos
```

To also verify the signature on `checksums.txt`, download [checksums.txt.sigstore.json][bundle]
into the same directory and run the following with Cosign.
[Cosign verification](https://docs.sigstore.dev/cosign/verifying/verify/)

```sh
cosign verify-blob --bundle checksums.txt.sigstore.json \
  --certificate-identity https://github.com/mateusz-klatt/proxenos/.github/workflows/release.yml@refs/heads/main \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  checksums.txt
```

Both macOS binaries are Developer ID-signed and notarized. Both Windows binaries are
Authenticode-signed with a Certum certificate. [Release workflow](.github/workflows/release.yml)

Extract the archive and move `proxenos` on Linux or macOS, or `proxenos.exe` on Windows, to a
directory on your `PATH`. If you change `PATH`, open a new terminal before checking the version.

```sh
proxenos --version
```

It should print `proxenos 1.3.0`. Then [connect a client](#connect-a-client).

[checksums]: https://github.com/mateusz-klatt/proxenos/releases/download/v1.3.0/checksums.txt
[bundle]: https://github.com/mateusz-klatt/proxenos/releases/download/v1.3.0/checksums.txt.sigstore.json
[linux-amd64]: https://github.com/mateusz-klatt/proxenos/releases/download/v1.3.0/proxenos_1.3.0_linux_amd64.tar.gz
[linux-arm64]: https://github.com/mateusz-klatt/proxenos/releases/download/v1.3.0/proxenos_1.3.0_linux_arm64.tar.gz
[macos-amd64]: https://github.com/mateusz-klatt/proxenos/releases/download/v1.3.0/proxenos_1.3.0_darwin_amd64.tar.gz
[macos-arm64]: https://github.com/mateusz-klatt/proxenos/releases/download/v1.3.0/proxenos_1.3.0_darwin_arm64.tar.gz
[windows-amd64]: https://github.com/mateusz-klatt/proxenos/releases/download/v1.3.0/proxenos_1.3.0_windows_amd64.zip
[windows-arm64]: https://github.com/mateusz-klatt/proxenos/releases/download/v1.3.0/proxenos_1.3.0_windows_arm64.zip

## Install with Cargo

Proxenos is also published on [crates.io](https://crates.io/crates/proxenos). Cargo builds it from
source, so it needs Rust 1.100 or newer, and the resulting binary does not carry the release
signatures. In the [GitHub release](#install-a-release) above, the macOS binaries are signed and
notarized, the Windows binaries are Authenticode-signed, and the Linux binaries are unsigned
(covered by the Cosign-signed checksums and build provenance attestations).

Put Cargo's bin directory on your `PATH` (normally `~/.cargo/bin` on Unix or
`%USERPROFILE%\.cargo\bin` on Windows) before running `proxenos --version`.

```sh
cargo install proxenos --locked
proxenos --version
```

## Install from source

From the repository root, build and install Proxenos with Cargo. With rustup, Cargo uses
Rust 1.100.0 as pinned in `rust-toolchain.toml`. Put Cargo’s bin directory on your `PATH`
(normally `~/.cargo/bin` on Unix or `%USERPROFILE%\.cargo\bin` on Windows).

```sh
cargo install --locked --path . --bin proxenos
proxenos --version
```

## Upgrade

After you replace Proxenos, restart the MCP client so it starts a server from the new
binary and lists its tools. If your client can reconnect an individual MCP server, you
can reconnect Proxenos there instead. In Claude Code, open the `/mcp` menu and use
the reconnect action if it is available.

On Windows, a running server can keep `proxenos.exe` locked. Close the clients using that
binary before you upgrade. If you need to leave a client open and Windows permits the
rename, move the old executable to a name such as `proxenos.exe.bak`, then install the
new file at the original path. Restart or reconnect the client to pick up the replacement.

## Connect a client

Run the registration command for the client you use, then start a new client session.

| Client | Register | Remove the registration |
| --- | --- | --- |
| Codex CLI | `proxenos integrate codex` | `proxenos integrate codex --remove` |
| Claude Code | `proxenos integrate claude-code` | `proxenos integrate claude-code --remove` |
| Antigravity CLI | `proxenos integrate antigravity` | `proxenos integrate antigravity --remove` |

`integrate` adds an MCP entry to Codex's `config.toml`, Antigravity's `mcp_config.json` (plus
`"mcp(proxenos/*)"` in Antigravity's `settings.json` `permissions.allow`), or registers and enables
a local plugin through Claude Code's `settings.json`, backing up existing settings files before the
first registration edit; `--remove` removes only entries Proxenos still owns.

For Antigravity CLI (`agy`):

- `proxenos integrate antigravity` edits `~/.gemini/config/mcp_config.json` (`%USERPROFILE%\.gemini\config\mcp_config.json`
  on Windows, inferred from `USERPROFILE`; not measured on Windows) and does not read or migrate
  the legacy `~/.gemini/antigravity/mcp_config.json` path.
- `mcp_config.json` and `settings.json` must use strict, value-lossless JSON: JSONC comments,
  trailing commas, UTF-8 BOMs, duplicate keys, and numbers that do not round-trip are refused with
  a strict-JSON hint before modifying anything.
- For headless `agy -p`, `proxenos integrate antigravity` also adds `"mcp(proxenos/*)"` to
  `permissions.allow` in `~/.gemini/antigravity-cli/settings.json` (inferred
  `%USERPROFILE%\.gemini\antigravity-cli\settings.json` on Windows), backing up an existing file
  first and tracking ownership so `--remove` removes only what Proxenos added. Measured on macOS
  `agy` 1.5.21, running headless `agy -p` without it reports `"auto-denied … headless mode cannot
  prompt"` with empty output, exit code 0, and status `SUCCESS`; `proxenos doctor` reports a
  read-only warning (`antigravity.permissions`) when the rule is missing or unreadable (note that
  a matching `permissions.deny` rule can still block MCP tools).
- Antigravity enforces a 3-minute MCP tool-call cutoff; pass `wait: false` and poll with `await`
  for longer delegations ([#123](https://github.com/mateusz-klatt/proxenos/issues/123)).

To check the setup without spending a model turn, run `proxenos doctor` (or `proxenos doctor
--json`). It checks the registration, probes provider CLI versions and launches the registered
Proxenos command for an MCP handshake (`initialize` and `tools/list`). In JSON output, look for
`codex.handshake`, `claude-code.handshake` or `antigravity.handshake` in `checks`; on a successful
handshake, `details.tools` lists the tools the server advertised for that client. Start a new client
session to confirm the client loaded the tools.

For Kimi, Grok, Copilot or any manual MCP registration, configure the client to
launch `proxenos mcp --client <client>` over standard I/O. The accepted client names are
`claude`, `codex`, `antigravity`, `kimi`, `grok` and `copilot`. Running `proxenos mcp --client
cursor` exits with status 2 and reports an unsupported MCP client on standard error.
[Removal decision](docs/adr/006-drop-cursor-after-the-unified-merge.md)

## Delegate a task

The available providers are Claude Code (`claude`), Codex CLI (`codex`), Antigravity
(`antigravity`, using `agy`), Kimi Code (`kimi`), GitHub Copilot CLI (`copilot`) and Grok Build
(`grok`). We measured Grok Build 1.0.92 and Unified builds 2.0.7 `11c359439e88`, 2.0.9
`a43f92cc35ed` and 2.0.13 `c886b8920efa`. All three Unified builds completed headless starts and
replies against a deterministic local endpoint on WSL x86_64, and 2.0.13 also completed hosted
turns there. Later Unified releases are accepted and read by the 2.0.13 rules without their own
capture ([ADR 010](docs/adr/010-grok-unified-releases-from-the-last-measured-one.md)), so a change
in meaning that keeps the same output shape would go unnoticed. Hosted turns on the other builds,
Windows launchers and later builds still
need measurements [in #106](https://github.com/mateusz-klatt/proxenos/issues/106). Unified
subscription usage is read on 2.0.13 and later, through `grok usage --json`
([#104](https://github.com/mateusz-klatt/proxenos/issues/104)).
Each provider whose CLI is found offers a start tool and a matching `-reply` tool, alongside
`await`, `cancel` and `usage`. The server omits the client’s own provider. `claude`, `codex` and
`antigravity` accept `access: "full"` or `"read-only"` (what `read-only` enforces differs by CLI:
Codex uses an OS sandbox, Claude Code uses plan mode and forwards project/local `permissions.deny`
rules, and Antigravity's `read-only` denies shell permission in print mode while still permitting
file writes, web search and URL fetching); `kimi`, `copilot` and `grok` support only `access:
"full"`. Proxenos leaves the provider's MCP configuration in place: the provider's own policy
decides which MCP tools it can use, and a provider deny rule can block MCP tools.

For example, Claude Code can call `codex` with a `prompt`, then call `codex-reply` with a
new prompt and the `thread_id` from `reported.thread_id`.

Calls wait for a result by default. Set `wait` to `false` to get a background handle, pass
it in the `handles` list to `await`, or pass it as `handle` to `cancel`. Under
`--client antigravity`, a `wait: true` call still running after 170 seconds returns a background
handle if preflight has finished. If preflight is still pending, the call reports a timeout.
The limit is below the three-minute cutoff measured on `agy` 1.5.21. Later versions may change
that cutoff. Ending the MCP connection cancels and drains handed-off delegations.
An `await` call waits up to 20 seconds. If the task is still running, call `await` again on the same server.
If `await` returns `expired`, the result body is gone. Its tombstone, while available, includes
the terminal state and any provider thread ID. After a server restart, old handles return `unknown`.
The [architecture](docs/architecture.md) describes results, provider permissions and session limits.

For provider turns, Proxenos keeps up to 4 MiB per output stream. Above that limit it keeps the
first 1 MiB and last 3 MiB and records the omitted bytes in `observed.attempts`. A long JSONL turn
can still return its answer and thread ID when the required records survive. If a single JSON
object is cut, Proxenos cannot confirm completion from it.

### Configure model defaults

The current source includes an offline catalogue and an optional user overlay. Create
`catalog.json` in the configuration directory for your platform.

| Platform | Configuration directory |
|---|---|
| Linux and other non-macOS Unix | `$XDG_CONFIG_HOME/proxenos` or `~/.config/proxenos` |
| macOS | `~/Library/Preferences/proxenos` |
| Windows | `%APPDATA%\proxenos` |

Use an absolute root without `..` components and a regular `catalog.json` file of at most
64 KiB. Proxenos refuses symlinks and reparse points at the file itself. This directory is
separate from private session state. The following file supplies a default for Codex starts.

```json
{"schema_version":1,"providers":[{"id":"codex","default_model":"gpt-6.2-sol"}]}
```

An explicit `model` takes precedence. Restart the MCP server to pick up changes for new
starts. Replies can reuse the model passed at the original start when their provider
accepts it. Run `proxenos doctor` to check the file. The CLI decides which models and effort
levels it accepts. Remove any `cursor` row from an existing overlay so it can still load.
[Architecture D8](docs/architecture.md#d8-data-ships-inside-the-binary-and-can-be-overlaid)

## Compatibility

Starting with 1.0.0, Proxenos follows [Semantic Versioning](https://semver.org/).
Within 1.x, the documented CLI commands and flags and MCP tool names, argument
schemas and defaults retain their meaning. The documented fields, types and
enumerated values of existing versioned JSON responses remain stable. Clients
should ignore additional optional result fields. New response schemas can be
offered alongside existing ones. Upgrades continue to read existing user
catalogues and session records. Proxenos may migrate its internal state files.
Resuming a session also depends on the installed provider CLI and its state.

## Licence

[Apache-2.0](LICENSE).
