//! Pointwise edits to Antigravity's global MCP configuration and CLI permissions (D10).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::{
    IntegrateError, MAX_INTEGRATION_FILE_BYTES, MCP_SERVER_NAME, Manifest, ResolvedSettingsPath,
    ServerRecordFields, ServerRegistration, backups_dir, begin_client_install, begin_client_remove,
    check_settings_location, commit_client_install, finish_client_removal, io_err,
    open_registered_settings, parse_json_object, parse_validated_record,
    pending_previous_registration, plan_settings_backup, read_optional, read_verified_backup,
    remove_if_exists, resolve_settings_target, section_object, sha256_hex, shared_created_dirs,
    symlink_metadata_optional, write_manifest, write_new_backup,
};
use crate::state;

pub(super) const CLIENT: &str = "antigravity";
const DISPLAY_NAME: &str = "Antigravity";
const CONFIG_LABEL: &str = "Antigravity MCP configuration";
const CLI_SETTINGS_LABEL: &str = "Antigravity CLI settings";
const SERVERS: &str = "mcpServers";
const PERMISSIONS: &str = "permissions";
const ALLOW: &str = "allow";
const ALLOW_RULE: &str = "mcp(proxenos/*)";
const ARGS: &[&str] = &["mcp", "--client", "antigravity"];
const NOT_INSTALLED: &str = "Antigravity integration is not installed; nothing to remove.\n";
const BACKUP_FILE_NAME: &str = "antigravity-mcp-config.json";
const CLI_BACKUP_FILE_NAME: &str = "antigravity-cli-settings.json";
const HEADLESS_PERMISSIONS_NOTE: &str = "Measured on macOS agy 1.5.21, headless `agy -p` without `\"mcp(proxenos/*)\"` in `permissions.allow` reports \"auto-denied … headless mode cannot prompt\" with empty output, exit 0, and status SUCCESS (a silent false success). Run `proxenos integrate antigravity` or add `\"mcp(proxenos/*)\"` to `permissions.allow` manually (a matching `permissions.deny` rule can still block MCP tools).";

pub struct AntigravityPermissionsReport {
    pub settings_path: Option<PathBuf>,
    pub warning: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EntryState {
    OwnedEnabled,
    OwnedDisabled,
    Modified,
}

#[derive(Debug, Serialize, Deserialize)]
struct CliPermissionsRecord {
    settings_path: String,
    settings_created: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    settings_is_symlink: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    settings_symlink_target: Option<String>,
    managed_allow_rule: bool,
    created_permissions: bool,
    created_allow: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    backup_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backup_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    settings_written_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_removal: Option<CliRemoval>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct CliRemoval {
    before_sha256: String,
    after_sha256: Option<String>,
}

impl CliPermissionsRecord {
    fn check_path(
        &self,
        path: &Path,
        path_string: &str,
        resolved: &ResolvedSettingsPath,
    ) -> Result<(), IntegrateError> {
        check_settings_location(
            DISPLAY_NAME,
            path,
            path_string,
            &self.settings_path,
            self.settings_is_symlink,
            self.settings_symlink_target.as_deref(),
            resolved,
        )
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Record {
    client: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pending: bool,
    binary_path: String,
    settings_path: String,
    settings_created: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    settings_is_symlink: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    settings_symlink_target: Option<String>,
    created_mcp_servers: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    backup_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backup_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    settings_written_sha256: Option<String>,
    entries: ServerRegistration,
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_entries: Option<ServerRegistration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cli_permissions: Option<CliPermissionsRecord>,
    created_dirs: Vec<String>,
}

fn entry_value(entry: &ServerRegistration) -> Value {
    json!({
        "command": entry.command,
        "args": entry.args,
    })
}

fn entry_matches(expected: &ServerRegistration, map: &Map<String, Value>) -> bool {
    map.get("command").and_then(Value::as_str) == Some(&expected.command)
        && map
            .get("args")
            .and_then(Value::as_array)
            .is_some_and(|args| {
                args.iter()
                    .map(Value::as_str)
                    .eq(expected.args.iter().map(|arg| Some(arg.as_str())))
            })
}

fn inspect_entry(expected: &ServerRegistration, item: &Value) -> EntryState {
    let Some(map) = item.as_object() else {
        return EntryState::Modified;
    };
    if !entry_matches(expected, map) {
        return EntryState::Modified;
    }
    match map.get("disabled") {
        None if map.len() == 2 => EntryState::OwnedEnabled,
        Some(Value::Bool(false)) if map.len() == 3 => EntryState::OwnedEnabled,
        Some(Value::Bool(true)) if map.len() == 3 => EntryState::OwnedDisabled,
        _ => EntryState::Modified,
    }
}

impl Record {
    fn check_path(
        &self,
        path: &Path,
        path_string: &str,
        resolved: &ResolvedSettingsPath,
    ) -> Result<(), IntegrateError> {
        check_settings_location(
            DISPLAY_NAME,
            path,
            path_string,
            &self.settings_path,
            self.settings_is_symlink,
            self.settings_symlink_target.as_deref(),
            resolved,
        )
    }

    fn entry_state(&self, item: &Value) -> EntryState {
        let primary = inspect_entry(&self.entries, item);
        if primary != EntryState::Modified || !self.pending {
            return primary;
        }
        self.previous_entries
            .as_ref()
            .map_or(EntryState::Modified, |previous| {
                inspect_entry(previous, item)
            })
    }
}

fn read_record(value: &Value) -> Result<Record, IntegrateError> {
    parse_validated_record(value, DISPLAY_NAME, CLIENT, ARGS, |record: &Record| {
        ServerRecordFields {
            client: &record.client,
            pending: record.pending,
            binary_path: &record.binary_path,
            entries: &record.entries,
            previous_entries: record.previous_entries.as_ref(),
        }
    })
}

fn manifest_record(manifest: &Manifest) -> Result<Option<Record>, IntegrateError> {
    manifest.clients.get(CLIENT).map(read_record).transpose()
}

fn require_private_backup_dir(dir: &Path) -> Result<(), IntegrateError> {
    if let Some(meta) = symlink_metadata_optional(dir)?
        && !state::is_private_dir(&meta)
    {
        return Err(IntegrateError::Message(format!(
            "Antigravity backup directory {} is not a private directory.",
            dir.display()
        )));
    }
    Ok(())
}

fn config_path() -> Result<PathBuf, IntegrateError> {
    state::antigravity_settings_path().map_err(IntegrateError::Message)
}

fn cli_settings_path() -> Result<PathBuf, IntegrateError> {
    state::antigravity_cli_settings_path().map_err(IntegrateError::Message)
}

fn modified(path: &Path, operation: &str) -> IntegrateError {
    IntegrateError::Message(format!(
        "Refusing to {operation} {SERVERS}.{MCP_SERVER_NAME} in {}: entry was modified after integrate.",
        path.display()
    ))
}

fn serialize_json_object(
    label: &str,
    path: &Path,
    map: Map<String, Value>,
) -> Result<Vec<u8>, IntegrateError> {
    let mut text = serde_json::to_string_pretty(&Value::Object(map))
        .expect("Antigravity JSON object serializes");
    text.push('\n');
    if text.len() as u64 > MAX_INTEGRATION_FILE_BYTES {
        return Err(IntegrateError::Message(format!(
            "Refusing to write {label} {}: serialized JSON exceeds the {MAX_INTEGRATION_FILE_BYTES} byte limit.",
            path.display()
        )));
    }
    Ok(text.into_bytes())
}

fn check_distinct_targets(
    mcp_path: &Path,
    mcp_target: &Path,
    cli_target: &Path,
) -> Result<(), IntegrateError> {
    let same_target = mcp_target == cli_target
        || (mcp_target.try_exists().map_err(io_err(mcp_target))?
            && cli_target.try_exists().map_err(io_err(cli_target))?
            && crate::platform::same_open_file(
                &super::open_regular_file(mcp_target, true)?.0,
                &super::open_regular_file(cli_target, true)?.0,
            )
            .map_err(io_err(mcp_path))?);
    if same_target {
        return Err(IntegrateError::Message(format!(
            "Refusing to modify {}: Antigravity MCP configuration and CLI settings resolve to the same file ({}).",
            mcp_path.display(),
            mcp_target.display()
        )));
    }
    Ok(())
}

fn allow_array<'a>(
    permissions: Option<&'a Map<String, Value>>,
    path: &Path,
) -> Result<Option<&'a Vec<Value>>, IntegrateError> {
    match permissions.and_then(|map| map.get(ALLOW)) {
        None => Ok(None),
        Some(Value::Array(items)) => Ok(Some(items)),
        Some(_) => Err(IntegrateError::Message(format!(
            "Key `{PERMISSIONS}.{ALLOW}` in {} must be a JSON array.",
            path.display()
        ))),
    }
}

fn ensure_config_unchanged(
    resolve_logical: impl FnOnce() -> Result<PathBuf, IntegrateError>,
    expected_path: &Path,
    expected_resolved: &ResolvedSettingsPath,
    expected_bytes: Option<&[u8]>,
    expected_mode: Option<u32>,
    label: &str,
) -> Result<(), IntegrateError> {
    let current_path = resolve_logical()?;
    let current_resolved = resolve_settings_target(&current_path)?;
    let current_data = read_optional(&current_resolved.target)?;
    if current_path != expected_path
        || current_resolved.target != expected_resolved.target
        || current_resolved.symlink_target != expected_resolved.symlink_target
        || current_data.as_ref().map(|file| file.bytes.as_slice()) != expected_bytes
        || current_data.as_ref().and_then(|file| file.mode) != expected_mode
    {
        return Err(IntegrateError::Message(format!(
            "Refusing to modify {}: {label} changed concurrently.",
            expected_path.display()
        )));
    }
    Ok(())
}

#[cfg(feature = "test-tools")]
fn apply_test_concurrent_edit(env_var: &str, target: &Path) {
    let Some(action) = std::env::var_os(env_var) else {
        return;
    };
    let action = action.to_string_lossy();
    #[cfg(unix)]
    if let Some(mode) = action.strip_prefix("CHMOD:") {
        use std::os::unix::fs::PermissionsExt;

        let mode = u32::from_str_radix(mode, 8).expect("CHMOD test action uses an octal mode");
        std::fs::set_permissions(target, std::fs::Permissions::from_mode(mode))
            .expect("change permissions in concurrent edit");
        return;
    }
    if action == "DELETE" {
        remove_if_exists(target).expect("remove concurrent edit target");
    } else if let Some(pair) = action.strip_prefix("SWAP:") {
        let (path, replacement) = pair
            .split_once('|')
            .expect("SWAP test action uses <path>|<replacement>");
        let parked = format!("{path}.parked");
        std::fs::rename(path, &parked).expect("park original path");
        std::fs::rename(replacement, path).expect("move replacement into place");
    } else {
        let parent = target.parent().expect("settings target has a parent");
        std::fs::create_dir_all(parent).expect("create concurrent edit parent");
        std::fs::write(target, action.as_bytes()).expect("write concurrent edit");
    }
}

fn rollback_pending_install(
    manifest: &mut Manifest,
    manifest_file: &Path,
    prior_record: Option<Value>,
    rollback_dirs: &[String],
    backup_dir: &Path,
    new_backups: &[(&Path, String)],
) -> Result<(), IntegrateError> {
    require_private_backup_dir(backup_dir)?;
    for (backup, digest) in new_backups {
        if read_verified_backup(backup, digest)?.is_some() {
            remove_if_exists(backup)?;
        }
    }
    match prior_record {
        Some(prior) => {
            manifest.clients.insert(CLIENT.to_owned(), prior);
            write_manifest(manifest_file, manifest)
        }
        None => finish_client_removal(manifest, manifest_file, CLIENT, rollback_dirs, &[]),
    }
}

fn permissions_warning(prefix: &str) -> String {
    format!("{prefix} {HEADLESS_PERMISSIONS_NOTE}")
}

fn has_allow_rule(map: &Map<String, Value>) -> bool {
    map.get(PERMISSIONS)
        .and_then(|permissions| permissions.get(ALLOW))
        .and_then(Value::as_array)
        .is_some_and(|allow| allow.iter().any(|rule| rule.as_str() == Some(ALLOW_RULE)))
}

/// Checks `~/.gemini/antigravity-cli/settings.json` read-only for `"mcp(proxenos/*)"` in
/// `permissions.allow` without ever exposing the settings file's contents.
pub fn check_antigravity_permissions() -> AntigravityPermissionsReport {
    let path = state::antigravity_cli_settings_path().ok();
    let warning = match path.as_deref().map(read_optional) {
        Some(Ok(Some(file))) => {
            let settings_path = path.as_deref().expect("path present");
            match parse_json_object(CLI_SETTINGS_LABEL, settings_path, &file.bytes) {
                Ok(map) if has_allow_rule(&map) => None,
                Ok(_) => Some(permissions_warning(&format!(
                    "{} lacks `\"{ALLOW_RULE}\"` in `{PERMISSIONS}.{ALLOW}`.",
                    settings_path.display()
                ))),
                Err(_) => Some(permissions_warning(&format!(
                    "{} could not be parsed as strict JSON to verify `{PERMISSIONS}.{ALLOW}` for `\"{ALLOW_RULE}\"`.",
                    settings_path.display()
                ))),
            }
        }
        Some(Ok(None)) => Some(permissions_warning(&format!(
            "{} does not exist, so `\"{ALLOW_RULE}\"` is not configured in `{PERMISSIONS}.{ALLOW}`.",
            path.as_deref().expect("path present").display()
        ))),
        _ => Some(permissions_warning(
            "~/.gemini/antigravity-cli/settings.json could not be read to verify `permissions.allow` for `\"mcp(proxenos/*)\"`.",
        )),
    };
    AntigravityPermissionsReport {
        settings_path: path,
        warning,
    }
}

enum RemoveCommit {
    Unlink,
    Write(Vec<u8>),
}

struct PlannedRemoval {
    path: PathBuf,
    resolved: ResolvedSettingsPath,
    expected_bytes: Vec<u8>,
    mode: Option<u32>,
    action: RemoveCommit,
}

impl PlannedRemoval {
    fn cli_checkpoint(&self) -> CliRemoval {
        CliRemoval {
            before_sha256: sha256_hex(&self.expected_bytes),
            after_sha256: match &self.action {
                RemoveCommit::Unlink => None,
                RemoveCommit::Write(bytes) => Some(sha256_hex(bytes)),
            },
        }
    }

    fn stage(&self) -> Result<Option<state::StagedWrite>, IntegrateError> {
        match &self.action {
            RemoveCommit::Unlink => Ok(None),
            RemoveCommit::Write(bytes) => {
                state::stage_atomic(&self.resolved.target, bytes, self.mode)
                    .map(Some)
                    .map_err(io_err(&self.resolved.target))
            }
        }
    }

    fn commit(&self, staged: Option<state::StagedWrite>) -> Result<(), IntegrateError> {
        match staged {
            Some(write) => write.commit().map_err(io_err(&self.resolved.target)),
            None => remove_if_exists(&self.path),
        }
    }
}

fn cli_removal_input(
    cli: &CliPermissionsRecord,
    target: &Path,
) -> Result<Option<super::FileData>, IntegrateError> {
    let data = read_optional(target)?;
    if let Some(removal) = &cli.pending_removal {
        let current = data.as_ref().map(|file| sha256_hex(&file.bytes));
        if current == removal.after_sha256 {
            return Ok(None);
        }
        if current.as_deref() != Some(removal.before_sha256.as_str()) {
            return Err(IntegrateError::Message(format!(
                "Refusing to continue Antigravity removal: CLI settings {} changed since removal began.",
                target.display()
            )));
        }
    }
    Ok(data)
}

fn partial_update(error: IntegrateError, recovery: &str) -> IntegrateError {
    IntegrateError::Message(format!(
        "{error}\nAn Antigravity configuration file may already have changed. The ownership record remains for recovery. Retry `{recovery}`.",
    ))
}

#[cfg(feature = "test-tools")]
fn check_permissions_commit() -> Result<(), IntegrateError> {
    if std::env::var_os("PROXENOS_TEST_ANTIGRAVITY_FAIL_PERMISSIONS_COMMIT").is_some() {
        return Err(IntegrateError::Message(
            "Injected failure while committing Antigravity CLI settings.".to_owned(),
        ));
    }
    Ok(())
}

pub fn integrate_antigravity() -> Result<String, IntegrateError> {
    let (mut ctx, existing) = begin_client_install(config_path, ARGS, manifest_record)?;
    let prior_record = ctx.manifest.clients.get(CLIENT).cloned();
    if let Some(record) = &existing {
        if record
            .cli_permissions
            .as_ref()
            .is_some_and(|cli| cli.pending_removal.is_some())
        {
            return Err(IntegrateError::Message(
                "An Antigravity removal is pending. Run `proxenos integrate antigravity --remove` before reinstalling."
                    .to_owned(),
            ));
        }
        record.check_path(&ctx.path, &ctx.path_string, &ctx.resolved)?;
    }

    let data = read_optional(&ctx.resolved.target)?;
    let (mut config_map, orig_bytes, orig_mode) = match data {
        Some(file) => (
            parse_json_object(CONFIG_LABEL, &ctx.path, &file.bytes)?,
            Some(file.bytes),
            file.mode,
        ),
        None => (Map::new(), None, None),
    };

    let servers_map = section_object(&config_map, SERVERS, &ctx.path)?;
    let current = servers_map
        .and_then(|servers| servers.get(MCP_SERVER_NAME))
        .cloned();
    let desired = entry_value(&ctx.entry);
    if let Some(current) = &current {
        let Some(record) = &existing else {
            return Err(IntegrateError::Message(format!(
                "Refusing to take over existing {SERVERS}.{MCP_SERVER_NAME} in {}; it was not written by proxenos.",
                ctx.path.display()
            )));
        };
        match record.entry_state(current) {
            EntryState::OwnedEnabled => {}
            EntryState::OwnedDisabled => {
                return Err(IntegrateError::Message(format!(
                    "Refusing to overwrite {SERVERS}.{MCP_SERVER_NAME} in {}: entry is disabled (`disabled: true`). Run `agy mcp enable {MCP_SERVER_NAME}` to re-enable it or `proxenos integrate antigravity --remove` to remove it.",
                    ctx.path.display()
                )));
            }
            EntryState::Modified => return Err(modified(&ctx.path, "overwrite")),
        }
    }

    let previous_entries = pending_previous_registration(
        current.as_ref(),
        |found| inspect_entry(&ctx.entry, found) == EntryState::OwnedEnabled,
        |found| {
            existing.as_ref().is_some_and(|record| {
                inspect_entry(&record.entries, found) == EntryState::OwnedEnabled
            })
        },
        existing.as_ref().map(|record| &record.entries),
        existing
            .as_ref()
            .and_then(|record| record.previous_entries.as_ref()),
    );
    let settings_created = existing
        .as_ref()
        .map_or(orig_bytes.is_none(), |record| record.settings_created);
    let created_mcp_servers = existing
        .as_ref()
        .map_or(!config_map.contains_key(SERVERS), |record| {
            record.created_mcp_servers
        });
    let will_write = orig_bytes.is_none()
        || current
            .as_ref()
            .is_none_or(|found| inspect_entry(&ctx.entry, found) != EntryState::OwnedEnabled);

    let writing = if will_write {
        config_map
            .entry(SERVERS.to_owned())
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .expect("mcpServers validated as object")
            .insert(MCP_SERVER_NAME.to_owned(), desired);
        Some(serialize_json_object(CONFIG_LABEL, &ctx.path, config_map)?)
    } else {
        None
    };
    let backup_dir = backups_dir(&ctx.state_dir);
    require_private_backup_dir(&backup_dir)?;
    let backup_plan = plan_settings_backup(
        &ctx.state_dir,
        BACKUP_FILE_NAME,
        existing
            .as_ref()
            .and_then(|record| record.backup_path.as_deref()),
        existing
            .as_ref()
            .and_then(|record| record.backup_sha256.clone()),
        existing
            .as_ref()
            .and_then(|record| record.settings_written_sha256.clone()),
        orig_bytes.is_some()
            && !settings_created
            && current.is_none()
            && existing.as_ref().is_none_or(|record| record.pending),
        orig_bytes.as_deref(),
        writing.as_deref(),
    )?;

    // Inspect Antigravity CLI settings.json so headless `agy -p` allows `mcp(proxenos/*)`.
    let cli_path = cli_settings_path()?;
    let cli_path_string = state::path_string(&cli_path).map_err(io_err(&cli_path))?;
    let cli_resolved = resolve_settings_target(&cli_path)?;
    check_distinct_targets(&ctx.path, &ctx.resolved.target, &cli_resolved.target)?;
    let prev_cli = existing
        .as_ref()
        .and_then(|record| record.cli_permissions.as_ref());
    if let Some(prev) = prev_cli {
        prev.check_path(&cli_path, &cli_path_string, &cli_resolved)?;
    }
    let cli_data = read_optional(&cli_resolved.target)?;
    let (mut cli_map, cli_orig_bytes, cli_orig_mode) = match cli_data {
        Some(file) => (
            parse_json_object(CLI_SETTINGS_LABEL, &cli_path, &file.bytes)?,
            Some(file.bytes),
            file.mode,
        ),
        None => (Map::new(), None, None),
    };
    let permissions_map = section_object(&cli_map, PERMISSIONS, &cli_path)?;
    let allow_items = allow_array(permissions_map, &cli_path)?;
    let has_rule =
        allow_items.is_some_and(|items| items.iter().any(|item| item.as_str() == Some(ALLOW_RULE)));
    let managed_allow_rule = prev_cli.is_some_and(|prev| prev.managed_allow_rule) || !has_rule;
    let cli_settings_created =
        prev_cli.map_or(cli_orig_bytes.is_none(), |prev| prev.settings_created);
    let created_permissions = prev_cli.map_or(!cli_map.contains_key(PERMISSIONS), |prev| {
        prev.created_permissions
    });
    let created_allow = prev_cli.map_or(
        permissions_map.is_none_or(|permissions| !permissions.contains_key(ALLOW)),
        |prev| prev.created_allow,
    );
    let cli_will_write = managed_allow_rule && !has_rule;
    let cli_writing = if cli_will_write {
        cli_map
            .entry(PERMISSIONS.to_owned())
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .expect("permissions validated as object")
            .entry(ALLOW.to_owned())
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .expect("permissions.allow validated as array")
            .push(Value::String(ALLOW_RULE.to_owned()));
        Some(serialize_json_object(
            CLI_SETTINGS_LABEL,
            &cli_path,
            cli_map,
        )?)
    } else {
        None
    };
    let was_committed_managed = prev_cli.is_some_and(|prev| prev.managed_allow_rule)
        && existing.as_ref().is_some_and(|record| !record.pending);
    require_private_backup_dir(&backup_dir)?;
    let cli_backup_plan = plan_settings_backup(
        &ctx.state_dir,
        CLI_BACKUP_FILE_NAME,
        prev_cli.and_then(|prev| prev.backup_path.as_deref()),
        prev_cli.and_then(|prev| prev.backup_sha256.clone()),
        prev_cli.and_then(|prev| prev.settings_written_sha256.clone()),
        cli_orig_bytes.is_some()
            && !cli_settings_created
            && cli_will_write
            && !was_committed_managed,
        cli_orig_bytes.as_deref(),
        cli_writing.as_deref(),
    )?;

    let integrate_dir = ctx.state_dir.join("integrate");
    let config_dir = ctx
        .path
        .parent()
        .expect("Antigravity settings path has a parent");
    let gemini_config_root = config_dir.parent().unwrap_or(config_dir);
    let cli_dir = cli_path
        .parent()
        .expect("Antigravity CLI settings path has a parent");
    let gemini_cli_root = cli_dir.parent().unwrap_or(cli_dir);

    let mut created_dirs = existing
        .as_ref()
        .map(|record| record.created_dirs.clone())
        .unwrap_or_default();
    state::plan_private_dir_tree(&ctx.state_dir, &integrate_dir, &mut created_dirs)
        .map_err(io_err(&integrate_dir))?;
    if backup_plan.need_backup || cli_backup_plan.need_backup {
        state::plan_private_dir_tree(&ctx.state_dir, &backup_plan.backup_dir, &mut created_dirs)
            .map_err(io_err(&backup_plan.backup_dir))?;
    }
    state::plan_private_dir_tree(gemini_config_root, config_dir, &mut created_dirs)
        .map_err(io_err(config_dir))?;
    if cli_writing.is_some() {
        state::plan_private_dir_tree(gemini_cli_root, cli_dir, &mut created_dirs)
            .map_err(io_err(cli_dir))?;
    }
    let rollback_dirs = created_dirs.clone();
    let created_dirs = shared_created_dirs(
        &ctx.state_dir,
        &[config_dir, cli_dir],
        &ctx.manifest,
        created_dirs,
    );

    let mut record = Record {
        client: CLIENT.to_owned(),
        pending: true,
        binary_path: ctx.binary_path.clone(),
        settings_path: ctx.path_string.clone(),
        settings_created,
        settings_is_symlink: ctx.resolved.symlink_target.is_some(),
        settings_symlink_target: ctx.resolved.symlink_target.clone(),
        created_mcp_servers,
        backup_path: backup_plan.backup_path,
        backup_sha256: backup_plan.backup_sha256,
        settings_written_sha256: backup_plan.settings_written_sha256,
        entries: ctx.entry.clone(),
        previous_entries,
        cli_permissions: Some(CliPermissionsRecord {
            settings_path: cli_path_string.clone(),
            settings_created: cli_settings_created,
            settings_is_symlink: cli_resolved.symlink_target.is_some(),
            settings_symlink_target: cli_resolved.symlink_target.clone(),
            managed_allow_rule,
            created_permissions,
            created_allow,
            backup_path: cli_backup_plan.backup_path,
            backup_sha256: cli_backup_plan.backup_sha256,
            settings_written_sha256: cli_backup_plan.settings_written_sha256,
            pending_removal: None,
        }),
        created_dirs,
    };

    // Record the expected backup digests before publishing the backups so an interrupted
    // install can recognize a backup it wrote. A publication error leaves the record pending.
    state::ensure_private_dir_tree(&ctx.state_dir, &integrate_dir)
        .map_err(io_err(&integrate_dir))?;
    ctx.manifest.insert(CLIENT, &record);
    write_manifest(&ctx.manifest_file, &ctx.manifest)?;
    let mut new_backups = Vec::new();
    if backup_plan.need_backup || cli_backup_plan.need_backup {
        state::ensure_private_dir_tree(&ctx.state_dir, &backup_dir).map_err(io_err(&backup_dir))?;
        require_private_backup_dir(&backup_dir)?;
    }
    if backup_plan.need_backup {
        let source = orig_bytes
            .as_deref()
            .expect("backup requires an existing configuration");
        write_new_backup(&backup_plan.backup, source)?;
        new_backups.push((backup_plan.backup.as_path(), sha256_hex(source)));
    }
    if cli_backup_plan.need_backup {
        #[cfg(feature = "test-tools")]
        if std::env::var_os("PROXENOS_TEST_ANTIGRAVITY_FAIL_CLI_BACKUP").is_some() {
            return Err(IntegrateError::Message(
                "Injected failure before writing Antigravity CLI settings backup.".to_owned(),
            ));
        }
        let source = cli_orig_bytes
            .as_deref()
            .expect("backup requires existing CLI settings");
        write_new_backup(&cli_backup_plan.backup, source)?;
        new_backups.push((cli_backup_plan.backup.as_path(), sha256_hex(source)));
    }

    let pre_commit = (|| -> Result<_, IntegrateError> {
        #[cfg(feature = "test-tools")]
        apply_test_concurrent_edit(
            "PROXENOS_TEST_ANTIGRAVITY_BEFORE_STAGING",
            &backup_plan.backup,
        );
        let mcp_stage = writing
            .as_ref()
            .map(|bytes| {
                state::ensure_private_dir_tree(gemini_config_root, config_dir)
                    .map_err(io_err(config_dir))?;
                state::stage_atomic(&ctx.resolved.target, bytes, orig_mode)
                    .map_err(io_err(&ctx.resolved.target))
            })
            .transpose()?;
        let cli_stage = cli_writing
            .as_ref()
            .map(|bytes| {
                state::ensure_private_dir_tree(gemini_cli_root, cli_dir)
                    .map_err(io_err(cli_dir))?;
                state::stage_atomic(&cli_resolved.target, bytes, cli_orig_mode)
                    .map_err(io_err(&cli_resolved.target))
            })
            .transpose()?;
        if writing.is_some() {
            #[cfg(feature = "test-tools")]
            apply_test_concurrent_edit(
                "PROXENOS_TEST_ANTIGRAVITY_CONCURRENT_EDIT",
                &ctx.resolved.target,
            );
            ensure_config_unchanged(
                config_path,
                &ctx.path,
                &ctx.resolved,
                orig_bytes.as_deref(),
                orig_mode,
                CONFIG_LABEL,
            )?;
        }
        if cli_writing.is_some() {
            #[cfg(feature = "test-tools")]
            apply_test_concurrent_edit(
                "PROXENOS_TEST_ANTIGRAVITY_CLI_CONCURRENT_EDIT",
                &cli_resolved.target,
            );
            ensure_config_unchanged(
                cli_settings_path,
                &cli_path,
                &cli_resolved,
                cli_orig_bytes.as_deref(),
                cli_orig_mode,
                CLI_SETTINGS_LABEL,
            )?;
        }
        check_distinct_targets(&ctx.path, &ctx.resolved.target, &cli_resolved.target)?;
        Ok((mcp_stage, cli_stage))
    })();
    let (mcp_stage, cli_stage) = pre_commit.or_else(|error| {
        rollback_pending_install(
            &mut ctx.manifest,
            &ctx.manifest_file,
            prior_record,
            &rollback_dirs,
            &backup_dir,
            &new_backups,
        )
        .and(Err(error))
    })?;
    let install_error = |error| partial_update(error, "proxenos integrate antigravity");
    if let Some(stage) = mcp_stage {
        stage
            .commit()
            .map_err(io_err(&ctx.resolved.target))
            .map_err(install_error)?;
    }
    if let Some(stage) = cli_stage {
        #[cfg(feature = "test-tools")]
        check_permissions_commit().map_err(install_error)?;
        stage
            .commit()
            .map_err(io_err(&cli_resolved.target))
            .map_err(install_error)?;
    }

    record.pending = false;
    record.previous_entries = None;
    let mut message = commit_client_install(
        &mut ctx,
        CLIENT,
        DISPLAY_NAME,
        &record,
        existing.as_ref().map(|previous| previous.pending),
        writing.is_some() || cli_writing.is_some(),
    )?;
    message.push_str(&format!("  permissions: {cli_path_string}\n"));
    Ok(message)
}

pub fn remove_antigravity() -> Result<String, IntegrateError> {
    let Some(mut ctx) = begin_client_remove(config_path, manifest_record)? else {
        return Ok(NOT_INSTALLED.to_owned());
    };
    ctx.record
        .check_path(&ctx.path, &ctx.path_string, &ctx.resolved)?;

    let cli_target = if let Some(cli) = ctx
        .record
        .cli_permissions
        .as_ref()
        .filter(|cli| cli.managed_allow_rule)
    {
        let path = cli_settings_path()?;
        let path_string = state::path_string(&path).map_err(io_err(&path))?;
        let resolved = resolve_settings_target(&path)?;
        check_distinct_targets(&ctx.path, &ctx.resolved.target, &resolved.target)?;
        cli.check_path(&path, &path_string, &resolved)?;
        Some((cli, path, resolved))
    } else {
        None
    };

    // Phase 1: verify backups and plan/validate BOTH files before modifying either file.
    let backup_dir = backups_dir(&ctx.state_dir);
    require_private_backup_dir(&backup_dir)?;
    let backup = backup_dir.join(BACKUP_FILE_NAME);
    let backup_string = state::path_string(&backup).map_err(io_err(&backup))?;
    let recorded_backup = ctx.record.backup_path.as_deref() == Some(&backup_string);
    let verified_mcp_backup =
        if recorded_backup && let Some(expected_backup_sha) = ctx.record.backup_sha256.as_deref() {
            read_verified_backup(&backup, expected_backup_sha)?
        } else {
            None
        };

    let cli_backup = backup_dir.join(CLI_BACKUP_FILE_NAME);
    let cli_backup_string = state::path_string(&cli_backup).map_err(io_err(&cli_backup))?;
    let verified_cli_backup = if let Some(cli) = ctx.record.cli_permissions.as_ref()
        && cli.backup_path.as_deref() == Some(&cli_backup_string)
        && let Some(expected_backup_sha) = cli.backup_sha256.as_deref()
    {
        read_verified_backup(&cli_backup, expected_backup_sha)?
    } else {
        None
    };

    let mcp_plan = if let Some(data) = read_optional(&ctx.resolved.target)? {
        let mut config_map = parse_json_object(CONFIG_LABEL, &ctx.path, &data.bytes)?;
        if let Some(current) =
            section_object(&config_map, SERVERS, &ctx.path)?.and_then(|s| s.get(MCP_SERVER_NAME))
        {
            if ctx.record.entry_state(current) == EntryState::Modified {
                return Err(modified(&ctx.path, "remove"));
            }
            let restored = if ctx.record.settings_written_sha256.as_deref()
                == Some(&sha256_hex(&data.bytes))
            {
                verified_mcp_backup.clone()
            } else {
                None
            };
            let action = if let Some(original_bytes) = restored {
                RemoveCommit::Write(original_bytes)
            } else {
                let servers = config_map
                    .get_mut(SERVERS)
                    .and_then(Value::as_object_mut)
                    .expect("mcpServers validated as object");
                servers.shift_remove(MCP_SERVER_NAME);
                if ctx.record.created_mcp_servers && servers.is_empty() {
                    config_map.shift_remove(SERVERS);
                }
                if ctx.record.settings_created
                    && ctx.resolved.symlink_target.is_none()
                    && config_map.is_empty()
                {
                    RemoveCommit::Unlink
                } else {
                    RemoveCommit::Write(serialize_json_object(CONFIG_LABEL, &ctx.path, config_map)?)
                }
            };
            Some(PlannedRemoval {
                path: ctx.path.clone(),
                resolved: ctx.resolved.clone(),
                expected_bytes: data.bytes,
                mode: data.mode,
                action,
            })
        } else {
            None
        }
    } else {
        None
    };

    let cli_plan = if let Some((cli, cli_path, cli_resolved)) = cli_target
        && let Some(data) = cli_removal_input(cli, &cli_resolved.target)?
    {
        let mut cli_map = parse_json_object(CLI_SETTINGS_LABEL, &cli_path, &data.bytes)?;
        let permissions_map = section_object(&cli_map, PERMISSIONS, &cli_path)?;
        if allow_array(permissions_map, &cli_path)?
            .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(ALLOW_RULE)))
        {
            let restored =
                if cli.settings_written_sha256.as_deref() == Some(&sha256_hex(&data.bytes)) {
                    verified_cli_backup.clone()
                } else {
                    None
                };
            let action = if let Some(original_bytes) = restored {
                RemoveCommit::Write(original_bytes)
            } else {
                let permissions = cli_map
                    .get_mut(PERMISSIONS)
                    .and_then(Value::as_object_mut)
                    .expect("permissions validated as object");
                let allow = permissions
                    .get_mut(ALLOW)
                    .and_then(Value::as_array_mut)
                    .expect("permissions.allow validated as array");
                let index = allow
                    .iter()
                    .position(|item| item.as_str() == Some(ALLOW_RULE))
                    .expect("managed allow rule validated present");
                allow.remove(index);
                if cli.created_allow && allow.is_empty() {
                    permissions.shift_remove(ALLOW);
                }
                if cli.created_permissions && permissions.is_empty() {
                    cli_map.shift_remove(PERMISSIONS);
                }
                if cli.settings_created
                    && cli_resolved.symlink_target.is_none()
                    && cli_map.is_empty()
                {
                    RemoveCommit::Unlink
                } else {
                    let out = serialize_json_object(CLI_SETTINGS_LABEL, &cli_path, cli_map)?;
                    RemoveCommit::Write(out)
                }
            };
            Some(PlannedRemoval {
                path: cli_path,
                resolved: cli_resolved,
                expected_bytes: data.bytes,
                mode: data.mode,
                action,
            })
        } else {
            None
        }
    } else {
        None
    };

    // Phase 2: flush both replacement files, then revalidate before publishing either change.
    let mcp_stage = mcp_plan
        .as_ref()
        .map(PlannedRemoval::stage)
        .transpose()?
        .flatten();
    let cli_stage = cli_plan
        .as_ref()
        .map(PlannedRemoval::stage)
        .transpose()?
        .flatten();
    // Record the CLI replacement before publishing either file so a retry can identify exactly
    // which bytes changed, even when the file still contains a separate copy of the allow rule.
    let mut prior_record = None;
    if let Some(plan) = &cli_plan {
        let checkpoint = plan.cli_checkpoint();
        let cli = ctx
            .record
            .cli_permissions
            .as_mut()
            .expect("CLI removal plan has an ownership record");
        if let Some(previous) = &cli.pending_removal {
            if previous != &checkpoint {
                return Err(IntegrateError::Message(format!(
                    "Refusing to continue Antigravity removal: the planned CLI settings replacement for {} changed since removal began.",
                    plan.path.display()
                )));
            }
        } else {
            prior_record = ctx.manifest.clients.get(CLIENT).cloned();
            cli.pending_removal = Some(checkpoint);
            ctx.manifest.insert(CLIENT, &ctx.record);
            write_manifest(&ctx.manifest_file, &ctx.manifest)?;
        }
    }

    // Keep the final configuration checks after the durable manifest write.
    let verification = (|| -> Result<(), IntegrateError> {
        if let Some(plan) = &mcp_plan {
            #[cfg(feature = "test-tools")]
            apply_test_concurrent_edit(
                "PROXENOS_TEST_ANTIGRAVITY_CONCURRENT_EDIT",
                &plan.resolved.target,
            );
            ensure_config_unchanged(
                config_path,
                &plan.path,
                &plan.resolved,
                Some(&plan.expected_bytes),
                plan.mode,
                CONFIG_LABEL,
            )?;
        }
        if let Some(plan) = &cli_plan {
            #[cfg(feature = "test-tools")]
            apply_test_concurrent_edit(
                "PROXENOS_TEST_ANTIGRAVITY_CLI_CONCURRENT_EDIT",
                &plan.resolved.target,
            );
            ensure_config_unchanged(
                cli_settings_path,
                &plan.path,
                &plan.resolved,
                Some(&plan.expected_bytes),
                plan.mode,
                CLI_SETTINGS_LABEL,
            )?;
        }
        if let (Some(mcp), Some(cli)) = (&mcp_plan, &cli_plan) {
            check_distinct_targets(&mcp.path, &mcp.resolved.target, &cli.resolved.target)?;
        }
        Ok(())
    })();
    if let Err(error) = verification {
        if let Some(prior) = prior_record {
            ctx.manifest.clients.insert(CLIENT.to_owned(), prior);
            write_manifest(&ctx.manifest_file, &ctx.manifest)?;
        }
        return Err(error);
    }

    // Phase 3: apply both planned file changes, then delete only verified backups and update manifest.
    let removal_error = |error| partial_update(error, "proxenos integrate antigravity --remove");
    if let Some(plan) = &mcp_plan {
        plan.commit(mcp_stage).map_err(removal_error)?;
    }
    if let Some(plan) = &cli_plan {
        #[cfg(feature = "test-tools")]
        check_permissions_commit().map_err(removal_error)?;
        plan.commit(cli_stage).map_err(removal_error)?;
        #[cfg(feature = "test-tools")]
        if std::env::var_os("PROXENOS_TEST_ANTIGRAVITY_FAIL_AFTER_PERMISSIONS_COMMIT").is_some() {
            return Err(removal_error(IntegrateError::Message(
                "Injected failure after committing Antigravity CLI settings.".to_owned(),
            )));
        }
    }

    let mut backups = Vec::new();
    if verified_mcp_backup.is_some() {
        backups.push(backup_string.as_str());
    }
    if verified_cli_backup.is_some() {
        backups.push(cli_backup_string.as_str());
    }
    require_private_backup_dir(&backup_dir)?;
    finish_client_removal(
        &mut ctx.manifest,
        &ctx.manifest_file,
        CLIENT,
        &ctx.record.created_dirs,
        &backups,
    )?;
    Ok("Removed Proxenos Antigravity integration.\n".to_owned())
}

pub fn read_antigravity_registration(
    value: &Value,
) -> Result<(PathBuf, PathBuf, Vec<String>), IntegrateError> {
    let record = read_record(value)?;
    let (path, resolved) = open_registered_settings(
        DISPLAY_NAME,
        CLIENT,
        record.pending,
        config_path,
        |p, s, r| record.check_path(p, s, r),
    )?;
    let data = read_optional(&resolved.target)?.ok_or_else(|| {
        IntegrateError::Message(format!(
            "No {SERVERS}.{MCP_SERVER_NAME} entry in {}.",
            path.display()
        ))
    })?;
    let config_map = parse_json_object(CONFIG_LABEL, &path, &data.bytes)?;
    let current = section_object(&config_map, SERVERS, &path)?
        .and_then(|servers| servers.get(MCP_SERVER_NAME))
        .ok_or_else(|| {
            IntegrateError::Message(format!(
                "No {SERVERS}.{MCP_SERVER_NAME} entry in {}.",
                path.display()
            ))
        })?;
    match record.entry_state(current) {
        EntryState::OwnedEnabled => {}
        EntryState::OwnedDisabled => {
            return Err(IntegrateError::Message(format!(
                "Antigravity registration {SERVERS}.{MCP_SERVER_NAME} in {} is disabled (`disabled: true`). Run `agy mcp enable {MCP_SERVER_NAME}` to re-enable it.",
                path.display()
            )));
        }
        EntryState::Modified => return Err(modified(&path, "use")),
    }
    let command = PathBuf::from(&record.entries.command);
    Ok((path, command, record.entries.args))
}
