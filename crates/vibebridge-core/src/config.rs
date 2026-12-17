//! Runtime mode, checkpoint policy, and 3-lane frontline provider configuration for VibeBridge.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// Active proxy interaction mode exposed via ACP `SessionConfigOption` (`vibebridge.mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProxyMode {
    /// Default: transpiles prompts, emits Live Mirror, and teaches 1 term per turn via faded scaffolding.
    #[default]
    Coach,
    /// Transpiles prompts with compact Live Mirror and zero vocabulary teaching glosses.
    Ghost,
    /// Transparent pass-through: forwards user prompts untouched while passively tracking file breadcrumbs.
    Direct,
}

impl ProxyMode {
    /// Stable ACP config value identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Coach => "coach",
            Self::Ghost => "ghost",
            Self::Direct => "direct",
        }
    }

    /// Human-readable label shown in ACP editor toolbars.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Coach => "Coach (Mirror + Learn)",
            Self::Ghost => "Ghost (Silent Transpile)",
            Self::Direct => "Direct (Pass-through)",
        }
    }
}

impl fmt::Display for ProxyMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ProxyMode {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "coach" => Ok(Self::Coach),
            "ghost" => Ok(Self::Ghost),
            "direct" => Ok(Self::Direct),
            other => {
                anyhow::bail!("unknown proxy mode '{other}' (expected coach, ghost, or direct)")
            }
        }
    }
}

/// Shadow-git checkpoint policy controlling when automatic pre-dispatch snapshots fire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckpointPolicy {
    /// Boomer-proof safety: snapshot before every dispatched turn.
    Always,
    /// Snapshot only when the frontline transpiler sets `take_safety_checkpoint = true`.
    Smart,
    /// Disable automatic pre-dispatch snapshots (manual `/undo` / CLI checkpoints still work).
    Off,
}

impl CheckpointPolicy {
    /// Default checkpoint policy for a given interaction mode (`Always` in `Coach`, `Smart` in `Ghost`, `Off` in `Direct`).
    #[must_use]
    pub const fn default_for_mode(mode: ProxyMode) -> Self {
        match mode {
            ProxyMode::Coach => Self::Always,
            ProxyMode::Ghost => Self::Smart,
            ProxyMode::Direct => Self::Off,
        }
    }

    /// Returns whether a snapshot should be captured for a turn given the frontline hint.
    #[must_use]
    pub const fn should_snapshot(self, frontline_flagged: bool) -> bool {
        match self {
            Self::Always => true,
            Self::Smart => frontline_flagged,
            Self::Off => false,
        }
    }

    /// Stable CLI/env identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::Smart => "smart",
            Self::Off => "off",
        }
    }
}

impl fmt::Display for CheckpointPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for CheckpointPolicy {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "always" => Ok(Self::Always),
            "smart" => Ok(Self::Smart),
            "off" => Ok(Self::Off),
            other => {
                anyhow::bail!(
                    "unknown checkpoint policy '{other}' (expected always, smart, or off)"
                )
            }
        }
    }
}

/// Frontline transpiler backend lane (`D4`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderKind {
    /// Lane 1a: zero-API-key hidden ACP side-session on the connected downstream harness.
    AcpSideSession,
    /// Lane 1b: zero-API-key official harness CLI runtime (`agy --output-format json --json-schema -p`).
    HarnessCli,
    /// Lane 2 (local compute: ApexRouter/Ollama/vLLM) or Lane 3 (OpenAI-compatible cloud).
    OpenAiCompat,
    /// Lane 3: Google Gemini REST API (`x-goog-api-key` header + JSON response mode).
    Gemini,
    /// Lane 3: Anthropic Messages API (`x-api-key` header).
    Anthropic,
    /// Offline deterministic heuristic mock backend (tests & zero-network `dry-run`).
    Mock,
}

impl ProviderKind {
    /// Stable CLI/env identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AcpSideSession => "acp-side-session",
            Self::HarnessCli => "harness-cli",
            Self::OpenAiCompat => "openai-compat",
            Self::Gemini => "gemini",
            Self::Anthropic => "anthropic",
            Self::Mock => "mock",
        }
    }
}

impl fmt::Display for ProviderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ProviderKind {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "acp-side-session" | "acp" | "side-session" => Ok(Self::AcpSideSession),
            "harness-cli" | "agy" | "cli" => Ok(Self::HarnessCli),
            "openai-compat" | "openai" | "local" | "ollama" | "apexrouter" => {
                Ok(Self::OpenAiCompat)
            }
            "gemini" | "google" => Ok(Self::Gemini),
            "anthropic" | "claude" => Ok(Self::Anthropic),
            "mock" | "offline" => Ok(Self::Mock),
            other => anyhow::bail!(
                "unknown provider '{other}' (expected acp-side-session, harness-cli, openai-compat, gemini, anthropic, or mock)"
            ),
        }
    }
}

/// Configuration for the frontline transpiler across all 3 lanes.
///
/// Implements custom `Debug` so `api_key` is NEVER printed in logs or panic messages (Doctrine #6).
#[derive(Clone, PartialEq, Eq)]
pub struct TranspilerConfig {
    pub provider: Option<ProviderKind>,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub api_key: Option<String>,
    pub harness_bin: String,
    pub harness_effort: Option<String>,
    pub timeout_secs: u64,
}

impl Default for TranspilerConfig {
    fn default() -> Self {
        Self {
            provider: None,
            base_url: None,
            model: None,
            api_key: None,
            harness_bin: "agy".to_string(),
            harness_effort: Some("low".to_string()),
            timeout_secs: 45,
        }
    }
}

impl fmt::Debug for TranspilerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_key = self
            .api_key
            .as_ref()
            .map(|k| format!("<redacted len={}>", k.len()));
        f.debug_struct("TranspilerConfig")
            .field("provider", &self.provider)
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_key", &redacted_key)
            .field("harness_bin", &self.harness_bin)
            .field("harness_effort", &self.harness_effort)
            .field("timeout_secs", &self.timeout_secs)
            .finish()
    }
}

impl TranspilerConfig {
    /// Resolves which frontline provider lane to use given explicit settings and execution context.
    ///
    /// - Inside ACP `wrap`/`proxy`, defaults to zero-API-key `AcpSideSession` if no external HTTP/CLI provider is configured.
    /// - In standalone CLI (`dry-run`), selects explicit provider/base_url/API key, or `HarnessCli` when configured/present.
    #[must_use]
    pub fn resolve_provider(&self, in_acp_proxy: bool) -> Option<ProviderKind> {
        if let Some(explicit) = self.provider {
            return Some(explicit);
        }
        if self
            .base_url
            .as_deref()
            .is_some_and(|u| !u.trim().is_empty())
        {
            return Some(ProviderKind::OpenAiCompat);
        }
        if std::env::var("GEMINI_API_KEY")
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
        {
            return Some(ProviderKind::Gemini);
        }
        if std::env::var("OPENAI_API_KEY")
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
        {
            return Some(ProviderKind::OpenAiCompat);
        }
        if std::env::var("ANTHROPIC_API_KEY")
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
        {
            return Some(ProviderKind::Anthropic);
        }
        if in_acp_proxy {
            Some(ProviderKind::AcpSideSession)
        } else {
            None
        }
    }

    /// Resolves the API key for a specific cloud/HTTP provider without logging it.
    #[must_use]
    pub fn resolve_api_key(&self, kind: ProviderKind) -> Option<String> {
        if let Some(ref explicit) = self.api_key
            && !explicit.trim().is_empty()
        {
            return Some(explicit.clone());
        }
        let env_name = match kind {
            ProviderKind::Gemini => "GEMINI_API_KEY",
            ProviderKind::OpenAiCompat => "OPENAI_API_KEY",
            ProviderKind::Anthropic => "ANTHROPIC_API_KEY",
            ProviderKind::AcpSideSession | ProviderKind::HarnessCli | ProviderKind::Mock => {
                return None;
            }
        };
        std::env::var(env_name)
            .ok()
            .filter(|v| !v.trim().is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_mode_round_trips() {
        for mode in [ProxyMode::Coach, ProxyMode::Ghost, ProxyMode::Direct] {
            let parsed = ProxyMode::from_str(mode.as_str()).expect("mode parses");
            assert_eq!(parsed, mode);
        }
        assert!(ProxyMode::from_str("turbo").is_err());
    }

    #[test]
    fn checkpoint_policy_defaults_are_boomer_proof_in_coach_mode() {
        assert_eq!(
            CheckpointPolicy::default_for_mode(ProxyMode::Coach),
            CheckpointPolicy::Always
        );
        assert!(CheckpointPolicy::Always.should_snapshot(false));
        assert!(!CheckpointPolicy::Smart.should_snapshot(false));
        assert!(CheckpointPolicy::Smart.should_snapshot(true));
        assert!(!CheckpointPolicy::Off.should_snapshot(true));

        for policy in [
            CheckpointPolicy::Always,
            CheckpointPolicy::Smart,
            CheckpointPolicy::Off,
        ] {
            assert_eq!(
                CheckpointPolicy::from_str(policy.as_str()).expect("parses"),
                policy
            );
        }
        assert!(CheckpointPolicy::from_str("sometimes").is_err());
    }

    #[test]
    fn provider_kind_parses_and_config_debug_redacts_api_key() {
        for kind in [
            ProviderKind::AcpSideSession,
            ProviderKind::HarnessCli,
            ProviderKind::OpenAiCompat,
            ProviderKind::Gemini,
            ProviderKind::Anthropic,
            ProviderKind::Mock,
        ] {
            assert_eq!(ProviderKind::from_str(kind.as_str()).expect("parses"), kind);
        }
        assert_eq!(
            ProviderKind::from_str("apexrouter").unwrap(),
            ProviderKind::OpenAiCompat
        );
        assert_eq!(
            ProviderKind::from_str("agy").unwrap(),
            ProviderKind::HarnessCli
        );

        let cfg = TranspilerConfig {
            api_key: Some("super-secret-token-12345".into()),
            ..Default::default()
        };
        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("super-secret-token"));
        assert!(dbg.contains("<redacted len=24>"));
    }
}
