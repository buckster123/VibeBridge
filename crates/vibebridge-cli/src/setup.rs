//! Boomer-proof onboarding engine (`vibebridge setup`), harness auto-detection (`agy` headline),
//! backed-up JSONC-safe Zed `agent_servers` wiring, and Linux `.desktop` app launcher installer.
//!
//! All pure path/JSONC/desktop-file transformations are unit-tested offline in temp dirs.

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use vibebridge_voice::audio::{AudioBackendKind, select_healthy_capture_device};
use vibebridge_voice::env::{VoiceKeyStore, save_env_key};
use vibebridge_voice::hardware::HardwareProfile;

/// A coding agent / ACP harness detected (or checked) on the user's machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedHarness {
    pub id: &'static str,
    pub display_name: &'static str,
    pub binary: &'static str,
    pub resolved_path: Option<PathBuf>,
    pub acp_args: Vec<String>,
    pub headline: bool,
    pub note: &'static str,
}

impl DetectedHarness {
    /// Returns true if the harness binary was found on `PATH`.
    #[must_use]
    pub const fn is_installed(&self) -> bool {
        self.resolved_path.is_some()
    }

    /// Full command vector (`[binary, acp_args...]`) passed after `--` to `vibebridge`.
    #[must_use]
    pub fn full_agent_cmd(&self) -> Vec<String> {
        let mut cmd = Vec::with_capacity(1 + self.acp_args.len());
        cmd.push(self.binary.to_string());
        cmd.extend(self.acp_args.iter().cloned());
        cmd
    }
}

/// Complete environment snapshot used by both the TUI `vibebridge setup` wizard and GUI Setup Drawer.
#[derive(Debug, Clone)]
pub struct SetupDiagnostics {
    pub harnesses: Vec<DetectedHarness>,
    pub zed_settings_path: Option<PathBuf>,
    pub zed_detected: bool,
    pub mic_health_summary: String,
    pub audio_transport: String,
    pub local_compute_verdict: String,
    pub recommended_lane_label: String,
    pub recommended_lane_ready: bool,
    pub has_gemini_key: bool,
    pub has_xai_key: bool,
    pub has_openai_key: bool,
    pub has_local_stt: bool,
    pub env_file_display: String,
}

impl SetupDiagnostics {
    /// Picks the highest-priority installed ACP harness (`agy` headline first!).
    #[must_use]
    pub fn primary_installed_harness(&self) -> Option<&DetectedHarness> {
        self.harnesses.iter().find(|h| h.is_installed())
    }

    /// Builds the recommended copy-paste launch command tailored to this machine.
    #[must_use]
    pub fn recommended_launch_command(&self) -> String {
        let agent_part = self
            .primary_installed_harness()
            .map(|h| h.full_agent_cmd().join(" "))
            .unwrap_or_else(|| "agy acp --disable-telemetry".to_string());
        format!("vibebridge voice start --overlay -- {agent_part}")
    }
}

/// Scans `PATH` cleanly without spawning external `which` subprocesses.
#[must_use]
pub fn find_binary_in_path(binary: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            let exe = dir.join(format!("{binary}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    None
}

struct HarnessSpec {
    id: &'static str,
    display_name: &'static str,
    binary: &'static str,
    args: &'static [&'static str],
    headline: bool,
    note: &'static str,
}

/// Detects installed ACP coding harnesses (`agy` headline first, then sibling agents).
#[must_use]
pub fn detect_harnesses() -> Vec<DetectedHarness> {
    const SPECS: &[HarnessSpec] = &[
        HarnessSpec {
            id: "agy",
            display_name: "Antigravity CLI (AGY)",
            binary: "agy",
            args: &["acp", "--disable-telemetry"],
            headline: true,
            note: "Headline integration — zero API keys needed for ACP prompt transpiling!",
        },
        HarnessSpec {
            id: "claude",
            display_name: "Claude Code",
            binary: "claude",
            args: &["acp"],
            headline: false,
            note: "Anthropic Claude Code harness",
        },
        HarnessSpec {
            id: "gemini",
            display_name: "Gemini CLI",
            binary: "gemini",
            args: &["--experimental-acp"],
            headline: false,
            note: "Google Gemini CLI harness",
        },
        HarnessSpec {
            id: "codex",
            display_name: "OpenAI Codex CLI",
            binary: "codex",
            args: &["acp"],
            headline: false,
            note: "OpenAI Codex harness",
        },
        HarnessSpec {
            id: "goose",
            display_name: "Goose",
            binary: "goose",
            args: &["acp"],
            headline: false,
            note: "Block Goose ACP coding agent",
        },
    ];

    SPECS
        .iter()
        .map(|spec| DetectedHarness {
            id: spec.id,
            display_name: spec.display_name,
            binary: spec.binary,
            resolved_path: find_binary_in_path(spec.binary),
            acp_args: spec.args.iter().map(|s| (*s).to_string()).collect(),
            headline: spec.headline,
            note: spec.note,
        })
        .collect()
}

/// Resolves the canonical Zed `settings.json` location (`${XDG_CONFIG_HOME:-$HOME/.config}/zed/settings.json`).
#[must_use]
pub fn default_zed_settings_path() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.trim().is_empty()
    {
        return Some(PathBuf::from(xdg).join("zed").join("settings.json"));
    }
    std::env::var("HOME")
        .ok()
        .filter(|h| !h.trim().is_empty())
        .map(|h| {
            PathBuf::from(h)
                .join(".config")
                .join("zed")
                .join("settings.json")
        })
}

/// Resolves the XDG user applications folder (`~/.local/share/applications`) for `.desktop` launchers.
#[must_use]
pub fn default_linux_applications_dir() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
        && !xdg.trim().is_empty()
    {
        return Some(PathBuf::from(xdg).join("applications"));
    }
    std::env::var("HOME")
        .ok()
        .filter(|h| !h.trim().is_empty())
        .map(|h| {
            PathBuf::from(h)
                .join(".local")
                .join("share")
                .join("applications")
        })
}

/// Probes harnesses, Zed, hardware compute, keys, and live PipeWire mic health.
pub async fn collect_setup_diagnostics(config_dir: Option<&Path>) -> Result<SetupDiagnostics> {
    collect_setup_diagnostics_inner(config_dir, true, None).await
}

/// Probes setup diagnostics with explicit control over live mic probing (avoids double-opening
/// PipeWire when a live `MicCaptureStream` is already active or `--no-audio` is requested).
pub async fn collect_setup_diagnostics_inner(
    config_dir: Option<&Path>,
    probe_live_mic: bool,
    mic_summary_override: Option<String>,
) -> Result<SetupDiagnostics> {
    let harnesses = detect_harnesses();
    let zed_settings_path = default_zed_settings_path();
    let zed_detected = find_binary_in_path("zed").is_some()
        || find_binary_in_path("zeditor").is_some()
        || zed_settings_path
            .as_ref()
            .is_some_and(|p| p.parent().is_some_and(Path::is_dir));

    let profile = HardwareProfile::probe();
    let keys = VoiceKeyStore::load(config_dir)?;
    let rec = profile.recommend(&keys);

    let mic_health_summary = if let Some(summary) = mic_summary_override {
        summary
    } else if !probe_live_mic {
        match AudioBackendKind::detect() {
            Ok(AudioBackendKind::PipeWire) => "PipeWire detected (audio preview disabled)".into(),
            Ok(AudioBackendKind::Alsa) => "ALSA detected (audio preview disabled)".into(),
            Err(_) => "Missing PipeWire/ALSA CLI (install `pipewire-utils` or `alsa-utils`)".into(),
        }
    } else {
        match AudioBackendKind::detect() {
            Ok(AudioBackendKind::PipeWire) => {
                let sel = select_healthy_capture_device(AudioBackendKind::PipeWire, None).await;
                sel.notice
                    .unwrap_or_else(|| "Default PipeWire mic healthy".to_string())
            }
            Ok(AudioBackendKind::Alsa) => "ALSA audio available (arecord / aplay)".to_string(),
            Err(_) => {
                "Missing PipeWire/ALSA CLI (install `pipewire-utils` or `alsa-utils`)".to_string()
            }
        }
    };

    Ok(SetupDiagnostics {
        harnesses,
        zed_settings_path,
        zed_detected,
        mic_health_summary,
        audio_transport: profile
            .audio
            .preferred_transport()
            .unwrap_or("MISSING (install pipewire-utils)")
            .to_string(),
        local_compute_verdict: rec.local_compute_verdict,
        recommended_lane_label: rec.primary.label().to_string(),
        recommended_lane_ready: rec.ready_now,
        has_gemini_key: keys.gemini_api_key.is_some(),
        has_xai_key: keys.xai_api_key.is_some(),
        has_openai_key: keys.openai_api_key.is_some(),
        has_local_stt: profile.sidecars.has_local_stt() || keys.local_stt_url.is_some(),
        env_file_display: keys
            .env_file_path
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "~/.config/vibebridge/env".into()),
    })
}

/// Outcome returned after wiring VibeBridge into Zed's `settings.json`.
#[derive(Debug, Clone)]
pub struct ZedWireOutcome {
    pub settings_path: PathBuf,
    pub backup_path: Option<PathBuf>,
    pub server_name: String,
}

/// Strips `//` line comments, `/* ... */` block comments, and trailing commas from JSONC
/// (as used by Zed's `settings.json`) while strictly preserving string literals.
#[must_use]
pub fn clean_jsonc_to_json(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut no_comments = String::with_capacity(raw.len());
    let mut i = 0;
    let mut in_string = false;
    let mut escaped = false;

    while i < bytes.len() {
        let ch = bytes[i] as char;
        if in_string {
            no_comments.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if ch == '"' {
            in_string = true;
            no_comments.push(ch);
            i += 1;
            continue;
        }
        if ch == '/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if ch == '/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        no_comments.push(ch);
        i += 1;
    }

    // Second pass: drop trailing commas before `}` or `]` outside strings.
    let chars: Vec<char> = no_comments.chars().collect();
    let mut out = String::with_capacity(no_comments.len());
    let mut idx = 0;
    in_string = false;
    escaped = false;
    while idx < chars.len() {
        let c = chars[idx];
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            idx += 1;
            continue;
        }
        if c == '"' {
            in_string = true;
            out.push(c);
            idx += 1;
            continue;
        }
        if c == ',' {
            let mut look = idx + 1;
            while look < chars.len() && chars[look].is_whitespace() {
                look += 1;
            }
            if look < chars.len() && (chars[look] == '}' || chars[look] == ']') {
                idx += 1;
                continue;
            }
        }
        out.push(c);
        idx += 1;
    }
    out
}

/// Safely registers VibeBridge in Zed's `settings.json` (`agent_servers`), creating a
/// `.vibebridge.bak` backup of any existing file and writing atomically.
pub fn wire_zed_agent_server(
    settings_path: &Path,
    vibebridge_bin: &Path,
    server_name: &str,
    agent_cmd: &[String],
) -> Result<ZedWireOutcome> {
    if let Some(parent) = settings_path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create Zed config dir {}", parent.display()))?;
    }

    let (mut root_obj, backup_path) = if settings_path.is_file() {
        let raw = std::fs::read_to_string(settings_path)
            .with_context(|| format!("failed to read {}", settings_path.display()))?;
        let backup = settings_path.with_extension("json.vibebridge.bak");
        std::fs::write(&backup, &raw)
            .with_context(|| format!("failed to create backup {}", backup.display()))?;

        let cleaned = clean_jsonc_to_json(&raw);
        let parsed: Value = if cleaned.trim().is_empty() {
            Value::Object(Map::new())
        } else {
            serde_json::from_str(&cleaned).with_context(|| {
                format!(
                    "could not parse {} as JSON/JSONC — backup saved at {}",
                    settings_path.display(),
                    backup.display()
                )
            })?
        };
        let obj = parsed
            .as_object()
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Zed settings root must be a JSON object"))?;
        (obj, Some(backup))
    } else {
        (Map::new(), None)
    };

    let mut args = vec!["wrap".to_string(), "--".to_string()];
    args.extend(agent_cmd.iter().cloned());

    let entry = json!({
        "command": vibebridge_bin.display().to_string(),
        "args": args,
    });

    let servers = root_obj
        .entry("agent_servers")
        .or_insert_with(|| Value::Object(Map::new()));
    let servers_map = servers
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("`agent_servers` in Zed settings is not a JSON object"))?;
    servers_map.insert(server_name.to_string(), entry);

    let serialized = serde_json::to_string_pretty(&Value::Object(root_obj))?;
    let tmp = settings_path.with_extension("json.vibebridge.tmp");
    std::fs::write(&tmp, format!("{serialized}\n"))?;
    std::fs::rename(&tmp, settings_path)
        .with_context(|| format!("failed to replace {}", settings_path.display()))?;

    Ok(ZedWireOutcome {
        settings_path: settings_path.to_path_buf(),
        backup_path,
        server_name: server_name.to_string(),
    })
}

/// Writes an XDG Linux `.desktop` launcher (`vibebridge.desktop`) so Ubuntu/GNOME/KDE users
/// can click **VibeBridge Voice** directly from their app grid!
pub fn install_linux_desktop_entry(
    apps_dir: &Path,
    vibebridge_bin: &Path,
    agent_cmd: Option<&[String]>,
) -> Result<PathBuf> {
    std::fs::create_dir_all(apps_dir)
        .with_context(|| format!("failed to create applications dir {}", apps_dir.display()))?;

    let bin_quoted = quote_desktop_arg(&vibebridge_bin.display().to_string());
    let exec_line = match agent_cmd {
        Some(cmd) if !cmd.is_empty() => {
            let quoted_agent: Vec<String> = cmd.iter().map(|a| quote_desktop_arg(a)).collect();
            format!(
                "{bin_quoted} --pack rage-director voice start --overlay -- {}",
                quoted_agent.join(" ")
            )
        }
        _ => format!("{bin_quoted} overlay"),
    };

    let desktop_contents = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Version=1.0\n\
         Name=VibeBridge Voice\n\
         GenericName=AI Coding Voice Companion\n\
         Comment=Floating audio-reactive voice transpiler & Boomer Control HUD for coding agents\n\
         Exec={exec_line}\n\
         Icon=audio-input-microphone\n\
         Terminal=false\n\
         Categories=Development;AudioVideo;Utility;\n\
         Keywords=ai;voice;acp;vibebridge;antigravity;agy;\n"
    );

    let dest = apps_dir.join("vibebridge.desktop");
    let tmp = apps_dir.join("vibebridge.desktop.tmp");
    std::fs::write(&tmp, desktop_contents)?;
    std::fs::rename(&tmp, &dest)?;
    Ok(dest)
}

fn quote_desktop_arg(arg: &str) -> String {
    if arg.chars().any(|c| c.is_whitespace() || c == '"') {
        format!("\"{}\"", arg.replace('"', "\\\""))
    } else {
        arg.to_string()
    }
}

/// Resolves the best path to the current `vibebridge` binary for desktop/Zed configs.
#[must_use]
pub fn current_vibebridge_bin_path() -> PathBuf {
    if let Some(on_path) = find_binary_in_path("vibebridge") {
        return on_path;
    }
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("vibebridge"))
}

/// Options controlling `vibebridge setup` CLI execution.
#[derive(Debug, Clone)]
pub struct SetupCliOptions {
    pub config_dir: Option<PathBuf>,
    pub check_only: bool,
    pub wire_zed: bool,
    pub install_desktop: bool,
}

/// Runs the interactive (or `--check`) TUI boomer-proof setup wizard.
pub async fn run_setup_wizard(opts: SetupCliOptions) -> Result<()> {
    let diag = collect_setup_diagnostics(opts.config_dir.as_deref()).await?;
    let bin_path = current_vibebridge_bin_path();

    println!("╔══════════════════════════════════════════════════════════════════════╗");
    println!("║  🪞 VibeBridge Setup — Boomer-Proof Onboarding Wizard                ║");
    println!("╚══════════════════════════════════════════════════════════════════════╝");
    println!();

    // 1. Coding Agent / Harness detection (AGY Headline)
    println!("1) Coding Agents & Harnesses:");
    for h in &diag.harnesses {
        let badge = if h.is_installed() { "✅" } else { "  " };
        let star = if h.headline { " [Headline]" } else { "" };
        let path_str = h
            .resolved_path
            .as_ref()
            .map(|p| format!(" ({})", p.display()))
            .unwrap_or_else(|| " (not found)".into());
        println!("  {badge} {}{star}{path_str}", h.display_name);
    }
    if let Some(primary) = diag.primary_installed_harness() {
        println!(
            "  -> Ready to wrap: `{}` — {}",
            primary.full_agent_cmd().join(" "),
            primary.note
        );
    } else {
        println!("  -> No ACP coding harness found on PATH yet.");
        println!(
            "     Install Antigravity CLI (`agy`) or Claude Code / Gemini CLI, then re-run `vibebridge setup`."
        );
    }
    if diag.zed_detected {
        println!(
            "  ✅ Zed editor detected ({})",
            diag.zed_settings_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        );
    }
    println!();

    // 2. Hardware & Mic Doctor
    println!("2) Hardware & Microphone Health:");
    println!("  Audio I/O : {}", diag.audio_transport);
    println!("  Mic Probe : {}", diag.mic_health_summary);
    println!("  Compute   : {}", diag.local_compute_verdict);
    println!(
        "  Voice Keys: Gemini={} | xAI={} | OpenAI={} | Local STT={}",
        yes_no(diag.has_gemini_key),
        yes_no(diag.has_xai_key),
        yes_no(diag.has_openai_key),
        yes_no(diag.has_local_stt),
    );
    println!(
        "  Best Lane : {} ({})",
        diag.recommended_lane_label,
        if diag.recommended_lane_ready {
            "READY NOW"
        } else {
            "NEEDS KEY OR LOCAL STT"
        }
    );
    println!();

    // Handle explicit non-interactive flags right away.
    let agent_cmd = diag
        .primary_installed_harness()
        .map(DetectedHarness::full_agent_cmd)
        .unwrap_or_else(|| vec!["agy".into(), "acp".into(), "--disable-telemetry".into()]);

    if opts.wire_zed {
        let Some(ref zed_path) = diag.zed_settings_path else {
            bail!("could not resolve Zed settings path (set HOME or XDG_CONFIG_HOME)");
        };
        let label = match diag.primary_installed_harness() {
            Some(h) => format!("VibeBridge ({})", h.display_name),
            None => "VibeBridge (Antigravity)".into(),
        };
        let out = wire_zed_agent_server(zed_path, &bin_path, &label, &agent_cmd)?;
        println!(
            "  ✅ Wired \"{}\" into {}",
            out.server_name,
            out.settings_path.display()
        );
        if let Some(bak) = out.backup_path {
            println!("     (backup saved to {})", bak.display());
        }
    }

    if opts.install_desktop {
        let Some(apps_dir) = default_linux_applications_dir() else {
            bail!("could not resolve ~/.local/share/applications");
        };
        let desktop = install_linux_desktop_entry(&apps_dir, &bin_path, Some(&agent_cmd))?;
        println!("  ✅ Installed desktop launcher: {}", desktop.display());
    }

    if opts.check_only || opts.wire_zed || opts.install_desktop {
        println!();
        println!("Next Step (copy-paste to launch floating WGSL orb + voice):");
        println!("  {}", diag.recommended_launch_command());
        println!("Or open the visual Boomer Setup GUI anytime:");
        println!("  vibebridge setup --gui");
        return Ok(());
    }

    // 3. Interactive Boomer-Friendly Voice Key Prompt
    println!("3) Voice Setup (choose one, or press Enter to keep current settings):");
    println!("  [1] Google Gemini Live — Recommended default (https://aistudio.google.com/apikey)");
    println!("  [2] xAI Grok Voice Realtime (https://console.x.ai)");
    println!("  [3] OpenAI Realtime Voice (https://platform.openai.com/api-keys)");
    println!("  [4] Keep current / Free Local Voice or Text-only ACP");
    eprint!("Select [1-4] (default 4): ");
    let _ = std::io::stderr().flush();
    let mut choice = String::new();
    std::io::stdin().read_line(&mut choice)?;
    match choice.trim() {
        "1" => prompt_secret_to_env(
            opts.config_dir.as_deref(),
            "GEMINI_API_KEY",
            "Google AI Studio API Key",
        )?,
        "2" => prompt_secret_to_env(
            opts.config_dir.as_deref(),
            "XAI_API_KEY",
            "xAI Console API Key",
        )?,
        "3" => prompt_secret_to_env(
            opts.config_dir.as_deref(),
            "OPENAI_API_KEY",
            "OpenAI API Key",
        )?,
        _ => println!("  -> Keeping current voice key configuration."),
    }
    println!();

    // 4. Optional Zed + Desktop Launcher one-click prompts
    if diag.zed_detected
        && let Some(ref zed_path) = diag.zed_settings_path
    {
        eprint!(
            "4a) Wire VibeBridge into Zed ({})? [y/N]: ",
            zed_path.display()
        );
        let _ = std::io::stderr().flush();
        let mut ans = String::new();
        std::io::stdin().read_line(&mut ans)?;
        if matches!(ans.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            let label = match diag.primary_installed_harness() {
                Some(h) => format!("VibeBridge ({})", h.display_name),
                None => "VibeBridge (Antigravity)".into(),
            };
            let out = wire_zed_agent_server(zed_path, &bin_path, &label, &agent_cmd)?;
            println!(
                "  ✅ Wired \"{}\" into {} (backup saved alongside).",
                out.server_name,
                out.settings_path.display()
            );
        }
    }

    if let Some(apps_dir) = default_linux_applications_dir() {
        eprint!("4b) Add clickable 'VibeBridge Voice' icon to your Linux app menu? [y/N]: ");
        let _ = std::io::stderr().flush();
        let mut ans = String::new();
        std::io::stdin().read_line(&mut ans)?;
        if matches!(ans.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            let desktop = install_linux_desktop_entry(&apps_dir, &bin_path, Some(&agent_cmd))?;
            println!("  ✅ Installed desktop launcher: {}", desktop.display());
        }
    }

    println!();
    println!("🎉 All set! Launch VibeBridge with your floating WGSL shader orb:");
    println!("  {}", diag.recommended_launch_command());
    println!();
    println!("Text-only ACP wrap (zero voice/API keys):");
    println!("  vibebridge wrap -- {}", agent_cmd.join(" "));
    println!("Visual GUI setup & orb preview anytime:");
    println!("  vibebridge setup --gui");
    Ok(())
}

fn prompt_secret_to_env(config_dir: Option<&Path>, env_key: &str, label: &str) -> Result<()> {
    eprint!("Paste {label} (input hidden, Enter to skip): ");
    let _ = std::io::stderr().flush();
    let _guard = EchoSuppressGuard::new();
    let mut raw = String::new();
    std::io::stdin().read_line(&mut raw)?;
    drop(_guard);
    eprintln!();

    let val = raw.trim();
    if val.is_empty() {
        println!("  -> Skipped {env_key}.");
        return Ok(());
    }
    let path = save_env_key(config_dir, env_key, val)?;
    println!(
        "  ✅ Saved {env_key} (len={}) to {} (chmod 0600).",
        val.len(),
        path.display()
    );
    Ok(())
}

struct EchoSuppressGuard {
    restore: bool,
}

impl EchoSuppressGuard {
    fn new() -> Self {
        #[cfg(unix)]
        {
            use std::io::IsTerminal;
            if std::io::stdin().is_terminal() {
                let ok = std::process::Command::new("stty")
                    .arg("-echo")
                    .status()
                    .is_ok_and(|s| s.success());
                return Self { restore: ok };
            }
        }
        Self { restore: false }
    }
}

impl Drop for EchoSuppressGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        if self.restore {
            let _ = std::process::Command::new("stty").arg("echo").status();
        }
    }
}

fn yes_no(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn clean_jsonc_strips_comments_and_trailing_commas_preserving_urls() {
        let raw = r#"{
            // Zed user comment
            "theme": "One Dark",
            "docs_url": "https://aistudio.google.com/apikey", /* inline note */
            "agent_servers": {
                "existing": { "command": "foo", },
            },
        }"#;
        let cleaned = clean_jsonc_to_json(raw);
        let parsed: Value = serde_json::from_str(&cleaned).unwrap();
        assert_eq!(parsed["theme"], "One Dark");
        assert_eq!(parsed["docs_url"], "https://aistudio.google.com/apikey");
        assert_eq!(parsed["agent_servers"]["existing"]["command"], "foo");
    }

    #[test]
    fn wire_zed_preserves_existing_settings_and_creates_backup() {
        let dir = TempDir::new().unwrap();
        let settings = dir.path().join("settings.json");
        std::fs::write(
            &settings,
            "{\n  // keep my theme\n  \"theme\": \"Ayu Dark\",\n  \"agent_servers\": { \"Other\": { \"command\": \"other\", }, },\n}\n",
        )
        .unwrap();

        let outcome = wire_zed_agent_server(
            &settings,
            Path::new("/home/user/.local/bin/vibebridge"),
            "VibeBridge (Antigravity CLI (AGY))",
            &["agy".into(), "acp".into(), "--disable-telemetry".into()],
        )
        .unwrap();

        assert!(outcome.backup_path.as_ref().is_some_and(|p| p.is_file()));
        let updated: Value =
            serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
        assert_eq!(updated["theme"], "Ayu Dark");
        assert_eq!(updated["agent_servers"]["Other"]["command"], "other");
        let vb = &updated["agent_servers"]["VibeBridge (Antigravity CLI (AGY))"];
        assert_eq!(vb["command"], "/home/user/.local/bin/vibebridge");
        assert_eq!(
            vb["args"],
            json!(["wrap", "--", "agy", "acp", "--disable-telemetry"])
        );
    }

    #[test]
    fn desktop_entry_writes_valid_xdg_launcher() {
        let dir = TempDir::new().unwrap();
        let path = install_linux_desktop_entry(
            dir.path(),
            Path::new("/home/user/.local/bin/vibebridge"),
            Some(&["agy".into(), "acp".into(), "--disable-telemetry".into()]),
        )
        .unwrap();
        assert_eq!(path.file_name().unwrap(), "vibebridge.desktop");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("[Desktop Entry]"));
        assert!(text.contains("Name=VibeBridge Voice"));
        assert!(text.contains("voice start --overlay -- agy acp --disable-telemetry"));
    }

    #[test]
    fn detect_harnesses_places_agy_headline_first() {
        let harnesses = detect_harnesses();
        assert!(!harnesses.is_empty());
        assert_eq!(harnesses[0].id, "agy");
        assert!(harnesses[0].headline);
    }
}
