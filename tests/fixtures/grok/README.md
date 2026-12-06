# Grok Build headless output

Behavioural tests use the compiled Proxenos stub to replay captured streams and synthetic output.

## Provider version probe

`captured-usage-version-macos-2026-11-30.stdout.txt` preserves stdout from
`grok --version` on macOS x86_64 (`grok 2.0.5 ... [unified]`). The doctor and
discovery tests check the earlier `grok 1.0.92 (b06756fd6256)` format and refuse the
unmeasured `grok 2.0.5 ... [unified]` line. The exact measured 2.0.7 and 2.0.9 builds below
are accepted for delegation, and a different 2.0.7 or 2.0.9 build ID remains unmeasured. Release
2.0.13 and every later `X.Y.Z` release, whatever its build ID, are accepted for delegation and
usage and are read by the 2.0.13 rules
([ADR 010](../../../docs/adr/010-grok-unified-releases-from-the-last-measured-one.md)). Only
2.0.13 build `c886b8920efa` was captured.
[Issue #100](https://github.com/mateusz-klatt/proxenos/issues/100)

## Local model start and resume on Unified 2.0.7

These captures are from WSL x86_64 on 2026-12-02. The network namespace contained only
loopback, and Grok used a fresh signed-out profile with a deterministic `chat_completions`
server and disposable local credential. The server returned the fixed answer
`PROXENOS_LOCAL_UNIFIED` and fixed usage counts with no inference. The recorded working directory
and IDs were generated for this fixture.

The turn commands used `--output-format json --always-approve --no-auto-update --no-memory
--no-subagents --model proxenos-local` and `-p` with a fixed prompt. The start passed a selected
UUID via `--session-id`, and the reply passed the same UUID via `--resume`. The error probes
reused the selected UUID with `--session-id` and requested an absent UUID with `--resume`,
respectively. Both exited 1. Start and reply both exited 0, echoed the chosen UUID, and reported
one completed turn, 10 input and 2 output tokens, and one main model call. The native CLI made
additional local HTTP requests to the fixture.

All named streams are unchanged. The version, start and reply stderr streams were empty.

| Filename after `captured-unified-2.0.7-` | SHA-256 |
| --- | --- |
| `version.stdout.txt` | `234de749ec48a10df047ac7e1a0cfca3aa52560c5437439d320121258609d695` |
| `start.stdout.json` | `cb7126d374d93028f3211c421dbe7bde0eb6b2456741063f4e372a3747b03146` |
| `reply.stdout.json` | `83adc72d8b4566a68f4a9103a9967b93f70c65a665fb7a5bb1d823b10b54d8b0` |
| `existing-id.stdout.json` | `1293b6f4d9fa446109aebc615aa33b569022b6081a517060f7970821b80b6a22` |
| `existing-id.stderr.txt` | `c33f63c59e39f04792bcbedac5e9f5409f0a9fe673ab613d2d45258777ebcc00` |
| `unknown-session.stdout.json` | `38f743ea2fca9698c9d0873048cc33f546757ab208efc1d94743ff8b0972c823` |
| `unknown-session.stderr.txt` | `d1fc5463c36d469d1965458f99fd8a1a400bc15a8dc3f8394ee3f0eff8457b8b` |

The compiled stub replays the reply and errors verbatim. Start replay substitutes the chosen
UUID in memory. Hosted models, other Unified builds and account usage remain unmeasured.

## Local model start and resume on Unified 2.0.9

On 2026-12-03, Grok Build Unified `2.0.9 (a43f92cc35ed, public 1.0.100)` ran as a native
x86_64 ELF on WSL. It used the same headless flags as 2.0.7, a fresh signed-out profile, and
a local deterministic Chat Completions endpoint in a network namespace with only loopback.
The endpoint returned distinct fixed answers for the start and reply. Both turns returned
the selected UUID, `end_turn`, one turn, and 10 input and 2 output tokens. The local reply
requests included the previous prompt and answer and the new prompt. Duplicate and unknown
UUIDs returned structured errors at exit 1 and made no completion requests.

The version, start and reply stderr streams were empty. The nonempty streams below are
unchanged. The stub substitutes the start UUID in memory and replays the reply and errors.

| Filename after `captured-unified-2.0.9-` | SHA-256 |
| --- | --- |
| `version.stdout.txt` | `ad081abb5c43dfb427fd847b06f9eb3912ac47a6e5ad115fe38a2e75c36b84bf` |
| `start.stdout.json` | `ad976a04558100766a1e11ab1b01cf2bda24fb6334c147dd7a0ff3e6d6a2302c` |
| `reply.stdout.json` | `700364cb7eb98bb9e943431bb1ee59f975a0be1fcbb6b5d7d26ed6f1f0334a13` |
| `existing-id.stdout.json` | `c8542b4cbed0737a892ad983fb2354d64ba7da42c5770e1a187a16ee21074445` |
| `existing-id.stderr.txt` | `91d4bbb6abe37e0ebb3d0a8efa03ecf212b506e22f4ea77ff4b1ce5031f6f50a` |
| `unknown-session.stdout.json` | `1608a604aad132fc2e6530f9b5e2607fa6a26ad0fa32c3fdb30a2eb5e350cf16` |
| `unknown-session.stderr.txt` | `353a0fbed0ffe8c55dfaae07328f4120ca23f7acfb5ee2a336967173a9b999bd` |

## Local model start and resume on Unified 2.0.13

On 2026-12-05, Grok Build Unified `2.0.13 (c886b8920efa, public 1.0.104)` ran as a native
x86_64 ELF on WSL with the same harness, flags and isolation as 2.0.9: a fresh signed-out
profile and a local deterministic Chat Completions endpoint in a network namespace with only
loopback. Both turns returned the selected UUID, `end_turn`, one turn, and 10 input and 2
output tokens, and the reply request carried the previous prompt and answer. Duplicate and
unknown UUIDs returned structured errors at exit 1 and made no completion requests. The
JSON keys of every stream and both error texts, apart from UUIDs, match 2.0.9.

The version, start and reply stderr streams were empty. The nonempty streams below are
unchanged. The stub substitutes the start UUID in memory and replays the reply and errors.
The hosted turns and the usage read below were measured separately on a signed-in profile.

| Filename after `captured-unified-2.0.13-` | SHA-256 |
| --- | --- |
| `version.stdout.txt` | `eca09f7b31099b666fb6aee5ee5e4e20a3e45d9a7b1584a503799bc1549f9aa3` |
| `start.stdout.json` | `e796c45339e7504c737b7180c4a4cbdfa228dba5e248a7c8e1092f0908d57288` |
| `reply.stdout.json` | `82a08c80c4e250ea6cc456c10f32e7c04ce982e05d79c274766b2deed78e1ddc` |
| `existing-id.stdout.json` | `9b2f565d557ec088848f0c54a06e32cd6bce42b43e16cef7832eff2b13e5f5ff` |
| `existing-id.stderr.txt` | `265d45491040fe337929fc279f38aa33f09975b779c3cf30b7d0507a033efd6f` |
| `unknown-session.stdout.json` | `f33981ee61921f0ce0bf05ec75996c322e213c144bab868c82834b477a691a30` |
| `unknown-session.stderr.txt` | `d4c6661009aa51cf7483ab247a3caada70c9088d90b9095687a3d08851421fdd` |

## Hosted turns and usage on Unified 2.0.13

Later on 2026-12-05, on the owner's signed-in profile on WSL, 2.0.13 ran one cheap hosted
start and reply with the same flags and `--model grok-4.7-low-fast`, from an empty working
directory with standard input closed. `grok-4.7-build-fast` is not offered to this account
any more: the CLI refused it before the turn with the list of available models. Both turns
exited 0 with the selected UUID, `end_turn`, one turn, the answer `OK` and usage for the
single model `grok-4.7`. Hosted output adds a `thought` field, which Proxenos ignores. In the
two turn captures the working directory path was replaced with `<workspace>`, and nothing
else changed. Both stderr streams were empty.

`grok usage --json` on the same profile exited 0 with an empty stderr. Its stdout is kept
unchanged.

On 2026-12-06 the same command was run again on that profile with 2.0.13, from an empty
temporary directory with standard input closed and no model turn. It exited 0 after about
3.4 seconds with an empty stderr and the same fields: a higher `usedPercent` and the same
`resetsAt`. The Grok process list before and after the read was the same, and
`~/.grok/leader.sock` did not exist afterwards. Its stdout is kept unchanged as
`captured-unified-2.0.13-usage-2026-12-06.stdout.json`. Proxenos reads this shape on 2.0.13 and
later releases ([#104](https://github.com/mateusz-klatt/proxenos/issues/104)).

| Fixture | SHA-256 |
| --- | --- |
| `captured-unified-2.0.13-hosted-start.stdout.json` | `ab26e7f7e20e6bdbddde764357f66485295d451320caf8baac3b7691c3c3727e` |
| `captured-unified-2.0.13-hosted-reply.stdout.json` | `5cc15b012ef5f3881520bc8a349b1170ad709ee1579cb6b28870ee72ad84c115` |
| `captured-unified-2.0.13-usage.stdout.json` | `e896640cb3d585c6b934afa13c913835763e69451719eb9bbe31867dc62c117e` |
| `captured-unified-2.0.13-usage-2026-12-06.stdout.json` | `d20481b361295dbb41182ee4b9a5d2618610cd38076c9f1fefe6c1aebe3dff81` |

## Subscription usage on macOS

The following captures are from macOS x86_64 on 2026-11-30 UTC. The commands ran
in a temporary working directory with standard input closed. Each listed
stream is byte-for-byte, checked for account identifiers and credentials. The
other stream was empty for each invocation.

| Fixture | Command | Exit |
| --- | --- | ---: |
| `captured-usage-version-macos-2026-11-30.stdout.txt` | `grok --version` | 0 |
| `captured-usage-help-macos-2026-11-30.stdout.txt` | `grok usage --help` | 0 |
| `captured-usage-macos-2026-11-30.stderr.txt` | `grok usage` | 1 |
| `captured-usage-json-macos-2026-11-30.stderr.txt` | `grok usage --json` | 1 |

Grok 2.0.5 advertises a plan lookup when no session ID is given. Both lookups
ended at the sign-in check before returning any quota. The commands took no
prompt or turn, so there are no model token or cost counters to check. No sign-in
command ran.

## Subscription usage through ACP

`captured-usage-acp-billing-holzera-2026-12-01.stdout.json` was captured on a
signed-in Linux host (holzera), grok 1.0.96, 2026-12-01. Only the id:2 response
line is kept. The CLI identified its build as `d7d7ffad0170` [stable].
`grok agent stdio` received exactly these two newline-terminated requests on
standard input, with no prompt or session.

```jsonl
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}}
{"jsonrpc":"2.0","id":2,"method":"_x.ai/billing","params":{}}
```

| Stream | SHA-256, including final newline |
| --- | --- |
| Both request lines | `d38e6631366629676be481c75bce038d3962f0b5c7e3ed233827e822493fc05a` |
| Kept response line | `461879ea0d7fd0c3da453454050322cb3f262e906ff4e9757178b92bb1c5b88a` |

The measured response supplied a subscription tier, weekly period dates, and
the percentage of credits used. Both `grok usage` and `grok usage --json`
exited 1 on this signed-in host, with empty stdout and the unsupported-plan
message already present in the earlier Windows `usage-plan.stderr.txt` capture.

Starting the ACP agent may start the user's configured MCP servers. The agent
may emit MCP server configuration, announcements, or other notifications.
Proxenos uses only the id:2 billing response for quota, and notifications are
never stored or returned.

`synthetic-usage-acp-billing-notifications.stdout.jsonl` is a synthetic stream
for the stub. It places notifications around initialization and before billing,
and includes an unrelated response and a same-id message with a method. It
contains no MCP server lists or paths.

The earlier Windows ACP error captures are `usage-acp-billing.stdout.json`
(-32601, method not found) and `usage-acp-billing-extension.stdout.json`
(-32000, authentication required). The exact CLI version and argv were not
recorded.

## Local model start and resume

The Linux x86_64 capture from 2026-11-26 used Grok Build 1.0.92 (b06756fd6256) and
Grok's own UUID. The test that confirms a
Proxenos-chosen UUID uses synthetic replay where the stub echoes the `--session-id` it received.

A fresh profile selected a custom model named `proxenos-local` through
`[models].default`. Its `[model.proxenos-local]` entry used the
`chat_completions` API backend and a loopback `base_url`. The model's
`env_key` named a disposable credential issued and checked by the local
fixture alone. Grok had neither an xAI API key nor a login. Every successful
outbound connection from Grok went to the local fixture; it returned fixed
protocol responses without running inference. See the [Grok Build settings
reference](https://docs.x.ai/build/settings) and [headless CLI
reference](https://docs.x.ai/build/cli/headless-scripting).

| File | Native arguments following `--output-format json --always-approve` | Exit | stdout / stderr bytes |
| --- | --- | ---: | --- |
| `captured-start.stdout.json` | `-p "Return the fixed answer."` | 0 | 626 / 0 |
| `captured-reply.stdout.json` | `--resume 01a21907-cf8c-7550-ad5c-dadebae7ae4b -p "Return the fixed answer again."` | 0 | 626 / 0 |
| `captured-unknown-session.*` | `--resume 00000000-0000-4000-8000-000000000001 -p "Return the fixed answer again."` | 1 | 217 / 195 |

Both successes name the same session UUID and report one completed turn.
The fixture supplied 10 input and 2 output tokens during the first invocation,
then 20 input and 4 output tokens during the second. The reply reported the
second invocation's counts, including one call under `modelUsage`. Each
invocation also made ancillary local requests, so the reported model-call
count is not a count of all connections. The captures contain no price.
The recorded `cwd` identifies a generated temporary directory.

A separate pair passed the model explicitly with `--model proxenos-local`
and `--reasoning-effort medium`. Both completed. Grok warned that this local
model had no effort levels and ignored the requested effort. Which efforts
take effect depends on the model.

The absent UUID produced a structured error and no additional requests to the
local endpoint. The CLI qualified its result by saying it could not search
the remote session registry without a live xAI login.

## Signed-out default provider

`captured-missing-login.stdout.json` and `captured-missing-login.stderr.txt`
came from a separate empty profile with all network connections blocked.
The command was `grok --output-format json --no-memory --no-subagents
-p "Reply with OK."`. It exited 1 with 220 bytes on stdout and 195 on stderr.

The six streams in the local model and signed-out sections were compared to the originals and
inspected for credentials, account identifiers, sign-in links and private instructions. Those
captures do not measure hosted account quotas or pricing.

## Chosen session ID with a hosted model

On 2026-11-30 on WSL x86_64, both invocations used `--output-format json --always-approve
--model grok-4.7-build-fast --session-id <uuid> -p "Reply with the single word OK."` with stdin
closed. The first start returned `OK` and echoed the passed UUID. The second reused that UUID
and reported that it was already in use.

| Files | Invocation | Exit | stdout / stderr bytes |
| --- | --- | ---: | --- |
| `captured-session-id-start.stdout.json` | First start | 0 | 793 / no stderr file supplied |
| `captured-session-id-in-use.stdout.json`, `captured-session-id-in-use.stderr.txt` | Second start with the same UUID | 1 | 96 / 74 |

The hosted-model streams were imported from the [WSL capture commit](https://github.com/mateusz-klatt/proxenos/commit/6973c47c8c02bb566110d3bccf86767ab4d1739d).
The stub replays both duplicate-ID streams byte for byte. The separate early-kill resume
measurement is recorded in the [WSL run report](https://github.com/mateusz-klatt/proxenos/pull/67#issuecomment-7280446555).
