//! VibeBridge CLI entrypoint — single binary supporting `wrap`, `proxy`, `dry-run`, `init-pack`, and `checkpoint`.

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use tracing_subscriber::EnvFilter;
use vibebridge_core::config::ProxyMode;
use vibebridge_core::packs::load_builtin_packs;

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
    },
    /// Generate a starter `.vibe/pack.toml` tailored to the current workspace.
    InitPack {
        /// Workspace root (defaults to current working directory).
        #[arg(long)]
        cwd: Option<PathBuf>,
    },
    /// Manage non-destructive shadow Git checkpoints (`create`, `restore`, `list`).
    Checkpoint {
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

#[tokio::main]
async fn main() -> Result<()> {
    init_stderr_tracing();
    let cli = Cli::parse();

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
        Command::Wrap { agent_cmd } => {
            bail!(
                "vibebridge wrap ({:?}, mode={}) is scheduled for Slice S1 — see BACKLOG.md",
                agent_cmd,
                cli.mode
            );
        }
        Command::Proxy => {
            bail!(
                "vibebridge proxy (mode={}) is scheduled for Slice S1 — see BACKLOG.md",
                cli.mode
            );
        }
        Command::DryRun { prompt, cwd } => {
            bail!(
                "vibebridge dry-run ({:?}, cwd={:?}) is scheduled for Slice S3 — see BACKLOG.md",
                prompt,
                cwd
            );
        }
        Command::InitPack { cwd } => {
            bail!(
                "vibebridge init-pack (cwd={:?}) is scheduled for Slice S2 — see BACKLOG.md",
                cwd
            );
        }
        Command::Checkpoint { action } => {
            bail!("vibebridge checkpoint ({action:?}) is scheduled for Slice S2 — see BACKLOG.md");
        }
    }
}
