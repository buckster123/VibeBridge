//! `.gitignore`-aware workspace scanner building a compact `<2 KB` stack, shader, and key-file cheat-sheet.

use anyhow::{Context, Result};
use ignore::WalkBuilder;
use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Hard byte ceiling for the rendered `<repo_radar>` XML snippet sent to the frontline transpiler.
pub const MAX_RADAR_BYTES: usize = 2048;

/// Maximum bytes read from any single manifest file during stack inspection.
const MAX_MANIFEST_READ_BYTES: u64 = 64 * 1024;

/// Maximum directory entries scanned to keep startup fast even in massive monorepos.
const MAX_SCANNED_FILES: usize = 4000;

/// Directories always excluded even if not listed in `.gitignore`.
const ALWAYS_SKIP_DIRS: &[&str] = &[
    ".git",
    ".vibe",
    "target",
    "node_modules",
    "dist",
    "build",
    ".next",
    "__pycache__",
    ".venv",
    "venv",
    ".godot",
    "Library",
];

/// Compact structural snapshot of a workspace produced by `scan_workspace`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoRadar {
    pub workspace_name: String,
    pub languages: Vec<String>,
    pub frameworks: Vec<String>,
    pub shader_dialects: Vec<String>,
    pub suggested_packs: Vec<String>,
    pub has_repo_pack: bool,
    pub key_files: Vec<String>,
    pub total_files_seen: usize,
}

impl RepoRadar {
    /// Human-readable one-line stack summary suitable for `init-pack` or prompts.
    #[must_use]
    pub fn stack_summary(&self) -> String {
        let mut parts = Vec::new();
        if !self.languages.is_empty() {
            parts.push(self.languages.join(", "));
        }
        if !self.frameworks.is_empty() {
            parts.push(self.frameworks.join(", "));
        }
        if !self.shader_dialects.is_empty() {
            parts.push(format!("shaders: {}", self.shader_dialects.join(", ")));
        }
        if parts.is_empty() {
            "Generic workspace (no manifest detected yet)".to_string()
        } else {
            parts.join(" · ")
        }
    }

    /// Renders a compact `<repo_radar>` block strictly guaranteed to be `<= MAX_RADAR_BYTES` UTF-8 bytes.
    #[must_use]
    pub fn render_xml(&self) -> String {
        let mut header = String::from("<repo_radar>\n");
        header.push_str(&format!("workspace: {}\n", self.workspace_name));
        header.push_str(&format!("stack: {}\n", self.stack_summary()));
        if !self.suggested_packs.is_empty() {
            header.push_str(&format!(
                "auto_packs: {}\n",
                self.suggested_packs.join(", ")
            ));
        }
        if self.has_repo_pack {
            header.push_str("repo_pack: .vibe/pack.toml\n");
        }
        header.push_str("key_files:\n");

        let footer = "</repo_radar>";
        // Reserve enough room for a truncation notice line plus the closing tag.
        let reserve = footer.len() + 40;

        if header.len() + footer.len() > MAX_RADAR_BYTES {
            let truncated = truncate_utf8(&header, MAX_RADAR_BYTES - footer.len() - 1);
            return format!("{truncated}\n{footer}");
        }

        let mut body = header;
        let mut included = 0usize;
        for file in &self.key_files {
            let line = format!("- {file}\n");
            let remaining_after = self.key_files.len().saturating_sub(included + 1);
            let limit = if remaining_after > 0 {
                MAX_RADAR_BYTES.saturating_sub(reserve)
            } else {
                MAX_RADAR_BYTES.saturating_sub(footer.len())
            };
            if body.len() + line.len() > limit {
                break;
            }
            body.push_str(&line);
            included += 1;
        }

        let omitted = self.total_files_seen.saturating_sub(included);
        if omitted > 0 {
            let note = format!("- … (+{omitted} more files)\n");
            if body.len() + note.len() + footer.len() <= MAX_RADAR_BYTES {
                body.push_str(&note);
            }
        }

        body.push_str(footer);
        debug_assert!(body.len() <= MAX_RADAR_BYTES);
        body
    }
}

/// Canonicalizes `path` and strips Windows' `\\?\` NT verbatim prefix so external tools
/// (especially Git for Windows `git.exe`) and human-readable paths work reliably on all OSes.
pub fn canonicalize_clean(path: &Path) -> std::io::Result<PathBuf> {
    let canon = path.canonicalize()?;
    Ok(strip_windows_verbatim_prefix(canon))
}

/// Strips Windows' `\\?\` / `\\?\UNC\` verbatim path prefix when present.
#[must_use]
pub fn strip_windows_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(s) = path.to_str() {
            if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
                return PathBuf::from(format!(r"\\{unc}"));
            }
            if let Some(rest) = s.strip_prefix(r"\\?\") {
                return PathBuf::from(rest);
            }
        }
    }
    path
}

/// Scans `workspace_root` respecting `.gitignore` and produces a compact `RepoRadar`.
pub fn scan_workspace(workspace_root: &Path) -> Result<RepoRadar> {
    let canonical_root = canonicalize_clean(workspace_root)
        .with_context(|| format!("failed to canonicalize workspace root {:?}", workspace_root))?;

    let workspace_name = canonical_root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("workspace")
        .to_string();

    let has_repo_pack = canonical_root.join(".vibe").join("pack.toml").is_file();

    let mut languages = BTreeSet::new();
    let mut frameworks = BTreeSet::new();
    let mut shaders = BTreeSet::new();
    let mut key_candidates: Vec<(u8, usize, String)> = Vec::new();
    let mut total_files_seen = 0usize;

    // Inspect well-known manifests directly at root (bounded read).
    inspect_root_manifests(&canonical_root, &mut languages, &mut frameworks);

    let walker = WalkBuilder::new(&canonical_root)
        .follow_links(false)
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .require_git(false)
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            if entry.file_type().is_some_and(|ft| ft.is_dir())
                && let Some(name) = entry.file_name().to_str()
                && ALWAYS_SKIP_DIRS.contains(&name)
            {
                return false;
            }
            true
        })
        .build();

    for entry_res in walker {
        if total_files_seen >= MAX_SCANNED_FILES {
            break;
        }
        let Ok(entry) = entry_res else {
            continue;
        };
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }

        let Ok(rel) = entry.path().strip_prefix(&canonical_root) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if rel_str.is_empty() || rel_str.starts_with(".git/") || rel_str.starts_with(".vibe/") {
            continue;
        }

        total_files_seen += 1;
        classify_file(&rel_str, &mut languages, &mut frameworks, &mut shaders);

        // Also inspect workspace-member Cargo.toml or nested package.json up to depth 3.
        let depth = rel.components().count();
        if depth <= 3 {
            if rel.file_name().and_then(|n| n.to_str()) == Some("Cargo.toml") {
                if let Some(txt) = read_bounded(entry.path()) {
                    detect_cargo_frameworks(&txt, &mut frameworks);
                }
            } else if rel.file_name().and_then(|n| n.to_str()) == Some("package.json")
                && let Some(txt) = read_bounded(entry.path())
            {
                detect_package_json_frameworks(&txt, &mut frameworks);
            }
        }

        if let Some(priority) = file_priority(&rel_str, depth) {
            key_candidates.push((priority, depth, rel_str));
        }
    }

    key_candidates.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let key_files: Vec<String> = key_candidates
        .into_iter()
        .take(40)
        .map(|(_, _, path)| path)
        .collect();

    let suggested_packs = suggest_packs(&languages, &frameworks, &shaders);

    Ok(RepoRadar {
        workspace_name,
        languages: languages.into_iter().collect(),
        frameworks: frameworks.into_iter().collect(),
        shader_dialects: shaders.into_iter().collect(),
        suggested_packs,
        has_repo_pack,
        key_files,
        total_files_seen,
    })
}

fn read_bounded(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut buf = String::new();
    file.take(MAX_MANIFEST_READ_BYTES)
        .read_to_string(&mut buf)
        .ok()?;
    Some(buf)
}

fn inspect_root_manifests(
    root: &Path,
    languages: &mut BTreeSet<String>,
    frameworks: &mut BTreeSet<String>,
) {
    if let Some(txt) = read_bounded(&root.join("Cargo.toml")) {
        languages.insert("Rust".into());
        detect_cargo_frameworks(&txt, frameworks);
    }
    if let Some(txt) = read_bounded(&root.join("package.json")) {
        languages.insert("JavaScript/TypeScript".into());
        detect_package_json_frameworks(&txt, frameworks);
    }
    if root.join("project.godot").is_file() {
        languages.insert("GDScript".into());
        frameworks.insert("Godot".into());
    }
    if let Some(txt) = read_bounded(&root.join("pyproject.toml"))
        .or_else(|| read_bounded(&root.join("requirements.txt")))
    {
        languages.insert("Python".into());
        let lower = txt.to_ascii_lowercase();
        for (needle, label) in [
            ("fastapi", "FastAPI"),
            ("django", "Django"),
            ("pygame", "Pygame"),
            ("flask", "Flask"),
        ] {
            if lower.contains(needle) {
                frameworks.insert(label.into());
            }
        }
    }
    if root.join("go.mod").is_file() {
        languages.insert("Go".into());
    }
    if root.join("default.project.json").is_file() {
        languages.insert("Luau".into());
        frameworks.insert("Roblox".into());
    }
    if root.join("Assets").is_dir() && root.join("ProjectSettings").is_dir() {
        languages.insert("C#".into());
        frameworks.insert("Unity".into());
    }
}

fn detect_cargo_frameworks(toml_text: &str, frameworks: &mut BTreeSet<String>) {
    let lower = toml_text.to_ascii_lowercase();
    for (needle, label) in [
        ("bevy", "Bevy"),
        ("wgpu", "wgpu"),
        ("macroquad", "Macroquad"),
        ("axum", "Axum"),
        ("actix-web", "Actix-Web"),
        ("slint", "Slint"),
        ("egui", "egui"),
        ("clap", "Clap CLI"),
        ("tokio", "Tokio"),
        ("agent-client-protocol", "ACP"),
    ] {
        if lower.contains(needle) {
            frameworks.insert(label.into());
        }
    }
}

fn detect_package_json_frameworks(json_text: &str, frameworks: &mut BTreeSet<String>) {
    let lower = json_text.to_ascii_lowercase();
    for (needle, label) in [
        ("\"next\"", "Next.js"),
        ("\"react\"", "React"),
        ("\"vue\"", "Vue"),
        ("\"svelte\"", "Svelte"),
        ("\"vite\"", "Vite"),
        ("\"tailwindcss\"", "Tailwind CSS"),
        ("\"three\"", "Three.js"),
        ("@react-three/fiber", "React Three Fiber"),
        ("\"pixi.js\"", "PixiJS"),
        ("\"phaser\"", "Phaser"),
        ("\"express\"", "Express"),
    ] {
        if lower.contains(needle) {
            frameworks.insert(label.into());
        }
    }
}

fn classify_file(
    rel: &str,
    languages: &mut BTreeSet<String>,
    frameworks: &mut BTreeSet<String>,
    shaders: &mut BTreeSet<String>,
) {
    let ext = Path::new(rel)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();

    match ext.as_str() {
        "rs" => {
            languages.insert("Rust".into());
        }
        "ts" | "tsx" => {
            languages.insert("TypeScript".into());
        }
        "js" | "jsx" => {
            languages.insert("JavaScript".into());
        }
        "py" => {
            languages.insert("Python".into());
        }
        "go" => {
            languages.insert("Go".into());
        }
        "gd" => {
            languages.insert("GDScript".into());
            frameworks.insert("Godot".into());
        }
        "cs" => {
            languages.insert("C#".into());
        }
        "luau" => {
            languages.insert("Luau".into());
            frameworks.insert("Roblox".into());
        }
        "uproject" => {
            frameworks.insert("Unreal Engine".into());
        }
        "wgsl" => {
            shaders.insert("WGSL".into());
        }
        "glsl" | "frag" | "vert" => {
            shaders.insert("GLSL".into());
        }
        "hlsl" => {
            shaders.insert("HLSL".into());
        }
        "gdshader" => {
            shaders.insert("Godot Shader".into());
            frameworks.insert("Godot".into());
        }
        _ => {}
    }
}

fn file_priority(rel: &str, depth: usize) -> Option<u8> {
    let ext = Path::new(rel)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();

    // Priority 0: shaders & top-level manifests
    if matches!(
        ext.as_str(),
        "wgsl" | "glsl" | "frag" | "vert" | "hlsl" | "gdshader"
    ) {
        return Some(0);
    }
    if depth == 1
        && matches!(
            rel,
            "Cargo.toml"
                | "package.json"
                | "project.godot"
                | "pyproject.toml"
                | "go.mod"
                | "default.project.json"
        )
    {
        return Some(0);
    }

    // Priority 1: entry points & primary source files
    if matches!(
        ext.as_str(),
        "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "gd" | "cs" | "luau" | "svelte" | "vue"
    ) {
        return Some(if depth <= 3 { 1 } else { 2 });
    }

    // Priority 3: web assets / configs
    if matches!(ext.as_str(), "html" | "css" | "toml") && depth <= 2 {
        return Some(3);
    }

    None
}

fn suggest_packs(
    languages: &BTreeSet<String>,
    frameworks: &BTreeSet<String>,
    shaders: &BTreeSet<String>,
) -> Vec<String> {
    let mut packs = BTreeSet::new();

    let is_game = frameworks.iter().any(|f| {
        matches!(
            f.as_str(),
            "Bevy"
                | "Godot"
                | "Unity"
                | "Unreal Engine"
                | "Macroquad"
                | "PixiJS"
                | "Phaser"
                | "Pygame"
                | "Roblox"
        )
    });
    if is_game {
        packs.insert("gamedev".to_string());
    }

    let is_web = frameworks.iter().any(|f| {
        matches!(
            f.as_str(),
            "React" | "Next.js" | "Vue" | "Svelte" | "Vite" | "Tailwind CSS" | "React Three Fiber"
        )
    });
    if is_web {
        packs.insert("web-vibe".to_string());
    }

    let has_shaders = !shaders.is_empty()
        || frameworks
            .iter()
            .any(|f| matches!(f.as_str(), "wgpu" | "Three.js" | "React Three Fiber"));
    if has_shaders {
        packs.insert("shaders-vfx".to_string());
    }

    let is_tools_backend = frameworks.iter().any(|f| {
        matches!(
            f.as_str(),
            "Axum" | "Actix-Web" | "Clap CLI" | "FastAPI" | "Django" | "Flask" | "Express" | "ACP"
        )
    }) || (!is_game
        && !is_web
        && languages
            .iter()
            .any(|l| matches!(l.as_str(), "Rust" | "Go" | "Python")));
    if is_tools_backend || packs.is_empty() {
        packs.insert("tools-backend".to_string());
    }

    packs.into_iter().collect()
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut idx = max_bytes;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    &s[..idx]
}

/// Ensures `candidate` resolves inside `workspace_root` (rejecting `..` traversal and symlink escapes).
pub fn confine_path(workspace_root: &Path, candidate: &Path) -> Result<PathBuf> {
    let canonical_root = canonicalize_clean(workspace_root)
        .with_context(|| format!("failed to canonicalize root {:?}", workspace_root))?;

    for comp in candidate.components() {
        if matches!(comp, std::path::Component::ParentDir) {
            anyhow::bail!("path {:?} escapes workspace via '..'", candidate);
        }
    }

    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        canonical_root.join(candidate)
    };

    // If the target exists, canonicalize it directly; otherwise canonicalize its nearest existing ancestor.
    if joined.exists() {
        let resolved = canonicalize_clean(&joined)
            .with_context(|| format!("failed to canonicalize {:?}", joined))?;
        anyhow::ensure!(
            resolved.starts_with(&canonical_root),
            "path {:?} resolves outside workspace {:?}",
            resolved,
            canonical_root
        );
        return Ok(resolved);
    }

    let mut ancestor = joined.as_path();
    let mut suffix = Vec::new();
    while !ancestor.exists() {
        let Some(name) = ancestor.file_name() else {
            anyhow::bail!("path {:?} has no existing ancestor", joined);
        };
        suffix.push(name.to_os_string());
        ancestor = ancestor
            .parent()
            .ok_or_else(|| anyhow::anyhow!("path {:?} has no parent", joined))?;
    }

    let mut resolved = canonicalize_clean(ancestor)
        .with_context(|| format!("failed to canonicalize ancestor {:?}", ancestor))?;
    anyhow::ensure!(
        resolved.starts_with(&canonical_root),
        "path {:?} resolves outside workspace {:?}",
        resolved,
        canonical_root
    );
    for part in suffix.into_iter().rev() {
        resolved.push(part);
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn detects_bevy_wgsl_and_respects_gitignore() {
        let tmp = TempDir::new().unwrap();
        fs::write(
            tmp.path().join("Cargo.toml"),
            "[package]\nname = \"neon\"\n[dependencies]\nbevy = \"0.15\"\n",
        )
        .unwrap();
        fs::write(tmp.path().join(".gitignore"), "ignored_dir/\n*.log\n").unwrap();
        fs::create_dir_all(tmp.path().join("src")).unwrap();
        fs::create_dir_all(tmp.path().join("assets/shaders")).unwrap();
        fs::create_dir_all(tmp.path().join("ignored_dir")).unwrap();
        fs::write(tmp.path().join("src/main.rs"), "fn main() {}").unwrap();
        fs::write(tmp.path().join("assets/shaders/water.wgsl"), "// wgsl").unwrap();
        fs::write(tmp.path().join("ignored_dir/secret.rs"), "fn nope() {}").unwrap();
        fs::write(tmp.path().join("debug.log"), "noise").unwrap();

        let radar = scan_workspace(tmp.path()).expect("scan succeeds");
        assert!(radar.languages.contains(&"Rust".to_string()));
        assert!(radar.frameworks.contains(&"Bevy".to_string()));
        assert!(radar.shader_dialects.contains(&"WGSL".to_string()));
        assert!(radar.suggested_packs.contains(&"gamedev".to_string()));
        assert!(radar.suggested_packs.contains(&"shaders-vfx".to_string()));
        assert!(!radar.suggested_packs.contains(&"rage-director".to_string()));
        assert!(
            radar
                .key_files
                .iter()
                .any(|f| f == "assets/shaders/water.wgsl")
        );
        assert!(
            !radar.key_files.iter().any(|f| f.contains("ignored_dir")),
            "gitignore must be respected: {:?}",
            radar.key_files
        );
    }

    #[test]
    fn render_xml_strictly_obeys_2kb_budget_on_huge_repos() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join("src/deep/module")).unwrap();
        for i in 0..120 {
            let name =
                format!("src/deep/module/very_long_subsystem_component_file_number_{i:03}.rs");
            fs::write(tmp.path().join(&name), "pub fn x() {}").unwrap();
        }

        let radar = scan_workspace(tmp.path()).expect("scan succeeds");
        let xml = radar.render_xml();
        assert!(
            xml.len() <= MAX_RADAR_BYTES,
            "expected <= {MAX_RADAR_BYTES} bytes, got {}",
            xml.len()
        );
        assert!(xml.starts_with("<repo_radar>\n"));
        assert!(xml.ends_with("</repo_radar>"));
        assert!(xml.contains("more files"));
    }

    #[test]
    fn confine_path_rejects_traversal() {
        let tmp = TempDir::new().unwrap();
        assert!(confine_path(tmp.path(), Path::new("../outside.txt")).is_err());
        let ok = confine_path(tmp.path(), Path::new(".vibe/pack.toml")).expect("valid child");
        assert!(ok.ends_with(".vibe/pack.toml"));
    }
}
