//! Pure-Rust per-session state machine, slash-command parser, abort memory, and file-edit breadcrumbs.

use crate::config::{CheckpointPolicy, ProxyMode};
use crate::transpiler::CleanWorkOrder;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

/// Synthetic ACP `SessionConfigOption` ID injected by VibeBridge.
pub const VIBEBRIDGE_MODE_CONFIG_ID: &str = "vibebridge.mode";

/// Maximum number of recently touched workspace files kept as passive reverse breadcrumbs.
pub const RECENT_FILES_CAPACITY: usize = 3;

/// Parsed result of checking whether a user prompt invokes a VibeBridge slash command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashCommandAction {
    /// Switch the session's persistent mode (`/coach`, `/ghost`, or bare `/direct`).
    SetMode(ProxyMode),
    /// Bypass VibeBridge for this single prompt (`/direct <prompt>`), forwarding `<prompt>` untouched.
    DirectOnce(String),
    /// Display the last transpiled `CleanWorkOrder` locally without involving the worker.
    Peek,
    /// Restore the latest shadow checkpoint locally without involving the worker.
    Undo,
    /// Promote a personal slang mapping into `.vibe/pack.toml` (`/pack promote <phrase> = <spec>`).
    PackPromote {
        phrase: String,
        technical_spec: String,
    },
    /// User invoked `/pack` with missing or malformed arguments; display usage locally.
    PackUsage(String),
    /// Not a VibeBridge slash command — process as a normal user prompt (or worker slash command).
    NotACommand,
}

/// Parses leading VibeBridge slash commands from raw user prompt text.
#[must_use]
pub fn parse_slash_command(raw: &str) -> SlashCommandAction {
    let trimmed = raw.trim();
    if !trimmed.starts_with('/') {
        return SlashCommandAction::NotACommand;
    }

    let mut split = trimmed.splitn(2, char::is_whitespace);
    let cmd = split.next().unwrap_or_default().to_ascii_lowercase();
    let rest = split.next().unwrap_or_default().trim();

    match cmd.as_str() {
        "/coach" if rest.is_empty() => SlashCommandAction::SetMode(ProxyMode::Coach),
        "/ghost" if rest.is_empty() => SlashCommandAction::SetMode(ProxyMode::Ghost),
        "/direct" => {
            if rest.is_empty() {
                SlashCommandAction::SetMode(ProxyMode::Direct)
            } else {
                SlashCommandAction::DirectOnce(rest.to_string())
            }
        }
        "/peek" if rest.is_empty() => SlashCommandAction::Peek,
        "/undo" if rest.is_empty() => SlashCommandAction::Undo,
        "/pack" => parse_pack_subcommand(rest),
        _ => SlashCommandAction::NotACommand,
    }
}

fn parse_pack_subcommand(rest: &str) -> SlashCommandAction {
    let usage = "Usage: `/pack promote <phrase> = <technical spec>` (e.g. `/pack promote big boom = 65ms hitstop + 0.5 trauma camera shake`)".to_string();
    let Some(after_promote) = rest
        .strip_prefix("promote")
        .or_else(|| rest.strip_prefix("PROMOTE"))
    else {
        return SlashCommandAction::PackUsage(usage);
    };

    if !after_promote.is_empty() && !after_promote.starts_with(char::is_whitespace) {
        return SlashCommandAction::PackUsage(usage);
    }

    let body = after_promote.trim();
    let Some((raw_phrase, raw_spec)) = body.split_once('=') else {
        return SlashCommandAction::PackUsage(usage);
    };

    let phrase = raw_phrase.trim().trim_matches('"').trim();
    let spec = raw_spec.trim().trim_matches('"').trim();
    if phrase.is_empty() || spec.is_empty() {
        return SlashCommandAction::PackUsage(usage);
    }

    SlashCommandAction::PackPromote {
        phrase: phrase.to_string(),
        technical_spec: spec.to_string(),
    }
}

/// Metadata stashed while a transpiled turn is executing downstream so `session/cancel` can recover context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnSnapshot {
    pub raw_input: String,
    pub mirror_summary: String,
}

/// Rolling deduplicated ring buffer of the most recently modified/accessed workspace files.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RecentFilesRing {
    entries: VecDeque<String>,
}

impl RecentFilesRing {
    /// Creates an empty ring buffer.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a file path, relativizing it against `cwd` when inside the workspace and capping at 3 entries.
    pub fn record(&mut self, cwd: &Path, path: &Path) {
        let display = match path.strip_prefix(cwd) {
            Ok(rel) if !rel.as_os_str().is_empty() => rel.to_string_lossy().into_owned(),
            _ => path.to_string_lossy().into_owned(),
        };
        let normalized = display.trim().replace('\\', "/");
        if normalized.is_empty() {
            return;
        }

        self.entries.retain(|existing| existing != &normalized);
        self.entries.push_front(normalized);
        while self.entries.len() > RECENT_FILES_CAPACITY {
            self.entries.pop_back();
        }
    }

    /// Returns recorded file paths from most-recent to oldest.
    #[must_use]
    pub fn items(&self) -> Vec<&str> {
        self.entries.iter().map(String::as_str).collect()
    }

    /// Returns true if no file breadcrumbs have been observed yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Pure per-session state tracked by VibeBridge across ACP turns.
#[derive(Debug, Clone)]
pub struct SessionCoreState {
    pub cwd: PathBuf,
    pub mode: ProxyMode,
    pub checkpoint_override: Option<CheckpointPolicy>,
    pub recent_files: RecentFilesRing,
    pub in_flight_turn: Option<TurnSnapshot>,
    pub aborted_turn: Option<TurnSnapshot>,
    pub last_work_order: Option<CleanWorkOrder>,
    pub clarify_scratchpad: Vec<String>,
    pub pipe_notice_sent: bool,
}

impl SessionCoreState {
    /// Initializes a new session state anchored at `cwd`.
    #[must_use]
    pub fn new(
        cwd: PathBuf,
        mode: ProxyMode,
        checkpoint_override: Option<CheckpointPolicy>,
    ) -> Self {
        Self {
            cwd,
            mode,
            checkpoint_override,
            recent_files: RecentFilesRing::new(),
            in_flight_turn: None,
            aborted_turn: None,
            last_work_order: None,
            clarify_scratchpad: Vec::new(),
            pipe_notice_sent: false,
        }
    }

    /// Effective checkpoint policy accounting for explicit CLI override and active mode.
    #[must_use]
    pub fn effective_checkpoint_policy(&self) -> CheckpointPolicy {
        self.checkpoint_override
            .unwrap_or_else(|| CheckpointPolicy::default_for_mode(self.mode))
    }

    /// Marks a prompt turn as active downstream so cancellation preserves its context.
    pub fn begin_turn(&mut self, raw_input: impl Into<String>, mirror_summary: impl Into<String>) {
        self.in_flight_turn = Some(TurnSnapshot {
            raw_input: raw_input.into(),
            mirror_summary: mirror_summary.into(),
        });
    }

    /// Clears the in-flight marker on normal turn completion.
    pub fn finish_turn(&mut self) {
        self.in_flight_turn = None;
    }

    /// Handles `session/cancel`: moves any active in-flight turn into `aborted_turn` for next-turn recovery.
    pub fn record_cancel(&mut self) -> Option<TurnSnapshot> {
        if let Some(in_flight) = self.in_flight_turn.take() {
            self.aborted_turn = Some(in_flight.clone());
            Some(in_flight)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slash_command_parser_handles_modes_one_shot_and_pack_promote() {
        assert_eq!(
            parse_slash_command("/coach"),
            SlashCommandAction::SetMode(ProxyMode::Coach)
        );
        assert_eq!(
            parse_slash_command("  /GHOST  "),
            SlashCommandAction::SetMode(ProxyMode::Ghost)
        );
        assert_eq!(
            parse_slash_command("/direct"),
            SlashCommandAction::SetMode(ProxyMode::Direct)
        );
        assert_eq!(
            parse_slash_command("/direct fix the borrow checker error in main.rs"),
            SlashCommandAction::DirectOnce("fix the borrow checker error in main.rs".into())
        );
        assert_eq!(parse_slash_command("/peek"), SlashCommandAction::Peek);
        assert_eq!(parse_slash_command("/undo"), SlashCommandAction::Undo);
        assert_eq!(
            parse_slash_command(r#"/pack promote "big boom" = 65ms hitstop + screen shake"#),
            SlashCommandAction::PackPromote {
                phrase: "big boom".into(),
                technical_spec: "65ms hitstop + screen shake".into(),
            }
        );
        assert!(matches!(
            parse_slash_command("/pack promote missing_equals"),
            SlashCommandAction::PackUsage(_)
        ));
        assert_eq!(
            parse_slash_command("/unknown_worker_cmd foo"),
            SlashCommandAction::NotACommand
        );
        assert_eq!(
            parse_slash_command("make ledge jumps feel less unfair"),
            SlashCommandAction::NotACommand
        );
    }

    #[test]
    fn recent_files_ring_dedups_relativizes_and_caps_at_three() {
        let cwd = PathBuf::from("/workspace/game");
        let mut ring = RecentFilesRing::new();
        ring.record(&cwd, Path::new("/workspace/game/src/a.rs"));
        ring.record(&cwd, Path::new("/workspace/game/src/b.rs"));
        ring.record(&cwd, Path::new("/workspace/game/src/c.rs"));
        ring.record(&cwd, Path::new("/workspace/game/src/d.rs"));
        assert_eq!(ring.items(), vec!["src/d.rs", "src/c.rs", "src/b.rs"]);

        // Re-touching an older file moves it back to the front without duplicating.
        ring.record(&cwd, Path::new("/workspace/game/src/b.rs"));
        assert_eq!(ring.items(), vec!["src/b.rs", "src/d.rs", "src/c.rs"]);
    }

    #[test]
    fn cancel_stashes_in_flight_turn_for_next_turn_recovery() {
        let mut session = SessionCoreState::new(PathBuf::from("/tmp/proj"), ProxyMode::Coach, None);
        session.begin_turn("less unfair ledge jumps", "adding 120ms coyote time");
        let aborted = session.record_cancel().expect("stashes aborted turn");
        assert_eq!(aborted.raw_input, "less unfair ledge jumps");
        assert!(session.in_flight_turn.is_none());
        assert_eq!(session.aborted_turn, Some(aborted));
    }
}
