//! Best-effort observations from Git, with private configuration for the worktree scan.
use std::ffi::OsString;
use std::fs;
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::mcp::Activity;
use crate::supervise::cleanup::DirectoryLease;
use crate::supervise::{self, CaptureMode, Ending, Finished, Launch};

// Input filenames can contain line breaks; status uses NUL termination.
// If the listing does not fit, omit it instead of presenting an incomplete inventory.
const LIMIT: usize = 256 * 1024;

const GIT_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) async fn find_git(
    cancel: &CancellationToken,
    call_deadline: Instant,
    activity: Activity,
) -> Option<PathBuf> {
    // The original receiver never consumes the publication. Each caller's clone can wait
    // independently for the same worker, including after it published a missing executable.
    static GIT: OnceLock<watch::Receiver<Option<PathBuf>>> = OnceLock::new();
    let lookup = async {
        let mut done = GIT
            .get_or_init(|| {
                let (publish, done) = watch::channel(None);
                tokio::task::spawn_blocking(move || {
                    let _activity = activity;
                    publish
                        .send(search_path())
                        .expect("git lookup cache lives for the process");
                    #[cfg(feature = "test-tools")]
                    gated_lookup_event("published");
                });
                done
            })
            .clone();
        done.changed().await.expect("git lookup worker published");
        done.borrow_and_update().clone()
    };
    #[cfg(feature = "test-tools")]
    gated_lookup_event("waiting");
    let wait_started = Instant::now();
    let deadline = call_deadline.min(wait_started + GIT_TIMEOUT);
    tokio::select! {
        biased;
        () = cancel.cancelled() => {
            #[cfg(feature = "test-tools")]
            gated_lookup_event("cancelled");
            None
        },
        () = tokio::time::sleep_until(deadline.into()) => {
            #[cfg(feature = "test-tools")]
            {
                let elapsed_ms = wait_started.elapsed().as_millis();
                let budget = if deadline == call_deadline { "call" } else { "lookup" };
                gated_lookup_event(format_args!("{budget} deadline elapsed_ms={elapsed_ms}"));
            }
            None
        },
        path = lookup => path,
    }
}

#[cfg(feature = "test-tools")]
fn gated_event(env_var: &str, prefix: &str, event: impl std::fmt::Display) {
    if std::env::var_os(env_var).is_some() {
        eprintln!("{prefix}: {event}");
    }
}

#[cfg(feature = "test-tools")]
fn gated_lookup_event(event: impl std::fmt::Display) {
    gated_event(
        "PROXENOS_TEST_GIT_LOOKUP_LOCK",
        "proxenos test git lookup",
        event,
    );
}

#[cfg(feature = "test-tools")]
fn wait_on_test_gate(env_var: &str, message: &str) {
    if let Some(gate) = std::env::var_os(env_var) {
        let file = fs::File::open(gate).expect("test gate exists");
        eprintln!("{message}");
        file.lock_shared().expect("test gate can be locked");
    }
}

fn search_path() -> Option<PathBuf> {
    #[cfg(feature = "test-tools")]
    wait_on_test_gate(
        "PROXENOS_TEST_GIT_LOOKUP_LOCK",
        "proxenos: git lookup waiting on test gate",
    );
    // Only search absolute PATH entries. Do not use the provider cwd or a shell.
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(format!("git{}", std::env::consts::EXE_SUFFIX)))
        .find(|candidate| candidate.is_file())
}

pub(super) async fn snapshot(
    program: Option<&Path>,
    cwd: &Path,
    cancel: &CancellationToken,
    deadline: Option<Instant>,
    activity: Activity,
) -> Option<Value> {
    let program = program?;
    let launch = |cwd: &Path, args: &[&str]| {
        let limit = Instant::now() + GIT_TIMEOUT;
        Launch {
            program: program.to_path_buf(),
            args: args.iter().map(OsString::from).collect(),
            cwd: Some(cwd.into()),
            env_remove: std::env::vars_os()
                .map(|(key, _)| key)
                .filter(|key| {
                    key.to_string_lossy()
                        .to_ascii_uppercase()
                        .starts_with("GIT_")
                })
                .collect(),
            env_set: [
                ("GIT_CONFIG_NOSYSTEM", "1"),
                (
                    "GIT_CONFIG_GLOBAL",
                    if cfg!(windows) { "NUL" } else { "/dev/null" },
                ),
                ("GIT_ATTR_NOSYSTEM", "1"),
                ("GIT_ALLOW_PROTOCOL", ""),
                ("GIT_NO_LAZY_FETCH", "1"),
            ]
            .map(|(k, v)| (k.into(), v.into()))
            .to_vec(),
            deadline: deadline.map_or(limit, |call| call.min(limit)),
            memory_limit_bytes: None,
            capture: CaptureMode::Head(LIMIT),
            temporary_files: Vec::new(),
            host_lock: None,
        }
    };
    let query = launch(
        cwd,
        &[
            "--no-pager",
            "--no-optional-locks",
            "--no-replace-objects",
            "-c",
            "core.fsmonitor=false",
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-path",
            "objects",
            "--git-path",
            "index",
            "--git-common-dir",
            "--show-object-format",
            "--verify",
            "--quiet",
            "HEAD",
        ],
    );
    let metadata = supervise::run(query, cancel, activity.clone()).await.ok()?;
    // --verify --quiet exits 1 with the preceding path fields when HEAD is unborn.
    let metadata = output(&metadata, &[0, 1])?;
    let mut fields = metadata.split_terminator('\n');
    let root = Path::new(fields.next()?);
    let objects = fields.next()?;
    let index = fields.next()?;
    let common_dir = Path::new(fields.next()?);
    let format = fields.next()?;
    let commit = fields.next();
    if !matches!(format, "sha1" | "sha256")
        || fields.next().is_some()
        || commit.is_some_and(|oid| {
            !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|b| b.is_ascii_hexdigit())
        })
    {
        return None;
    }
    let query = launch(
        cwd,
        &[
            "--no-pager",
            "--no-optional-locks",
            "--no-replace-objects",
            "-c",
            "core.fsmonitor=false",
            "config",
            "--type=bool",
            "--default=false",
            "--get",
            "core.ignoreCase",
        ],
    );
    let ignore_case = supervise::run(query, cancel, activity.clone()).await.ok()?;
    let ignore_case = output(&ignore_case, &[0])?
        .strip_suffix('\n')
        .filter(|value| matches!(*value, "true" | "false"))?;
    // git status can invoke arbitrary clean filters from repository config. Give it the real
    // objects, index, worktree, effective core.ignoreCase and (when present) info/exclude in our
    // own Git directory with no hooks, filters or remotes.
    let config = format!(
        "[core]\nrepositoryformatversion=1\nignorecase={ignore_case}\n[extensions]\nobjectformat={format}\n"
    );
    let head = format!("{}\n", commit.unwrap_or("ref: refs/heads/unborn"));
    let root_owned = root.to_path_buf();
    let common_dir_owned = common_dir.to_path_buf();
    let setup_activity = activity.clone();
    let setup = tokio::task::spawn_blocking(move || {
        let view = DirectoryLease::create_blocking(setup_activity).ok()?;
        #[cfg(feature = "test-tools")]
        wait_on_test_gate(
            "PROXENOS_TEST_GIT_VIEW_SETUP_LOCK",
            "proxenos: git view setup waiting on test gate",
        );
        fs::create_dir(view.path().join("refs")).ok()?;
        fs::write(view.path().join("config"), config).ok()?;
        fs::write(view.path().join("HEAD"), head).ok()?;
        if let Some(bytes) = read_exclude_bounded(&common_dir_owned).ok()? {
            fs::create_dir(view.path().join("info")).ok()?;
            fs::write(view.path().join("info").join("exclude"), bytes).ok()?;
        }
        let physical = view.path().canonicalize().ok()?;
        let relative = physical
            .strip_prefix(root_owned.canonicalize().ok()?)
            .ok()
            .map(Path::to_path_buf);
        Some((view, relative))
    });
    let setup_started = Instant::now();
    let setup_limit = setup_started + GIT_TIMEOUT;
    let setup_deadline = deadline.map_or(setup_limit, |call| call.min(setup_limit));
    let (view, relative) = tokio::select! {
        biased;
        () = cancel.cancelled() => None,
        () = tokio::time::sleep_until(setup_deadline.into()) => {
            #[cfg(feature = "test-tools")]
            {
                let elapsed_ms = setup_started.elapsed().as_millis();
                let budget = if deadline == Some(setup_deadline) { "call" } else { "setup" };
                gated_event(
                    "PROXENOS_TEST_GIT_VIEW_SETUP_LOCK",
                    "proxenos test git view setup",
                    format_args!("{budget} deadline elapsed_ms={elapsed_ms}"),
                );
            }
            None
        }
        result = setup => result.expect("Git view setup worker finished"),
    }?;
    let mut status = launch(
        root,
        &[
            "--no-pager",
            "--no-optional-locks",
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
            "--ignore-submodules=all",
        ],
    );
    status.temporary_files.push(view.for_child());
    status.env_set.extend([
        ("GIT_DIR".into(), view.path().as_os_str().to_owned()),
        ("GIT_WORK_TREE".into(), root.into()),
        ("GIT_INDEX_FILE".into(), index.into()),
        ("GIT_OBJECT_DIRECTORY".into(), objects.into()),
    ]);
    view.finish().await;
    let listing = supervise::run(status, cancel, activity).await.ok()?;
    let mut changed = Vec::new();
    let mut untracked = Vec::new();
    for record in output(&listing, &[0])?.split_terminator('\0') {
        let path = record.get(3..)?;
        if record.starts_with("?? ") {
            // TMPDIR can itself be inside the worktree.
            if !relative
                .as_deref()
                .is_some_and(|scratch| Path::new(path).starts_with(scratch))
            {
                untracked.push(path);
            }
        } else {
            changed.push(path);
        }
    }
    Some(json!({"commit":commit,"changed":changed,"untracked":untracked}))
}

fn symlink_metadata_optional(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(error) => (error.kind() == ErrorKind::NotFound)
            .then_some(None)
            .ok_or(error),
    }
}

fn require_non_link(meta: &fs::Metadata, expect_dir: bool) -> io::Result<()> {
    let kind_ok = if expect_dir {
        meta.file_type().is_dir()
    } else {
        meta.file_type().is_file()
    };
    #[cfg(windows)]
    let kind_ok = {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        kind_ok && (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0
    };
    if !kind_ok {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "info/exclude is not a regular file",
        ));
    }
    Ok(())
}

fn read_exclude_bounded(common_dir: &Path) -> io::Result<Option<Vec<u8>>> {
    let info_dir = common_dir.join("info");
    let Some(info_meta) = symlink_metadata_optional(&info_dir)? else {
        return Ok(None);
    };
    require_non_link(&info_meta, true)?;
    let path = info_dir.join("exclude");
    let Some(meta) = symlink_metadata_optional(&path)? else {
        return Ok(None);
    };
    require_non_link(&meta, false)?;
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(
        &mut options,
        libc::O_NONBLOCK | libc::O_NOFOLLOW,
    );
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(
        &mut options,
        windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
    );
    let file = options.open(&path)?;
    require_non_link(&file.metadata()?, false)?;
    let mut bytes = Vec::new();
    file.take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > LIMIT {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "info/exclude exceeds size limit",
        ));
    }
    Ok(Some(bytes))
}

fn output<'a>(run: &'a Finished, codes: &[i32]) -> Option<&'a str> {
    if run.error.is_some()
        || !matches!(run.ending, Ending::Exited)
        || !codes.contains(&run.code?)
        || run.stdout.total > LIMIT as u64
    {
        return None;
    }
    std::str::from_utf8(&run.stdout.bytes).ok()
}
