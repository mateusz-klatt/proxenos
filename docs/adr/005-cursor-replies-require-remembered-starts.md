# 005. Cursor replies require remembered starts

Superseded on 2026-12-01 by [ADR 006](006-drop-cursor-after-the-unified-merge.md).

On 2026-11-30, Cursor Agent 2026.11.22-e9042b2 on macOS returned success for a
reply to a UUID it had never seen. It started an empty session under that UUID,
so comparing the requested and returned UUIDs could not detect the loss of
context. [Archived Cursor fixture notes](https://github.com/mateusz-klatt/proxenos/blob/b6a6adbbc15ef632ba88a921b6acf81f539fa04b/tests/fixtures/cursor/README.md)

Proxenos required remembered start settings for a Cursor reply. A missing
entry yielded `invalid_request` before CLI launch, even with explicit settings.
Settings may come from the current server's cache or its session store after a
restart. Other providers kept the D19 fallback to caller-supplied settings.

Cursor sessions created outside Proxenos, and sessions whose settings were no
longer in the session store or cache, could not be continued through Proxenos.
Remembering a start established that Proxenos recorded it. If Cursor had since
lost its history, Proxenos still could not tell from an exact UUID match.
