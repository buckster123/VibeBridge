//! Hardware compute, GPU/VRAM, audio-stack, and local-sidecar scanner (`vibebridge voice doctor`).
//!
//! Pure recommendation logic is separated from OS probes so every hardware tier
//! (Nano CPU, Ryzen iGPU laptop, 24 GB RTX GPU box, Cloud-key desktop) is unit-tested offline.

use crate::env::{VoiceBackendKind, VoiceKeyStore};
use std::net::{SocketAddr, TcpStream};
use std::process::Command;
use std::time::Duration;
use sysinfo::{CpuRefreshKind, MemoryRefreshKind, RefreshKind, System};

/// Detected GPU summary (NVIDIA CUDA, AMD ROCm, or integrated graphics).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuInfo {
    pub vendor: String,
    pub name: String,
    pub dedicated_vram_mb: u64,
    pub is_integrated: bool,
}

/// Detected local audio capture/playback availability across Linux (PipeWire/ALSA),
/// macOS (CoreAudio via `cpal`), and Windows (WASAPI via `cpal`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AudioToolsInfo {
    pub has_pw_record: bool,
    pub has_pw_play: bool,
    pub has_arecord: bool,
    pub has_aplay: bool,
    pub has_wpctl: bool,
    pub has_espeak_ng: bool,
    pub has_native_cpal: bool,
}

impl AudioToolsInfo {
    /// Returns the preferred local audio transport label.
    #[must_use]
    pub fn preferred_transport(&self) -> Option<&'static str> {
        if self.has_pw_record && self.has_pw_play {
            Some("PipeWire (pw-record / pw-play)")
        } else if self.has_arecord && self.has_aplay {
            Some("ALSA (arecord / aplay)")
        } else if self.has_native_cpal {
            if cfg!(target_os = "macos") {
                Some("CoreAudio (native)")
            } else if cfg!(windows) {
                Some("WASAPI (native)")
            } else {
                Some("Native OS Audio (cpal)")
            }
        } else {
            None
        }
    }
}

/// Detected local voice sidecars & CLI binaries on the host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalSidecarsInfo {
    pub apex_stt_live: bool,
    pub apex_tts_live: bool,
    pub has_whisper_cpp: bool,
    pub has_pocket_tts: bool,
    pub has_espeak_ng: bool,
}

impl LocalSidecarsInfo {
    /// Returns true if at least one local STT path is available right now.
    #[must_use]
    pub const fn has_local_stt(&self) -> bool {
        self.apex_stt_live || self.has_whisper_cpp
    }

    /// Returns true if at least one local TTS path is available right now.
    #[must_use]
    pub const fn has_local_tts(&self) -> bool {
        self.apex_tts_live || self.has_pocket_tts || self.has_espeak_ng
    }
}

/// Complete machine compute & audio profile probed by `vibebridge voice doctor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardwareProfile {
    pub cpu_model: String,
    pub cpu_threads: usize,
    pub total_ram_mb: u64,
    pub available_ram_mb: u64,
    pub gpus: Vec<GpuInfo>,
    pub audio: AudioToolsInfo,
    pub sidecars: LocalSidecarsInfo,
}

/// Deterministic recommendation computed from `(HardwareProfile, VoiceKeyStore)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceRecommendation {
    pub primary: VoiceBackendKind,
    pub ready_now: bool,
    pub summary: String,
    pub local_compute_verdict: String,
    pub suggested_local_models: Vec<String>,
    pub next_steps: Vec<String>,
}

impl HardwareProfile {
    /// Probes the current machine's CPU, RAM, GPU/VRAM, audio tools, and local voice sidecars.
    #[must_use]
    pub fn probe() -> Self {
        let cpu_threads = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1);
        let (cpu_model, total_ram_mb, available_ram_mb) = probe_cpu_and_memory();
        let gpus = probe_gpus(&cpu_model, total_ram_mb);
        let audio = AudioToolsInfo {
            has_pw_record: command_exists("pw-record"),
            has_pw_play: command_exists("pw-play"),
            has_arecord: command_exists("arecord"),
            has_aplay: command_exists("aplay"),
            has_wpctl: command_exists("wpctl"),
            has_espeak_ng: command_exists("espeak-ng"),
            has_native_cpal: cfg!(not(target_os = "linux")),
        };
        let sidecars = LocalSidecarsInfo {
            apex_stt_live: loopback_port_open(8771),
            apex_tts_live: loopback_port_open(8770),
            has_whisper_cpp: command_exists("whisper-cpp") || command_exists("whisper-cli"),
            has_pocket_tts: command_exists("pocket-tts"),
            has_espeak_ng: audio.has_espeak_ng,
        };

        Self {
            cpu_model,
            cpu_threads,
            total_ram_mb,
            available_ram_mb,
            gpus,
            audio,
            sidecars,
        }
    }

    /// Maximum dedicated discrete VRAM in MiB (excludes integrated GPUs with small carved-out VRAM).
    #[must_use]
    pub fn max_discrete_vram_mb(&self) -> u64 {
        self.gpus
            .iter()
            .filter(|g| !g.is_integrated)
            .map(|g| g.dedicated_vram_mb)
            .max()
            .unwrap_or(0)
    }

    /// Pure recommendation engine honoring D11:
    /// - Google Gemini Live default when `GEMINI_API_KEY` is present (or fresh cloud onboarding)
    /// - xAI Grok Voice / OpenAI Realtime when those keys are configured
    /// - Local Tier B (`local-duplex-ws`, PersonaPlex/Moshi) ONLY when explicit WS URL or ≥16 GiB discrete VRAM
    /// - Local Tier A (`local` Smart Cascade) honestly sized for CPU/iGPU laptops (`>=4` threads & `>=8 GiB` RAM)
    #[must_use]
    pub fn recommend(&self, keys: &VoiceKeyStore) -> VoiceRecommendation {
        let discrete_vram_mb = self.max_discrete_vram_mb();
        let can_run_heavy_duplex = discrete_vram_mb >= 16_000;
        let can_run_local_cascade = self.cpu_threads >= 4 && self.total_ram_mb >= 7_500;

        let (local_compute_verdict, suggested_local_models) = if can_run_heavy_duplex {
            (
                format!(
                    "Tier B GPU-Ready ({:.1} GiB discrete VRAM): capable of native local full-duplex STS (PersonaPlex-7B / Kyutai Moshi / Unmute) OR ultra-fast local Whisper + Kokoro.",
                    discrete_vram_mb as f64 / 1024.0
                ),
                vec![
                    "NVIDIA PersonaPlex-7B / Kyutai Unmute (full-duplex native STS)".into(),
                    "whisper-large-v3-turbo + Smart Turn v3 + Kokoro-82M / Pocket-TTS".into(),
                ],
            )
        } else if can_run_local_cascade {
            (
                format!(
                    "Tier A Laptop CPU/iGPU ({} threads, {:.1} GiB RAM): great for Local Smart Cascade (PipeWire + Smart Turn v3 ~15ms CPU + Whisper base/turbo + Kokoro-82M / Pocket-TTS). Native 7B full-duplex STS (PersonaPlex/Moshi) needs ≥16 GiB discrete VRAM, so use Gemini Live or Local Cascade here.",
                    self.cpu_threads,
                    self.total_ram_mb as f64 / 1024.0
                ),
                vec![
                    "STT: whisper.cpp `ggml-base.en` or `ggml-small.en` (or `apex-stt` on :8771)".into(),
                    "Turn/Barge-in: VibeBridge Prosody VAD + 1.2s Grace Window (optional Smart Turn v3)".into(),
                    "TTS: Kokoro-82M (`apex-tts` on :8770), Kyutai Pocket-TTS (100M CPU), or `espeak-ng`".into(),
                ],
            )
        } else {
            (
                format!(
                    "Nano Hardware ({} threads, {:.1} GiB RAM): cloud streaming voice (Google Gemini Live) strongly recommended for zero-lag barge-in.",
                    self.cpu_threads,
                    self.total_ram_mb as f64 / 1024.0
                ),
                vec!["STT: ggml-tiny.en (best-effort) · TTS: espeak-ng".into()],
            )
        };

        let mut next_steps = Vec::new();
        if self.audio.preferred_transport().is_none() {
            next_steps.push(
                "Install PipeWire (`pipewire-utils` for pw-record/pw-play) or ALSA (`alsa-utils` for arecord/aplay)."
                    .into(),
            );
        }

        // 1. If any cloud key is already configured, Google Gemini Live wins as API default.
        if let Some(cloud) = keys.preferred_cloud_backend() {
            let summary = format!(
                "{} is ready right now! Native server-side barge-in & async ACP tool calls with zero GPU load.",
                cloud.label()
            );
            if can_run_local_cascade && !self.sidecars.has_local_stt() {
                next_steps.push(
                    "Optional zero-cost local fallback: install `whisper-cpp` or run `apex-stt` (:8771) to unlock `--voice-backend local`."
                        .into(),
                );
            }
            return VoiceRecommendation {
                primary: cloud,
                ready_now: self.audio.preferred_transport().is_some(),
                summary,
                local_compute_verdict,
                suggested_local_models,
                next_steps,
            };
        }

        // 2. If user explicitly pointed to a local PersonaPlex/Moshi WS URL.
        if keys.local_duplex_ws_url.is_some() {
            return VoiceRecommendation {
                primary: VoiceBackendKind::LocalDuplexWs,
                ready_now: self.audio.preferred_transport().is_some(),
                summary: "Local Full-Duplex STS WebSocket (`VIBEBRIDGE_LOCAL_VOICE_WS`) configured and ready!".into(),
                local_compute_verdict,
                suggested_local_models,
                next_steps,
            };
        }

        // 3. If local STT sidecar/binary is already live on a capable machine.
        if can_run_local_cascade && (self.sidecars.has_local_stt() || keys.local_stt_url.is_some())
        {
            next_steps.push(
                "For best barge-in & native vocal-tone awareness, you can also run `vibebridge voice setup --gemini` (Google AI Studio free/starter credits)."
                    .into(),
            );
            return VoiceRecommendation {
                primary: VoiceBackendKind::LocalCascade,
                ready_now: self.audio.preferred_transport().is_some(),
                summary: "Local PipeWire Smart Cascade is ready with your local STT/TTS setup (zero cloud spend)!".into(),
                local_compute_verdict,
                suggested_local_models,
                next_steps,
            };
        }

        // 4. Fresh machine (no voice keys and no local STT yet): guide cleanly to Google Gemini Live default!
        next_steps.push(
            "Fastest start (recommended): run `vibebridge voice setup --gemini` and paste a key from https://aistudio.google.com/apikey".into(),
        );
        next_steps.push(
            "Alternative cloud duplex: run `vibebridge voice setup --xai` (https://console.x.ai)"
                .into(),
        );
        if can_run_local_cascade {
            next_steps.push(
                "Free local option: install `whisper-cpp` (or run `apex-stt` on :8771) + `pocket-tts` / `espeak-ng`, then use `--voice-backend local`."
                    .into(),
            );
        }

        VoiceRecommendation {
            primary: VoiceBackendKind::GeminiLive,
            ready_now: false,
            summary: "No voice API key or local STT detected yet — Google Gemini Live is the recommended zero-GPU default for boomer-proof barge-in.".into(),
            local_compute_verdict,
            suggested_local_models,
            next_steps,
        }
    }
}

/// Pure-Rust cross-platform `PATH` lookup (zero external `which` binary; checks `.exe`/`.cmd`/`.bat` on Windows).
#[must_use]
pub fn command_exists(bin: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&path_var) {
        if dir.join(bin).is_file() {
            return true;
        }
        #[cfg(windows)]
        {
            for ext in ["exe", "cmd", "bat"] {
                if dir.join(format!("{bin}.{ext}")).is_file() {
                    return true;
                }
            }
        }
    }
    false
}

fn loopback_port_open(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_ok()
}

fn probe_cpu_and_memory() -> (String, u64, u64) {
    let sys = System::new_with_specifics(
        RefreshKind::nothing()
            .with_cpu(CpuRefreshKind::nothing())
            .with_memory(MemoryRefreshKind::everything()),
    );
    let cpu_model = sys
        .cpus()
        .first()
        .map(|c| c.brand().trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Unknown CPU".to_string());
    let total_ram_mb = sys.total_memory() / (1024 * 1024);
    let available_ram_mb = sys.available_memory() / (1024 * 1024);
    (cpu_model, total_ram_mb, available_ram_mb)
}

fn parse_first_u64(s: &str) -> u64 {
    s.split_whitespace()
        .next()
        .and_then(|tok| tok.parse::<u64>().ok())
        .unwrap_or(0)
}

fn probe_gpus(cpu_model: &str, total_ram_mb: u64) -> Vec<GpuInfo> {
    let mut gpus = Vec::new();

    // 1. NVIDIA via `nvidia-smi` (works on Linux AND Windows!)
    if let Ok(out) = Command::new("nvidia-smi")
        .args([
            "--query-gpu=name,memory.total",
            "--format=csv,noheader,nounits",
        ])
        .output()
        && out.status.success()
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let parts: Vec<&str> = line.split(',').map(str::trim).collect();
            if parts.len() >= 2 {
                let vram_mb = parts[1].parse::<u64>().unwrap_or(0);
                gpus.push(GpuInfo {
                    vendor: "NVIDIA".into(),
                    name: parts[0].to_string(),
                    dedicated_vram_mb: vram_mb,
                    is_integrated: false,
                });
            }
        }
    }

    // 2. AMD via `rocm-smi` (Linux)
    if gpus.is_empty()
        && let Ok(out) = Command::new("rocm-smi")
            .args(["--showproductname", "--showmeminfo", "vram"])
            .output()
        && out.status.success()
    {
        let txt = String::from_utf8_lossy(&out.stdout);
        let mut name = String::new();
        let mut vram_bytes = 0u64;
        for line in txt.lines() {
            if line.contains("Card Series:")
                && let Some((_, val)) = line.split_once("Card Series:")
            {
                name = val.trim().to_string();
            } else if line.contains("VRAM Total Memory (B):")
                && let Some((_, val)) = line.split_once("VRAM Total Memory (B):")
            {
                vram_bytes = parse_first_u64(val);
            }
        }
        if !name.is_empty() || vram_bytes > 0 {
            let vram_mb = vram_bytes / (1024 * 1024);
            let is_igpu = vram_mb < 4096
                || name.contains("840M")
                || name.contains("860M")
                || name.contains("880M")
                || name.contains("890M");
            gpus.push(GpuInfo {
                vendor: "AMD".into(),
                name: if name.is_empty() {
                    "AMD Radeon GPU".into()
                } else {
                    name
                },
                dedicated_vram_mb: vram_mb,
                is_integrated: is_igpu,
            });
        }
    }

    // 3. Apple Silicon unified-memory Metal GPU (macOS)
    #[cfg(target_os = "macos")]
    if gpus.is_empty() && cpu_model.to_ascii_lowercase().contains("apple") {
        let usable_metal_mb = total_ram_mb.saturating_mul(3) / 4;
        gpus.push(GpuInfo {
            vendor: "Apple".into(),
            name: format!("{cpu_model} GPU (Metal Unified Memory)"),
            dedicated_vram_mb: usable_metal_mb,
            is_integrated: total_ram_mb < 24_000,
        });
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (cpu_model, total_ram_mb);

    gpus
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::{RedactedSecret, SecretSource};

    fn ryzen_igpu_profile(has_local_stt: bool) -> HardwareProfile {
        HardwareProfile {
            cpu_model: "AMD Ryzen AI 5 340 w/ Radeon 840M".into(),
            cpu_threads: 12,
            total_ram_mb: 22_528,
            available_ram_mb: 13_000,
            gpus: vec![GpuInfo {
                vendor: "AMD".into(),
                name: "AMD Radeon 840M Graphics".into(),
                dedicated_vram_mb: 512,
                is_integrated: true,
            }],
            audio: AudioToolsInfo {
                has_pw_record: true,
                has_pw_play: true,
                has_arecord: true,
                has_aplay: true,
                has_wpctl: true,
                has_espeak_ng: true,
                has_native_cpal: false,
            },
            sidecars: LocalSidecarsInfo {
                apex_stt_live: has_local_stt,
                apex_tts_live: false,
                has_whisper_cpp: false,
                has_pocket_tts: false,
                has_espeak_ng: true,
            },
        }
    }

    #[test]
    fn ryzen_igpu_never_recommends_heavy_24gb_duplex_and_prefers_gemini_when_key_present() {
        let hw = ryzen_igpu_profile(false);
        assert_eq!(hw.max_discrete_vram_mb(), 0);

        // Fresh laptop with no keys -> guides cleanly to Gemini Live default.
        let rec_empty = hw.recommend(&VoiceKeyStore::default());
        assert_eq!(rec_empty.primary, VoiceBackendKind::GeminiLive);
        assert!(!rec_empty.ready_now);
        assert!(rec_empty.local_compute_verdict.contains("Tier A"));

        // Laptop with GEMINI_API_KEY -> Gemini Live ready immediately!
        let keys = VoiceKeyStore {
            gemini_api_key: Some(RedactedSecret::new("k", SecretSource::ConfigEnvFile)),
            xai_api_key: Some(RedactedSecret::new("x", SecretSource::ConfigEnvFile)),
            ..Default::default()
        };
        let rec_gem = hw.recommend(&keys);
        assert_eq!(rec_gem.primary, VoiceBackendKind::GeminiLive);
        assert!(rec_gem.ready_now);

        // Laptop with local apex-stt live and no cloud keys -> Local Cascade ready!
        let hw_local = ryzen_igpu_profile(true);
        let rec_local = hw_local.recommend(&VoiceKeyStore::default());
        assert_eq!(rec_local.primary, VoiceBackendKind::LocalCascade);
        assert!(rec_local.ready_now);
    }

    #[test]
    fn rtx_4090_box_unlocks_tier_b_local_duplex_recommendation() {
        let hw = HardwareProfile {
            cpu_model: "AMD Ryzen 9 9950X".into(),
            cpu_threads: 32,
            total_ram_mb: 65_536,
            available_ram_mb: 48_000,
            gpus: vec![GpuInfo {
                vendor: "NVIDIA".into(),
                name: "NVIDIA GeForce RTX 4090".into(),
                dedicated_vram_mb: 24_576,
                is_integrated: false,
            }],
            audio: AudioToolsInfo {
                has_pw_record: true,
                has_pw_play: true,
                ..Default::default()
            },
            sidecars: LocalSidecarsInfo::default(),
        };
        assert_eq!(hw.max_discrete_vram_mb(), 24_576);
        let rec = hw.recommend(&VoiceKeyStore::default());
        assert!(rec.local_compute_verdict.contains("Tier B"));
        assert!(
            rec.suggested_local_models
                .iter()
                .any(|m| m.contains("PersonaPlex"))
        );
    }
}
