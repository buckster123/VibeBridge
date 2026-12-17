//! Pure-Rust full-duplex barge-in, prosody emphasis, and interruptible grace-window state machine.
//!
//! Designed specifically for high-energy / chaotic voice prompting ("xQc mode"):
//! - Never cuts off mid-thought during brief pauses.
//! - Holds a configurable Staging grace window (default 1200ms) where speaking again merges
//!   a correction or cancels completely with ZERO worker tokens spent.
//! - Mid-flight barge-in during ACP worker execution flushes speaker playback (<20ms) and
//!   emits an immediate ACP `session/cancel` + optional Shadow Git undo trigger.

use std::time::Duration;

/// Default grace window before dispatching a newly finished spoken utterance to the worker.
pub const DEFAULT_GRACE_WINDOW_MS: u64 = 1200;

/// Default silence tail required in continuous VAD mode before ending an utterance.
pub const DEFAULT_SILENCE_TAIL_MS: u64 = 650;

/// Acoustic prosody emphasis bucket attached to transpiled voice prompts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmphasisLevel {
    Normal,
    /// Raised volume / fast clipped peaks -> annotate `[emphasis: high]` for 2x–5x scale cues.
    High,
    /// Shouting / sharp transient barge-in energy.
    Urgent,
}

impl EmphasisLevel {
    #[must_use]
    pub const fn prompt_tag(self) -> Option<&'static str> {
        match self {
            Self::Normal => None,
            Self::High => Some("[emphasis: high]"),
            Self::Urgent => Some("[emphasis: high, urgent]"),
        }
    }
}

/// Per-frame acoustic measurements computed over signed 16-bit mono PCM samples.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameMetrics {
    /// Root-mean-square normalized amplitude in `[0.0, 1.0]`.
    pub rms: f32,
    /// Decibels relative to full scale (`-96.0` = silence, `0.0` = full-scale clip).
    pub dbfs: f32,
    /// Peak absolute normalized sample in `[0.0, 1.0]`.
    pub peak: f32,
}

/// Computes `FrameMetrics` from a slice of little-endian 16-bit PCM bytes (`s16le`).
#[must_use]
pub fn analyze_pcm16_le(bytes: &[u8]) -> FrameMetrics {
    let samples = bytes.len() / 2;
    if samples == 0 {
        return FrameMetrics {
            rms: 0.0,
            dbfs: -96.0,
            peak: 0.0,
        };
    }

    let mut sum_sq = 0.0f64;
    let mut peak = 0.0f32;
    let (chunks, _) = bytes.as_chunks::<2>();
    for chunk in chunks {
        let sample = i16::from_le_bytes(*chunk);
        let norm = (f32::from(sample) / 32768.0).abs();
        if norm > peak {
            peak = norm;
        }
        let d = f64::from(norm);
        sum_sq += d * d;
    }

    let rms = (sum_sq / samples as f64).sqrt() as f32;
    let dbfs = if rms <= 1e-5 {
        -96.0
    } else {
        (20.0 * rms.log10()).clamp(-96.0, 0.0)
    };
    FrameMetrics { rms, dbfs, peak }
}

/// Classifies overall utterance emphasis from its peak and average speech dBFS.
#[must_use]
pub fn classify_emphasis(avg_speech_dbfs: f32, peak_dbfs: f32) -> EmphasisLevel {
    if peak_dbfs >= -3.5 && avg_speech_dbfs >= -12.0 {
        EmphasisLevel::Urgent
    } else if avg_speech_dbfs >= -16.0 || peak_dbfs >= -6.0 {
        EmphasisLevel::High
    } else {
        EmphasisLevel::Normal
    }
}

/// Returns true if the spoken phrase is a pure cancel/abort ("wait no", "never mind", "scratch that").
#[must_use]
pub fn is_cancel_phrase(text: &str) -> bool {
    let lower = normalize_spoken(text);
    const EXACT_OR_SHORT: &[&str] = &[
        "cancel",
        "stop",
        "abort",
        "never mind",
        "nevermind",
        "forget it",
        "scratch that",
        "wait stop",
        "wait no",
        "hold on",
        "nope cancel",
    ];
    if EXACT_OR_SHORT.contains(&lower.as_str()) {
        return true;
    }
    (lower.starts_with("never mind")
        || lower.starts_with("nevermind")
        || lower.starts_with("scratch that")
        || lower.starts_with("cancel that"))
        && lower.split_whitespace().count() <= 5
}

/// Returns true if the spoken phrase explicitly demands an immediate Shadow Git rollback.
#[must_use]
pub fn is_instant_undo_phrase(text: &str) -> bool {
    let lower = normalize_spoken(text);
    let wants_undo = lower.contains("undo")
        || lower.contains("roll back")
        || lower.contains("rollback")
        || lower == "garbanzo"
        || lower.starts_with("garbanzo undo")
        || lower.starts_with("garbanzo go back");
    let has_replacement = lower.contains("instead")
        || lower.contains("and make")
        || lower.contains("and do")
        || lower.contains("replace it");
    wants_undo && !has_replacement
}

/// Returns true if the spoken follow-up starts with a correction cue ("wait no, make it red").
#[must_use]
pub fn is_correction_override(text: &str) -> bool {
    let lower = normalize_spoken(text);
    lower.starts_with("wait no")
        || lower.starts_with("no wait")
        || lower.starts_with("actually no")
        || lower.starts_with("scratch that")
        || lower.starts_with("forget that")
        || lower.starts_with("nope ")
}

fn normalize_spoken(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c.is_whitespace() {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Current phase of the full-duplex voice controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceState {
    /// Mic idle (waiting for speech activity or push-to-talk).
    Idle,
    /// Actively capturing human speech (with optional prior staged text being amended).
    Listening { amending: Option<String> },
    /// Utterance finished; counting down grace window before dispatching to the coding worker.
    Staging {
        transcript: String,
        emphasis: EmphasisLevel,
        remaining_ms: u64,
    },
    /// Prompt dispatched to the ACP coding worker; mic remains ready for instant barge-in!
    Dispatched { dispatched_text: String },
    /// Mid-flight barge-in triggered: flushing speaker audio and cancelling active ACP worker turn.
    Interrupting,
}

/// Input events feeding the pure `DuplexController` state machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DuplexEvent {
    /// Human started speaking (from server VAD, local energy VAD, or PTT press).
    SpeechStarted,
    /// Human completed a spoken utterance with its transcript and acoustic emphasis.
    UtteranceFinalized {
        transcript: String,
        emphasis: EmphasisLevel,
    },
    /// Monotonic tick advancing grace-window countdown timers.
    Tick { elapsed: Duration },
    /// User pressed `[Enter]` to skip the remaining grace window and send immediately.
    ForceDispatchNow,
    /// User pressed `[Esc]` or triggered manual interrupt/cancel.
    ManualCancel,
    /// Wrapped ACP worker finished executing the dispatched turn.
    WorkerTurnFinished,
}

/// Side-effect commands emitted by `DuplexController` for the runtime/HUD/ACP bridge to execute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DuplexAction {
    /// Immediately flush/kill active speaker audio playback (`<20ms` barge-in silence).
    FlushPlayback,
    /// Show/speak the staged utterance + countdown in the HUD while awaiting grace expiry.
    ShowStaging {
        transcript: String,
        emphasis: EmphasisLevel,
        grace_ms: u64,
    },
    /// Staged utterance was cancelled or amended before touching the worker (0 worker tokens).
    StagedCleared { reason: String },
    /// Dispatch the finalized (and emphasis-annotated) prompt to VibeBridge + the ACP worker!
    DispatchPrompt { prompt: String },
    /// Immediately fire ACP `session/cancel` to stop the running worker turn cleanly.
    CancelActiveWorkerTurn { reason: String },
    /// Immediately trigger local Shadow Git `restore_latest()` (0 worker tokens).
    UndoLastCheckpoint { reason: String },
}

/// Pure-Rust duplex state machine coordinating barge-in, grace-window amendments, and worker interrupts.
#[derive(Debug, Clone)]
pub struct DuplexController {
    state: VoiceState,
    grace_window_ms: u64,
}

impl DuplexController {
    /// Creates a new controller with the given staging grace window (`0` = instant dispatch).
    #[must_use]
    pub fn new(grace_window_ms: u64) -> Self {
        Self {
            state: VoiceState::Idle,
            grace_window_ms,
        }
    }

    #[must_use]
    pub fn state(&self) -> &VoiceState {
        &self.state
    }

    /// Applies one `DuplexEvent` and returns the ordered list of `DuplexAction`s to perform.
    pub fn handle(&mut self, event: DuplexEvent) -> Vec<DuplexAction> {
        match event {
            DuplexEvent::SpeechStarted => self.on_speech_started(),
            DuplexEvent::UtteranceFinalized {
                transcript,
                emphasis,
            } => self.on_utterance_finalized(transcript, emphasis),
            DuplexEvent::Tick { elapsed } => self.on_tick(elapsed),
            DuplexEvent::ForceDispatchNow => self.on_force_dispatch(),
            DuplexEvent::ManualCancel => self.on_manual_cancel(),
            DuplexEvent::WorkerTurnFinished => {
                if matches!(
                    self.state,
                    VoiceState::Dispatched { .. } | VoiceState::Interrupting
                ) {
                    self.state = VoiceState::Idle;
                }
                Vec::new()
            }
        }
    }

    fn on_speech_started(&mut self) -> Vec<DuplexAction> {
        let mut actions = vec![DuplexAction::FlushPlayback];
        match self.state.clone() {
            VoiceState::Idle => {
                self.state = VoiceState::Listening { amending: None };
            }
            VoiceState::Listening { .. } => {}
            VoiceState::Staging { transcript, .. } => {
                // User had a second thought inside the grace window -> zero worker tokens wasted!
                actions.push(DuplexAction::StagedCleared {
                    reason: "barge-in during grace window; listening for amendment or cancel"
                        .into(),
                });
                self.state = VoiceState::Listening {
                    amending: Some(transcript),
                };
            }
            VoiceState::Dispatched { .. } => {
                // Mid-flight worker barge-in -> cancel active ACP turn immediately and listen!
                actions.push(DuplexAction::CancelActiveWorkerTurn {
                    reason: "human barged in mid-execution".into(),
                });
                self.state = VoiceState::Listening { amending: None };
            }
            VoiceState::Interrupting => {
                self.state = VoiceState::Listening { amending: None };
            }
        }
        actions
    }

    fn on_utterance_finalized(
        &mut self,
        raw_transcript: String,
        emphasis: EmphasisLevel,
    ) -> Vec<DuplexAction> {
        let cleaned = raw_transcript.trim().to_string();
        let amending = match &self.state {
            VoiceState::Listening { amending } => amending.clone(),
            _ => None,
        };

        if cleaned.is_empty() {
            self.state = VoiceState::Idle;
            return Vec::new();
        }

        // Instant pure cancel ("wait no", "never mind", "scratch that")!
        if is_cancel_phrase(&cleaned) {
            let mut actions = vec![DuplexAction::FlushPlayback];
            if matches!(self.state, VoiceState::Dispatched { .. }) {
                actions.push(DuplexAction::CancelActiveWorkerTurn {
                    reason: format!("spoken cancel: \"{cleaned}\""),
                });
            } else {
                actions.push(DuplexAction::StagedCleared {
                    reason: format!("cancelled before dispatch: \"{cleaned}\""),
                });
            }
            self.state = VoiceState::Idle;
            return actions;
        }

        // Instant boomer-proof Shadow Git undo ("garbanzo, undo!", "rollback")!
        if is_instant_undo_phrase(&cleaned) {
            let mut actions = vec![DuplexAction::FlushPlayback];
            if matches!(self.state, VoiceState::Dispatched { .. }) {
                actions.push(DuplexAction::CancelActiveWorkerTurn {
                    reason: "cancelling worker before undo".into(),
                });
            }
            actions.push(DuplexAction::UndoLastCheckpoint { reason: cleaned });
            self.state = VoiceState::Idle;
            return actions;
        }

        // Merge with prior staged text if the user barged in during the grace window.
        let combined = match amending {
            Some(prior) => {
                if is_correction_override(&cleaned) {
                    format!("Correction replacing earlier idea ({prior}): {cleaned}")
                } else {
                    format!("{prior} — {cleaned}")
                }
            }
            None => cleaned,
        };

        if self.grace_window_ms == 0 {
            let prompt = format_prompt_with_emphasis(&combined, emphasis);
            self.state = VoiceState::Dispatched {
                dispatched_text: prompt.clone(),
            };
            return vec![DuplexAction::DispatchPrompt { prompt }];
        }

        self.state = VoiceState::Staging {
            transcript: combined.clone(),
            emphasis,
            remaining_ms: self.grace_window_ms,
        };
        vec![DuplexAction::ShowStaging {
            transcript: combined,
            emphasis,
            grace_ms: self.grace_window_ms,
        }]
    }

    fn on_tick(&mut self, elapsed: Duration) -> Vec<DuplexAction> {
        let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        if let VoiceState::Staging {
            transcript,
            emphasis,
            remaining_ms,
        } = &mut self.state
        {
            *remaining_ms = remaining_ms.saturating_sub(elapsed_ms);
            if *remaining_ms == 0 {
                let prompt = format_prompt_with_emphasis(transcript, *emphasis);
                self.state = VoiceState::Dispatched {
                    dispatched_text: prompt.clone(),
                };
                return vec![DuplexAction::DispatchPrompt { prompt }];
            }
        }
        Vec::new()
    }

    fn on_force_dispatch(&mut self) -> Vec<DuplexAction> {
        if let VoiceState::Staging {
            transcript,
            emphasis,
            ..
        } = self.state.clone()
        {
            let prompt = format_prompt_with_emphasis(&transcript, emphasis);
            self.state = VoiceState::Dispatched {
                dispatched_text: prompt.clone(),
            };
            return vec![DuplexAction::DispatchPrompt { prompt }];
        }
        Vec::new()
    }

    fn on_manual_cancel(&mut self) -> Vec<DuplexAction> {
        let mut actions = vec![DuplexAction::FlushPlayback];
        match self.state {
            VoiceState::Staging { .. } | VoiceState::Listening { .. } => {
                actions.push(DuplexAction::StagedCleared {
                    reason: "manual Esc cancel".into(),
                });
                self.state = VoiceState::Idle;
            }
            VoiceState::Dispatched { .. } => {
                actions.push(DuplexAction::CancelActiveWorkerTurn {
                    reason: "manual Esc cancel".into(),
                });
                self.state = VoiceState::Interrupting;
            }
            VoiceState::Idle | VoiceState::Interrupting => {
                self.state = VoiceState::Idle;
            }
        }
        actions
    }
}

fn format_prompt_with_emphasis(text: &str, emphasis: EmphasisLevel) -> String {
    match emphasis.prompt_tag() {
        Some(tag) => format!("{tag} {text}"),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grace_window_amendment_merges_mind_change_with_zero_wasted_dispatches() {
        let mut ctrl = DuplexController::new(1200);

        // User says "make the crystal ice blue"
        ctrl.handle(DuplexEvent::SpeechStarted);
        let staged = ctrl.handle(DuplexEvent::UtteranceFinalized {
            transcript: "make the crystal ice blue".into(),
            emphasis: EmphasisLevel::Normal,
        });
        assert!(matches!(staged[0], DuplexAction::ShowStaging { .. }));

        // 700ms later (still inside grace window!), user changes mind!
        assert!(
            ctrl.handle(DuplexEvent::Tick {
                elapsed: Duration::from_millis(700)
            })
            .is_empty()
        );
        let barge = ctrl.handle(DuplexEvent::SpeechStarted);
        assert!(barge.contains(&DuplexAction::FlushPlayback));
        assert!(matches!(barge[1], DuplexAction::StagedCleared { .. }));

        // User yells correction with high emphasis!
        ctrl.handle(DuplexEvent::UtteranceFinalized {
            transcript: "wait no make it molten lava red".into(),
            emphasis: EmphasisLevel::High,
        });

        // Grace window finishes -> dispatches ONE clean corrected prompt with [emphasis: high]!
        let dispatched = ctrl.handle(DuplexEvent::Tick {
            elapsed: Duration::from_millis(1200),
        });
        assert_eq!(dispatched.len(), 1);
        match &dispatched[0] {
            DuplexAction::DispatchPrompt { prompt } => {
                assert!(prompt.starts_with("[emphasis: high]"));
                assert!(prompt.contains("Correction replacing earlier idea"));
                assert!(prompt.contains("molten lava red"));
            }
            other => panic!("expected DispatchPrompt, got {other:?}"),
        }
    }

    #[test]
    fn mid_flight_barge_in_cancels_worker_and_garbanzo_undo_triggers_shadow_rollback() {
        let mut ctrl = DuplexController::new(0);
        ctrl.handle(DuplexEvent::SpeechStarted);
        let d = ctrl.handle(DuplexEvent::UtteranceFinalized {
            transcript: "mega cook a dash".into(),
            emphasis: EmphasisLevel::Urgent,
        });
        assert!(matches!(d[0], DuplexAction::DispatchPrompt { .. }));
        assert!(matches!(ctrl.state(), VoiceState::Dispatched { .. }));

        // Mid-flight speech triggers immediate playback flush + ACP session/cancel!
        let interrupt = ctrl.handle(DuplexEvent::SpeechStarted);
        assert!(interrupt.contains(&DuplexAction::FlushPlayback));
        assert!(
            interrupt
                .iter()
                .any(|a| matches!(a, DuplexAction::CancelActiveWorkerTurn { .. }))
        );

        // User yells "garbanzo, undo!" -> fires UndoLastCheckpoint locally (0 worker tokens)!
        let undo = ctrl.handle(DuplexEvent::UtteranceFinalized {
            transcript: "GARBANZO, undo!".into(),
            emphasis: EmphasisLevel::Urgent,
        });
        assert!(
            undo.iter()
                .any(|a| matches!(a, DuplexAction::UndoLastCheckpoint { .. }))
        );
        assert_eq!(ctrl.state(), &VoiceState::Idle);
    }

    #[test]
    fn pcm16_analyzer_distinguishes_silence_normal_and_loud_shouting() {
        let silence = vec![0u8; 640];
        let m_sil = analyze_pcm16_le(&silence);
        assert!(m_sil.dbfs <= -90.0);

        let mut loud = Vec::with_capacity(640);
        for i in 0..320 {
            let val: i16 = if i % 2 == 0 { 28_000 } else { -28_000 };
            loud.extend_from_slice(&val.to_le_bytes());
        }
        let m_loud = analyze_pcm16_le(&loud);
        assert!(m_loud.dbfs > -5.0);
        assert_eq!(
            classify_emphasis(m_loud.dbfs, m_loud.dbfs),
            EmphasisLevel::Urgent
        );
    }
}
