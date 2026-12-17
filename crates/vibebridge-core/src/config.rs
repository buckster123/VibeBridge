//! Runtime mode, checkpoint policy, and configuration types for VibeBridge.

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
}
