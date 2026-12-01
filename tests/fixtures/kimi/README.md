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
subscription plan, or model prices. No login or credential refresh ran. Proxenos reports
Kimi usage as unavailable pending a verified authenticated read.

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
