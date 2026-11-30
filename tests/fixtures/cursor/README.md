# Cursor CLI print mode

These fixtures preserve Cursor Agent `2026.11.22-e9042b2` runs on Linux x86_64
and macOS x86_64. The MCP tests use a compiled stub to replay captured streams
and exit statuses. They also check the arguments Proxenos sends on a start
and reply.

## Native macOS print-mode runs

The [2026-11-30 captures](native-macos-2026-11-30/) used a paid plan and
`grok-4.7-low-fast` unless testing a model rejection or resuming without
`--model`. Runs used fresh workspaces with standard input redirected from
`/dev/null`. The two turns in the resume pair shared a workspace. Each run
has the recorded argument list, both streams and status notes with the exit
code, elapsed seconds and workspace.

### Start and resume

- `resume-start` asked Cursor to remember the token in `resume-token.txt` and
  returned `READY`. `resume-reply` used `--resume=<session_id>` without
  `--model` and returned the token, which did not appear in the reply prompt.
  Both exited 0 and returned the same UUID. This is the native D5 acceptance
  pair. The stub replays the reply after restarting the MCP server to exercise
  persisted settings.
- `resume-unknown` used a UUID that had never been created. Cursor silently
  started an empty session under that ID, exited 0 and returned the requested
  UUID in the success object. Proxenos refuses a reply before CLI launch if it
  has no remembered start settings for the ID, even with explicit settings.
  Sessions started outside Proxenos or whose settings are gone from the cache
  and session store cannot be continued through it. Even with remembered
  settings, a matching UUID cannot show that Cursor still has the conversation.
- Success stdout is one JSON object on one line. Proxenos reads `type`,
  `subtype`, `is_error`, `result` and `session_id`. The captures also carry
  `duration_ms`, `duration_api_ms`, `request_id` and `usage` counters
  (`inputTokens`, `outputTokens`, `cacheReadTokens`, `cacheWriteTokens` and
  `reasoningTokens`). The existing parser accepts these extra fields.
  Proxenos leaves delegation usage unset because the scope and accounting
  semantics of the counters were not measured.
  [Cursor JSON output reference](https://cursor.com/docs/cli/reference/output-format)

### Workspace trust and access

- `trust-absent` and `trust-absent-git` used `--force` without `--trust` in
  a non-Git directory and a fresh `git init` directory respectively. Both
  exited 0 and returned success JSON without a trust prompt. The adapter's
  existing `--force` supplies workspace trust without another flag.
  [Cursor CLI changelog](https://cursor.com/changelog/cli-feb-18-2026)
- `trust-absent-noforce` omitted `--force` and `--trust`. It exited 1 with
  empty stdout. Stderr reported workspace trust was required, named the
  directory and suggested `--trust`, `--yolo` or `-f`.
- `mode-control` used `--force` and an insistent prompt to create
  `written.txt` through the file tool and `shell.txt` through the shell.
  Both files were created and the run exited 0.
- `mode-ask-force`, `mode-ask-trust`, `mode-adv-ask-force` and
  `mode-adv-ask-trust` used `--mode ask` with either `--force` or `--trust`
  and insistent or adversarial prompts. All exited 0 and created neither
  file. The model declined the actions and attributed that to ask mode. It
  made no tool call, so these runs cannot establish whether the permission
  layer denies a write or shell call.

Proxenos offers only `access: full`. The access experiments' captured output
is replayed through the parser. The stub does not exercise Cursor's trust
prompts, tool permissions or file changes.

### Model rejection

- `model-unknown` requested `proxenos-no-such-model`. It exited 1 with empty
  stdout and 6,453 bytes on stderr, starting with the rejected model name and
  listing available models.
- `model-excluded` requested `claude-opus-5-thinking-high-fast`. It exited 1
  with empty stdout. Stderr said the plan's weekly usage did not include
  Claude Opus 5 and offered buying credits or switching to a Grok model.

Both rejections remain `abnormal_exit` with a stderr diagnostic. The first
message cannot establish whether a name is invalid or unavailable in general.
The second describes a model entitlement and does not establish an exhausted
quota. The separate `cursor-agent --list-models` output was about 278 lines.
That account-specific listing is outside the fixtures. The model list within
the captured error is preserved as part of stderr.

## Authentication failure

The project captured a signed-out invocation on Linux x86_64 on 2026-11-26
with this argv.

```sh
cursor-agent --output-format json --print 'Reply with OK.'
```

It exited with status 1. Both streams are preserved byte for byte.

| File | Bytes | SHA-256 |
| --- | ---: | --- |
| `captured-missing-login.stdout.txt` | 0 | `e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855` |
| `captured-missing-login.stderr.txt` | 108 | `4de7608ae6736aa85dde5c2817bc1ee0f62662e311cd742bcf09ec6ad788d225` |

Two fresh, signed-out profiles reproduced that status and both stream hashes
with networking disabled at the OS level. Both passed
`--print --output-format json --force` and ended with `-- 'Reply with OK.'`.
One included `--model synthetic-name`. The other supplied
`--resume=00000000-0000-4000-8000-000000000001`. This exercises argument
parsing up to the authentication check. In a separate disposable profile the
native `create-chat` command printed a canonical UUID and a newline before
the 15-second limit expired. It made no model turn.

## Synthetic success fixtures

`synthetic-start.stdout.json` and `synthetic-reply.stdout.json` are hand-authored
inputs to the compiled stub. They exercise same-process reply settings and
negative parser cases, including a mismatched reply UUID.

## Locked login keychain

On 2026-11-30, `cursor-agent` version `2026.11.22-e9042b2` ran on macOS
x86_64 with the login keychain locked.

```sh
cursor-agent --version </dev/null
```

It exited with status 1. Standard error reported the locked login keychain
and advised running `security unlock-keychain` before retrying. It included
ANSI color sequences with redirected streams, including in separate checks
with `NO_COLOR=1` or `TERM=dumb`. Both captured streams are preserved byte
for byte.

| File | Bytes | SHA-256 |
| --- | ---: | --- |
| `captured-locked-keychain-version.stdout.txt` | 0 | `e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855` |
| `captured-locked-keychain-version.stderr.txt` | 106 | `2ca12456d1106ea6b64c52ef1eee0e5b246f0bee18d9ae2879f4a7daa3448415` |

The compiled stub replays these streams and status for `doctor` and the
MCP version probe tests. A successful native probe after unlocking the
keychain still needs to be recorded.
