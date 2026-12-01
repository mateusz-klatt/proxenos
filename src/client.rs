//! The agent CLIs that can ask Proxenos for a delegation.

use std::time::Duration;

/// Antigravity CLI cuts every MCP tool call at 3 minutes (measured on agy 1.5.21).
/// Bound foreground `wait: true` delegations below that cutoff so the caller receives a running
/// background handle instead of losing the result.
pub const ANTIGRAVITY_WAIT_LIMIT: Duration = Duration::from_secs(170);

/// A client that `proxenos mcp --client <name>` serves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Client {
    Claude,
    Codex,
    Antigravity,
    Kimi,
    Grok,
    Copilot,
}

impl Client {
    pub const ALL: [Self; 6] = [
        Self::Claude,
        Self::Codex,
        Self::Antigravity,
        Self::Kimi,
        Self::Grok,
        Self::Copilot,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
            Self::Kimi => "kimi",
            Self::Grok => "grok",
            Self::Copilot => "copilot",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|client| client.name() == name)
    }

    pub fn foreground_wait_limit(self) -> Option<Duration> {
        if self != Self::Antigravity {
            return None;
        }
        #[cfg(feature = "test-tools")]
        if let Some(ms) = std::env::var("PROXENOS_TEST_ANTIGRAVITY_WAIT_LIMIT_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|&ms| ms > 0)
        {
            return Some(Duration::from_millis(ms));
        }
        Some(ANTIGRAVITY_WAIT_LIMIT)
    }
}
