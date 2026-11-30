# 005. Cursor replies require remembered starts

On 2026-11-30, Cursor Agent 2026.11.22-e9042b2 on macOS returned success for a
reply to a UUID it had never seen. It started an empty session under that UUID,
so comparing the requested and returned UUIDs could not detect the loss of
context. [Cursor fixture notes](../../tests/fixtures/cursor/README.md)

Proxenos requires remembered start settings for a Cursor reply. A missing
entry yields `invalid_request` before CLI launch, even with explicit settings.
Settings may come from the current server's cache or its session store after a
restart. Other providers keep the D19 fallback to caller-supplied settings.

Cursor sessions created outside Proxenos, and sessions whose settings are no
longer in the session store or cache, cannot be continued through Proxenos.
Remembering a start establishes that Proxenos recorded it. If Cursor has since
lost its history, Proxenos still cannot tell from an exact UUID match.
