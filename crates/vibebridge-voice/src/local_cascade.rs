//! Local Tier A PipeWire Smart Cascade voice engine (`--voice-backend local`).
//!
//! Designed for laptop CPU/iGPU hosts (like AMD Ryzen AI 5 340 + Radeon 840M) with zero cloud spend:
//! - 200ms pre-roll ring + energy/prosody VAD (`SpeechSegmenter`)
//! - Pure `DuplexController` (1.2s interruptible grace window, mind-change merging, mid-flight barge-in)
//! - Local STT fallback chain: `apex-stt` (`http://127.0.0.1:8771/transcribe`) -> `whisper-cpp`/`whisper-cli`
//! - Local TTS fallback chain: `apex-tts` Kokoro (`http://127.0.0.1:8770/synth`, 24 kHz float32 WAV)
//!   -> `espeak-ng --stdout`, chunked cleanly so barge-in kills playback in `<20ms`.

use crate::audio::{
    CAPTURE_FRAME_BYTES, CAPTURE_SAMPLE_RATE, decode_wav_to_pcm16_24k_mono, encode_wav_pcm16_mono,
};
use crate::duplex::{
    DuplexAction, DuplexController, DuplexEvent, EmphasisLevel, VoiceState, analyze_pcm16_le,
    classify_emphasis,
};
use crate::engine::{
    VoiceCommand, VoiceEvent, VoiceSessionConfig, VoiceSessionHandle, VoiceToolAction,
    VoiceToolCall,
};
use crate::env::{VoiceBackendKind, VoiceKeyStore};
use anyhow::{Context, Result, bail};
use reqwest::Client;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::time::Duration;
use tokio::sync::mpsc;

pub const DEFAULT_APEX_STT_URL: &str = "http://127.0.0.1:8771/transcribe";
pub const DEFAULT_APEX_TTS_URL: &str = "http://127.0.0.1:8770/synth";

/// Cap a single spoken capture at 60 seconds of 16 kHz mono PCM16 (~1.92 MB).
const MAX_CAPTURE_PCM_BYTES: usize = 16_000 * 2 * 60;
/// 10 frames of 20ms pre-roll = 200ms so speech onsets are never clipped.
const PRE_ROLL_FRAMES: usize = 10;
/// Minimum active speech duration (8 frames = 160ms) to avoid transcribing brief coughs/clicks.
const MIN_SPEECH_FRAMES: u32 = 8;

/// Local STT/TTS endpoint overrides used by the Smart Cascade.
#[derive(Debug, Clone)]
pub struct LocalCascadeEndpoints {
    pub stt_url: String,
    pub tts_url: String,
    pub tts_voice: Option<String>,
    pub allow_cli_fallbacks: bool,
}

impl LocalCascadeEndpoints {
    #[must_use]
    pub fn from_keys(keys: &VoiceKeyStore, voice_name: Option<String>) -> Self {
        Self {
            stt_url: keys
                .local_stt_url
                .clone()
                .unwrap_or_else(|| DEFAULT_APEX_STT_URL.to_string()),
            tts_url: keys
                .local_tts_url
                .clone()
                .unwrap_or_else(|| DEFAULT_APEX_TTS_URL.to_string()),
            tts_voice: voice_name,
            allow_cli_fallbacks: true,
        }
    }
}

/// Output produced by feeding one 20ms PCM16 frame into `SpeechSegmenter`.
#[derive(Debug, PartialEq, Eq)]
pub enum SegmentEvent {
    None,
    SpeechStarted,
    UtteranceCaptured {
        pcm16_16k: Vec<u8>,
        emphasis: EmphasisLevel,
    },
}

/// Pure energy + prosody VAD speech segmenter with 200ms pre-roll and click rejection.
#[derive(Debug)]
pub struct SpeechSegmenter {
    threshold_dbfs: f32,
    silence_tail_ms: u64,
    pre_roll: VecDeque<Vec<u8>>,
    consecutive_active: u32,
    in_speech: bool,
    active_frames: u32,
    trailing_silence_ms: u64,
    sum_speech_dbfs: f64,
    peak_dbfs: f32,
    pcm_buf: Vec<u8>,
}

impl SpeechSegmenter {
    #[must_use]
    pub fn new(threshold_dbfs: f32, silence_tail_ms: u64) -> Self {
        Self {
            threshold_dbfs,
            silence_tail_ms,
            pre_roll: VecDeque::with_capacity(PRE_ROLL_FRAMES + 1),
            consecutive_active: 0,
            in_speech: false,
            active_frames: 0,
            trailing_silence_ms: 0,
            sum_speech_dbfs: 0.0,
            peak_dbfs: -96.0,
            pcm_buf: Vec::new(),
        }
    }

    /// Feeds a 16 kHz mono PCM16 chunk (typically 640 bytes = 20ms).
    pub fn push_frame(&mut self, pcm16: &[u8]) -> SegmentEvent {
        let frame_ms = (((pcm16.len() / 2) as u64) * 1000 / u64::from(CAPTURE_SAMPLE_RATE)).max(1);
        let metrics = analyze_pcm16_le(pcm16);
        let is_voice = metrics.dbfs >= self.threshold_dbfs;

        if !self.in_speech {
            if self.pre_roll.len() >= PRE_ROLL_FRAMES {
                self.pre_roll.pop_front();
            }
            self.pre_roll.push_back(pcm16.to_vec());

            if is_voice {
                self.consecutive_active += 1;
                if self.consecutive_active >= 2 {
                    self.in_speech = true;
                    self.active_frames = self.consecutive_active;
                    self.trailing_silence_ms = 0;
                    self.sum_speech_dbfs = f64::from(metrics.dbfs);
                    self.peak_dbfs = metrics.dbfs;
                    self.pcm_buf.clear();
                    for frame in &self.pre_roll {
                        self.pcm_buf.extend_from_slice(frame);
                    }
                    return SegmentEvent::SpeechStarted;
                }
            } else {
                self.consecutive_active = 0;
            }
            return SegmentEvent::None;
        }

        // Currently capturing active speech.
        if self.pcm_buf.len() + pcm16.len() <= MAX_CAPTURE_PCM_BYTES {
            self.pcm_buf.extend_from_slice(pcm16);
        }

        if is_voice {
            self.active_frames += 1;
            self.trailing_silence_ms = 0;
            self.sum_speech_dbfs += f64::from(metrics.dbfs);
            if metrics.dbfs > self.peak_dbfs {
                self.peak_dbfs = metrics.dbfs;
            }
        } else {
            self.trailing_silence_ms += frame_ms;
            if self.trailing_silence_ms >= self.silence_tail_ms {
                return self.finalize_capture();
            }
        }

        SegmentEvent::None
    }

    /// Forces the currently buffered speech utterance to finalize immediately (e.g. `[Enter]` / PTT release).
    pub fn force_finalize(&mut self) -> SegmentEvent {
        if self.in_speech {
            self.finalize_capture()
        } else {
            SegmentEvent::None
        }
    }

    /// Aborts any in-progress speech buffer cleanly.
    pub fn reset(&mut self) {
        self.in_speech = false;
        self.consecutive_active = 0;
        self.active_frames = 0;
        self.trailing_silence_ms = 0;
        self.sum_speech_dbfs = 0.0;
        self.peak_dbfs = -96.0;
        self.pcm_buf.clear();
    }

    fn finalize_capture(&mut self) -> SegmentEvent {
        let active = self.active_frames;
        let avg_dbfs = if active > 0 {
            (self.sum_speech_dbfs / f64::from(active)) as f32
        } else {
            -96.0
        };
        let peak = self.peak_dbfs;
        let pcm = std::mem::take(&mut self.pcm_buf);
        self.reset();

        if active < MIN_SPEECH_FRAMES || pcm.len() < CAPTURE_FRAME_BYTES * 4 {
            return SegmentEvent::None;
        }

        SegmentEvent::UtteranceCaptured {
            pcm16_16k: pcm,
            emphasis: classify_emphasis(avg_dbfs, peak),
        }
    }
}

/// Transcribes 16 kHz mono PCM16 audio via local `apex-stt` HTTP (`POST /transcribe`)
/// or fallback `whisper-cpp` / `whisper-cli`. Never fakes success on failure.
pub async fn transcribe_local_pcm16(
    http: &Client,
    endpoints: &LocalCascadeEndpoints,
    pcm16_16k: &[u8],
) -> Result<String> {
    let wav = encode_wav_pcm16_mono(pcm16_16k, CAPTURE_SAMPLE_RATE);

    // 1. Try local `apex-stt` / Whisper HTTP sidecar first.
    match http
        .post(&endpoints.stt_url)
        .header("content-type", "audio/wav")
        .body(wav.clone())
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            let body = resp
                .text()
                .await
                .context("failed to read local STT response body")?;
            let text = parse_stt_response_text(&body)?;
            return Ok(text);
        }
        Ok(resp) => {
            tracing::warn!(
                status = %resp.status(),
                url = %endpoints.stt_url,
                "local HTTP STT returned non-success status"
            );
        }
        Err(err) => {
            tracing::debug!(%err, url = %endpoints.stt_url, "local HTTP STT unreachable");
        }
    }

    // 2. Fallback to `whisper-cpp` / `whisper-cli` if installed AND model path is configured.
    if endpoints.allow_cli_fallbacks
        && let Some(text) = try_whisper_cli_transcribe(&wav).await?
    {
        return Ok(text);
    }

    bail!(
        "No local STT backend responded (tried {} and whisper-cpp). Start `apex-stt` on :8771, \
         set `VIBEBRIDGE_STT_URL`, or switch to `--voice-backend gemini-live`.",
        endpoints.stt_url
    )
}

/// Parses `{"text": "..."}` JSON or plain text from local STT endpoints.
pub fn parse_stt_response_text(body: &str) -> Result<String> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if let Ok(val) = serde_json::from_str::<Value>(trimmed)
        && let Some(t) = val.get("text").and_then(Value::as_str)
    {
        return Ok(t.trim().to_string());
    }
    Ok(trimmed.to_string())
}

async fn try_whisper_cli_transcribe(wav: &[u8]) -> Result<Option<String>> {
    let bin = ["whisper-cpp", "whisper-cli"].into_iter().find(|b| {
        std::process::Command::new("which")
            .arg(b)
            .output()
            .is_ok_and(|o| o.status.success())
    });
    let Some(bin) = bin else {
        return Ok(None);
    };
    let Some(model) = std::env::var("WHISPER_MODEL")
        .ok()
        .filter(|s| !s.trim().is_empty())
    else {
        return Ok(None);
    };

    let tmp_wav = std::env::temp_dir().join(format!("vibebridge-stt-{}.wav", std::process::id()));
    tokio::fs::write(&tmp_wav, wav).await?;
    let out = tokio::process::Command::new(bin)
        .args(["-m", &model, "-f"])
        .arg(&tmp_wav)
        .args(["--no-timestamps", "-nt"])
        .output()
        .await;
    let _ = tokio::fs::remove_file(&tmp_wav).await;

    let out = out.context("failed to invoke whisper CLI")?;
    if !out.status.success() {
        return Ok(None);
    }
    Ok(Some(
        String::from_utf8_lossy(&out.stdout).trim().to_string(),
    ))
}

/// Synthesizes short spoken coach text into canonical 24 kHz mono `s16le` PCM bytes via:
/// 1. `apex-tts` Kokoro HTTP (`POST /synth` -> 24 kHz IEEE float32 WAV -> decoded to s16le!)
/// 2. `espeak-ng --stdout` fallback (22.05 kHz PCM16 WAV -> resampled to 24 kHz s16le!)
pub async fn synthesize_local_tts_pcm24k(
    http: &Client,
    endpoints: &LocalCascadeEndpoints,
    text: &str,
) -> Result<Vec<u8>> {
    let clean = text.trim();
    if clean.is_empty() {
        return Ok(Vec::new());
    }

    // 1. Try `apex-tts` Kokoro sidecar.
    let mut payload = json!({ "text": clean });
    if let Some(ref voice) = endpoints.tts_voice {
        payload["voice"] = Value::String(voice.clone());
    }

    match http.post(&endpoints.tts_url).json(&payload).send().await {
        Ok(resp) if resp.status().is_success() => {
            let wav_bytes = resp
                .bytes()
                .await
                .context("failed to read local TTS WAV bytes")?;
            if !wav_bytes.is_empty() {
                return decode_wav_to_pcm16_24k_mono(&wav_bytes);
            }
        }
        Ok(resp) => {
            tracing::debug!(
                status = %resp.status(),
                url = %endpoints.tts_url,
                "local HTTP TTS returned non-success; falling back"
            );
        }
        Err(err) => {
            tracing::debug!(%err, url = %endpoints.tts_url, "local HTTP TTS unreachable; falling back");
        }
    }

    // 2. Fallback to `espeak-ng --stdout` (installed on virtually every Linux desktop).
    if endpoints.allow_cli_fallbacks {
        let out = tokio::process::Command::new("espeak-ng")
            .args(["--stdout", clean])
            .output()
            .await;
        if let Ok(o) = out
            && o.status.success()
            && !o.stdout.is_empty()
        {
            return decode_wav_to_pcm16_24k_mono(&o.stdout);
        }
    }

    bail!(
        "No local TTS backend responded (tried {} and espeak-ng).",
        endpoints.tts_url
    )
}

/// Spawns the Local Tier A PipeWire Smart Cascade background actor.
pub async fn spawn_local_cascade(
    config: VoiceSessionConfig,
    keys: &VoiceKeyStore,
) -> Result<VoiceSessionHandle> {
    let endpoints = LocalCascadeEndpoints::from_keys(keys, config.voice_name.clone());
    spawn_local_cascade_with_endpoints(config, endpoints).await
}

/// Spawns the Local Tier A Smart Cascade actor with explicit endpoints (used in tests and custom setups).
pub async fn spawn_local_cascade_with_endpoints(
    config: VoiceSessionConfig,
    endpoints: LocalCascadeEndpoints,
) -> Result<VoiceSessionHandle> {
    let http = Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .context("failed to construct reqwest client for local voice cascade")?;

    let (cmd_tx, mut cmd_rx) = mpsc::channel::<VoiceCommand>(128);
    let (event_tx, event_rx) = mpsc::channel::<VoiceEvent>(256);

    let _ = event_tx
        .send(VoiceEvent::Connected {
            backend: VoiceBackendKind::LocalCascade,
            model: format!(
                "local-cascade (stt={}, tts={})",
                endpoints.stt_url, endpoints.tts_url
            ),
            summary: format!(
                "Local Smart Cascade ready (grace={}ms, VAD={} dBFS)",
                config.grace_ms, config.vad_threshold_dbfs
            ),
        })
        .await;

    tokio::spawn(async move {
        let mut segmenter = SpeechSegmenter::new(config.vad_threshold_dbfs, config.silence_tail_ms);
        let mut controller = DuplexController::new(config.grace_ms);
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        let (stt_tx, mut stt_rx) = mpsc::channel::<(Result<String>, EmphasisLevel)>(8);
        let mut call_seq: u64 = 0;

        loop {
            tokio::select! {
                _ = tick.tick() => {
                    let actions = controller.handle(DuplexEvent::Tick {
                        elapsed: Duration::from_millis(100),
                    });
                    if !emit_duplex_actions(&actions, &event_tx, &mut call_seq).await {
                        break;
                    }
                    if let VoiceState::Staging { transcript, emphasis, remaining_ms } = controller.state()
                        && event_tx.send(VoiceEvent::StagingUpdate {
                            buffered_text: transcript.clone(),
                            remaining_ms: *remaining_ms,
                            emphasis: *emphasis,
                        }).await.is_err()
                    {
                        break;
                    }
                }
                Some((stt_res, emphasis)) = stt_rx.recv() => {
                    match stt_res {
                        Ok(transcript) => {
                            let clean = transcript.trim();
                            if clean.is_empty() {
                                let actions = controller.handle(DuplexEvent::ManualCancel);
                                if !emit_duplex_actions(&actions, &event_tx, &mut call_seq).await {
                                    break;
                                }
                                continue;
                            }
                            let _ = event_tx.send(VoiceEvent::UserTranscript {
                                text: clean.to_string(),
                                is_final: false,
                            }).await;
                            let actions = controller.handle(DuplexEvent::UtteranceFinalized {
                                transcript: clean.to_string(),
                                emphasis,
                            });
                            if !emit_duplex_actions(&actions, &event_tx, &mut call_seq).await {
                                break;
                            }
                        }
                        Err(err) => {
                            let _ = event_tx.send(VoiceEvent::Error(err.to_string())).await;
                        }
                    }
                }
                cmd = cmd_rx.recv() => {
                    let Some(cmd) = cmd else { break };
                    match cmd {
                        VoiceCommand::AudioChunkPcm16(pcm) => {
                            match segmenter.push_frame(&pcm) {
                                SegmentEvent::None => {}
                                SegmentEvent::SpeechStarted => {
                                    let actions = controller.handle(DuplexEvent::SpeechStarted);
                                    if !emit_duplex_actions(&actions, &event_tx, &mut call_seq).await {
                                        break;
                                    }
                                }
                                SegmentEvent::UtteranceCaptured { pcm16_16k, emphasis } => {
                                    let http_c = http.clone();
                                    let ep_c = endpoints.clone();
                                    let tx_c = stt_tx.clone();
                                    tokio::spawn(async move {
                                        let res = transcribe_local_pcm16(&http_c, &ep_c, &pcm16_16k).await;
                                        let _ = tx_c.send((res, emphasis)).await;
                                    });
                                }
                            }
                        }
                        VoiceCommand::TextPrompt(text) => {
                            let actions = controller.handle(DuplexEvent::UtteranceFinalized {
                                transcript: text,
                                emphasis: EmphasisLevel::Normal,
                            });
                            if !emit_duplex_actions(&actions, &event_tx, &mut call_seq).await {
                                break;
                            }
                        }
                        VoiceCommand::CommitTurn => {
                            if let SegmentEvent::UtteranceCaptured { pcm16_16k, emphasis } = segmenter.force_finalize() {
                                let http_c = http.clone();
                                let ep_c = endpoints.clone();
                                let tx_c = stt_tx.clone();
                                tokio::spawn(async move {
                                    let res = transcribe_local_pcm16(&http_c, &ep_c, &pcm16_16k).await;
                                    let _ = tx_c.send((res, emphasis)).await;
                                });
                            } else {
                                let actions = controller.handle(DuplexEvent::ForceDispatchNow);
                                if !emit_duplex_actions(&actions, &event_tx, &mut call_seq).await {
                                    break;
                                }
                            }
                        }
                        VoiceCommand::Interrupt => {
                            segmenter.reset();
                            let actions = controller.handle(DuplexEvent::ManualCancel);
                            if !emit_duplex_actions(&actions, &event_tx, &mut call_seq).await {
                                break;
                            }
                        }
                        VoiceCommand::SpeakText(text) => {
                            let http_c = http.clone();
                            let ep_c = endpoints.clone();
                            let ev_tx = event_tx.clone();
                            tokio::spawn(async move {
                                match synthesize_local_tts_pcm24k(&http_c, &ep_c, &text).await {
                                    Ok(pcm24k) if !pcm24k.is_empty() => {
                                        let _ = ev_tx.send(VoiceEvent::CoachTranscript {
                                            text: text.clone(),
                                            is_final: true,
                                        }).await;
                                        // Chunk into ~100ms slices (4800 bytes @ 24 kHz s16le) for crisp barge-in responsiveness.
                                        for slice in pcm24k.chunks(4800) {
                                            if ev_tx.send(VoiceEvent::AudioOutPcm24k(slice.to_vec())).await.is_err() {
                                                break;
                                            }
                                        }
                                        let _ = ev_tx.send(VoiceEvent::TurnComplete).await;
                                    }
                                    Ok(_) => {}
                                    Err(err) => {
                                        let _ = ev_tx.send(VoiceEvent::Status(format!(
                                            "Local TTS unavailable ({err}); Live Mirror shown in HUD."
                                        ))).await;
                                    }
                                }
                            });
                        }
                        VoiceCommand::WorkerStatusUpdate { is_active, .. } => {
                            if !is_active {
                                let actions = controller.handle(DuplexEvent::WorkerTurnFinished);
                                if !emit_duplex_actions(&actions, &event_tx, &mut call_seq).await {
                                    break;
                                }
                            }
                        }
                        VoiceCommand::ToolResponse(_) => {}
                        VoiceCommand::Shutdown => break,
                    }
                }
            }
        }
    });

    Ok(VoiceSessionHandle {
        backend: VoiceBackendKind::LocalCascade,
        cmd_tx,
        event_rx,
    })
}

async fn emit_duplex_actions(
    actions: &[DuplexAction],
    event_tx: &mpsc::Sender<VoiceEvent>,
    call_seq: &mut u64,
) -> bool {
    for action in actions {
        let ev = match action {
            DuplexAction::FlushPlayback => VoiceEvent::InterruptPlayback {
                reason: "local VAD barge-in".into(),
            },
            DuplexAction::ShowStaging {
                transcript,
                emphasis,
                grace_ms,
            } => VoiceEvent::StagingUpdate {
                buffered_text: transcript.clone(),
                remaining_ms: *grace_ms,
                emphasis: *emphasis,
            },
            DuplexAction::StagedCleared { reason } => VoiceEvent::Status(reason.clone()),
            DuplexAction::DispatchPrompt { prompt } => {
                let emphasis = if prompt.contains("[emphasis: high, urgent]") {
                    EmphasisLevel::Urgent
                } else if prompt.contains("[emphasis: high]") {
                    EmphasisLevel::High
                } else {
                    EmphasisLevel::Normal
                };
                if event_tx
                    .send(VoiceEvent::UserTranscript {
                        text: prompt.clone(),
                        is_final: true,
                    })
                    .await
                    .is_err()
                {
                    return false;
                }
                VoiceEvent::LocalPromptReady {
                    prompt: prompt.clone(),
                    emphasis,
                    rollback_previous_turn: false,
                }
            }
            DuplexAction::CancelActiveWorkerTurn { reason } => {
                *call_seq += 1;
                VoiceEvent::ToolCall(Box::new(VoiceToolCall {
                    call_id: format!("local_cancel_{call_seq}"),
                    tool_name: "cancel_active_turn".into(),
                    action: VoiceToolAction::CancelActiveTurn {
                        reason: reason.clone(),
                    },
                }))
            }
            DuplexAction::UndoLastCheckpoint { reason } => {
                *call_seq += 1;
                VoiceEvent::ToolCall(Box::new(VoiceToolCall {
                    call_id: format!("local_undo_{call_seq}"),
                    tool_name: "undo_last_turn".into(),
                    action: VoiceToolAction::UndoLastTurn {
                        reason: reason.clone(),
                    },
                }))
            }
        };
        if event_tx.send(ev).await.is_err() {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn loud_pcm_frame(amplitude: i16) -> Vec<u8> {
        let mut buf = Vec::with_capacity(CAPTURE_FRAME_BYTES);
        for i in 0..(CAPTURE_FRAME_BYTES / 2) {
            let s = if i % 2 == 0 { amplitude } else { -amplitude };
            buf.extend_from_slice(&s.to_le_bytes());
        }
        buf
    }

    fn silent_pcm_frame() -> Vec<u8> {
        vec![0u8; CAPTURE_FRAME_BYTES]
    }

    fn synthetic_float32_wav_24k() -> Vec<u8> {
        let mut data = Vec::new();
        for i in 0..480 {
            let val = ((i as f32) / 480.0).sin() * 0.5;
            data.extend_from_slice(&val.to_le_bytes());
        }
        let data_len = data.len() as u32;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&3u16.to_le_bytes()); // IEEE float32 (Kokoro format!)
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&24_000u32.to_le_bytes());
        wav.extend_from_slice(&(24_000u32 * 4).to_le_bytes());
        wav.extend_from_slice(&4u16.to_le_bytes());
        wav.extend_from_slice(&32u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        wav.extend_from_slice(&data);
        wav
    }

    async fn spawn_mock_http_server(
        content_type: &'static str,
        responses: Vec<Vec<u8>>,
    ) -> std::net::SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for body in responses {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                // Read headers + body cleanly enough for tiny loopback test requests.
                let mut req_buf = vec![0u8; 65536];
                let _ = stream.read(&mut req_buf).await;
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes()).await;
                let _ = stream.write_all(&body).await;
                let _ = stream.shutdown().await;
            }
        });
        addr
    }

    #[test]
    fn speech_segmenter_detects_loud_speech_and_tags_high_emphasis() {
        let mut seg = SpeechSegmenter::new(-34.0, 200);
        // 1 silent frame -> None
        assert_eq!(seg.push_frame(&silent_pcm_frame()), SegmentEvent::None);
        // 2 loud frames -> SpeechStarted
        assert_eq!(seg.push_frame(&loud_pcm_frame(12000)), SegmentEvent::None);
        assert_eq!(
            seg.push_frame(&loud_pcm_frame(12000)),
            SegmentEvent::SpeechStarted
        );
        // 10 more loud frames (~240ms total)
        for _ in 0..10 {
            assert_eq!(seg.push_frame(&loud_pcm_frame(12000)), SegmentEvent::None);
        }
        // 10 silent frames (200ms silence tail) -> UtteranceCaptured with High/Urgent emphasis
        let mut captured = None;
        for _ in 0..10 {
            if let SegmentEvent::UtteranceCaptured {
                pcm16_16k,
                emphasis,
            } = seg.push_frame(&silent_pcm_frame())
            {
                captured = Some((pcm16_16k, emphasis));
                break;
            }
        }
        let (pcm, emphasis) = captured.expect("should capture speech utterance");
        assert!(pcm.len() >= CAPTURE_FRAME_BYTES * 10);
        assert_ne!(emphasis, EmphasisLevel::Normal);
    }

    #[tokio::test]
    async fn local_cascade_end_to_end_with_mock_apex_stt_and_float32_kokoro_tts() {
        let stt_addr = spawn_mock_http_server(
            "application/json",
            vec![
                br#"{"text":"make the jump button blue"}"#.to_vec(),
                br#"{"text":"wait no make it neon red"}"#.to_vec(),
            ],
        )
        .await;
        let tts_addr = spawn_mock_http_server("audio/wav", vec![synthetic_float32_wav_24k()]).await;

        let mut cfg = VoiceSessionConfig::new(VoiceBackendKind::LocalCascade, String::new());
        cfg.grace_ms = 500;
        cfg.silence_tail_ms = 120;

        let endpoints = LocalCascadeEndpoints {
            stt_url: format!("http://{stt_addr}/transcribe"),
            tts_url: format!("http://{tts_addr}/synth"),
            tts_voice: Some("af_heart".into()),
            allow_cli_fallbacks: false,
        };

        let mut handle = spawn_local_cascade_with_endpoints(cfg, endpoints)
            .await
            .unwrap();

        assert!(matches!(
            handle.event_rx.recv().await.unwrap(),
            VoiceEvent::Connected { .. }
        ));

        // 1. Speak first utterance ("make the jump button blue") -> enters Staging grace window!
        for _ in 0..12 {
            handle
                .cmd_tx
                .send(VoiceCommand::AudioChunkPcm16(loud_pcm_frame(10_000)))
                .await
                .unwrap();
        }
        for _ in 0..8 {
            handle
                .cmd_tx
                .send(VoiceCommand::AudioChunkPcm16(silent_pcm_frame()))
                .await
                .unwrap();
        }

        // Wait until first StagingUpdate arrives
        loop {
            match handle.event_rx.recv().await.unwrap() {
                VoiceEvent::StagingUpdate { buffered_text, .. }
                    if buffered_text.contains("blue") =>
                {
                    break;
                }
                _ => {}
            }
        }

        // 2. Barge-in within grace window ("wait no make it neon red")!
        for _ in 0..12 {
            handle
                .cmd_tx
                .send(VoiceCommand::AudioChunkPcm16(loud_pcm_frame(14_000)))
                .await
                .unwrap();
        }
        for _ in 0..8 {
            handle
                .cmd_tx
                .send(VoiceCommand::AudioChunkPcm16(silent_pcm_frame()))
                .await
                .unwrap();
        }

        // Wait for grace window to expire and emit LocalPromptReady with ONLY the revised neon red prompt!
        let dispatched = loop {
            if let VoiceEvent::LocalPromptReady { prompt, .. } =
                tokio::time::timeout(Duration::from_secs(3), handle.event_rx.recv())
                    .await
                    .unwrap()
                    .unwrap()
            {
                break prompt;
            }
        };
        assert!(
            dispatched.contains("[emphasis: high]"),
            "expected acoustic emphasis tag, got: {dispatched}"
        );
        assert!(
            dispatched.contains("Correction replacing earlier idea"),
            "expected structured correction context preserving subject, got: {dispatched}"
        );
        assert!(
            dispatched.contains("neon red"),
            "expected amended prompt, got: {dispatched}"
        );

        // 3. Test Kokoro float32 WAV synthesis -> decoded 24 kHz PCM16 audio out!
        handle
            .cmd_tx
            .send(VoiceCommand::SpeakText(
                "Making the button neon red.".into(),
            ))
            .await
            .unwrap();
        let pcm_out = loop {
            if let VoiceEvent::AudioOutPcm24k(bytes) =
                tokio::time::timeout(Duration::from_secs(3), handle.event_rx.recv())
                    .await
                    .unwrap()
                    .unwrap()
            {
                break bytes;
            }
        };
        assert_eq!(pcm_out.len(), 480 * 2);

        handle.cmd_tx.send(VoiceCommand::Shutdown).await.unwrap();
    }
}
