//! Cross-platform audio capture/playback transport (`16 kHz` PCM16 in / `24 kHz` PCM16 out)
//! with native Linux PipeWire (`pw-record` / `pw-play`), ALSA (`arecord` / `aplay`) fallback,
//! `<20ms` instant playback kill on barge-in, WAV encoding, and honest device listing.

use anyhow::{Context, Result, bail};
use std::process::{Command, Stdio};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, ChildStdout, Command as TokioCommand};
use tokio::sync::mpsc;

/// Standard capture sample rate (16 kHz mono s16le — native to Gemini Live, Grok Voice, Whisper, Smart Turn).
pub const CAPTURE_SAMPLE_RATE: u32 = 16_000;

/// Standard playback sample rate (24 kHz mono s16le — native to Gemini Live, Grok Voice, OpenAI Realtime, Kokoro).
pub const PLAYBACK_SAMPLE_RATE: u32 = 24_000;

/// 20ms frame size at 16 kHz mono s16le (`320 samples * 2 bytes = 640 bytes`).
pub const CAPTURE_FRAME_BYTES: usize = 640;

/// Which local audio backend drives mic capture and speaker output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioBackendKind {
    PipeWire,
    Alsa,
}

impl AudioBackendKind {
    /// Auto-detects the best local audio backend (prefers PipeWire on modern Linux desktops).
    pub fn detect() -> Result<Self> {
        if has_bin("pw-record") && has_bin("pw-play") {
            Ok(Self::PipeWire)
        } else if has_bin("arecord") && has_bin("aplay") {
            Ok(Self::Alsa)
        } else {
            bail!(
                "no local audio CLI found (install `pipewire-utils` for pw-record/pw-play or `alsa-utils` for arecord/aplay)"
            )
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PipeWire => "pipewire",
            Self::Alsa => "alsa",
        }
    }
}

/// Active continuous microphone capture stream emitting 20ms (`640`-byte) 16 kHz mono PCM16 frames.
pub struct MicCaptureStream {
    child: Child,
    pub rx: mpsc::Receiver<Vec<u8>>,
}

impl MicCaptureStream {
    /// Spawns native PipeWire (`pw-record`) or ALSA (`arecord`) capture streaming raw 16 kHz mono s16le PCM.
    pub fn start(backend: AudioBackendKind, device: Option<&str>) -> Result<Self> {
        let mut cmd = match backend {
            AudioBackendKind::PipeWire => {
                let mut c = TokioCommand::new("pw-record");
                c.args([
                    "--raw",
                    "--format",
                    "s16",
                    "--rate",
                    &CAPTURE_SAMPLE_RATE.to_string(),
                    "--channels",
                    "1",
                ]);
                if let Some(dev) = device {
                    c.args(["--target", dev]);
                }
                c.arg("-");
                c
            }
            AudioBackendKind::Alsa => {
                let mut c = TokioCommand::new("arecord");
                c.args([
                    "-q",
                    "-t",
                    "raw",
                    "-f",
                    "S16_LE",
                    "-r",
                    &CAPTURE_SAMPLE_RATE.to_string(),
                    "-c",
                    "1",
                ]);
                if let Some(dev) = device {
                    c.args(["-D", dev]);
                }
                c
            }
        };

        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn {} mic capture", backend.as_str()))?;
        let mut stdout: ChildStdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow::anyhow!("mic capture stdout was not piped"))?;

        let (tx, rx) = mpsc::channel::<Vec<u8>>(64);
        tokio::spawn(async move {
            let mut buf = vec![0u8; CAPTURE_FRAME_BYTES];
            while stdout.read_exact(&mut buf).await.is_ok() {
                if tx.send(buf.clone()).await.is_err() {
                    break;
                }
            }
        });

        Ok(Self { child, rx })
    }

    /// Cleanly terminates the mic capture subprocess.
    pub async fn stop(&mut self) {
        let _ = self.child.kill().await;
    }
}

/// Interruptible streaming speaker player (`24 kHz` mono s16le PCM) with `<20ms` instant flush on barge-in.
pub struct InterruptibleSpeaker {
    backend: AudioBackendKind,
    sample_rate: u32,
    device: Option<String>,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
}

impl InterruptibleSpeaker {
    #[must_use]
    pub fn new(backend: AudioBackendKind, sample_rate: u32, device: Option<String>) -> Self {
        Self {
            backend,
            sample_rate,
            device,
            child: None,
            stdin: None,
        }
    }

    /// Writes raw PCM16 mono bytes to the active speaker pipeline, spawning lazily on first chunk.
    pub async fn write_pcm(&mut self, pcm: &[u8]) -> Result<()> {
        if pcm.is_empty() {
            return Ok(());
        }
        if self.stdin.is_none() {
            self.spawn_player()?;
        }
        if let Some(ref mut stdin) = self.stdin
            && let Err(err) = stdin.write_all(pcm).await
        {
            tracing::debug!(%err, "speaker stdin broken; respawning on next chunk");
            self.flush().await;
        }
        Ok(())
    }

    /// Immediately kills the playback sink process so queued audio cuts off in `<20ms` on barge-in!
    pub async fn flush(&mut self) {
        self.stdin.take();
        if let Some(mut child) = self.child.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }

    fn spawn_player(&mut self) -> Result<()> {
        let mut cmd = match self.backend {
            AudioBackendKind::PipeWire => {
                let mut c = TokioCommand::new("pw-play");
                c.args([
                    "--raw",
                    "--format",
                    "s16",
                    "--rate",
                    &self.sample_rate.to_string(),
                    "--channels",
                    "1",
                ]);
                if let Some(ref dev) = self.device {
                    c.args(["--target", dev]);
                }
                c.arg("-");
                c
            }
            AudioBackendKind::Alsa => {
                let mut c = TokioCommand::new("aplay");
                c.args([
                    "-q",
                    "-t",
                    "raw",
                    "-f",
                    "S16_LE",
                    "-r",
                    &self.sample_rate.to_string(),
                    "-c",
                    "1",
                ]);
                if let Some(ref dev) = self.device {
                    c.args(["-D", dev]);
                }
                c
            }
        };

        cmd.stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn {} speaker player", self.backend.as_str()))?;
        self.stdin = child.stdin.take();
        self.child = Some(child);
        Ok(())
    }
}

/// Wraps raw mono signed 16-bit little-endian PCM bytes in a canonical 44-byte RIFF/WAVE header.
/// Useful for posting captured speech to local `apex-stt` / Whisper HTTP endpoints or `whisper-cpp`.
#[must_use]
pub fn encode_wav_pcm16_mono(pcm: &[u8], sample_rate: u32) -> Vec<u8> {
    let data_len = u32::try_from(pcm.len()).unwrap_or(u32::MAX);
    let riff_len = 36u32.saturating_add(data_len);
    let byte_rate = sample_rate.saturating_mul(2);

    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_len.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM format = 1
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

/// Discovered PipeWire audio input source with exact `node.name` usable with `pw-record --target`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PipeWireSourceInfo {
    pub id: u32,
    pub is_default: bool,
    pub description: String,
    pub node_name: String,
}

/// Quick live health classification of a capture source (200ms probe).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MicHealth {
    Healthy,
    /// Flat DC rail (e.g. AMD Ryzen AI `acp-pdm-mach` Linux DMIC pegged at -32768).
    DcRailed,
    /// Zero audio bytes / completely silent or unreachable.
    SilentOrUnavailable,
}

/// Result of auto-selecting a healthy capture device before launching voice capture.
#[derive(Debug, Clone)]
pub struct CaptureSelection {
    pub device: Option<String>,
    pub notice: Option<String>,
}

/// Parses `wpctl status` Audio -> Sources and inspects each source for its `node.name`.
#[must_use]
pub fn probe_pipewire_audio_sources() -> Vec<PipeWireSourceInfo> {
    let Ok(out) = Command::new("wpctl").arg("status").output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let full = String::from_utf8_lossy(&out.stdout);
    let mut in_audio = false;
    let mut in_sources = false;
    let mut raw_ids: Vec<(u32, bool, String)> = Vec::new();

    for line in full.lines() {
        if line.starts_with("Audio") {
            in_audio = true;
            continue;
        }
        if in_audio
            && !line.starts_with(' ')
            && !line.starts_with('├')
            && !line.starts_with('└')
            && !line.starts_with('│')
            && !line.is_empty()
        {
            break;
        }
        if !in_audio {
            continue;
        }
        if line.contains("Sources:") {
            in_sources = true;
            continue;
        }
        if in_sources
            && (line.contains("Filters:")
                || line.contains("Streams:")
                || line.contains("Sinks:")
                || line.contains("Devices:"))
        {
            in_sources = false;
            continue;
        }
        if !in_sources {
            continue;
        }

        let trimmed = line.trim_start_matches([' ', '│', '├', '└', '─']).trim();
        let (is_default, rest) = if let Some(after_star) = trimmed.strip_prefix('*') {
            (true, after_star.trim())
        } else {
            (false, trimmed)
        };
        let Some((id_part, label_part)) = rest.split_once('.') else {
            continue;
        };
        let Ok(id) = id_part.trim().parse::<u32>() else {
            continue;
        };
        let desc = label_part
            .split('[')
            .next()
            .unwrap_or(label_part)
            .trim()
            .to_string();
        raw_ids.push((id, is_default, desc));
    }

    let mut sources = Vec::new();
    for (id, is_default, fallback_desc) in raw_ids {
        let Ok(insp) = Command::new("wpctl")
            .args(["inspect", &id.to_string()])
            .output()
        else {
            continue;
        };
        if !insp.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&insp.stdout);
        let node_name = extract_wpctl_prop(&text, "node.name").unwrap_or_default();
        let description = extract_wpctl_prop(&text, "node.description").unwrap_or(fallback_desc);
        if !node_name.is_empty() {
            sources.push(PipeWireSourceInfo {
                id,
                is_default,
                description,
                node_name,
            });
        }
    }
    sources
}

fn extract_wpctl_prop(inspect_out: &str, key: &str) -> Option<String> {
    for line in inspect_out.lines() {
        let cleaned = line.trim().trim_start_matches('*').trim();
        if let Some(rest) = cleaned.strip_prefix(key)
            && let Some((_, val)) = rest.split_once('=')
        {
            let trimmed = val.trim().trim_matches('"').trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Samples ~200ms of PCM from a PipeWire source to detect DC-railed (broken Linux DMIC) mics.
pub async fn probe_pipewire_source_health(target_node_name: Option<&str>) -> MicHealth {
    let mut cmd = TokioCommand::new("pw-record");
    cmd.args([
        "--raw",
        "--format",
        "s16",
        "--rate",
        &CAPTURE_SAMPLE_RATE.to_string(),
        "--channels",
        "1",
    ]);
    if let Some(target) = target_node_name {
        cmd.args(["--target", target]);
    }
    cmd.arg("-")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let Ok(mut child) = cmd.spawn() else {
        return MicHealth::SilentOrUnavailable;
    };
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill().await;
        return MicHealth::SilentOrUnavailable;
    };

    // Read 200ms (6400 bytes @ 16 kHz s16le) with a 1.2s safety timeout.
    let mut buf = vec![0u8; CAPTURE_FRAME_BYTES * 10];
    let read_ok = tokio::time::timeout(
        std::time::Duration::from_millis(1200),
        stdout.read_exact(&mut buf),
    )
    .await
    .is_ok_and(|r| r.is_ok());

    let _ = child.kill().await;
    let _ = child.wait().await;

    if !read_ok {
        return MicHealth::SilentOrUnavailable;
    }
    if crate::denoise::is_dc_railed_pcm16(&buf) {
        return MicHealth::DcRailed;
    }
    let metrics = crate::duplex::analyze_pcm16_le(&buf);
    if metrics.dbfs <= -95.0 {
        MicHealth::SilentOrUnavailable
    } else {
        MicHealth::Healthy
    }
}

/// Auto-selects a healthy capture source when the user didn't pass `--capture-device`,
/// automatically healing DC-railed Linux DMIC defaults (e.g. AMD Ryzen AI `Mic1` -> `Mic2`)!
pub async fn select_healthy_capture_device(
    backend: AudioBackendKind,
    requested: Option<&str>,
) -> CaptureSelection {
    if let Some(explicit) = requested {
        return CaptureSelection {
            device: Some(explicit.to_string()),
            notice: None,
        };
    }
    if backend != AudioBackendKind::PipeWire {
        return CaptureSelection {
            device: None,
            notice: None,
        };
    }

    let default_health = probe_pipewire_source_health(None).await;
    if default_health == MicHealth::Healthy {
        return CaptureSelection {
            device: None,
            notice: None,
        };
    }

    let sources = probe_pipewire_audio_sources();
    for src in sources.iter().filter(|s| !s.is_default) {
        if probe_pipewire_source_health(Some(&src.node_name)).await == MicHealth::Healthy {
            let reason = match default_health {
                MicHealth::DcRailed => "default PipeWire mic is DC-railed (pegged near -32768)",
                MicHealth::SilentOrUnavailable => "default PipeWire mic produced no audio",
                MicHealth::Healthy => "default mic healthy",
            };
            return CaptureSelection {
                device: Some(src.node_name.clone()),
                notice: Some(format!(
                    "Auto-healed mic: {reason} -> switched to \"{}\" ({})",
                    src.description, src.node_name
                )),
            };
        }
    }

    CaptureSelection {
        device: None,
        notice: if default_health == MicHealth::DcRailed {
            Some(
                "Warning: default PipeWire mic appears DC-railed (constant clip) and no alternate healthy mic was found; pass `--capture-device <node.name>`."
                    .into(),
            )
        } else {
            None
        },
    }
}

/// Enumerates visible audio capture & playback devices (`wpctl status` on PipeWire, fallback `arecord -l`).
pub fn list_audio_devices_report() -> String {
    if let Ok(out) = Command::new("wpctl").arg("status").output()
        && out.status.success()
    {
        let full = String::from_utf8_lossy(&out.stdout);
        // Extract just the Audio section (Sinks + Sources) for crisp readability.
        let mut lines = Vec::new();
        let mut in_audio = false;
        for line in full.lines() {
            if line.starts_with("Audio") {
                in_audio = true;
            } else if in_audio
                && !line.starts_with(' ')
                && !line.starts_with('├')
                && !line.starts_with('└')
                && !line.starts_with('│')
                && !line.is_empty()
            {
                break;
            }
            if in_audio {
                lines.push(line);
            }
        }
        if !lines.is_empty() {
            let mut report = format!(
                "PipeWire Audio Devices (`wpctl status`):\n{}",
                lines.join("\n")
            );
            let sources = probe_pipewire_audio_sources();
            if !sources.is_empty() {
                report
                    .push_str("\n\nCopy-paste `--capture-device` targets (PipeWire node.name):\n");
                for src in sources {
                    let marker = if src.is_default {
                        "* (default)"
                    } else {
                        "           "
                    };
                    report.push_str(&format!(
                        "  {} {:>3}. {}  ->  --capture-device {}\n",
                        marker, src.id, src.description, src.node_name
                    ));
                }
            }
            return report;
        }
    }

    if let Ok(out) = Command::new("arecord").arg("-l").output()
        && out.status.success()
    {
        return format!(
            "ALSA Capture Devices (`arecord -l`):\n{}",
            String::from_utf8_lossy(&out.stdout).trim()
        );
    }

    "No PipeWire (`wpctl`) or ALSA (`arecord`) device listing tool found on PATH.".to_string()
}

fn has_bin(name: &str) -> bool {
    Command::new("which")
        .arg(name)
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Linearly resamples mono little-endian `s16le` PCM between sample rates (e.g. 16 kHz -> 24 kHz
/// for Grok/OpenAI Realtime, or 22.05 kHz -> 24 kHz for `espeak-ng`).
#[must_use]
pub fn resample_pcm16_mono(pcm: &[u8], src_rate: u32, dst_rate: u32) -> Vec<u8> {
    if pcm.len() < 2 || src_rate == 0 || dst_rate == 0 || src_rate == dst_rate {
        return pcm.to_vec();
    }
    let (chunks, _) = pcm.as_chunks::<2>();
    let src_samples: Vec<f32> = chunks
        .iter()
        .map(|c| f32::from(i16::from_le_bytes(*c)))
        .collect();
    if src_samples.is_empty() {
        return Vec::new();
    }

    let ratio = f64::from(src_rate) / f64::from(dst_rate);
    let out_len = ((src_samples.len() as f64) * f64::from(dst_rate) / f64::from(src_rate))
        .round()
        .max(1.0) as usize;

    let mut out = Vec::with_capacity(out_len * 2);
    let max_idx = src_samples.len() - 1;
    for i in 0..out_len {
        let pos = (i as f64) * ratio;
        let idx = (pos.floor() as usize).min(max_idx);
        let frac = (pos - (idx as f64)) as f32;
        let s0 = src_samples[idx];
        let s1 = src_samples[(idx + 1).min(max_idx)];
        let val = (s0 + (s1 - s0) * frac).round().clamp(-32768.0, 32767.0) as i16;
        out.extend_from_slice(&val.to_le_bytes());
    }
    out
}

/// Decodes a RIFF/WAVE buffer (PCM16 format `1` OR IEEE float32 format `3`, e.g. Kokoro `apex-tts`
/// or `espeak-ng`) into canonical 24 kHz mono little-endian `s16le` PCM ready for `InterruptibleSpeaker`.
pub fn decode_wav_to_pcm16_24k_mono(wav: &[u8]) -> Result<Vec<u8>> {
    anyhow::ensure!(
        wav.len() >= 12 && &wav[0..4] == b"RIFF" && &wav[8..12] == b"WAVE",
        "invalid WAV header (missing RIFF/WAVE magic)"
    );

    let mut audio_format: u16 = 0;
    let mut channels: u16 = 0;
    let mut sample_rate: u32 = 0;
    let mut bits_per_sample: u16 = 0;
    let mut data_slice: Option<&[u8]> = None;

    let mut offset = 12usize;
    while offset + 8 <= wav.len() {
        let chunk_id = &wav[offset..offset + 4];
        let chunk_size = u32::from_le_bytes([
            wav[offset + 4],
            wav[offset + 5],
            wav[offset + 6],
            wav[offset + 7],
        ]) as usize;
        let body_start = offset + 8;
        let body_end = body_start.saturating_add(chunk_size).min(wav.len());
        let body = &wav[body_start..body_end];

        if chunk_id == b"fmt " && body.len() >= 16 {
            audio_format = u16::from_le_bytes([body[0], body[1]]);
            channels = u16::from_le_bytes([body[2], body[3]]);
            sample_rate = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
            bits_per_sample = u16::from_le_bytes([body[14], body[15]]);
            // WAVE_FORMAT_EXTENSIBLE (0xFFFE, emitted by hound / apex-tts Kokoro) stores the real
            // SubFormat tag (1 = PCM, 3 = IEEE float) in the first two bytes of the 16-byte GUID at offset 24.
            if audio_format == 0xFFFE && body.len() >= 26 {
                audio_format = u16::from_le_bytes([body[24], body[25]]);
            }
        } else if chunk_id == b"data" {
            // Some streaming WAV producers (like espeak-ng --stdout) write 0xFFFF_FFFF or 0 for size.
            if chunk_size == 0
                || chunk_size == u32::MAX as usize
                || body_end < wav.len() && chunk_size > wav.len() - body_start
            {
                data_slice = Some(&wav[body_start..]);
            } else {
                data_slice = Some(body);
            }
            break;
        }

        // RIFF chunks are word-aligned (pad byte when chunk_size is odd).
        let padded = chunk_size.saturating_add(chunk_size % 2);
        let next = body_start.saturating_add(padded);
        if next <= offset {
            break;
        }
        offset = next;
    }

    let raw = data_slice.ok_or_else(|| anyhow::anyhow!("WAV missing `data` chunk"))?;
    anyhow::ensure!(
        channels >= 1 && sample_rate > 0,
        "WAV missing valid `fmt ` chunk (channels={channels}, rate={sample_rate})"
    );

    let mono_f32: Vec<f32> = match (audio_format, bits_per_sample) {
        (1, 16) => {
            let (chunks, _) = raw.as_chunks::<2>();
            let samples: Vec<f32> = chunks
                .iter()
                .map(|c| f32::from(i16::from_le_bytes(*c)) / 32768.0)
                .collect();
            downmix_to_mono(&samples, usize::from(channels))
        }
        (3, 32) => {
            let (chunks, _) = raw.as_chunks::<4>();
            let samples: Vec<f32> = chunks.iter().map(|c| f32::from_le_bytes(*c)).collect();
            downmix_to_mono(&samples, usize::from(channels))
        }
        (fmt, bits) => anyhow::bail!("unsupported WAV encoding (format={fmt}, bits={bits})"),
    };

    let mut mono_pcm16 = Vec::with_capacity(mono_f32.len() * 2);
    for sample in mono_f32 {
        let clamped = (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        mono_pcm16.extend_from_slice(&clamped.to_le_bytes());
    }

    Ok(resample_pcm16_mono(
        &mono_pcm16,
        sample_rate,
        PLAYBACK_SAMPLE_RATE,
    ))
}

fn downmix_to_mono(interleaved: &[f32], channels: usize) -> Vec<f32> {
    if channels <= 1 {
        return interleaved.to_vec();
    }
    let frames = interleaved.len() / channels;
    let mut out = Vec::with_capacity(frames);
    let inv = 1.0 / (channels as f32);
    for frame in 0..frames {
        let start = frame * channels;
        let sum: f32 = interleaved[start..start + channels].iter().sum();
        out.push(sum * inv);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_encoder_produces_valid_44_byte_riff_header() {
        let pcm = vec![0u8; 640];
        let wav = encode_wav_pcm16_mono(&pcm, CAPTURE_SAMPLE_RATE);
        assert_eq!(wav.len(), 44 + 640);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(
            u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]),
            16_000
        );
        assert_eq!(
            u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]),
            640
        );
    }

    #[test]
    fn decode_wav_supports_kokoro_ieee_float32_and_resamples_pcm16() {
        // Build a synthetic 24 kHz mono IEEE float32 WAV (like `apex-tts` Kokoro output).
        let float_samples: [f32; 4] = [0.0, 0.5, -0.5, 1.0];
        let mut data = Vec::new();
        for s in float_samples {
            data.extend_from_slice(&s.to_le_bytes());
        }
        let mut wav = Vec::new();
        let data_len = data.len() as u32;
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&3u16.to_le_bytes()); // IEEE float
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&24_000u32.to_le_bytes());
        wav.extend_from_slice(&(24_000u32 * 4).to_le_bytes());
        wav.extend_from_slice(&4u16.to_le_bytes());
        wav.extend_from_slice(&32u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        wav.extend_from_slice(&data);

        let decoded = decode_wav_to_pcm16_24k_mono(&wav).unwrap();
        assert_eq!(decoded.len(), 8);
        let (pairs, _) = decoded.as_chunks::<2>();
        let ints: Vec<i16> = pairs.iter().map(|p| i16::from_le_bytes(*p)).collect();
        assert_eq!(ints[0], 0);
        assert!((ints[1] - 16384).abs() <= 2);
        assert!((ints[2] + 16384).abs() <= 2);
        assert_eq!(ints[3], 32767);

        // Verify 16 kHz -> 24 kHz upsampling grows sample count by 1.5x.
        let pcm16k = vec![0u8; 320 * 2]; // 320 samples (20ms @ 16 kHz)
        let pcm24k = resample_pcm16_mono(&pcm16k, 16_000, 24_000);
        assert_eq!(pcm24k.len(), 480 * 2); // 480 samples (20ms @ 24 kHz)
    }

    #[test]
    fn decode_wav_handles_wave_format_extensible_float32_from_apex_tts() {
        let mut data = Vec::new();
        for s in [0.25f32, -0.25f32] {
            data.extend_from_slice(&s.to_le_bytes());
        }
        let mut fmt_body = vec![0u8; 40];
        fmt_body[0..2].copy_from_slice(&0xFFFEu16.to_le_bytes()); // WAVE_FORMAT_EXTENSIBLE
        fmt_body[2..4].copy_from_slice(&1u16.to_le_bytes()); // mono
        fmt_body[4..8].copy_from_slice(&24_000u32.to_le_bytes());
        fmt_body[8..12].copy_from_slice(&(24_000u32 * 4).to_le_bytes());
        fmt_body[12..14].copy_from_slice(&4u16.to_le_bytes());
        fmt_body[14..16].copy_from_slice(&32u16.to_le_bytes());
        fmt_body[16..18].copy_from_slice(&22u16.to_le_bytes()); // cbSize
        fmt_body[18..20].copy_from_slice(&32u16.to_le_bytes()); // valid bits
        fmt_body[24..26].copy_from_slice(&3u16.to_le_bytes()); // KSDATAFORMAT_SUBTYPE_IEEE_FLOAT

        let mut wav = Vec::new();
        let riff_len = (4 + 8 + fmt_body.len() + 8 + data.len()) as u32;
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&riff_len.to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&(fmt_body.len() as u32).to_le_bytes());
        wav.extend_from_slice(&fmt_body);
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
        wav.extend_from_slice(&data);

        let decoded = decode_wav_to_pcm16_24k_mono(&wav).unwrap();
        assert_eq!(decoded.len(), 4);
        let (pairs, _) = decoded.as_chunks::<2>();
        let s0 = i16::from_le_bytes(pairs[0]);
        let s1 = i16::from_le_bytes(pairs[1]);
        assert!((s0 - 8192).abs() <= 2);
        assert!((s1 + 8192).abs() <= 2);
    }
}
