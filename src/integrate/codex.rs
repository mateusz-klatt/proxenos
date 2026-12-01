//! Pointwise edits to Codex's user MCP configuration (D10).

use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use toml_edit::{Array, Document, InlineTable, Item, RawString, TableLike, Value};

use super::{
    FileData, IntegrateError, MCP_SERVER_NAME, Manifest, ResolvedSettingsPath, ServerRecordFields,
    ServerRegistration, backups_dir, begin_client_install, begin_client_remove,
    check_settings_location, commit_client_install, finish_client_removal, io_err,
    open_registered_settings, parse_validated_record, pending_previous_registration,
    plan_settings_backup, read_optional, read_verified_backup, remove_if_exists, sha256_hex,
    shared_created_dirs, write_manifest, write_new_backup,
};
use crate::state;

pub(super) const CLIENT: &str = "codex";
const DISPLAY_NAME: &str = "Codex";
const SERVERS: &str = "mcp_servers";
const ARGS: &[&str] = &["mcp", "--client", "codex"];
const NOT_INSTALLED: &str = "Codex integration is not installed; nothing to remove.\n";

fn entry_matches(entry: &ServerRegistration, item: &Item) -> bool {
    let Some(table) = item.as_table_like() else {
        return false;
    };
    table.len() == 2
        && table.get("command").and_then(Item::as_str) == Some(&entry.command)
        && table
            .get("args")
            .and_then(Item::as_array)
            .is_some_and(|args| {
                args.iter()
                    .map(Value::as_str)
                    .eq(entry.args.iter().map(|arg| Some(arg.as_str())))
            })
}

fn entry_arguments(entry: &ServerRegistration) -> Array {
    entry.args.iter().cloned().map(Value::from).collect()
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
    #[serde(skip_serializing_if = "Option::is_none")]
    backup_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backup_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    settings_written_sha256: Option<String>,
    entries: ServerRegistration,
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_entries: Option<ServerRegistration>,
    created_dirs: Vec<String>,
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

    fn owns(&self, item: &Item) -> bool {
        entry_matches(&self.entries, item)
            || (self.pending
                && self
                    .previous_entries
                    .as_ref()
                    .is_some_and(|entry| entry_matches(entry, item)))
    }
}

fn read_record(value: &JsonValue) -> Result<Record, IntegrateError> {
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

const BACKUP_FILE_NAME: &str = "codex-config.toml";

fn backup_file(state_dir: &Path) -> PathBuf {
    backups_dir(state_dir).join(BACKUP_FILE_NAME)
}

fn config_path() -> Result<PathBuf, IntegrateError> {
    state::codex_settings_path().map_err(IntegrateError::Message)
}

fn read_config(path: &Path) -> Result<Option<FileData>, IntegrateError> {
    if fs::symlink_metadata(path).is_ok_and(|metadata| !metadata.is_file()) {
        return Err(IntegrateError::Message(format!(
            "Codex configuration {} is not a regular file.",
            path.display()
        )));
    }
    read_optional(path)
}

fn parse_config<'a>(
    path: &Path,
    data: Option<&'a FileData>,
) -> Result<Document<&'a str>, IntegrateError> {
    let raw = std::str::from_utf8(data.map_or(&[], |file| &file.bytes)).map_err(|error| {
        IntegrateError::Message(format!(
            "Codex configuration {} is not UTF-8: {error}",
            path.display()
        ))
    })?;
    Document::parse(raw).map_err(|error| {
        IntegrateError::Message(format!(
            "Could not parse Codex configuration {}: {}",
            path.display(),
            error.message()
        ))
    })
}

fn servers<'a>(
    doc: &'a Document<&str>,
    path: &Path,
) -> Result<Option<&'a dyn TableLike>, IntegrateError> {
    doc.as_table()
        .get(SERVERS)
        .map(|item| {
            item.as_table_like().ok_or_else(|| {
                IntegrateError::Message(format!(
                    "Key `{SERVERS}` in {} must be a TOML table.",
                    path.display()
                ))
            })
        })
        .transpose()
}

fn modified(path: &Path, operation: &str) -> IntegrateError {
    IntegrateError::Message(format!(
        "Refusing to {operation} {SERVERS}.{MCP_SERVER_NAME} in {}: entry was modified after integrate.",
        path.display()
    ))
}

fn insert_registration(doc: &Document<&str>, entry: &ServerRegistration) -> String {
    let mut text = doc.raw().to_owned();
    if let Some(table) = doc.as_table().get(SERVERS).and_then(Item::as_inline_table) {
        // Leave all existing trivia before the closing brace where it was, including
        // comments on the last existing member and a possible trailing comma.
        let close = table.span().expect("inline table has a source span").end - 1;
        let (prefix, suffix) = if table.trailing_comma() {
            ("", ",")
        } else if table.is_empty() {
            ("", "")
        } else {
            (",", "")
        };
        let member = format!(
            "{prefix}{MCP_SERVER_NAME} = {{ command = {}, args = {} }}{suffix}",
            Value::from(&entry.command),
            entry_arguments(entry),
        );
        text.insert_str(close, &member);
        return text;
    }
    // Append after existing trailing comments so another tool's closing marker stays with
    // its own block. Build the two values with the TOML encoder to escape paths correctly.
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    if !text.is_empty() && !text.ends_with('\n') {
        text.push_str(eol);
    }
    use std::fmt::Write;
    write!(
        text,
        "[{SERVERS}.{MCP_SERVER_NAME}]{eol}command = {}{eol}args = {}{eol}",
        Value::from(&entry.command),
        entry_arguments(entry),
    )
    .expect("writing to a String succeeds");
    text
}

fn replace_command(doc: &Document<&str>, current: &Item, entry: &ServerRegistration) -> String {
    let command = current
        .as_table_like()
        .and_then(|table| table.get("command"))
        .and_then(Item::span)
        .expect("owned command has a source span");
    let mut text = doc.raw().to_owned();
    text.replace_range(command, &Value::from(&entry.command).to_string());
    text
}

fn remove_registration(doc: &Document<&str>, current: &Item) -> String {
    let raw = doc.raw();
    if let Some(table) = doc.as_table().get(SERVERS).and_then(Item::as_inline_table) {
        return remove_inline_members(raw, table);
    }
    if let Some(table) = current.as_table() {
        let header = (!table.is_dotted())
            .then(|| (table.span().expect("managed table has a source span"), None));
        let assignments = table.iter().map(|(name, item)| {
            let key = table
                .key(name)
                .and_then(toml_edit::Key::span)
                .expect("managed key has a source span");
            let value = item.span().expect("managed value has a source span");
            (key.start..value.end, item.as_value())
        });
        return remove_lines(raw, header.into_iter().chain(assignments));
    }
    // An inline registration under a regular or dotted parent is a whole assignment line.
    let value = current
        .as_value()
        .expect("managed inline registration has a value");
    remove_lines(raw, [(value_span(value), Some(value))])
}

fn remove_lines<'a>(
    raw: &str,
    entries: impl IntoIterator<Item = (Range<usize>, Option<&'a Value>)>,
) -> String {
    let mut text = String::with_capacity(raw.len());
    let mut cursor = 0;
    for (span, value) in entries {
        let start = line_start(raw, span.start);
        let end = raw[span.end..]
            .find('\n')
            .map_or(raw.len(), |offset| span.end + offset + 1);
        // Gaps between owned lines include standalone comments and retain their original bytes.
        text.push_str(&raw[cursor..start]);
        if let Some(value) = value {
            append_value_comments(&mut text, raw, value);
        }
        append_comments(&mut text, raw, span.end..end);
        cursor = end;
    }
    text.push_str(&raw[cursor..]);
    text
}

struct InlineMember<'a> {
    root: &'a str,
    start: usize,
    value: &'a Value,
}

fn inline_members(table: &InlineTable) -> Vec<InlineMember<'_>> {
    let mut members: Vec<_> = table
        .get_values()
        .into_iter()
        .map(|(keys, value)| InlineMember {
            root: keys[0].get(),
            // The leaf's prefix gives the start of this whole key even if a dotted
            // ancestor's stored key span came from a different assignment.
            start: keys
                .last()
                .and_then(|key| key.leaf_decor().prefix())
                .and_then(RawString::span)
                .expect("inline key has a source prefix")
                .end,
            value,
        })
        .collect();
    members.sort_unstable_by_key(|member| member.start);
    members
}

fn remove_inline_members(raw: &str, table: &InlineTable) -> String {
    let members = inline_members(table);
    let last_kept = members
        .iter()
        .rposition(|member| member.root != MCP_SERVER_NAME);
    let mut changes = Vec::new();
    for (index, member) in members.iter().enumerate() {
        if member.root != MCP_SERVER_NAME {
            continue;
        }
        let mut comments = String::new();
        append_value_comments(&mut comments, raw, member.value);
        changes.push((member.start..value_span(member.value).end, comments));
        // Remove the separator after each deleted entry, except for a final run of
        // entries with no trailing comma. That run loses its preceding separators.
        let delimiter = if table.trailing_comma() || last_kept.is_some_and(|last| index < last) {
            Some(member.value)
        } else {
            index.checked_sub(1).map(|before| members[before].value)
        };
        if let Some(value) = delimiter {
            let comma = value
                .decor()
                .suffix()
                .and_then(RawString::span)
                .expect("inline value has a source suffix")
                .end;
            changes.push((comma..comma + 1, String::new()));
        }
    }
    changes.sort_unstable_by_key(|(range, _)| range.start);
    let mut text = raw.to_owned();
    for (range, replacement) in changes.into_iter().rev() {
        text.replace_range(range, &replacement);
    }
    text
}

fn value_span(value: &Value) -> Range<usize> {
    value.span().expect("parsed TOML value has a source span")
}

fn append_value_comments(text: &mut String, raw: &str, value: &Value) {
    let children: Vec<_> = match value {
        Value::Array(array) => array
            .iter()
            .map(|item| (value_span(item).start, item))
            .collect(),
        Value::InlineTable(table) => inline_members(table)
            .into_iter()
            .map(|member| (member.start, member.value))
            .collect(),
        _ => return,
    };
    // Only trivia gaps between children are scanned. A '#' in a quoted or
    // multiline string remains part of the owned value and is removed with it.
    let span = value_span(value);
    let mut gap = span.start;
    for (start, child) in children {
        append_comments(text, raw, gap..start);
        append_value_comments(text, raw, child);
        gap = value_span(child).end;
    }
    append_comments(text, raw, gap..span.end);
}

fn line_start(raw: &str, offset: usize) -> usize {
    raw[..offset].rfind('\n').map_or_else(
        || raw.len() - raw.strip_prefix('\u{feff}').unwrap_or(raw).len(),
        |index| index + 1,
    )
}

fn append_comments(text: &mut String, raw: &str, trivia: Range<usize>) {
    let mut offset = trivia.start;
    for line in raw[trivia].split_inclusive('\n') {
        if let Some(comment_start) = line.find('#') {
            let absolute_start = offset + comment_start;
            let preceding = &raw[line_start(raw, absolute_start)..absolute_start];
            let indent = preceding.len() - preceding.trim_start_matches([' ', '\t']).len();
            text.push_str(&preceding[..indent]);
            text.push_str(&line[comment_start..]);
        }
        offset += line.len();
    }
}

pub fn integrate_codex() -> Result<String, IntegrateError> {
    let (mut ctx, existing) = begin_client_install(config_path, ARGS, manifest_record)?;
    if let Some(record) = &existing {
        record.check_path(&ctx.path, &ctx.path_string, &ctx.resolved)?;
    }
    let data = read_config(&ctx.resolved.target)?;
    let doc = parse_config(&ctx.path, data.as_ref())?;
    let current = servers(&doc, &ctx.path)?.and_then(|servers| servers.get(MCP_SERVER_NAME));
    if let Some(current) = current {
        let Some(record) = &existing else {
            return Err(IntegrateError::Message(format!(
                "Refusing to take over existing {SERVERS}.{MCP_SERVER_NAME} in {}; it was not written by proxenos.",
                ctx.path.display()
            )));
        };
        if !record.owns(current) {
            return Err(modified(&ctx.path, "overwrite"));
        }
    }

    let previous_entries = pending_previous_registration(
        current,
        |found| entry_matches(&ctx.entry, found),
        |found| {
            existing
                .as_ref()
                .is_some_and(|record| entry_matches(&record.entries, found))
        },
        existing.as_ref().map(|record| &record.entries),
        existing
            .as_ref()
            .and_then(|record| record.previous_entries.as_ref()),
    );
    let settings_created = existing
        .as_ref()
        .map_or(data.is_none(), |record| record.settings_created);
    let writing = match current {
        Some(current) if entry_matches(&ctx.entry, current) => None,
        Some(current) => Some(replace_command(&doc, current, &ctx.entry)),
        None => Some(insert_registration(&doc, &ctx.entry)),
    };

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
        data.is_some()
            && !settings_created
            && current.is_none()
            && existing.as_ref().is_none_or(|record| record.pending),
        data.as_ref().map(|file| file.bytes.as_slice()),
        writing.as_deref().map(str::as_bytes),
    )?;

    let integrate_dir = ctx.state_dir.join("integrate");
    let config_dir = ctx.path.parent().expect("Codex settings path has a parent");
    let mut created_dirs = existing
        .as_ref()
        .map(|record| record.created_dirs.clone())
        .unwrap_or_default();
    state::plan_private_dir_tree(&ctx.state_dir, &integrate_dir, &mut created_dirs)
        .map_err(io_err(&integrate_dir))?;
    state::plan_private_dir_tree(config_dir, config_dir, &mut created_dirs)
        .map_err(io_err(config_dir))?;
    if backup_plan.need_backup {
        state::plan_private_dir_tree(&ctx.state_dir, &backup_plan.backup_dir, &mut created_dirs)
            .map_err(io_err(&backup_plan.backup_dir))?;
    }
    let created_dirs =
        shared_created_dirs(&ctx.state_dir, &[config_dir], &ctx.manifest, created_dirs);

    let mut record = Record {
        client: CLIENT.to_owned(),
        pending: true,
        binary_path: ctx.binary_path.clone(),
        settings_path: ctx.path_string.clone(),
        settings_created,
        settings_is_symlink: ctx.resolved.symlink_target.is_some(),
        settings_symlink_target: ctx.resolved.symlink_target.clone(),
        backup_path: backup_plan.backup_path,
        backup_sha256: backup_plan.backup_sha256,
        settings_written_sha256: backup_plan.settings_written_sha256,
        entries: ctx.entry.clone(),
        previous_entries,
        created_dirs,
    };

    if backup_plan.need_backup {
        state::ensure_private_dir_tree(&ctx.state_dir, &backup_plan.backup_dir)
            .map_err(io_err(&backup_plan.backup_dir))?;
        let source = data
            .as_ref()
            .expect("backup requires an existing configuration");
        write_new_backup(&backup_plan.backup, &source.bytes)?;
    }
    state::ensure_private_dir_tree(&ctx.state_dir, &integrate_dir)
        .map_err(io_err(&integrate_dir))?;
    ctx.manifest.insert(CLIENT, &record);
    write_manifest(&ctx.manifest_file, &ctx.manifest)?;
    if let Some(text) = &writing {
        state::ensure_private_dir_tree(config_dir, config_dir).map_err(io_err(config_dir))?;
        state::write_atomic(
            &ctx.resolved.target,
            text.as_bytes(),
            data.as_ref().and_then(|file| file.mode),
        )
        .map_err(io_err(&ctx.resolved.target))?;
    }

    record.pending = false;
    record.previous_entries = None;
    commit_client_install(
        &mut ctx,
        CLIENT,
        DISPLAY_NAME,
        &record,
        existing.as_ref().map(|previous| previous.pending),
        writing.is_some(),
    )
}

pub fn remove_codex() -> Result<String, IntegrateError> {
    let Some(mut ctx) = begin_client_remove(config_path, manifest_record)? else {
        return Ok(NOT_INSTALLED.to_owned());
    };
    ctx.record
        .check_path(&ctx.path, &ctx.path_string, &ctx.resolved)?;

    let backup = backup_file(&ctx.state_dir);
    let backup_string = state::path_string(&backup).map_err(io_err(&backup))?;
    let recorded_backup = ctx.record.backup_path.as_deref() == Some(&backup_string);
    let verified_backup =
        if recorded_backup && let Some(expected_backup_sha) = ctx.record.backup_sha256.as_deref() {
            read_verified_backup(&backup, expected_backup_sha, None)?
        } else {
            None
        };
    if let Some(data) = read_config(&ctx.resolved.target)? {
        let doc = parse_config(&ctx.path, Some(&data))?;
        if let Some(current) =
            servers(&doc, &ctx.path)?.and_then(|servers| servers.get(MCP_SERVER_NAME))
        {
            if !ctx.record.owns(current) {
                return Err(modified(&ctx.path, "remove"));
            }
            let restored = if ctx.record.settings_written_sha256.as_deref()
                == Some(&sha256_hex(&data.bytes))
            {
                verified_backup.as_deref()
            } else {
                None
            };
            let semantic;
            let bytes = match restored {
                Some(original) => original,
                None => {
                    semantic = remove_registration(&doc, current).into_bytes();
                    &semantic
                }
            };
            if ctx.record.settings_created
                && ctx.resolved.symlink_target.is_none()
                && bytes.iter().all(u8::is_ascii_whitespace)
            {
                remove_if_exists(&ctx.path)?;
            } else {
                state::write_atomic(&ctx.resolved.target, bytes, data.mode)
                    .map_err(io_err(&ctx.resolved.target))?;
            }
        }
    }
    let backups: Vec<&str> = verified_backup
        .as_ref()
        .map(|_| backup_string.as_str())
        .into_iter()
        .collect();
    finish_client_removal(
        &mut ctx.manifest,
        &ctx.manifest_file,
        CLIENT,
        &ctx.record.created_dirs,
        &backups,
    )?;
    let mut message = "Removed Proxenos Codex integration.\n".to_owned();
    if recorded_backup && ctx.record.backup_sha256.is_none() {
        message.push_str(&format!(
            "Left legacy backup {backup_string} in place because the manifest has no backup digest.\n"
        ));
    }
    Ok(message)
}

pub fn read_codex_registration(
    value: &JsonValue,
) -> Result<(PathBuf, PathBuf, Vec<String>), IntegrateError> {
    let record = read_record(value)?;
    let (path, resolved) = open_registered_settings(
        DISPLAY_NAME,
        CLIENT,
        record.pending,
        config_path,
        |p, s, r| record.check_path(p, s, r),
    )?;
    let data = read_config(&resolved.target)?;
    let doc = parse_config(&path, data.as_ref())?;
    let current = servers(&doc, &path)?
        .and_then(|servers| servers.get(MCP_SERVER_NAME))
        .ok_or_else(|| {
            IntegrateError::Message(format!(
                "No {SERVERS}.{MCP_SERVER_NAME} entry in {}.",
                path.display()
            ))
        })?;
    if !record.owns(current) {
        return Err(modified(&path, "use"));
    }
    let command = PathBuf::from(&record.entries.command);
    Ok((path, command, record.entries.args))
}
