# Captured CLI diagnostics

`captured-cursor-locked-keychain-version.stderr.txt` preserves the 106-byte stderr from
`cursor-agent --version` on macOS with a locked login keychain. The CLI exited with status 1
and no stdout. The original capture was added by `4b9fa0e` in
`tests/fixtures/cursor/captured-locked-keychain-version.stderr.txt`.

SHA-256 `2ca12456d1106ea6b64c52ef1eee0e5b246f0bee18d9ae2879f4a7daa3448415`.

The compiled stub replays these bytes during tests of the shared diagnostic path.
