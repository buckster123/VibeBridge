//! Runtime mode and configuration types for VibeBridge.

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
}
