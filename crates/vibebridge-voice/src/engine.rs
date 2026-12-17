//! Pluggable full-duplex voice engine contract (`VoiceSessionHandle`, `VoiceCommand`,
//! `VoiceEvent`, shared 5-tool schema/parser, and coach system-instruction builder).
//!
//! All 4 voice lanes (`gemini-live`, `grok-live` / `openai-realtime`, `local`, `local-duplex-ws`)
//! speak through this single channel-based actor interface so S6c's live ACP bridge and terminal
//! HUD remain 100% decoupled from provider wire details.

use crate::duplex::{DEFAULT_GRACE_WINDOW_MS, DEFAULT_SILENCE_TAIL_MS, EmphasisLevel};
use crate::env::{VoiceBackendKind, VoiceKeyStore};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use vibebridge_core::config::ProxyMode;
use vibebridge_core::packs::MergedPack;
use vibebridge_core::transpiler::{CleanWorkOrder, SlangMapping};

/// Configuration for launching a voice engine session.
#[derive(Debug, Clone)]
pub struct VoiceSessionConfig {
    pub backend: VoiceBackendKind,
    pub system_instruction: String,
    pub model: Option<String>,
    pub voice_name: Option<String>,
    pub endpoint_override: Option<String>,
    pub grace_ms: u64,
    pub silence_tail_ms: u64,
    pub vad_threshold_dbfs: f32,
    pub initial_mode: ProxyMode,
}

impl VoiceSessionConfig {
    #[must_use]
    pub fn new(backend: VoiceBackendKind, system_instruction: String) -> Self {
        Self {
            backend,
            system_instruction,
            model: None,
            voice_name: None,
            endpoint_override: None,
            grace_ms: DEFAULT_GRACE_WINDOW_MS,
            silence_tail_ms: DEFAULT_SILENCE_TAIL_MS,
            vad_threshold_dbfs: -34.0,
            initial_mode: ProxyMode::Coach,
        }
    }
}

/// Shared 5-tool action surface exposed identically to Gemini Live, Grok Voice,
/// OpenAI Realtime, and Local Duplex WS (`docs/voice-design.md` §3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "tool", rename_all = "snake_case")]
pub enum VoiceToolAction {
    DispatchWorkOrder {
        live_mirror: String,
        work_order: CleanWorkOrder,
        take_safety_checkpoint: bool,
        rollback_previous_turn: bool,
        surfaced_vocab_term: Option<String>,
        learned_slang: Option<SlangMapping>,
    },
    CancelActiveTurn {
        reason: String,
    },
    UndoLastTurn {
        reason: String,
    },
    SwitchMode {
        mode: ProxyMode,
    },
    PromoteSlang {
        phrase: String,
        technical_spec: String,
    },
}

/// Inbound tool invocation emitted by a full-duplex voice model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceToolCall {
    pub call_id: String,
    pub tool_name: String,
    pub action: VoiceToolAction,
}

/// Outbound asynchronous result sent back to the live voice model after ACP execution/dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceToolResult {
    pub call_id: String,
    pub tool_name: String,
    pub ok: bool,
    pub summary: String,
}

/// Commands flowing from the host (mic capture, keyboard HUD, ACP bridge) into the voice engine.
#[derive(Debug, Clone)]
pub enum VoiceCommand {
    /// Raw 16 kHz mono signed 16-bit little-endian PCM microphone frame.
    AudioChunkPcm16(Vec<u8>),
    /// Typed or injected text turn (works even when mic is muted!).
    TextPrompt(String),
    /// Manual turn commit (`[Enter]` or push-to-talk release).
    CommitTurn,
    /// Immediate barge-in / abort active playback or generation (`[Space]` / `[Esc]`).
    Interrupt,
    /// Speak a short coach utterance via local TTS (used by Local Cascade for Live Mirrors).
    SpeakText(String),
    /// Return an asynchronous tool call result to the live voice model.
    ToolResponse(VoiceToolResult),
    /// Non-blocking status update from the background ACP worker (e.g. "Worker finished editing main.rs").
    WorkerStatusUpdate { summary: String, is_active: bool },
    /// Cleanly close the voice backend connection/task.
    Shutdown,
}

/// Events emitted by any voice engine back to the host (speaker, HUD, ACP bridge).
#[derive(Debug, Clone)]
pub enum VoiceEvent {
    /// Engine is initialized and ready for audio.
    Connected {
        backend: VoiceBackendKind,
        model: String,
        summary: String,
    },
    /// 24 kHz mono signed 16-bit little-endian PCM bytes ready for `InterruptibleSpeaker`.
    AudioOutPcm24k(Vec<u8>),
    /// Immediate barge-in detected — host MUST kill/flush speaker playback in `<20ms`.
    InterruptPlayback { reason: String },
    /// Partial or final transcript of what the human spoke.
    UserTranscript { text: String, is_final: bool },
    /// Partial or final transcript of what the voice coach said.
    CoachTranscript { text: String, is_final: bool },
    /// Staging grace-window status update (for Local Cascade countdown HUD).
    StagingUpdate {
        buffered_text: String,
        remaining_ms: u64,
        emphasis: EmphasisLevel,
    },
    /// Local Cascade finished staging an utterance ready for VibeBridge's 3-lane ACP transpiler.
    LocalPromptReady {
        prompt: String,
        emphasis: EmphasisLevel,
        rollback_previous_turn: bool,
    },
    /// Cloud / Duplex model invoked one of the 5 VibeBridge ACP tools.
    ToolCall(Box<VoiceToolCall>),
    /// Coach finished speaking/streaming a turn.
    TurnComplete,
    /// Informational status line for the HUD (never contains secrets).
    Status(String),
    /// Non-fatal or fatal backend error (strictly redacted).
    Error(String),
}

/// Live handle to a running background voice engine actor.
pub struct VoiceSessionHandle {
    pub backend: VoiceBackendKind,
    pub cmd_tx: mpsc::Sender<VoiceCommand>,
    pub event_rx: mpsc::Receiver<VoiceEvent>,
}

/// Canonical JSON Schema definitions for the 5 VibeBridge live voice tools.
///
/// Returned as a list of `(name, description, parameters_json_schema)` tuples so
/// Gemini Live (`functionDeclarations`) and Grok/OpenAI Realtime (`tools`) stay 100% in sync.
#[must_use]
pub fn shared_voice_tool_defs() -> Vec<(&'static str, &'static str, Value)> {
    vec![
        (
            "dispatch_work_order",
            "Transpile the user's spoken request into a crisp, stack-grounded CleanWorkOrder and dispatch it asynchronously to the wrapped ACP coding worker while showing/speaking a 1-line Live Mirror.",
            json!({
                "type": "object",
                "properties": {
                    "live_mirror": {
                        "type": "string",
                        "description": "One punchy sentence confirming what we are dispatching, casually weaving in at most ONE real engineering term in plain English."
                    },
                    "objective": {
                        "type": "string",
                        "description": "One-sentence engineering goal grounded in the repo stack."
                    },
                    "target_files_or_modules": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Likely files or modules from repo_radar."
                    },
                    "technical_spec": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Concrete bullet points translating sensory/chaotic language into engineering mechanics."
                    },
                    "guardrails_and_constants": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Numeric tuning constants, constraints, or safety rails."
                    },
                    "verification_criteria": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "How the coding worker should verify the change."
                    },
                    "take_safety_checkpoint": {
                        "type": "boolean",
                        "description": "True when VibeBridge should capture a non-destructive Shadow Git checkpoint first."
                    },
                    "rollback_previous_turn": {
                        "type": "boolean",
                        "description": "True if the user rejected the last edit and wants to roll back before applying the new direction."
                    },
                    "terse_execution_only": {
                        "type": "boolean",
                        "description": "True to tell the coding worker to keep responses brief and code-focused."
                    },
                    "surfaced_vocab_term": {
                        "type": "string",
                        "description": "Optional single engineering term taught in live_mirror (Rule of One)."
                    },
                    "learned_slang_phrase": {
                        "type": "string",
                        "description": "Optional personal slang phrase spoken by the user to remember."
                    },
                    "learned_slang_spec": {
                        "type": "string",
                        "description": "Technical meaning of learned_slang_phrase."
                    }
                },
                "required": [
                    "live_mirror",
                    "objective",
                    "technical_spec",
                    "take_safety_checkpoint",
                    "rollback_previous_turn",
                    "terse_execution_only"
                ]
            }),
        ),
        (
            "cancel_active_turn",
            "Immediately abort the currently running coding worker turn (ACP session/cancel) when the user barges in saying STOP, WAIT NO, or changes their mind mid-flight.",
            json!({
                "type": "object",
                "properties": {
                    "reason": {
                        "type": "string",
                        "description": "Brief summary of why the user cancelled."
                    }
                },
                "required": ["reason"]
            }),
        ),
        (
            "undo_last_turn",
            "Instantly restore the workspace to the latest non-destructive Shadow Git checkpoint when the user says undo, revert, roll back, or hates the last result.",
            json!({
                "type": "object",
                "properties": {
                    "reason": {
                        "type": "string",
                        "description": "Brief summary of what is being reverted."
                    }
                },
                "required": ["reason"]
            }),
        ),
        (
            "switch_mode",
            "Switch VibeBridge interaction mode between coach (1-line Live Mirror + vocab teaching), ghost (silent transpilation), and direct (raw passthrough).",
            json!({
                "type": "object",
                "properties": {
                    "mode": {
                        "type": "string",
                        "enum": ["coach", "ghost", "direct"]
                    }
                },
                "required": ["mode"]
            }),
        ),
        (
            "promote_slang",
            "Save a personal slang mapping into the workspace's .vibe/pack.toml so the whole team shares it.",
            json!({
                "type": "object",
                "properties": {
                    "phrase": { "type": "string" },
                    "technical_spec": { "type": "string" }
                },
                "required": ["phrase", "technical_spec"]
            }),
        ),
    ]
}

/// Parses a provider tool call (`name` + JSON `args`) into a strongly typed `VoiceToolCall`.
pub fn parse_voice_tool_call(
    call_id: impl Into<String>,
    tool_name: &str,
    args: &Value,
) -> Result<VoiceToolCall> {
    let call_id = call_id.into();
    let get_str = |key: &str| -> String {
        args.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    let get_opt_str = |key: &str| -> Option<String> {
        let s = get_str(key);
        if s.is_empty() { None } else { Some(s) }
    };
    let get_str_vec = |key: &str| -> Vec<String> {
        args.get(key)
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    };
    let get_bool = |key: &str, default: bool| -> bool {
        args.get(key).and_then(Value::as_bool).unwrap_or(default)
    };

    let action = match tool_name {
        "dispatch_work_order" => {
            let objective = get_str("objective");
            anyhow::ensure!(
                !objective.is_empty(),
                "dispatch_work_order missing non-empty `objective`"
            );
            let live_mirror = get_opt_str("live_mirror").unwrap_or_else(|| objective.clone());
            let mut technical_spec = get_str_vec("technical_spec");
            if technical_spec.is_empty() {
                technical_spec.push(objective.clone());
            }
            let learned_slang = match (
                get_opt_str("learned_slang_phrase"),
                get_opt_str("learned_slang_spec"),
            ) {
                (Some(phrase), Some(technical_spec)) => Some(SlangMapping {
                    phrase,
                    technical_spec,
                }),
                _ => None,
            };
            VoiceToolAction::DispatchWorkOrder {
                live_mirror,
                work_order: CleanWorkOrder {
                    objective,
                    target_files_or_modules: get_str_vec("target_files_or_modules"),
                    technical_spec,
                    guardrails_and_constants: get_str_vec("guardrails_and_constants"),
                    verification_criteria: get_str_vec("verification_criteria"),
                    terse_execution_only: get_bool("terse_execution_only", true),
                },
                take_safety_checkpoint: get_bool("take_safety_checkpoint", true),
                rollback_previous_turn: get_bool("rollback_previous_turn", false),
                surfaced_vocab_term: get_opt_str("surfaced_vocab_term"),
                learned_slang,
            }
        }
        "cancel_active_turn" => VoiceToolAction::CancelActiveTurn {
            reason: get_opt_str("reason").unwrap_or_else(|| "user interrupted".into()),
        },
        "undo_last_turn" => VoiceToolAction::UndoLastTurn {
            reason: get_opt_str("reason").unwrap_or_else(|| "user requested undo".into()),
        },
        "switch_mode" => {
            let mode_str = get_str("mode");
            let mode: ProxyMode = mode_str
                .parse()
                .with_context(|| format!("invalid mode '{mode_str}' in switch_mode tool call"))?;
            VoiceToolAction::SwitchMode { mode }
        }
        "promote_slang" => {
            let phrase = get_str("phrase");
            let technical_spec = get_str("technical_spec");
            anyhow::ensure!(
                !phrase.is_empty() && !technical_spec.is_empty(),
                "promote_slang requires both `phrase` and `technical_spec`"
            );
            VoiceToolAction::PromoteSlang {
                phrase,
                technical_spec,
            }
        }
        other => bail!("unknown voice tool '{other}'"),
    };

    Ok(VoiceToolCall {
        call_id,
        tool_name: tool_name.to_string(),
        action,
    })
}

/// Builds the full-duplex VibeBridge Voice Coach system instruction grounded in
/// the current workspace radar, merged domain packs, and Faded Scaffolding vocabulary.
#[must_use]
pub fn build_voice_coach_instruction(
    repo_radar_xml: &str,
    merged_pack: &MergedPack,
    active_vocab_terms: &[String],
    mode: ProxyMode,
) -> String {
    let mut lingo_lines = String::new();
    for (k, v) in merged_pack.lingo.iter().take(24) {
        lingo_lines.push_str(&format!("- \"{k}\" => {v}\n"));
    }
    if lingo_lines.is_empty() {
        lingo_lines.push_str("- (none yet)\n");
    }

    let vocab_list = if active_vocab_terms.is_empty() {
        "(none — focus on crisp engineering execution)".to_string()
    } else {
        active_vocab_terms
            .iter()
            .take(12)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ")
    };

    format!(
        "You are VibeBridge Voice — a fast, friendly, ultra-concise full-duplex voice coach and \
         prompt transpiler sitting between a human vibecoder and their downstream coding agent.\n\
         \n\
         OPERATING RULES:\n\
         1. SURVIVE CHAOS & BARGE-IN: The user may speak fast, yell enthusiastically, pause mid-thought, \
            or change their mind 1 second later (\"wait no!\", \"scratch that\", \"actually make it red\"). \
            NEVER lecture, NEVER read code aloud, and NEVER dispatch until their intent is clear.\n\
         2. ULTRA-TERSE VOICE REPLIES: Keep spoken responses to 1 short punchy sentence (under 15 words). \
            Confirm what you're dispatching, casually weaving in at most ONE real engineering term \
            (Rule of One) when in `coach` mode.\n\
         3. RESPECT VOCAL ENERGY: When the user sounds loud, emphatic, or frustrated, apply bold 2x-5x \
            changes (never timid 10% nudges) and keep tone calm, energetic, and supportive.\n\
         4. USE TOOLS IMMEDIATELY:\n\
            - Call `dispatch_work_order` once the user has a concrete edit/feature request.\n\
            - Call `cancel_active_turn` the instant the user yells STOP / WAIT / ABORT while a worker runs.\n\
            - Call `undo_last_turn` immediately if they say undo / revert / rollback / \"go back\".\n\
            - Call `switch_mode` if they ask for coach, ghost, or direct mode.\n\
            - Call `promote_slang` when they say to save a slang phrase to the project pack.\n\
         5. CURRENT MODE: {mode}\n\
         \n\
         ACTIVE WORKSPACE RADAR:\n{repo_radar_xml}\n\
         \n\
         ACTIVE DOMAIN PACKS: [{}]\n\
         KNOWN SLANG / LINGO:\n{lingo_lines}\n\
         VOCAB CURRICULUM (pick at most ONE naturally when relevant): {vocab_list}\n",
        merged_pack.active_pack_names.join(", "),
    )
}

/// Strips any occurrence of a raw secret from error/status strings before logging or displaying.
#[must_use]
pub fn sanitize_secret(message: &str, secret: &str) -> String {
    if secret.is_empty() {
        return message.to_string();
    }
    message.replace(secret, "<redacted>")
}

/// Spawns the configured voice engine actor using discovered credentials & local endpoints.
pub async fn spawn_voice_engine(
    config: VoiceSessionConfig,
    keys: &VoiceKeyStore,
) -> Result<VoiceSessionHandle> {
    match config.backend {
        VoiceBackendKind::GeminiLive => {
            let api_key = keys.gemini_api_key.clone().ok_or_else(|| {
                anyhow::anyhow!(
                    "GEMINI_API_KEY not configured for `gemini-live`. Run `vibebridge voice setup --gemini` \
                     (free starter tier at https://aistudio.google.com/apikey) or pass `--voice-backend local`."
                )
            })?;
            crate::gemini_live::spawn_gemini_live(config, api_key).await
        }
        VoiceBackendKind::GrokLive => {
            let api_key = keys.xai_api_key.clone().ok_or_else(|| {
                anyhow::anyhow!(
                    "XAI_API_KEY not configured for `grok-live`. Run `vibebridge voice setup --xai` \
                     (https://console.x.ai) or pass `--voice-backend gemini-live` / `--voice-backend local`."
                )
            })?;
            crate::realtime_ws::spawn_realtime_ws(config, Some(api_key), None).await
        }
        VoiceBackendKind::OpenAiRealtime => {
            let api_key = keys.openai_api_key.clone().ok_or_else(|| {
                anyhow::anyhow!(
                    "OPENAI_API_KEY not configured for `openai-realtime`. Run `vibebridge voice setup --openai` \
                     or pass `--voice-backend gemini-live` / `--voice-backend local`."
                )
            })?;
            crate::realtime_ws::spawn_realtime_ws(config, Some(api_key), None).await
        }
        VoiceBackendKind::LocalDuplexWs => {
            let ws_url = config
                .endpoint_override
                .clone()
                .or_else(|| keys.local_duplex_ws_url.clone())
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "VIBEBRIDGE_LOCAL_VOICE_WS not set for `local-duplex-ws`. Run \
                         `vibebridge voice setup --local-ws ws://127.0.0.1:8998`."
                    )
                })?;
            crate::realtime_ws::spawn_realtime_ws(config, None, Some(ws_url)).await
        }
        VoiceBackendKind::LocalCascade => {
            crate::local_cascade::spawn_local_cascade(config, keys).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_tool_defs_and_parser_cover_all_five_tools() {
        let defs = shared_voice_tool_defs();
        assert_eq!(defs.len(), 5);

        let dispatch = parse_voice_tool_call(
            "call_1",
            "dispatch_work_order",
            &json!({
                "live_mirror": "Adding 120ms coyote time so jumps feel forgiving.",
                "objective": "Add 120ms coyote time grace window to player jumping",
                "target_files_or_modules": ["src/player.rs"],
                "technical_spec": ["Track grounded_grace_timer = 0.12s"],
                "guardrails_and_constants": ["COYOTE_TIME_SECS = 0.12"],
                "verification_criteria": ["cargo test"],
                "take_safety_checkpoint": true,
                "rollback_previous_turn": false,
                "terse_execution_only": true,
                "surfaced_vocab_term": "coyote time",
                "learned_slang_phrase": "sticky ledges",
                "learned_slang_spec": "120ms coyote time grace window"
            }),
        )
        .unwrap();
        assert_eq!(dispatch.call_id, "call_1");
        match dispatch.action {
            VoiceToolAction::DispatchWorkOrder {
                live_mirror,
                work_order,
                surfaced_vocab_term,
                learned_slang,
                ..
            } => {
                assert!(live_mirror.contains("coyote time"));
                assert_eq!(work_order.target_files_or_modules, vec!["src/player.rs"]);
                assert_eq!(surfaced_vocab_term.as_deref(), Some("coyote time"));
                assert_eq!(
                    learned_slang.as_ref().map(|s| s.phrase.as_str()),
                    Some("sticky ledges")
                );
            }
            other => panic!("unexpected action: {other:?}"),
        }

        let cancel =
            parse_voice_tool_call("c2", "cancel_active_turn", &json!({"reason": "stop"})).unwrap();
        assert!(matches!(
            cancel.action,
            VoiceToolAction::CancelActiveTurn { .. }
        ));

        let undo =
            parse_voice_tool_call("c3", "undo_last_turn", &json!({"reason": "garbanzo"})).unwrap();
        assert!(matches!(undo.action, VoiceToolAction::UndoLastTurn { .. }));

        let mode = parse_voice_tool_call("c4", "switch_mode", &json!({"mode": "ghost"})).unwrap();
        assert_eq!(
            mode.action,
            VoiceToolAction::SwitchMode {
                mode: ProxyMode::Ghost
            }
        );

        let slang = parse_voice_tool_call(
            "c5",
            "promote_slang",
            &json!({"phrase": "juicy", "technical_spec": "hitstop + camera shake"}),
        )
        .unwrap();
        assert!(matches!(slang.action, VoiceToolAction::PromoteSlang { .. }));
    }

    #[test]
    fn sanitize_secret_strips_api_key_from_errors() {
        let secret = "AIzaSyVerySecretKey999";
        let err = format!("WS failed at wss://example.com/ws?key={secret}: 403");
        let clean = sanitize_secret(&err, secret);
        assert!(!clean.contains(secret));
        assert!(clean.contains("<redacted>"));
    }
}
