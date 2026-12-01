//! Pointwise edits to Antigravity's global MCP configuration (D10).

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::{
    IntegrateError, MCP_SERVER_NAME, Manifest, ResolvedSettingsPath, ServerRecordFields,
    ServerRegistration, backups_dir, begin_client_install, begin_client_remove,
    check_settings_location, commit_client_install, finish_client_removal, io_err,
    open_registered_settings, parse_json_object, parse_validated_record,
    pending_previous_registration, plan_settings_backup, read_optional, remove_if_exists,
    resolve_settings_target, section_object, sha256_hex, shared_created_dirs, write_json_atomic,
    write_manifest,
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

const BACKUP_FILE_NAME: &str = "antigravity-mcp-config.json";

fn backup_file(state_dir: &Path) -> PathBuf {
    backups_dir(state_dir).join(BACKUP_FILE_NAME)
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
        let parent = target.parent().expect("settings target has a parent");
        fs::create_dir_all(parent).map_err(io_err(parent))?;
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
    let (mut ctx, existing) = begin_client_install(config_path, ARGS, manifest_record)?;
    let prior_record = ctx.manifest.clients.get(CLIENT).cloned();
    if let Some(record) = &existing {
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
        let mut text = serde_json::to_string_pretty(&Value::Object(config_map))
            .expect("Antigravity MCP configuration serializes");
        text.push('\n');
        Some(text.into_bytes())
    } else {
        None
    };
    let backup_plan = plan_settings_backup(
        &ctx.state_dir,
        BACKUP_FILE_NAME,
        existing
            .as_ref()
            .and_then(|record| record.backup_path.as_deref()),
        existing
            .as_ref()
            .and_then(|record| record.settings_written_sha256.clone()),
        orig_bytes.is_some()
            && !settings_created
            && current.is_none()
            && existing.as_ref().is_none_or(|record| record.pending),
        writing.as_deref(),
    )?;

    let integrate_dir = ctx.state_dir.join("integrate");
    let config_dir = ctx
        .path
        .parent()
        .expect("Antigravity settings path has a parent");
    let gemini_dir = config_dir.parent().unwrap_or(config_dir);
    let mut created_dirs = existing
        .as_ref()
        .map(|record| record.created_dirs.clone())
        .unwrap_or_default();
    state::plan_private_dir_tree(&ctx.state_dir, &integrate_dir, &mut created_dirs)
        .map_err(io_err(&integrate_dir))?;
    if backup_plan.need_backup {
        state::plan_private_dir_tree(&ctx.state_dir, &backup_plan.backup_dir, &mut created_dirs)
            .map_err(io_err(&backup_plan.backup_dir))?;
    }
    let rollback_dirs = created_dirs.clone();
    state::plan_private_dir_tree(gemini_dir, config_dir, &mut created_dirs)
        .map_err(io_err(config_dir))?;
    let created_dirs = shared_created_dirs(&ctx.state_dir, config_dir, &ctx.manifest, created_dirs);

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
        settings_written_sha256: backup_plan.settings_written_sha256,
        entries: ctx.entry.clone(),
        previous_entries,
        created_dirs,
    };

    state::ensure_private_dir_tree(&ctx.state_dir, &integrate_dir)
        .map_err(io_err(&integrate_dir))?;
    ctx.manifest.insert(CLIENT, &record);
    write_manifest(&ctx.manifest_file, &ctx.manifest)?;

    if backup_plan.need_backup {
        state::ensure_private_dir_tree(&ctx.state_dir, &backup_plan.backup_dir)
            .map_err(io_err(&backup_plan.backup_dir))?;
        let source = orig_bytes
            .as_deref()
            .expect("backup requires an existing configuration");
        state::write_atomic(&backup_plan.backup, source, None)
            .map_err(io_err(&backup_plan.backup))?;
    }
    if let Some(bytes) = &writing {
        #[cfg(feature = "test-tools")]
        apply_test_concurrent_edit(&ctx.resolved.target)?;
        if let Err(err) = ensure_config_unchanged(&ctx.path, &ctx.resolved, orig_bytes.as_deref()) {
            rollback_pending_install(
                &mut ctx.manifest,
                &ctx.manifest_file,
                prior_record,
                &rollback_dirs,
                backup_plan.need_backup.then_some(&backup_plan.backup),
            )?;
            return Err(err);
        }
        state::ensure_private_dir_tree(gemini_dir, config_dir).map_err(io_err(config_dir))?;
        state::write_atomic(&ctx.resolved.target, bytes, orig_mode)
            .map_err(io_err(&ctx.resolved.target))?;
    }

    record.pending = false;
    record.previous_entries = None;
    let mut message = commit_client_install(
        &mut ctx,
        CLIENT,
        DISPLAY_NAME,
        &record,
        existing.as_ref().map(|previous| previous.pending),
        writing.is_some(),
    )?;
    if let Some(warning) = check_antigravity_permissions().warning {
        message.push_str(&format!("  note: {warning}\n"));
    }
    Ok(message)
}

pub fn remove_antigravity() -> Result<String, IntegrateError> {
    let Some(mut ctx) = begin_client_remove(config_path, manifest_record)? else {
        return Ok(NOT_INSTALLED.to_owned());
    };
    ctx.record
        .check_path(&ctx.path, &ctx.path_string, &ctx.resolved)?;

    let backup = backup_file(&ctx.state_dir);
    let backup_string = state::path_string(&backup).map_err(io_err(&backup))?;
    let recorded_backup = ctx.record.backup_path.as_deref() == Some(&backup_string);
    if let Some(data) = read_optional(&ctx.resolved.target)? {
        let mut config_map = parse_json_object(CONFIG_LABEL, &ctx.path, &data.bytes)?;
        if let Some(current) =
            section_object(&config_map, SERVERS, &ctx.path)?.and_then(|s| s.get(MCP_SERVER_NAME))
        {
            if ctx.record.entry_state(current) == EntryState::Modified {
                return Err(modified(&ctx.path, "remove"));
            }
            let restored = if recorded_backup
                && ctx.record.settings_written_sha256.as_deref() == Some(&sha256_hex(&data.bytes))
            {
                read_optional(&backup)?.map(|file| file.bytes)
            } else {
                None
            };
            #[cfg(feature = "test-tools")]
            apply_test_concurrent_edit(&ctx.resolved.target)?;
            ensure_config_unchanged(&ctx.path, &ctx.resolved, Some(&data.bytes))?;
            if let Some(original_bytes) = restored {
                state::write_atomic(&ctx.resolved.target, &original_bytes, data.mode)
                    .map_err(io_err(&ctx.resolved.target))?;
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
                    remove_if_exists(&ctx.path)?;
                } else {
                    write_json_atomic(&ctx.resolved.target, &Value::Object(config_map), data.mode)?;
                }
            }
        }
    }
    finish_client_removal(
        &mut ctx.manifest,
        &ctx.manifest_file,
        CLIENT,
        &ctx.record.created_dirs,
        recorded_backup.then_some(backup_string.as_str()),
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
