use serde::Serialize;

/// Resident and private memory sample for one process in a measured tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ProcessMemory {
    pub(super) private_bytes: u64,
    pub(super) rss_bytes: u64,
}

/// Aggregated memory counters for a root process and its visible live descendants.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub(super) struct TreeSample {
    pub(super) processes: usize,
    pub(super) private_bytes: u64,
    pub(super) rss_bytes: u64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) private_exceeded_rss: bool,
}

/// Sums per-process memory samples while recording measured totals without clamping.
pub(super) struct TreeAccumulator {
    private_within_rss: bool,
    sample: TreeSample,
}

impl TreeAccumulator {
    /// Starts an accumulator; flags `private_exceeded_rss` when `private_within_rss` holds.
    pub(super) fn new(private_within_rss: bool) -> Self {
        Self {
            private_within_rss,
            sample: TreeSample::default(),
        }
    }

    /// Adds one live process sample and checks the per-process invariant without clamping.
    pub(super) fn add(&mut self, memory: ProcessMemory) {
        self.sample.processes += 1;
        self.sample.private_bytes = self
            .sample
            .private_bytes
            .saturating_add(memory.private_bytes);
        self.sample.rss_bytes = self.sample.rss_bytes.saturating_add(memory.rss_bytes);
        self.sample.private_exceeded_rss |=
            self.private_within_rss && memory.private_bytes > memory.rss_bytes;
    }

    /// Returns the accumulated totals and records whether the sum exceeded RSS.
    pub(super) fn finish(mut self) -> TreeSample {
        self.sample.private_exceeded_rss |=
            self.private_within_rss && self.sample.private_bytes > self.sample.rss_bytes;
        self.sample
    }
}

/// Returns the `index`-th smallest finite sample across `values`.
pub(super) fn ranked<T: PartialOrd>(values: impl Iterator<Item = T>, index: usize) -> T {
    let mut values: Vec<_> = values.collect();
    values.sort_unstable_by(|a, b| a.partial_cmp(b).expect("measurements are finite"));
    values.swap_remove(index)
}

/// Summarizes a slice of tree samples at rank `index` per counter without clamping.
pub(super) fn ranked_tree(
    samples: &[TreeSample],
    index: usize,
    private_within_rss: bool,
) -> TreeSample {
    let processes = ranked(samples.iter().map(|sample| sample.processes), index);
    let private_bytes = ranked(samples.iter().map(|sample| sample.private_bytes), index);
    let rss_bytes = ranked(samples.iter().map(|sample| sample.rss_bytes), index);
    TreeSample {
        processes,
        private_bytes,
        rss_bytes,
        private_exceeded_rss: private_within_rss && private_bytes > rss_bytes,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    #[test]
    fn sums_consistent_process_tree_without_setting_violation_flag() {
        let mut tree = TreeAccumulator::new(true);
        tree.add(ProcessMemory {
            private_bytes: 3 * 1024,
            rss_bytes: 8 * 1024,
        });
        tree.add(ProcessMemory {
            private_bytes: 5 * 1024,
            rss_bytes: 5 * 1024,
        });
        let sample = tree.finish();
        assert_eq!(sample.processes, 2);
        assert_eq!(sample.private_bytes, 8 * 1024);
        assert_eq!(sample.rss_bytes, 13 * 1024);
        assert!(!sample.private_exceeded_rss);
        assert_eq!(
            serde_json::to_value(sample).unwrap(),
            json!({"processes": 2, "private_bytes": 8 * 1024, "rss_bytes": 13 * 1024})
        );
    }

    #[test]
    fn flags_per_process_and_sum_violations_honestly_without_clamping() {
        // Per-process violation masked at the sum level by another process's shared pages.
        let mut masked = TreeAccumulator::new(true);
        masked.add(ProcessMemory {
            private_bytes: 6 * 1024,
            rss_bytes: 4 * 1024,
        });
        masked.add(ProcessMemory {
            private_bytes: 2 * 1024,
            rss_bytes: 12 * 1024,
        });
        let masked = masked.finish();
        assert_eq!(masked.processes, 2);
        assert_eq!(masked.private_bytes, 8 * 1024);
        assert_eq!(masked.rss_bytes, 16 * 1024);
        assert!(masked.private_exceeded_rss);

        // Sum-level violation when private exceeds RSS across the tree.
        let mut exceeded = TreeAccumulator::new(true);
        exceeded.add(ProcessMemory {
            private_bytes: 7 * 1024,
            rss_bytes: 5 * 1024,
        });
        let exceeded = exceeded.finish();
        assert_eq!(exceeded.private_bytes, 7 * 1024);
        assert_eq!(exceeded.rss_bytes, 5 * 1024);
        assert!(exceeded.private_exceeded_rss);
        let json: Value = serde_json::to_value(exceeded).unwrap();
        assert_eq!(json["private_bytes"], 7 * 1024);
        assert_eq!(json["rss_bytes"], 5 * 1024);
        assert_eq!(json["private_exceeded_rss"], true);

        // When private is committed memory (Windows), private > working set is not a violation.
        let mut committed = TreeAccumulator::new(false);
        committed.add(ProcessMemory {
            private_bytes: 9 * 1024,
            rss_bytes: 4 * 1024,
        });
        let committed = committed.finish();
        assert_eq!(committed.private_bytes, 9 * 1024);
        assert_eq!(committed.rss_bytes, 4 * 1024);
        assert!(!committed.private_exceeded_rss);
    }

    #[test]
    fn ranked_tree_preserves_consistent_invariant_and_flags_violations() {
        let ok = [
            TreeSample {
                processes: 1,
                private_bytes: 10,
                rss_bytes: 20,
                private_exceeded_rss: false,
            },
            TreeSample {
                processes: 2,
                private_bytes: 30,
                rss_bytes: 30,
                private_exceeded_rss: false,
            },
            TreeSample {
                processes: 2,
                private_bytes: 20,
                rss_bytes: 40,
                private_exceeded_rss: false,
            },
        ];
        let median_ok = ranked_tree(&ok, 1, true);
        assert_eq!(median_ok.processes, 2);
        assert_eq!(median_ok.private_bytes, 20);
        assert_eq!(median_ok.rss_bytes, 30);
        assert!(!median_ok.private_exceeded_rss);

        let anomalous = [
            TreeSample {
                processes: 1,
                private_bytes: 50,
                rss_bytes: 40,
                private_exceeded_rss: true,
            },
            TreeSample {
                processes: 1,
                private_bytes: 60,
                rss_bytes: 45,
                private_exceeded_rss: true,
            },
            TreeSample {
                processes: 1,
                private_bytes: 30,
                rss_bytes: 70,
                private_exceeded_rss: false,
            },
        ];
        let median_linux = ranked_tree(&anomalous, 1, true);
        assert_eq!(median_linux.private_bytes, 50);
        assert_eq!(median_linux.rss_bytes, 45);
        assert!(median_linux.private_exceeded_rss);

        let median_windows = ranked_tree(&anomalous, 1, false);
        assert_eq!(median_windows.private_bytes, 50);
        assert_eq!(median_windows.rss_bytes, 45);
        assert!(!median_windows.private_exceeded_rss);
    }
}
