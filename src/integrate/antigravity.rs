//! Pointwise edits to Antigravity's global MCP configuration (D10).

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::{
    IntegrateError, MCP_SERVER_NAME, Manifest, ResolvedSettingsPath, ServerRegistration,
    backups_dir, check_existing_backup, check_settings_location, finish_client_removal, io_err,
    load_manifest, manifest_path, parse_json_object, pending_previous_registration, read_optional,
    remove_if_exists, resolve_settings_target, section_object, sha256_hex, shared_created_dirs,
    validate_server_record, write_json_atomic, write_manifest,
};
use crate::state;

pub(super) const CLIENT: &str = "antigravity";
const DISPLAY_NAME: &str = "Antigravity";
const CONFIG_LABEL: &str = "Antigravity MCP configuration";
const SERVERS: &str = "mcpServers";
const ARGS: &[&str] = &["mcp", "--client", "antigravity"];
const NOT_INSTALLED: &str = "Antigravity integration is not installed; nothing to remove.\n";
const MAX_CLI_SETTINGS_BYTES: u64 = 1024 * 1024;
const HEADLESS_PERMISSIONS_NOTE: &str = "Measured on macOS agy 1.5.21, headless `agy -p` without a `permissions.allow` rule matching `mcp(proxenos/*)` reports \"auto-denied … headless mode cannot prompt\" with empty output, exit 0, and status SUCCESS (a silent false success). Add `\"mcp(proxenos/*)\"` to `permissions.allow` manually for headless use; Proxenos does not edit this file.";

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
    #[serde(skip_serializing_if = "Option::is_none")]
    settings_written_sha256: Option<String>,
    entries: ServerRegistration,
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_entries: Option<ServerRegistration>,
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
    let record: Record = serde_json::from_value(value.clone()).map_err(|error| {
        IntegrateError::Message(format!(
            "Could not parse {DISPLAY_NAME} integration record: {error}"
        ))
    })?;
    validate_server_record(
        DISPLAY_NAME,
        CLIENT,
        ARGS,
        &record.client,
        record.pending,
        &record.binary_path,
        &record.entries,
        record.previous_entries.as_ref(),
    )?;
    Ok(record)
}

fn manifest_record(manifest: &Manifest) -> Result<Option<Record>, IntegrateError> {
    manifest.clients.get(CLIENT).map(read_record).transpose()
}

fn backup_file(state_dir: &Path) -> PathBuf {
    backups_dir(state_dir).join("antigravity-mcp-config.json")
}

fn config_path() -> Result<PathBuf, IntegrateError> {
    state::antigravity_settings_path().map_err(IntegrateError::Message)
}

fn modified(path: &Path, operation: &str) -> IntegrateError {
    IntegrateError::Message(format!(
        "Refusing to {operation} {SERVERS}.{MCP_SERVER_NAME} in {}: entry was modified after integrate.",
        path.display()
    ))
}

fn ensure_config_unchanged(
    path: &Path,
    expected_resolved: &ResolvedSettingsPath,
    expected_bytes: Option<&[u8]>,
) -> Result<(), IntegrateError> {
    let current_resolved = resolve_settings_target(path)?;
    let current_data = read_optional(&expected_resolved.target)?;
    if current_resolved.target != expected_resolved.target
        || current_resolved.symlink_target != expected_resolved.symlink_target
        || current_data.as_ref().map(|file| file.bytes.as_slice()) != expected_bytes
    {
        return Err(IntegrateError::Message(format!(
            "Refusing to modify {}: Antigravity MCP configuration changed concurrently.",
            path.display()
        )));
    }
    Ok(())
}

#[cfg(feature = "test-tools")]
fn apply_test_concurrent_edit(target: &Path) -> Result<(), IntegrateError> {
    let Some(action) = std::env::var_os("PROXENOS_TEST_ANTIGRAVITY_CONCURRENT_EDIT") else {
        return Ok(());
    };
    let action = action.to_string_lossy();
    if action == "DELETE" {
        remove_if_exists(target)?;
    } else {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(io_err(parent))?;
        }
        fs::write(target, action.as_bytes()).map_err(io_err(target))?;
    }
    Ok(())
}

fn rollback_pending_install(
    manifest: &mut Manifest,
    manifest_file: &Path,
    prior_record: Option<Value>,
    rollback_dirs: &[String],
    new_backup: Option<&Path>,
) -> Result<(), IntegrateError> {
    if let Some(backup) = new_backup {
        remove_if_exists(backup)?;
    }
    match prior_record {
        Some(prior) => {
            manifest.clients.insert(CLIENT.to_owned(), prior);
            write_manifest(manifest_file, manifest)
        }
        None => finish_client_removal(manifest, manifest_file, CLIENT, rollback_dirs, None),
    }
}

fn permissions_warning(prefix: &str) -> String {
    format!("{prefix} {HEADLESS_PERMISSIONS_NOTE}")
}

fn read_bounded_settings(path: &Path) -> io::Result<Vec<u8>> {
    let file = fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(MAX_CLI_SETTINGS_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_CLI_SETTINGS_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "settings file exceeds size limit",
        ));
    }
    Ok(bytes)
}

fn has_allow_rule(value: &Value) -> bool {
    value
        .get("permissions")
        .and_then(|permissions| permissions.get("allow"))
        .and_then(Value::as_array)
        .is_some_and(|allow| {
            allow.iter().any(|rule| {
                rule.as_str()
                    .is_some_and(|text| matches!(text, "mcp(proxenos/*)" | "mcp(*)"))
            })
        })
}

/// Checks `~/.gemini/antigravity-cli/settings.json` read-only for an allow rule matching
/// `mcp(proxenos/*)` without ever exposing the settings file's contents.
pub fn check_antigravity_permissions() -> AntigravityPermissionsReport {
    let path = state::antigravity_cli_settings_path().ok();
    let warning = match path.as_deref().map(read_bounded_settings) {
        Some(Ok(bytes)) => match serde_json::from_slice::<Value>(&bytes) {
            Ok(value) if has_allow_rule(&value) => None,
            Ok(_) => Some(permissions_warning(&format!(
                "{} lacks a `permissions.allow` rule matching `mcp(proxenos/*)`.",
                path.as_deref().expect("path present").display()
            ))),
            Err(_) => Some(permissions_warning(&format!(
                "{} could not be parsed as JSON to verify `permissions.allow` for `mcp(proxenos/*)`.",
                path.as_deref().expect("path present").display()
            ))),
        },
        Some(Err(err)) if err.kind() == io::ErrorKind::NotFound => {
            Some(permissions_warning(&format!(
                "{} does not exist, so no `permissions.allow` rule matching `mcp(proxenos/*)` is configured.",
                path.as_deref().expect("path present").display()
            )))
        }
        _ => Some(permissions_warning(
            "~/.gemini/antigravity-cli/settings.json could not be read to verify `permissions.allow` for `mcp(proxenos/*)`.",
        )),
    };
    AntigravityPermissionsReport {
        settings_path: path,
        warning,
    }
}

pub fn integrate_antigravity() -> Result<String, IntegrateError> {
    let state_dir = state::require_state_dir().map_err(IntegrateError::Message)?;
    let path = config_path()?;
    let path_string = state::path_string(&path).map_err(io_err(&path))?;
    let binary = state::current_executable().map_err(io_err("current executable"))?;
    let binary_path = state::path_string(&binary).map_err(io_err(&binary))?;
    let entry = ServerRegistration {
        command: binary_path.clone(),
        args: ARGS.iter().map(|arg| (*arg).to_owned()).collect(),
    };

    let manifest_file = manifest_path(&state_dir);
    let _lock = state::lock_integration(&state_dir).map_err(io_err(&manifest_file))?;
    let mut manifest = load_manifest(&manifest_file)?;
    let existing = manifest_record(&manifest)?;
    let prior_record = manifest.clients.get(CLIENT).cloned();
    let resolved = resolve_settings_target(&path)?;
    if let Some(record) = &existing {
        record.check_path(&path, &path_string, &resolved)?;
    }

    let data = read_optional(&resolved.target)?;
    let (mut config_map, orig_bytes, orig_mode) = match data {
        Some(file) => (
            parse_json_object(CONFIG_LABEL, &path, &file.bytes)?,
            Some(file.bytes),
            file.mode,
        ),
        None => (Map::new(), None, None),
    };

    let servers_map = section_object(&config_map, SERVERS, &path)?;
    let current = servers_map
        .and_then(|servers| servers.get(MCP_SERVER_NAME))
        .cloned();
    let desired = entry_value(&entry);
    if let Some(current) = &current {
        let Some(record) = &existing else {
            return Err(IntegrateError::Message(format!(
                "Refusing to take over existing {SERVERS}.{MCP_SERVER_NAME} in {}; it was not written by proxenos.",
                path.display()
            )));
        };
        match record.entry_state(current) {
            EntryState::OwnedEnabled => {}
            EntryState::OwnedDisabled => {
                return Err(IntegrateError::Message(format!(
                    "Refusing to overwrite {SERVERS}.{MCP_SERVER_NAME} in {}: entry is disabled (`disabled: true`). Run `agy mcp enable {MCP_SERVER_NAME}` to re-enable it or `proxenos integrate antigravity --remove` to remove it.",
                    path.display()
                )));
            }
            EntryState::Modified => return Err(modified(&path, "overwrite")),
        }
    }

    let previous_entries = pending_previous_registration(
        current.as_ref(),
        |found| inspect_entry(&entry, found) == EntryState::OwnedEnabled,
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
            .is_none_or(|found| inspect_entry(&entry, found) != EntryState::OwnedEnabled);

    let backup_dir = backups_dir(&state_dir);
    let backup = backup_file(&state_dir);
    let (backup_exists, backup_string) = check_existing_backup(
        &backup,
        existing
            .as_ref()
            .and_then(|record| record.backup_path.as_deref()),
    )?;
    let need_backup = !backup_exists
        && orig_bytes.is_some()
        && !settings_created
        && current.is_none()
        && existing.as_ref().is_none_or(|record| record.pending);
    let backup_path = (backup_exists || need_backup).then_some(backup_string);

    let writing = if will_write {
        config_map
            .entry(SERVERS.to_owned())
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .expect("mcpServers validated as object")
            .insert(MCP_SERVER_NAME.to_owned(), desired);
        let mut text = serde_json::to_string_pretty(&Value::Object(config_map))
            .expect("Antigravity MCP configuration serializes");
        text.push('\n');
        Some(text.into_bytes())
    } else {
        None
    };
    let previous_digest = existing
        .as_ref()
        .and_then(|record| record.settings_written_sha256.clone());
    let settings_written_sha256 = match &writing {
        None => previous_digest,
        Some(bytes) => {
            let digest = sha256_hex(bytes);
            (need_backup || (backup_exists && previous_digest.as_ref() == Some(&digest)))
                .then_some(digest)
        }
    };

    let integrate_dir = state_dir.join("integrate");
    let config_dir = path
        .parent()
        .expect("Antigravity settings path has a parent");
    let gemini_dir = config_dir.parent().unwrap_or(config_dir);
    let mut created_dirs = existing
        .as_ref()
        .map(|record| record.created_dirs.clone())
        .unwrap_or_default();
    state::plan_private_dir_tree(&state_dir, &integrate_dir, &mut created_dirs)
        .map_err(io_err(&integrate_dir))?;
    if need_backup {
        state::plan_private_dir_tree(&state_dir, &backup_dir, &mut created_dirs)
            .map_err(io_err(&backup_dir))?;
    }
    let rollback_dirs = created_dirs.clone();
    state::plan_private_dir_tree(gemini_dir, config_dir, &mut created_dirs)
        .map_err(io_err(config_dir))?;
    let created_dirs = shared_created_dirs(&state_dir, config_dir, &manifest, created_dirs);

    let mut record = Record {
        client: CLIENT.to_owned(),
        pending: true,
        binary_path: binary_path.clone(),
        settings_path: path_string.clone(),
        settings_created,
        settings_is_symlink: resolved.symlink_target.is_some(),
        settings_symlink_target: resolved.symlink_target.clone(),
        created_mcp_servers,
        backup_path,
        settings_written_sha256,
        entries: entry,
        previous_entries,
        created_dirs,
    };

    state::ensure_private_dir_tree(&state_dir, &integrate_dir).map_err(io_err(&integrate_dir))?;
    manifest.insert(CLIENT, &record);
    write_manifest(&manifest_file, &manifest)?;

    if need_backup {
        state::ensure_private_dir_tree(&state_dir, &backup_dir).map_err(io_err(&backup_dir))?;
        let source = orig_bytes
            .as_deref()
            .expect("backup requires an existing configuration");
        state::write_atomic(&backup, source, None).map_err(io_err(&backup))?;
    }
    if let Some(bytes) = &writing {
        #[cfg(feature = "test-tools")]
        apply_test_concurrent_edit(&resolved.target)?;
        if let Err(err) = ensure_config_unchanged(&path, &resolved, orig_bytes.as_deref()) {
            rollback_pending_install(
                &mut manifest,
                &manifest_file,
                prior_record,
                &rollback_dirs,
                need_backup.then_some(&backup),
            )?;
            return Err(err);
        }
        state::ensure_private_dir_tree(gemini_dir, config_dir).map_err(io_err(config_dir))?;
        state::write_atomic(&resolved.target, bytes, orig_mode)
            .map_err(io_err(&resolved.target))?;
    }

    #[cfg(feature = "test-tools")]
    if std::env::var_os("PROXENOS_TEST_FAIL_FINAL_MANIFEST").is_some() {
        return Err(IntegrateError::Message(
            "Injected failure before committing final integration manifest.".to_owned(),
        ));
    }

    record.pending = false;
    record.previous_entries = None;
    manifest.insert(CLIENT, &record);
    write_manifest(&manifest_file, &manifest)?;
    let status = match existing {
        None => "Integrated Proxenos with Antigravity.",
        Some(previous) if previous.pending || writing.is_some() => {
            "Updated Proxenos Antigravity integration."
        }
        Some(_) => "Proxenos Antigravity integration is up to date.",
    };
    let mut message = format!("{status}\n  settings: {path_string}\n  binary: {binary_path}\n");
    if let Some(warning) = check_antigravity_permissions().warning {
        message.push_str(&format!("  note: {warning}\n"));
    }
    Ok(message)
}

pub fn remove_antigravity() -> Result<String, IntegrateError> {
    let state_dir = state::require_state_dir().map_err(IntegrateError::Message)?;
    if !state_dir.try_exists().map_err(io_err(&state_dir))? {
        return Ok(NOT_INSTALLED.to_owned());
    }
    let path = config_path()?;
    let manifest_file = manifest_path(&state_dir);
    let _lock = state::lock_integration(&state_dir).map_err(io_err(&manifest_file))?;
    let mut manifest = load_manifest(&manifest_file)?;
    let Some(record) = manifest_record(&manifest)? else {
        return Ok(NOT_INSTALLED.to_owned());
    };
    let resolved = resolve_settings_target(&path)?;
    let path_string = state::path_string(&path).map_err(io_err(&path))?;
    record.check_path(&path, &path_string, &resolved)?;

    let backup = backup_file(&state_dir);
    let backup_string = state::path_string(&backup).map_err(io_err(&backup))?;
    let recorded_backup = record.backup_path.as_deref() == Some(&backup_string);
    if let Some(data) = read_optional(&resolved.target)? {
        let mut config_map = parse_json_object(CONFIG_LABEL, &path, &data.bytes)?;
        if let Some(current) =
            section_object(&config_map, SERVERS, &path)?.and_then(|s| s.get(MCP_SERVER_NAME))
        {
            if record.entry_state(current) == EntryState::Modified {
                return Err(modified(&path, "remove"));
            }
            let restored = if recorded_backup
                && record.settings_written_sha256.as_deref() == Some(&sha256_hex(&data.bytes))
            {
                read_optional(&backup)?.map(|file| file.bytes)
            } else {
                None
            };
            #[cfg(feature = "test-tools")]
            apply_test_concurrent_edit(&resolved.target)?;
            ensure_config_unchanged(&path, &resolved, Some(&data.bytes))?;
            if let Some(original_bytes) = restored {
                state::write_atomic(&resolved.target, &original_bytes, data.mode)
                    .map_err(io_err(&resolved.target))?;
            } else {
                let servers = config_map
                    .get_mut(SERVERS)
                    .and_then(Value::as_object_mut)
                    .expect("mcpServers validated as object");
                servers.shift_remove(MCP_SERVER_NAME);
                if record.created_mcp_servers && servers.is_empty() {
                    config_map.shift_remove(SERVERS);
                }
                if record.settings_created
                    && resolved.symlink_target.is_none()
                    && config_map.is_empty()
                {
                    remove_if_exists(&path)?;
                } else {
                    write_json_atomic(&resolved.target, &Value::Object(config_map), data.mode)?;
                }
            }
        }
    }
    finish_client_removal(
        &mut manifest,
        &manifest_file,
        CLIENT,
        &record.created_dirs,
        recorded_backup.then_some(backup_string.as_str()),
    )?;
    Ok("Removed Proxenos Antigravity integration.\n".to_owned())
}

pub fn read_antigravity_registration(
    value: &Value,
) -> Result<(PathBuf, PathBuf, Vec<String>), IntegrateError> {
    let record = read_record(value)?;
    if record.pending {
        return Err(IntegrateError::Message(
            "Antigravity registration is pending. Run `proxenos integrate antigravity` to recover it."
                .to_owned(),
        ));
    }
    let path = config_path()?;
    let resolved = resolve_settings_target(&path)?;
    let path_string = state::path_string(&path).map_err(io_err(&path))?;
    record.check_path(&path, &path_string, &resolved)?;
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
