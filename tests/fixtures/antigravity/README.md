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

## Synthetic fixtures

Live `agy` `SUCCESS` turn output and print-timeout output have yet to be captured. The following
two fixtures are synthetic.

- `finished.json` and `timeout.json`: synthetic. The field names and success and error shapes come
  from the measurements recorded in `server/agy/index.js` and its tests at claude-delegator commit
  `56975da34f8a1821ac21950108c9ee031b0149fe`. That checkout contains no raw Antigravity
  print-result fixture. The response text and conversation ID here were written for Proxenos. A
  reported print timeout can still carry a conversation ID.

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
