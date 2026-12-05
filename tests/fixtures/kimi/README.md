# Kimi Code stream-json fixtures

Captured fixtures below are raw stdout and stderr bytes saved 1:1 from the real CLI.
Synthetic fixtures are kept in separate `synthetic-*` files.

## Provider version probe

A second `kimi --version` capture on macOS x86_64 on 2026-12-01 matched
`captured-usage-version-macos-2026-11-30.stdout.txt` byte for byte. The command
exited 0 with empty stderr.

## Subscription usage on macOS

The following byte-for-byte stdout captures are from Kimi Code 2.8.1 on
2026-11-30 UTC, macOS x86_64. The commands ran in a temporary working
directory with standard input closed. All exited 0 with empty stderr. The
streams were checked for account identifiers and credentials. The provider
listing contains provider and model names and authentication types.

| Fixture | Command |
| --- | --- |
| `captured-usage-version-macos-2026-11-30.stdout.txt` | `kimi --version` |
| `captured-usage-help-macos-2026-11-30.stdout.txt` | `kimi --help` |
| `captured-provider-help-macos-2026-11-30.stdout.txt` | `kimi provider --help` |
| `captured-provider-list-macos-2026-11-30.stdout.txt` | `kimi provider list` |

Help, version, and provider listing have no model input and report no quota,
reset time, or subscription plan. Help identifies `-p` as prompt mode, and
the [Kimi slash command reference](https://github.com/MoonshotAI/kimi-code/blob/62402f173c5a838a1c1f8fa263b637a22486fa39/docs/en/reference/slash-commands.md)
describes `/usage` as an interactive command. `kimi -p /usage` was left
unrun because the headless interface can submit the text as a model prompt.
Proxenos does not drive the interactive display or read Kimi credentials.

## Subscription usage on Windows

On 2026-11-30, `kimi --version` returned `2.8.1`. `kimi --help` listed no one-shot usage
command. The published `/usage` command belongs to the interactive UI. The version-matched
CLI source reads subscription quota with an authenticated `GET` to its region's `/usages`
endpoint. This profile used the global endpoint `https://api.kimi.ai/coding/v1/usages`.
[Kimi slash commands](https://github.com/MoonshotAI/kimi-code/blob/62402f173c5a838a1c1f8fa263b637a22486fa39/docs/en/reference/slash-commands.md)
[Kimi account usage client](https://github.com/MoonshotAI/kimi-code/blob/62402f173c5a838a1c1f8fa263b637a22486fa39/packages/oauth/src/managed-usage.ts)

The probe read the saved access token from the configured CLI account slot and passed the
authorization header into Windows system `curl.exe` through standard input. The command
disabled the default curl configuration and redirect following. It sent no request body and
made no writes to the Kimi profile.

```text
curl.exe --disable --silent --proto =https --max-time 10 --max-filesize 65536 --max-redirs 0 --noproxy "*" --header "Accept: application/json" --config - --write-out "\n%{http_code}" https://api.kimi.ai/coding/v1/usages
```

The standard input line was `header = "Authorization: Bearer <REDACTED_TOKEN>"`, with the
real credential supplied only in memory. An initial Python request received HTTP 403. Two
requests with curl each received HTTP 401. `usage-api-401.json` is the response body from
the second curl request. It was checked before capture for account identifiers, emails, and
credentials. The body contained none and needed no redaction. Its only fields are
`error.type` and `error.message`. The locally saved access token had passed its expiry.

These probes spent zero model turns. The published client uses the account usage endpoint
for a read with no model request, and the live requests consisted only of those reads with no
prompt, request body, redirect, or CLI session. The responses provided no before/after quota
counters. The published client expects up to four windows (`limit_5h`, `limit_7d`,
`limit_month_total`, `limit_month_code`) with `used_ratio` and an optional `reset_time`, plus
an optional booster wallet. The HTTP 401 yielded no quota windows, reset times, wallet,
subscription plan, or model prices. No login or credential refresh ran. Proxenos reported
Kimi usage as unavailable until the read in the next section was measured.

## Subscription usage through the local server on Linux

Measured on 2026-12-04 with Kimi Code 2.9.0 on Linux x86_64. Each command ran in a new empty
temporary directory with standard input closed. `kimi --version` and `kimi web --help` exited 0
with empty stderr. Each `kimi web --json --port 0` printed one line on stdout after about 0.8
seconds, printed nothing more on either stream, and exited 0 within 0.6 seconds of a `SIGTERM`
to its process group. Its working directory stayed empty.

| Fixture | Source | Capture |
| --- | --- | --- |
| `captured-usage-version-linux-2026-12-04.stdout.txt` | `kimi --version` | Verbatim |
| `captured-usage-web-help-linux-2026-12-04.stdout.txt` | `kimi web --help` | Verbatim |
| `redacted-usage-web-ready-linux-2026-12-04.stdout.jsonl` | stdout of `kimi web --json --port 0` | Redacted capture |
| `captured-usage-account-linux-2026-12-04.response.http` | Response to the GET below with the token | Verbatim |
| `captured-usage-unauthorized-linux-2026-12-04.response.http` | Response to the same GET without the `Authorization` line | Verbatim |
| `captured-usage-signed-out-linux-2026-12-04.response.http` | Response to the GET below with the token, signed-out profile | Verbatim |

The three responses are every byte read from a new loopback connection until the server closed
it, after this request, where `<port>` and `<token>` come from the ready line of the same run:

```text
GET /api/v1/oauth/usage HTTP/1.1
Host: 127.0.0.1:<port>
Authorization: Bearer <token>
Accept: application/json
Connection: close
```

Each request line ended with CRLF and an empty line followed. The responses keep their CRLF
line endings, which `.gitattributes` in this directory protects.

The ready line is 170 bytes. Its `token` is a bearer credential that Kimi mints in memory for
the one process, so the fixture replaces its 43 characters with a placeholder of the same
length drawn from the same alphabet. Nothing else in the line was changed, and the port is the
one the system assigned to that run. The first two responses come from that run. They contain
no account identifier, e-mail address, path or credential. Their `request_id` is one the local
server generates for a request that brings none. The account response shows the measured
account's used fractions and reset times.

The signed-out response comes from a second run with `KIMI_CODE_HOME` set to a new empty
directory. Its ready line had the same shape and was not kept. That start filled the new
directory with a device identifier, a region file, a project list, a session index, a query
cache, a log and an empty telemetry directory.

No model was called. The route is the account usage summary. Two GETs in the first run
returned the same entries, with the five-hour entry at zero in both. In Kimi's own data
directory the server appended to its log and touched a lock file. On one of the runs it also
rewrote its credential file.

Observed and not kept: a GET with a `Host` line that does not name the loopback origin
returned HTTP 403. A GET with `?provider=managed%3Akimi-code` returned the same entries, and
one with an unknown provider returned the signed-out shape. The server's own
`GET /openapi.json` (OpenAPI 3.0.3, `Kimi Code Server API` 2.9.0) lists the route as "Get the
managed account usage summary" with the entries `limit5h`, `limit7d`, `monthTotal` and
`monthCode`, each a `usedRatio` with an optional `resetAt`, and allows no other entry.

The source published for this release adds what the captures cannot show. `--json` takes the
token from 32 random bytes, keeps it in memory and skips the instance registry. Kimi's display
shows `limit5h`, `limit7d` and `monthTotal` as its five-hour, weekly and monthly limits, and
subtracts `monthCode` from `monthTotal` to show the Kimi Code part of the monthly figure.
Starting the server also initialises telemetry when it is enabled, starts a model catalogue
refresh, syncs a workspace catalogue and settles interrupted worktree setups. `kimi acp` lists
a `usage` command for the tokens of a session.
[Command reference](https://github.com/MoonshotAI/kimi-code/blob/914549ff404ade6c8ff5d55ad23c8d9c4fbf3e58/docs/en/reference/kimi-command.md)
[Ready line](https://github.com/MoonshotAI/kimi-code/blob/914549ff404ade6c8ff5d55ad23c8d9c4fbf3e58/apps/kimi-code/src/cli/sub/web/run.ts)
[Usage entries](https://github.com/MoonshotAI/kimi-code/blob/914549ff404ade6c8ff5d55ad23c8d9c4fbf3e58/packages/oauth/src/managed-usage.ts)
[Usage display](https://github.com/MoonshotAI/kimi-code/blob/914549ff404ade6c8ff5d55ad23c8d9c4fbf3e58/apps/kimi-code/src/utils/usage/usage-format.ts)
[Server start](https://github.com/MoonshotAI/kimi-code/blob/914549ff404ade6c8ff5d55ad23c8d9c4fbf3e58/packages/kap-server/src/start.ts)
[ACP commands](https://github.com/MoonshotAI/kimi-code/blob/914549ff404ade6c8ff5d55ad23c8d9c4fbf3e58/packages/acp-server/src/builtin-commands.ts)

## Captured fixtures (`captured, not edited`)

- **Date:** 2026-11-26
- **CLI version:** `kimi 2.8.0` (`kimi --version` -> `2.8.0`)
- **Platform:** Linux x86_64
- **Provenance:** captured, not edited (scanned for tokens, API keys, e-mail addresses, `/home/` paths, usernames and hostnames; zero matches).

### Real model turns (3 successful model turns total)

Turns 1 and 2 ran in a new empty temporary directory with no `AGENTS.md`; Turn 3 ran in a new temporary directory containing only `notes.txt` (`alpha\n`) and no `AGENTS.md`. All three used stdin from `/dev/null` and the cheapest subscription model alias shown by `kimi provider list` (`kimi-code/k3`). Stderr was empty (0 bytes) and exit status was `0` on all three turns.

1. **`captured-start.stdout.jsonl`** (exit `0`, stderr empty):
   ```sh
   kimi -m kimi-code/k3 -p "Reply with the single word OK." --output-format stream-json
   ```
2. **`captured-reply.stdout.jsonl`** (exit `0`, stderr empty, same empty temporary directory):
   ```sh
   kimi -S session_4d58d263-d61a-48ac-88fe-62125c2b86b8 -m kimi-code/k3 -p "Reply with the single word OK." --output-format stream-json
   ```
3. **`captured-tool-turn.stdout.jsonl`** (exit `0`, stderr empty, new temporary directory with `notes.txt` containing `alpha\n`):
   ```sh
   kimi -m kimi-code/k3 -p "Read notes.txt with your file tool, then reply with the single word in it." --output-format stream-json
   ```

### Zero-cost error captures (0 model turns)

Each error capture ran in an empty temporary working directory with `HOME=/tmp/kimi-capture-env` and stdin from `/dev/null`.

3. **`captured-unknown-model.stdout.jsonl`** + **`captured-unknown-model.stderr.txt`** (exit `1`):
   ```sh
   kimi -m nonexistent-model-probe -p "Reply with the single word OK." --output-format stream-json
   ```
4. **`captured-session-not-found.stdout.jsonl`** + **`captured-session-not-found.stderr.txt`** (exit `1`):
   ```sh
   kimi -S bogus-session-id-0000 -p "Reply with the single word OK." --output-format stream-json
   ```
5. **`captured-missing-login.stdout.jsonl`** + **`captured-missing-login.stderr.txt`** (exit `1`):
   ```sh
   kimi -p "Reply with the single word OK." --output-format stream-json
   ```
6. **`captured-plan-rejected.stderr.txt`** (exit `1`, stdout empty):
   ```sh
   kimi --plan -p "Reply with the single word OK." --output-format stream-json
   ```

## Synthetic fixtures (`synthetic, not measured`)

These files are synthetic, not measured, and exercise stream and error edge cases without spending additional model calls or leaking local paths:

- **`synthetic-multi-message.stdout.jsonl`**: synthetic, not measured — multiple whole `assistant` JSONL messages (plus non-JSON noise, null content, and whitespace-only content), terminated by `session.resume_hint`.
- **`synthetic-no-assistant.stdout.jsonl`**: synthetic, not measured — `system.version` and `session.resume_hint` with no assistant content.
- **`synthetic-no-completion.stdout.jsonl`**: synthetic, not measured — `system.version` and `assistant` content without a terminal `session.resume_hint`.
- **`synthetic-wrong-directory.stderr.txt`**: synthetic, not measured — directory-mismatch stderr modeled after the error observed when invoking `-S` from another directory (the live error capture was discarded because `See log:` contained a `/home/` path).
