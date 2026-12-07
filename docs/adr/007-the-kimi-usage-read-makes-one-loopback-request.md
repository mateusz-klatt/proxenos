# 007: The Kimi usage read makes one loopback request

Status: accepted on 2026-12-05. It was proposed on 2026-12-04 together with the change that
implements it ([#164](https://github.com/mateusz-klatt/proxenos/issues/164)) and shipped in 1.1.0.
The owner preferred acceptance as shipped and left the decision to a vote of the coordinating
agents; [vote 7](../votes.md#vote-7-the-kimi-usage-read-2026-12-05) records it.

## Problem

D9 said that Proxenos uses child pipes and leaves account authentication and network access to
the CLIs. Under that rule Kimi had no usage read, and `usage` answered `unavailable` with reason
`no_headless_quota_command`.

Kimi Code 2.9.0 has no command that prints the subscription windows to a pipe:

- `/usage` belongs to the interactive UI, which Proxenos does not drive.
- `kimi -p /usage` was left unrun, because help documents `-p` as model prompt mode.
- `kimi acp` lists a `usage` command, which its published source describes as session token
  usage.
- The local server behind `kimi web` serves the windows at `GET /api/v1/oauth/usage`.

## What was measured

Kimi Code 2.9.0 on Linux x86_64, 2026-12-04. The captures and their notes are in
[tests/fixtures/kimi](../../tests/fixtures/kimi/README.md).

- `kimi web --json --port 0`, from an empty temporary directory with standard input closed,
  printed one line on standard output after about 0.8 seconds and nothing else on either
  stream. The line is a JSON object with `origin` (`http://127.0.0.1:<port>`), `ws_url`, `token`
  and `kimi_agent_protocol_version`. Kimi's command reference documents this mode: it opens no
  browser, mints a bearer token in memory for the process and prints that one line. The
  reference also says that the server binds 127.0.0.1 unless `--host` is passed, and that it
  shuts down on `SIGTERM` with exit status 0.
  [Kimi command reference](https://github.com/MoonshotAI/kimi-code/blob/914549ff404ade6c8ff5d55ad23c8d9c4fbf3e58/docs/en/reference/kimi-command.md)
- A GET of `/api/v1/oauth/usage` with the token as a bearer returned HTTP 200 in about one
  second, with a five-hour entry and two monthly entries. The server closed the connection
  after the response. A second GET returned the same entries.
- The same GET without the token returned HTTP 401.
- A signed-out profile returned HTTP 200 with a body that reports an error of status 401.
- `SIGTERM` to the process group ended the server with exit status 0 within 0.6 seconds.
- The server left its working directory empty. In Kimi's own data directory it appended to its
  log and touched a lock file. On one of the runs it also rewrote its credential file.
- The server's own `GET /openapi.json` lists the route as the managed account usage summary,
  with the entry names `limit5h`, `limit7d`, `monthTotal` and `monthCode`.

## Decision

1. For Kimi, `usage` starts `kimi web --json --port 0` in an empty private directory with
   standard input closed, reads the ready line, sends one GET to that server and stops the
   process group through D6.
2. Proxenos connects to 127.0.0.1 and to no other address. The ready line supplies the port and
   the token. It is refused before any connection in each of these cases: it is not a single JSON
   object ended by a newline, its origin is not `http://127.0.0.1:<port>` with a port above 0, or
   its token could end a header line.
3. The token stays in memory for the length of the read. Proxenos does not log, store or
   return it.
4. Kimi still does the authentication and the request to its service. Proxenos reads no Kimi
   credential and has no TLS client.
5. A release below 2.9.0, or a 2.9.0 prerelease, is not asked to start its server. `usage`
   answers `unmeasured_cli_version`. SemVer build metadata does not change the comparison.
6. The head must separate its lines with CRLF only, and every field name must be non-empty with
   no space or control byte. Otherwise `usage` answers `invalid_report`. The status code is
   read from the status line only. The captured responses declare a
   `content-length` and close the connection. Proxenos answers `invalid_report` for a body whose
   length differs from a declared length, for conflicting declared lengths, and for any
   `transfer-encoding`, which the captures do not use.

D9 in [architecture.md](../architecture.md#d9-usage-reads-subscription-metadata) is written to
this decision.

## What was not chosen

- A GET to Kimi's service with the saved access token. Proxenos would read a credential and
  carry a TLS client. The Windows probe of 2026-11-30 did this by hand and received HTTP 401
  for an expired token.
- `kimi -p /usage`, which can spend a model turn.
- A `kimi web` that is already running. Its token is a file in Kimi's data directory.
- `--socket`. Help does not list it, and the published source refuses it together with `--json`.

## What this does not do

- It does not start the usage route alone. The published 2.9.0 source shows that the server
  start also initialises telemetry when it is enabled, starts a model catalogue refresh, syncs
  a workspace catalogue and settles interrupted worktree setups. Proxenos cannot switch these
  off. It stops the server as soon as the GET has been answered.
- It does not leave Kimi's data directory untouched. The server that the read starts appended
  to Kimi's log and touched a lock file, and on one measured run it rewrote Kimi's credential
  file. Proxenos reads no credential and never opens that file, but the process it starts can
  change it. On 2026-12-07 three reads were measured on each of two Linux hosts, macOS and
  Windows, with Kimi Code 2.9.0 and no read served from the reuse cache. On every host the first
  read rewrote the per-environment credential file (`kimi-code-env-*.json`) with the same
  permissions and size, and the two later reads left it unchanged. On one Linux host, macOS and
  Windows the changed key names were compared, not the values: `access_token`, `refresh_token`
  and `expires_at`, which is Kimi refreshing its OAuth token and rotating the refresh token. On
  the other Linux host the contents were not compared, so the refresh there is inferred. The account
  file (`kimi-code.json`) was checked on the other Linux host and on macOS, and it did not change.
  Every read returned a report, so none signed Kimi out. Not measured: another Kimi process that
  still holds the old refresh token while a read rotates it
  ([issue #189](https://github.com/mateusz-klatt/proxenos/issues/189)).
- It does not hide the port. For the length of the read any local process can connect to it. A
  request without the token was refused.
- It does not survive a change in Kimi. The ready line, the route and the response are
  interfaces that Kimi provides for its own web UI. The reader refuses a shape it was not
  written for.
- It does not tell how old the reading is. The response carries no observation time.
