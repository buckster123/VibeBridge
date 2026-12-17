//! VibeBridge CLI entrypoint — single binary supporting `wrap`, `proxy`, `dry-run`, `init-pack`, `radar`, `checkpoint`, `vocab`, and `list-packs`.

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing_subscriber::EnvFilter;
use vibebridge_cli::proxy::{VibeBridgeProxyConfig, run_proxy, run_wrap};
use vibebridge_cli::setup::{SetupCliOptions, run_setup_wizard};
use vibebridge_cli::voice_session::{
    VoiceOverlayBinding, VoiceStartOptions, run_overlay_mic_preview, run_voice_start,
    run_voice_start_with_overlay,
};
use vibebridge_core::checkpoint::CheckpointManager;
use vibebridge_core::config::{CheckpointPolicy, ProviderKind, ProxyMode, TranspilerConfig};
use vibebridge_core::ledger::{Ledger, workspace_hash};
use vibebridge_core::packs::{init_repo_pack, load_builtin_packs, load_repo_pack, resolve_packs};
use vibebridge_core::radar::scan_workspace;
use vibebridge_core::transpiler::{
    ActiveVocabItem, TranspileDecision, TranspileInput, build_external_backend,
    render_worker_markdown,
};
use vibebridge_overlay::{OverlayAction, OverlayLaunchConfig, OverlaySnapshot, run_overlay_native};
use vibebridge_voice::audio::{
    AudioBackendKind, list_audio_devices_report, select_healthy_capture_device,
};
use vibebridge_voice::denoise::DEFAULT_VAD_PROB_THRESHOLD;
use vibebridge_voice::duplex::{DEFAULT_GRACE_WINDOW_MS, DEFAULT_SILENCE_TAIL_MS};
use vibebridge_voice::env::{
    VoiceBackendKind, VoiceKeyStore, newcomer_onboarding_guide, save_env_key,
};
use vibebridge_voice::hardware::HardwareProfile;

#[derive(Debug, Parser)]
#[command(
    name = "vibebridge",
    version,
    about = "Adaptive ACP prompt transpiler, vocabulary coach, and shadow-git guard for vibecoders."
)]
struct Cli {
    /// Initial interaction mode (coach | ghost | direct).
    #[arg(long, env = "VIBEBRIDGE_MODE", default_value = "coach", global = true)]
    mode: ProxyMode,

    /// Automatic shadow checkpoint policy (always | smart | off). Defaults to `always` in Coach mode.
    #[arg(long, env = "VIBEBRIDGE_CHECKPOINT", global = true)]
    checkpoint: Option<CheckpointPolicy>,

    /// Frontline transpiler provider (acp-side-session | harness-cli | openai-compat | gemini | anthropic | mock).
    #[arg(long, env = "VIBEBRIDGE_PROVIDER", global = true)]
    provider: Option<ProviderKind>,

    /// OpenAI-compatible base URL (e.g. http://127.0.0.1:8888/v1 for ApexRouter or http://127.0.0.1:11434/v1 for Ollama).
    #[arg(long, env = "VIBEBRIDGE_BASE_URL", global = true)]
    base_url: Option<String>,

    /// Frontline model override (e.g. gemini-2.5-flash-lite, gpt-4o-mini, qwen2.5-coder:7b).
    #[arg(long, env = "VIBEBRIDGE_MODEL", global = true)]
    model: Option<String>,

    /// Explicit API key for cloud frontline providers (never logged or printed).
    #[arg(
        long,
        env = "VIBEBRIDGE_API_KEY",
        hide_env_values = true,
        global = true
    )]
    api_key: Option<String>,

    /// Harness CLI binary name for `harness-cli` lane (default: `agy`).
    #[arg(
        long,
        env = "VIBEBRIDGE_HARNESS_BIN",
        default_value = "agy",
        global = true
    )]
    harness_bin: String,

    /// Override directory for local SQLite mastery ledger (`ledger.db`).
    #[arg(long, env = "VIBEBRIDGE_DATA_DIR", global = true)]
    data_dir: Option<PathBuf>,

    /// Extra domain packs to activate (repeatable, e.g. --pack rage-director).
    #[arg(long = "pack", global = true)]
    packs: Vec<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Embed the ACP conductor and wrap a downstream ACP agent as a single stdio agent.
    Wrap {
        /// Downstream ACP agent command and arguments (e.g. `-- agy acp`).
        #[arg(required = true, last = true)]
        agent_cmd: Vec<String>,
    },
    /// Run strictly as a composable ACP Proxy.v1() component inside an external conductor chain.
    Proxy,
    /// Run Repo Radar + Pack Merger + SQLite Ledger + Frontline Transpiler locally without spawning a worker agent.
    DryRun {
        /// Raw sensory prompt to transpile.
        prompt: String,
        /// Workspace root to scan (defaults to current working directory).
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// Emit raw `TranspileDecision` JSON instead of formatted terminal output.
        #[arg(long)]
        json: bool,
        /// Do not read or mutate the local SQLite mastery ledger during this dry-run.
        #[arg(long)]
        no_ledger: bool,
    },
    /// Generate a starter `.vibe/pack.toml` tailored to the current workspace.
    InitPack {
        /// Workspace root (defaults to current working directory).
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// Overwrite an existing `.vibe/pack.toml`.
        #[arg(long)]
        force: bool,
    },
    /// Inspect the compact `<repo_radar>` summary detected for a workspace.
    Radar {
        /// Workspace root to scan (defaults to current working directory).
        #[arg(long)]
        cwd: Option<PathBuf>,
    },
    /// Manage non-destructive shadow Git checkpoints (`create`, `restore`, `list`).
    Checkpoint {
        /// Workspace root (defaults to current working directory).
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[command(subcommand)]
        action: CheckpointAction,
    },
    /// Inspect personal Faded Scaffolding vocabulary mastery progress (`ledger.db`).
    Vocab,
    /// List compiled-in Tier 1 domain packs.
    ListPacks,
    /// Full-duplex voice companion (`start`, `doctor`, `devices`, `setup`).
    Voice {
        /// Override VibeBridge config directory holding `env` (defaults to `~/.config/vibebridge`).
        #[arg(long, env = "VIBEBRIDGE_CONFIG_DIR")]
        config_dir: Option<PathBuf>,
        #[command(subcommand)]
        action: VoiceAction,
    },
    /// Boomer-proof onboarding wizard: detects AGY & coding agents, tests mic/GPU, sets up voice keys, Zed & app launcher.
    Setup {
        /// Launch the visual floating GUI Setup Drawer instead of the interactive terminal wizard.
        #[arg(long)]
        gui: bool,
        /// Print environment, harness, mic & voice readiness diagnostics without prompting.
        #[arg(long)]
        check: bool,
        /// One-click register VibeBridge in Zed's `settings.json` (`agent_servers`) with automatic backup.
        #[arg(long)]
        wire_zed: bool,
        /// Install a clickable "VibeBridge Voice" icon into your Linux desktop app menu.
        #[arg(long)]
        install_desktop: bool,
        /// Override VibeBridge config directory holding `env` (defaults to `~/.config/vibebridge`).
        #[arg(long, env = "VIBEBRIDGE_CONFIG_DIR")]
        config_dir: Option<PathBuf>,
        /// Use zero-GPU pure-egui vector orb instead of 60fps WGSL shader (with `--gui`).
        #[arg(long)]
        no_shader: bool,
        /// Disable live microphone capture during `--gui` setup preview.
        #[arg(long)]
        no_audio: bool,
    },
    /// Launch the standalone floating audio-reactive WGSL orb & Boomer Control HUD hooked live to your mic.
    Overlay {
        /// Use the lightweight zero-GPU pure-egui vector orb instead of the 60fps WGSL shader.
        #[arg(long)]
        no_shader: bool,
        /// Start with the Boomer Control Drawer expanded instead of compact orb mode.
        #[arg(long)]
        expanded: bool,
        /// Auto-expand the drawer whenever your cursor hovers over the floating orb.
        #[arg(long)]
        hover_expand: bool,
        /// Optional PipeWire target or ALSA device for microphone preview.
        #[arg(long)]
        capture_device: Option<String>,
        /// RNNoise neural voice-dynamism probability gate (0.1..0.95, default 0.60).
        #[arg(long, default_value_t = DEFAULT_VAD_PROB_THRESHOLD)]
        vad_prob: f32,
        /// Run pure visual preview without capturing from microphone.
        #[arg(long)]
        no_audio: bool,
        /// Override VibeBridge config directory holding `env` (defaults to `~/.config/vibebridge`).
        #[arg(long, env = "VIBEBRIDGE_CONFIG_DIR")]
        config_dir: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum VoiceAction {
    /// Start a live full-duplex voice coding session wrapping a downstream ACP agent (`-- agy acp`).
    #[command(visible_aliases = ["live", "run"])]
    Start {
        /// Voice backend lane (omit for hardware/key auto-select: gemini-live | grok-live | openai-realtime | local | local-duplex-ws).
        #[arg(long, env = "VIBEBRIDGE_VOICE_BACKEND")]
        voice_backend: Option<VoiceBackendKind>,
        /// Voice model override (e.g. gemini-3.1-flash-live-preview, grok-voice-latest, gpt-realtime).
        #[arg(long, env = "VIBEBRIDGE_VOICE_MODEL")]
        voice_model: Option<String>,
        /// Voice persona override (e.g. Puck, Aoede, eve, rex, alloy, af_heart).
        #[arg(long, env = "VIBEBRIDGE_VOICE_NAME")]
        voice: Option<String>,
        /// Interruptible staging grace window in ms before dispatching local spoken prompts (0 = instant).
        #[arg(long, default_value_t = DEFAULT_GRACE_WINDOW_MS)]
        grace_ms: u64,
        /// Silence tail in ms required before local VAD ends a spoken utterance.
        #[arg(long, default_value_t = DEFAULT_SILENCE_TAIL_MS)]
        silence_tail_ms: u64,
        /// Local VAD voice energy threshold in dBFS (default -34.0; raise to -26.0 in noisy rooms).
        #[arg(long, default_value_t = -34.0, allow_hyphen_values = true)]
        vad_dbfs: f32,
        /// RNNoise neural voice-dynamism probability gate (0.1..0.95, default 0.60; higher rejects more background noise).
        #[arg(long, default_value_t = DEFAULT_VAD_PROB_THRESHOLD)]
        vad_prob: f32,
        /// Optional PipeWire target or ALSA device for microphone capture.
        #[arg(long)]
        capture_device: Option<String>,
        /// Optional PipeWire target or ALSA device for speaker playback.
        #[arg(long)]
        playback_device: Option<String>,
        /// Workspace root passed to the ACP worker (defaults to current working directory).
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// Automatically create `--cwd` directory if it does not exist yet.
        #[arg(long)]
        create_cwd: bool,
        /// Disable local mic/speaker subprocesses (keyboard/text-only mode for headless testing).
        #[arg(long)]
        no_audio: bool,
        /// Keep mic live but mute spoken TTS output (visual Live Mirror only).
        #[arg(long)]
        mute_tts: bool,
        /// Enable open simultaneous talk-over barge-in while coach speaks (use with headphones; bare laptop speakers use echo-guard by default).
        #[arg(long)]
        headphones: bool,
        /// Auto-approve worker tool permission prompts hands-free (guarded by Shadow Git checkpoints).
        #[arg(long)]
        auto_approve: bool,
        /// Launch the frameless always-on-top audio-reactive WGSL orb & Boomer Control HUD alongside voice!
        #[arg(long)]
        overlay: bool,
        /// Use the zero-GPU pure-egui vector orb instead of the 60fps WGSL shader (with `--overlay`).
        #[arg(long)]
        no_shader: bool,
        /// Start with the Boomer Control Drawer expanded (with `--overlay`).
        #[arg(long)]
        overlay_expanded: bool,
        /// Auto-expand the Boomer Control Drawer on orb hover (with `--overlay`).
        #[arg(long)]
        overlay_hover: bool,
        /// Downstream ACP agent command and arguments (e.g. `-- agy acp --disable-telemetry`).
        #[arg(required = true, last = true)]
        agent_cmd: Vec<String>,
    },
    /// Scan CPU, RAM, GPU/VRAM, PipeWire/ALSA, local voice sidecars, and keys to recommend the best voice lane.
    Doctor,
    /// List detected PipeWire / ALSA microphones and speakers on this machine.
    Devices,
    /// Guided boomer-proof onboarding and `chmod 0600` credential storage (`~/.config/vibebridge/env`).
    Setup {
        /// Store a Google Gemini API key (`GEMINI_API_KEY`, recommended default for Gemini Live).
        #[arg(long)]
        gemini: bool,
        /// Store an xAI API key (`XAI_API_KEY`, for Grok Voice Realtime).
        #[arg(long)]
        xai: bool,
        /// Store an OpenAI API key (`OPENAI_API_KEY`, for OpenAI Realtime).
        #[arg(long)]
        openai: bool,
        /// Store a local full-duplex STS WebSocket URL (`VIBEBRIDGE_LOCAL_VOICE_WS`, e.g. ws://127.0.0.1:8998).
        #[arg(long)]
        local_ws: Option<String>,
        /// Read the key non-interactively from stdin (useful for scripts; never printed back).
        #[arg(long)]
        key_stdin: bool,
    },
}

#[derive(Debug, Subcommand)]
enum CheckpointAction {
    /// Capture a shadow checkpoint of the workspace without touching HEAD or staged hunks.
    Create {
        /// Short checkpoint description.
        #[arg(default_value = "manual checkpoint")]
        reason: String,
    },
    /// Restore the most recent shadow checkpoint.
    Restore,
    /// List available shadow checkpoints.
    List,
}

fn init_stderr_tracing() {
    // ACP stdout is sacred JSON-RPC: ALWAYS route tracing strictly to stderr.
    let filter = EnvFilter::try_from_env("VIBEBRIDGE_LOG")
        .or_else(|_| EnvFilter::try_from_default_env())
        .unwrap_or_else(|_| EnvFilter::new("vibebridge=info"));
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(filter)
        .init();
}

fn resolve_cwd(cwd: Option<PathBuf>) -> Result<PathBuf> {
    match cwd {
        Some(path) => Ok(path),
        None => std::env::current_dir().context("failed to determine current working directory"),
    }
}

fn main() -> Result<()> {
    init_stderr_tracing();
    let cli = Cli::parse();

    let transpiler_cfg = TranspilerConfig {
        provider: cli.provider,
        base_url: cli.base_url,
        model: cli.model,
        api_key: cli.api_key,
        harness_bin: cli.harness_bin,
        ..Default::default()
    };

    let proxy_config = VibeBridgeProxyConfig {
        default_mode: cli.mode,
        checkpoint_override: cli.checkpoint,
        extra_packs: cli.packs.clone(),
        transpiler: transpiler_cfg.clone(),
        data_dir_override: cli.data_dir.clone(),
        backend_override: None,
    };

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("failed to build Tokio runtime")?;

    // Intercept OS-main-thread GUI commands BEFORE entering `rt.block_on` (`docs/overlay-design.md` §2)!
    match cli.command {
        Command::Setup {
            gui: true,
            config_dir,
            no_shader,
            no_audio,
            ..
        } => {
            let snapshot = Arc::new(Mutex::new(OverlaySnapshot::default()));
            let (action_tx, action_rx) = tokio::sync::mpsc::channel::<OverlayAction>(32);
            let bg_snap = Arc::clone(&snapshot);
            let bg_handle = rt.spawn(async move {
                run_overlay_mic_preview(
                    bg_snap,
                    action_rx,
                    None,
                    DEFAULT_VAD_PROB_THRESHOLD,
                    no_audio,
                    config_dir,
                )
                .await
            });

            let gui_res = run_overlay_native(
                snapshot,
                action_tx.clone(),
                OverlayLaunchConfig {
                    shader_enabled: !no_shader,
                    start_expanded: true,
                    start_in_setup: true,
                    hover_expand: false,
                    always_on_top: true,
                    title: "VibeBridge Setup".into(),
                },
            );
            let _ = action_tx.try_send(OverlayAction::Quit);
            rt.block_on(async {
                let _ = tokio::time::timeout(Duration::from_secs(2), bg_handle).await;
            });
            rt.shutdown_timeout(Duration::from_secs(2));
            gui_res
        }
        Command::Overlay {
            no_shader,
            expanded,
            hover_expand,
            capture_device,
            vad_prob,
            no_audio,
            config_dir,
        } => {
            let snapshot = Arc::new(Mutex::new(OverlaySnapshot::default()));
            let (action_tx, action_rx) = tokio::sync::mpsc::channel::<OverlayAction>(32);
            let bg_snap = Arc::clone(&snapshot);
            let bg_handle = rt.spawn(async move {
                run_overlay_mic_preview(
                    bg_snap,
                    action_rx,
                    capture_device,
                    vad_prob,
                    no_audio,
                    config_dir,
                )
                .await
            });

            let gui_res = run_overlay_native(
                snapshot,
                action_tx.clone(),
                OverlayLaunchConfig {
                    shader_enabled: !no_shader,
                    start_expanded: expanded,
                    start_in_setup: false,
                    hover_expand,
                    always_on_top: true,
                    title: "VibeBridge Voice".into(),
                },
            );
            let _ = action_tx.try_send(OverlayAction::Quit);
            rt.block_on(async {
                let _ = tokio::time::timeout(Duration::from_secs(2), bg_handle).await;
            });
            rt.shutdown_timeout(Duration::from_secs(2));
            gui_res
        }
        Command::Voice {
            config_dir,
            action:
                VoiceAction::Start {
                    voice_backend,
                    voice_model,
                    voice,
                    grace_ms,
                    silence_tail_ms,
                    vad_dbfs,
                    vad_prob,
                    capture_device,
                    playback_device,
                    cwd,
                    create_cwd,
                    no_audio,
                    mute_tts,
                    headphones,
                    auto_approve,
                    overlay: true,
                    no_shader,
                    overlay_expanded,
                    overlay_hover,
                    agent_cmd,
                },
        } => {
            let root = resolve_or_create_workspace(cwd, create_cwd)?;
            let opts = VoiceStartOptions {
                config_dir,
                cwd: root,
                voice_backend,
                voice_model,
                voice_name: voice,
                grace_ms,
                silence_tail_ms,
                vad_threshold_dbfs: vad_dbfs,
                vad_prob_threshold: vad_prob,
                capture_device,
                playback_device,
                no_audio,
                mute_tts,
                headphones,
                auto_approve,
                agent_cmd,
            };

            let snapshot = Arc::new(Mutex::new(OverlaySnapshot::default()));
            let (action_tx, action_rx) = tokio::sync::mpsc::channel::<OverlayAction>(32);
            let binding = VoiceOverlayBinding {
                snapshot: Arc::clone(&snapshot),
                action_rx,
            };

            let bg_handle = rt.spawn(async move {
                run_voice_start_with_overlay(proxy_config, opts, Some(binding)).await
            });

            let gui_res = run_overlay_native(
                snapshot,
                action_tx.clone(),
                OverlayLaunchConfig {
                    shader_enabled: !no_shader,
                    start_expanded: overlay_expanded,
                    start_in_setup: false,
                    hover_expand: overlay_hover,
                    always_on_top: true,
                    title: "VibeBridge Voice".into(),
                },
            );

            let _ = action_tx.try_send(OverlayAction::Quit);
            let bg_res = rt.block_on(async {
                match tokio::time::timeout(Duration::from_secs(4), bg_handle).await {
                    Ok(Ok(inner)) => inner,
                    Ok(Err(join_err)) => Err(anyhow::anyhow!("voice runtime panicked: {join_err}")),
                    Err(_) => Ok(()),
                }
            });
            rt.shutdown_timeout(Duration::from_secs(2));
            bg_res?;
            gui_res
        }
        other => rt.block_on(run_cli_async(
            other,
            cli.mode,
            cli.packs,
            cli.data_dir,
            transpiler_cfg,
            proxy_config,
        )),
    }
}

fn resolve_or_create_workspace(cwd: Option<PathBuf>, create_cwd: bool) -> Result<PathBuf> {
    let root = resolve_cwd(cwd)?;
    if !root.exists() {
        if create_cwd {
            std::fs::create_dir_all(&root).with_context(|| {
                format!("failed to create workspace directory {}", root.display())
            })?;
        } else {
            bail!(
                "Workspace directory \"{}\" does not exist yet.\n\
                 Run `mkdir -p \"{}\"` first, or pass `--create-cwd` to create it automatically.",
                root.display(),
                root.display()
            );
        }
    }
    Ok(root)
}

async fn run_cli_async(
    command: Command,
    cli_mode: ProxyMode,
    cli_packs: Vec<String>,
    cli_data_dir: Option<PathBuf>,
    transpiler_cfg: TranspilerConfig,
    proxy_config: VibeBridgeProxyConfig,
) -> Result<()> {
    match command {
        Command::Overlay { .. } => unreachable!("handled on OS main thread"),
        Command::Setup { gui: true, .. } => unreachable!("handled on OS main thread"),
        Command::Setup {
            gui: false,
            check,
            wire_zed,
            install_desktop,
            config_dir,
            ..
        } => {
            run_setup_wizard(SetupCliOptions {
                config_dir,
                check_only: check,
                wire_zed,
                install_desktop,
            })
            .await
        }
        Command::ListPacks => {
            let packs = load_builtin_packs()?;
            for (name, pack) in packs {
                println!(
                    "{name:<15} ({:>2} lingo, {:>2} vocab) — {}",
                    pack.team_lingo.len(),
                    pack.vocab_curriculum.len(),
                    pack.pack.description
                );
            }
            Ok(())
        }
        Command::Voice { config_dir, action } => {
            run_voice_command(proxy_config, config_dir, action).await
        }
        Command::Vocab => {
            let ledger = Ledger::open_in_dir(cli_data_dir.as_deref())?;
            let stats = ledger.stats()?;
            println!(
                "VibeBridge Mastery Ledger — Adopted: {} | Introduced: {} | Unseen: {} | Personal Slang: {}",
                stats.adopted, stats.introduced, stats.unseen, stats.personal_slang_count
            );
            let records = ledger.list_vocab()?;
            if records.is_empty() {
                println!(
                    "(No vocabulary tracked yet — run `vibebridge dry-run` or `vibebridge wrap`.)"
                );
            } else {
                println!(
                    "{:<28} {:<14} {:<11} {:>7} {:>6}",
                    "TERM", "DOMAIN", "STAGE", "MIRRORS", "USED"
                );
                for rec in records {
                    println!(
                        "{:<28} {:<14} {:<11} {:>7} {:>6}",
                        rec.term,
                        rec.domain,
                        rec.stage.as_str(),
                        rec.mirror_count,
                        rec.user_used_count
                    );
                }
            }
            Ok(())
        }
        Command::Radar { cwd } => {
            let root = resolve_cwd(cwd)?;
            let radar = scan_workspace(&root)?;
            println!("{}", radar.render_xml());
            Ok(())
        }
        Command::InitPack { cwd, force } => {
            let root = resolve_cwd(cwd)?;
            let path = init_repo_pack(&root, force)?;
            println!("Created VibeBridge repo pack at {}", path.display());
            Ok(())
        }
        Command::Checkpoint { cwd, action } => {
            let root = resolve_cwd(cwd)?;
            let mgr = CheckpointManager::init(&root)?;
            match action {
                CheckpointAction::Create { reason } => {
                    let snap = mgr.create_snapshot(&reason)?;
                    let store = if mgr.uses_shadow_repo() {
                        ".vibe/shadow.git"
                    } else {
                        "refs/vibebridge/checkpoints"
                    };
                    println!(
                        "Created checkpoint {} ({}) in {store} — \"{}\"",
                        snap.id,
                        &snap.commit_sha[..snap.commit_sha.len().min(10)],
                        snap.reason
                    );
                }
                CheckpointAction::Restore => match mgr.restore_latest()? {
                    Some(snap) => {
                        println!(
                            "Restored checkpoint {} ({}) — \"{}\"",
                            snap.id,
                            &snap.commit_sha[..snap.commit_sha.len().min(10)],
                            snap.reason
                        );
                    }
                    None => {
                        println!("No VibeBridge shadow checkpoints found.");
                    }
                },
                CheckpointAction::List => {
                    let snaps = mgr.list_snapshots()?;
                    if snaps.is_empty() {
                        println!("No VibeBridge shadow checkpoints found.");
                    } else {
                        for snap in snaps {
                            println!(
                                "{}  {}  {}",
                                snap.id,
                                &snap.commit_sha[..snap.commit_sha.len().min(10)],
                                snap.reason
                            );
                        }
                    }
                }
            }
            Ok(())
        }
        Command::Wrap { agent_cmd } => run_wrap(proxy_config, agent_cmd).await,
        Command::Proxy => run_proxy(proxy_config).await,
        Command::DryRun {
            prompt,
            cwd,
            json,
            no_ledger,
        } => {
            let root = resolve_cwd(cwd)?;
            let radar = scan_workspace(&root)?;
            let builtins = load_builtin_packs()?;
            let mut requested = radar.suggested_packs.clone();
            for extra in &cli_packs {
                if !requested.contains(extra) {
                    requested.push(extra.clone());
                }
            }
            let repo_pack = load_repo_pack(&root)?;

            let ws_hash = workspace_hash(&root);
            let ledger = if no_ledger {
                None
            } else {
                Some(Ledger::open_in_dir(cli_data_dir.as_deref())?)
            };
            let personal_slang = ledger
                .as_ref()
                .map(|l| l.load_personal_slang(&ws_hash))
                .transpose()?
                .unwrap_or_default();

            let merged = resolve_packs(&builtins, &requested, repo_pack.as_ref(), &personal_slang)?;
            let primary_domain = merged
                .active_pack_names
                .first()
                .cloned()
                .unwrap_or_else(|| "general".to_string());

            let mut newly_graduated = Vec::new();
            let (active_vocab, adopted_vocab) = if let Some(ref l) = ledger {
                l.seed_curriculum(&primary_domain, &merged.vocab_curriculum)?;
                newly_graduated = l.scan_and_promote_user_prompt(&prompt)?;
                l.build_vocab_context(&merged)?
            } else {
                (
                    merged
                        .vocab_curriculum
                        .iter()
                        .cloned()
                        .map(|entry| ActiveVocabItem {
                            entry,
                            stage: "unseen".to_string(),
                        })
                        .collect(),
                    Vec::new(),
                )
            };

            let input = TranspileInput {
                mode: cli_mode,
                user_prompt: prompt,
                repo_radar_xml: radar.render_xml(),
                merged_pack: merged.clone(),
                active_vocab,
                adopted_vocab,
                recent_files: Vec::new(),
                clarify_scratchpad: Vec::new(),
                aborted_turn: None,
            };

            let backend = match build_external_backend(&transpiler_cfg, false)? {
                Some(b) => b,
                None => bail!(
                    "No frontline provider configured for standalone `dry-run`. \
                     Pass `--provider harness-cli` (uses local `agy` subscription), \
                     `--provider openai-compat --base-url http://127.0.0.1:8888/v1 --model <id>`, \
                     `--provider mock` (offline heuristic), or set GEMINI_API_KEY / OPENAI_API_KEY / ANTHROPIC_API_KEY."
                ),
            };

            let decision = backend.transpile(&input).await?;

            let mut updated_vocab_record = None;
            if let Some(ref l) = ledger
                && let TranspileDecision::Dispatch {
                    ref surfaced_vocab_term,
                    ref learned_slang,
                    ..
                } = decision
            {
                if cli_mode == ProxyMode::Coach
                    && let Some(term) = surfaced_vocab_term
                {
                    updated_vocab_record = l.record_surfaced_term(term, &primary_domain)?;
                }
                if let Some(slang) = learned_slang {
                    l.upsert_personal_slang(&slang.phrase, &slang.technical_spec, Some(&ws_hash))?;
                }
            }

            if json {
                println!("{}", serde_json::to_string_pretty(&decision)?);
                return Ok(());
            }

            println!(
                "Provider: {} | Mode: {} | Packs: [{}]",
                backend.name(),
                cli_mode,
                merged.active_pack_names.join(", ")
            );
            if !newly_graduated.is_empty() {
                println!(
                    "Graduated to Adopted (you used it naturally!): {}",
                    newly_graduated.join(", ")
                );
            }
            println!("---");
            match decision {
                TranspileDecision::Dispatch {
                    live_mirror,
                    take_safety_checkpoint,
                    rollback_previous_turn,
                    work_order,
                    surfaced_vocab_term,
                    learned_slang,
                } => {
                    println!(
                        "Action: DISPATCH (checkpoint={take_safety_checkpoint}, rollback_prev={rollback_previous_turn})"
                    );
                    println!("Live Mirror: 🪞 {live_mirror}");
                    if let Some(term) = surfaced_vocab_term {
                        if let Some(rec) = updated_vocab_record {
                            println!(
                                "Vocab Taught (Rule of One): {} [stage={}, mirrors={}]",
                                term,
                                rec.stage.as_str(),
                                rec.mirror_count
                            );
                        } else {
                            println!("Vocab Taught (Rule of One): {term}");
                        }
                    }
                    if let Some(slang) = learned_slang {
                        println!(
                            "Learned Slang: \"{}\" => {}",
                            slang.phrase, slang.technical_spec
                        );
                    }
                    println!("\n{}", render_worker_markdown(&work_order));
                }
                TranspileDecision::Clarify {
                    kid_friendly_question,
                    draft_intent_notes,
                } => {
                    println!("Action: CLARIFY (zero worker tokens)");
                    println!("Question: 🪞 {kid_friendly_question}");
                    println!("Draft Notes: {draft_intent_notes}");
                }
                TranspileDecision::RollbackOnly {
                    user_confirmation_notice,
                } => {
                    println!("Action: ROLLBACK_ONLY (zero worker tokens)");
                    println!("Notice: 🪞 {user_confirmation_notice}");
                }
            }
            Ok(())
        }
    }
}

async fn run_voice_command(
    proxy_config: VibeBridgeProxyConfig,
    config_dir: Option<PathBuf>,
    action: VoiceAction,
) -> Result<()> {
    let config_dir_ref = config_dir.as_deref();
    match action {
        VoiceAction::Start {
            voice_backend,
            voice_model,
            voice,
            grace_ms,
            silence_tail_ms,
            vad_dbfs,
            vad_prob,
            capture_device,
            playback_device,
            cwd,
            create_cwd,
            no_audio,
            mute_tts,
            headphones,
            auto_approve,
            overlay: _,
            no_shader: _,
            overlay_expanded: _,
            overlay_hover: _,
            agent_cmd,
        } => {
            let root = resolve_or_create_workspace(cwd, create_cwd)?;
            run_voice_start(
                proxy_config,
                VoiceStartOptions {
                    config_dir,
                    cwd: root,
                    voice_backend,
                    voice_model,
                    voice_name: voice,
                    grace_ms,
                    silence_tail_ms,
                    vad_threshold_dbfs: vad_dbfs,
                    vad_prob_threshold: vad_prob,
                    capture_device,
                    playback_device,
                    no_audio,
                    mute_tts,
                    headphones,
                    auto_approve,
                    agent_cmd,
                },
            )
            .await
        }
        VoiceAction::Doctor => {
            let profile = HardwareProfile::probe();
            let keys = VoiceKeyStore::load(config_dir_ref)?;
            let rec = profile.recommend(&keys);

            println!("=== VibeBridge Voice Doctor ===");
            println!(
                "CPU       : {} ({} threads)",
                profile.cpu_model, profile.cpu_threads
            );
            println!(
                "Memory    : {:.1} GiB total ({:.1} GiB available)",
                profile.total_ram_mb as f64 / 1024.0,
                profile.available_ram_mb as f64 / 1024.0
            );
            if profile.gpus.is_empty() {
                println!("GPU       : none detected (CPU-only)");
            } else {
                for gpu in &profile.gpus {
                    let kind = if gpu.is_integrated {
                        "integrated"
                    } else {
                        "discrete"
                    };
                    let display_name = if gpu
                        .name
                        .to_ascii_lowercase()
                        .starts_with(&gpu.vendor.to_ascii_lowercase())
                    {
                        gpu.name.clone()
                    } else {
                        format!("{} {}", gpu.vendor, gpu.name)
                    };
                    println!(
                        "GPU       : {} ({:.1} GiB dedicated VRAM, {})",
                        display_name,
                        gpu.dedicated_vram_mb as f64 / 1024.0,
                        kind
                    );
                }
            }
            println!(
                "Audio I/O : {}",
                profile
                    .audio
                    .preferred_transport()
                    .unwrap_or("MISSING — install PipeWire (pipewire-utils) or ALSA (alsa-utils)")
            );
            if let Ok(AudioBackendKind::PipeWire) = AudioBackendKind::detect() {
                let sel = select_healthy_capture_device(AudioBackendKind::PipeWire, None).await;
                match sel.notice {
                    Some(msg) => println!("Mic Probe : {msg}"),
                    None => println!("Mic Probe : default PipeWire mic healthy"),
                }
            }
            println!(
                "Sidecars  : apex-stt(:8771)={} | apex-tts(:8770)={} | whisper-cpp={} | pocket-tts={} | espeak-ng={}",
                yes_no(profile.sidecars.apex_stt_live),
                yes_no(profile.sidecars.apex_tts_live),
                yes_no(profile.sidecars.has_whisper_cpp),
                yes_no(profile.sidecars.has_pocket_tts),
                yes_no(profile.sidecars.has_espeak_ng),
            );
            println!();
            println!(
                "Keys & Endpoints (env file: {}):",
                keys.env_file_path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "default".into())
            );
            println!(
                "  GEMINI_API_KEY          : {}",
                keys.gemini_api_key
                    .as_ref()
                    .map_or_else(|| "not configured".into(), |s| s.summary())
            );
            println!(
                "  XAI_API_KEY             : {}",
                keys.xai_api_key
                    .as_ref()
                    .map_or_else(|| "not configured".into(), |s| s.summary())
            );
            println!(
                "  OPENAI_API_KEY          : {}",
                keys.openai_api_key
                    .as_ref()
                    .map_or_else(|| "not configured".into(), |s| s.summary())
            );
            if let Some(ref ws) = keys.local_duplex_ws_url {
                println!("  VIBEBRIDGE_LOCAL_VOICE_WS: {ws}");
            }
            if let Some(ref stt) = keys.local_stt_url {
                println!("  VIBEBRIDGE_STT_URL      : {stt}");
            }
            if let Some(ref tts) = keys.local_tts_url {
                println!("  VIBEBRIDGE_TTS_URL      : {tts}");
            }
            println!();
            println!("Local Compute Verdict:");
            println!("  {}", rec.local_compute_verdict);
            println!("Suggested Local Models:");
            for model in &rec.suggested_local_models {
                println!("  - {model}");
            }
            println!();
            println!(
                "Recommended Lane : {} [{}] ({})",
                rec.primary.label(),
                rec.primary.as_str(),
                if rec.ready_now {
                    "READY NOW"
                } else {
                    "NEEDS SETUP"
                }
            );
            println!("Summary          : {}", rec.summary);
            if !rec.next_steps.is_empty() {
                println!("Next Steps:");
                for step in &rec.next_steps {
                    println!("  -> {step}");
                }
            }
            Ok(())
        }
        VoiceAction::Devices => {
            println!("{}", list_audio_devices_report());
            Ok(())
        }
        VoiceAction::Setup {
            gemini,
            xai,
            openai,
            local_ws,
            key_stdin,
        } => {
            let mut did_write = false;
            if gemini {
                read_and_save_secret(
                    config_dir_ref,
                    "GEMINI_API_KEY",
                    "Google AI Studio API Key (https://aistudio.google.com/apikey)",
                    key_stdin,
                )?;
                did_write = true;
            }
            if xai {
                read_and_save_secret(
                    config_dir_ref,
                    "XAI_API_KEY",
                    "xAI Console API Key (https://console.x.ai)",
                    key_stdin,
                )?;
                did_write = true;
            }
            if openai {
                read_and_save_secret(
                    config_dir_ref,
                    "OPENAI_API_KEY",
                    "OpenAI API Key (https://platform.openai.com/api-keys)",
                    key_stdin,
                )?;
                did_write = true;
            }
            if let Some(ws_url) = local_ws {
                let path = save_env_key(config_dir_ref, "VIBEBRIDGE_LOCAL_VOICE_WS", &ws_url)?;
                println!(
                    "Saved VIBEBRIDGE_LOCAL_VOICE_WS to {} (chmod 0600).",
                    path.display()
                );
                did_write = true;
            }
            if !did_write {
                println!("{}", newcomer_onboarding_guide());
                println!("Tip: Run `vibebridge voice doctor` to see what your hardware can run!");
            }
            Ok(())
        }
    }
}

fn read_and_save_secret(
    config_dir: Option<&std::path::Path>,
    env_key: &str,
    prompt_label: &str,
    from_stdin_pipe: bool,
) -> Result<()> {
    let mut raw = String::new();
    if from_stdin_pipe {
        std::io::stdin()
            .read_line(&mut raw)
            .context("failed to read secret from stdin")?;
    } else {
        eprint!("Paste {prompt_label} (input hidden): ");
        let _ = std::io::stderr().flush();
        let _echo_guard = TerminalEchoGuard::disable_if_tty();
        std::io::stdin()
            .read_line(&mut raw)
            .context("failed to read secret interactively")?;
        drop(_echo_guard);
        eprintln!();
    }

    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("empty value supplied for {env_key}; nothing saved");
    }

    let path = save_env_key(config_dir, env_key, trimmed)?;
    println!(
        "Saved {env_key} (len={}) to {} (chmod 0600).",
        trimmed.len(),
        path.display()
    );
    Ok(())
}

/// Best-effort Unix TTY echo suppressor so pasted API keys never appear in scrollback.
struct TerminalEchoGuard {
    restore: bool,
}

impl TerminalEchoGuard {
    fn disable_if_tty() -> Self {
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

impl Drop for TerminalEchoGuard {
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
