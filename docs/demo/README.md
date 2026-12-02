# Proxenos terminal demo

The clip shows Proxenos 0.1.3, a `doctor` handshake in an isolated profile, and a replay
of a recorded Agy response. The live call used a direct stdio MCP client with Proxenos
started as `proxenos mcp --client codex`. It called `antigravity` with
`gemini-4-hydrogen-xhigh` and displayed the returned `OK` and measured duration.

`live-display.jsonl` contains the selected request metadata and response fields shown
in the recording. The tape uses this file and consumes zero model calls during rendering.

To render from this directory, prepare an isolated profile with the 0.1.3 binary and the
Codex and Agy CLIs on its `~/bin` path. Register Proxenos for Claude Code in that profile
so `doctor` can verify its stdio handshake. The tape replaces the isolated home path
with `~` in the diagnostic output.

```sh
vhs proxenos.tape
gif2webp -q 85 proxenos.gif -o proxenos.webp
```
