use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;

use crate::tree::{ProcessMemory, TreeAccumulator, TreeSample};

pub(super) const COUNTERS: &str = "Linux /proc: PPid tree (status), Rss and Private_Clean + Private_Dirty (smaps_rollup), in bytes";
pub(super) const PRIVATE_WITHIN_RSS: bool = true;

pub(super) fn sample(root: u32) -> io::Result<TreeSample> {
    sample_in(Path::new("/proc"), root)
}

struct Process {
    pid: u32,
    dead: bool,
}

fn sample_in(procfs: &Path, root: u32) -> io::Result<TreeSample> {
    let path = procfs.join(root.to_string()).join("status");
    let status = read_status(&path).map_err(|error| file_error(&path, error))?;
    if dead(&status) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("server process {root} has exited"),
        ));
    }
    let children = children_by_parent(procfs, root)?;
    sum_tree(
        procfs,
        Process {
            pid: root,
            dead: false,
        },
        children,
    )
}

fn sum_tree(
    procfs: &Path,
    root: Process,
    mut children: HashMap<u32, Vec<Process>>,
) -> io::Result<TreeSample> {
    let root_pid = root.pid;
    let mut pending = vec![root];
    let mut total = TreeAccumulator::new(PRIVATE_WITHIN_RSS);
    while let Some(process) = pending.pop() {
        if let Some(next) = children.remove(&process.pid) {
            pending.extend(next);
        }
        if process.dead {
            continue;
        }
        if let Some(memory) = read_memory(procfs, process.pid, process.pid == root_pid)? {
            total.add(memory)?;
        }
    }
    Ok(total.finish())
}

fn read_memory(procfs: &Path, pid: u32, is_root: bool) -> io::Result<Option<ProcessMemory>> {
    let dir = procfs.join(pid.to_string());
    let rollup = dir.join("smaps_rollup");
    let memory = match fs::read_to_string(&rollup) {
        Ok(memory) => memory,
        Err(error) if !is_root && disappeared(&error) => return Ok(None),
        Err(error) => return Err(file_error(&rollup, error)),
    };
    let counters = parse_rollup(&memory, &rollup);
    if counters.is_err() && !is_root && exited_since_scan(&dir.join("status"))? {
        return Ok(None);
    }
    counters.map(Some)
}

fn parse_rollup(memory: &str, rollup: &Path) -> io::Result<ProcessMemory> {
    let rss_bytes = bytes(memory, "Rss:", rollup)?;
    let private_clean = bytes(memory, "Private_Clean:", rollup)?;
    let private_dirty = bytes(memory, "Private_Dirty:", rollup)?;
    let private_bytes = private_clean
        .checked_add(private_dirty)
        .ok_or_else(|| invalid_field(rollup, "Private_Clean: + Private_Dirty:"))?;
    Ok(ProcessMemory {
        private_bytes,
        rss_bytes,
    })
}

fn exited_since_scan(status_path: &Path) -> io::Result<bool> {
    // A descendant can lose its address space while its procfs directory still exists.
    match read_status(status_path) {
        Ok(status) => Ok(dead(&status) || field(&status, "VmRSS:").is_none()),
        Err(error) if disappeared(&error) => Ok(true),
        Err(error) => Err(file_error(status_path, error)),
    }
}

fn children_by_parent(procfs: &Path, root: u32) -> io::Result<HashMap<u32, Vec<Process>>> {
    let mut children = HashMap::<_, Vec<Process>>::new();
    for entry in fs::read_dir(procfs)? {
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        else {
            continue;
        };
        if pid == root {
            continue;
        }
        let path = entry.path().join("status");
        let status = match read_status(&path) {
            Ok(status) => status,
            Err(error) if disappeared(&error) => continue,
            Err(error) => return Err(file_error(&path, error)),
        };
        let parent = field(&status, "PPid:")
            .and_then(|value| value.parse().ok())
            .ok_or_else(|| invalid_field(&path, "PPid:"))?;
        children.entry(parent).or_default().push(Process {
            pid,
            dead: dead(&status),
        });
    }
    Ok(children)
}

fn disappeared(error: &io::Error) -> bool {
    // procfs can return ESRCH if the file opened but the task exited before the read.
    error.kind() == io::ErrorKind::NotFound || error.raw_os_error() == Some(libc::ESRCH)
}

fn read_status(path: &Path) -> io::Result<String> {
    // The process name may contain non-UTF-8 bytes. The fields we use are ASCII.
    let data = fs::read(path)?;
    Ok(String::from_utf8_lossy(&data).into_owned())
}

fn dead(status: &str) -> bool {
    field(status, "State:").is_some_and(|state| state.starts_with(['Z', 'X']))
}

fn field<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    text.lines()
        .find_map(|line| line.strip_prefix(name).map(str::trim))
}

fn bytes(text: &str, name: &str, path: &Path) -> io::Result<u64> {
    field(text, name)
        .and_then(|value| value.strip_suffix(" kB"))
        .and_then(|value| value.trim_end().parse::<u64>().ok())
        .and_then(|kib| kib.checked_mul(1024))
        .ok_or_else(|| invalid_field(path, name))
}

fn file_error(path: &Path, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("reading {}: {error}", path.display()))
}

fn invalid_field(path: &Path, name: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("missing or invalid {name} field in {}", path.display()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Procfs(std::path::PathBuf);

    impl Procfs {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("proxenos-proc-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn process(&self, pid: u32, status: impl AsRef<[u8]>, rollup: &str) {
            let dir = self.0.join(pid.to_string());
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("status"), status).unwrap();
            if !rollup.is_empty() {
                fs::write(dir.join("smaps_rollup"), rollup).unwrap();
            }
        }
    }

    impl Drop for Procfs {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn sums_resident_counters_of_live_descendants_only() {
        let procfs = Procfs::new();
        // Root status carries a lagging VmRSS below smaps_rollup private memory; RSS must come from smaps_rollup.
        procfs.process(
            10,
            b"Name:\xFF\nState: R (running)\nPPid: 1\nVmRSS: 1 kB\n",
            "Rss: 11 kB\nPss: 9 kB\nPrivate_Clean: 3 kB\nPrivate_Dirty: 2 kB\n",
        );
        procfs.process(
            20,
            "State: S (sleeping)\nPPid: 10\nVmRSS: 13 kB\n",
            "Rss: 13 kB\nPss: 10 kB\nPrivate_Clean: 3 kB\nPrivate_Dirty: 2 kB\n",
        );
        procfs.process(
            30,
            "State: S (sleeping)\nPPid: 20\nVmRSS: 17 kB\n",
            "Rss: 17 kB\nPss: 12 kB\nPrivate_Clean: 3 kB\nPrivate_Dirty: 2 kB\n",
        );
        procfs.process(40, "State: Z (zombie)\nPPid: 10\n", "");
        procfs.process(50, "State: R (running)\nPPid: 1\n", "");
        fs::create_dir(procfs.0.join("60")).unwrap(); // Exited before its status was read.
        fs::create_dir(procfs.0.join("sys")).unwrap();

        let sample = sample_in(&procfs.0, 10).unwrap();
        assert_eq!(sample.processes, 3);
        assert_eq!(sample.rss_bytes, 41 * 1024);
        assert_eq!(sample.private_bytes, 15 * 1024);
        assert!(sample.private_bytes <= sample.rss_bytes);
        assert!(!sample.private_exceeded_rss);
    }

    #[test]
    fn flags_private_exceeding_rss_without_clamping_per_process_and_per_sum() {
        // Single process whose smaps_rollup reports private > Rss: record honestly and flag.
        let single = Procfs::new();
        single.process(
            10,
            "State: R (running)\nPPid: 1\nVmRSS: 4 kB\n",
            "Rss: 4 kB\nPrivate_Clean: 3 kB\nPrivate_Dirty: 3 kB\n",
        );
        let sample = sample_in(&single.0, 10).unwrap();
        assert_eq!(sample.processes, 1);
        assert_eq!(sample.rss_bytes, 4 * 1024);
        assert_eq!(sample.private_bytes, 6 * 1024);
        assert!(sample.private_exceeded_rss);

        // Tree where child private > Rss is masked in the tree sum by root shared RSS.
        let tree = Procfs::new();
        tree.process(
            10,
            "State: S (sleeping)\nPPid: 1\nVmRSS: 20 kB\n",
            "Rss: 20 kB\nPrivate_Clean: 5 kB\nPrivate_Dirty: 0 kB\n",
        );
        tree.process(
            20,
            "State: S (sleeping)\nPPid: 10\nVmRSS: 4 kB\n",
            "Rss: 4 kB\nPrivate_Clean: 3 kB\nPrivate_Dirty: 2 kB\n",
        );
        let sample = sample_in(&tree.0, 10).unwrap();
        assert_eq!(sample.processes, 2);
        assert_eq!(sample.rss_bytes, 24 * 1024);
        assert_eq!(sample.private_bytes, 10 * 1024);
        assert!(sample.private_bytes <= sample.rss_bytes);
        assert!(sample.private_exceeded_rss);
    }

    #[test]
    fn skips_descendants_that_lose_their_memory_after_tree_discovery() {
        let procfs = Procfs::new();
        let root_rollup = "Rss: 11 kB\nPrivate_Clean: 3 kB\nPrivate_Dirty: 2 kB\n";
        let child_rollup = "Rss: 13 kB\nPrivate_Clean: 3 kB\nPrivate_Dirty: 2 kB\n";
        procfs.process(
            10,
            "State: S (sleeping)\nPPid: 1\nVmRSS: 11 kB\n",
            root_rollup,
        );
        for pid in [20, 30, 40, 50] {
            procfs.process(
                pid,
                "State: S (sleeping)\nPPid: 10\nVmRSS: 13 kB\n",
                child_rollup,
            );
        }
        let children = children_by_parent(&procfs.0, 10).unwrap();
        assert_eq!(children[&10].len(), 4);

        // Change the fixture after the scan so the race is independent of test timing.
        fs::remove_dir_all(procfs.0.join("20")).unwrap();
        for pid in [30, 40, 50] {
            fs::write(procfs.0.join(format!("{pid}/smaps_rollup")), "").unwrap();
        }
        fs::write(procfs.0.join("30/status"), "State: Z (zombie)\nPPid: 10\n").unwrap();
        fs::remove_file(procfs.0.join("40/status")).unwrap();
        fs::write(
            procfs.0.join("50/status"),
            "State: S (sleeping)\nPPid: 10\n",
        )
        .unwrap();

        let root = Process {
            pid: 10,
            dead: false,
        };
        let sample = sum_tree(&procfs.0, root, children).unwrap();
        assert_eq!(sample.processes, 1);
        assert_eq!(sample.rss_bytes, 11 * 1024);
        assert_eq!(sample.private_bytes, 5 * 1024);
        assert!(!sample.private_exceeded_rss);
    }

    #[test]
    fn reports_counter_and_read_errors_for_live_descendants() {
        let procfs = Procfs::new();
        let root_status = "State: S (sleeping)\nPPid: 1\nVmRSS: 11 kB\n";
        let child_status = "State: S (sleeping)\nPPid: 10\nVmRSS: 13 kB\n";
        procfs.process(
            10,
            root_status,
            "Rss: 11 kB\nPrivate_Clean: 3 kB\nPrivate_Dirty: 2 kB\n",
        );
        procfs.process(20, child_status, "Rss: 13 kB\nPrivate_Clean: 3 B\n");
        let error = sample_in(&procfs.0, 10).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("20/smaps_rollup"));

        let status = procfs.0.join("20/status");
        fs::remove_file(&status).unwrap();
        fs::create_dir(&status).unwrap();
        let error = read_memory(&procfs.0, 20, false).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::IsADirectory);
        assert!(error.to_string().contains("20/status"));

        fs::remove_dir(status).unwrap();
        fs::write(procfs.0.join("20/status"), child_status).unwrap();
        let rollup = procfs.0.join("20/smaps_rollup");
        fs::remove_file(&rollup).unwrap();
        fs::create_dir(rollup).unwrap();
        let error = sample_in(&procfs.0, 10).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::IsADirectory);
        assert!(error.to_string().contains("20/smaps_rollup"));
    }

    #[test]
    fn missing_or_exited_root_is_an_error() {
        let procfs = Procfs::new();
        procfs.process(10, "State: Z (zombie)\nPPid: 1\n", "");
        let missing = sample_in(&procfs.0, 11).err().unwrap();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        assert!(missing.to_string().contains("11/status"));
        let exited = sample_in(&procfs.0, 10).err().unwrap();
        assert_eq!(exited.kind(), io::ErrorKind::NotFound);
        assert!(exited.to_string().contains("process 10 has exited"));
    }

    #[test]
    fn unreadable_or_invalid_membership_is_an_error() {
        let procfs = Procfs::new();
        procfs.process(10, "State: R (running)\nPPid: 1\nVmRSS: 8 kB\n", "");
        let unreadable = procfs.0.join("20/status");
        fs::create_dir_all(&unreadable).unwrap();
        let error = sample_in(&procfs.0, 10).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::IsADirectory);
        assert!(error.to_string().contains("20/status"));
        fs::remove_dir(&unreadable).unwrap();
        fs::write(unreadable, "State: R (running)\nPPid: unknown\n").unwrap();
        let error = sample_in(&procfs.0, 10).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("PPid:"));
    }

    #[test]
    fn proc_status_lookup_distinguishes_exit_from_permission_failure() {
        assert!(disappeared(&io::Error::from_raw_os_error(libc::ESRCH)));
        assert!(!disappeared(&io::Error::from_raw_os_error(libc::EACCES)));
    }

    #[test]
    fn fails_when_tree_sum_overflows_u64() {
        let procfs = Procfs::new();
        let half = "Rss: 9007199254740992 kB\nPrivate_Clean: 1 kB\nPrivate_Dirty: 0 kB\n";
        procfs.process(10, "State: R (running)\nPPid: 1\nVmRSS: 1 kB\n", half);
        procfs.process(20, "State: S (sleeping)\nPPid: 10\nVmRSS: 1 kB\n", half);
        let error = sample_in(&procfs.0, 10).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("rss_bytes"), "{error}");
    }

    #[test]
    fn missing_or_invalid_counters_are_an_error() {
        let procfs = Procfs::new();
        procfs.process(10, "State: R (running)\nPPid: 1\nVmRSS: 8 kB\n", "");
        let error = sample_in(&procfs.0, 10).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(error.to_string().contains("10/smaps_rollup"));

        let rollup = procfs.0.join("10/smaps_rollup");
        for (contents, field_name) in [
            ("Rss: 8 B\n", "Rss:"),
            ("Rss: 8 kB\nPrivate_Clean: 8 B\n", "Private_Clean:"),
            (
                "Rss: 8 kB\nPrivate_Clean: 1 kB\nPrivate_Dirty: 8 B\n",
                "Private_Dirty:",
            ),
            (
                "Rss: 8 kB\nPrivate_Clean: 18014398509481983 kB\nPrivate_Dirty: 1 kB\n",
                "Private_Clean: + Private_Dirty:",
            ),
        ] {
            fs::write(&rollup, contents).unwrap();
            let error = sample_in(&procfs.0, 10).err().unwrap();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert!(error.to_string().contains(field_name), "{error}");
        }
    }

    #[test]
    fn reads_current_process_counters_from_proc() {
        for counter in ["Rss", "Private_Clean", "Private_Dirty"] {
            assert!(COUNTERS.contains(counter), "{COUNTERS}");
        }
        let sample = sample(std::process::id()).unwrap();
        assert!(sample.processes >= 1);
        assert!(sample.rss_bytes > 0);
        assert!(sample.private_bytes > 0);
        assert!(sample.private_bytes <= sample.rss_bytes);
        assert!(!sample.private_exceeded_rss);
    }
}
