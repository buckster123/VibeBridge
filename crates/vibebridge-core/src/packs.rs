//! Domain & Team Pack TOML schema and built-in pack registry.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Built-in domain packs compiled directly into the binary.
pub const BUILTIN_PACK_SOURCES: &[(&str, &str)] = &[
    ("gamedev", include_str!("../../../packs/gamedev.toml")),
    ("web-vibe", include_str!("../../../packs/web-vibe.toml")),
    (
        "tools-backend",
        include_str!("../../../packs/tools-backend.toml"),
    ),
    (
        "shaders-vfx",
        include_str!("../../../packs/shaders-vfx.toml"),
    ),
    (
        "rage-director",
        include_str!("../../../packs/rage-director.toml"),
    ),
];

/// Top-level TOML pack file (built-in Tier 1 or repo-committed `.vibe/pack.toml` Tier 2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainPack {
    pub pack: PackMeta,
    #[serde(default)]
    pub transpiler_behavior: TranspilerBehavior,
    #[serde(default)]
    pub architecture_guardrails: ArchitectureGuardrails,
    #[serde(default)]
    pub team_lingo: BTreeMap<String, String>,
    #[serde(default)]
    pub vocab_curriculum: Vec<VocabEntry>,
}

/// Pack identity and optional inheritance list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackMeta {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub extends: Vec<String>,
}

/// Optional behavioral directives controlling frontline transpilation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TranspilerBehavior {
    #[serde(default = "default_strip_emotional_filler")]
    pub strip_emotional_filler: bool,
    #[serde(default)]
    pub suppress_worker_yapping: bool,
    #[serde(default = "default_swarm_safety_cap")]
    pub swarm_safety_cap: usize,
}

const fn default_strip_emotional_filler() -> bool {
    true
}

const fn default_swarm_safety_cap() -> usize {
    4
}

/// Manual `Default` matching every `#[serde(default = "…")]` field default (see `docs/gotchas.md`).
impl Default for TranspilerBehavior {
    fn default() -> Self {
        Self {
            strip_emotional_filler: default_strip_emotional_filler(),
            suppress_worker_yapping: false,
            swarm_safety_cap: default_swarm_safety_cap(),
        }
    }
}

/// Stack grounding and architecture rules forwarded to the frontline transpiler.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ArchitectureGuardrails {
    pub stack_summary: Option<String>,
    pub rules: Vec<String>,
}

/// One sensory-trigger -> canonical engineering term lesson for Faded Scaffolding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VocabEntry {
    pub sensory_trigger: String,
    pub term: String,
    pub plain_gloss: String,
}

/// Parses a single TOML domain pack string.
pub fn parse_pack_toml(raw: &str) -> Result<DomainPack> {
    toml::from_str(raw).context("failed to parse VibeBridge pack TOML")
}

/// Loads all compiled-in Tier 1 domain packs keyed by their canonical pack name.
pub fn load_builtin_packs() -> Result<BTreeMap<String, DomainPack>> {
    let mut packs = BTreeMap::new();
    for (expected_name, raw) in BUILTIN_PACK_SOURCES {
        let pack = parse_pack_toml(raw)
            .with_context(|| format!("invalid built-in pack '{expected_name}'"))?;
        anyhow::ensure!(
            pack.pack.name == *expected_name,
            "built-in pack name mismatch: expected '{expected_name}', got '{}'",
            pack.pack.name
        );
        packs.insert(pack.pack.name.clone(), pack);
    }
    Ok(packs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_builtin_packs_parse_and_have_valid_extends() {
        let packs = load_builtin_packs().expect("built-in packs parse cleanly");
        assert_eq!(packs.len(), 5);

        for (name, pack) in &packs {
            assert!(
                !pack.pack.description.trim().is_empty(),
                "{name} needs description"
            );
            assert!(
                !pack.team_lingo.is_empty(),
                "{name} needs team_lingo entries"
            );
            assert!(
                !pack.vocab_curriculum.is_empty(),
                "{name} needs vocab_curriculum entries"
            );
            for parent in &pack.pack.extends {
                assert!(
                    packs.contains_key(parent),
                    "pack '{name}' extends unknown built-in pack '{parent}'"
                );
            }
        }
    }

    #[test]
    fn absent_transpiler_behavior_matches_explicit_empty_table() {
        let absent = parse_pack_toml(
            r#"
            [pack]
            name = "minimal"
            "#,
        )
        .expect("parses without transpiler_behavior table");

        let empty_table = parse_pack_toml(
            r#"
            [pack]
            name = "minimal"

            [transpiler_behavior]
            "#,
        )
        .expect("parses with empty transpiler_behavior table");

        assert_eq!(absent.transpiler_behavior, TranspilerBehavior::default());
        assert_eq!(absent.transpiler_behavior, empty_table.transpiler_behavior);
        assert!(absent.transpiler_behavior.strip_emotional_filler);
        assert!(!absent.transpiler_behavior.suppress_worker_yapping);
        assert_eq!(absent.transpiler_behavior.swarm_safety_cap, 4);
    }
}
