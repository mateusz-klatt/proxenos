//! Client registration management for `proxenos integrate` (D10).

mod antigravity;
mod codex;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::state;

pub use antigravity::{
    check_antigravity_permissions, integrate_antigravity, read_antigravity_registration,
    remove_antigravity,
};
pub use codex::{integrate_codex, read_codex_registration, remove_codex};

pub const CLIENT_CLAUDE_CODE: &str = "claude-code";
pub const CLIENT_ANTIGRAVITY: &str = antigravity::CLIENT;
pub const MARKETPLACE_NAME: &str = "proxenos";
pub const PLUGIN_NAME: &str = "proxenos";
pub const ENABLED_PLUGIN_KEY: &str = "proxenos@proxenos";
pub const MCP_SERVER_NAME: &str = "proxenos";
pub const MARKETPLACE_DIR_NAME: &str = "claude-marketplace";
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;

const PLUGIN_DESCRIPTION: &str = "MCP delegation between coding-agent CLIs.";
const MAX_INTEGRATION_FILE_BYTES: u64 = 1024 * 1024;

#[derive(Debug)]
pub enum IntegrateError {
    Message(String),
    Io { path: PathBuf, source: io::Error },
}

impl fmt::Display for IntegrateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Message(message) => f.write_str(message),
            Self::Io { path, source } => write!(f, "{}: {source}", path.display()),
        }
    }
}

fn io_err(path: impl Into<PathBuf>) -> impl FnOnce(io::Error) -> IntegrateError {
    let path = path.into();
    move |source| IntegrateError::Io { path, source }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Manifest {
    pub schema_version: u32,
    pub clients: BTreeMap<String, Value>,
}

impl Manifest {
    fn record<T: DeserializeOwned>(
        &self,
        client: &str,
        path: &Path,
    ) -> Result<Option<T>, IntegrateError> {
        self.clients
            .get(client)
            .map(|value| {
                serde_json::from_value(value.clone()).map_err(|error| {
                    IntegrateError::Message(format!(
                        "Could not parse {client} integration record in {}: {error}",
                        path.display()
                    ))
                })
            })
            .transpose()
    }

    fn insert(&mut self, client: &str, record: &impl Serialize) {
        self.clients.insert(
            client.to_owned(),
            serde_json::to_value(record).expect("integration record serializes"),
        );
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientRecord {
    pub client: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
    pub marketplace_dir: String,
    pub binary_path: String,
    pub settings_path: String,
    pub settings_created: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub settings_is_symlink: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_symlink_target: Option<String>,
    pub created_extra_known_marketplaces: bool,
    pub created_enabled_plugins: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_written_sha256: Option<String>,
    pub entries: RecordedEntries,
    pub files: Vec<String>,
    pub created_dirs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedEntries {
    pub extra_known_marketplace: Value,
    pub enabled_plugin: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ServerRegistration {
    command: String,
    args: Vec<String>,
}

impl ServerRegistration {
    fn is_valid(&self, expected_args: &[&str]) -> bool {
        Path::new(&self.command).is_absolute() && self.args == expected_args
    }
}

pub fn manifest_path(state_dir: &Path) -> PathBuf {
    state_dir.join("integrate").join("manifest.json")
}

pub fn marketplace_dir(state_dir: &Path) -> PathBuf {
    state_dir.join(MARKETPLACE_DIR_NAME)
}

fn backups_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("integrate").join("backups")
}

fn backup_path(state_dir: &Path) -> PathBuf {
    backups_dir(state_dir).join("claude-code-settings.json")
}

struct FileData {
    bytes: Vec<u8>,
    mode: Option<u32>,
}

#[derive(Clone)]
struct ResolvedSettingsPath {
    target: PathBuf,
    symlink_target: Option<String>,
}

fn resolve_settings_target(path: &Path) -> Result<ResolvedSettingsPath, IntegrateError> {
    if fs::read_link(path).is_ok() {
        let resolved = fs::canonicalize(path)
            .map(state::normalize_path)
            .map_err(|err| {
                IntegrateError::Message(format!(
                    "Refusing to modify settings symlink {}: target cannot be resolved ({err}).",
                    path.display()
                ))
            })?;
        let target_str = state::path_string(&resolved).map_err(io_err(&resolved))?;
        return Ok(ResolvedSettingsPath {
            target: resolved,
            symlink_target: Some(target_str),
        });
    }
    Ok(ResolvedSettingsPath {
        target: path.to_path_buf(),
        symlink_target: None,
    })
}

fn check_settings_path_unchanged(
    client: &str,
    recorded_settings_path: &str,
    current_settings_path: &str,
) -> Result<(), IntegrateError> {
    if recorded_settings_path != current_settings_path {
        return Err(IntegrateError::Message(format!(
            "Refusing to modify {client} integration: settings path changed since integrate (recorded {recorded_settings_path}, current {current_settings_path})."
        )));
    }
    Ok(())
}

fn check_settings_target_unchanged(
    settings_is_symlink: bool,
    settings_symlink_target: Option<&str>,
    resolved: &ResolvedSettingsPath,
    settings_path: &Path,
) -> Result<(), IntegrateError> {
    if fs::symlink_metadata(settings_path).is_ok()
        && (settings_is_symlink != resolved.symlink_target.is_some()
            || settings_symlink_target != resolved.symlink_target.as_deref())
    {
        return Err(IntegrateError::Message(format!(
            "Refusing to modify {}: symlink target changed since integrate.",
            settings_path.display()
        )));
    }
    Ok(())
}

fn check_settings_location(
    client: &str,
    path: &Path,
    current_path: &str,
    recorded_path: &str,
    is_symlink: bool,
    symlink_target: Option<&str>,
    resolved: &ResolvedSettingsPath,
) -> Result<(), IntegrateError> {
    check_settings_path_unchanged(client, recorded_path, current_path)?;
    check_settings_target_unchanged(is_symlink, symlink_target, resolved, path)?;
    if is_symlink && resolved.symlink_target.is_none() {
        return Err(IntegrateError::Message(format!(
            "Refusing to modify {}: settings symlink is missing.",
            path.display()
        )));
    }
    Ok(())
}

fn symlink_metadata_optional(path: &Path) -> Result<Option<fs::Metadata>, IntegrateError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(error) => (error.kind() == io::ErrorKind::NotFound)
            .then_some(None)
            .ok_or(IntegrateError::Io {
                path: path.to_path_buf(),
                source: error,
            }),
    }
}

fn is_real_dir(meta: &fs::Metadata) -> bool {
    let is_dir = meta.file_type().is_dir();
    #[cfg(windows)]
    let is_dir = {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        is_dir && (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0
    };
    is_dir
}

fn is_non_link_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| is_real_dir(&meta))
}

fn is_regular_non_link(meta: &fs::Metadata) -> bool {
    let regular = meta.file_type().is_file();
    #[cfg(windows)]
    let regular = {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        regular && (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0
    };
    regular
}

#[cfg(unix)]
fn is_private_regular_file(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.file_type().is_file()
        && meta.uid() == crate::platform::current_uid()
        && (meta.mode() & 0o077) == 0
}

fn require_regular_backup(meta: &fs::Metadata, backup: &Path) -> Result<(), IntegrateError> {
    if !is_regular_non_link(meta) {
        return Err(IntegrateError::Message(format!(
            "Refusing to use backup {}; backup must be a regular file, not a symlink or directory.",
            backup.display()
        )));
    }
    Ok(())
}

fn check_existing_backup(
    backup: &Path,
    recorded_backup: Option<&str>,
) -> Result<(bool, String), IntegrateError> {
    let backup_string = state::path_string(backup).map_err(io_err(backup))?;
    let Some(meta) = symlink_metadata_optional(backup)? else {
        return Ok((false, backup_string));
    };
    if recorded_backup != Some(&backup_string) {
        return Err(IntegrateError::Message(format!(
            "Refusing to use existing backup {}; it was not written by proxenos.",
            backup.display()
        )));
    }
    require_regular_backup(&meta, backup)?;
    Ok((true, backup_string))
}

fn write_new_backup(path: &Path, content: &[u8]) -> Result<(), IntegrateError> {
    let parent = path.parent().expect("backup file has a parent");
    let tmp = parent.join(format!(".proxenos-backup-tmp-{}", uuid::Uuid::new_v4()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let write_result = options.open(&tmp).and_then(|mut file| {
        file.write_all(content)?;
        file.sync_all()?;
        drop(file);
        fs::hard_link(&tmp, path)?;
        #[cfg(unix)]
        fs::File::open(parent).and_then(|dir| dir.sync_all())?;
        Ok(())
    });
    let _ = fs::remove_file(&tmp);
    write_result.map_err(io_err(path))
}

fn read_verified_backup(
    backup: &Path,
    expected_sha256: &str,
    max_bytes: Option<u64>,
) -> Result<Option<Vec<u8>>, IntegrateError> {
    let Some(meta) = symlink_metadata_optional(backup)? else {
        return Ok(None);
    };
    require_regular_backup(&meta, backup)?;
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
    let mut file = options.open(backup).map_err(io_err(backup))?;
    let opened_meta = file.metadata().map_err(io_err(backup))?;
    require_regular_backup(&opened_meta, backup)?;
    let mut bytes = Vec::new();
    if let Some(limit) = max_bytes {
        file.take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(io_err(backup))?;
    } else {
        file.read_to_end(&mut bytes).map_err(io_err(backup))?;
    }
    if max_bytes.is_some_and(|limit| bytes.len() as u64 > limit)
        || sha256_hex(&bytes) != expected_sha256
    {
        return Err(IntegrateError::Message(format!(
            "Refusing to restore backup {}: backup contents changed after integrate.",
            backup.display()
        )));
    }
    Ok(Some(bytes))
}

#[allow(clippy::too_many_arguments)]
fn validate_server_record(
    display_name: &str,
    expected_client: &str,
    expected_args: &[&str],
    client: &str,
    pending: bool,
    binary_path: &str,
    entries: &ServerRegistration,
    previous_entries: Option<&ServerRegistration>,
) -> Result<(), IntegrateError> {
    if client != expected_client
        || !entries.is_valid(expected_args)
        || binary_path != entries.command
        || previous_entries.as_ref().is_some_and(|previous| {
            !pending || !previous.is_valid(expected_args) || previous.command == entries.command
        })
    {
        return Err(IntegrateError::Message(format!(
            "{display_name} integration manifest contains an invalid command or arguments."
        )));
    }
    Ok(())
}

struct ServerRecordFields<'a> {
    client: &'a str,
    pending: bool,
    binary_path: &'a str,
    entries: &'a ServerRegistration,
    previous_entries: Option<&'a ServerRegistration>,
}

fn parse_validated_record<T: DeserializeOwned>(
    value: &Value,
    display_name: &str,
    expected_client: &str,
    expected_args: &[&str],
    inspect: impl FnOnce(&T) -> ServerRecordFields<'_>,
) -> Result<T, IntegrateError> {
    let record: T = serde_json::from_value(value.clone()).map_err(|error| {
        IntegrateError::Message(format!(
            "Could not parse {display_name} integration record: {error}"
        ))
    })?;
    let fields = inspect(&record);
    validate_server_record(
        display_name,
        expected_client,
        expected_args,
        fields.client,
        fields.pending,
        fields.binary_path,
        fields.entries,
        fields.previous_entries,
    )?;
    Ok(record)
}

struct BackupPlan {
    backup_dir: PathBuf,
    backup: PathBuf,
    need_backup: bool,
    backup_path: Option<String>,
    backup_sha256: Option<String>,
    settings_written_sha256: Option<String>,
}

#[allow(clippy::too_many_arguments)]
fn plan_settings_backup(
    state_dir: &Path,
    backup_name: &str,
    existing_backup_path: Option<&str>,
    existing_backup_sha256: Option<String>,
    previous_digest: Option<String>,
    can_take_backup: bool,
    orig_bytes: Option<&[u8]>,
    written_bytes: Option<&[u8]>,
) -> Result<BackupPlan, IntegrateError> {
    let backup_dir = backups_dir(state_dir);
    let backup = backup_dir.join(backup_name);
    let (backup_exists, backup_string) = check_existing_backup(&backup, existing_backup_path)?;
    let need_backup = !backup_exists && can_take_backup;
    let backup_path = (backup_exists || need_backup).then_some(backup_string);
    let backup_sha256 = if need_backup {
        Some(sha256_hex(
            orig_bytes.expect("backup requires existing settings"),
        ))
    } else if backup_exists {
        existing_backup_sha256
    } else {
        None
    };
    let settings_written_sha256 = match written_bytes {
        None => previous_digest,
        Some(bytes) => {
            let digest = sha256_hex(bytes);
            (need_backup || (backup_exists && previous_digest.as_ref() == Some(&digest)))
                .then_some(digest)
        }
    };
    Ok(BackupPlan {
        backup_dir,
        backup,
        need_backup,
        backup_path,
        backup_sha256,
        settings_written_sha256,
    })
}

struct ClientInstallContext {
    state_dir: PathBuf,
    path: PathBuf,
    path_string: String,
    binary_path: String,
    entry: ServerRegistration,
    manifest_file: PathBuf,
    _lock: fs::File,
    manifest: Manifest,
    resolved: ResolvedSettingsPath,
}

fn begin_client_install<R>(
    config_path: impl FnOnce() -> Result<PathBuf, IntegrateError>,
    args: &[&str],
    load_record: impl FnOnce(&Manifest) -> Result<Option<R>, IntegrateError>,
) -> Result<(ClientInstallContext, Option<R>), IntegrateError> {
    let state_dir = state::require_state_dir().map_err(IntegrateError::Message)?;
    let path = config_path()?;
    let path_string = state::path_string(&path).map_err(io_err(&path))?;
    let binary = state::current_executable().map_err(io_err("current executable"))?;
    let binary_path = state::path_string(&binary).map_err(io_err(&binary))?;
    let entry = ServerRegistration {
        command: binary_path.clone(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
    };
    let manifest_file = manifest_path(&state_dir);
    verify_state_dirs_non_link(&state_dir)?;
    let lock = state::lock_integration(&state_dir).map_err(io_err(&manifest_file))?;
    let manifest = load_trusted_manifest(&state_dir, &manifest_file)?;
    let existing = load_record(&manifest)?;
    let resolved = resolve_settings_target(&path)?;
    Ok((
        ClientInstallContext {
            state_dir,
            path,
            path_string,
            binary_path,
            entry,
            manifest_file,
            _lock: lock,
            manifest,
            resolved,
        },
        existing,
    ))
}

fn commit_client_install<R: Serialize>(
    ctx: &mut ClientInstallContext,
    client: &str,
    display_name: &str,
    record: &R,
    existing_pending: Option<bool>,
    wrote: bool,
) -> Result<String, IntegrateError> {
    #[cfg(feature = "test-tools")]
    if std::env::var_os("PROXENOS_TEST_FAIL_FINAL_MANIFEST").is_some() {
        return Err(IntegrateError::Message(
            "Injected failure before committing final integration manifest.".to_owned(),
        ));
    }
    ctx.manifest.insert(client, record);
    write_manifest(&ctx.manifest_file, &ctx.manifest)?;
    let status = match existing_pending {
        None => format!("Integrated Proxenos with {display_name}."),
        Some(pending) if pending || wrote => {
            format!("Updated Proxenos {display_name} integration.")
        }
        Some(_) => format!("Proxenos {display_name} integration is up to date."),
    };
    Ok(format!(
        "{status}\n  settings: {}\n  binary: {}\n",
        ctx.path_string, ctx.binary_path
    ))
}

struct ClientRemoveContext<R> {
    state_dir: PathBuf,
    path: PathBuf,
    path_string: String,
    manifest_file: PathBuf,
    _lock: fs::File,
    manifest: Manifest,
    record: R,
    resolved: ResolvedSettingsPath,
}

fn begin_client_remove<R>(
    config_path: impl FnOnce() -> Result<PathBuf, IntegrateError>,
    load_record: impl FnOnce(&Manifest) -> Result<Option<R>, IntegrateError>,
) -> Result<Option<ClientRemoveContext<R>>, IntegrateError> {
    let state_dir = state::require_state_dir().map_err(IntegrateError::Message)?;
    verify_state_dirs_non_link(&state_dir)?;
    if !state_dir.try_exists().map_err(io_err(&state_dir))? {
        return Ok(None);
    }
    let path = config_path()?;
    let manifest_file = manifest_path(&state_dir);
    let lock = state::lock_integration(&state_dir).map_err(io_err(&manifest_file))?;
    let manifest = load_trusted_manifest(&state_dir, &manifest_file)?;
    let Some(record) = load_record(&manifest)? else {
        return Ok(None);
    };
    let resolved = resolve_settings_target(&path)?;
    let path_string = state::path_string(&path).map_err(io_err(&path))?;
    Ok(Some(ClientRemoveContext {
        state_dir,
        path,
        path_string,
        manifest_file,
        _lock: lock,
        manifest,
        record,
        resolved,
    }))
}

fn open_registered_settings(
    display_name: &str,
    client: &str,
    pending: bool,
    config_path: impl FnOnce() -> Result<PathBuf, IntegrateError>,
    check_path: impl FnOnce(&Path, &str, &ResolvedSettingsPath) -> Result<(), IntegrateError>,
) -> Result<(PathBuf, ResolvedSettingsPath), IntegrateError> {
    if pending {
        return Err(IntegrateError::Message(format!(
            "{display_name} registration is pending. Run `proxenos integrate {client}` to recover it."
        )));
    }
    let path = config_path()?;
    let resolved = resolve_settings_target(&path)?;
    let path_string = state::path_string(&path).map_err(io_err(&path))?;
    check_path(&path, &path_string, &resolved)?;
    Ok((path, resolved))
}

fn pending_previous_registration<T>(
    current: Option<T>,
    matches_desired: impl FnOnce(&T) -> bool,
    matches_recorded: impl FnOnce(&T) -> bool,
    recorded_entries: Option<&ServerRegistration>,
    recorded_previous: Option<&ServerRegistration>,
) -> Option<ServerRegistration> {
    let current = current.filter(|found| !matches_desired(found))?;
    if matches_recorded(&current) {
        recorded_entries.cloned()
    } else {
        Some(
            recorded_previous
                .cloned()
                .expect("previous registration is owned"),
        )
    }
}

fn finish_client_removal(
    manifest: &mut Manifest,
    manifest_file: &Path,
    client: &str,
    created_dirs: &[String],
    backups: &[&str],
) -> Result<(), IntegrateError> {
    for backup in backups {
        remove_if_exists(Path::new(backup))?;
    }
    manifest.clients.remove(client);
    if manifest.clients.is_empty() {
        remove_if_exists(manifest_file)?;
    } else {
        write_manifest(manifest_file, manifest)?;
    }
    for dir in created_dirs.iter().rev() {
        let path = Path::new(dir);
        if is_non_link_dir(path) {
            let _ = fs::remove_dir(path);
        }
    }
    Ok(())
}

fn require_regular_file(
    meta: &fs::Metadata,
    path: &Path,
    no_follow: bool,
) -> Result<(), IntegrateError> {
    let regular = if no_follow {
        is_regular_non_link(meta)
    } else {
        meta.file_type().is_file()
    };
    if !regular {
        return Err(IntegrateError::Io {
            path: path.to_path_buf(),
            source: io::Error::new(io::ErrorKind::InvalidInput, "path is not a regular file"),
        });
    }
    Ok(())
}

fn read_regular_file(
    path: &Path,
    max_bytes: Option<u64>,
    no_follow: bool,
) -> Result<(Vec<u8>, fs::Metadata), IntegrateError> {
    let meta = if no_follow {
        fs::symlink_metadata(path)
    } else {
        fs::metadata(path)
    }
    .map_err(io_err(path))?;
    require_regular_file(&meta, path, no_follow)?;
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        let flags = if no_follow {
            libc::O_NONBLOCK | libc::O_NOFOLLOW
        } else {
            libc::O_NONBLOCK
        };
        std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, flags);
    }
    #[cfg(windows)]
    if no_follow {
        std::os::windows::fs::OpenOptionsExt::custom_flags(
            &mut options,
            windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
        );
    }
    let mut file = options.open(path).map_err(io_err(path))?;
    let opened_meta = file.metadata().map_err(io_err(path))?;
    require_regular_file(&opened_meta, path, no_follow)?;
    let mut bytes = Vec::new();
    if let Some(limit) = max_bytes {
        file.take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(io_err(path))?;
        if bytes.len() as u64 > limit {
            return Err(IntegrateError::Io {
                path: path.to_path_buf(),
                source: io::Error::new(io::ErrorKind::InvalidData, "file exceeds size limit"),
            });
        }
    } else {
        file.read_to_end(&mut bytes).map_err(io_err(path))?;
    }
    Ok((bytes, opened_meta))
}

fn read_optional_with(
    path: &Path,
    max_bytes: Option<u64>,
    no_follow: bool,
) -> Result<Option<(Vec<u8>, fs::Metadata)>, IntegrateError> {
    match read_regular_file(path, max_bytes, no_follow) {
        Ok(data) => Ok(Some(data)),
        Err(IntegrateError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn read_optional(path: &Path) -> Result<Option<FileData>, IntegrateError> {
    Ok(
        read_optional_with(path, Some(MAX_INTEGRATION_FILE_BYTES), false)?.map(|(bytes, meta)| {
            FileData {
                bytes,
                mode: state::file_mode(&meta),
            }
        }),
    )
}

fn read_optional_unbounded(path: &Path) -> Result<Option<FileData>, IntegrateError> {
    Ok(
        read_optional_with(path, None, false)?.map(|(bytes, meta)| FileData {
            bytes,
            mode: state::file_mode(&meta),
        }),
    )
}

fn verify_state_dirs_non_link(state_dir: &Path) -> Result<(), IntegrateError> {
    for dir in [state_dir.to_path_buf(), state_dir.join("integrate")] {
        if let Some(meta) = symlink_metadata_optional(&dir)?
            && !is_real_dir(&meta)
        {
            return Err(IntegrateError::Message(format!(
                "Integration state directory {} is not a real directory.",
                dir.display()
            )));
        }
    }
    Ok(())
}

fn require_private_state_dirs(state_dir: &Path) -> Result<(), IntegrateError> {
    for dir in [state_dir.to_path_buf(), state_dir.join("integrate")] {
        if let Some(meta) = symlink_metadata_optional(&dir)?
            && !state::is_private_dir(&meta)
        {
            return Err(IntegrateError::Message(format!(
                "Integration state directory {} is not a private directory.",
                dir.display()
            )));
        }
    }
    Ok(())
}

fn require_private_state_and_manifest(
    state_dir: &Path,
    manifest_file: &Path,
    manifest_meta: Option<&fs::Metadata>,
) -> Result<(), IntegrateError> {
    require_private_state_dirs(state_dir)?;
    #[cfg(unix)]
    if let Some(meta) = manifest_meta
        && !is_private_regular_file(meta)
    {
        return Err(IntegrateError::Message(format!(
            "Integration manifest {} is not a private regular file.",
            manifest_file.display()
        )));
    }
    #[cfg(not(unix))]
    let _ = (manifest_file, manifest_meta);
    Ok(())
}

fn load_manifest(path: &Path) -> Result<(Manifest, Option<fs::Metadata>), IntegrateError> {
    let Some((bytes, meta)) = read_optional_with(path, Some(MAX_INTEGRATION_FILE_BYTES), true)?
    else {
        return Ok((
            Manifest {
                schema_version: MANIFEST_SCHEMA_VERSION,
                clients: BTreeMap::new(),
            },
            None,
        ));
    };
    let manifest: Manifest = serde_json::from_slice(&bytes).map_err(|err| {
        IntegrateError::Message(format!(
            "Could not parse integration manifest {}: {err}",
            path.display()
        ))
    })?;
    if manifest.schema_version != MANIFEST_SCHEMA_VERSION {
        return Err(IntegrateError::Message(format!(
            "Unsupported integration manifest schema version {} in {}.",
            manifest.schema_version,
            path.display()
        )));
    }
    Ok((manifest, Some(meta)))
}

fn load_trusted_manifest(state_dir: &Path, path: &Path) -> Result<Manifest, IntegrateError> {
    let (manifest, meta) = load_manifest(path)?;
    if !manifest.clients.is_empty() {
        require_private_state_and_manifest(state_dir, path, meta.as_ref())?;
    }
    Ok(manifest)
}

pub fn read_installed_clients(state_dir: &Path) -> Result<BTreeMap<String, Value>, IntegrateError> {
    require_private_state_dirs(state_dir)?;
    let manifest_file = manifest_path(state_dir);
    let (manifest, meta) = load_manifest(&manifest_file)?;
    require_private_state_and_manifest(state_dir, &manifest_file, meta.as_ref())?;
    Ok(manifest.clients)
}

fn write_manifest(path: &Path, manifest: &Manifest) -> Result<(), IntegrateError> {
    let value = serde_json::to_value(manifest).expect("manifest serializes");
    write_json_atomic(path, &value, None)?;
    Ok(())
}

fn shared_created_dirs(
    state_dir: &Path,
    settings_dirs: &[&Path],
    manifest: &Manifest,
    mut created_dirs: Vec<String>,
) -> Vec<String> {
    let mut shared_paths = vec![
        state_dir.to_path_buf(),
        state_dir.join("integrate"),
        backups_dir(state_dir),
    ];
    for &settings_dir in settings_dirs {
        shared_paths.push(settings_dir.to_path_buf());
        if let Some(parent) = settings_dir.parent() {
            shared_paths.push(parent.to_path_buf());
        }
    }
    for name in shared_paths.iter().filter_map(|path| path.to_str()) {
        if !created_dirs.iter().any(|existing| existing == name)
            && [CLIENT_CLAUDE_CODE, codex::CLIENT, antigravity::CLIENT]
                .iter()
                .any(|client| {
                    manifest.clients.get(*client).is_some_and(|record| {
                        record["created_dirs"]
                            .as_array()
                            .is_some_and(|dirs| dirs.iter().any(|dir| dir.as_str() == Some(name)))
                    })
                })
        {
            created_dirs.push(name.to_owned());
        }
    }
    created_dirs.sort_unstable_by(|left, right| {
        Path::new(left)
            .components()
            .count()
            .cmp(&Path::new(right).components().count())
            .then_with(|| left.cmp(right))
    });
    created_dirs.dedup();
    created_dirs
}

struct JsonScanner<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> JsonScanner<'a> {
    fn skip_ws(&mut self) {
        let bytes = self.src.as_bytes();
        while bytes
            .get(self.pos)
            .is_some_and(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> u8 {
        self.src.as_bytes()[self.pos]
    }

    fn scan_string(&mut self) -> &'a str {
        let start = self.pos;
        self.pos += 1;
        let bytes = self.src.as_bytes();
        loop {
            match bytes[self.pos] {
                b'\\' => self.pos += 2,
                b'"' => {
                    self.pos += 1;
                    return &self.src[start..self.pos];
                }
                _ => self.pos += 1,
            }
        }
    }

    fn scan_number(&mut self) -> &'a str {
        let start = self.pos;
        let bytes = self.src.as_bytes();
        while bytes
            .get(self.pos)
            .is_some_and(|b| matches!(b, b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9'))
        {
            self.pos += 1;
        }
        &self.src[start..self.pos]
    }

    fn check_value(&mut self, path: &Path, client_label: &str) -> Result<(), IntegrateError> {
        self.skip_ws();
        match self.peek() {
            b'{' => {
                self.pos += 1;
                let mut keys = BTreeSet::new();
                self.skip_ws();
                if self.peek() == b'}' {
                    self.pos += 1;
                    return Ok(());
                }
                loop {
                    self.skip_ws();
                    let raw_key = self.scan_string();
                    let key: String = serde_json::from_str(raw_key).expect("validated JSON string");
                    if keys.contains(&key) {
                        return Err(IntegrateError::Message(format!(
                            "{client_label} {} contains duplicate JSON key `{key}`, which cannot be preserved losslessly.",
                            path.display()
                        )));
                    }
                    keys.insert(key);
                    self.skip_ws();
                    self.pos += 1; // ':'
                    self.check_value(path, client_label)?;
                    self.skip_ws();
                    let sep = self.peek();
                    self.pos += 1;
                    if sep == b'}' {
                        break;
                    }
                }
                Ok(())
            }
            b'[' => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == b']' {
                    self.pos += 1;
                    return Ok(());
                }
                loop {
                    self.check_value(path, client_label)?;
                    self.skip_ws();
                    let sep = self.peek();
                    self.pos += 1;
                    if sep == b']' {
                        break;
                    }
                }
                Ok(())
            }
            b'"' => {
                self.scan_string();
                Ok(())
            }
            b't' | b'f' | b'n' => {
                self.pos += if self.peek() == b'f' { 5 } else { 4 };
                Ok(())
            }
            _ => {
                let raw = self.scan_number();
                let value: Value = serde_json::from_str(raw).expect("validated JSON number");
                let serialized = serde_json::to_string(&value).expect("JSON number serializes");
                if !number_round_trips(raw, &serialized) {
                    return Err(IntegrateError::Message(format!(
                        "{client_label} {} contains number `{raw}`, which cannot be preserved losslessly.",
                        path.display()
                    )));
                }
                Ok(())
            }
        }
    }
}

fn number_round_trips(raw: &str, serialized: &str) -> bool {
    if !raw.contains(['.', 'e', 'E']) {
        return raw == serialized;
    }
    canonical_decimal(raw).is_some_and(|lhs| canonical_decimal(serialized) == Some(lhs))
}

fn canonical_decimal(s: &str) -> Option<(bool, String, i128)> {
    let (negative, rest) = s.strip_prefix('-').map_or((false, s), |r| (true, r));
    let (mantissa, exp_part) = rest.split_once(['e', 'E']).unwrap_or((rest, ""));
    let exp = if exp_part.is_empty() {
        0_i128
    } else {
        exp_part.parse::<i128>().ok()?
    };
    let (int_part, frac_part) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let mut digits = String::with_capacity(int_part.len() + frac_part.len());
    digits.push_str(int_part);
    digits.push_str(frac_part);
    let trimmed_leading = digits.trim_start_matches('0');
    let trimmed = trimmed_leading.trim_end_matches('0');
    if trimmed.is_empty() {
        return Some((negative, String::new(), 0));
    }
    let delta = (trimmed_leading.len() - trimmed.len()) as i128 - frac_part.len() as i128;
    let scale = exp.checked_add(delta)?;
    Some((negative, trimmed.to_owned(), scale))
}

fn parse_json_object(
    client_label: &str,
    path: &Path,
    bytes: &[u8],
) -> Result<Map<String, Value>, IntegrateError> {
    let value: Value = serde_json::from_slice(bytes).map_err(|err| {
        IntegrateError::Message(format!(
            "Could not parse {client_label} {}: {err}. Proxenos requires strict JSON (no UTF-8 BOM, comments, or trailing commas).",
            path.display()
        ))
    })?;
    let object = value.as_object().cloned().ok_or_else(|| {
        IntegrateError::Message(format!(
            "{client_label} {} must be a JSON object.",
            path.display()
        ))
    })?;
    let text = std::str::from_utf8(bytes).expect("parsed JSON is valid UTF-8");
    let mut scanner = JsonScanner { src: text, pos: 0 };
    scanner.check_value(path, client_label)?;
    Ok(object)
}

fn section_object<'a>(
    settings: &'a Map<String, Value>,
    key: &str,
    path: &Path,
) -> Result<Option<&'a Map<String, Value>>, IntegrateError> {
    match settings.get(key) {
        None => Ok(None),
        Some(Value::Object(map)) => Ok(Some(map)),
        Some(_) => Err(IntegrateError::Message(format!(
            "Key `{key}` in {} must be a JSON object.",
            path.display()
        ))),
    }
}

fn check_entry_ownership(
    section: Option<&Map<String, Value>>,
    section_name: &str,
    key: &str,
    expected: Option<&Value>,
    settings_path: &Path,
) -> Result<(), IntegrateError> {
    let Some(current) = section.and_then(|map| map.get(key)) else {
        return Ok(());
    };
    match expected {
        None => Err(IntegrateError::Message(format!(
            "Refusing to take over existing {section_name}.{key} in {}; it was not written by proxenos.",
            settings_path.display()
        ))),
        Some(recorded) if current != recorded => Err(IntegrateError::Message(format!(
            "Refusing to overwrite {section_name}.{key} in {}; it was modified after integrate.",
            settings_path.display()
        ))),
        Some(_) => Ok(()),
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn write_json_atomic(
    path: &Path,
    value: &Value,
    preserve_mode: Option<u32>,
) -> Result<Vec<u8>, IntegrateError> {
    let mut text = serde_json::to_string_pretty(value).expect("JSON value serializes");
    text.push('\n');
    let bytes = text.into_bytes();
    state::write_atomic(path, &bytes, preserve_mode).map_err(io_err(path))?;
    Ok(bytes)
}

fn remove_if_exists(path: &Path) -> Result<(), IntegrateError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(IntegrateError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

pub fn integrate_claude_code() -> Result<String, IntegrateError> {
    let state_dir = state::require_state_dir().map_err(IntegrateError::Message)?;
    let settings_path = state::claude_settings_path().map_err(IntegrateError::Message)?;
    let binary_path = state::current_executable().map_err(io_err("current executable"))?;
    let binary_str = state::path_string(&binary_path).map_err(io_err(&binary_path))?;
    let marketplace_path = marketplace_dir(&state_dir);
    let marketplace_str =
        state::path_string(&marketplace_path).map_err(io_err(&marketplace_path))?;
    let settings_str = state::path_string(&settings_path).map_err(io_err(&settings_path))?;
    let manifest_file = manifest_path(&state_dir);

    verify_state_dirs_non_link(&state_dir)?;
    let _lock = state::lock_integration(&state_dir).map_err(io_err(&manifest_file))?;
    let mut manifest = load_trusted_manifest(&state_dir, &manifest_file)?;
    let existing: Option<ClientRecord> = manifest.record(CLIENT_CLAUDE_CODE, &manifest_file)?;

    let marketplace_is_ours = existing
        .as_ref()
        .is_some_and(|record| record.marketplace_dir == marketplace_str);
    if fs::symlink_metadata(&marketplace_path).is_ok() && !marketplace_is_ours {
        return Err(IntegrateError::Message(format!(
            "Refusing to take over existing marketplace directory {}; it was not created by proxenos.",
            marketplace_path.display()
        )));
    }

    if let Some(record) = &existing {
        check_settings_path_unchanged("Claude Code", &record.settings_path, &settings_str)?;
    }
    let resolved_settings = resolve_settings_target(&settings_path)?;
    if let Some(record) = &existing {
        check_settings_target_unchanged(
            record.settings_is_symlink,
            record.settings_symlink_target.as_deref(),
            &resolved_settings,
            &settings_path,
        )?;
    }
    let (mut settings_map, orig_bytes, orig_mode) =
        match read_optional_unbounded(&resolved_settings.target)? {
            Some(data) => (
                parse_json_object("Claude Code settings", &settings_path, &data.bytes)?,
                Some(data.bytes),
                data.mode,
            ),
            None => (Map::new(), None, None),
        };

    let ekm = section_object(&settings_map, "extraKnownMarketplaces", &settings_path)?;
    let ep = section_object(&settings_map, "enabledPlugins", &settings_path)?;
    check_entry_ownership(
        ekm,
        "extraKnownMarketplaces",
        MARKETPLACE_NAME,
        existing
            .as_ref()
            .map(|r| &r.entries.extra_known_marketplace),
        &settings_path,
    )?;
    check_entry_ownership(
        ep,
        "enabledPlugins",
        ENABLED_PLUGIN_KEY,
        existing.as_ref().map(|r| &r.entries.enabled_plugin),
        &settings_path,
    )?;

    let desired_marketplace = json!({
        "source": {
            "source": "directory",
            "path": marketplace_str
        }
    });
    let desired_enabled = Value::Bool(true);

    let claude_dir = settings_path
        .parent()
        .expect("settings path has a parent directory");
    let integrate_dir = state_dir.join("integrate");
    let backups_dir = integrate_dir.join("backups");
    let marketplace_meta_dir = marketplace_path.join(".claude-plugin");
    let plugin_dir = marketplace_path.join("plugins").join(PLUGIN_NAME);
    let plugin_meta_dir = plugin_dir.join(".claude-plugin");

    let bfile = backup_path(&state_dir);
    let bfile_exists = symlink_metadata_optional(&bfile)?.is_some();
    let need_backup = !bfile_exists
        && existing
            .as_ref()
            .is_none_or(|record| record.pending && !record.settings_created)
        && orig_bytes.is_some();
    let backup = if bfile_exists || need_backup {
        Some(state::path_string(&bfile).map_err(io_err(&bfile))?)
    } else {
        None
    };
    let backup_sha256 = if need_backup {
        Some(sha256_hex(
            orig_bytes
                .as_deref()
                .expect("backup requires existing settings"),
        ))
    } else if bfile_exists {
        match &existing {
            Some(record) => record.backup_sha256.clone(),
            None => {
                let (bytes, _) = read_regular_file(&bfile, None, true)?;
                Some(sha256_hex(&bytes))
            }
        }
    } else {
        None
    };

    let mut created_dirs = existing
        .as_ref()
        .map(|record| record.created_dirs.clone())
        .unwrap_or_default();

    // Record every directory about to be created before persisting the pending manifest so a
    // failure during manifest write, backup, or directory creation never orphans unowned dirs.
    state::plan_private_dir_tree(&state_dir, &integrate_dir, &mut created_dirs)
        .map_err(io_err(&integrate_dir))?;
    state::plan_private_dir_tree(claude_dir, claude_dir, &mut created_dirs)
        .map_err(io_err(claude_dir))?;
    state::plan_private_dir_tree(&state_dir, &marketplace_meta_dir, &mut created_dirs)
        .map_err(io_err(&marketplace_meta_dir))?;
    state::plan_private_dir_tree(&state_dir, &plugin_meta_dir, &mut created_dirs)
        .map_err(io_err(&plugin_meta_dir))?;
    if need_backup {
        state::plan_private_dir_tree(&state_dir, &backups_dir, &mut created_dirs)
            .map_err(io_err(&backups_dir))?;
    }
    let created_dirs = shared_created_dirs(&state_dir, &[claude_dir], &manifest, created_dirs);

    let marketplace_json_path = marketplace_meta_dir.join("marketplace.json");
    let plugin_json_path = plugin_meta_dir.join("plugin.json");
    let mcp_json_path = plugin_dir.join(".mcp.json");

    let had_ekm = settings_map.contains_key("extraKnownMarketplaces");
    let had_ep = settings_map.contains_key("enabledPlugins");
    let created_ekm = existing
        .as_ref()
        .map_or(!had_ekm, |record| record.created_extra_known_marketplaces);
    let created_ep = existing
        .as_ref()
        .map_or(!had_ep, |record| record.created_enabled_plugins);
    let settings_created = existing
        .as_ref()
        .map_or(orig_bytes.is_none(), |record| record.settings_created);

    let needs_ekm = settings_map
        .get("extraKnownMarketplaces")
        .and_then(Value::as_object)
        .and_then(|map| map.get(MARKETPLACE_NAME))
        != Some(&desired_marketplace);
    let needs_ep = settings_map
        .get("enabledPlugins")
        .and_then(Value::as_object)
        .and_then(|map| map.get(ENABLED_PLUGIN_KEY))
        != Some(&desired_enabled);
    let will_write_settings = orig_bytes.is_none() || needs_ekm || needs_ep;

    let files = vec![
        state::path_string(&marketplace_json_path).map_err(io_err(&marketplace_json_path))?,
        state::path_string(&plugin_json_path).map_err(io_err(&plugin_json_path))?,
        state::path_string(&mcp_json_path).map_err(io_err(&mcp_json_path))?,
    ];

    let preserved_sha256 = existing
        .as_ref()
        .and_then(|record| record.settings_written_sha256.clone());

    let mut record = ClientRecord {
        client: CLIENT_CLAUDE_CODE.to_owned(),
        pending: true,
        marketplace_dir: marketplace_str.clone(),
        binary_path: binary_str.clone(),
        settings_path: settings_str.clone(),
        settings_created,
        settings_is_symlink: resolved_settings.symlink_target.is_some(),
        settings_symlink_target: resolved_settings.symlink_target,
        created_extra_known_marketplaces: created_ekm,
        created_enabled_plugins: created_ep,
        backup_path: backup,
        backup_sha256,
        settings_written_sha256: if will_write_settings {
            None
        } else {
            preserved_sha256.clone()
        },
        entries: RecordedEntries {
            extra_known_marketplace: desired_marketplace.clone(),
            enabled_plugin: desired_enabled.clone(),
        },
        files,
        created_dirs,
    };

    // Write any new backup before claiming it in the pending manifest, and persist the pending
    // manifest before creating settings or marketplace files so interrupted writes remain
    // recoverable without ever claiming an unwritten backup.
    let took_backup = if need_backup {
        state::ensure_private_dir_tree(&state_dir, &backups_dir).map_err(io_err(&backups_dir))?;
        let bytes = orig_bytes
            .as_deref()
            .expect("backup requires existing settings");
        write_new_backup(&bfile, bytes)?;
        true
    } else {
        false
    };

    state::ensure_private_dir_tree(&state_dir, &integrate_dir).map_err(io_err(&integrate_dir))?;
    manifest.insert(CLIENT_CLAUDE_CODE, &record);
    write_manifest(&manifest_file, &manifest)?;

    state::ensure_private_dir_tree(claude_dir, claude_dir).map_err(io_err(claude_dir))?;
    state::ensure_private_dir_tree(&state_dir, &marketplace_meta_dir)
        .map_err(io_err(&marketplace_meta_dir))?;
    state::ensure_private_dir_tree(&state_dir, &plugin_meta_dir)
        .map_err(io_err(&plugin_meta_dir))?;

    let marketplace_json = json!({
        "name": MARKETPLACE_NAME,
        "owner": {
            "name": "Proxenos"
        },
        "plugins": [
            {
                "name": PLUGIN_NAME,
                "description": PLUGIN_DESCRIPTION,
                "source": format!("./plugins/{PLUGIN_NAME}")
            }
        ]
    });
    let plugin_json = json!({
        "name": PLUGIN_NAME,
        "description": PLUGIN_DESCRIPTION,
        "version": env!("CARGO_PKG_VERSION"),
        "author": {
            "name": "Proxenos"
        }
    });
    let mcp_json = json!({
        "mcpServers": {
            MCP_SERVER_NAME: {
                "command": binary_str,
                "args": ["mcp", "--client", "claude"]
            }
        }
    });

    write_json_atomic(&marketplace_json_path, &marketplace_json, None)?;
    write_json_atomic(&plugin_json_path, &plugin_json, None)?;
    write_json_atomic(&mcp_json_path, &mcp_json, None)?;

    // Byte-exact restore is only eligible when the bytes match what the backup-taking integrate
    // wrote; any later rewrite clears the digest so `--remove` edits semantically instead.
    let settings_written_sha256 = if will_write_settings {
        settings_map
            .entry("extraKnownMarketplaces".to_owned())
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .expect("extraKnownMarketplaces validated as object")
            .insert(MARKETPLACE_NAME.to_owned(), desired_marketplace);
        settings_map
            .entry("enabledPlugins".to_owned())
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .expect("enabledPlugins validated as object")
            .insert(ENABLED_PLUGIN_KEY.to_owned(), desired_enabled);
        let written = write_json_atomic(
            &resolved_settings.target,
            &Value::Object(settings_map),
            orig_mode,
        )?;
        took_backup.then(|| sha256_hex(&written))
    } else {
        preserved_sha256
    };

    let status_line = match &existing {
        None => "Integrated Proxenos with Claude Code.",
        Some(previous) if previous.pending || previous.binary_path != binary_str => {
            "Updated Proxenos Claude Code integration."
        }
        Some(_) => "Proxenos Claude Code integration is up to date.",
    };

    #[cfg(feature = "test-tools")]
    if std::env::var_os("PROXENOS_TEST_FAIL_FINAL_MANIFEST").is_some() {
        return Err(IntegrateError::Message(
            "Injected failure before committing final integration manifest.".to_owned(),
        ));
    }

    record.pending = false;
    record.settings_written_sha256 = settings_written_sha256;
    manifest.insert(CLIENT_CLAUDE_CODE, &record);
    write_manifest(&manifest_file, &manifest)?;

    Ok(format!(
        "{status_line}\n  marketplace: {marketplace_str}\n  settings: {settings_str}\n  binary: {binary_str}\n"
    ))
}

fn remove_managed_entry(
    settings: &mut Map<String, Value>,
    section: &str,
    key: &str,
    expected: &Value,
    created_section: bool,
    path: &Path,
    refused: &mut Vec<String>,
) -> bool {
    let Some(map) = settings.get_mut(section).and_then(Value::as_object_mut) else {
        return false;
    };
    let Some(current) = map.get(key) else {
        return false;
    };
    if current != expected {
        refused.push(format!(
            "Refused to remove {section}.{key} from {}: entry was modified after integrate.",
            path.display()
        ));
        return false;
    }
    map.shift_remove(key);
    if created_section && map.is_empty() {
        settings.shift_remove(section);
    }
    true
}

pub fn remove_claude_code() -> Result<String, IntegrateError> {
    const NOT_INSTALLED: &str = "Claude Code integration is not installed; nothing to remove.\n";
    let state_dir = state::require_state_dir().map_err(IntegrateError::Message)?;
    let current_settings_path = state::claude_settings_path().map_err(IntegrateError::Message)?;
    let current_settings_str =
        state::path_string(&current_settings_path).map_err(io_err(&current_settings_path))?;
    verify_state_dirs_non_link(&state_dir)?;
    if !state_dir.try_exists().map_err(io_err(&state_dir))? {
        return Ok(NOT_INSTALLED.to_owned());
    }
    let manifest_file = manifest_path(&state_dir);
    let _lock = state::lock_integration(&state_dir).map_err(io_err(&manifest_file))?;
    let mut manifest = load_trusted_manifest(&state_dir, &manifest_file)?;
    let Some(record): Option<ClientRecord> = manifest.record(CLIENT_CLAUDE_CODE, &manifest_file)?
    else {
        return Ok(NOT_INSTALLED.to_owned());
    };

    check_settings_path_unchanged("Claude Code", &record.settings_path, &current_settings_str)?;
    let settings_path = Path::new(&record.settings_path);
    let resolved_settings = resolve_settings_target(settings_path)?;
    check_settings_target_unchanged(
        record.settings_is_symlink,
        record.settings_symlink_target.as_deref(),
        &resolved_settings,
        settings_path,
    )?;
    let verified_backup = match (
        record.backup_path.as_deref(),
        record.backup_sha256.as_deref(),
    ) {
        (Some(backup_path), Some(expected_backup_sha)) => {
            read_verified_backup(Path::new(backup_path), expected_backup_sha, None)?
                .map(|bytes| (backup_path, bytes))
        }
        _ => None,
    };
    let mut refused = Vec::new();
    if let Some(data) = read_optional_unbounded(&resolved_settings.target)? {
        let restore_bytes = if record.settings_written_sha256.as_deref()
            == Some(&sha256_hex(&data.bytes))
            && let Some((_, original_bytes)) = &verified_backup
        {
            Some(original_bytes.as_slice())
        } else {
            None
        };
        if let Some(original_bytes) = restore_bytes {
            state::write_atomic(&resolved_settings.target, original_bytes, data.mode)
                .map_err(io_err(&resolved_settings.target))?;
        } else {
            let mut settings_map =
                parse_json_object("Claude Code settings", settings_path, &data.bytes)?;
            let _ = section_object(&settings_map, "extraKnownMarketplaces", settings_path)?;
            let _ = section_object(&settings_map, "enabledPlugins", settings_path)?;

            let removed_ekm = remove_managed_entry(
                &mut settings_map,
                "extraKnownMarketplaces",
                MARKETPLACE_NAME,
                &record.entries.extra_known_marketplace,
                record.created_extra_known_marketplaces,
                settings_path,
                &mut refused,
            );
            let removed_ep = remove_managed_entry(
                &mut settings_map,
                "enabledPlugins",
                ENABLED_PLUGIN_KEY,
                &record.entries.enabled_plugin,
                record.created_enabled_plugins,
                settings_path,
                &mut refused,
            );

            if removed_ekm || removed_ep {
                if record.settings_created
                    && resolved_settings.symlink_target.is_none()
                    && settings_map.is_empty()
                {
                    remove_if_exists(settings_path)?;
                } else {
                    write_json_atomic(
                        &resolved_settings.target,
                        &Value::Object(settings_map),
                        data.mode,
                    )?;
                }
            }
        }
    }

    for file in &record.files {
        remove_if_exists(Path::new(file))?;
    }
    let backups: Vec<&str> = verified_backup
        .as_ref()
        .map(|(path, _)| *path)
        .into_iter()
        .collect();
    finish_client_removal(
        &mut manifest,
        &manifest_file,
        CLIENT_CLAUDE_CODE,
        &record.created_dirs,
        &backups,
    )?;

    if !refused.is_empty() {
        return Err(IntegrateError::Message(refused.join("\n")));
    }

    let mut message = "Removed Proxenos Claude Code integration.\n".to_owned();
    if let Some(legacy_backup) = record
        .backup_path
        .as_deref()
        .filter(|_| record.backup_sha256.is_none())
    {
        message.push_str(&format!(
            "Left legacy backup {legacy_backup} in place because the manifest has no backup digest.\n"
        ));
    }
    Ok(message)
}
