# Proxenos README demo

This directory holds the [VHS](https://github.com/charmbracelet/vhs) tape scripts for the README terminal recording.

## Files

- `proxenos.tape` — full recording (Frames 1–3; Frame 3 invokes Claude Code and spends one Claude + Codex delegation).
- `proxenos-dry.tape` — dry recording identical to `proxenos.tape` minus Frame 3, so Frames 1–2 can be re-rendered without making any model calls.
- `proxenos-dry.gif` — rendered output of `proxenos-dry.tape` for review.

## What each frame shows

Hidden setup (`Hide` / `Show`) unsets `PROMPT_COMMAND`, sets a neutral prompt (`export PS1='$ '`), defines `mask()`, and clears the terminal before recording starts.

1. **Frame 1 (`proxenos --version`)**: prints the installed Proxenos version.
2. **Frame 2 (`proxenos doctor | mask`)**: checks the client integration (`claude-code.registration`), state directory permissions (`state_dir.permissions`), discovered provider CLIs (`cli.*`), and performs a live MCP `initialize` + `tools/list` handshake (`claude-code.handshake`).
3. **Frame 3 (`claude -p ... | jq -c '...' | mask`, full tape only)**: runs one real delegation from Claude Code (`--model haiku`) to the Proxenos `codex` tool (`model: gpt-6.1-terra`, `effort: low`) using `--output-format stream-json --verbose`, filtered with `jq -c` to show:
   - the `tool_use` block naming the Proxenos `codex` tool and its `input`;
   - from `tool_result`, the D2 envelope's `failure`, `reported.content`, and `observed.duration_ms`;
   - the final `result` text.

## Privacy filter (`mask`)

Setup defines:

```sh
mask() { sed -e "s#$HOME#~#g"; }
```

**What this filter does and cannot do:** `mask` **only** abbreviates literal occurrences of `$HOME` to `~` (for example, turning `/Users/<name>/.local/bin/proxenos` into `~/.local/bin/proxenos`). It does **not** redact email addresses, hostnames, account names appearing outside `$HOME`, API tokens, plan names, or usage percentages. Always review rendered frames before publishing.

## Re-recording

Requirements:

- `vhs` (`0.12.1` tested), `ttyd`, `ffmpeg`, `sed`, and `proxenos` on `PATH`
- An integrated client (`proxenos integrate claude-code`) and healthy checks (`proxenos doctor` all `[ok]`)
- For the full tape (`proxenos.tape`): `claude`, `jq`, `codex`, active authentication/quota, and `gif2webp` (from `webp`) if local `ffmpeg` lacks `libwebp`

Ensure the `proxenos` binary on `PATH` and the binary referenced by your client registration match the build you want to demonstrate, then run from the repository root:

```sh
# Dry recording (Frames 1-2 only, zero model calls)
vhs docs/demo/proxenos-dry.tape

# Full recording (Frames 1-3, spends model calls)
vhs docs/demo/proxenos.tape
```

### WebP output note

VHS 0.12.1 delegates `.webp` outputs to `ffmpeg`. Because Homebrew `ffmpeg 9.1` on the demo host is built without `libwebp`, `Output "docs/demo/proxenos.webp"` is commented out in `proxenos.tape` (leaving an active `.webp` `Output` causes `vhs` to abort before writing `.gif`). Convert the rendered GIF to WebP with:

```sh
gif2webp -q 85 docs/demo/proxenos.gif -o docs/demo/proxenos.webp
```
