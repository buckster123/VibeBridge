//! Domain & Team Pack TOML schema, built-in registry, 3-tier pack merger, and `init-pack` generator.

use crate::radar::{RepoRadar, confine_path, scan_workspace};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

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

/// Final merged view across Tier 1 (built-in) -> Tier 2 (`.vibe/pack.toml`) -> Tier 3 (personal slang).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedPack {
    pub active_pack_names: Vec<String>,
    pub behavior: TranspilerBehavior,
    pub stack_summary: Option<String>,
    pub guardrail_rules: Vec<String>,
    pub lingo: BTreeMap<String, String>,
    pub vocab_curriculum: Vec<VocabEntry>,
}

/// Parses a single TOML domain pack string and validates invariants.
pub fn parse_pack_toml(raw: &str) -> Result<DomainPack> {
    let pack: DomainPack = toml::from_str(raw).context("failed to parse VibeBridge pack TOML")?;
    anyhow::ensure!(
        !pack.pack.name.trim().is_empty(),
        "pack.name must not be empty"
    );
    anyhow::ensure!(
        pack.transpiler_behavior.swarm_safety_cap >= 1,
        "transpiler_behavior.swarm_safety_cap must be >= 1"
    );
    Ok(pack)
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

/// Loads Tier 2 `.vibe/pack.toml` from `workspace_root` if present.
pub fn load_repo_pack(workspace_root: &Path) -> Result<Option<DomainPack>> {
    let pack_path = confine_path(workspace_root, Path::new(".vibe/pack.toml"))?;
    if !pack_path.is_file() {
        return Ok(None);
    }
    let raw = std::fs::read_to_string(&pack_path)
        .with_context(|| format!("failed to read repo pack {:?}", pack_path))?;
    let pack = parse_pack_toml(&raw)
        .with_context(|| format!("failed to parse repo pack {:?}", pack_path))?;
    Ok(Some(pack))
}

/// Resolves and merges packs across Tier 1 (`builtins` + `extends` chains), Tier 2 (`repo_pack`),
/// and Tier 3 (`personal_slang`), enforcing cycle detection and deterministic precedence.
pub fn resolve_packs(
    builtins: &BTreeMap<String, DomainPack>,
    requested_names: &[String],
    repo_pack: Option<&DomainPack>,
    personal_slang: &BTreeMap<String, String>,
) -> Result<MergedPack> {
    let mut ordered_packs: Vec<&DomainPack> = Vec::new();
    let mut visited: HashSet<String> = HashSet::new();
    let mut stack: Vec<String> = Vec::new();

    for name in requested_names {
        collect_pack_recursive(name, builtins, &mut visited, &mut stack, &mut ordered_packs)?;
    }

    if let Some(repo) = repo_pack {
        for parent in &repo.pack.extends {
            collect_pack_recursive(
                parent,
                builtins,
                &mut visited,
                &mut stack,
                &mut ordered_packs,
            )?;
        }
        ordered_packs.push(repo);
    }

    let mut active_pack_names = Vec::new();
    let mut behavior = TranspilerBehavior::default();
    let mut stack_summary: Option<String> = None;
    let mut guardrail_rules: Vec<String> = Vec::new();
    let mut seen_rules: HashSet<String> = HashSet::new();
    let mut lingo: BTreeMap<String, String> = BTreeMap::new();
    let mut vocab_index: BTreeMap<String, usize> = BTreeMap::new();
    let mut vocab_curriculum: Vec<VocabEntry> = Vec::new();

    let default_behavior = TranspilerBehavior::default();
    for (idx, pack) in ordered_packs.iter().enumerate() {
        let is_repo_tier = repo_pack.is_some() && idx + 1 == ordered_packs.len();
        active_pack_names.push(pack.pack.name.clone());

        if !pack.transpiler_behavior.strip_emotional_filler {
            behavior.strip_emotional_filler = false;
        }
        if pack.transpiler_behavior.suppress_worker_yapping {
            behavior.suppress_worker_yapping = true;
        }
        if is_repo_tier {
            if pack.transpiler_behavior.swarm_safety_cap != default_behavior.swarm_safety_cap {
                behavior.swarm_safety_cap = pack.transpiler_behavior.swarm_safety_cap;
            }
        } else if pack.transpiler_behavior.swarm_safety_cap != default_behavior.swarm_safety_cap {
            behavior.swarm_safety_cap = behavior
                .swarm_safety_cap
                .min(pack.transpiler_behavior.swarm_safety_cap);
        }

        if let Some(ref summary) = pack.architecture_guardrails.stack_summary
            && !summary.trim().is_empty()
        {
            stack_summary = Some(summary.trim().to_string());
        }

        for rule in &pack.architecture_guardrails.rules {
            let trimmed = rule.trim();
            if !trimmed.is_empty() && seen_rules.insert(trimmed.to_string()) {
                guardrail_rules.push(trimmed.to_string());
            }
        }

        for (phrase, spec) in &pack.team_lingo {
            lingo.insert(phrase.clone(), spec.clone());
        }

        for entry in &pack.vocab_curriculum {
            let key = entry.term.trim().to_ascii_lowercase();
            if key.is_empty() {
                continue;
            }
            if let Some(&pos) = vocab_index.get(&key) {
                vocab_curriculum[pos] = entry.clone();
            } else {
                vocab_index.insert(key, vocab_curriculum.len());
                vocab_curriculum.push(entry.clone());
            }
        }
    }

    // Tier 3 personal slang has highest precedence on phrase lookup.
    for (phrase, spec) in personal_slang {
        lingo.insert(phrase.clone(), spec.clone());
    }

    Ok(MergedPack {
        active_pack_names,
        behavior,
        stack_summary,
        guardrail_rules,
        lingo,
        vocab_curriculum,
    })
}

fn collect_pack_recursive<'a>(
    name: &str,
    registry: &'a BTreeMap<String, DomainPack>,
    visited: &mut HashSet<String>,
    stack: &mut Vec<String>,
    out: &mut Vec<&'a DomainPack>,
) -> Result<()> {
    if let Some(pos) = stack.iter().position(|entry| entry == name) {
        let mut cycle: Vec<String> = stack[pos..].to_vec();
        cycle.push(name.to_string());
        bail!("pack inheritance cycle detected: {}", cycle.join(" -> "));
    }
    if visited.contains(name) {
        return Ok(());
    }

    let Some(pack) = registry.get(name) else {
        let known: Vec<&str> = registry.keys().map(String::as_str).collect();
        bail!(
            "unknown VibeBridge pack '{name}' (available built-ins: {})",
            known.join(", ")
        );
    };

    stack.push(name.to_string());
    for parent in &pack.pack.extends {
        collect_pack_recursive(parent, registry, visited, stack, out)?;
    }
    stack.pop();

    visited.insert(name.to_string());
    out.push(pack);
    Ok(())
}

/// Renders a starter `.vibe/pack.toml` grounded in `radar` for `vibebridge init-pack`.
#[must_use]
pub fn generate_starter_pack_toml(radar: &RepoRadar, project_name: &str) -> String {
    let extends_list = radar
        .suggested_packs
        .iter()
        .map(|p| format!("\"{p}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let escaped_name = project_name.replace('"', "\\\"");
    let escaped_stack = radar.stack_summary().replace('"', "\\\"");

    format!(
        r#"# .vibe/pack.toml — Commit to Git so co-devs share project slang & guardrails
[pack]
name = "{escaped_name}"
description = "Project-specific VibeBridge pack for {escaped_name}."
extends = [{extends_list}]

[transpiler_behavior]
strip_emotional_filler = true
suppress_worker_yapping = false
swarm_safety_cap = 4

[architecture_guardrails]
stack_summary = "{escaped_stack}"
rules = [
  "Keep core logic modular and testable without breaking existing builds.",
]

[team_lingo]
# Add shared project phrases below — or run `/pack promote <phrase> = <spec>` in chat:
# "big boom juice" = "65ms hitstop freeze + 0.5 trauma camera shake + radial white flash"
"#
    )
}

/// Scans `workspace_root` and writes `.vibe/pack.toml` (refusing to overwrite unless `force` is true).
pub fn init_repo_pack(workspace_root: &Path, force: bool) -> Result<PathBuf> {
    let radar = scan_workspace(workspace_root)?;
    let target = confine_path(workspace_root, Path::new(".vibe/pack.toml"))?;
    if target.exists() && !force {
        bail!(
            "repo pack already exists at {} (pass --force to overwrite)",
            target.display()
        );
    }

    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory {:?}", parent))?;
    }

    let content = generate_starter_pack_toml(&radar, &radar.workspace_name);
    // Validate our own generated TOML before touching disk.
    parse_pack_toml(&content).context("generated starter pack failed validation")?;
    std::fs::write(&target, content)
        .with_context(|| format!("failed to write starter pack {:?}", target))?;
    Ok(target)
}

/// Promotes a phrase -> technical specification mapping into the workspace's repo-shared
/// `.vibe/pack.toml` (auto-creating `.vibe/pack.toml` via `init_repo_pack` if absent)
/// using an atomic sibling temp-file + rename so existing guardrails and lingo are never clobbered.
pub fn promote_slang_to_repo_pack(
    workspace_root: &Path,
    phrase: &str,
    technical_spec: &str,
) -> Result<PathBuf> {
    let clean_phrase = phrase.trim();
    let clean_spec = technical_spec.trim();
    anyhow::ensure!(!clean_phrase.is_empty(), "slang phrase cannot be empty");
    anyhow::ensure!(
        !clean_spec.is_empty(),
        "slang technical_spec cannot be empty"
    );

    let target = confine_path(workspace_root, Path::new(".vibe/pack.toml"))?;
    if !target.is_file() {
        init_repo_pack(workspace_root, false)?;
    }

    let existing_raw = std::fs::read_to_string(&target)
        .with_context(|| format!("failed to read existing repo pack {:?}", target))?;
    let mut pack = parse_pack_toml(&existing_raw)
        .with_context(|| format!("failed to parse existing repo pack {:?}", target))?;

    pack.team_lingo
        .insert(clean_phrase.to_string(), clean_spec.to_string());

    let serialized =
        toml::to_string_pretty(&pack).context("failed to serialize updated .vibe/pack.toml")?;
    parse_pack_toml(&serialized).context("updated .vibe/pack.toml failed round-trip validation")?;

    let tmp_path = target.with_extension("toml.tmp");
    std::fs::write(&tmp_path, serialized)
        .with_context(|| format!("failed to write temporary pack {:?}", tmp_path))?;
    std::fs::rename(&tmp_path, &target)
        .with_context(|| format!("failed to atomically replace {:?}", target))?;

    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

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

    #[test]
    fn rejects_zero_swarm_safety_cap() {
        let res = parse_pack_toml(
            r#"
            [pack]
            name = "broken"
            [transpiler_behavior]
            swarm_safety_cap = 0
            "#,
        );
        assert!(res.is_err());
    }

    #[test]
    fn three_tier_precedence_and_extends_inheritance() {
        let builtins = load_builtin_packs().unwrap();
        let repo = parse_pack_toml(
            r#"
            [pack]
            name = "neon-arena"
            extends = ["rage-director"]

            [architecture_guardrails]
            stack_summary = "Bevy 0.15 + WGSL"
            rules = ["Use FixedUpdate for physics."]

            [team_lingo]
            "mega cook" = "Repo-specific vertical slice override"
            "goblin wave" = "Spawn 12 enemies with 80ms jitter"
            "#,
        )
        .unwrap();

        let mut personal = BTreeMap::new();
        personal.insert(
            "goblin wave".into(),
            "Personal override: spawn 20 goblins".into(),
        );
        personal.insert(
            "spicy bounce".into(),
            "Spring stiffness 240, damping 14".into(),
        );

        let merged = resolve_packs(&builtins, &[], Some(&repo), &personal).unwrap();
        // `rage-director` extends `gamedev`, so order is gamedev -> rage-director -> neon-arena.
        assert_eq!(
            merged.active_pack_names,
            vec!["gamedev", "rage-director", "neon-arena"]
        );
        assert!(merged.behavior.suppress_worker_yapping);
        assert_eq!(merged.stack_summary.as_deref(), Some("Bevy 0.15 + WGSL"));
        // Tier 2 overrides Tier 1
        assert_eq!(
            merged.lingo.get("mega cook").map(String::as_str),
            Some("Repo-specific vertical slice override")
        );
        // Tier 3 overrides Tier 2
        assert_eq!(
            merged.lingo.get("goblin wave").map(String::as_str),
            Some("Personal override: spawn 20 goblins")
        );
        // Tier 1 inherited term from `gamedev` survives
        assert!(merged.lingo.contains_key("less unfair ledge jumps"));
        // Tier 3 global phrase present
        assert!(merged.lingo.contains_key("spicy bounce"));
    }

    #[test]
    fn detects_inheritance_cycles() {
        let mut custom = BTreeMap::new();
        custom.insert(
            "a".into(),
            parse_pack_toml("[pack]\nname = \"a\"\nextends = [\"b\"]\n").unwrap(),
        );
        custom.insert(
            "b".into(),
            parse_pack_toml("[pack]\nname = \"b\"\nextends = [\"a\"]\n").unwrap(),
        );

        let err = resolve_packs(&custom, &["a".into()], None, &BTreeMap::new())
            .expect_err("cycle must error");
        assert!(
            err.to_string().contains("cycle detected"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn init_repo_pack_generates_valid_pack_and_refuses_clobber() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(
            tmp.path().join("package.json"),
            r#"{"dependencies": {"react": "^19.0.0", "three": "^0.170.0"}}"#,
        )
        .unwrap();

        let created = init_repo_pack(tmp.path(), false).expect("init_repo_pack succeeds");
        assert!(created.is_file());
        let loaded = load_repo_pack(tmp.path())
            .expect("loads cleanly")
            .expect("pack exists");
        assert!(loaded.pack.extends.contains(&"web-vibe".to_string()));
        assert!(loaded.pack.extends.contains(&"shaders-vfx".to_string()));

        // Second call without --force must fail honestly rather than clobbering edits.
        assert!(init_repo_pack(tmp.path(), false).is_err());
        assert!(init_repo_pack(tmp.path(), true).is_ok());
    }

    #[test]
    fn promote_slang_auto_creates_pack_and_preserves_existing_entries() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(
            tmp.path().join("Cargo.toml"),
            "[package]\nname = \"arena\"\n[dependencies]\nbevy = \"0.15\"\n",
        )
        .unwrap();

        let p1 = promote_slang_to_repo_pack(
            tmp.path(),
            "big boom juice",
            "65ms hitstop + 0.5 trauma camera shake",
        )
        .expect("first promote auto-initializes .vibe/pack.toml");
        assert!(p1.is_file());

        promote_slang_to_repo_pack(
            tmp.path(),
            "goblin swarm mode",
            "Boids separation + 80ms staggered spawn",
        )
        .expect("second promote preserves existing entries");

        let loaded = load_repo_pack(tmp.path()).unwrap().unwrap();
        assert!(loaded.pack.extends.contains(&"gamedev".to_string()));
        assert_eq!(
            loaded.team_lingo.get("big boom juice").map(String::as_str),
            Some("65ms hitstop + 0.5 trauma camera shake")
        );
        assert_eq!(
            loaded
                .team_lingo
                .get("goblin swarm mode")
                .map(String::as_str),
            Some("Boids separation + 80ms staggered spawn")
        );
    }
}
