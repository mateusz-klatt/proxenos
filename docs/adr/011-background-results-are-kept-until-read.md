# 011: A background result is kept until it is read, for at most four hours

Status: accepted on 2026-12-10 by the owner (#199, option 3). It amends D17's retention rule,
which kept a finished result for 30 minutes from completion.

## Context

D17 kept a finished background result in process memory for 30 minutes from completion, within a
limit of 16 results and 1 MiB. Callers that came back later lost the result. They had only a
tombstone with the provider's thread ID, and could ask the provider to repeat itself, which costs
a turn and need not match the original (#226). Antigravity turns can wait 10 to 30 minutes for the
host lock, and a caller busy with merges and CI can easily take longer than 30 minutes to return to
a handle.

The owner weighed five options: keep 30 minutes, follow the caller's `timeout_ms`, keep a result
until its first read with a cap, spill results to a file, or document only.

## Decision

- A finished result nobody has read yet is kept for at most four hours from completion.
- Once an `await` has returned it, it is kept for 30 minutes from that first read. A later `await`
  returns it again and does not extend that time. A result read late in its four hours still gets
  its 30 minutes.
- Every `await` that returns a result counts as its read, including one whose request was
  cancelled and whose answer rmcp therefore drops. `cancel` reports a state and reads nothing.
- The limits stay: 16 results and 1 MiB of serialized result JSON. Over a limit, results that were
  already read are evicted first, oldest first. An unread result is evicted only when no read one
  is left. The newest result can still exceed the byte limit on its own.
- A tombstone's `reason` keeps its schema version 1 values, `age` and `capacity`. A new field,
  `age_rule`, says which retention ran out for `age`: `read` or `unread`. It is `null` for
  `capacity`.
- A `wait: false` handoff returns `result_retention_ms` (14,400,000), the longest time from
  completion to collect the result, and `read_result_retention_ms` (1,800,000), the time a result
  stays readable after its first read.
- All retention intervals are measured on the same monotonic clock as before. Only the reported
  `finished_at_ms` comes from the wall clock. Tombstones stay ordered by
  completion, so their 24-hour limit is still measured from completion.

## Consequences

- An unread result can now hold memory for four hours instead of 30 minutes. The count and byte
  limits bound that memory as before.
- With 16 or more unread results, a new completion still evicts an unread one, oldest first. A
  caller with that many results outstanding can still lose one, and capacity can shorten both
  times.
- What counts as read is an `await` that returned an answer. Proxenos cannot tell whether that
  answer reached the caller. An answer that was lost, or dropped because its request was cancelled,
  still starts the 30 minutes.
- Cached results and tombstones live in this server process only. A restart, a crash or a closed
  connection loses them, read or not, as before. Proxenos cannot guarantee recovery afterwards:
  whatever the provider saved in its own session store, or a temporary file left behind by an
  abrupt exit, is outside this cache.
- Existing clients keep working: `reason` has the same values, and `age_rule` and
  `read_result_retention_ms` are new fields. `result_retention_ms` keeps its meaning, the longest
  time from completion to collect a result, and its value grows from 1,800,000 to 14,400,000.
