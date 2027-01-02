use serde::{Deserialize, Serialize};
#[cfg(feature = "ts")]
use ts_rs::TS;

/// Requested once in the signed enrollment. Only approval grants this role.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", ts(export))]
pub enum ObserverRole {
    #[default]
    Machine,
    Collector,
}

/// Supported AI coding agent providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", ts(export))]
pub enum Provider {
    ClaudeCode,
    Codex,
    Grok,
}

/// Agent accounts whose usage quota is reported. A superset of [`Provider`]: Antigravity reports
/// a quota but no sessions. Same wire names as `Provider` for the agents both cover.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", ts(export))]
pub enum QuotaProvider {
    ClaudeCode,
    Codex,
    Antigravity,
    Grok,
}

impl QuotaProvider {
    /// The wire name (`claude_code`, `codex`, `antigravity`, `grok`).
    pub fn as_str(self) -> &'static str {
        match self {
            QuotaProvider::ClaudeCode => "claude_code",
            QuotaProvider::Codex => "codex",
            QuotaProvider::Antigravity => "antigravity",
            QuotaProvider::Grok => "grok",
        }
    }
}

impl From<Provider> for QuotaProvider {
    fn from(p: Provider) -> Self {
        match p {
            Provider::ClaudeCode => QuotaProvider::ClaudeCode,
            Provider::Codex => QuotaProvider::Codex,
            Provider::Grok => QuotaProvider::Grok,
        }
    }
}

/// Supported host operating systems.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", ts(export))]
pub enum Os {
    Windows,
    Macos,
    Linux,
}
