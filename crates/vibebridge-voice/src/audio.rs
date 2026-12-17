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
            return format!(
                "PipeWire Audio Devices (`wpctl status`):\n{}",
                lines.join("\n")
            );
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
}
