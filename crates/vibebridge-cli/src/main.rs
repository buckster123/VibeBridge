//! VibeBridge CLI entrypoint — single binary supporting `wrap`, `proxy`, `dry-run`, `init-pack`, `radar`, and `checkpoint`.

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use std::collections::BTreeMap;
use std::path::PathBuf;
use tracing_subscriber::EnvFilter;
use vibebridge_cli::proxy::{VibeBridgeProxyConfig, run_proxy, run_wrap};
use vibebridge_core::checkpoint::CheckpointManager;
use vibebridge_core::config::{CheckpointPolicy, ProviderKind, ProxyMode, TranspilerConfig};
use vibebridge_core::packs::{init_repo_pack, load_builtin_packs, load_repo_pack, resolve_packs};
use vibebridge_core::radar::scan_workspace;
use vibebridge_core::transpiler::{
    ActiveVocabItem, TranspileDecision, TranspileInput, build_external_backend,
    render_worker_markdown,
};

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
    /// Run Repo Radar + Pack Merger + Frontline Transpiler locally without spawning a worker agent.
    DryRun {
        /// Raw sensory prompt to transpile.
        prompt: String,
        /// Workspace root to scan (defaults to current working directory).
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// Emit raw `TranspileDecision` JSON instead of formatted terminal output.
        #[arg(long)]
        json: bool,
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
    /// List compiled-in Tier 1 domain packs.
    ListPacks,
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

#[tokio::main]
async fn main() -> Result<()> {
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
        backend_override: None,
    };

    match cli.command {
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
        Command::DryRun { prompt, cwd, json } => {
            let root = resolve_cwd(cwd)?;
            let radar = scan_workspace(&root)?;
            let builtins = load_builtin_packs()?;
            let mut requested = radar.suggested_packs.clone();
            for extra in &cli.packs {
                if !requested.contains(extra) {
                    requested.push(extra.clone());
                }
            }
            let repo_pack = load_repo_pack(&root)?;
            let merged =
                resolve_packs(&builtins, &requested, repo_pack.as_ref(), &BTreeMap::new())?;
            let active_vocab: Vec<ActiveVocabItem> = merged
                .vocab_curriculum
                .iter()
                .cloned()
                .map(|entry| ActiveVocabItem {
                    entry,
                    stage: "unseen".to_string(),
                })
                .collect();

            let input = TranspileInput {
                mode: cli.mode,
                user_prompt: prompt,
                repo_radar_xml: radar.render_xml(),
                merged_pack: merged.clone(),
                active_vocab,
                adopted_vocab: Vec::new(),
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
            if json {
                println!("{}", serde_json::to_string_pretty(&decision)?);
                return Ok(());
            }

            println!(
                "Provider: {} | Mode: {} | Packs: [{}]",
                backend.name(),
                cli.mode,
                merged.active_pack_names.join(", ")
            );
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
                        println!("Vocab Taught (Rule of One): {term}");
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
