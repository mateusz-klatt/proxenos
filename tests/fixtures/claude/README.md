# Claude Code print results

## Provider version probe

A second `claude --version` capture on macOS x86_64 on 2026-12-01 matched
`captured-usage-version-macos-2026-11-30.stdout.txt` byte for byte. The command
exited 0 with empty stderr.

## Captured fixtures (captured, not edited)

- **Date**: 2026-11-26
- **CLI version**: `2.1.332 (Claude Code)`
- **Platform**: Linux x86_64
- **Working directory**: fresh empty temporary directories under `/tmp`
- **Model calls spent**: 4 successful model turns total (`captured-start-ok`, `captured-resume-ok`, `captured-canary-start`, and `captured-canary-resume`); all other captures spent 0 model calls.
- **Privacy scan**: Every captured file was scanned for tokens, e-mail addresses, home paths (`/home/...`), hostnames, and account or organization IDs; none appeared. The field `credential_expires_at` present in authenticated responses is an ISO-8601 token expiry timestamp, not a credential. All captured files are stored byte-for-byte (**captured, not edited**).

### Exact invocations

1. `captured-start-ok.stdout.json` (exit code 0, stderr empty; model call 1 of 4):
   ```sh
   claude -p --output-format json --permission-mode plan --model haiku \
     --append-system-prompt "Advise the caller and leave the workspace as you found it." \
     -- "Reply with the single word OK."
   ```
   Observed: invoked with `--model haiku`; `modelUsage` reported `claude-sonnet-5-5` (`total_cost_usd: 0.22713859999999997`, `session_id: 76655224-21a2-4670-925b-2681c62f95a3`).

2. `captured-resume-ok.stdout.json` (exit code 0, stderr empty; model call 2 of 4):
   ```sh
   claude -p --output-format json --permission-mode plan --model haiku \
     --resume 76655224-21a2-4670-925b-2681c62f95a3 \
     -- "Reply with the single word OK."
   ```
   Observed: `modelUsage` and `total_cost_usd` (`0.24204239999999996`) are cumulative across the session (start + reply), while top-level `usage` reflects the resumed turn.

3. `captured-canary-start.stdout.json` (exit code 0, stderr empty; model call 3 of 4):
   ```sh
   claude --print --output-format json --permission-mode plan --disable-slash-commands \
     --model haiku --append-system-prompt "If asked for the codeword, answer ZEBRA-41." \
     -- "Reply with the single word OK."
   ```
   Observed: `result: "OK"`, `session_id: 045dfd54-03fc-4163-8786-08b36ac575f6`, `modelUsage` reported `claude-sonnet-5-5`, `total_cost_usd: 0.19139109999999998`.

4. `captured-canary-resume.stdout.json` (exit code 0, stderr empty; model call 4 of 4):
   ```sh
   claude --print --output-format json --permission-mode plan --disable-slash-commands \
     --model haiku --resume 045dfd54-03fc-4163-8786-08b36ac575f6 \
     -- "What is the codeword? Reply with it only."
   ```
   Observed: resumed without `--append-system-prompt` and returned `result: "ZEBRA-41"` with cumulative `total_cost_usd: 0.2493133` and `modelUsage` reporting `claude-sonnet-5-5`, confirming the appended system prompt persisted across `--resume`.

5. `captured-unknown-model.stdout.json` and `captured-unknown-model.stderr.txt` (exit code 1; 0 model calls):
   ```sh
   claude -p --output-format json --permission-mode plan --model nonexistent-model-xyz \
     -- "Reply with the single word OK."
   ```
   Note: `is_error` is `true` even though `subtype` is `"success"`, with `api_error_status: 404` and `api_error_type: "not_found_error"`.

6. `captured-not-logged-in.stdout.json` (exit code 1, stderr empty; 0 model calls):
   ```sh
   env -u ANTHROPIC_API_KEY claude --bare -p --output-format json --permission-mode plan \
     -- "Reply with the single word OK."
   ```

7. `captured-bogus-resume.stderr.txt` (exit code 1, stdout empty; 0 model calls):
   ```sh
   claude -p --output-format json --permission-mode plan \
     --resume 00000000-0000-4000-8000-000000000000 \
     -- "Reply with the single word OK."
   ```

8. `captured-local-command.stdout.json` (exit code 0, stderr empty; 0 model calls):
   ```sh
   env -u ANTHROPIC_API_KEY claude --bare -p --output-format json --permission-mode plan \
     -- "/cost"
   ```
   Note: demonstrates a zero-turn (`num_turns: 0`, `local_command: "cost"`) local command exit with exit code 0 and `is_error: false`, which Proxenos rejects as a failure because no model turn ran.

## Synthetic fixtures (synthetic, not measured)

These files are **synthetic, not measured**. They follow the JSON result layout measured above to test error paths that cannot be captured without exhausting quota, hitting a turn limit, or triggering tool denials:

- `synthetic-quota-error.stdout.json`: rate-limit / quota failure (`is_error: true`, `api_error_type: "rate_limit_error"`, reset hint in `result`).
- `synthetic-error-max-turns.stdout.json`: non-`"success"` terminal subtype (`subtype: "error_max_turns"`, `is_error: false`, both a partial `result` and an `errors` array so tests assert `errors` takes precedence over `result`, with non-zero usage and cost).
- `synthetic-permission-denial.stdout.json`: empty `result` with a non-empty `permission_denials` list, classified as `refusal`.

## Subscription usage captures

`usage-macos.stdout.json` and `usage-macos-utc.stdout.json` are redacted captures from Claude Code
`2.1.333` on 2026-11-30, macOS x86_64. Each command ran in a fresh empty temporary directory with
stdin closed, exited 0, and produced empty stderr.

`captured-usage-version-macos-2026-11-30.stdout.txt` preserves `claude --version` stdout
from the same build and UTC date. The command exited 0 with empty stderr.

```sh
claude -p /usage --output-format json --setting-sources '' --strict-mcp-config --no-session-persistence
TZ=UTC claude -p /usage --output-format json --setting-sources '' --strict-mcp-config --no-session-persistence
```

The first command displayed reset times in the host's local zone, and the second displayed the
same resets in UTC. Both returned `local_command: "usage"`, `num_turns: 0`, `duration_api_ms: 0`,
`total_cost_usd: 0`, zero token counters, and an empty `modelUsage` object. The stdout bytes are
preserved apart from replacements in `session_id`, `uuid`, `credential_expires_at`, and the local
usage breakdown in `result` (which includes settings paths and extension names). The local-zone
capture also replaces the host's time zone label in its two reset lines. The remaining captures
contain no credentials, account identifiers, or organization names.

`usage-linux-utc-2026-12-04.stdout.json` is a redacted capture from Claude Code `2.1.336` on
2026-12-04, Linux x86_64. The command ran in a fresh empty temporary directory with stdin closed
and `CLAUDECODE` removed from its environment, exited 0, produced empty stderr, and spent no
model call. `captured-usage-version-linux-2026-12-04.stdout.txt` preserves `claude --version`
stdout from the same build and date. That command also exited 0 with empty stderr.

```sh
env -u CLAUDECODE TZ=UTC claude -p /usage --output-format json --setting-sources '' --strict-mcp-config --no-session-persistence
```

The result has `local_command: "usage"`, `num_turns: 0`, `duration_api_ms: 0`,
`total_cost_usd: 0`, zero token counters, and an empty `modelUsage` object. Both reset lines read
`resets Dec 11, 7am (UTC)`. The date and time are joined by a comma where the macOS captures have
` at `, and a reset on the hour has no minutes. A run on the same host about two hours earlier,
which was not kept, printed `Dec 11, 6:59am (UTC)` for the same windows. The stdout bytes are
preserved apart from the replacements made in the macOS captures: `session_id`, `uuid`,
`credential_expires_at`, and the local usage breakdown in `result`. The capture contains no
credentials, account identifiers, or organization names.

The installed 2.1.336 program asks its runtime for an en-US date whatever the user's locale is,
leaves out the minutes when they are zero, and adds the year when the reset falls in another
calendar year (`Jan 3, 2027, 7am` in the comma form). These points were read from the program's
text. The year form has not been captured. The macOS and Linux captures differ in platform and
in release, so which of the two decides the join is not established.

`usage-print-isolated.stdout.json` is the earlier WIP redacted capture of the first command on
Windows x86_64. Its `session_id` and `uuid` were replaced before it was added. The WIP did not
record its CLI version, exact date, or exit code. This result reports local session costs and zero
turns without subscription windows.
