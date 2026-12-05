# Comparing MCP initialization

In its paired initialize mode, `compare_init` measures how long a fresh server process takes
to return a valid MCP initialize response. It starts Proxenos for the Claude client and
claude-delegator's Codex bridge under Node. Both receive the same request for revision
`2024-11-05`. Initialization begins before process spawn and ends when the complete response
line reaches the harness.
Response validation, the initialized notification and shutdown occur outside that measurement.
A trial succeeds only if the response has the requested revision, a tools capability and a
server name and version, and the server exits successfully after its input closes. The harness
checks the Proxenos and Codex bridge names and the bridge's version against its package manifest.

This measures startup of one Proxenos server or one Codex bridge. It does not measure a
provider turn, result quality, a complete multi-provider deployment or steady-state throughput.
The older comparison work on `feat/comparison` (harness commit `4e81430`) also investigated
advisory turns, timeouts, cancellation, server death, EOF, provider failures and replies.
This benchmark uses its choice of common protocol revision and isolated Codex stub.

## Run on a comparison host

### Paired initialization

Use the same quiet machine for both servers. Supply a clean, working local installation of
claude-delegator with its dependencies already installed and a Node executable compatible
with it. D12 specifies version **3.5.0** (tag `v3.5.0`, commit
`cd4eb9ec6b08bc065884be893ae4bf55367ae9fe`). Another installed version is identified in the JSON
report with `d12_baseline_version_matches: false`. Use the report's actual version when sharing
that run. The baseline is launched through `node <installation>/server/codex/index.js`.

From the Proxenos checkout on Linux:

```sh
cargo build --locked --release --bin proxenos
cargo build --locked --release --features test-tools --bin proxenos-stub --bin compare_init
target/release/compare_init \
  target/release/proxenos "$(command -v node)" /path/to/claude-delegator \
  target/release/proxenos-stub 20 > initialize.json
```

On Windows, run the same two Cargo build commands. In PowerShell 7.4 or later, supply
separate executable and installation paths, including the quotes when a path contains spaces:

```powershell
$nodeExe = (Get-Command node.exe -CommandType Application | Select-Object -First 1).Source
$baseline = 'C:\bench installs\claude-delegator'
& .\target\release\compare_init.exe .\target\release\proxenos.exe $nodeExe $baseline .\target\release\proxenos-stub.exe 20 > initialize.json
```

Use the path to the Node executable. The stub's containing
directory must be writable and support hard links. Each trial gets a fresh working directory
and home. Its search path contains only a hard link named `codex` to the supplied stub.
The harness sends no `tools/call`. The timer includes any startup checks the server itself
performs. The initialize response and any preceding notifications share a 1 MiB limit. A
10-second deadline covers the exchange and shutdown after spawn. To exercise the harness
with a fixture peer and the compiled Proxenos server, run
`cargo test --locked --features test-tools --test compare_init`.

### Server footprint

Run the `footprint` mode on a quiet Linux (including WSL2) or Windows host with the provider
CLIs and user profile you want to measure. Launch it from the working directory the servers
should inherit. The harness keeps the current environment, including `PATH` and profile
variables. Use native Linux targets inside WSL2. macOS does not support this mode.

Build the harness with `cargo build --locked --release --features test-tools --bin compare_init`.
Supply the release binaries and installed bridges as labeled commands. For example, on Linux:

```sh
node_exe="$(command -v node)"
baseline=/path/to/claude-delegator
codex="$baseline/server/codex/index.js"
agy="$baseline/server/agy/index.js"
target/release/compare_init footprint \
  --target proxenos-v0.1.1 -- /path/to/v0.1.1/proxenos mcp --client claude \
  --target proxenos-v0.1.0 -- /path/to/v0.1.0/proxenos mcp --client claude \
  --target codex --file "$codex" -- "$node_exe" "$codex" \
  --target agy --file "$agy" -- "$node_exe" "$agy" > footprint.json
```

On Windows, in PowerShell 7.4 or later:

```powershell
$nodeExe = (Get-Command node.exe -CommandType Application | Select-Object -First 1).Source
$baseline = 'C:\bench installs\claude-delegator'
$codex = Join-Path $baseline 'server/codex/index.js'
$agy = Join-Path $baseline 'server/agy/index.js'
$footprintArgs = @(
    'footprint'
    '--target', 'proxenos-v0.1.1', '--', 'C:\bench\v0.1.1\proxenos.exe', 'mcp', '--client', 'claude'
    '--target', 'proxenos-v0.1.0', '--', 'C:\bench\v0.1.0\proxenos.exe', 'mcp', '--client', 'claude'
    '--target', 'codex', '--file', $codex, '--', $nodeExe, $codex
    '--target', 'agy', '--file', $agy, '--', $nodeExe, $agy
)
& .\target\release\compare_init.exe @footprintArgs > footprint.json
```

Each target has a unique label and a `--` before its executable and arguments. `--target` is
reserved to begin the next command. Use an executable path or a command name found on `PATH`.
On Windows, a name with no extension is resolved as an `.exe`.
Pass the interpreter as the executable for a script, supply the script path as an argument,
and add `--file` before `--` to fingerprint that script. Repeat `--file` for any other input
files to identify. The report includes SHA-256 for each resolved executable (including Node)
and each supplied file. These hashes cover the named files. Record the machine and OS release,
build and baseline commits, dependency lock, Node and installed provider CLI versions alongside
the JSON when preparing results.

Each target runs 21 sessions in command-line order, one cold and 20 warm. The first launch is
called cold because it precedes the warm runs. Fingerprinting reads files before timing and
the harness cannot force a cold filesystem cache. Each session sends `initialize`,
`notifications/initialized` and `tools/list`. The two latency readings begin immediately before
process spawn and end when the corresponding complete response line reaches the harness. The
list must fit in a single reply, which supplies the tool count. The harness samples the server
tree immediately after that reply, then closes stdin and waits for exit. The last warm session stays
open for three idle samples beginning after 60 seconds, one second apart, before shutdown.
`--idle-seconds 0` before the first target shortens the wait for a smoke test.
The handshake through `tools/list` and the shutdown after stdin closes each have a 10-second
deadline. On failure the harness requests termination of the root server and waits up to 10 seconds
to reap it. Target stderr is discarded. The harness allows 1 MiB per reply, including preceding
notifications for that request.

The JSON retains the cold observation, all warm and idle samples, p50 and p95 of the warm
observations and idle medians. Warm ranks are one-based: p50 uses rank 10 and p95 rank 19 out
of 20. A failed trial exits with a diagnostic and no complete report.

On Linux, the sampler follows parent IDs from `PPid` in `/proc/<pid>/status` and reads `Rss`,
`Private_Clean` and `Private_Dirty` together from each live process's `/proc/<pid>/smaps_rollup`
(`private_bytes` sums `Private_Clean` and `Private_Dirty`, and `rss_bytes` sums `Rss`). Both memory
totals count resident pages over the exact same set of live processes from the same kernel VMA
page-table walk, avoiding both the read-time gap between `status` and `smaps_rollup` and the skew
where `status`'s approximate `VmRSS` (`percpu_counter` / split RSS accounting) can lag below
`smaps_rollup` even when idle. What this can guarantee: within one
process's `smaps_rollup` read, `Rss` and private resident pages come from one kernel pass, and the
tree sums include the exact same processes for both counters. What it cannot guarantee: `/proc`
tree discovery (`status`) and per-process `smaps_rollup` reads are not atomic across the tree or
against PID reuse between scan and read, so transient or reparented descendants can be missed and
a recycled PID could be sampled if a descendant exits and its PID is reused mid-sample; `Private_Clean`
also shifts to shared if another host process concurrently maps the same file pages. The sampler
never clamps `private_bytes` to `rss_bytes`: if any process, tree sum, or ranked Linux summary
still reports `private_bytes > rss_bytes`, the raw byte counts are recorded as read and
`private_exceeded_rss: true` is added to that tree sample in JSON. On Windows, the sampler
follows parent IDs from a Toolhelp process snapshot. The working set sums `WorkingSetSize` and
private bytes sum `PrivateUsage` from `GetProcessMemoryInfo`, corresponding to `WorkingSet64`
and `PrivateMemorySize64`. The JSON field `rss_bytes` carries working set bytes on Windows.
Windows private bytes count private committed memory, so compare private-memory results within an OS.
All totals include the root server and the live descendants visible during the sample. Summed
RSS or working set can count a shared page more than once. Sampling can miss transient or
detached processes and does not measure a peak or system-wide memory cost. The sampler skips
descendants observed to exit during sampling. An unreadable root fails the sample. On Linux, an
unreadable live descendant also fails it. On Windows, Toolhelp records no creation time and keeps
a parent PID after that parent exits, so a link must be checked by opening the process and
comparing creation times. A PID reused by the tree can therefore link in an unrelated protected
process, such as a virtual machine's memory process, that refuses to open. A descendant that
refuses with `ERROR_ACCESS_DENIED` cannot be told apart from such a process. It is left out of
the totals, its own links are not followed, and the tree sample counts it in `unreadable`, a JSON
field present only when the count is not zero. A real descendant that refuses therefore drops its
whole branch from the totals while `unreadable` grows by one. Ranked summaries rank `unreadable`
like the other counters, so a summary can omit the field even when some samples carried it. A
descendant whose open fails with `ERROR_INVALID_PARAMETER` has exited and is skipped. Any other
error opening a descendant still fails the sample. The harness sends no `tools/call`.
A server can still launch its own startup checks, and tool counts depend on the installed CLIs
and what the target chooses to expose. Cleanup of detached descendants depends on the target.

## Reading a result

The final argument in paired initialize mode is an even count of trial pairs between 2 and 1000.
Each target runs first in half of the pairs. Each pair starts two separate processes in sequence.
Fingerprinting reads the executables, bridge entry file and manifest before timing. Filesystem
caches can stay warm between processes. There is no discarded warm-up. The report keeps every trial,
its target and position, the latency and identity returned on success, and the error on
failure. Summary medians use successful trials only. A failed trial also makes the harness
exit unsuccessfully after writing its report. Compare failure counts alongside latencies.

The report identifies the Proxenos binary, stub, Node binary, baseline entry file and package
manifest by SHA-256 and records the operating system and architecture. On Windows, Node receives
the ordinary drive or UNC spelling of the bridge path when it resolves to the fingerprinted file.
The report retains the canonical path. If the ordinary spelling resolves elsewhere or is unavailable,
Node receives the canonical path.

For publication, retain the raw JSON privately and share a copy with machine-specific paths
removed as appropriate.
Record the machine and OS release, the Proxenos build commit and toolchain, the baseline
checkout commit and dependency lock, and the Node version alongside it. A launcher hash alone
does not identify all installed JavaScript dependencies.

## Results: Windows, 2026-11-27

Measured by the Windows verifier on Windows 11 Pro 10.0.26300 x86_64. The host was shared with
a WSL session that carried a light load, a code review, during the runs. Inputs, by SHA-256:

| input | identity |
|---|---|
| Proxenos | v0.1.0 release `proxenos.exe`, `b798a30e83dca7c878631120142fb3d55a35430bb3e2d78f1462f4e309eba6bf` |
| claude-delegator | 3.5.1, git `56975da` (`d12_baseline_version_matches: false`; D12 names 3.5.0); `server/codex/index.js` `50118f6a298f1918f2eb5834622b4cdeec98b6df3ee8006d0f20c6cc0bb48610`; `package.json` `3feb4f57be7453a2afe9d3c94c95cff60679ed7d8299cd1ae05aa130ccf9d05a` |
| Node | v26.12.1, `1c63f1417e2e26d83ca9a9ec1d548524ab1305bc7209d90ebca56257ff0d84ed` |
| harness and stub | built from main `16bd004`; `proxenos-stub` `ce10b551e197674753dc510a96673ca35a074d20cc4747e92fcc1cde90b3a58b` |

**Summary.**
- In `compare_init`, one Proxenos server returns `initialize` about 9× sooner than one
  claude-delegator Codex bridge (p50 11.1 ms against 101.2 ms).
- For one client, one Proxenos process serves every other provider whose CLI it finds; it omits the client's own.
  claude-delegator runs one Node process per provider. In the measured processes, the Proxenos working set is about 7× smaller and
  private memory about 4.5× smaller.
- Process-tree cleanup left no survivors in every scenario tried.
- The **first `tools/list` is slower**: 721 ms against 163 ms for the Codex bridge at p50. A
  client that discovers tools at startup waits for that list, so this is a measured slowdown
  to fix, tracked in #57.

### Initialize

`compare_init` with 100 pairs at revision `2024-11-05`, as described above. Latency covers the
interval defined above, from just before process spawn until the complete response line reaches
the harness, in milliseconds.

| target | ok / failed | min | p10 | p50 | p90 | max | p50 run first / second |
|---|---|---|---|---|---|---|---|
| Proxenos 0.1.0 | 100 / 0 | 10.2 | 10.5 | 11.1 | 12.1 | 34.7 | 11.1 / 11.2 |
| claude-delegator 3.5.1 (Codex bridge, Node) | 100 / 0 | 94.1 | 96.8 | 101.2 | 112.4 | 157.1 | 101.5 / 100.9 |

### Process cleanup (Proxenos only)

The verifier used a stub `agy` that starts a grandchild process, then counted descendants
before the event and the survivors afterwards. These runs used the verifier's own scripts,
which are not part of this repository, so this table cannot be reproduced from the checkout
alone.

| scenario | descendants before | response | survivors after 2 s | after 10 s |
|---|---|---|---|---|
| `cancel` of a background handle | 3 (agy, conhost, grandchild) | cancel answered in 3 ms | 0 | 0 |
| shutdown by closing standard input | 3 | server exited after 9 ms, code 0 | 0 | 0 |
| `TerminateProcess` of the server alone | 3 | killed after 3 ms | 0 | 0 |

Under D6, every process already assigned to the Proxenos kill-on-close job dies when the job's
last handle closes, which also happens when the server is killed outright. That is what the
`TerminateProcess` row shows. D6 also names the limit: a process created but not yet assigned
to the job can survive if Proxenos dies in that window.

### Footprint

The verifier ran 21 sessions per target (1 cold, 20 warm), with the real `PATH` and user profile,
then took 3 samples after 60 s idle. Same caveat as above: the verifier's own scripts.

| target | tools | processes | initialize p50 / p95 | first `tools/list` p50 / p95 | private p50 | working set p50 | idle 60 s private / working set |
|---|---|---|---|---|---|---|---|
| Proxenos 0.1.0 | 13 | 1 | 14.4 / 16.4 ms | **721 / 758 ms** | 5.9 MiB | 8.7 MiB | 5.1 / 8.4 MiB |
| claude-delegator Codex server | 2 | 1 (node) | 162 / 223 ms | 163 / 224 ms | 26.5 MiB | 59.4 MiB | 24.0 / 57.5 MiB |
| claude-delegator Antigravity server | 2 | 1 (node) | 322 / 378 ms | 323 / 378 ms | 26.6 MiB | 59.4 MiB | 23.5 / 57.2 MiB |

claude-delegator registers one server per provider. Assuming seven provider bridges at
59.4 MiB each, the p50 working set that both measured bridges reported, their working sets
would sum to about 416 MiB. That figure is arithmetic on those two medians, not a measured total.
Working set also counts shared pages in every process. Private memory was 26.5–26.6 MiB per
measured server. One Proxenos process lists 13 tools: five providers (the calling client's own
provider is omitted), plus `await`, `cancel` and `usage`, with six CLIs installed.

`initialize` does not wait for discovery. On v0.1.0 the first `tools/list` did. Discovery
searches `PATH` and then known install locations (D7) for each provider CLI other than the
client's own, in parallel. An earlier measurement on 2026-11-25, with four tools, gave about
223 ms. See #57. The v0.1.0 list waited for a time-limited `--version` probe of each resolved
CLI even though a failed check stays listed (D1). The list now returns when locating finishes
and does not start those probes. A call runs a provider's probe when that provider has no
successful check yet, bounded by the call's deadline and a ten-second cap. The first call
therefore pays the probe cost: on Windows an npm shim starts Node, which can take hundreds of
milliseconds. A successful check is remembered for the process. A failed, timed-out, or
cancelled check is not, so the next call runs it again.

## Results: Windows, 2026-11-30, v0.1.1

The Windows verifier used the same host and scripts as the previous footprint run, on
Windows 11 Pro 10.0.26300 x86_64, from 22:30 to 22:45 UTC. The host was idle during the runs,
with no Cargo activity on Windows or WSL. CPU load was about 18% before the run.

The verifier ran 21 sessions per target (1 cold and 20 warm) with the real `PATH` and user
profile. The six installed provider CLIs were `codex` 0.172.0, `agy` 1.5.20, `kimi` 2.8.1,
`claude` 2.1.332, `copilot` 1.0.117 and `grok` 1.0.92. All targets completed 21 of 21 sessions,
with one process per target. Timings start at process launch, so the first `tools/list` time
includes `initialize`. The timing percentiles use the 20 warm runs. Idle memory values are
medians of 3 samples taken after 60 s idle.

| input | identity | SHA-256 |
|---|---|---|
| Proxenos | v0.1.1 release `proxenos.exe` | `853777c6e494048a64e62179c089a297d7b5453fe95d6f248e6798dfd77711ff` |
| Proxenos control | v0.1.0 release `proxenos.exe` | `b798a30e83dca7c878631120142fb3d55a35430bb3e2d78f1462f4e309eba6bf` |
| claude-delegator | 3.5.1 `server/codex/index.js` | `50118f6a298f1918f2eb5834622b4cdeec98b6df3ee8006d0f20c6cc0bb48610` |
| claude-delegator | 3.5.1 `server/agy/index.js` | `8ae46fc9a23772e838bd1f457059d0d608cce3c66e7e670201c181f97ec1035a` |
| claude-delegator | 3.5.1 `package.json` | `3feb4f57be7453a2afe9d3c94c95cff60679ed7d8299cd1ae05aa130ccf9d05a` |
| Node | v26.12.1 | `1c63f1417e2e26d83ca9a9ec1d548524ab1305bc7209d90ebca56257ff0d84ed` |

| target | tools | initialize p50 / p95 | first `tools/list` p50 / p95 | cold init / list | private p50 | working set p50 | idle 60 s private / working set |
|---|---|---|---|---|---|---|---|
| Proxenos 0.1.1 | 13 | 11.0 / 12.0 ms | 17.3 / 18.2 ms | 15.7 / 25.5 ms | 4.9 MiB | 8.3 MiB | 4.7 / 8.2 MiB |
| Proxenos 0.1.0 (control) | 13 | 9.3 / 10.2 ms | 524.5 / 539.3 ms | 8.9 / 533.9 ms | 3.8 MiB | 8.4 MiB | 2.9 / 8.0 MiB |
| claude-delegator Codex server | 2 | 113.7 / 118.6 ms | 114.1 / 118.9 ms | 117.8 / 118.0 ms | 26.4 MiB | 57.9 MiB | 23.4 / 55.7 MiB |
| claude-delegator Antigravity server | 2 | 240.4 / 249.9 ms | 240.7 / 250.1 ms | 253.2 / 253.4 ms | 26.4 MiB | 57.8 MiB | 23.5 / 55.5 MiB |

Each row is one server process. Six provider CLIs were installed. Started for Claude Code, a
Proxenos process lists 13 tools: a start and a reply tool for each of the five other providers,
plus `await`, `cancel` and `usage`. A claude-delegator process is one bridge for one provider,
with 2 tools, so the delegator design runs one such process per provider. The rows compare one
process with one process and are not multiplied.

On the same host, the v0.1.0 control's first `tools/list` p50 was 524.5 ms in this run and
721 ms on 2026-11-27. Host state and installed CLI versions can vary between runs, so compare
targets measured together. In this run, dividing the first `tools/list` medians of the v0.1.0
control (524.5 ms) and the Codex bridge (114.1 ms) by the v0.1.1 median (17.3 ms) gives ratios
of about 30× and 6.6×.

The two Proxenos versions do not do the same work before answering. v0.1.0 ran a `--version`
probe of each found CLI before it returned the list. v0.1.1 returns the list once the CLIs are
located and runs a provider's probe on that provider's first call (see the footprint notes of
2026-11-27 above). The probe cost moves to the first call; this run does not measure it.

## Results: Linux (WSL2), 2026-12-01, v0.1.2

These numbers come from Linux under WSL2, not from a bare-metal Linux host: Ubuntu 26.04.1 LTS
on kernel `6.6.87.2-microsoft-standard-WSL2` x86_64 with 16 logical CPUs, inside the same
Windows 11 machine as the Windows results above. Between 06:46 and 06:52 UTC the Windows
verifier built `compare_init` in release mode from main `1ab47a1` (rustc 1.100.0, binary
`ec107e4db99ee3fe07b2c4b848e6f5620ec21845430e0e6b2cdbd2f576b85bdb`), then ran its `footprint`
mode. That build and another project's build, which ended at 06:46, both finished before the
first session. No Cargo build or other benchmark ran on Windows or WSL during the sessions.
Inside WSL2 the one-minute load average was 4.05 when the run started, and `ps` there listed no
busy process. Windows host CPU load was not recorded.

The verifier ran 21 sessions per target (1 cold and 20 warm) with the real `PATH` and home
directory, from the home directory. The installed provider CLIs were `codex` 0.172.0, `agy`
1.5.20, `kimi` 2.8.1, `claude` 2.1.333, `copilot` 1.0.117 and `grok` 1.0.96. A `cursor-agent`
executable was also on `PATH`. On this host it reports the same version string as `grok`.
All targets completed 21 of 21 sessions with one process per target. Timings start at process
launch, so the first `tools/list` time, warm and cold, includes `initialize`. Timing percentiles
use the 20 warm runs, and idle memory values are medians of 3 samples taken after 60 s idle.

Both Proxenos binaries are the release `proxenos` from the `linux_amd64` archive of their
version, and each archive matched its release `checksums.txt`: v0.1.2
`245d085e06136698f2bff9435ed81c96f99c7a8e2f168a6e9ae000f24692d4c5`, v0.1.1
`5c97a31a8ddabcfa6c49936e8ade753a641619a0fda5d6faaff275ed56cf8dcb`.

| input | identity | SHA-256 |
|---|---|---|
| Proxenos | v0.1.2 release `proxenos` (linux_amd64) | `6bde22f78b983394518ea8c2701b90c81ed1eff28dc192c308a102f3aaa3ccbd` |
| Proxenos control | v0.1.1 release `proxenos` (linux_amd64) | `4981f6352c0c46ee4afaef82ea073342cb7fbc6c03247d7cb756f497d63810fb` |
| claude-delegator | 3.5.1 `server/codex/index.js` | `69e23b467ed5fd539d3804cd9a0108c80a2093bd8d0a985fdad547183bcb44cc` |
| claude-delegator | 3.5.1 `server/agy/index.js` | `22b87ed762db04d34e90f25d6f090a352d51cfd3208b06337d9bf9f97e80053d` |
| claude-delegator | 3.5.1 `package.json` | `a7aebf7467194df8d7b50c45b98b4c3dd400969322541dbb01b54a6043f99bea` |
| claude-delegator | 3.5.1 `package-lock.json` | `b3aa819edd0a18da578e8edef4a44c6534394ea45e59ee5e5693466f0e3fcc97` |
| Node | v26.13.1 | `d931c649850ffa7155b8ceffb400dc916ef325866e509cc52ae36e33e8fbb9a9` |

The claude-delegator files are the copies in this host's Claude Code plugin cache. That
directory is not a git checkout, so no commit is recorded. "3.5.1" is the version its
`package.json` declares, and D12 names 3.5.0 as the baseline. Their hashes differ from the
Windows copies listed above. This run did not compare their contents.

| target | tools | initialize p50 / p95 | first `tools/list` p50 / p95 | cold init / list | private p50 | RSS p50 | idle 60 s private / RSS |
|---|---|---|---|---|---|---|---|
| Proxenos 0.1.2 | 15 | 1.8 / 2.0 ms | 2.8 / 3.0 ms | 2.7 / 8.9 ms | 1.4 MiB | 4.9 MiB | 1.4 / 4.9 MiB |
| Proxenos 0.1.1 (control) | 13 | 1.7 / 2.1 ms | 2.5 / 3.1 ms | 2.5 / 3.6 ms | 5.1 MiB | 4.5 MiB | 5.1 / 4.5 MiB |
| claude-delegator Codex server | 2 | 35.6 / 37.7 ms | 35.9 / 38.0 ms | 79.4 / 79.7 ms | 11.6 MiB | 51.2 MiB | 11.5 / 51.2 MiB |
| claude-delegator Antigravity server | 2 | 554.1 / 573.5 ms | 554.3 / 573.8 ms | 627.7 / 628.0 ms | 11.5 MiB | 51.2 MiB | 11.5 / 51.2 MiB |

Each row is one server process. Started for Claude Code, a Proxenos process lists a start and a
reply tool for each provider it locates other than the client's own, plus `await`, `cancel` and
`usage`. v0.1.2 found six such providers (15 tools), including Cursor, because a `cursor-agent`
executable is on `PATH`. v0.1.1 has no Cursor provider and found five (13 tools). A
claude-delegator process is one bridge for one provider, with 2 tools, so that design runs one
such process per provider. The rows compare one process with one process and are not
multiplied.

In that `1ab47a1` harness run, RSS summed `VmRSS` from `/proc/<pid>/status`, and private memory
summed `Private_Clean` and `Private_Dirty` from `/proc/<pid>/smaps_rollup`. Both count resident pages.
The RSS column carries the same JSON field, `rss_bytes`, as the working set column of the
Windows tables. The private column has the same name as in the Windows tables but measures
something different: Windows private bytes are committed memory. Compare private memory within
one OS only. For the v0.1.1 control the
private figure (5.1 MiB) is above its RSS (4.5 MiB) and above the v0.1.2 private figure
(1.4 MiB). The run records these values as read. That `1ab47a1` sampler had two sources of
skew—reading approximate `status` `VmRSS` rather than `smaps_rollup`'s page-table walk, and
reading `status` at discovery time separately from `smaps_rollup` during the tree walk—and the
historical data leave their relative contributions unknown (approximate `VmRSS` lag is most likely
the main factor since the inversion persisted after 60 s idle, though changes between reads could
also contribute). #115 fixes both by reading `Rss` alongside `Private_Clean` and `Private_Dirty`
from the same `smaps_rollup` read and flagging any remaining excess without clamping.

A re-run on 2026-12-01 on the same WSL2 host used the #115 sampler: 21 runs, 3 of them after
the idle period. At p50, v0.1.1 measured 5.12 MiB private and 5.13 MiB RSS (idle 5.09 and
5.10 MiB). v0.1.2 measured 1.29 MiB private and 5.42 MiB RSS (idle 1.20 and 5.33 MiB). Neither
version raised `private_exceeded_rss`. With RSS read from the same `smaps_rollup` as private
memory, private memory no longer exceeds RSS. That points to the separate `status` `VmRSS` read
as the source of the inversion. The table above stays as measured by the `1ab47a1` run.

At warm p50 the Antigravity bridge took 554.1 ms to answer `initialize` (p95 573.5 ms, cold
627.7 ms). The Codex bridge on the same Node took 35.6 ms (p95 37.7 ms, cold 79.4 ms). This run
measures the delay and not its cause.

## What these results do not measure

Provider turns, result quality, token cost, steady-state throughput, the first-call `--version`
probe of v0.1.1 and later, or the cost of running several providers at once. Only the server
footprint was measured on Linux, under WSL2 on one machine. Paired initialization and
process-tree cleanup were measured on Windows only. No bare-metal Linux and no macOS host was
measured.
