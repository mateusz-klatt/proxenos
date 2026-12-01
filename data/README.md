# Embedded model catalogue

These are examples for the Proxenos tool schemas. Each model row below names its source. Effort
lists record documented pairings and may be partial. A missing list means the snapshot has no
pairing to advertise. Where an Antigravity or Cursor ID contains an effort suffix, the suffix
is part of the native model ID.

| Provider | Model ID | Effort hints | CLI version | Date (UTC) | Evidence |
|---|---|---|---|---|---|
| Antigravity | `claude-opus-5-5-high` | — | 1.5.20 | 2026-11-30 | Local `agy models` |
| Antigravity | `claude-sonnet-5-5-high` | — | 1.5.20 | 2026-11-30 | Local `agy models` |
| Antigravity | `gemini-3.8-flash-medium` | — | 1.5.20 | 2026-11-30 | Local `agy models` |
| Antigravity | `gemini-4-argon-high` | — | 1.5.20 | 2026-11-30 | Local `agy models` |
| Antigravity | `gemini-4-carbon-high` | — | 1.5.20 | 2026-11-30 | Local `agy models` |
| Antigravity | `gemini-4-hydrogen-high` | — | 1.5.20 | 2026-11-30 | Local `agy models` |
| Antigravity | `gemini-4-hydrogen-xhigh` | — | 1.5.20 | 2026-11-30 | Local `agy models` |
| Antigravity | `gemini-4-neon-high` | — | 1.5.20 | 2026-11-30 | Local `agy models` |
| Antigravity | `gemini-4-neon-xhigh` | — | 1.5.20 | 2026-11-30 | Local `agy models` |
| Claude Code | `claude-opus-5-5` | low, medium, high, xhigh, max | 2.1.333 | 2026-11-30 | [Claude Code model ID][claude-ids] and [effort table][claude-effort] |
| Claude Code | `claude-sonnet-5-5` | low, medium, high, xhigh, max | 2.1.332 (capture), 2.1.333 (local) | 2026-11-26 (capture), 2026-11-30 (docs) | [Start capture][claude-capture] reports the ID. [Claude Code effort table][claude-effort] documents the levels. |
| Codex | `gpt-6-luna` | high, max | 0.172.0 | 2026-11-30 | [Codex CLI model guide][codex-ids] gives the ID and documents High and Max for Luna. |
| Codex | `gpt-6.2-astra` | medium, xhigh | 0.172.0 | 2026-11-30 | [Codex CLI model guide][codex-ids] gives the ID. The [model selection guide][codex-levels] lists Medium and Extra High, with CLI spelling in the [config reference][codex-config]. |
| Codex | `gpt-6.2-sol` | medium, high, xhigh, ultra | 0.172.0 | 2026-11-30 | [Codex CLI model guide][codex-ids] gives the ID. The [model selection guide][codex-levels] lists Medium and Extra High, with CLI spelling in the [config reference][codex-config]. High and Ultra were measured via Proxenos delegations 2026-11-30. |
| GitHub Copilot CLI | `gpt-5.6-sol` | — | 1.0.117 | 2026-11-30 | Local `copilot --help` gives a `--model` example. |
| Cursor Agent | `claude-opus-5-5-high` | — | 2026.11.22-e9042b2 | 2026-11-30 | Local `cursor-agent models` with a signed-in profile |
| Cursor Agent | `composer-2.5` | — | 2026.11.22-e9042b2 | 2026-11-30 | Local `cursor-agent models` with a signed-in profile |
| Cursor Agent | `gemini-4-neon-high` | — | 2026.11.22-e9042b2 | 2026-11-30 | Local `cursor-agent models` with a signed-in profile |
| Cursor Agent | `gpt-5.6-sol-high` | — | 2026.11.22-e9042b2 | 2026-11-30 | Local `cursor-agent models` with a signed-in profile |
| Cursor Agent | `grok-4.7-low-fast` | — | 2026.11.22-e9042b2 | 2026-11-30 | Local `cursor-agent models` with a signed-in profile and the [native Cursor captures][cursor-capture] |
| Grok Build | `grok-4.7` | — | 1.0.96 (d7d7ffad0170) | 2026-11-30 | Local `grok models` |
| Grok Build | `grok-4.7-build-fast` | — | 1.0.92 (b06756fd6256), 1.0.96 (d7d7ffad0170) | 2026-11-30 | [Hosted start capture][grok-capture] and local `grok models` |
| Kimi Code | `kimi-code/k3` | — | 2.8.0 | 2026-11-26 | [Start, reply and tool-turn captures][kimi-capture] |

The local help and model-list commands used to assemble this snapshot made no inference calls.
Versions on documentation rows identify the local CLI at the time the documentation was checked.

[claude-ids]: https://code.claude.com/docs/en/model-config#aliases
[claude-effort]: https://code.claude.com/docs/en/model-config#adjust-effort-level
[claude-capture]: ../tests/fixtures/claude/README.md#exact-invocations
[codex-ids]: https://learn.chatgpt.com/docs/models?surface=cli
[codex-levels]: https://learn.chatgpt.com/docs/model-selection#how-to-think-about-models-and-reasoning-effort
[codex-config]: https://learn.chatgpt.com/docs/config-file/config-reference
[cursor-capture]: ../tests/fixtures/cursor/README.md#native-macos-print-mode-runs
[grok-capture]: ../tests/fixtures/grok/README.md#chosen-session-id-with-a-hosted-model
[kimi-capture]: ../tests/fixtures/kimi/README.md#real-model-turns-3-successful-model-turns-total
