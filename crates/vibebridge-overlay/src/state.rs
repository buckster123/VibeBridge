//! Pure state, 4-band audio energy extractor, 64-byte WGSL uniform layout (`OrbUniforms`),
//! and UI action types shared between the OS main-thread `eframe` overlay and the background
//! tokio voice/ACP runtime (`docs/overlay-design.md`).

use bytemuck::{Pod, Zeroable};
use std::collections::VecDeque;
use vibebridge_core::config::ProxyMode;

/// Visual & behavioral phase driving the WGSL orb palette, ripples, and status pill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OverlayPhase {
    #[default]
    Idle,
    Listening,
    Staging,
    CoachSpeaking,
    WorkerCooking,
    Interrupting,
}

impl OverlayPhase {
    /// Numeric phase ID passed in `OrbUniforms.state_params.x` (`shaders/orb.wgsl`).
    #[must_use]
    pub const fn shader_id(self) -> f32 {
        match self {
            Self::Idle => 0.0,
            Self::Listening => 1.0,
            Self::Staging => 2.0,
            Self::CoachSpeaking => 3.0,
            Self::WorkerCooking => 4.0,
            Self::Interrupting => 5.0,
        }
    }

    /// Short human-readable badge shown in the Boomer Control Drawer header.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Idle => "IDLE",
            Self::Listening => "LISTENING",
            Self::Staging => "STAGING",
            Self::CoachSpeaking => "SPEAKING",
            Self::WorkerCooking => "COOKING",
            Self::Interrupting => "BARGE-IN",
        }
    }

    /// Accent RGB triple `[r, g, b]` in `0..=255` matching the WGSL orb palette.
    #[must_use]
    pub const fn accent_rgb(self) -> [u8; 3] {
        match self {
            Self::Idle => [124, 134, 255],         // serene indigo
            Self::Listening => [56, 224, 255],     // electric cyan
            Self::Staging => [255, 188, 66],       // warm amber countdown
            Self::CoachSpeaking => [94, 234, 212], // luminous aqua-teal
            Self::WorkerCooking => [74, 222, 128], // emerald pulse
            Self::Interrupting => [255, 84, 112],  // crisp crimson flash
        }
    }
}

/// 1:1 GUI actions mirroring every TUI hotkey plus boomer-proof Setup actions.
#[derive(Clone, PartialEq, Eq)]
pub enum OverlayAction {
    /// `[Space]` — instant `<20ms` cut of coach playback, or toggle mic mute when idle.
    SpaceInterruptOrMute,
    /// `[Enter]` — commit current capture or skip remaining 1.2s staging countdown immediately.
    EnterDispatchNow,
    /// `[Esc]` — hard cancel running ACP worker (`session/cancel`) + clear staged prompt + cut audio.
    EscCancelAll,
    /// `[u]` — restore latest non-destructive Shadow Git checkpoint immediately (0 worker tokens).
    UndoCheckpoint,
    /// Explicitly switch VibeBridge mode (`coach` | `ghost` | `direct`).
    SetMode(ProxyMode),
    /// `[m]` — cycle mode (`coach` -> `ghost` -> `direct`).
    CycleMode,
    /// `[y]` — approve pending worker tool permission request.
    ApprovePermission,
    /// `[n]` — deny pending worker tool permission request.
    DenyPermission,
    /// `[t]` — send a typed prompt (or `/slash` command) from the floating widget.
    TypedPrompt(String),
    /// Toggle bare-laptop echo-guard vs open headphones barge-in mode.
    ToggleHeadphones,
    /// Save an API key from the GUI Setup tab into `chmod 0600 ~/.config/vibebridge/env`.
    SaveApiKey { env_key: String, value: String },
    /// One-click backed-up Zed `agent_servers` integration from GUI Setup tab.
    WireZed,
    /// One-click Linux `.desktop` app menu launcher installer from GUI Setup tab.
    InstallDesktopLauncher,
    /// Cleanly shut down both the floating overlay and wrapped voice/ACP session.
    Quit,
}

impl std::fmt::Debug for OverlayAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SaveApiKey { env_key, value } => f
                .debug_struct("SaveApiKey")
                .field("env_key", env_key)
                .field("value", &format!("<redacted len={}>", value.len()))
                .finish(),
            Self::SpaceInterruptOrMute => f.write_str("SpaceInterruptOrMute"),
            Self::EnterDispatchNow => f.write_str("EnterDispatchNow"),
            Self::EscCancelAll => f.write_str("EscCancelAll"),
            Self::UndoCheckpoint => f.write_str("UndoCheckpoint"),
            Self::SetMode(m) => f.debug_tuple("SetMode").field(m).finish(),
            Self::CycleMode => f.write_str("CycleMode"),
            Self::ApprovePermission => f.write_str("ApprovePermission"),
            Self::DenyPermission => f.write_str("DenyPermission"),
            Self::TypedPrompt(t) => f.debug_tuple("TypedPrompt").field(t).finish(),
            Self::ToggleHeadphones => f.write_str("ToggleHeadphones"),
            Self::WireZed => f.write_str("WireZed"),
            Self::InstallDesktopLauncher => f.write_str("InstallDesktopLauncher"),
            Self::Quit => f.write_str("Quit"),
        }
    }
}

/// Environment & onboarding diagnostics rendered inside the overlay's `⚙ Setup` tab.
#[derive(Debug, Clone, Default)]
pub struct OverlaySetupInfo {
    /// `(display_name, is_installed)` pairs (Antigravity `agy` first).
    pub harnesses: Vec<(String, bool)>,
    pub mic_health: String,
    pub recommended_lane: String,
    pub has_gemini_key: bool,
    pub has_xai_key: bool,
    pub has_local_stt: bool,
    pub zed_detected: bool,
    pub launch_hint: String,
    pub feedback: String,
}

/// Compact shared snapshot updated by the background runtime and read at 60fps by the overlay UI.
#[derive(Debug, Clone)]
pub struct OverlaySnapshot {
    pub phase: OverlayPhase,
    pub lane_label: String,
    pub worker_label: String,
    pub workspace_label: String,
    pub packs: Vec<String>,
    pub mode: ProxyMode,
    pub mic_dbfs: f32,
    pub mic_rms_smooth: f32,
    pub coach_rms_smooth: f32,
    pub vad_prob: f32,
    /// Normalized 4-band audio energy (`[sub_low, low_mid, high_mid, air]`, each `0.0..=1.0`).
    pub bands: [f32; 4],
    pub emphasis_boost: f32,
    pub mic_muted: bool,
    pub headphones: bool,
    pub worker_busy: bool,
    pub speaker_active: bool,
    pub staging_text: Option<String>,
    pub staging_remaining_ms: u64,
    pub staging_total_ms: u64,
    pub last_user_text: String,
    pub last_live_mirror: String,
    pub last_coach_text: String,
    pub last_worker_tool: String,
    pub pending_permission: Option<String>,
    pub status_line: String,
    pub recent_log: VecDeque<String>,
    /// Monotonic counter incremented when a fresh Live Mirror arrives (triggers transient pill toast).
    pub mirror_revision: u64,
    /// Monotonic counter incremented on barge-in cancel / shadow undo (triggers orb shockwave flash).
    pub flash_revision: u64,
    /// Set true by background runtime when the underlying session exits so the overlay can close cleanly.
    pub session_ended: bool,
    /// Onboarding & hardware diagnostics displayed inside the drawer's `⚙ Setup` tab.
    pub setup: OverlaySetupInfo,
}

impl Default for OverlaySnapshot {
    fn default() -> Self {
        Self {
            phase: OverlayPhase::Idle,
            lane_label: "VibeBridge Voice".into(),
            worker_label: "Preview Mode (Live Mic)".into(),
            workspace_label: String::new(),
            packs: Vec::new(),
            mode: ProxyMode::Coach,
            mic_dbfs: -96.0,
            mic_rms_smooth: 0.0,
            coach_rms_smooth: 0.0,
            vad_prob: 0.0,
            bands: [0.0; 4],
            emphasis_boost: 0.0,
            mic_muted: false,
            headphones: false,
            worker_busy: false,
            speaker_active: false,
            staging_text: None,
            staging_remaining_ms: 0,
            staging_total_ms: 1200,
            last_user_text: String::new(),
            last_live_mirror: String::new(),
            last_coach_text: String::new(),
            last_worker_tool: String::new(),
            pending_permission: None,
            status_line: "Ready — speak or click the orb to open controls.".into(),
            recent_log: VecDeque::with_capacity(8),
            mirror_revision: 0,
            flash_revision: 0,
            session_ended: false,
            setup: OverlaySetupInfo::default(),
        }
    }
}

impl OverlaySnapshot {
    /// Appends a short line to the rolling 6-entry activity log shown inside the drawer.
    pub fn push_log(&mut self, line: impl Into<String>) {
        if self.recent_log.len() >= 6 {
            self.recent_log.pop_front();
        }
        self.recent_log.push_back(line.into());
    }

    /// Computes normalized staging progress in `[0.0, 1.0]` (`1.0` = full grace remaining, `0.0` = done).
    #[must_use]
    pub fn staging_progress(&self) -> f32 {
        if self.staging_remaining_ms == 0 || self.staging_total_ms == 0 {
            0.0
        } else {
            (self.staging_remaining_ms as f32 / self.staging_total_ms as f32).clamp(0.0, 1.0)
        }
    }

    /// Smoothly blends a new mic PCM frame's RMS + 4-band energy into the snapshot (fast attack, smooth release).
    pub fn ingest_mic_audio(
        &mut self,
        pcm16_16k: &[u8],
        denoised_dbfs: f32,
        vad_prob: f32,
        voice_active: bool,
    ) {
        let (rms, bands) = compute_4band_energy_pcm16(pcm16_16k, 16_000);
        self.mic_dbfs = denoised_dbfs;
        self.vad_prob = vad_prob.clamp(0.0, 1.0);

        let boosted_rms = (rms * 3.8).clamp(0.0, 1.0);
        self.mic_rms_smooth = smooth_envelope(self.mic_rms_smooth, boosted_rms, 0.55, 0.16);
        for (slot, target) in self.bands.iter_mut().zip(bands) {
            *slot = smooth_envelope(*slot, target, 0.55, 0.18);
        }

        let target_emphasis = if voice_active && denoised_dbfs >= -18.0 {
            ((denoised_dbfs + 18.0) / 14.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.emphasis_boost = smooth_envelope(self.emphasis_boost, target_emphasis, 0.45, 0.12);
        self.recompute_phase(voice_active);
    }

    /// Smoothly blends coach TTS 24 kHz audio energy into the orb while the coach speaks.
    pub fn ingest_coach_audio(&mut self, pcm16_24k: &[u8]) {
        let (rms, bands) = compute_4band_energy_pcm16(pcm16_24k, 24_000);
        let boosted = (rms * 3.4).clamp(0.0, 1.0);
        self.coach_rms_smooth = smooth_envelope(self.coach_rms_smooth, boosted, 0.65, 0.18);
        for (slot, target) in self.bands.iter_mut().zip(bands) {
            *slot = smooth_envelope(*slot, target, 0.60, 0.20);
        }
        self.speaker_active = true;
        self.phase = OverlayPhase::CoachSpeaking;
    }

    /// Decays coach envelope when speaker playback is silent.
    pub fn decay_coach_envelope(&mut self) {
        self.coach_rms_smooth *= 0.80;
        if self.coach_rms_smooth < 0.01 {
            self.coach_rms_smooth = 0.0;
        }
    }

    /// Recomputes the canonical `OverlayPhase` from current live flags.
    pub fn recompute_phase(&mut self, voice_active: bool) {
        self.phase = if self.speaker_active {
            OverlayPhase::CoachSpeaking
        } else if self.worker_busy {
            OverlayPhase::WorkerCooking
        } else if self.staging_remaining_ms > 0 {
            OverlayPhase::Staging
        } else if voice_active && !self.mic_muted {
            OverlayPhase::Listening
        } else {
            OverlayPhase::Idle
        };
    }
}

/// 64-byte `#[repr(C)]` uniform buffer uploaded to `shaders/orb.wgsl` every frame.
///
/// Strictly 16-byte aligned (`4 × vec4<f32> = 64 bytes`) matching WGSL uniform buffer layout rules.
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable, PartialEq)]
pub struct OrbUniforms {
    /// `(time_secs, mic_rms_smooth, coach_rms_smooth, vad_prob)`
    pub time_env: [f32; 4],
    /// `(sub_low, low_mid, high_mid, air_energy)` normalized `0.0..=1.0`
    pub bands: [f32; 4],
    /// `(phase_id, staging_progress_0_to_1, emphasis_boost, flash_intensity)`
    pub state_params: [f32; 4],
    /// `(width_px, height_px, hover_0_to_1, muted_0_to_1)`
    pub viewport: [f32; 4],
}

impl OrbUniforms {
    /// Packs the current `OverlaySnapshot` + frame timing into a 64-byte GPU uniform struct.
    #[must_use]
    pub fn from_snapshot(
        snap: &OverlaySnapshot,
        time_secs: f32,
        width_px: f32,
        height_px: f32,
        hover: f32,
        flash_intensity: f32,
    ) -> Self {
        let phase_id = if flash_intensity > 0.25 {
            OverlayPhase::Interrupting.shader_id()
        } else {
            snap.phase.shader_id()
        };
        Self {
            time_env: [
                time_secs,
                snap.mic_rms_smooth.clamp(0.0, 1.0),
                snap.coach_rms_smooth.clamp(0.0, 1.0),
                snap.vad_prob.clamp(0.0, 1.0),
            ],
            bands: [
                snap.bands[0].clamp(0.0, 1.0),
                snap.bands[1].clamp(0.0, 1.0),
                snap.bands[2].clamp(0.0, 1.0),
                snap.bands[3].clamp(0.0, 1.0),
            ],
            state_params: [
                phase_id,
                snap.staging_progress(),
                snap.emphasis_boost.clamp(0.0, 1.0),
                flash_intensity.clamp(0.0, 1.0),
            ],
            viewport: [
                width_px.max(1.0),
                height_px.max(1.0),
                hover.clamp(0.0, 1.0),
                if snap.mic_muted { 1.0 } else { 0.0 },
            ],
        }
    }
}

fn smooth_envelope(current: f32, target: f32, attack: f32, release: f32) -> f32 {
    let coeff = if target > current { attack } else { release };
    current + (target - current) * coeff
}

/// Ultra-fast pure-Rust RMS + 4-band Goertzel spectral energy extractor (`<0.05ms` per 20ms frame).
///
/// Bands target human vocal harmonics so the WGSL plasma orb responds organically to cadence:
/// - Band 0 (`160 Hz`): chest fundamental / bass warmth
/// - Band 1 (`480 Hz`): primary vowel formant body
/// - Band 2 (`1400 Hz`): vocal clarity & consonant punch
/// - Band 3 (`3200 Hz`): sibilance / breath / high sparkle
#[must_use]
pub fn compute_4band_energy_pcm16(pcm16_le: &[u8], sample_rate: u32) -> (f32, [f32; 4]) {
    let (chunks, _) = pcm16_le.as_chunks::<2>();
    if chunks.is_empty() || sample_rate == 0 {
        return (0.0, [0.0; 4]);
    }

    // Cap per-call scan to 512 samples (~32ms @ 16kHz / ~21ms @ 24kHz) to keep cost strictly O(1).
    let slice = if chunks.len() > 512 {
        &chunks[chunks.len() - 512..]
    } else {
        chunks
    };
    let n = slice.len() as f32;
    let sr = sample_rate as f32;

    const FREQS: [f32; 4] = [160.0, 480.0, 1400.0, 3200.0];
    let coeffs: [f32; 4] = FREQS.map(|f| 2.0 * (2.0 * std::f32::consts::PI * f / sr).cos());

    let mut q1 = [0.0f32; 4];
    let mut q2 = [0.0f32; 4];
    let mut sum_sq = 0.0f32;

    for c in slice {
        let s = f32::from(i16::from_le_bytes(*c)) / 32768.0;
        sum_sq += s * s;
        for b in 0..4 {
            let q0 = coeffs[b] * q1[b] - q2[b] + s;
            q2[b] = q1[b];
            q1[b] = q0;
        }
    }

    let rms = (sum_sq / n).sqrt().clamp(0.0, 1.0);
    let mut bands = [0.0f32; 4];
    for b in 0..4 {
        let power = (q1[b] * q1[b] + q2[b] * q2[b] - coeffs[b] * q1[b] * q2[b]).max(0.0);
        let mag = (power.sqrt() / (n * 0.5)).clamp(0.0, 1.0);
        // Gentle perceptual curve so normal conversation fills 0.25..0.85 visibly.
        bands[b] = (mag * 3.5).powf(0.75).clamp(0.0, 1.0);
    }

    (rms, bands)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orb_uniforms_is_strictly_64_bytes_aligned() {
        assert_eq!(std::mem::size_of::<OrbUniforms>(), 64);
        assert_eq!(std::mem::align_of::<OrbUniforms>(), 4);

        let mut snap = OverlaySnapshot {
            phase: OverlayPhase::Staging,
            staging_remaining_ms: 600,
            staging_total_ms: 1200,
            mic_rms_smooth: 0.7,
            vad_prob: 0.9,
            ..Default::default()
        };
        snap.bands = [0.2, 0.5, 0.8, 0.3];

        let u = OrbUniforms::from_snapshot(&snap, 12.5, 124.0, 124.0, 1.0, 0.0);
        assert_eq!(u.state_params[0], OverlayPhase::Staging.shader_id());
        assert!((u.state_params[1] - 0.5).abs() < 1e-5);
        assert_eq!(bytemuck::bytes_of(&u).len(), 64);
    }

    #[test]
    fn four_band_analyzer_distinguishes_bass_from_treble_tones() {
        let make_sine = |freq: f32| -> Vec<u8> {
            let mut out = Vec::with_capacity(640);
            for i in 0..320 {
                let t = (i as f32) / 16_000.0;
                let s = ((2.0 * std::f32::consts::PI * freq * t).sin() * 16_000.0) as i16;
                out.extend_from_slice(&s.to_le_bytes());
            }
            out
        };

        let (rms_low, bands_low) = compute_4band_energy_pcm16(&make_sine(160.0), 16_000);
        assert!(rms_low > 0.2);
        assert!(
            bands_low[0] > bands_low[3] * 2.0,
            "160 Hz tone should peak in band 0: {bands_low:?}"
        );

        let (rms_hi, bands_hi) = compute_4band_energy_pcm16(&make_sine(3200.0), 16_000);
        assert!(rms_hi > 0.2);
        assert!(
            bands_hi[3] > bands_hi[0] * 2.0,
            "3200 Hz tone should peak in band 3: {bands_hi:?}"
        );
    }

    #[test]
    fn snapshot_recomputes_phases_and_bounds_activity_log() {
        let mut snap = OverlaySnapshot::default();
        for i in 0..10 {
            snap.push_log(format!("ev-{i}"));
        }
        assert_eq!(snap.recent_log.len(), 6);
        assert_eq!(snap.recent_log.front().map(String::as_str), Some("ev-4"));

        snap.worker_busy = true;
        snap.recompute_phase(false);
        assert_eq!(snap.phase, OverlayPhase::WorkerCooking);

        snap.speaker_active = true;
        snap.recompute_phase(false);
        assert_eq!(snap.phase, OverlayPhase::CoachSpeaking);
    }
}
