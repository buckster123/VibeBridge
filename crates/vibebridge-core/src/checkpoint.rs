//! Boomer-proof, non-destructive Shadow Git Checkpoint manager.
//!
//! Captures working-tree snapshots under private refs (`refs/vibebridge/checkpoints/<id>`)
//! using an isolated temporary `GIT_INDEX_FILE` for BOTH creation and restore so the user's
//! real `HEAD`, commit log, and staged `.git/index` hunks are NEVER altered.
//! Inside plain non-Git folders, transparently initializes a bare `.vibe/shadow.git` store.

use crate::radar::{canonicalize_clean, confine_path};
use anyhow::{Context, Result, bail};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const REF_PREFIX: &str = "refs/vibebridge/checkpoints";

/// Default maximum number of shadow checkpoints retained per workspace.
pub const DEFAULT_MAX_CHECKPOINTS: usize = 25;

static SNAPSHOT_SEQ: AtomicU64 = AtomicU64::new(0);

/// Metadata describing a captured VibeBridge shadow checkpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotMeta {
    pub id: String,
    pub commit_sha: String,
    pub reason: String,
}

/// Manages non-destructive shadow checkpoints for a single workspace.
#[derive(Debug, Clone)]
pub struct CheckpointManager {
    work_tree: PathBuf,
    /// `None` if `work_tree` is already inside a Git repository;
    /// `Some(<work_tree>/.vibe/shadow.git)` if VibeBridge created a bare shadow store.
    shadow_git_dir: Option<PathBuf>,
    max_retained: usize,
}

/// RAII guard guaranteeing temporary `GIT_INDEX_FILE`s are removed even on error/panic.
struct TempIndexGuard(PathBuf);

impl Drop for TempIndexGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl CheckpointManager {
    /// Initializes a checkpoint manager for `workspace_root`, using the existing Git repo
    /// if present or transparently creating `.vibe/shadow.git` in plain folders.
    pub fn init(workspace_root: impl Into<PathBuf>) -> Result<Self> {
        let raw_root = workspace_root.into();
        let work_tree = canonicalize_clean(&raw_root)
            .with_context(|| format!("workspace root {:?} does not exist", raw_root))?;

        let git_check = Command::new("git")
            .current_dir(&work_tree)
            .args(["rev-parse", "--is-inside-work-tree"])
            .output();

        let in_git = match git_check {
            Ok(out) => {
                out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == "true"
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                bail!("system `git` binary not found in PATH; shadow checkpoints require git");
            }
            Err(err) => return Err(err).context("failed to probe git repository state"),
        };

        if in_git {
            return Ok(Self {
                work_tree,
                shadow_git_dir: None,
                max_retained: DEFAULT_MAX_CHECKPOINTS,
            });
        }

        // Plain non-Git newcomer folder: initialize a hidden bare shadow repo in `.vibe/shadow.git`.
        let shadow_dir = confine_path(&work_tree, Path::new(".vibe/shadow.git"))?;
        if !shadow_dir.exists() {
            std::fs::create_dir_all(&shadow_dir)
                .with_context(|| format!("failed to create {:?}", shadow_dir))?;
            let out = Command::new("git")
                .args(["init", "--bare"])
                .arg(&shadow_dir)
                .output()
                .context("failed to run `git init --bare` for .vibe/shadow.git")?;
            if !out.status.success() {
                bail!(
                    "git init --bare failed for shadow checkpoint store: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            let exclude_path = shadow_dir.join("info").join("exclude");
            if let Some(parent) = exclude_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(
                &exclude_path,
                ".vibe/\ntarget/\nnode_modules/\ndist/\nbuild/\n.DS_Store\n",
            )
            .with_context(|| format!("failed to write {:?}", exclude_path))?;
        }

        Ok(Self {
            work_tree,
            shadow_git_dir: Some(shadow_dir),
            max_retained: DEFAULT_MAX_CHECKPOINTS,
        })
    }

    /// Overrides the bounded checkpoint retention count (minimum 1).
    #[must_use]
    pub fn with_max_retained(mut self, max_retained: usize) -> Self {
        self.max_retained = max_retained.max(1);
        self
    }

    /// Returns `true` when backed by a hidden `.vibe/shadow.git` bare store (non-Git folder).
    #[must_use]
    pub fn uses_shadow_repo(&self) -> bool {
        self.shadow_git_dir.is_some()
    }

    fn base_git(&self) -> Command {
        let mut cmd = Command::new("git");
        cmd.current_dir(&self.work_tree);
        // Preserve exact byte-for-byte file contents (prevent Windows `core.autocrlf=true`
        // from silently rewriting LF <-> CRLF during shadow snapshot or restore!).
        cmd.args(["-c", "core.autocrlf=false"]);
        if let Some(git_dir) = &self.shadow_git_dir {
            cmd.arg("--git-dir").arg(git_dir);
            cmd.arg("--work-tree").arg(&self.work_tree);
        }
        cmd
    }

    fn resolve_git_dir(&self) -> Result<PathBuf> {
        if let Some(dir) = &self.shadow_git_dir {
            return Ok(dir.clone());
        }
        let out = self
            .base_git()
            .args(["rev-parse", "--git-dir"])
            .output()
            .context("failed to locate .git directory")?;
        if !out.status.success() {
            bail!(
                "git rev-parse --git-dir failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let path = PathBuf::from(&raw);
        if path.is_absolute() {
            Ok(path)
        } else {
            Ok(self.work_tree.join(path))
        }
    }

    fn make_temp_index(&self, git_dir: &Path, seed_from_real: bool) -> TempIndexGuard {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let seq = SNAPSHOT_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let temp_index = git_dir.join(format!("vibebridge_tmp_index_{ts}_{pid}_{seq}"));
        if seed_from_real {
            let real_index = git_dir.join("index");
            if real_index.exists() {
                let _ = std::fs::copy(&real_index, &temp_index);
            }
        }
        TempIndexGuard(temp_index)
    }

    /// Captures the entire working tree (including untracked non-ignored files) without touching
    /// `HEAD`, branch commit logs, or the user's real staged `.git/index`.
    pub fn create_snapshot(&self, reason: &str) -> Result<SnapshotMeta> {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("system clock precedes UNIX_EPOCH")?
            .as_millis();
        let seq = SNAPSHOT_SEQ.fetch_add(1, Ordering::Relaxed);
        // Zero-padded timestamp + monotonic sequence guarantees deterministic LIFO refname sorting
        // even when multiple snapshots happen within the same second.
        let id = format!("turn-{ts:016}-{seq:06}");
        let clean_reason = reason
            .lines()
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("VibeBridge checkpoint");

        let git_dir = self.resolve_git_dir()?;
        let temp_index = self.make_temp_index(&git_dir, true);

        // 1. Stage working tree into isolated temp index only.
        let add = self
            .base_git()
            .env("GIT_INDEX_FILE", &temp_index.0)
            .args(["add", "-A"])
            .output()
            .context("failed to execute shadow `git add -A`")?;
        if !add.status.success() {
            bail!(
                "shadow git add failed: {}",
                String::from_utf8_lossy(&add.stderr).trim()
            );
        }

        // 2. Write tree object directly to git object database.
        let write_tree = self
            .base_git()
            .env("GIT_INDEX_FILE", &temp_index.0)
            .arg("write-tree")
            .output()
            .context("failed to execute `git write-tree`")?;
        if !write_tree.status.success() {
            bail!(
                "git write-tree failed: {}",
                String::from_utf8_lossy(&write_tree.stderr).trim()
            );
        }
        let tree_sha = String::from_utf8_lossy(&write_tree.stdout)
            .trim()
            .to_string();

        // 3. Wrap tree in an orphan shadow commit with explicit identity (works even without git config!).
        let commit_tree = self
            .base_git()
            .env("GIT_AUTHOR_NAME", "VibeBridge")
            .env("GIT_AUTHOR_EMAIL", "checkpoint@vibebridge.local")
            .env("GIT_COMMITTER_NAME", "VibeBridge")
            .env("GIT_COMMITTER_EMAIL", "checkpoint@vibebridge.local")
            .args(["commit-tree", &tree_sha, "-m", clean_reason])
            .output()
            .context("failed to execute `git commit-tree`")?;
        if !commit_tree.status.success() {
            bail!(
                "git commit-tree failed: {}",
                String::from_utf8_lossy(&commit_tree.stderr).trim()
            );
        }
        let commit_sha = String::from_utf8_lossy(&commit_tree.stdout)
            .trim()
            .to_string();

        // 4. Anchor under private ref namespace so git gc preserves it and branch logs stay clean.
        let ref_name = format!("{REF_PREFIX}/{id}");
        let update_ref = self
            .base_git()
            .args(["update-ref", &ref_name, &commit_sha])
            .output()
            .context("failed to execute `git update-ref`")?;
        if !update_ref.status.success() {
            bail!(
                "git update-ref failed: {}",
                String::from_utf8_lossy(&update_ref.stderr).trim()
            );
        }

        self.prune_excess_snapshots()?;

        Ok(SnapshotMeta {
            id,
            commit_sha,
            reason: clean_reason.to_string(),
        })
    }

    /// Lists available shadow checkpoints from newest to oldest.
    pub fn list_snapshots(&self) -> Result<Vec<SnapshotMeta>> {
        let out = self
            .base_git()
            .args([
                "for-each-ref",
                "--sort=-refname",
                "--format=%(refname)|%(objectname)|%(contents:subject)",
                REF_PREFIX,
            ])
            .output()
            .context("failed to list VibeBridge checkpoints")?;
        if !out.status.success() {
            bail!(
                "git for-each-ref failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }

        let mut snapshots = Vec::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut parts = trimmed.splitn(3, '|');
            let full_ref = parts.next().unwrap_or_default();
            let commit_sha = parts.next().unwrap_or_default().to_string();
            let reason = parts.next().unwrap_or_default().to_string();
            let id = full_ref
                .strip_prefix(&format!("{REF_PREFIX}/"))
                .unwrap_or(full_ref)
                .to_string();
            snapshots.push(SnapshotMeta {
                id,
                commit_sha,
                reason,
            });
        }
        Ok(snapshots)
    }

    /// Restores the most recent shadow snapshot, removes newly created files absent from the snapshot,
    /// preserves the user's real `HEAD` and `.git/index`, and pops the consumed checkpoint ref.
    pub fn restore_latest(&self) -> Result<Option<SnapshotMeta>> {
        let snapshots = self.list_snapshots()?;
        let Some(latest) = snapshots.into_iter().next() else {
            return Ok(None);
        };

        let git_dir = self.resolve_git_dir()?;
        let temp_index = self.make_temp_index(&git_dir, false);

        // 1. Delete files created after the snapshot that are not present in `latest.commit_sha`.
        self.remove_files_absent_from(&latest.commit_sha, &temp_index.0)?;

        // 2. Restore snapshot tree into the working directory via isolated GIT_INDEX_FILE so
        //    the user's real `.git/index` staged hunks remain untouched!
        let checkout = self
            .base_git()
            .env("GIT_INDEX_FILE", &temp_index.0)
            .args(["checkout", &latest.commit_sha, "--", "."])
            .output()
            .context("failed to execute shadow checkpoint checkout")?;
        if !checkout.status.success() {
            bail!(
                "checkpoint checkout failed: {}",
                String::from_utf8_lossy(&checkout.stderr).trim()
            );
        }

        // 3. Pop the consumed checkpoint ref so repeated `/undo` walks backward cleanly.
        let full_ref = format!("{REF_PREFIX}/{}", latest.id);
        let del = self
            .base_git()
            .args(["update-ref", "-d", &full_ref])
            .output()
            .context("failed to pop restored checkpoint ref")?;
        if !del.status.success() {
            tracing::warn!(
                ref_name = %full_ref,
                stderr = %String::from_utf8_lossy(&del.stderr).trim(),
                "failed to delete consumed checkpoint ref"
            );
        }

        Ok(Some(latest))
    }

    fn prune_excess_snapshots(&self) -> Result<()> {
        let snapshots = self.list_snapshots()?;
        if snapshots.len() <= self.max_retained {
            return Ok(());
        }
        for stale in snapshots.into_iter().skip(self.max_retained) {
            let full_ref = format!("{REF_PREFIX}/{}", stale.id);
            let _ = self
                .base_git()
                .args(["update-ref", "-d", &full_ref])
                .output();
        }
        Ok(())
    }

    fn remove_files_absent_from(&self, commit_sha: &str, temp_index: &Path) -> Result<()> {
        let snap_out = self
            .base_git()
            .args(["ls-tree", "-r", "--name-only", "-z", commit_sha])
            .output()
            .context("failed to read snapshot tree")?;
        if !snap_out.status.success() {
            bail!(
                "git ls-tree failed: {}",
                String::from_utf8_lossy(&snap_out.stderr).trim()
            );
        }
        let snap_files: HashSet<Vec<u8>> = snap_out
            .stdout
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_vec())
            .collect();

        // Query all non-ignored files currently in the work tree using an empty isolated temp index
        // (`--others --exclude-standard` lists every non-ignored file in work_tree without reading real `.git/index`).
        let cur_out = self
            .base_git()
            .env("GIT_INDEX_FILE", temp_index)
            .args(["ls-files", "--others", "--exclude-standard", "-z"])
            .output()
            .context("failed to list current workspace files")?;
        if !cur_out.status.success() {
            bail!(
                "git ls-files failed: {}",
                String::from_utf8_lossy(&cur_out.stderr).trim()
            );
        }

        for rel_bytes in cur_out.stdout.split(|&b| b == 0).filter(|s| !s.is_empty()) {
            if snap_files.contains(rel_bytes) {
                continue;
            }
            let Ok(rel_str) = std::str::from_utf8(rel_bytes) else {
                continue;
            };
            if rel_str == ".git"
                || rel_str.starts_with(".git/")
                || rel_str == ".vibe"
                || rel_str.starts_with(".vibe/")
            {
                continue;
            }
            let Ok(target) = confine_path(&self.work_tree, Path::new(rel_str)) else {
                continue;
            };
            if target.is_file() || target.is_symlink() {
                let _ = std::fs::remove_file(&target);
                self.prune_empty_parents(target.parent());
            }
        }
        Ok(())
    }

    fn prune_empty_parents(&self, mut dir: Option<&Path>) {
        while let Some(current) = dir {
            if current == self.work_tree || !current.starts_with(&self.work_tree) {
                break;
            }
            if current
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == ".git" || n == ".vibe")
            {
                break;
            }
            match std::fs::remove_dir(current) {
                Ok(()) => dir = current.parent(),
                Err(_) => break,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Tester")
            .env("GIT_AUTHOR_EMAIL", "tester@example.com")
            .env("GIT_COMMITTER_NAME", "Tester")
            .env("GIT_COMMITTER_EMAIL", "tester@example.com")
            .args(args)
            .output()
            .expect("git command runs");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn existing_git_repo_preserves_head_and_staged_index_across_snapshot_and_restore() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        run_git(root, &["init", "-b", "main"]);
        fs::write(root.join("app.rs"), "fn v1() {}\n").unwrap();
        fs::write(root.join("staged.rs"), "fn base() {}\n").unwrap();
        run_git(root, &["add", "-A"]);
        run_git(root, &["commit", "-m", "initial commit"]);

        let head_before = run_git(root, &["rev-parse", "HEAD"]);

        // User stages a careful hunk in staged.rs AND has unstaged working-tree edits in app.rs.
        fs::write(root.join("staged.rs"), "fn staged_by_user() {}\n").unwrap();
        run_git(root, &["add", "staged.rs"]);
        fs::write(root.join("app.rs"), "fn before_experiment() {}\n").unwrap();
        let staged_diff_before = run_git(root, &["diff", "--cached"]);

        // Capture VibeBridge shadow checkpoint.
        let mgr = CheckpointManager::init(root).expect("init in git repo");
        assert!(!mgr.uses_shadow_repo());
        let snap = mgr
            .create_snapshot("before wild shader experiment")
            .expect("snapshot succeeds");

        // HEAD, commit log, and real staged index must be 100% untouched.
        assert_eq!(run_git(root, &["rev-parse", "HEAD"]), head_before);
        assert_eq!(run_git(root, &["rev-list", "--count", "HEAD"]), "1");
        assert_eq!(run_git(root, &["diff", "--cached"]), staged_diff_before);

        // Simulate a garbanzo agent edit: corrupt app.rs, create hallucinated file in new subdir.
        fs::write(root.join("app.rs"), "fn garbanzo_mess() {}\n").unwrap();
        fs::create_dir_all(root.join("hallucinated/nested")).unwrap();
        fs::write(root.join("hallucinated/nested/slop.rs"), "// oops").unwrap();

        // Restore latest checkpoint!
        let restored = mgr
            .restore_latest()
            .expect("restore succeeds")
            .expect("checkpoint existed");
        assert_eq!(restored.id, snap.id);
        assert_eq!(
            fs::read_to_string(root.join("app.rs")).unwrap(),
            "fn before_experiment() {}\n"
        );
        assert!(
            !root.join("hallucinated/nested/slop.rs").exists(),
            "hallucinated file must be deleted on restore"
        );
        assert!(
            !root.join("hallucinated").exists(),
            "empty hallucinated directory should be cleaned up"
        );

        // Even AFTER restore, HEAD and real staged index are STILL 100% untouched!
        assert_eq!(run_git(root, &["rev-parse", "HEAD"]), head_before);
        assert_eq!(run_git(root, &["diff", "--cached"]), staged_diff_before);
        assert!(mgr.list_snapshots().unwrap().is_empty());
    }

    #[test]
    fn non_git_folder_uses_bare_shadow_repo_with_lifo_undo_and_retention() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        fs::write(root.join("game.txt"), "state 1").unwrap();

        let mgr = CheckpointManager::init(root)
            .expect("init in non-git folder")
            .with_max_retained(2);
        assert!(mgr.uses_shadow_repo());
        assert!(root.join(".vibe/shadow.git").is_dir());

        let s1 = mgr.create_snapshot("turn 1").unwrap();
        fs::write(root.join("game.txt"), "state 2").unwrap();
        let s2 = mgr.create_snapshot("turn 2").unwrap();
        fs::write(root.join("game.txt"), "state 3").unwrap();
        let s3 = mgr.create_snapshot("turn 3").unwrap();

        // Retention = 2 -> s1 pruned, s3 newest, s2 second.
        let list = mgr.list_snapshots().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, s3.id);
        assert_eq!(list[1].id, s2.id);
        assert_ne!(list[1].id, s1.id);

        // Corrupt state 3 -> undo pops s3 -> restores "state 3".
        fs::write(root.join("game.txt"), "garbanzo").unwrap();
        let r1 = mgr.restore_latest().unwrap().unwrap();
        assert_eq!(r1.reason, "turn 3");
        assert_eq!(
            fs::read_to_string(root.join("game.txt")).unwrap(),
            "state 3"
        );

        // Second undo pops s2 -> restores "state 2".
        let r2 = mgr.restore_latest().unwrap().unwrap();
        assert_eq!(r2.reason, "turn 2");
        assert_eq!(
            fs::read_to_string(root.join("game.txt")).unwrap(),
            "state 2"
        );

        // Third undo honestly reports None.
        assert!(mgr.restore_latest().unwrap().is_none());
    }
}
