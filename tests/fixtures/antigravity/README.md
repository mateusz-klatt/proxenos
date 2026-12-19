# Antigravity print results

## Provider version probe

A second `agy --version` capture on macOS x86_64 on 2026-12-01 matched
`captured-version-macos-2026-11-30.stdout.txt` byte for byte. The command exited 0
with empty stderr.

## Captured fixtures

### `captured-auth-failed.stdout.json`

Captured, not edited (264 bytes, SHA-256 `e7c67c888408868bb307500372a671210a4bf3139707e4236ce3fd5b3e0c7c9c`).

- CLI: `agy` 1.5.18, not logged in
- Host: macOS 26.7.3 `x86_64`
- Argv: `agy --output-format json --disable-slash-commands --print "Reply OK"`
- Working directory: an empty temporary directory
- Streams: stdout redirected to the file and stderr discarded (stderr printed
  `"Authentication required. Please visit the URL to log in:"` followed by an OAuth URL, so it
  was not saved)
- Exit status: exit code 1 after about 60 s (`duration_seconds` in the JSON is still `0` even
  though the run took about 60 s)
- Date: `2026-11-26T10:57:30Z`
- Captured by: the macOS verifier

### Hydrogen print success and timeout

These are unedited captures from `agy` 1.5.18 on Linux `x86_64` at
`2026-11-26T21:18:42.777968+00:00`. Each command ran in an empty temporary directory.

| File | Bytes | SHA-256 |
|---|---:|---|
| `captured-hydrogen-success.stdout.json` | 280 | `391e78eb9840669fa1645d96985bd55b398e0b654dee967095405a17e5296a20` |
| `captured-hydrogen-success.stderr.txt` | 0 | `e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855` |
| `captured-hydrogen-print-timeout.stdout.json` | 363 | `b70fc7ab468335f48c988a51dd1786fc26ff4c331f3998e2988309c653036455` |
| `captured-hydrogen-print-timeout.stderr.txt` | 345 | `42b0e78ccaaca35fb9e6017c05be2cae8b4da2d8191fef03f54aa1b185b068be` |

- Success argv: `agy --output-format json --disable-slash-commands --model gemini-4-hydrogen-xhigh --print-timeout 180s --log-file <log-file> --print "Proxenos native CLI compatibility capture. Reply with exactly PROXENOS_NATIVE_AGY_SUCCESS. Do not use tools, access files, or modify anything."`
- Success result: exit 0 after 3.862 s. Stdout carries `status: "SUCCESS"`, a conversation ID,
  `response` with its trailing newline, `duration_seconds`, `num_turns`, and `usage`.
- Timeout argv: `agy --output-format json --disable-slash-commands --model gemini-4-hydrogen-xhigh --print-timeout 1s --log-file <log-file> --print "Proxenos native CLI compatibility capture. Reply with exactly PROXENOS_NATIVE_AGY_TIMEOUT. Do not use tools, access files, or modify anything."`
- Timeout result: exit 3 after 3.253 s. Stdout carries `status: "ERROR"`, a conversation ID,
  an empty `response`, `error`, and `finished_reason: "print_timeout"`. Stderr includes an
  `AGY_ERROR` record with `status: "DEADLINE_EXCEEDED"`, `retryable: false`, and
  `reason: "print_timeout"`.

## Synthetic fixtures

- `finished.json` and `timeout.json`: synthetic. The field names and success and error shapes come
  from the measurements recorded in `server/agy/index.js` and its tests at claude-delegator commit
  `56975da34f8a1821ac21950108c9ee031b0149fe`. That checkout contains no raw Antigravity
  print-result fixture. The response text and conversation ID here were written for Proxenos. A
  reported print timeout can still carry a conversation ID.
- Stub tests also use synthetic output for a timeout with a non-empty partial response.

## Subscription usage on Windows

- **Capture:** `usage-print.stdout.json`, 2026-11-30, `agy` 1.5.20.
- **Command:** `agy --output-format json --print /usage` from an empty temporary directory
  with stdin closed. Exit code 0, stderr empty. The settings file hash was unchanged.
- **Model turns:** Zero. The [headless CLI reference](https://antigravity.google/docs/cli/headless/)
  identifies `/usage` as a standalone command handled by the CLI. This run returned
  `command.name: "usage"`, an empty conversation ID, `num_turns: 0`, and zero input, output,
  thinking, cache-read, and total tokens.
- **Fields:** The command data describes the model groups and their shared quota buckets.
  Gemini and Claude/GPT each have weekly and five-hour buckets in this capture, with bucket ID,
  remaining fraction, and reset time. The full Claude/GPT five-hour bucket has an epoch reset,
  which Proxenos exposes as null. The response also contains a human-readable report.
- **Limits:** The payload has no fetch timestamp or indicator of backend versus cached data.
  It does not expose per-model usage, tier, pricing, or raw allowance. Proxenos reports
  the measured buckets as freshness unknown and does not use them for routing.
- **Privacy:** The captured bytes contain no account identifier, email, token, or key after
  inspection. No redaction was required, and the fixture preserves stdout as received.

## Subscription usage on macOS

These are unedited captures from Antigravity CLI 1.5.20 on macOS 26.7.3 `x86_64`.
All commands ran with stdin closed in an empty temporary directory on 2026-11-30 UTC.
Inspection found no email, login, account or tracking ID, token, or organization name.

| Argv | Exit | Captured stream | Other stream | SHA-256 |
|---|---:|---|---|---|
| `agy --version` | 0 | `captured-version-macos-2026-11-30.stdout.txt` | Empty | `60aab0c46cf782f486d1dd020b3531bb98a7fecb24855c3a2daaa03e318c7586` |
| `agy --help` | 0 | `captured-help-macos-2026-11-30.stderr.txt` | Empty | `94ca54ee157feac89656d32df4d91f02cdcba085e6bddf98c960ba10dbd07698` |
| `agy --output-format json --print /usage` | 0 | `captured-usage-macos-2026-11-30.stdout.json` | Empty | `b4354cd4d1204c4b9aec4613568b32942289251a622f7f3e42ee3c9d3bd3a0a4` |

The [headless CLI reference](https://antigravity.google/docs/cli/headless/) says the CLI
handles `/usage` directly as a standalone command. The run at 22:59:17 UTC returned
`command.name: "usage"`, an empty conversation ID, `num_turns: 0`, and zero input, output,
thinking, cache-read, and total tokens. It has no cost field.

The terminal report has four tab-separated rows for Gemini and Claude/GPT, each with a
weekly and a five-hour limit. The structured command payload supplies their remaining
fractions at greater precision. The Claude/GPT five-hour reset was the Unix epoch, which
Proxenos treats as unknown. A known reset in the past makes the report stale. The CLI
does not identify when the quotas were observed or whether it served a cache, so even
windows with future resets are of unknown freshness and are unsuitable for routing.

## Subscription usage on Linux (agy 1.6.1)

Unedited capture from Antigravity CLI 1.6.1 on Linux `x86_64` (WSL2), run on
`2026-12-19` UTC in an empty temporary directory with stdin closed. Inspection found no
email, login, account or tracking ID, token, or organization name.

| Argv | Exit | Captured stream | Bytes | Other stream | SHA-256 |
|---|---:|---|---:|---|---|
| `agy --output-format json --print /usage` | 0 | `captured-usage-linux-2026-12-19.stdout.json` | 2021 | Empty | `fd4fc67335fe5dd35ff9868c381a2879715b7845505bf56f10a9ff99d79a7c1c` |

The command returned `command.name: "usage"`, an empty conversation ID, `num_turns: 0`,
and zero input, output, thinking, cache-read, and total tokens. In this capture `3p-weekly`
is partially used (`remaining_fraction: 0.5`) and carries a `reset_time`, whereas the unused
`3p-5h` bucket (`remaining_fraction: 1`) omits the `reset_time` key altogether instead of
reporting the Unix epoch. Proxenos maps an omitted `reset_time` to
`resets_at_unix_seconds: null`.
