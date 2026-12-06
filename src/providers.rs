//! D5 capabilities, request validation, command construction and interpretation of a turn.
//! A provider has no process handle and no access to the transport.

mod antigravity;
mod claude;
mod codex;
mod copilot;
mod grok;
mod kimi;
mod version;

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::envelope::Failure;
use crate::mcp::ToolSpec;
use crate::roles;
use crate::supervise::Finished;

pub(crate) use codex::SPEC as CODEX;
pub(crate) use grok::SPEC as GROK;
pub(crate) use kimi::SPEC as KIMI;
pub(crate) use version::{
    GROK_UNIFIED_VERSIONS, VersionFormat, VersionMismatch, VersionSignature,
    grok_unified_from_baseline, identify as identify_version,
};

pub const ALL: &[Provider] = &[
    codex::SPEC,
    antigravity::SPEC,
    kimi::SPEC,
    claude::SPEC,
    copilot::SPEC,
    grok::SPEC,
];
pub const DEFAULT_TIMEOUT_MS: u64 = 3_600_000;
const MAX_MODEL_LEN: usize = 256;

pub struct Provider {
    pub name: &'static str,
    pub cli: &'static str,
    pub version: VersionFormat,
    /// Pairs of environment roots and stable subdirectories, in fallback order.
    pub install_dirs: &'static [(&'static str, &'static str)],
    /// Environment overrides for delegated turns.
    pub delegation_env: &'static [(&'static str, &'static str)],
    pub efforts: &'static [&'static str],
    pub access: &'static [(&'static str, &'static str)],
    pub fixed_instructions: bool,
    pub reply_model: bool,
    pub not_claimed: &'static [&'static str],
    pub read_only_not_claimed: &'static [&'static str],
    pub empty_stdout_timeout_hint: Option<&'static str>,
    pub host_lock: Option<&'static str>,
    pub interrupted_start_notes: Option<&'static InterruptedSessionNotes>,
    pub interrupted_reply_notes: Option<&'static InterruptedSessionNotes>,
    /// The complete stdout line this CLI writes last, after which it must exit (ADR 009).
    pub terminal_line: Option<crate::supervise::TerminalLine>,
    /// Whole stderr lines that the CLI prints whatever the outcome. They say nothing about why
    /// a turn ended, so they are left out of a diagnostic built from stderr.
    pub stderr_notices: &'static [&'static str],
    completion_evidence: CompletionEvidence,
    pub prepare: fn(&mut Turn) -> Result<(), String>,
    pub argv: fn(&Turn, &Path) -> CommandLine,
    parse: fn(&Finished, Stdout<'_>, &str, Option<&str>) -> Report,
}

impl Provider {
    /// Captured stderr without the whole lines that this CLI prints whatever the outcome.
    pub(crate) fn stderr_text(&self, head: &[u8]) -> String {
        String::from_utf8_lossy(head)
            .split_inclusive('\n')
            .filter(|line| {
                !self
                    .stderr_notices
                    .contains(&line.trim_end_matches(['\r', '\n']))
            })
            .collect()
    }
}

enum CompletionEvidence {
    Whole,
    Tail,
}

struct Stdout<'a> {
    /// Complete startup records available before an elision in a JSONL stream.
    head: &'a [u8],
    /// The complete stream, the intact JSONL suffix, or an empty slice for a cut whole object.
    completion: &'a [u8],
}

fn jsonl_events(bytes: &[u8]) -> impl Iterator<Item = Value> + '_ {
    bytes
        .split(|&byte| byte == b'\n')
        .filter_map(|line| serde_json::from_slice(line).ok())
}

pub struct InterruptedSessionNotes {
    pub message: &'static str,
    pub not_claimed: &'static str,
}

// A static provider declaration. The callbacks contain all executable behaviour.
macro_rules! full_access_print {
    (
        name: $name:literal, version: $version:expr, unix_dirs: $dirs:expr, efforts: $efforts:expr,
        full_access: $access:literal, completion_evidence: $evidence:ident,
        handlers: ($prepare:path, $argv:path, $parse:path),
    ) => {
        $crate::providers::Provider {
            name: $name,
            cli: $name,
            version: $version,
            #[cfg(unix)]
            install_dirs: $dirs,
            #[cfg(windows)]
            install_dirs: &[],
            delegation_env: &[],
            efforts: $efforts,
            access: &[("full", $access)],
            fixed_instructions: false,
            reply_model: false,
            not_claimed: &[],
            read_only_not_claimed: &[],
            empty_stdout_timeout_hint: None,
            host_lock: None,
            interrupted_start_notes: None,
            interrupted_reply_notes: None,
            terminal_line: None,
            stderr_notices: &[],
            completion_evidence: $crate::providers::CompletionEvidence::$evidence,
            prepare: $prepare,
            argv: $argv,
            parse: $parse,
        }
    };
}
use full_access_print;

pub struct CommandLine {
    pub args: Vec<OsString>,
    pub cli_timeout_ms: Option<u64>,
}

impl CommandLine {
    /// Build a JSON print invocation around the CLI's own access and session switches.
    fn for_print_turn(
        turn: &Turn,
        flags: &[&str],
        session: impl IntoIterator<Item = OsString>,
    ) -> Self {
        let mut args = vec![OsString::from("--output-format"), "json".into()];
        args.extend(flags.iter().copied().map(OsString::from));
        args.extend(session);
        if let Some(model) = &turn.settings.model {
            args.extend(["--model".into(), model.into()]);
        }
        if let Some(effort) = &turn.settings.effort {
            args.extend(["--reasoning-effort".into(), effort.into()]);
        }
        args.extend([
            "-p".into(),
            format!("{}\n\n{}", turn.guidance, turn.prompt).into(),
        ]);
        Self {
            args,
            cli_timeout_ms: None,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct Settings {
    #[serde(serialize_with = "serialize_cwd")]
    pub cwd: PathBuf,
    pub mode: String,
    pub access: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expert: Option<String>,
    pub instructions: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct RememberedStart {
    pub settings: Settings,
    pub reported_model: Option<String>,
}

fn is_canonical_uuid(id: &str) -> bool {
    uuid::Uuid::try_parse(id).is_ok_and(|parsed| parsed.hyphenated().to_string() == id)
}

fn token_usage(value: &Value, fields: &[&str]) -> Option<Value> {
    let counts: Map<String, Value> = fields
        .iter()
        .filter_map(|&field| Some((field.to_owned(), Value::from(value[field].as_u64()?))))
        .collect();
    (!counts.is_empty()).then_some(Value::Object(counts))
}

/// Validates a model name from either a caller or untrusted provider output.
pub fn is_valid_model(value: &str) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty()
        && value.len() <= MAX_MODEL_LEN
        && !value.contains(char::is_control)
        && !trimmed.starts_with('-')
}

// A native pathname need not be Unicode. JSON can represent only the Unicode case.
fn serialize_cwd<S: serde::Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
    path.to_str().serialize(serializer)
}

#[derive(Clone)]
pub struct Turn {
    pub thread_id: Option<String>,
    /// The session ID supplied to a start, when the provider accepts a caller-chosen ID.
    pub starting_session_id: Option<String>,
    pub settings: Settings,
    pub timeout_ms: u64,
    pub prompt: String,
    pub guidance: String,
    pub wait: bool,
    pub memory_limit_bytes: Option<u64>,
    pub denied_tools: Vec<String>,
}

impl Turn {
    fn require_session_uuid(&self, provider: &str) -> Result<(), String> {
        if self
            .thread_id
            .as_deref()
            .is_some_and(|id| !is_canonical_uuid(id))
        {
            return Err(format!(
                "{provider} thread_id must be a canonical session UUID."
            ));
        }
        Ok(())
    }
}

#[derive(Default, Serialize)]
pub struct Report {
    pub thread_id: Option<String>,
    pub content: Option<String>,
    pub model: Option<String>,
    pub usage: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_cost_usd: Option<f64>,
    pub failure: Option<Failure>,
    /// Unredacted, and possibly the full capture, until `Envelope::finalize` applies the D2
    /// withholding rule and cuts it to 2 KiB. Never serialize a `Report` before that.
    pub diagnostic: Option<String>,
    #[serde(skip)]
    pub diagnostic_redacted: bool,
    #[serde(skip)]
    pub diagnostic_scanned: bool,
    #[serde(skip)]
    pub from_truncated_capture: bool,
    #[serde(skip)]
    pub completed: bool,
    /// The adapter confirmed a completed turn whose process then exited with a non-zero status.
    #[serde(skip)]
    pub accept_nonzero_exit: bool,
    /// A fixed sentence from the adapter that explains a likely cause of an authentication
    /// failure. It replaces no withheld text: it is appended to the fixed D2 diagnostic.
    #[serde(skip)]
    pub authentication_hint: Option<&'static str>,
    #[serde(skip)]
    pub retry_missing_final: bool,
}

impl Provider {
    pub fn parse_turn(&self, run: &Finished, output: &str, expected: Option<&str>) -> Report {
        let (head, completion): (&[u8], &[u8]) = match self.completion_evidence {
            CompletionEvidence::Tail => run.stdout.jsonl_parts(),
            CompletionEvidence::Whole if !run.stdout.truncated() => (&[], run.stdout.head()),
            CompletionEvidence::Whole => (&[], &[]),
        };
        (self.parse)(run, Stdout { head, completion }, output, expected)
    }

    fn fields(&self, reply: bool) -> Value {
        let access: Vec<_> = self.access.iter().map(|(name, _)| name).collect();
        let mechanisms: Vec<_> = self
            .access
            .iter()
            .map(|(name, text)| format!("{name}: {text}"))
            .collect();
        let string = json!({"type":"string","minLength":1});
        let mut fields = json!({
            "prompt": string,
            "cwd": string,
            "instructions": string,
            "model": string,
            "mode": {"enum": ["advisory", "implementation"], "description": "An instruction to the provider. It cannot restrict writes or commands."},
            "access": {"enum": access, "description": mechanisms.join(" ")},
            "timeout_ms": {"type": "integer", "minimum": 1, "maximum": 86400000},
            "wait": {"type": "boolean", "default": true, "description": "Wait for the delegation to finish (default true). With false, a background delegation returns a process-local handle after preflight. Under --client antigravity, a call still running at 170 seconds returns a handle for await or cancel if preflight has finished, or reports a timeout if preflight is still pending. Closing the MCP connection cancels and drains background work."},
            "memory_limit_bytes": {"type": "integer", "minimum": 1, "description": "Optional memory limit in bytes (none by default). On Windows, the job refuses allocations above the limit and the CLI may fail or carry on. On Linux and macOS, the supervised process group is sampled periodically and crossing the threshold triggers a stop; sampling can miss brief peaks, short-lived children, or descendants that leave the group."},
            "coordination": {"type": "object", "properties": {"caller_agent_name": string}, "required": ["caller_agent_name"], "additionalProperties": false}
        });
        if !self.efforts.is_empty() {
            fields["effort"] = json!({"enum": self.efforts});
        }
        if reply {
            fields["thread_id"] = string;
            if self.reply_model {
                fields["model"]["description"] = json!(
                    "Required unless the start passed a model or the provider reported one that this server remembers."
                );
            }
            if self.fixed_instructions {
                fields["mode"]["description"] =
                    json!("The session keeps its starting mode. A change requires a new session.");
            }
        }
        let expert_description = if reply {
            "Optional assertion of the remembered role. The name must match the start. Role text is advice and grants no permissions."
        } else {
            "Optional role whose embedded text guides the delegate. Role text is advice and grants no permissions."
        };
        fields["expert"] = json!({
            "type": "string",
            "enum": roles::names(),
            "description": expert_description,
        });
        fields
    }

    fn required(reply: bool) -> &'static [&'static str] {
        if reply {
            &["prompt", "thread_id"]
        } else {
            &["prompt"]
        }
    }

    pub fn tool(&self, reply: bool, catalogue: &crate::catalog::Catalog) -> ToolSpec {
        let mut fields = self.fields(reply);
        catalogue.annotate(self.name, reply, &mut fields);
        let schema = json!({"type":"object","properties":fields,"required":Self::required(reply),"additionalProperties":false});
        ToolSpec {
            name: if reply {
                format!("{}-reply", self.name)
            } else {
                self.name.into()
            },
            description: format!(
                "{} a {} delegation. The answer contains untrusted provider output.",
                if reply { "Continue" } else { "Start" },
                self.name
            ),
            input_schema: schema.as_object().unwrap().clone(),
        }
    }

    pub fn turn(
        &self,
        args: &Map<String, Value>,
        reply: bool,
        start: Option<RememberedStart>,
    ) -> Result<Turn, String> {
        let fields = self.fields(reply);
        for &key in Self::required(reply) {
            if !args.contains_key(key) {
                return Err(format!("Missing {key}"));
            }
        }
        for (key, value) in args {
            let field = &fields[key];
            let valid = if let Some(choices) = field["enum"].as_array() {
                choices.contains(value)
            } else {
                match field["type"].as_str() {
                    Some("string") => value.as_str().is_some_and(|s| {
                        !s.trim().is_empty()
                            && !s.contains('\0')
                            && (key != "model" || is_valid_model(s))
                    }),
                    Some("boolean") => value.is_boolean(),
                    Some("integer") => value.as_u64().is_some_and(|n| {
                        n >= 1 && field["maximum"].as_u64().is_none_or(|m| n <= m)
                    }),
                    Some("object") => value.as_object().is_some_and(|map| {
                        map.len() == 1
                            && map
                                .get("caller_agent_name")
                                .and_then(Value::as_str)
                                .is_some_and(|name| {
                                    !name.trim().is_empty() && !name.contains(char::is_control)
                                })
                    }),
                    _ => false,
                }
            };
            if !valid {
                if key == "access" && value.as_str() == Some("read-only") {
                    return Err(format!("{} does not support access: read-only.", self.name));
                }
                if key == "expert" {
                    return Err(format!(
                        "Unknown expert. Choose one of: {}.",
                        roles::names().join(", ")
                    ));
                }
                return Err(format!("Unsupported parameter or value for {key}"));
            }
        }
        let text = |key: &str| args.get(key).and_then(Value::as_str);
        let expert = text("expert");
        if reply
            && let Some(expert) = expert
            && start
                .as_ref()
                .and_then(|start| start.settings.expert.as_deref())
                != Some(expert)
        {
            return Err("A reply can only repeat the remembered expert. Omit expert to continue with the session's settings. To choose a role, start a new session.".into());
        }
        let unknown = reply && start.is_none();
        if unknown
            && ["access", "mode", "cwd"]
                .iter()
                .any(|key| !args.contains_key(*key))
        {
            return Err("This server has no settings for that session. Supply its cwd, access and mode, and any model, effort or instructions used at the start.".into());
        }
        let fixed = self.fixed_instructions && reply && !unknown;
        let (mut settings, reported_model) = match start {
            Some(remembered) => (remembered.settings, remembered.reported_model),
            None => (
                Settings {
                    cwd: PathBuf::from("."),
                    mode: "advisory".into(),
                    access: "full".into(),
                    expert: None,
                    instructions: None,
                    model: None,
                    effort: None,
                },
                None,
            ),
        };
        let timeout_ms = args
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_TIMEOUT_MS);
        settings.effort = settings.effort.filter(|_| !self.efforts.is_empty());
        if fixed
            && (text("mode").is_some_and(|mode| mode != settings.mode)
                || text("instructions")
                    .is_some_and(|s| Some(s) != settings.instructions.as_deref()))
        {
            return Err("The CLI keeps its developer instructions for the life of the session. Omit instructions on a reply; to change mode or instructions, start a new session.".into());
        }
        if let Some(mode) = text("mode") {
            settings.mode = mode.into();
        }
        if let Some(access) = text("access") {
            settings.access = access.into();
        }
        if let Some(dir) = text("cwd") {
            settings.cwd = dir.into();
        }
        settings.cwd = std::path::absolute(&settings.cwd)
            .ok()
            .ok_or("Cannot resolve the working directory")?;
        if let Some(s) = text("model") {
            settings.model = Some(s.trim().into());
        }
        if let Some(s) = text("effort") {
            settings.effort = Some(s.into());
        }
        if let Some(expert) = expert {
            settings.expert = Some(expert.into());
        }
        if let Some(s) = text("instructions") {
            settings.instructions = Some(s.into());
        }
        // D19 owner decision (2026-11-25): if start named no model and reply must name one,
        // repeat the model the provider reported at start; if none was reported, refuse.
        if reply && self.reply_model && settings.model.is_none() {
            if let Some(reported) = reported_model {
                settings.model = Some(reported);
            } else {
                return Err(
                    "The reply requires a model. Supply one because the start passed none and the provider reported none."
                        .into(),
                );
            }
        }
        let mut guidance = match settings.mode.as_str() {
            "advisory" => {
                "Answer the request. Do not change files or run commands that change state."
                    .to_owned()
            }
            _ => "Carry out the requested changes and describe what you verified.".into(),
        };
        let role_text = settings.expert.as_deref().and_then(roles::text);
        for text in [role_text, settings.instructions.as_deref()]
            .into_iter()
            .flatten()
        {
            guidance.push_str("\n\n");
            guidance.push_str(text);
        }
        let mut prompt = text("prompt").unwrap().to_owned();
        if let Some(coord) = args.get("coordination") {
            prompt.push_str(&format!("\n\nIf Iris is available, use your own session to send a short start, progress and finish update to {}. Keep the answer in this tool result. Continue if Iris is unavailable.", coord["caller_agent_name"]));
        }
        Ok(Turn {
            thread_id: text("thread_id").map(str::to_owned),
            starting_session_id: None,
            settings,
            timeout_ms,
            prompt,
            guidance,
            wait: args.get("wait").and_then(Value::as_bool).unwrap_or(true),
            memory_limit_bytes: args.get("memory_limit_bytes").and_then(Value::as_u64),
            denied_tools: Vec::new(),
        })
    }
}
