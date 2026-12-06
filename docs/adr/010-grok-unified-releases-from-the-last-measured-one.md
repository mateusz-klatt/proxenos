# 010: Grok Unified releases are accepted from the last measured one onwards

Status: accepted on 2026-12-06 by the owner. It changes D7's version rule for Grok Unified and
D9's Unified usage read, which named exact builds.

## Context

D7 accepted Grok Unified only on the exact version lines that were measured: 2.0.7
`11c359439e88`, 2.0.9 `a43f92cc35ed` and 2.0.13 `c886b8920efa`. D9 read `grok usage --json` on
2.0.13 only. Every other Unified line failed with kind `launch` as an unmeasured CLI generation.

The Unified CLI ships new builds almost daily. With exact lines, every Grok update stopped Grok
delegation and the Grok usage read until a new Proxenos release listed that build. The pin did not
protect the output that matters. The parsers decide what a turn or a usage report means, and
they already refuse output whose shape differs from the captures.

## Decision

- A Unified version line whose release, the `X.Y.Z` after `grok `, is 2.0.13 or later is accepted
  for delegation and for the usage read. Releases are compared as numbers.
- 2.0.7 and 2.0.9 stay accepted on their exact measured lines, with no usage read, because
  `usage --json` was not measured on them. Other releases before 2.0.13 still fail as unmeasured generations.
- A line whose release is not three plain numbers, such as a prerelease, still fails.
- The parsers stay strict. Turn output is read by the rules measured on 2.0.13 (D5). A usage
  object with another shape returns `invalid_report` (D9).

## What this cannot do

- A later release that keeps the measured shape but changes its meaning is read as if it were
  2.0.13. For example, a percentage that came to mean the remaining share, or an authentication
  error reworded so that it is no longer classified as `authentication`, would not be detected. Only a new capture shows that.
- The version line is the CLI's own text (D7). Proxenos does not verify the build behind it.
- Results do not say that a release is newer than the last measured one. Compare
  `grok --version` with this record and with the captures in `tests/fixtures/grok/`.

## Consequences

New Grok builds work on the day they ship, unless their output changes shape. When a shape
changes, the call fails closed with `invalid_report`, or with the failure kind of the turn, until
a new capture is added and a Proxenos release reads it. Measurements of later releases are still
tracked in [#106](https://github.com/mateusz-klatt/proxenos/issues/106).
