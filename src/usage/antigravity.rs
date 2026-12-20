//! Antigravity's standalone usage command returns shared quota buckets.
use std::collections::BTreeSet;

use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

pub(super) const COMMAND: &[&str] = &["--output-format", "json", "--print", "/usage"];
pub(super) const SOURCE: &str = "cli_usage";

#[derive(Deserialize)]
struct ResultFrame {
    status: String,
    num_turns: u64,
    usage: TokenCounts,
    command: UsageCommand,
}

#[derive(Deserialize)]
struct TokenCounts {
    input_tokens: u64,
    output_tokens: u64,
    thinking_tokens: u64,
    cache_read_tokens: u64,
    total_tokens: u64,
}

#[derive(Deserialize)]
struct UsageCommand {
    name: String,
    data: Quotas,
}

#[derive(Deserialize)]
struct Quotas {
    groups: Vec<Group>,
}

#[derive(Deserialize)]
struct Group {
    buckets: Vec<Bucket>,
}

#[derive(Deserialize)]
struct Bucket {
    id: String,
    remaining_fraction: f64,
    #[serde(default, deserialize_with = "present")]
    reset_time: Option<String>,
}

fn present<'de, D: Deserializer<'de>>(input: D) -> Result<Option<String>, D::Error> {
    String::deserialize(input).map(Some)
}

pub(super) fn report(bytes: &[u8]) -> Result<Value, &'static str> {
    let frame: ResultFrame = serde_json::from_slice(bytes).map_err(|_| "invalid_report")?;
    let tokens = frame.usage;
    if frame.status != "SUCCESS"
        || frame.command.name != "usage"
        || frame.num_turns != 0
        || tokens.input_tokens != 0
        || tokens.output_tokens != 0
        || tokens.thinking_tokens != 0
        || tokens.cache_read_tokens != 0
        || tokens.total_tokens != 0
    {
        return Err("invalid_report");
    }

    let now = super::unix_now();
    let mut stale = false;
    let mut windows = Vec::new();
    let mut seen = BTreeSet::new();
    for bucket in frame
        .command
        .data
        .groups
        .into_iter()
        .flat_map(|group| group.buckets)
    {
        let (group, period, duration) = match bucket.id.as_str() {
            "gemini-weekly" => ("gemini", "weekly", 10_080),
            "gemini-5h" => ("gemini", "five_hour", 300),
            "3p-weekly" => ("claude_gpt", "weekly", 10_080),
            "3p-5h" => ("claude_gpt", "five_hour", 300),
            _ => continue,
        };
        if !seen.insert((group, period)) || !(0.0..=1.0).contains(&bucket.remaining_fraction) {
            return Err("invalid_report");
        }
        let reset = match bucket.reset_time.as_deref() {
            Some(value) => {
                let seconds = super::unix_seconds(value).ok_or("invalid_report")?;
                // The CLI uses the Unix epoch when it has no scheduled reset for the bucket.
                (seconds != 0).then_some(seconds)
            }
            None => None,
        };
        stale |= reset.is_some_and(|reset| reset <= now);
        windows.push(json!({
            "bucket": group,
            "period": period,
            "duration_minutes": duration,
            "used_percent": (1.0 - bucket.remaining_fraction) * 100.0,
            "resets_at_unix_seconds": reset,
        }));
    }

    let status = if windows.is_empty() {
        "no_windows"
    } else if stale {
        "stale"
    } else {
        "freshness_unknown"
    };
    Ok(json!({
        "status": status,
        "source": SOURCE,
        "routable": false,
        "windows": windows,
    }))
}
