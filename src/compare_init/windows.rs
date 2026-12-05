#![allow(unsafe_code)]

use std::collections::HashMap;
use std::io;
use std::os::windows::io::{AsRawHandle, HandleOrInvalid, HandleOrNull, OwnedHandle};

use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, FILETIME, WAIT_OBJECT_0,
    WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    WaitForSingleObject,
};

use crate::tree::{ProcessMemory, TreeAccumulator, TreeSample};

pub(super) const COUNTERS: &str = "PROCESS_MEMORY_COUNTERS_EX.PrivateUsage (private committed bytes) and WorkingSetSize (working set), in bytes";
pub(super) const PRIVATE_WITHIN_RSS: bool = false;

pub(super) fn sample(root: u32) -> io::Result<TreeSample> {
    sum_tree(root, process_snapshot()?, sample_process)
}

fn open_snapshot(flags: u32, pid: u32) -> io::Result<OwnedHandle> {
    // SAFETY: Both inputs are scalar values. The result is a newly owned
    // snapshot handle, or INVALID_HANDLE_VALUE on failure.
    let handle = unsafe { HandleOrInvalid::from_raw_handle(CreateToolhelp32Snapshot(flags, pid)) };
    OwnedHandle::try_from(handle).map_err(|_| io::Error::last_os_error())
}

fn process_snapshot() -> io::Result<Vec<(u32, u32)>> {
    let snapshot = open_snapshot(TH32CS_SNAPPROCESS, 0)?;
    let raw = snapshot.as_raw_handle();
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut entries = Vec::new();
    // SAFETY: The snapshot remains owned and entry is a writable record with dwSize set.
    let mut found = unsafe { Process32FirstW(raw, &mut entry) };
    while found != 0 {
        entries.push((entry.th32ProcessID, entry.th32ParentProcessID));
        // SAFETY: The snapshot and the same sized, writable record remain valid.
        found = unsafe { Process32NextW(raw, &mut entry) };
    }
    snapshot_end(io::Error::last_os_error())?;
    Ok(entries)
}

fn snapshot_end(error: io::Error) -> io::Result<()> {
    if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
        Ok(())
    } else {
        Err(error)
    }
}

struct ProcessSample {
    created: u64,
    private_bytes: u64,
    rss_bytes: u64,
}

/// What reading one linked process found.
enum Visit {
    /// A live process in the tree, with its counters.
    Live(ProcessSample),
    /// Exited, or older than its supposed parent: not part of the tree.
    Gone,
    /// Refused to be opened, so it could not be dated to confirm it belongs.
    Unreadable,
}

fn sum_tree(
    root: u32,
    entries: Vec<(u32, u32)>,
    read: fn(u32, u64, bool) -> io::Result<Visit>,
) -> io::Result<TreeSample> {
    let mut children = HashMap::<_, Vec<_>>::new();
    let mut root_present = false;
    for (pid, parent) in entries {
        if pid == root {
            root_present = true;
        } else {
            children.entry(parent).or_default().push(pid);
        }
    }
    if !root_present {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("server PID {root} absent from process snapshot"),
        ));
    }

    let mut tree = TreeAccumulator::new(PRIVATE_WITHIN_RSS);
    let mut pending = vec![(root, 0)];
    while let Some((pid, parent_created)) = pending.pop() {
        let process = read(pid, parent_created, pid == root)
            .map_err(|error| io::Error::new(error.kind(), format!("PID {pid}: {error}")))?;
        match process {
            Visit::Live(process) => {
                tree.add(ProcessMemory {
                    private_bytes: process.private_bytes,
                    rss_bytes: process.rss_bytes,
                })?;
                if let Some(children) = children.remove(&pid) {
                    pending.extend(children.into_iter().map(|child| (child, process.created)));
                }
            }
            Visit::Gone => {}
            // Without a creation time its own links cannot be checked either.
            Visit::Unreadable => tree.skip_unreadable(),
        }
    }
    Ok(tree.finish())
}

fn open_process(pid: u32) -> io::Result<OwnedHandle> {
    // SAFETY: OpenProcess accepts a numeric PID and returns a newly owned handle or null.
    let process = unsafe {
        HandleOrNull::from_raw_handle(OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        ))
    };
    OwnedHandle::try_from(process).map_err(|_| io::Error::last_os_error())
}

fn sample_process(pid: u32, parent_created: u64, is_root: bool) -> io::Result<Visit> {
    sample_process_handle(open_process(pid), parent_created, is_root)
}

fn sample_process_handle(
    process: io::Result<OwnedHandle>,
    parent_created: u64,
    is_root: bool,
) -> io::Result<Visit> {
    // Toolhelp has no creation time, so a process must be opened before its
    // parent link can be checked. A stale link left by PID reuse can point at
    // a protected process that refuses to open. That is indistinguishable from
    // a descendant we may not open, so it is counted as unreadable, not summed.
    let refused = |code| matches!(&process, Err(error) if !is_root && error.raw_os_error() == Some(code as i32));
    if refused(ERROR_INVALID_PARAMETER) {
        return Ok(Visit::Gone);
    }
    if refused(ERROR_ACCESS_DENIED) {
        return Ok(Visit::Unreadable);
    }
    let process = process?;
    let created = creation_time(&process)?;
    // Toolhelp keeps the original parent's PID after it exits. A child older
    // than its supposed parent belongs to a previous owner of that PID.
    if created < parent_created {
        return Ok(Visit::Gone);
    }
    if !running(&process)? {
        return if is_root {
            Err(io::Error::new(io::ErrorKind::NotFound, "process exited"))
        } else {
            Ok(Visit::Gone)
        };
    }
    let (private_bytes, rss_bytes) = memory(&process)?;
    Ok(Visit::Live(ProcessSample {
        created,
        private_bytes,
        rss_bytes,
    }))
}

fn creation_time(process: &OwnedHandle) -> io::Result<u64> {
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: The underlying handle is live and the four FILETIMEs are distinct writable records.
    let found = unsafe {
        GetProcessTimes(
            process.as_raw_handle(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    check_status(found)?;
    Ok(u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime))
}

fn running(process: &OwnedHandle) -> io::Result<bool> {
    // SAFETY: The caller keeps the handle open throughout this nonblocking wait.
    match unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } {
        WAIT_TIMEOUT => Ok(true),
        WAIT_OBJECT_0 => Ok(false),
        _ => Err(io::Error::last_os_error()),
    }
}

fn memory(process: &OwnedHandle) -> io::Result<(u64, u64)> {
    let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        cb: size,
        ..Default::default()
    };
    // SAFETY: The process handle stays open. PSAPI selects the extended record
    // by byte size. The pointer refers to a writable record of that exact size.
    let found = unsafe {
        K32GetProcessMemoryInfo(process.as_raw_handle(), (&raw mut counters).cast(), size)
    };
    check_status(found)?;
    Ok((counters.PrivateUsage as u64, counters.WorkingSetSize as u64))
}

fn check_status(found: i32) -> io::Result<()> {
    if found != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::os::windows::io::AsHandle;
    use std::process::{self, Command, Stdio};

    use super::*;

    #[test]
    fn queries_native_process_memory_and_rejects_an_older_child() {
        let pid = process::id();
        assert!(matches!(
            sample_process(pid, 0, true).unwrap(),
            Visit::Live(ProcessSample { private_bytes, rss_bytes, .. })
                if private_bytes > 0 && rss_bytes > 0
        ));
        assert!(matches!(
            sample_process(pid, u64::MAX, false).unwrap(),
            Visit::Gone
        ));
    }

    #[test]
    fn counts_grandchildren_without_following_reused_parent_links() {
        // 4 is gone and 7 refuses to open, so neither 5 nor 8 is followed.
        let tree = sum_tree(
            1,
            vec![
                (1, 2),
                (2, 1),
                (3, 2),
                (4, 1),
                (5, 4),
                (6, 9),
                (7, 1),
                (8, 7),
            ],
            |pid, parent_created, is_root| {
                assert!(![5, 6, 8].contains(&pid), "followed PID {pid}");
                let created = u64::from(pid);
                assert_eq!(parent_created, [0, 0, 1, 2, 1, 0, 0, 1][pid as usize]);
                assert_eq!(is_root, pid == 1);
                Ok(match pid {
                    4 => Visit::Gone,
                    7 => Visit::Unreadable,
                    _ => Visit::Live(ProcessSample {
                        created,
                        private_bytes: created * 1024,
                        rss_bytes: created * 2048,
                    }),
                })
            },
        )
        .unwrap();
        assert_eq!(tree.processes, 3);
        assert_eq!(tree.private_bytes, 6 * 1024);
        assert_eq!(tree.rss_bytes, 6 * 2048);
        assert_eq!(tree.unreadable, 1);

        let overflow = sum_tree(1, vec![(1, 0), (2, 1)], |pid, _, _| {
            Ok(Visit::Live(ProcessSample {
                created: u64::from(pid),
                private_bytes: 1 << 63,
                rss_bytes: 1,
            }))
        })
        .unwrap_err();
        assert_eq!(overflow.kind(), io::ErrorKind::InvalidData);
        assert!(overflow.to_string().contains("private_bytes"), "{overflow}");
    }

    #[test]
    fn fails_for_an_unavailable_root_but_omits_a_vanished_descendant() {
        let error = sum_tree(1, vec![(2, 1)], sample_process).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(error.to_string().contains("server PID 1"));

        // PID 0 reliably fails OpenProcess with ERROR_INVALID_PARAMETER.
        let error = sum_tree(0, vec![(0, 0)], sample_process).unwrap_err();
        assert_eq!(
            error.kind(),
            io::Error::from_raw_os_error(ERROR_INVALID_PARAMETER as i32).kind()
        );
        assert!(error.to_string().contains("PID 0"));
        let root = process::id();
        let tree = sum_tree(root, vec![(root, 0), (0, root)], sample_process).unwrap();
        assert_eq!(tree.processes, 1);
        assert!(tree.private_bytes > 0);
        assert!(tree.rss_bytes > 0);

        assert_eq!(tree.unreadable, 0);
    }

    #[test]
    fn counts_a_refusing_descendant_as_unreadable_but_fails_for_the_root() {
        let denied = || io::Error::from_raw_os_error(ERROR_ACCESS_DENIED as i32);
        assert!(matches!(
            sample_process_handle(Err(denied()), 0, false).unwrap(),
            Visit::Unreadable
        ));
        let failure = sample_process_handle(Err(denied()), 0, true).err().unwrap();
        assert_eq!(failure.raw_os_error(), Some(ERROR_ACCESS_DENIED as i32));

        // Only the raw code counts: a permission error without it still fails.
        let kind_only = io::Error::from(io::ErrorKind::PermissionDenied);
        let failure = sample_process_handle(Err(kind_only), 0, false)
            .err()
            .unwrap();
        assert_eq!(failure.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(failure.raw_os_error(), None);

        let other = io::Error::from_raw_os_error(ERROR_NO_MORE_FILES as i32);
        let failure = sample_process_handle(Err(other), 0, false).err().unwrap();
        assert_eq!(failure.raw_os_error(), Some(ERROR_NO_MORE_FILES as i32));
    }

    #[test]
    fn preserves_native_errors_and_rejects_exited_processes() {
        use windows_sys::Win32::System::Diagnostics::ToolHelp::TH32CS_SNAPMODULE;

        let tree = sample(process::id()).unwrap();
        assert_eq!(tree.processes, 1);
        assert!(tree.private_bytes > 0);
        assert!(tree.rss_bytes > 0);
        let unavailable = open_snapshot(TH32CS_SNAPMODULE, u32::MAX).unwrap_err();
        assert!(unavailable.raw_os_error().is_some());

        let error = io::Error::from(io::ErrorKind::PermissionDenied);
        assert_eq!(
            snapshot_end(error).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );

        let exe = std::env::current_exe().unwrap();
        let file: OwnedHandle = File::open(&exe).unwrap().into();
        assert!(creation_time(&file).is_err());
        assert!(memory(&file).is_err());

        // A live process handle without SYNCHRONIZE cannot be waited on.
        // SAFETY: OpenProcess returns a newly owned process handle or null.
        let handle = unsafe {
            HandleOrNull::from_raw_handle(OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                process::id(),
            ))
        };
        assert_eq!(
            running(&OwnedHandle::try_from(handle).unwrap())
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );

        let mut child = Command::new(exe)
            .arg("--list")
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let handle = child.as_handle().try_clone_to_owned().unwrap();
        assert!(child.wait().unwrap().success());
        let failure = sample_process_handle(Ok(handle.try_clone().unwrap()), 0, true)
            .err()
            .unwrap();
        assert_eq!(failure.kind(), io::ErrorKind::NotFound);
        assert_eq!(failure.to_string(), "process exited");
        assert!(matches!(
            sample_process_handle(Ok(handle), 0, false).unwrap(),
            Visit::Gone
        ));
    }
}
