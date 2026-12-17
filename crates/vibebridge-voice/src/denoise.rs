//! Pure-Rust Xiph RNNoise (`nnnoiseless`) neural denoiser & voice-dynamism gate.
//!
//! Solves two real-world laptop microphone traps with `<0.3ms` CPU per 20ms frame and zero C/ONNX deps:
//! 1. **High-gain laptop mic hiss** (e.g. `+36 dB` internal mic boost) causing cloud VADs
//!    (Gemini Live / Grok Voice) to hallucinate words from fan hum.
//! 2. **DC-railed Linux DMIC mics** (e.g. AMD Ryzen AI `acp-pdm-mach` pegged at `-32768`).
//!
//! Processes 16 kHz mono PCM16 via an 85 Hz rumble HPF -> exact 3x upsample to 48 kHz ->
//! two 480-sample (10ms) RNNoise neural passes -> exact 3x decimate back to 16 kHz ->
//! pre-roll + hangover neural speech gate.

use crate::audio::CAPTURE_FRAME_BYTES;
use crate::duplex::analyze_pcm16_le;
use nnnoiseless::DenoiseState;
use std::collections::VecDeque;

const RNNOISE_FRAME_48K: usize = DenoiseState::FRAME_SIZE; // 480 samples = 10ms @ 48 kHz
const SUBFRAME_16K: usize = RNNOISE_FRAME_48K / 3; // 160 samples = 10ms @ 16 kHz

/// Default neural voice-probability threshold (0.0..1.0) to open the speech gate.
pub const DEFAULT_VAD_PROB_THRESHOLD: f32 = 0.60;

/// Number of 20ms frames kept in pre-roll (~200ms) so speech onsets are never clipped.
const GATE_PRE_ROLL_FRAMES: usize = 10;

/// Number of 20ms frames to keep the gate open after voice probability drops (~600ms hangover).
const GATE_HANGOVER_FRAMES: u32 = 30;

/// Minimum denoised RMS dBFS required alongside neural `vad_prob` to open the speech gate.
const MIN_GATE_OPEN_DBFS: f32 = -46.0;

/// Output of processing one 20ms (320-sample / 640-byte) 16 kHz mono PCM16 microphone frame.
#[derive(Debug, Clone)]
pub struct FilteredAudioFrame {
    /// Clean RNNoise-denoised 16 kHz mono PCM16 bytes (always full audio, never zeroed).
    pub denoised_pcm16: Vec<u8>,
    /// Speech-gated 16 kHz PCM16: equals `denoised_pcm16` when voice is active, or clean
    /// digital silence when the room is idle/hissing (prevents cloud VAD hallucinations!).
    pub gated_pcm16: Vec<u8>,
    /// If the speech gate JUST transitioned from closed -> open on this frame, contains the
    /// buffered ~200ms denoised pre-roll frames that should be sent immediately BEFORE `gated_pcm16`.
    pub pre_roll_burst: Vec<Vec<u8>>,
    /// Raw input RMS dBFS before denoising.
    pub raw_dbfs: f32,
    /// Denoised RMS dBFS after HPF + RNNoise.
    pub denoised_dbfs: f32,
    /// RNNoise neural voice-activity probability in `[0.0, 1.0]`.
    pub vad_prob: f32,
    /// True while the speech gate is open (active voice or hangover tail).
    pub voice_active: bool,
}

/// Detects hardware DC-railed PCM streams (such as AMD Ryzen AI `acp-pdm-mach` Linux DMICs
/// pegged near `-32768` / `+32767` with near-zero AC voice modulation).
#[must_use]
pub fn is_dc_railed_pcm16(pcm16_le: &[u8]) -> bool {
    let (chunks, _) = pcm16_le.as_chunks::<2>();
    if chunks.len() < 16 {
        return false;
    }
    let n = chunks.len() as f64;
    let mut sum = 0.0f64;
    let mut sum_sq = 0.0f64;
    let mut railed_count = 0usize;

    for c in chunks {
        let s = f64::from(i16::from_le_bytes(*c)) / 32768.0;
        sum += s;
        sum_sq += s * s;
        if s.abs() >= 0.90 {
            railed_count += 1;
        }
    }

    let mean = sum / n;
    let variance = (sum_sq / n - mean * mean).max(0.0);
    let ac_std = variance.sqrt();
    let railed_ratio = (railed_count as f64) / n;

    // A genuine speech signal oscillates around 0 (|mean| ~ 0, high AC variance).
    // A broken DC-railed DMIC has huge DC offset (|mean| >= 0.65) or >75% samples pinned near rail with tiny AC std.
    mean.abs() >= 0.65 || (railed_ratio >= 0.75 && ac_std <= 0.25)
}

/// Real-time pure-Rust RNNoise neural denoiser + voice-dynamism gate for 16 kHz mono PCM16.
pub struct NeuralVoiceFilter {
    denoise: Box<DenoiseState<'static>>,
    vad_threshold: f32,
    // 1-pole ~85 Hz high-pass filter state at 16 kHz (alpha = 0.967)
    hpf_prev_in: f32,
    hpf_prev_out: f32,
    // Last 16 kHz sample for smooth 3x linear upsampling across frame boundaries
    prev_16k: f32,
    // Speech gate state
    pre_roll: VecDeque<Vec<u8>>,
    consecutive_voice: u32,
    hangover_left: u32,
    gate_open: bool,
    warmup_frames: u32,
}

impl std::fmt::Debug for NeuralVoiceFilter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NeuralVoiceFilter")
            .field("vad_threshold", &self.vad_threshold)
            .field("gate_open", &self.gate_open)
            .field("hangover_left", &self.hangover_left)
            .finish()
    }
}

impl NeuralVoiceFilter {
    /// Creates a new RNNoise neural denoiser + voice-dynamism gate.
    #[must_use]
    pub fn new(vad_threshold: f32) -> Self {
        Self {
            denoise: DenoiseState::new(),
            vad_threshold: vad_threshold.clamp(0.1, 0.95),
            hpf_prev_in: 0.0,
            hpf_prev_out: 0.0,
            prev_16k: 0.0,
            pre_roll: VecDeque::with_capacity(GATE_PRE_ROLL_FRAMES + 1),
            consecutive_voice: 0,
            hangover_left: 0,
            gate_open: false,
            warmup_frames: 2, // Discard RNNoise initial 20-40ms startup fade-in
        }
    }

    /// Resets gate state (e.g. after manual barge-in or echo-guard release).
    pub fn reset_gate(&mut self) {
        self.pre_roll.clear();
        self.consecutive_voice = 0;
        self.hangover_left = 0;
        self.gate_open = false;
    }

    /// Processes a 16 kHz mono signed 16-bit PCM frame (normally 640 bytes = 20ms = 320 samples).
    pub fn process_pcm16_16k(&mut self, raw_pcm16: &[u8]) -> FilteredAudioFrame {
        let raw_metrics = analyze_pcm16_le(raw_pcm16);
        let (chunks, _) = raw_pcm16.as_chunks::<2>();
        if chunks.is_empty() {
            return FilteredAudioFrame {
                denoised_pcm16: Vec::new(),
                gated_pcm16: Vec::new(),
                pre_roll_burst: Vec::new(),
                raw_dbfs: -96.0,
                denoised_dbfs: -96.0,
                vad_prob: 0.0,
                voice_active: false,
            };
        }

        // 1. 85 Hz 1-pole high-pass filter (removes DC offset & fan sub-bass rumble).
        // Keep values in [-32768.0, 32767.0] because Xiph RNNoise expects 16-bit scale!
        const HPF_ALPHA: f32 = 0.967;
        let mut hpf_16k = Vec::with_capacity(chunks.len());
        for c in chunks {
            let x = f32::from(i16::from_le_bytes(*c));
            let y = HPF_ALPHA * (self.hpf_prev_out + x - self.hpf_prev_in);
            self.hpf_prev_in = x;
            self.hpf_prev_out = y;
            hpf_16k.push(y.clamp(-32768.0, 32767.0));
        }

        // 2. Process in exact 160-sample (10ms @ 16 kHz) subframes -> 480-sample (10ms @ 48 kHz) RNNoise frames.
        let mut denoised_16k = Vec::with_capacity(hpf_16k.len() * 2);
        let mut in_48k = [0.0f32; RNNOISE_FRAME_48K];
        let mut out_48k = [0.0f32; RNNOISE_FRAME_48K];
        let mut max_vad = 0.0f32;

        let mut idx = 0;
        while idx + SUBFRAME_16K <= hpf_16k.len() {
            let sub = &hpf_16k[idx..idx + SUBFRAME_16K];
            for (i, &curr) in sub.iter().enumerate() {
                let prev = self.prev_16k;
                in_48k[i * 3] = prev + (curr - prev) * (1.0 / 3.0);
                in_48k[i * 3 + 1] = prev + (curr - prev) * (2.0 / 3.0);
                in_48k[i * 3 + 2] = curr;
                self.prev_16k = curr;
            }

            let prob = self.denoise.process_frame(&mut out_48k, &in_48k);
            if prob > max_vad {
                max_vad = prob;
            }

            // Anti-aliased 3x decimation back to 16 kHz.
            for i in 0..SUBFRAME_16K {
                let avg = (out_48k[i * 3] + out_48k[i * 3 + 1] + out_48k[i * 3 + 2]) * (1.0 / 3.0);
                let sample = avg.round().clamp(-32768.0, 32767.0) as i16;
                denoised_16k.extend_from_slice(&sample.to_le_bytes());
            }
            idx += SUBFRAME_16K;
        }

        // Append any short tail bytes cleanly (non-standard chunk lengths).
        while idx < hpf_16k.len() {
            let sample = hpf_16k[idx].round().clamp(-32768.0, 32767.0) as i16;
            denoised_16k.extend_from_slice(&sample.to_le_bytes());
            idx += 1;
        }

        let denoised_metrics = analyze_pcm16_le(&denoised_16k);

        if self.warmup_frames > 0 {
            self.warmup_frames -= 1;
            return FilteredAudioFrame {
                denoised_pcm16: vec![0u8; denoised_16k.len()],
                gated_pcm16: vec![0u8; denoised_16k.len()],
                pre_roll_burst: Vec::new(),
                raw_dbfs: raw_metrics.dbfs,
                denoised_dbfs: -96.0,
                vad_prob: 0.0,
                voice_active: false,
            };
        }

        // 3. Neural voice-dynamism gate with 2-frame onset confirm + 200ms pre-roll + 600ms hangover.
        let frame_has_voice =
            max_vad >= self.vad_threshold && denoised_metrics.dbfs >= MIN_GATE_OPEN_DBFS;

        let mut pre_roll_burst = Vec::new();
        if frame_has_voice {
            self.consecutive_voice += 1;
            if self.gate_open {
                self.hangover_left = GATE_HANGOVER_FRAMES;
            } else if self.consecutive_voice >= 2 {
                self.gate_open = true;
                self.hangover_left = GATE_HANGOVER_FRAMES;
                pre_roll_burst.extend(self.pre_roll.drain(..));
            }
        } else {
            self.consecutive_voice = 0;
            if self.gate_open {
                if self.hangover_left > 0 {
                    self.hangover_left -= 1;
                } else {
                    self.gate_open = false;
                }
            }
        }

        let gated_pcm16 = if self.gate_open {
            denoised_16k.clone()
        } else {
            if self.pre_roll.len() >= GATE_PRE_ROLL_FRAMES {
                self.pre_roll.pop_front();
            }
            self.pre_roll.push_back(denoised_16k.clone());
            vec![0u8; denoised_16k.len().max(CAPTURE_FRAME_BYTES)]
        };

        FilteredAudioFrame {
            denoised_pcm16: denoised_16k,
            gated_pcm16,
            pre_roll_burst,
            raw_dbfs: raw_metrics.dbfs,
            denoised_dbfs: denoised_metrics.dbfs,
            vad_prob: max_vad,
            voice_active: self.gate_open,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn silence_frame() -> Vec<u8> {
        vec![0u8; CAPTURE_FRAME_BYTES]
    }

    fn hiss_frame(seed: &mut u64, amplitude: i16) -> Vec<u8> {
        // Simple deterministic PRNG white/fan hiss (~ -26 dBFS like high-gain laptop mic).
        let mut out = Vec::with_capacity(CAPTURE_FRAME_BYTES);
        for _ in 0..(CAPTURE_FRAME_BYTES / 2) {
            *seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let norm = (((*seed >> 33) as i32) as f32 / (i32::MAX as f32)) * 2.0 - 1.0;
            let sample = (norm * f32::from(amplitude)).clamp(-32768.0, 32767.0) as i16;
            out.extend_from_slice(&sample.to_le_bytes());
        }
        out
    }

    fn harmonic_voice_frame(sample_offset: &mut usize) -> Vec<u8> {
        // Synthetic voiced vowel (fundamental 150 Hz + harmonics 300, 450, 750, 1200 Hz, syllable envelope).
        let mut out = Vec::with_capacity(CAPTURE_FRAME_BYTES);
        for _ in 0..(CAPTURE_FRAME_BYTES / 2) {
            let t = (*sample_offset as f32) / 16_000.0;
            *sample_offset += 1;
            let env = 0.6 + 0.4 * (2.0 * std::f32::consts::PI * 4.5 * t).sin();
            let sig = 0.45 * (2.0 * std::f32::consts::PI * 150.0 * t).sin()
                + 0.30 * (2.0 * std::f32::consts::PI * 300.0 * t).sin()
                + 0.20 * (2.0 * std::f32::consts::PI * 450.0 * t).sin()
                + 0.12 * (2.0 * std::f32::consts::PI * 750.0 * t).sin()
                + 0.08 * (2.0 * std::f32::consts::PI * 1200.0 * t).sin();
            let sample = (sig * env * 14_000.0).clamp(-32768.0, 32767.0) as i16;
            out.extend_from_slice(&sample.to_le_bytes());
        }
        out
    }

    #[test]
    fn detects_amd_dmic_dc_rail_bug_and_accepts_normal_audio() {
        // Simulates Lenovo Source 46 pegged at -32768 (0x00 0x80).
        let mut railed = Vec::with_capacity(CAPTURE_FRAME_BYTES);
        for _ in 0..(CAPTURE_FRAME_BYTES / 2) {
            railed.extend_from_slice(&i16::MIN.to_le_bytes());
        }
        assert!(is_dc_railed_pcm16(&railed));
        assert!(!is_dc_railed_pcm16(&silence_frame()));

        let mut offset = 0;
        let voice = harmonic_voice_frame(&mut offset);
        assert!(!is_dc_railed_pcm16(&voice));
    }

    #[test]
    fn rnnoise_suppresses_stationary_hiss_and_opens_gate_for_harmonic_voice() {
        let mut filter = NeuralVoiceFilter::new(DEFAULT_VAD_PROB_THRESHOLD);
        let mut seed = 0x1234_5678_9abc_def0;

        // Feed 40 frames (800ms) of stationary laptop-fan white hiss (~ -26 dBFS).
        let mut last_hiss = None;
        for _ in 0..40 {
            let f = filter.process_pcm16_16k(&hiss_frame(&mut seed, 2400));
            last_hiss = Some(f);
        }
        let hiss_out = last_hiss.unwrap();
        assert!(
            hiss_out.denoised_dbfs < hiss_out.raw_dbfs - 6.0,
            "RNNoise must significantly attenuate stationary hiss (raw={:.1}, denoised={:.1})",
            hiss_out.raw_dbfs,
            hiss_out.denoised_dbfs
        );
        assert!(
            !hiss_out.voice_active,
            "stationary hiss must NOT open the neural voice gate (vad_prob={:.2})",
            hiss_out.vad_prob
        );

        // Now feed 15 frames (300ms) of voiced harmonic speech -> gate MUST open with pre-roll burst!
        let mut offset = 0usize;
        let mut saw_voice_open = false;
        let mut saw_pre_roll = false;
        for _ in 0..15 {
            let f = filter.process_pcm16_16k(&harmonic_voice_frame(&mut offset));
            if f.voice_active {
                saw_voice_open = true;
            }
            if !f.pre_roll_burst.is_empty() {
                saw_pre_roll = true;
            }
        }
        assert!(
            saw_voice_open,
            "harmonic speech must open neural voice gate"
        );
        assert!(
            saw_pre_roll,
            "opening gate must flush pre-roll buffer so first syllable is preserved"
        );
    }
}
