# Grok Build headless output

These files preserve streams from Grok Build 1.0.92 (b06756fd6256).
Behavioural tests use the compiled Proxenos stub to replay captured streams and synthetic output.

## Local model start and resume

The Linux x86_64 capture from 2026-11-26 used Grok's own UUID. The test that confirms a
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
