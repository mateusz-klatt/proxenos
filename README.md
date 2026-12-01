# <img src="assets/proxenos-256.png" alt="Proxenos icon" width="32" height="32" align="absmiddle" /> Proxenos

Proxenos lets one coding agent consult another. An agent working in Claude Code, Codex CLI,
Antigravity CLI, Kimi Code, Grok CLI or GitHub Copilot CLI hands a task to one of
the available providers over MCP and gets the answer back in the same conversation.

In a Greek city, a proxenos was a citizen who looked after the envoys of another city. This one
looks after other agents.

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
- six provider adapters.
- start and reply tools for each, with remembered sessions;
- background delegations with `await` and `cancel`; a finished result whose body has been evicted reports `expired`, with a tombstone while the tombstone is retained (then `tombstone: null`), and `unknown` is kept for handles the current server process never issued;
- process-tree supervision with resource accounting;
- a result envelope with one top-level `failure`;
- withholding of sign-in material from failure text;
- `integrate` and `doctor` for Claude Code and Codex CLI;
- `usage` accepts all six providers. Codex, Claude, Antigravity, Copilot, and Grok can report
  subscription windows. Kimi reports that quota is unavailable.
- model and effort hints from an offline catalogue in the tool schemas, with an [optional user overlay](#configure-model-defaults); unlisted models are still accepted.

**Still planned:**
- role texts and the `expert` parameter described in the [architecture](docs/architecture.md) ([#80](https://github.com/mateusz-klatt/proxenos/issues/80));
- a read-only mode for Grok ([#44](https://github.com/mateusz-klatt/proxenos/issues/44));
- re-supplying instructions on a reply after a server restart ([#36](https://github.com/mateusz-klatt/proxenos/issues/36)).

Read section 4 of the [architecture](docs/architecture.md) before relying on any guarantee. It lists what Proxenos cannot enforce. One example: a delegated CLI keeps the user's MCP servers, and no access mode limits their tools ([#46](https://github.com/mateusz-klatt/proxenos/issues/46)).

## Why Proxenos

The `initialize`, memory and cleanup figures come from Proxenos v0.1.0; `initialize` and memory
are compared with the claude-delegator 3.5.1 Codex bridge. The `tools/list` figures come from
v0.1.1. All runs used one Windows 11 x86-64 host.

- One Proxenos server per client exposes tools for every provider CLI it finds, except the
  client's own. The claude-delegator design uses one Node process per provider.
  [Process counts](docs/comparison.md#footprint)
- Across 100 fresh starts per server, the MCP `initialize` response took 11.1 ms at p50
  versus 101.2 ms for the Codex bridge, about one ninth of the time.
  [Initialization results](docs/comparison.md#initialize)
- From process start through the first `tools/list` response, Proxenos v0.1.1 took 17.3 ms
  at p50, versus 114.1 ms for the Codex bridge and 524.5 ms for the v0.1.0 control in the same
  run. v0.1.1 no longer waits for each CLI's `--version` probe before listing; a provider's
  first call runs it instead. [Windows v0.1.1 footprint results](docs/comparison.md#results-windows-2026-11-30-v011)
- At p50 the Codex bridge had about 7× the working set (59.4 MiB versus 8.7 MiB) and 4.5× the
  private memory (26.5 MiB versus 5.9 MiB) of Proxenos v0.1.0. [Memory measurements](docs/comparison.md#footprint)
- Background cancellation, closure of standard input, and forced server termination each left
  zero surviving descendants at 2 s and 10 s. A process can survive if the server dies before
  assigning it to the Windows job. [Cleanup results](docs/comparison.md#process-cleanup-proxenos-only)

## Install a release

Download the archive for your system and [checksums.txt][checksums] into the same directory.
[Proxenos v0.1.3 release](https://github.com/mateusz-klatt/proxenos/releases/tag/v0.1.3)

| System | x86-64 (amd64) | ARM64 |
| --- | --- | --- |
| Linux | [proxenos_0.1.3_linux_amd64.tar.gz][linux-amd64] | [proxenos_0.1.3_linux_arm64.tar.gz][linux-arm64] |
| macOS | [proxenos_0.1.3_darwin_amd64.tar.gz][macos-amd64] (Intel) | [proxenos_0.1.3_darwin_arm64.tar.gz][macos-arm64] (Apple silicon) |
| Windows | [proxenos_0.1.3_windows_amd64.zip][windows-amd64] | [proxenos_0.1.3_windows_arm64.zip][windows-arm64] |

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
gh attestation verify proxenos_0.1.3_linux_amd64.tar.gz --repo mateusz-klatt/proxenos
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

It should print `proxenos 0.1.3`. Then [connect a client](#connect-a-client).

[checksums]: https://github.com/mateusz-klatt/proxenos/releases/download/v0.1.3/checksums.txt
[bundle]: https://github.com/mateusz-klatt/proxenos/releases/download/v0.1.3/checksums.txt.sigstore.json
[linux-amd64]: https://github.com/mateusz-klatt/proxenos/releases/download/v0.1.3/proxenos_0.1.3_linux_amd64.tar.gz
[linux-arm64]: https://github.com/mateusz-klatt/proxenos/releases/download/v0.1.3/proxenos_0.1.3_linux_arm64.tar.gz
[macos-amd64]: https://github.com/mateusz-klatt/proxenos/releases/download/v0.1.3/proxenos_0.1.3_darwin_amd64.tar.gz
[macos-arm64]: https://github.com/mateusz-klatt/proxenos/releases/download/v0.1.3/proxenos_0.1.3_darwin_arm64.tar.gz
[windows-amd64]: https://github.com/mateusz-klatt/proxenos/releases/download/v0.1.3/proxenos_0.1.3_windows_amd64.zip
[windows-arm64]: https://github.com/mateusz-klatt/proxenos/releases/download/v0.1.3/proxenos_0.1.3_windows_arm64.zip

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

## Connect a client

Run the registration command for the client you use, then start a new client session.

| Client | Register | Remove the registration |
| --- | --- | --- |
| Codex CLI | `proxenos integrate codex` | `proxenos integrate codex --remove` |
| Claude Code | `proxenos integrate claude-code` | `proxenos integrate claude-code --remove` |

To check the setup without spending a model turn, run `proxenos doctor --json`. It checks the
registration, probes the provider CLIs and asks the registered server to list its tools. Look
for `codex.handshake` or `claude-code.handshake` in `checks`. On a successful handshake,
`details.tools` lists the tools the server advertised for that client.

For a manual MCP registration, configure the client to launch `proxenos mcp --client <client>`
over standard I/O. The accepted client names are `claude`, `codex`, `antigravity`, `kimi`,
`grok` and `copilot`. Running `proxenos mcp --client cursor` exits with status 2 and reports an
unsupported MCP client on standard error. [Removal decision](docs/adr/006-drop-cursor-after-the-unified-merge.md)

## Delegate a task

The available providers are Claude Code (`claude`), Codex CLI (`codex`), Antigravity
(`antigravity`, using `agy`), Kimi Code (`kimi`), GitHub Copilot CLI (`copilot`), Grok Build
(`grok`).
Each provider whose CLI is found offers a start tool and a matching `-reply` tool.
The server omits the client’s own provider. Copilot and Grok support only `access: "full"`.

For example, Claude Code can call `codex` with a `prompt`, then call `codex-reply` with a
new prompt and the `thread_id` returned by Codex.

Calls wait for a result by default. Set `wait` to `false` to get a background handle, pass
it in the `handles` list to `await`, or pass it as `handle` to `cancel`. An `await` call
waits up to 20 seconds. If the task is still running, call `await` again on the same server.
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

## Licence

[Apache-2.0](LICENSE).
