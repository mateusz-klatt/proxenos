//! User home and Proxenos state directory locations (D10, D19), plus atomic file writes.

use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

use uuid::Uuid;

const HOME_ENV: &str = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
const STATE_DIR_ERROR: &str = if cfg!(windows) {
    "LOCALAPPDATA is not set to an absolute path."
} else if cfg!(target_os = "macos") {
    "HOME is not set to an absolute path."
} else {
    "Neither XDG_STATE_HOME nor HOME is set to an absolute path."
};

fn is_clean_absolute(path: &Path) -> bool {
    path.is_absolute() && !path.components().any(|part| part == Component::ParentDir)
}

fn absolute_env(key: &str) -> Option<PathBuf> {
    env::var_os(key)
        .map(PathBuf::from)
        .filter(|path| is_clean_absolute(path))
}

pub fn home_dir() -> Result<PathBuf, String> {
    absolute_env(HOME_ENV).ok_or_else(|| format!("{HOME_ENV} is not set to an absolute path."))
}

/// Returns Proxenos's user state directory (`.../proxenos`) when the platform's state
/// environment variable is set to an absolute path without `..` components, or `None` when no
/// durable state directory is configured (D19).
pub fn state_dir() -> Option<PathBuf> {
    #[cfg(all(unix, not(target_os = "macos")))]
    let base = absolute_env("XDG_STATE_HOME")
        .or_else(|| absolute_env("HOME").map(|home| home.join(".local/state")));
    #[cfg(target_os = "macos")]
    let base = home_dir()
        .ok()
        .map(|home| home.join("Library/Application Support"));
    #[cfg(windows)]
    let base = absolute_env("LOCALAPPDATA");
    base.map(|dir| dir.join("proxenos"))
}

pub fn require_state_dir() -> Result<PathBuf, String> {
    state_dir().ok_or_else(|| STATE_DIR_ERROR.to_owned())
}

/// Resolves the user configuration root independently of the private state directory.
pub fn config_dir() -> Option<PathBuf> {
    #[cfg(all(unix, not(target_os = "macos")))]
    let base = absolute_env("XDG_CONFIG_HOME")
        .or_else(|| absolute_env("HOME").map(|home| home.join(".config")));
    #[cfg(target_os = "macos")]
    let base = absolute_env("HOME").map(|home| home.join("Library/Preferences"));
    #[cfg(windows)]
    let base = absolute_env("APPDATA");
    base.map(|dir| dir.join("proxenos"))
}

/// Returns Claude Code's user `settings.json` path (D10).
///
/// Honours `CLAUDE_CONFIG_DIR` when set and non-empty (`<CLAUDE_CONFIG_DIR>/settings.json`),
/// refusing relative paths or `..` components. Otherwise defaults to `<HOME>/.claude/settings.json`
/// (`%USERPROFILE%\.claude\settings.json` on Windows).
pub fn claude_settings_path() -> Result<PathBuf, String> {
    if let Some(raw) = env::var_os("CLAUDE_CONFIG_DIR").filter(|value| !value.is_empty()) {
        let dir = PathBuf::from(raw);
        if !is_clean_absolute(&dir) {
            return Err(
                "CLAUDE_CONFIG_DIR is not set to an absolute path without `..` components."
                    .to_owned(),
            );
        }
        return Ok(dir.join("settings.json"));
    }
    Ok(home_dir()?.join(".claude").join("settings.json"))
}

/// Returns Antigravity CLI's global `mcp_config.json` path (`<HOME>/.gemini/config/mcp_config.json`),
/// binding ownership to the resolved parent configuration directory.
pub fn antigravity_settings_path() -> Result<PathBuf, String> {
    let directory = resolve_config_directory(
        &home_dir()?.join(".gemini").join("config"),
        "Antigravity MCP configuration",
    )?;
    Ok(directory.join("mcp_config.json"))
}

/// Returns Antigravity CLI's user `settings.json` path (`<HOME>/.gemini/antigravity-cli/settings.json`),
/// binding ownership to the resolved parent configuration directory.
pub fn antigravity_cli_settings_path() -> Result<PathBuf, String> {
    let directory = resolve_config_directory(
        &home_dir()?.join(".gemini").join("antigravity-cli"),
        "Antigravity CLI settings",
    )?;
    Ok(directory.join("settings.json"))
}

/// Resolves the Codex user configuration file. An explicit CODEX_HOME names an existing
/// directory. Relative paths are interpreted from the process working directory.
pub fn codex_settings_path() -> Result<PathBuf, String> {
    let directory = match env::var_os("CODEX_HOME").filter(|value| !value.is_empty()) {
        Some(raw) => resolve_directory(Path::new(&raw), "CODEX_HOME")?,
        None => {
            resolve_config_directory(&home_dir()?.join(".codex"), "default Codex configuration")?
        }
    };
    Ok(directory.join("config.toml"))
}

fn resolve_config_directory(path: &Path, source: &str) -> Result<PathBuf, String> {
    // Bind the same path before and after a missing tail is created. Inspect the link itself
    // so a dangling directory alias is refused instead of treated as another missing component.
    let mut ancestor = path;
    while let Some(parent) = ancestor.parent()
        && fs::symlink_metadata(ancestor).is_err_and(|error| {
            matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            )
        })
    {
        ancestor = parent;
    }
    let directory = resolve_directory(ancestor, source)?;
    let missing = path
        .strip_prefix(ancestor)
        .expect("closest directory is an ancestor of the config path");
    Ok(directory.join(missing))
}

fn resolve_directory(path: &Path, source: &str) -> Result<PathBuf, String> {
    let directory = fs::canonicalize(path)
        .map(normalize_path)
        .map_err(|error| {
            format!(
                "Cannot resolve {source} directory {}: {error}",
                path.display()
            )
        })?;
    if !directory.is_dir() {
        return Err(format!(
            "{source} path {} is not a directory.",
            path.display()
        ));
    }
    Ok(directory)
}

/// Resolves the absolute path of the running Proxenos executable without following symlinks.
///
/// On Linux `current_exe()` reads `/proc/self/exe`, which has already resolved symlinks, so
/// `argv[0]` is preferred when it identifies the same executable: a path with a separator is
/// made absolute against the current directory, and a bare name is matched against `PATH`.
pub fn current_executable() -> io::Result<PathBuf> {
    let exe = normalize_path(std::path::absolute(env::current_exe()?)?);
    let exe_canonical = fs::canonicalize(&exe)?;
    let invoked = env::args_os()
        .next()
        .and_then(|arg0| resolve_arg0(Path::new(&arg0), &exe_canonical));
    Ok(invoked.unwrap_or(exe))
}

fn resolve_arg0(arg0: &Path, expected_canonical: &Path) -> Option<PathBuf> {
    let has_separator = arg0.parent().is_some_and(|p| !p.as_os_str().is_empty());
    if has_separator {
        let abs = normalize_path(std::path::absolute(arg0).ok()?);
        return matches_canonical(&abs, expected_canonical).then_some(abs);
    }
    find_on_path(arg0, |candidate| {
        matches_canonical(candidate, expected_canonical)
    })
}

fn matches_canonical(candidate: &Path, expected_canonical: &Path) -> bool {
    fs::canonicalize(candidate).is_ok_and(|resolved| resolved == expected_canonical)
}

/// Searches absolute `PATH` entries for an executable named `name` (using `PATHEXT` on Windows
/// and executable mode bits on Unix) matching `predicate`, returning the `PATH` entry itself
/// without resolving symlinks.
pub fn find_on_path(name: &Path, mut predicate: impl FnMut(&Path) -> bool) -> Option<PathBuf> {
    let raw = env::var_os("PATH")?;
    let names = path_candidate_names(name);
    for dir in env::split_paths(&raw).filter(|dir| dir.is_absolute()) {
        for filename in &names {
            let candidate = normalize_path(dir.join(filename));
            if is_executable_file(&candidate) && predicate(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111) != 0)
}

#[cfg(windows)]
fn pathext_extensions() -> Vec<String> {
    let env_val = env::var("PATHEXT").ok().filter(|s| !s.trim().is_empty());
    let raw = env_val.as_deref().unwrap_or(".COM;.EXE;.BAT;.CMD");
    raw.split(';')
        .map(|ext| ext.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|ext| !ext.is_empty())
        .collect()
}

#[cfg(windows)]
fn is_executable_file(path: &Path) -> bool {
    let exts = pathext_extensions();
    path.is_file()
        && path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| exts.iter().any(|allowed| allowed.eq_ignore_ascii_case(ext)))
}

#[cfg(windows)]
fn path_candidate_names(name: &Path) -> Vec<std::ffi::OsString> {
    let mut names = vec![name.as_os_str().to_owned()];
    for ext in pathext_extensions() {
        let mut with_ext = name.as_os_str().to_owned();
        with_ext.push(".");
        with_ext.push(ext);
        names.push(with_ext);
    }
    names.dedup();
    names
}

#[cfg(not(windows))]
fn path_candidate_names(name: &Path) -> Vec<std::ffi::OsString> {
    vec![name.as_os_str().to_owned()]
}

#[cfg(windows)]
pub fn normalize_path(path: PathBuf) -> PathBuf {
    let Some(rest) = path.to_str().and_then(|s| s.strip_prefix(r"\\?\")) else {
        return path;
    };
    if let Some(unc) = rest.strip_prefix(r"UNC\") {
        return PathBuf::from(format!(r"\\{unc}"));
    }
    if rest.as_bytes().get(1) == Some(&b':') {
        return PathBuf::from(rest);
    }
    path
}

#[cfg(not(windows))]
pub fn normalize_path(path: PathBuf) -> PathBuf {
    path
}

pub fn path_string(path: &Path) -> io::Result<String> {
    Ok(path.to_str().ok_or(io::ErrorKind::InvalidData)?.to_owned())
}

#[cfg(unix)]
pub fn file_mode(metadata: &fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(metadata.permissions().mode() & 0o777)
}

#[cfg(not(unix))]
pub fn file_mode(_metadata: &fs::Metadata) -> Option<u32> {
    None
}

/// Checks whether `meta` (obtained via `fs::symlink_metadata`) describes a real, private
/// directory per D19: a real directory (not a symlink) owned by the current effective UID with
/// exact mode `0700` on Unix, or a real directory without `FILE_ATTRIBUTE_REPARSE_POINT` on
/// Windows.
pub fn is_private_dir(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.file_type().is_dir()
            && meta.uid() == crate::platform::current_uid()
            && (meta.mode() & 0o777) == 0o700
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        meta.file_type().is_dir() && (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0
    }
}

/// Creates a single directory with owner-only permissions (0700) on Unix.
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    let builder = &mut fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(builder, 0o700);
    builder.create(path)
}

/// Holds the shared integration lock for this state root. Normally the lock is beside
/// the root, so removal can clean up an empty root. An existing root under a read-only
/// parent can use a lock inside that root, which is kept through removal and later runs.
pub fn lock_integration(state_dir: &Path) -> io::Result<fs::File> {
    const LOCK_NAME: &str = ".proxenos-integrate.lock";
    let inside = state_dir.join(LOCK_NAME);
    if inside.try_exists()? {
        return open_integration_lock(&inside);
    }
    let adjacent = state_dir.with_file_name(LOCK_NAME);
    fs::create_dir_all(adjacent.parent().expect("integration lock has a parent"))?;
    match open_integration_lock(&adjacent) {
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
            ) && !adjacent.try_exists()? =>
        {
            open_integration_lock(&inside)
        }
        result => result,
    }
}

fn open_integration_lock(path: &Path) -> io::Result<fs::File> {
    let file = open_regular_lock_file(path, "integration lock")?;
    file.lock()?;
    Ok(file)
}

/// Verifies or creates `<state_dir>` as a private directory (D19) and opens
/// `<state_dir>/<name>.lock` without blocking on the advisory lock.
///
/// Returns `Ok(None)` when no durable state directory is configured. Otherwise it calls
/// `reached` before touching the filesystem, so a caller that gives up later knows it was
/// queued on the lock that servers sharing this state directory share.
pub fn open_provider_host_lock(name: &str, reached: impl FnOnce()) -> io::Result<Option<fs::File>> {
    let Some(state_dir) = state_dir() else {
        return Ok(None);
    };
    reached();
    let base = state_dir.parent().expect("state directory has a parent");
    fs::create_dir_all(base)?;
    let create_error = create_private_dir(&state_dir).err();
    let filename = format!("{name}.lock");
    crate::platform::open_private_lock_in_dir(&state_dir, &filename)
        .map(Some)
        .map_err(|open_error| {
            create_error
                .filter(|err| err.kind() != io::ErrorKind::AlreadyExists)
                .unwrap_or(open_error)
        })
}

/// Opens `<state_dir>/<name>.holder`, the record a lock holder leaves for queued calls (#211),
/// with the same private-directory and private-file checks as the lock beside it. Called only
/// after the lock file was opened, so the directory already exists.
///
/// Fails with `NotFound` when no durable state directory is configured, and refuses a record whose
/// link count is not one when opened, so an existing hard link never makes the write truncate
/// another file; a link added after this check is not detected.
pub fn open_provider_host_holder(name: &str) -> io::Result<fs::File> {
    let state_dir = state_dir().ok_or(io::ErrorKind::NotFound)?;
    let file = crate::platform::open_private_lock_in_dir(&state_dir, &format!("{name}.holder"))?;
    if crate::platform::link_count(&file)? != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "provider host holder record has more than one link",
        ));
    }
    Ok(file)
}

fn interpret_try_lock(result: Result<(), fs::TryLockError>) -> io::Result<bool> {
    match result {
        Ok(()) => Ok(true),
        Err(fs::TryLockError::WouldBlock) => Ok(false),
        Err(fs::TryLockError::Error(error)) => Err(error),
    }
}

/// Attempts one non-blocking exclusive OS advisory lock (`flock` on Unix, `LockFileEx` on Windows).
pub fn try_lock_host_file(file: &fs::File) -> io::Result<bool> {
    interpret_try_lock(file.try_lock())
}

/// Opens `path` without following leaf links and verifies it is a regular file (not a
/// reparse point on Windows). On Windows, delete sharing is denied while the handle is open.
fn open_regular_lock_file(path: &Path, label: &str) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        options
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    verify_regular_lock_file(&file, label)?;
    Ok(file)
}

/// Verifies that an already-opened lock handle refers to a regular file (and not a reparse point
/// on Windows).
pub(crate) fn verify_regular_lock_file(file: &fs::File, label: &str) -> io::Result<()> {
    let metadata = file.metadata()?;
    let regular = metadata.is_file();
    #[cfg(windows)]
    let regular = {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        regular && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
    };
    if !regular {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{label} is not a regular file or is a reparse point"),
        ));
    }
    Ok(())
}

/// Records every directory from `root` downward to `target` that does not currently exist, in
/// creation order, without creating any directory on disk.
pub fn plan_private_dir_tree(
    root: &Path,
    target: &Path,
    planned: &mut Vec<String>,
) -> io::Result<()> {
    let rel = target.strip_prefix(root).expect("target is under root");
    let mut current = root.to_path_buf();
    record_missing_dir(&current, planned)?;
    for component in rel.components() {
        current.push(component);
        record_missing_dir(&current, planned)?;
    }
    Ok(())
}

fn record_missing_dir(dir: &Path, planned: &mut Vec<String>) -> io::Result<()> {
    if !dir.is_dir() {
        let path = path_string(dir)?;
        if !planned.contains(&path) {
            planned.push(path);
        }
    }
    Ok(())
}

/// Ensures `target` exists under `root`, creating missing components from `root` downward
/// with owner-only permissions on Unix.
///
/// Missing ancestors above `root` (such as `~/.local/state`) are created with default
/// permissions, because Proxenos does not own them.
pub fn ensure_private_dir_tree(root: &Path, target: &Path) -> io::Result<()> {
    if !root.is_dir() {
        let parent = root.parent().expect("root directory has a parent");
        fs::create_dir_all(parent)?;
    }
    let rel = target.strip_prefix(root).expect("target is under root");
    let mut current = root.to_path_buf();
    ensure_one_private_dir(&current)?;
    for component in rel.components() {
        current.push(component);
        ensure_one_private_dir(&current)?;
    }
    Ok(())
}

fn ensure_one_private_dir(dir: &Path) -> io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    create_private_dir(dir)
}

/// Atomically writes `content` to `path` via a unique temporary file in the same directory.
/// On Unix, files Proxenos owns use mode `0600`; when `preserve_mode` is `Some(mode)`, that
/// permission mode is applied instead to preserve an existing user file's permissions.
pub fn write_atomic(path: &Path, content: &[u8], preserve_mode: Option<u32>) -> io::Result<()> {
    stage_atomic(path, content, preserve_mode)?.commit()
}

/// Flushes the staged file and replaces the target. The caller handles directory durability.
pub fn install_atomic(path: &Path, content: &[u8], preserve_mode: Option<u32>) -> io::Result<()> {
    stage_atomic(path, content, preserve_mode)?.replace()
}

/// A flushed temporary file in the target directory. Dropping it abandons the write.
pub struct StagedWrite {
    target: PathBuf,
    temp: Option<PathBuf>,
}

impl StagedWrite {
    fn replace(&mut self) -> io::Result<()> {
        fs::rename(self.temp.as_ref().expect("write is staged"), &self.target)?;
        self.temp = None;
        Ok(())
    }

    pub fn commit(mut self) -> io::Result<()> {
        self.replace()?;
        #[cfg(unix)]
        fs::File::open(self.target.parent().expect("atomic target has a parent"))?.sync_all()?;
        Ok(())
    }
}

impl Drop for StagedWrite {
    fn drop(&mut self) {
        if let Some(temp) = &self.temp {
            let _ = fs::remove_file(temp);
        }
    }
}

pub fn stage_atomic(
    path: &Path,
    content: &[u8],
    preserve_mode: Option<u32>,
) -> io::Result<StagedWrite> {
    let parent = path.parent().expect("atomic target has a parent directory");
    let temp = parent.join(format!(".proxenos.tmp.{}", Uuid::new_v4()));
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, preserve_mode.unwrap_or(0o600));
    #[cfg(not(unix))]
    let _ = preserve_mode;

    let mut file = options.open(&temp)?;
    let result = (|| -> io::Result<()> {
        #[cfg(unix)]
        if let Some(mode) = preserve_mode {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&temp, fs::Permissions::from_mode(mode))?;
        }
        file.write_all(content)?;
        #[cfg(feature = "test-tools")]
        if std::env::var_os("PROXENOS_TEST_SESSION_FILE_SYNC_ERROR").is_some() {
            return Err(io::Error::other("injected staged file sync error"));
        }
        file.sync_all()
    })();
    drop(file);
    let staged = StagedWrite {
        target: path.to_owned(),
        temp: Some(temp),
    };
    result.map(|()| staged)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpret_try_lock_distinguishes_acquired_contended_and_os_error() {
        assert!(interpret_try_lock(Ok(())).unwrap());
        assert!(!interpret_try_lock(Err(fs::TryLockError::WouldBlock)).unwrap());
        let err = interpret_try_lock(Err(fs::TryLockError::Error(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "denied",
        ))))
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }

    #[cfg(windows)]
    #[test]
    fn normalize_path_handles_drive_unc_and_other_prefixes() {
        assert_eq!(
            normalize_path(PathBuf::from(r"\\?\C:\Users\alice\proxenos.exe")),
            PathBuf::from(r"C:\Users\alice\proxenos.exe")
        );
        assert_eq!(
            normalize_path(PathBuf::from(r"\\?\UNC\server\share\proxenos.exe")),
            PathBuf::from(r"\\server\share\proxenos.exe")
        );
        assert_eq!(
            normalize_path(PathBuf::from(r"\\?\Volume{1}\proxenos.exe")),
            PathBuf::from(r"\\?\Volume{1}\proxenos.exe")
        );
        assert_eq!(
            normalize_path(PathBuf::from(r"C:\plain\proxenos.exe")),
            PathBuf::from(r"C:\plain\proxenos.exe")
        );
    }
}
