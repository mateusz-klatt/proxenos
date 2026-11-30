# 004. Background handle retention

When a background result aged out or was evicted to make room, `await` returned `unknown`.
Callers could no longer distinguish a completed delegation from an ID the server had never issued.

Bound result bodies and tombstones independently. A tombstone preserves the terminal state,
failure kind, completion time, provider, provider thread ID, and eviction reason. Use a random
process prefix and an issuance sequence in each opaque UUIDv8 so that the server can recognize its
issued handles after all per-handle records have been evicted. The prefix provides recognition
only. Any client with a handle can construct other values with the same prefix.

Keep the prefix, highest issued sequence, bodies, and tombstones in process memory. A new process
starts with a new prefix. Recovery through a provider's own session store depends on what that
provider saved. [D17](../architecture.md#d17-a-delegation-can-run-in-the-background) defines the
limits and response states.
