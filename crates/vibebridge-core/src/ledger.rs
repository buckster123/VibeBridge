//! Local SQLite Faded Scaffolding mastery ledger (`vocab_mastery` + `personal_slang`).
//!
//! Tier 3 of VibeBridge's pack precedence: stays strictly local to the human's machine
//! so a veteran developer never mutes Coach Mode for a beginner co-dev.

use crate::packs::{MergedPack, VocabEntry};
use crate::transpiler::ActiveVocabItem;
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Number of Live Mirror exposures after which an `introduced` term graduates organically to `adopted`.
pub const ORGANIC_GRADUATION_MIRROR_THRESHOLD: i64 = 4;

/// Maximum active (`unseen` / `introduced`) curriculum items sent per frontline prompt.
pub const MAX_ACTIVE_VOCAB_ITEMS: usize = 25;

/// Learning progression for a tracked engineering vocabulary term.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VocabStage {
    Unseen,
    Introduced,
    Adopted,
}

impl VocabStage {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unseen => "unseen",
            Self::Introduced => "introduced",
            Self::Adopted => "adopted",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "introduced" => Self::Introduced,
            "adopted" => Self::Adopted,
            _ => Self::Unseen,
        }
    }
}

/// Persisted mastery record for one vocabulary term.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VocabRecord {
    pub term: String,
    pub domain: String,
    pub stage: VocabStage,
    pub mirror_count: i64,
    pub user_used_count: i64,
    pub updated_at: i64,
}

/// Aggregate mastery counts across the local ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MasteryStats {
    pub unseen: usize,
    pub introduced: usize,
    pub adopted: usize,
    pub personal_slang_count: usize,
}

/// Local SQLite handle wrapping `~/.local/share/vibebridge/ledger.db`.
pub struct Ledger {
    conn: Connection,
}

impl std::fmt::Debug for Ledger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ledger").finish_non_exhaustive()
    }
}

/// Resolves the default directory for `ledger.db` honoring `VIBEBRIDGE_DATA_DIR` first,
/// then OS-canonical locations:
/// - Linux: `XDG_DATA_HOME/vibebridge` -> `$HOME/.local/share/vibebridge`
/// - macOS: `XDG_DATA_HOME/vibebridge` -> `$HOME/Library/Application Support/vibebridge`
/// - Windows: `%LOCALAPPDATA%\vibebridge` -> `%APPDATA%\vibebridge` -> `%USERPROFILE%\.local\share\vibebridge`
pub fn default_data_dir() -> Result<PathBuf> {
    if let Ok(explicit) = std::env::var("VIBEBRIDGE_DATA_DIR")
        && !explicit.trim().is_empty()
    {
        return Ok(PathBuf::from(explicit));
    }

    #[cfg(windows)]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA")
            && !local.trim().is_empty()
        {
            return Ok(PathBuf::from(local).join("vibebridge"));
        }
        if let Ok(roaming) = std::env::var("APPDATA")
            && !roaming.trim().is_empty()
        {
            return Ok(PathBuf::from(roaming).join("vibebridge"));
        }
        if let Ok(profile) = std::env::var("USERPROFILE")
            && !profile.trim().is_empty()
        {
            return Ok(PathBuf::from(profile)
                .join(".local")
                .join("share")
                .join("vibebridge"));
        }
        anyhow::bail!(
            "could not determine VibeBridge data dir (set VIBEBRIDGE_DATA_DIR, LOCALAPPDATA, or USERPROFILE)"
        )
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
            && !xdg.trim().is_empty()
        {
            return Ok(PathBuf::from(xdg).join("vibebridge"));
        }
        if let Ok(home) = std::env::var("HOME")
            && !home.trim().is_empty()
        {
            return Ok(PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("vibebridge"));
        }
        anyhow::bail!("could not determine VibeBridge data dir (set VIBEBRIDGE_DATA_DIR or HOME)")
    }

    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
            && !xdg.trim().is_empty()
        {
            return Ok(PathBuf::from(xdg).join("vibebridge"));
        }
        if let Ok(home) = std::env::var("HOME")
            && !home.trim().is_empty()
        {
            return Ok(PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("vibebridge"));
        }
        anyhow::bail!("could not determine VibeBridge data dir (set VIBEBRIDGE_DATA_DIR or HOME)")
    }
}

/// Computes a stable, compact FNV-1a 64-bit hex workspace identifier for scoping personal slang.
#[must_use]
pub fn workspace_hash(workspace_root: &Path) -> String {
    let normalized = crate::radar::canonicalize_clean(workspace_root)
        .unwrap_or_else(|_| workspace_root.to_path_buf());
    let bytes = normalized.to_string_lossy();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

impl Ledger {
    /// Opens or creates `ledger.db` inside `data_dir` (or the default XDG/env data directory).
    pub fn open_in_dir(data_dir: Option<&Path>) -> Result<Self> {
        let dir = match data_dir {
            Some(d) => d.to_path_buf(),
            None => default_data_dir()?,
        };
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("failed to create VibeBridge data dir {:?}", dir))?;
        Self::open(&dir.join("ledger.db"))
    }

    /// Opens or creates a SQLite ledger at `db_path`.
    pub fn open(db_path: &Path) -> Result<Self> {
        let conn = Connection::open(db_path)
            .with_context(|| format!("failed to open SQLite ledger {:?}", db_path))?;
        let ledger = Self { conn };
        ledger.init_schema()?;
        Ok(ledger)
    }

    /// Opens an ephemeral in-memory SQLite ledger for deterministic offline unit tests.
    pub fn open_in_memory() -> Result<Self> {
        let conn =
            Connection::open_in_memory().context("failed to open in-memory SQLite ledger")?;
        let ledger = Self { conn };
        ledger.init_schema()?;
        Ok(ledger)
    }

    fn init_schema(&self) -> Result<()> {
        self.conn
            .execute_batch(
                r#"
                PRAGMA journal_mode = WAL;
                PRAGMA foreign_keys = ON;

                CREATE TABLE IF NOT EXISTS vocab_mastery (
                    term            TEXT PRIMARY KEY,
                    domain          TEXT NOT NULL,
                    stage           TEXT NOT NULL DEFAULT 'unseen'
                                    CHECK (stage IN ('unseen', 'introduced', 'adopted')),
                    mirror_count    INTEGER NOT NULL DEFAULT 0,
                    user_used_count INTEGER NOT NULL DEFAULT 0,
                    updated_at      INTEGER NOT NULL
                );

                CREATE TABLE IF NOT EXISTS personal_slang (
                    phrase          TEXT NOT NULL,
                    technical_spec  TEXT NOT NULL,
                    workspace_hash  TEXT NOT NULL DEFAULT '',
                    updated_at      INTEGER NOT NULL,
                    PRIMARY KEY (phrase, workspace_hash)
                );
                "#,
            )
            .context("failed to initialize VibeBridge SQLite schema")?;
        Ok(())
    }

    /// Idempotently seeds curriculum terms from active packs as `unseen` (never downgrading existing rows).
    pub fn seed_curriculum(&self, domain: &str, entries: &[VocabEntry]) -> Result<()> {
        let now = now_unix();
        let mut stmt = self.conn.prepare(
            "INSERT OR IGNORE INTO vocab_mastery (term, domain, stage, mirror_count, user_used_count, updated_at)
             VALUES (?1, ?2, 'unseen', 0, 0, ?3)",
        )?;
        for entry in entries {
            let term = normalize_term(&entry.term);
            if term.is_empty() {
                continue;
            }
            stmt.execute(params![term, domain, now])?;
        }
        Ok(())
    }

    /// Scans the raw user prompt BEFORE frontline transpilation. Any tracked term the user wrote
    /// or spoke naturally is incremented (`user_used_count += 1`) and immediately graduated to `adopted`.
    /// Returns the list of terms that transitioned into `adopted` on this turn.
    pub fn scan_and_promote_user_prompt(&self, raw_prompt: &str) -> Result<Vec<String>> {
        let trimmed = raw_prompt.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }

        let records = self.list_vocab()?;
        let now = now_unix();
        let mut newly_graduated = Vec::new();

        for rec in records {
            if contains_term_word_boundary(trimmed, &rec.term) {
                let next_stage = VocabStage::Adopted;
                self.conn.execute(
                    "UPDATE vocab_mastery
                     SET stage = ?1, user_used_count = user_used_count + 1, updated_at = ?2
                     WHERE term = ?3",
                    params![next_stage.as_str(), now, rec.term],
                )?;
                if rec.stage != VocabStage::Adopted {
                    newly_graduated.push(rec.term);
                }
            }
        }
        Ok(newly_graduated)
    }

    /// Records at most ONE surfaced vocabulary term from a Live Mirror turn (Rule of One):
    /// - `unseen -> introduced` on first mirror (`mirror_count = 1`)
    /// - `introduced -> adopted` organically once `mirror_count >= ORGANIC_GRADUATION_MIRROR_THRESHOLD`
    pub fn record_surfaced_term(
        &self,
        term: &str,
        default_domain: &str,
    ) -> Result<Option<VocabRecord>> {
        let norm = normalize_term(term);
        if norm.is_empty() {
            return Ok(None);
        }
        let now = now_unix();

        let existing: Option<(String, String, i64, i64)> = self
            .conn
            .query_row(
                "SELECT domain, stage, mirror_count, user_used_count FROM vocab_mastery WHERE term = ?1",
                params![norm],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;

        match existing {
            Some((domain, stage_str, mirror_count, user_used_count)) => {
                let new_mirror = mirror_count + 1;
                let prev_stage = VocabStage::parse(&stage_str);
                let next_stage = match prev_stage {
                    VocabStage::Adopted => VocabStage::Adopted,
                    VocabStage::Unseen | VocabStage::Introduced => {
                        if user_used_count >= 1 || new_mirror >= ORGANIC_GRADUATION_MIRROR_THRESHOLD
                        {
                            VocabStage::Adopted
                        } else {
                            VocabStage::Introduced
                        }
                    }
                };
                self.conn.execute(
                    "UPDATE vocab_mastery
                     SET stage = ?1, mirror_count = ?2, updated_at = ?3
                     WHERE term = ?4",
                    params![next_stage.as_str(), new_mirror, now, norm],
                )?;
                Ok(Some(VocabRecord {
                    term: norm,
                    domain,
                    stage: next_stage,
                    mirror_count: new_mirror,
                    user_used_count,
                    updated_at: now,
                }))
            }
            None => {
                let stage = VocabStage::Introduced;
                self.conn.execute(
                    "INSERT INTO vocab_mastery (term, domain, stage, mirror_count, user_used_count, updated_at)
                     VALUES (?1, ?2, ?3, 1, 0, ?4)",
                    params![norm, default_domain, stage.as_str(), now],
                )?;
                Ok(Some(VocabRecord {
                    term: norm,
                    domain: default_domain.to_string(),
                    stage,
                    mirror_count: 1,
                    user_used_count: 0,
                    updated_at: now,
                }))
            }
        }
    }

    /// Seeds active pack terms and produces `(active_vocab <= 25 unseen/introduced, adopted_vocab)`.
    pub fn build_vocab_context(
        &self,
        merged_pack: &MergedPack,
    ) -> Result<(Vec<ActiveVocabItem>, Vec<String>)> {
        let primary_domain = merged_pack
            .active_pack_names
            .first()
            .map(String::as_str)
            .unwrap_or("general");
        self.seed_curriculum(primary_domain, &merged_pack.vocab_curriculum)?;

        let all_records = self.list_vocab()?;
        let stage_map: HashMap<String, VocabStage> = all_records
            .iter()
            .map(|r| (r.term.clone(), r.stage))
            .collect();

        let mut introduced_items = Vec::new();
        let mut unseen_items = Vec::new();
        for entry in &merged_pack.vocab_curriculum {
            let key = normalize_term(&entry.term);
            match stage_map.get(&key).copied().unwrap_or(VocabStage::Unseen) {
                VocabStage::Adopted => {}
                VocabStage::Introduced => introduced_items.push(ActiveVocabItem {
                    entry: entry.clone(),
                    stage: "introduced".to_string(),
                }),
                VocabStage::Unseen => unseen_items.push(ActiveVocabItem {
                    entry: entry.clone(),
                    stage: "unseen".to_string(),
                }),
            }
        }

        // Prioritize already-introduced terms (so they reinforce and graduate), then unseen terms, capped at 25.
        let mut active = introduced_items;
        active.extend(unseen_items);
        active.truncate(MAX_ACTIVE_VOCAB_ITEMS);

        let adopted: Vec<String> = all_records
            .into_iter()
            .filter(|r| r.stage == VocabStage::Adopted)
            .map(|r| r.term)
            .collect();

        Ok((active, adopted))
    }

    /// Inserts or updates a personal slang entry (pass `None` for global across all projects,
    /// or `Some(hash)` for workspace-scoped slang).
    pub fn upsert_personal_slang(
        &self,
        phrase: &str,
        technical_spec: &str,
        workspace: Option<&str>,
    ) -> Result<()> {
        let clean_phrase = phrase.trim();
        let clean_spec = technical_spec.trim();
        anyhow::ensure!(!clean_phrase.is_empty(), "slang phrase cannot be empty");
        anyhow::ensure!(
            !clean_spec.is_empty(),
            "slang technical_spec cannot be empty"
        );

        let scope = workspace.unwrap_or("");
        let now = now_unix();
        self.conn.execute(
            "INSERT INTO personal_slang (phrase, technical_spec, workspace_hash, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(phrase, workspace_hash)
             DO UPDATE SET technical_spec = excluded.technical_spec, updated_at = excluded.updated_at",
            params![clean_phrase, clean_spec, scope, now],
        )?;
        Ok(())
    }

    /// Loads merged personal slang for `workspace` (global `''` first, then workspace-specific overrides).
    pub fn load_personal_slang(&self, workspace: &str) -> Result<BTreeMap<String, String>> {
        let mut out = BTreeMap::new();
        let mut stmt = self.conn.prepare(
            "SELECT phrase, technical_spec, workspace_hash
             FROM personal_slang
             WHERE workspace_hash = '' OR workspace_hash = ?1
             ORDER BY CASE WHEN workspace_hash = '' THEN 0 ELSE 1 END, phrase ASC",
        )?;
        let rows = stmt.query_map(params![workspace], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (phrase, spec) = row?;
            out.insert(phrase, spec);
        }
        Ok(out)
    }

    /// Lists all tracked vocabulary records ordered by stage (`adopted` -> `introduced` -> `unseen`) then term.
    pub fn list_vocab(&self) -> Result<Vec<VocabRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT term, domain, stage, mirror_count, user_used_count, updated_at
             FROM vocab_mastery
             ORDER BY
               CASE stage WHEN 'adopted' THEN 0 WHEN 'introduced' THEN 1 ELSE 2 END,
               term ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let stage_str: String = row.get(2)?;
            Ok(VocabRecord {
                term: row.get(0)?,
                domain: row.get(1)?,
                stage: VocabStage::parse(&stage_str),
                mirror_count: row.get(3)?,
                user_used_count: row.get(4)?,
                updated_at: row.get(5)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Returns summary statistics for `vibebridge vocab`.
    pub fn stats(&self) -> Result<MasteryStats> {
        let mut stats = MasteryStats::default();
        for rec in self.list_vocab()? {
            match rec.stage {
                VocabStage::Unseen => stats.unseen += 1,
                VocabStage::Introduced => stats.introduced += 1,
                VocabStage::Adopted => stats.adopted += 1,
            }
        }
        let slang_count: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM personal_slang", [], |r| r.get(0))?;
        stats.personal_slang_count = usize::try_from(slang_count).unwrap_or(0);
        Ok(stats)
    }
}

fn normalize_term(term: &str) -> String {
    term.trim().to_ascii_lowercase()
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(0))
        .unwrap_or(0)
}

/// Case-insensitive word-boundary match so `"hitstop"` matches `"add 65ms hitstop!"`
/// and `"coyote time"` matches `"tweak coyote time"`, without false-matching inside larger identifiers.
#[must_use]
pub fn contains_term_word_boundary(haystack: &str, needle: &str) -> bool {
    let hay = haystack.to_ascii_lowercase();
    let ned = needle.trim().to_ascii_lowercase();
    if ned.is_empty() || hay.len() < ned.len() {
        return false;
    }

    let hay_bytes = hay.as_bytes();
    let mut offset = 0;
    while let Some(pos) = hay[offset..].find(&ned) {
        let start = offset + pos;
        let end = start + ned.len();
        let left_ok = start == 0 || !is_word_byte(hay_bytes[start - 1]);
        let right_ok = end == hay_bytes.len() || !is_word_byte(hay_bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        offset = start + 1;
        while offset < hay.len() && !hay.is_char_boundary(offset) {
            offset += 1;
        }
    }
    false
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packs::{load_builtin_packs, resolve_packs};

    #[test]
    fn word_boundary_matcher_avoids_substring_false_positives() {
        assert!(contains_term_word_boundary(
            "can we add 120ms coyote time to jumps?",
            "coyote time"
        ));
        assert!(contains_term_word_boundary(
            "Bump HITSTOP slightly!",
            "hitstop"
        ));
        assert!(!contains_term_word_boundary(
            "plant jasmine flowers in the garden",
            "smin"
        ));
        assert!(!contains_term_word_boundary("my_hitstop_var", "hitstop"));
    }

    #[test]
    fn vocab_lifecycle_unseen_to_introduced_to_adopted_via_usage_and_organic_mirroring() {
        let ledger = Ledger::open_in_memory().unwrap();
        let builtins = load_builtin_packs().unwrap();
        let merged = resolve_packs(&builtins, &["gamedev".into()], None, &BTreeMap::new()).unwrap();

        let (active0, adopted0) = ledger.build_vocab_context(&merged).unwrap();
        assert!(!active0.is_empty());
        assert!(adopted0.is_empty());

        // Turn 1: Live Mirror surfaces "coyote time" -> transitions Unseen -> Introduced.
        let rec = ledger
            .record_surfaced_term("coyote time", "gamedev")
            .unwrap()
            .unwrap();
        assert_eq!(rec.stage, VocabStage::Introduced);
        assert_eq!(rec.mirror_count, 1);

        // Turn 2: User writes "bump coyote time to 150ms" -> immediately graduates to Adopted!
        let graduated = ledger
            .scan_and_promote_user_prompt("bump coyote time to 150ms please")
            .unwrap();
        assert_eq!(graduated, vec!["coyote time"]);

        let (active1, adopted1) = ledger.build_vocab_context(&merged).unwrap();
        assert!(adopted1.contains(&"coyote time".to_string()));
        assert!(
            !active1
                .iter()
                .any(|item| item.entry.term.eq_ignore_ascii_case("coyote time")),
            "adopted terms must disappear from active curriculum so scaffolding fades"
        );

        // Organic graduation: 4 mirrors of "hitstop" graduates without user typing it yet.
        for expected_count in 1..=3 {
            let r = ledger
                .record_surfaced_term("hitstop", "gamedev")
                .unwrap()
                .unwrap();
            assert_eq!(r.mirror_count, expected_count);
            assert_eq!(r.stage, VocabStage::Introduced);
        }
        let r4 = ledger
            .record_surfaced_term("hitstop", "gamedev")
            .unwrap()
            .unwrap();
        assert_eq!(r4.mirror_count, 4);
        assert_eq!(r4.stage, VocabStage::Adopted);
    }

    #[test]
    fn personal_slang_dedups_global_and_lets_workspace_override() {
        let ledger = Ledger::open_in_memory().unwrap();
        ledger
            .upsert_personal_slang("big boom", "Global 50ms hitstop", None)
            .unwrap();
        // Upserting global again MUST deduplicate (no duplicate rows because workspace_hash = '' not NULL).
        ledger
            .upsert_personal_slang("big boom", "Global 65ms hitstop", None)
            .unwrap();
        ledger
            .upsert_personal_slang(
                "big boom",
                "Workspace-specific 90ms hitstop",
                Some("ws-abc"),
            )
            .unwrap();
        ledger
            .upsert_personal_slang("retro crunch", "4x4 Bayer dithering", None)
            .unwrap();

        let ws_map = ledger.load_personal_slang("ws-abc").unwrap();
        assert_eq!(
            ws_map.get("big boom").map(String::as_str),
            Some("Workspace-specific 90ms hitstop")
        );
        assert_eq!(
            ws_map.get("retro crunch").map(String::as_str),
            Some("4x4 Bayer dithering")
        );

        let other_ws = ledger.load_personal_slang("ws-other").unwrap();
        assert_eq!(
            other_ws.get("big boom").map(String::as_str),
            Some("Global 65ms hitstop")
        );
        assert_eq!(ledger.stats().unwrap().personal_slang_count, 3);
    }
}
