# GitHub Copilot CLI print mode

The delegation captures were taken on Linux x86_64 with GitHub Copilot CLI 1.0.116 on
2026-11-26, using an empty working directory and disposable profiles. The
compiled-binary tests play the captured bytes through the Proxenos stub.
They do not start Copilot. Other event sequences constructed in the tests
are synthetic.

## Provider version probe

A second `copilot --version` capture on macOS x86_64 on 2026-12-01 matched
`captured-usage-macos-copilot-version.stdout.txt` byte for byte, including the update
hint on the second line. The command exited 0 with empty stderr.

## Successful start and reply

A deterministic local HTTP fixture served Copilot's documented OpenAI-compatible
local-provider mode. It returned the same short answer via server-sent events
for both requests. Copilot made one request per turn. The child processes could
reach only the fixture's loopback port. No hosted provider, account, token or
model inference was involved. See [GitHub's local provider documentation](https://docs.github.com/en/copilot/how-tos/copilot-cli/customize-copilot/add-llm-models).

The CLI inherited `COPILOT_PROVIDER_TYPE=openai`, a loopback
`COPILOT_PROVIDER_BASE_URL` ending in `/v1`, `COPILOT_MODEL=proxenos-local`
and `COPILOT_PROVIDER_WIRE_API=completions`. Both invocations used
`--no-auto-update --no-custom-instructions --disable-builtin-mcps
--disable-client-telemetry --output-format json --allow-all --stream off
--model proxenos-local --reasoning-effort medium`.
The start used `-p "Return the fixed answer."`. The reply added
`--resume=862fd7f3-7ae3-47d6-b775-a11817f3dc50` and used
`-p "Return the fixed answer again."`. Both returned exit status zero and empty stderr.
A separate pair also completed with model and effort omitted from argv.

Only the contiguous stdout suffix beginning with `assistant.turn_start` and
ending at EOF is included from each invocation. Every byte in each suffix is
original, including the final newline. Earlier events contained bundled skill
descriptions and instructions from the CLI. The whole streams were hashed
before selecting these excerpts.

| File | Full stdout bytes | SHA-256 of full stdout | Excerpt bytes |
| --- | ---: | --- | ---: |
| `captured-start-suffix.stdout.jsonl` | 9730 | `d5a263ab2cf363ea87486cc08ff6c24ce795eaef397067222fa11dfdfd94b0b7` | 5664 |
| `captured-reply-suffix.stdout.jsonl` | 5969 | `c66b78ff7c86623a37e10e19d00c15b39cd29b5424e9e4338c632de68e331a03` | 2228 |

The terminal record reports session-level usage, including premium requests.
The two captures do not establish the token counts, prices or paid usage of a
GitHub-hosted turn.

## Local provider HTTP 503

On 2026-12-02, Copilot CLI 1.0.118 ran on WSL x86_64 against a loopback-only
OpenAI-compatible fixture. Every completion request returned HTTP 503 with
`Retry-After: 0`. After six requests the CLI emitted a `session.error` query
event with `statusCode: 503` and exited 1 with empty stderr. The terminal result
reported exit code 1.

`captured-local-503-suffix.stdout.jsonl` contains 4,309 original bytes from the
`session.error` through EOF. The full stream contained 19,791 bytes. The earlier
events contained bundled instructions. The capture measures this local failure.
The hosted timeout and late process exit remain tracked in
[#110](https://github.com/mateusz-klatt/proxenos/issues/110).

## Startup failures

Both failures used a fresh signed-out profile, denied network syscalls and
`--no-auto-update --no-custom-instructions --disable-builtin-mcps
--output-format json -p "Reply with OK."`. Both exited with status one before
contacting a provider. Each included file is its entire original stream.

- `captured-missing-login.stdout.jsonl` and `captured-missing-login.stderr.txt`
  are the start. Copilot emitted a session UUID and a failing result even though
  it had no authentication information. Its reported premium requests and API
  duration were both zero.
- `captured-unknown-session.stderr.txt` is the reply with
  `--resume=00000000-0000-4000-8000-000000000001`. stdout was empty.

Each fixture was checked for credentials, personal paths, account e-mail
addresses and sign-in links before inclusion.

## macOS subscription usage

Measured on 2026-11-30 on macOS x86_64 with GitHub CLI 2.106.0 and GitHub
Copilot CLI 1.0.117. Each command ran in a temporary directory with closed
standard input, `GH_PROMPT_DISABLED=1`, `NO_COLOR=1` and `GH_DEBUG` unset.
All commands exited 0 with empty stderr.

| File | Command | Capture |
| --- | --- | --- |
| `captured-usage-macos-copilot-version.stdout.txt` | `copilot --version` | Verbatim |
| `redacted-usage-macos-copilot-help.stdout.txt` | `copilot --help` | Redacted capture |
| `captured-usage-macos-copilot-help-billing.stdout.txt` | `copilot help billing` | Verbatim |
| `captured-usage-macos-copilot-help-commands.stdout.txt` | `copilot help commands` | Verbatim |
| `captured-usage-macos-gh-version.stdout.txt` | `gh --version` | Verbatim |
| `redacted-usage-macos-gh-usage.stdout.http` | `gh api --hostname github.com --method GET --include --header "Cache-Control: no-cache" /copilot_internal/user` | Redacted capture |
| `redacted-usage-macos-gh-usage-repeat.stdout.http` | Same GET, repeated 26 seconds later | Redacted capture |

The help capture replaces the example session UUID. The two HTTP captures
replace `id`, `login`, `access_type_sku`, `analytics_tracking_id`,
`assigned_date`, the five `endpoints` values and these header values with
`<REDACTED>`: `Etag`, `X-Github-Edge-Region`, `X-Github-Request-Id`,
`X-Oauth-Client-Id`, `X-Oauth-Scopes`, `X-Ratelimit-Limit`,
`X-Ratelimit-Remaining`, `X-Ratelimit-Reset` and `X-Ratelimit-Used`.
The organization and enterprise lists were empty. The repeat fixture also
redacts the original offset of the three `timestamp_utc` fields by storing
the same instants in UTC. The mixed line endings written by `gh` are preserved.

Copilot's billing help describes `/usage` as an interactive display of
account and local session usage. The top-level CLI lists no standalone
quota subcommand. Only version and help commands were sent to Copilot. The
quota reads used `gh` to send a bodyless account GET, without starting a
Copilot session or submitting anything to a model. The endpoint is internal,
and the account selected by `gh` can differ from the account selected by Copilot
CLI. It supplies no per-model prices, usage, or limits.
See the [GitHub CLI API manual](https://cli.github.com/manual/gh_api).

Both GETs returned HTTP 200 without an `Age` header. The first snapshot
timestamp was in the same UTC second as HTTP `Date`. The second response
reused that snapshot instant (with a different UTC offset in its timestamp)
and the same counters under a later HTTP `Date`, despite the no-cache request
header. Both responses advertised a private 60-second cache lifetime. The
premium snapshot had a negative remaining balance, a reported 0% remaining,
and separate overage counters. Chat and completions were unlimited.
