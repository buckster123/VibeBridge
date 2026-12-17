//! Live Full-Duplex Voice-to-ACP session (`vibebridge voice start -- <agent-cmd>`),
//! bridging PipeWire/ALSA mic & interruptible speaker + any `VoiceSessionHandle`
//! (`gemini-live`, `grok-live`, `openai-realtime`, `local`, `local-duplex-ws`) directly into
//! an embedded `ConductorImpl` + `VibeBridgeProxy` + downstream ACP worker agent.

use crate::proxy::{ProxyInspector, VibeBridgeProxy, VibeBridgeProxyConfig};
use crate::setup::{
    collect_setup_diagnostics_inner, current_vibebridge_bin_path, default_linux_applications_dir,
    default_zed_settings_path, detect_harnesses, install_linux_desktop_entry,
    wire_zed_agent_server,
};
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    CancelNotification, ClientCapabilities, ClientSessionCapabilities, ContentBlock,
    InitializeRequest, NewSessionRequest, NoticeCapabilities, PermissionOptionKind, PromptRequest,
    RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    SelectedPermissionOutcome, SessionConfigId, SessionConfigOptionValue, SessionId,
    SessionNotification, SessionUpdate, SetSessionConfigOptionRequest, StopReason, TextContent,
};
use agent_client_protocol::{AcpAgent, ByteStreams, Client, ConnectTo};
use agent_client_protocol_conductor::{ConductorImpl, ProxiesAndAgent};
use anyhow::{Context, Result, bail};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::duplex;
use tokio::sync::{mpsc, oneshot};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
use vibebridge_core::checkpoint::CheckpointManager;
use vibebridge_core::config::ProxyMode;
use vibebridge_core::ledger::{Ledger, workspace_hash};
use vibebridge_core::packs::{
    load_builtin_packs, load_repo_pack, promote_slang_to_repo_pack, resolve_packs,
};
use vibebridge_core::radar::scan_workspace;
use vibebridge_core::session::VIBEBRIDGE_MODE_CONFIG_ID;
use vibebridge_core::transpiler::render_worker_markdown;
use vibebridge_overlay::{OverlayAction, OverlaySetupInfo, OverlaySnapshot};
use vibebridge_voice::audio::{
    AudioBackendKind, InterruptibleSpeaker, MicCaptureStream, PLAYBACK_SAMPLE_RATE,
    select_healthy_capture_device,
};
use vibebridge_voice::denoise::{DEFAULT_VAD_PROB_THRESHOLD, NeuralVoiceFilter};
use vibebridge_voice::engine::{
    VoiceCommand, VoiceEvent, VoiceSessionConfig, VoiceSessionHandle, VoiceToolAction,
    VoiceToolCall, VoiceToolResult, build_voice_coach_instruction, spawn_voice_engine,
};
use vibebridge_voice::env::{VoiceBackendKind, VoiceKeyStore, save_env_key};
use vibebridge_voice::hardware::HardwareProfile;

/// CLI configuration for launching `vibebridge voice start`.
#[derive(Debug, Clone)]
pub struct VoiceStartOptions {
    pub config_dir: Option<PathBuf>,
    pub cwd: PathBuf,
    pub voice_backend: Option<VoiceBackendKind>,
    pub voice_model: Option<String>,
    pub voice_name: Option<String>,
    pub grace_ms: u64,
    pub silence_tail_ms: u64,
    pub vad_threshold_dbfs: f32,
    pub vad_prob_threshold: f32,
    pub capture_device: Option<String>,
    pub playback_device: Option<String>,
    pub no_audio: bool,
    pub mute_tts: bool,
    pub headphones: bool,
    pub auto_approve: bool,
    pub agent_cmd: Vec<String>,
}

/// Commands sent from the voice orchestrator into the embedded ACP `Client.v1()` session.
#[derive(Debug)]
pub enum AcpBridgeCommand {
    /// Send a prompt through `VibeBridgeProxy` (non-blocking; `TurnFinished` arrives asynchronously).
    SendPrompt { text: String },
    /// Immediately send ACP `session/cancel` to abort the running worker turn!
    CancelActiveTurn,
    /// Switch `vibebridge.mode` (`coach` | `ghost` | `direct`) via ACP config option.
    SwitchMode(ProxyMode),
    /// Shut down the embedded ACP client and conductor cleanly.
    Shutdown,
}

/// Events flowing back from the embedded ACP `Client.v1()` session to the voice orchestrator & HUD.
#[derive(Debug)]
pub enum AcpBridgeEvent {
    /// Live Mirror or status notice emitted by `VibeBridgeProxy`.
    Notice(String),
    /// Streaming text chunk from the downstream coding worker.
    WorkerText(String),
    /// Tool call banner from the downstream coding worker (e.g. "Edit src/main.rs").
    WorkerTool(String),
    /// Worker turn completed (normal `EndTurn`, `Cancelled`, etc.).
    TurnFinished {
        stop_reason: StopReason,
        error: Option<String>,
    },
    /// Worker requested interactive tool permission; reply via the oneshot responder.
    PermissionRequested {
        title: String,
        allow_option_id: Option<agent_client_protocol::v1::schema::PermissionOptionId>,
        reject_option_id: Option<agent_client_protocol::v1::schema::PermissionOptionId>,
        reply_tx: oneshot::Sender<RequestPermissionResponse>,
    },
    /// Embedded ACP bridge disconnected or encountered an error.
    Disconnected(String),
}

/// Live handle to the embedded `ConductorImpl` + `VibeBridgeProxy` + ACP worker.
pub struct AcpBridgeHandle {
    pub session_id: SessionId,
    pub cmd_tx: mpsc::Sender<AcpBridgeCommand>,
    pub ev_rx: mpsc::Receiver<AcpBridgeEvent>,
    pub inspector: ProxyInspector,
    _tasks: Vec<tokio::task::JoinHandle<()>>,
}

/// Spawns an embedded `ConductorImpl` + `VibeBridgeProxy` + downstream ACP agent in-process,
/// performs `initialize` + `session/new`, and returns a non-blocking `AcpBridgeHandle`.
pub async fn spawn_acp_voice_bridge<A>(
    proxy_config: VibeBridgeProxyConfig,
    agent_component: A,
    cwd: PathBuf,
) -> Result<AcpBridgeHandle>
where
    A: ConnectTo<Client> + Send + 'static,
{
    let proxy = VibeBridgeProxy::new(proxy_config);
    let inspector = proxy.inspector();

    let (client_io, conductor_io) = duplex(256 * 1024);
    let (client_read, client_write) = tokio::io::split(client_io);
    let (cond_read, cond_write) = tokio::io::split(conductor_io);

    let conductor_task = tokio::spawn(async move {
        if let Err(err) = ConductorImpl::new_agent(
            "vibebridge-voice-conductor".to_string(),
            ProxiesAndAgent::new(agent_component).proxy(proxy),
        )
        .run(ByteStreams::new(
            cond_write.compat_write(),
            cond_read.compat(),
        ))
        .await
        {
            tracing::debug!(%err, "voice conductor exited");
        }
    });

    let (cmd_tx, mut cmd_rx) = mpsc::channel::<AcpBridgeCommand>(64);
    let (ev_tx, ev_rx) = mpsc::channel::<AcpBridgeEvent>(256);
    let (ready_tx, ready_rx) = oneshot::channel::<Result<SessionId>>();

    let client_stream = ByteStreams::new(client_write.compat_write(), client_read.compat());
    let ev_tx_notif = ev_tx.clone();
    let ev_tx_perm = ev_tx.clone();
    let ev_tx_loop = ev_tx.clone();

    let client_task = tokio::spawn(async move {
        let res = Client
            .v1()
            .name("vibebridge-voice-client")
            .on_receive_notification(
                async move |notif: SessionNotification, _cx| {
                    match notif.update {
                        SessionUpdate::Notice(notice) => {
                            let text = match notice.description {
                                Some(desc) if !desc.trim().is_empty() => desc,
                                _ => notice.title,
                            };
                            let _ = ev_tx_notif.try_send(AcpBridgeEvent::Notice(text));
                        }
                        SessionUpdate::AgentMessageChunk(chunk) => {
                            if let ContentBlock::Text(tc) = chunk.content {
                                let _ = ev_tx_notif.try_send(AcpBridgeEvent::WorkerText(tc.text));
                            }
                        }
                        SessionUpdate::ToolCall(tc) => {
                            let _ = ev_tx_notif.try_send(AcpBridgeEvent::WorkerTool(tc.title));
                        }
                        SessionUpdate::ToolCallUpdate(tcu) => {
                            if let Some(title) = tcu.fields.title {
                                let _ = ev_tx_notif.try_send(AcpBridgeEvent::WorkerTool(title));
                            }
                        }
                        _ => {}
                    }
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .on_receive_request(
                async move |req: RequestPermissionRequest, responder, cx| {
                    let title = req
                        .tool_call
                        .fields
                        .title
                        .clone()
                        .unwrap_or_else(|| "tool execution".into());
                    let allow_opt = req
                        .options
                        .iter()
                        .find(|o| {
                            matches!(
                                o.kind,
                                PermissionOptionKind::AllowOnce | PermissionOptionKind::AllowAlways
                            )
                        })
                        .map(|o| o.option_id.clone());
                    let reject_opt = req
                        .options
                        .iter()
                        .find(|o| {
                            matches!(
                                o.kind,
                                PermissionOptionKind::RejectOnce
                                    | PermissionOptionKind::RejectAlways
                            )
                        })
                        .map(|o| o.option_id.clone());

                    let (reply_tx, reply_rx) = oneshot::channel();
                    if ev_tx_perm
                        .try_send(AcpBridgeEvent::PermissionRequested {
                            title,
                            allow_option_id: allow_opt,
                            reject_option_id: reject_opt,
                            reply_tx,
                        })
                        .is_err()
                    {
                        return responder.respond(RequestPermissionResponse::new(
                            RequestPermissionOutcome::Cancelled,
                        ));
                    }

                    // Never block the ACP dispatch loop: spawn responder waiter on cx!
                    cx.spawn(async move {
                        let resp = reply_rx.await.unwrap_or_else(|_| {
                            RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled)
                        });
                        let _ = responder.respond(resp);
                        Ok(())
                    })
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_with(client_stream, async move |cx| {
                let caps = ClientCapabilities::new()
                    .session(ClientSessionCapabilities::new().notices(NoticeCapabilities::new()));

                if let Err(err) = cx
                    .send_request(
                        InitializeRequest::new(ProtocolVersion::V1).client_capabilities(caps),
                    )
                    .block_task()
                    .await
                {
                    let _ = ready_tx.send(Err(anyhow::anyhow!("ACP initialize failed: {err}")));
                    return Ok(());
                }

                let new_resp = match cx
                    .send_request(NewSessionRequest::new(cwd))
                    .block_task()
                    .await
                {
                    Ok(r) => r,
                    Err(err) => {
                        let _ =
                            ready_tx.send(Err(anyhow::anyhow!("ACP session/new failed: {err}")));
                        return Ok(());
                    }
                };

                let sid = new_resp.session_id.clone();
                let _ = ready_tx.send(Ok(sid.clone()));

                while let Some(cmd) = cmd_rx.recv().await {
                    match cmd {
                        AcpBridgeCommand::SendPrompt { text } => {
                            let ev_done = ev_tx_loop.clone();
                            cx.send_request(PromptRequest::new(
                                sid.clone(),
                                vec![ContentBlock::Text(TextContent::new(text))],
                            ))
                            .on_receiving_result(
                                move |result| async move {
                                    match result {
                                        Ok(resp) => {
                                            let _ = ev_done
                                                .send(AcpBridgeEvent::TurnFinished {
                                                    stop_reason: resp.stop_reason,
                                                    error: None,
                                                })
                                                .await;
                                        }
                                        Err(err) => {
                                            let _ = ev_done
                                                .send(AcpBridgeEvent::TurnFinished {
                                                    stop_reason: StopReason::Cancelled,
                                                    error: Some(err.to_string()),
                                                })
                                                .await;
                                        }
                                    }
                                    Ok(())
                                },
                            )?;
                        }
                        AcpBridgeCommand::CancelActiveTurn => {
                            cx.send_notification(CancelNotification::new(sid.clone()))?;
                        }
                        AcpBridgeCommand::SwitchMode(mode) => {
                            let _ = cx
                                .send_request(SetSessionConfigOptionRequest::new(
                                    sid.clone(),
                                    SessionConfigId::new(VIBEBRIDGE_MODE_CONFIG_ID),
                                    SessionConfigOptionValue::from(mode.as_str()),
                                ))
                                .on_receiving_result(|_| async { Ok(()) });
                        }
                        AcpBridgeCommand::Shutdown => break,
                    }
                }
                Ok(())
            })
            .await;

        if let Err(err) = res {
            let _ = ev_tx
                .send(AcpBridgeEvent::Disconnected(err.to_string()))
                .await;
        }
    });

    let session_id = ready_rx
        .await
        .context("ACP voice client terminated before session/new completed")??;

    Ok(AcpBridgeHandle {
        session_id,
        cmd_tx,
        ev_rx,
        inspector,
        _tasks: vec![conductor_task, client_task],
    })
}

/// Interactive hotkey / control inputs feeding `run_voice_bridge_loop`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceControlKey {
    /// `[Space]` — flush TTS / barge in (or toggle mic mute when idle).
    SpaceInterruptOrMute,
    /// `[Enter]` — commit current capture or skip remaining grace countdown immediately.
    EnterDispatchNow,
    /// `[Esc]` — hard cancel running worker turn + clear staged prompt + kill speaker.
    EscCancelAll,
    /// `[u]` — restore latest Shadow Git checkpoint immediately (0 worker tokens).
    UndoCheckpoint,
    /// `[m]` — cycle VibeBridge mode (`coach` -> `ghost` -> `direct` -> `coach`).
    CycleMode,
    /// Directly set VibeBridge mode (`coach` | `ghost` | `direct`) from the floating overlay drawer.
    SetMode(ProxyMode),
    /// Toggle bare-laptop echo-guard vs open headphones simultaneous talk-over live.
    ToggleHeadphones,
    /// `[y]` — approve pending worker permission request.
    ApprovePermission,
    /// `[n]` — deny pending worker permission request.
    DenyPermission,
    /// `[t]` — typed prompt line injected cleanly alongside voice.
    TypedPrompt(String),
    /// `[q]` / Ctrl-C — clean shutdown.
    Quit,
}

/// Structured observable events emitted by `run_voice_bridge_loop` (consumed by both the
/// terminal HUD renderer and deterministic offline end-to-end tests!).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceHudEvent {
    Banner(String),
    LiveMirror(String),
    UserSpoke { text: String, is_final: bool },
    CoachSpoke { text: String, is_final: bool },
    StagingCountdown { text: String, remaining_ms: u64 },
    DispatchedToWorker(String),
    WorkerText(String),
    WorkerTool(String),
    WorkerFinished { stop_reason: String },
    BargeInCancelled { reason: String },
    PlaybackFlushed { reason: String },
    ShadowUndo { summary: String },
    ModeChanged(ProxyMode),
    SlangPromoted { phrase: String },
    PermissionPrompt { title: String },
    Status(String),
    Error(String),
}

/// Parameters controlling the runtime orchestration loop.
#[derive(Debug, Clone)]
pub struct VoiceBridgeLoopConfig {
    pub cwd: PathBuf,
    pub data_dir_override: Option<PathBuf>,
    pub initial_mode: ProxyMode,
    pub primary_domain: String,
    pub vad_threshold_dbfs: f32,
    pub vad_prob_threshold: f32,
    pub mute_tts: bool,
    pub headphones: bool,
    pub auto_approve: bool,
}

struct PendingPermission {
    title: String,
    allow_option_id: Option<agent_client_protocol::v1::schema::PermissionOptionId>,
    reject_option_id: Option<agent_client_protocol::v1::schema::PermissionOptionId>,
    reply_tx: oneshot::Sender<RequestPermissionResponse>,
}

/// Core testable full-duplex orchestration loop wiring `VoiceSessionHandle` <-> `AcpBridgeHandle`
/// <-> optional PipeWire/ALSA mic & interruptible speaker <-> HUD / floating overlay / hotkeys.
#[allow(clippy::too_many_arguments)]
pub async fn run_voice_bridge_loop(
    cfg: VoiceBridgeLoopConfig,
    mut acp: AcpBridgeHandle,
    mut voice: VoiceSessionHandle,
    mut mic_rx: Option<mpsc::Receiver<Vec<u8>>>,
    mut speaker: Option<InterruptibleSpeaker>,
    mut control_rx: mpsc::Receiver<VoiceControlKey>,
    hud_tx: mpsc::UnboundedSender<VoiceHudEvent>,
    meter_state: Option<Arc<Mutex<LiveMeterState>>>,
    overlay_state: Option<Arc<Mutex<OverlaySnapshot>>>,
) -> Result<()> {
    let checkpoint_mgr = CheckpointManager::init(&cfg.cwd).ok();
    let ledger = Ledger::open_in_dir(cfg.data_dir_override.as_deref())
        .ok()
        .map(Mutex::new);
    let ws_hash = workspace_hash(&cfg.cwd);

    let mut current_mode = cfg.initial_mode;
    let mut headphones = cfg.headphones;
    let mut worker_busy = false;
    let mut mic_muted = false;
    let mut speaker_busy_until = Instant::now();
    let mut pending_perm: Option<PendingPermission> = None;
    let mut voice_filter = NeuralVoiceFilter::new(if cfg.vad_prob_threshold > 0.0 {
        cfg.vad_prob_threshold
    } else {
        DEFAULT_VAD_PROB_THRESHOLD
    });
    let mut coach_transcript_buf = String::new();

    if let Some(ref ov) = overlay_state
        && let Ok(mut snap) = ov.lock()
    {
        snap.mode = current_mode;
        snap.headphones = headphones;
    }

    loop {
        tokio::select! {
            // 1. Live microphone 20ms PCM16 frames -> RNNoise neural denoiser/VAD + universal echo guard -> Voice Engine
            maybe_pcm = recv_opt_mic(&mut mic_rx) => {
                let Some(pcm) = maybe_pcm else {
                    mic_rx = None;
                    continue;
                };
                let filtered = voice_filter.process_pcm16_16k(&pcm);
                let speaker_active = Instant::now() < speaker_busy_until;

                if let Some(ref meter) = meter_state
                    && let Ok(mut st) = meter.lock()
                {
                    st.mic_dbfs = filtered.denoised_dbfs;
                    st.vad_prob = filtered.vad_prob;
                    st.voice_active = filtered.voice_active;
                    st.speaker_active = speaker_active;
                    st.mic_muted = mic_muted;
                    st.worker_busy = worker_busy;
                    st.mode = current_mode;
                }
                if let Some(ref ov) = overlay_state
                    && let Ok(mut snap) = ov.lock()
                {
                    snap.mic_muted = mic_muted;
                    snap.headphones = headphones;
                    snap.worker_busy = worker_busy;
                    snap.speaker_active = speaker_active;
                    snap.mode = current_mode;
                    if !speaker_active {
                        snap.decay_coach_envelope();
                    }
                    if !mic_muted && (!speaker_active || headphones) {
                        snap.ingest_mic_audio(
                            &filtered.denoised_pcm16,
                            filtered.denoised_dbfs,
                            filtered.vad_prob,
                            filtered.voice_active,
                        );
                    } else {
                        snap.mic_dbfs = if mic_muted { -96.0 } else { filtered.denoised_dbfs };
                        snap.vad_prob = 0.0;
                        snap.recompute_phase(false);
                    }
                }
                if mic_muted {
                    continue;
                }

                // Universal bare-laptop echo guard: while the coach is speaking out of laptop speakers,
                // prevent speaker bleed from looping back into Gemini Live / Grok / Local VAD and causing
                // infinite self-interruptions! Pass `--headphones` to open full simultaneous talk-over,
                // or press `[Space]` at any moment for instant `<20ms` barge-in.
                if !headphones && speaker_active {
                    voice_filter.reset_gate();
                    if voice.backend != VoiceBackendKind::LocalCascade {
                        // Stream clean digital silence so cloud WebSocket timing stays steady without bleed.
                        let _ = voice
                            .cmd_tx
                            .try_send(VoiceCommand::AudioChunkPcm16(vec![0u8; pcm.len()]));
                    }
                    continue;
                }

                // Flush 200ms denoised pre-roll on gate onset so the very first syllable is never clipped.
                for pre in filtered.pre_roll_burst {
                    let _ = voice.cmd_tx.try_send(VoiceCommand::AudioChunkPcm16(pre));
                }
                let _ = voice
                    .cmd_tx
                    .try_send(VoiceCommand::AudioChunkPcm16(filtered.gated_pcm16));
            }

            // 2. Voice Engine events -> Speaker, HUD, Floating Overlay, and ACP Worker
            maybe_ev = voice.event_rx.recv() => {
                let Some(ev) = maybe_ev else {
                    emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::Status("Voice engine closed.".into()));
                    break;
                };
                match ev {
                    VoiceEvent::Connected { summary, .. } => {
                        emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::Banner(summary));
                    }
                    VoiceEvent::AudioOutPcm24k(pcm24k) => {
                        if !cfg.mute_tts {
                            // Estimate playback duration + 400ms acoustic room-reverb tail so bare-laptop
                            // echo-guard cleanly absorbs speaker bleed until the coach finishes speaking.
                            let dur_ms = ((pcm24k.len() / 2) as u64 * 1000)
                                / u64::from(PLAYBACK_SAMPLE_RATE);
                            let now = Instant::now();
                            let base = speaker_busy_until.max(now);
                            speaker_busy_until = base + Duration::from_millis(dur_ms + 400);
                            if let Some(ref ov) = overlay_state
                                && let Ok(mut snap) = ov.lock()
                            {
                                snap.ingest_coach_audio(&pcm24k);
                            }
                            if let Some(ref mut spk) = speaker
                                && let Err(err) = spk.write_pcm(&pcm24k).await
                            {
                                emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::Error(format!(
                                    "speaker write failed: {err}"
                                )));
                            }
                        }
                    }
                    VoiceEvent::InterruptPlayback { reason } => {
                        speaker_busy_until = Instant::now();
                        coach_transcript_buf.clear();
                        if let Some(ref mut spk) = speaker {
                            spk.flush().await;
                        }
                        emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::PlaybackFlushed { reason });
                    }
                    VoiceEvent::UserTranscript { text, is_final } => {
                        emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::UserSpoke { text, is_final });
                    }
                    VoiceEvent::CoachTranscript { text, is_final } => {
                        if is_final {
                            coach_transcript_buf.clear();
                            emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::CoachSpoke { text, is_final: true });
                        } else {
                            if !coach_transcript_buf.is_empty()
                                && !coach_transcript_buf.ends_with(' ')
                                && !text.starts_with([' ', '.', ',', '!', '?', '\''])
                            {
                                coach_transcript_buf.push(' ');
                            }
                            coach_transcript_buf.push_str(&text);
                        }
                    }
                    VoiceEvent::StagingUpdate { buffered_text, remaining_ms, .. } => {
                        if let Some(ref meter) = meter_state
                            && let Ok(mut st) = meter.lock()
                        {
                            st.staging_ms = remaining_ms;
                        }
                        emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::StagingCountdown {
                            text: buffered_text,
                            remaining_ms,
                        });
                    }
                    VoiceEvent::LocalPromptReady { prompt, rollback_previous_turn, .. } => {
                        if let Some(ref meter) = meter_state
                            && let Ok(mut st) = meter.lock()
                        {
                            st.staging_ms = 0;
                        }
                        if rollback_previous_turn
                            && let Some(ref mgr) = checkpoint_mgr
                            && let Ok(Some(snap)) = mgr.restore_latest()
                        {
                            emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::ShadowUndo {
                                summary: format!("Rolled back checkpoint {} before new turn", snap.id),
                            });
                        }
                        worker_busy = true;
                        emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::DispatchedToWorker(prompt.clone()));
                        let _ = acp.cmd_tx.send(AcpBridgeCommand::SendPrompt { text: prompt }).await;
                    }
                    VoiceEvent::ToolCall(tc) => {
                        let res = handle_voice_tool_call(
                            *tc,
                            &cfg,
                            &acp.cmd_tx,
                            checkpoint_mgr.as_ref(),
                            ledger.as_ref(),
                            &ws_hash,
                            &mut current_mode,
                            &mut worker_busy,
                            &mut pending_perm,
                            &hud_tx,
                            overlay_state.as_ref(),
                        )
                        .await;
                        let _ = voice.cmd_tx.send(VoiceCommand::ToolResponse(res)).await;
                    }
                    VoiceEvent::TurnComplete => {
                        let spoken = coach_transcript_buf.trim().to_string();
                        coach_transcript_buf.clear();
                        if !spoken.is_empty() {
                            emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::CoachSpoke {
                                text: spoken,
                                is_final: true,
                            });
                        }
                    }
                    VoiceEvent::Status(msg) => {
                        emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::Status(msg));
                    }
                    VoiceEvent::Error(err) => {
                        emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::Error(err));
                    }
                }
            }

            // 3. ACP Worker & VibeBridgeProxy events -> HUD + Overlay + Voice Engine feedback
            maybe_acp = acp.ev_rx.recv() => {
                let Some(acp_ev) = maybe_acp else {
                    emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::Status("ACP worker bridge closed.".into()));
                    break;
                };
                match acp_ev {
                    AcpBridgeEvent::Notice(msg) => {
                        let cleaned = msg.trim_start_matches("🪞 ").trim();
                        let is_system_notice = cleaned.starts_with("VibeBridge ")
                            || cleaned.starts_with("One-shot ")
                            || cleaned.starts_with("Mode switched")
                            || cleaned.starts_with("Direct bypass");
                        if is_system_notice {
                            emit_hud(
                                &hud_tx,
                                overlay_state.as_ref(),
                                VoiceHudEvent::Status(cleaned.to_string()),
                            );
                        } else {
                            emit_hud(
                                &hud_tx,
                                overlay_state.as_ref(),
                                VoiceHudEvent::LiveMirror(msg.clone()),
                            );
                            // In Local Cascade mode, speak the concise Live Mirror aloud via Kokoro/espeak!
                            if voice.backend == VoiceBackendKind::LocalCascade
                                && !cfg.mute_tts
                                && !cleaned.is_empty()
                            {
                                let _ = voice
                                    .cmd_tx
                                    .send(VoiceCommand::SpeakText(cleaned.to_string()))
                                    .await;
                            }
                        }
                    }
                    AcpBridgeEvent::WorkerText(text) => {
                        let _ = hud_tx.send(VoiceHudEvent::WorkerText(text));
                    }
                    AcpBridgeEvent::WorkerTool(title) => {
                        emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::WorkerTool(title));
                    }
                    AcpBridgeEvent::TurnFinished { stop_reason, error } => {
                        worker_busy = false;
                        let summary = if let Some(err) = error {
                            format!("Worker turn ended with error: {err}")
                        } else {
                            format!("Worker finished ({stop_reason:?}).")
                        };
                        emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::WorkerFinished {
                            stop_reason: format!("{stop_reason:?}"),
                        });
                        let _ = voice
                            .cmd_tx
                            .send(VoiceCommand::WorkerStatusUpdate {
                                summary,
                                is_active: false,
                            })
                            .await;
                    }
                    AcpBridgeEvent::PermissionRequested {
                        title,
                        allow_option_id,
                        reject_option_id,
                        reply_tx,
                    } => {
                        if cfg.auto_approve
                            && let Some(opt_id) = allow_option_id
                        {
                            let _ = reply_tx.send(RequestPermissionResponse::new(
                                RequestPermissionOutcome::Selected(
                                    SelectedPermissionOutcome::new(opt_id),
                                ),
                            ));
                            emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::Status(format!(
                                "Auto-approved worker tool: {title} (Shadow Git guard active)"
                            )));
                        } else {
                            emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::PermissionPrompt {
                                title: title.clone(),
                            });
                            pending_perm = Some(PendingPermission {
                                title,
                                allow_option_id,
                                reject_option_id,
                                reply_tx,
                            });
                        }
                    }
                    AcpBridgeEvent::Disconnected(reason) => {
                        emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::Error(format!(
                            "ACP session disconnected: {reason}"
                        )));
                        break;
                    }
                }
            }

            // 4. Interactive keyboard / floating overlay / test controls
            maybe_key = control_rx.recv() => {
                let Some(key) = maybe_key else { break };
                match key {
                    VoiceControlKey::SpaceInterruptOrMute => {
                        let speaker_active = Instant::now() < speaker_busy_until;
                        if speaker_active {
                            speaker_busy_until = Instant::now();
                            if let Some(ref mut spk) = speaker {
                                spk.flush().await;
                            }
                            let _ = voice.cmd_tx.send(VoiceCommand::Interrupt).await;
                            emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::PlaybackFlushed {
                                reason: "Spacebar manual barge-in".into(),
                            });
                        } else {
                            mic_muted = !mic_muted;
                            if let Some(ref ov) = overlay_state
                                && let Ok(mut snap) = ov.lock()
                            {
                                snap.mic_muted = mic_muted;
                            }
                            emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::Status(if mic_muted {
                                "Microphone MUTED (press [Space] to unmute or [t] to type).".into()
                            } else {
                                "Microphone LIVE — listening!".into()
                            }));
                        }
                    }
                    VoiceControlKey::EnterDispatchNow => {
                        let _ = voice.cmd_tx.send(VoiceCommand::CommitTurn).await;
                    }
                    VoiceControlKey::EscCancelAll => {
                        speaker_busy_until = Instant::now();
                        if let Some(ref mut spk) = speaker {
                            spk.flush().await;
                        }
                        if let Some(perm) = pending_perm.take() {
                            let _ = perm.reply_tx.send(RequestPermissionResponse::new(
                                RequestPermissionOutcome::Cancelled,
                            ));
                            if let Some(ref ov) = overlay_state
                                && let Ok(mut snap) = ov.lock()
                            {
                                snap.pending_permission = None;
                            }
                        }
                        let _ = voice.cmd_tx.send(VoiceCommand::Interrupt).await;
                        if worker_busy {
                            let _ = acp.cmd_tx.send(AcpBridgeCommand::CancelActiveTurn).await;
                            emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::BargeInCancelled {
                                reason: "Esc manual worker cancel".into(),
                            });
                        }
                    }
                    VoiceControlKey::UndoCheckpoint => {
                        if let Some(ref mgr) = checkpoint_mgr {
                            match mgr.restore_latest() {
                                Ok(Some(snap)) => {
                                    emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::ShadowUndo {
                                        summary: format!(
                                            "Restored shadow checkpoint {} ({}) — \"{}\"",
                                            snap.id,
                                            &snap.commit_sha[..snap.commit_sha.len().min(8)],
                                            snap.reason
                                        ),
                                    });
                                }
                                Ok(None) => {
                                    emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::Status(
                                        "No Shadow Git checkpoints available to undo yet.".into(),
                                    ));
                                }
                                Err(err) => {
                                    emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::Error(format!(
                                        "Shadow Git undo failed: {err}"
                                    )));
                                }
                            }
                        }
                    }
                    VoiceControlKey::CycleMode => {
                        current_mode = match current_mode {
                            ProxyMode::Coach => ProxyMode::Ghost,
                            ProxyMode::Ghost => ProxyMode::Direct,
                            ProxyMode::Direct => ProxyMode::Coach,
                        };
                        let _ = acp.cmd_tx.send(AcpBridgeCommand::SwitchMode(current_mode)).await;
                        emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::ModeChanged(current_mode));
                    }
                    VoiceControlKey::SetMode(mode) => {
                        current_mode = mode;
                        let _ = acp.cmd_tx.send(AcpBridgeCommand::SwitchMode(current_mode)).await;
                        emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::ModeChanged(current_mode));
                    }
                    VoiceControlKey::ToggleHeadphones => {
                        headphones = !headphones;
                        if let Some(ref ov) = overlay_state
                            && let Ok(mut snap) = ov.lock()
                        {
                            snap.headphones = headphones;
                        }
                        emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::Status(if headphones {
                            "Audio mode: Headphones (open simultaneous talk-over barge-in).".into()
                        } else {
                            "Audio mode: Speakers (bare-laptop echo-guard active).".into()
                        }));
                    }
                    VoiceControlKey::ApprovePermission => {
                        if let Some(perm) = pending_perm.take() {
                            let outcome = match perm.allow_option_id {
                                Some(id) => RequestPermissionOutcome::Selected(
                                    SelectedPermissionOutcome::new(id),
                                ),
                                None => RequestPermissionOutcome::Cancelled,
                            };
                            let _ = perm.reply_tx.send(RequestPermissionResponse::new(outcome));
                            if let Some(ref ov) = overlay_state
                                && let Ok(mut snap) = ov.lock()
                            {
                                snap.pending_permission = None;
                            }
                            emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::Status(format!(
                                "Approved worker tool: {}",
                                perm.title
                            )));
                        }
                    }
                    VoiceControlKey::DenyPermission => {
                        if let Some(perm) = pending_perm.take() {
                            let outcome = match perm.reject_option_id {
                                Some(id) => RequestPermissionOutcome::Selected(
                                    SelectedPermissionOutcome::new(id),
                                ),
                                None => RequestPermissionOutcome::Cancelled,
                            };
                            let _ = perm.reply_tx.send(RequestPermissionResponse::new(outcome));
                            if let Some(ref ov) = overlay_state
                                && let Ok(mut snap) = ov.lock()
                            {
                                snap.pending_permission = None;
                            }
                            emit_hud(&hud_tx, overlay_state.as_ref(), VoiceHudEvent::Status(format!(
                                "Denied worker tool: {}",
                                perm.title
                            )));
                        }
                    }
                    VoiceControlKey::TypedPrompt(text) => {
                        let clean = text.trim();
                        if !clean.is_empty() {
                            let _ = voice.cmd_tx.send(VoiceCommand::TextPrompt(clean.to_string())).await;
                        }
                    }
                    VoiceControlKey::Quit => {
                        break;
                    }
                }
            }
        }
    }

    if let Some(ref mut spk) = speaker {
        spk.flush().await;
    }
    if let Some(ref ov) = overlay_state
        && let Ok(mut snap) = ov.lock()
    {
        snap.session_ended = true;
    }
    let _ = voice.cmd_tx.send(VoiceCommand::Shutdown).await;
    let _ = acp.cmd_tx.send(AcpBridgeCommand::Shutdown).await;
    Ok(())
}

fn emit_hud(
    hud_tx: &mpsc::UnboundedSender<VoiceHudEvent>,
    overlay: Option<&Arc<Mutex<OverlaySnapshot>>>,
    ev: VoiceHudEvent,
) {
    if let Some(ov) = overlay
        && let Ok(mut snap) = ov.lock()
    {
        apply_hud_event_to_overlay(&mut snap, &ev);
    }
    let _ = hud_tx.send(ev);
}

fn apply_hud_event_to_overlay(snap: &mut OverlaySnapshot, ev: &VoiceHudEvent) {
    match ev {
        VoiceHudEvent::Banner(s) => {
            snap.status_line = s.clone();
            snap.push_log(s.clone());
        }
        VoiceHudEvent::LiveMirror(s) => {
            snap.last_live_mirror = s.trim_start_matches("🪞 ").trim().to_string();
            snap.mirror_revision = snap.mirror_revision.wrapping_add(1);
            snap.push_log(format!("🪞 {}", snap.last_live_mirror));
        }
        VoiceHudEvent::UserSpoke { text, .. } => {
            snap.last_user_text = text.clone();
        }
        VoiceHudEvent::CoachSpoke { text, .. } => {
            snap.last_coach_text = text.clone();
        }
        VoiceHudEvent::StagingCountdown { text, remaining_ms } => {
            snap.staging_text = Some(text.clone());
            snap.staging_remaining_ms = *remaining_ms;
            snap.recompute_phase(false);
        }
        VoiceHudEvent::DispatchedToWorker(obj) => {
            snap.staging_text = None;
            snap.staging_remaining_ms = 0;
            snap.worker_busy = true;
            snap.status_line = format!("Dispatched: {obj}");
            snap.recompute_phase(false);
        }
        VoiceHudEvent::WorkerText(_) => {}
        VoiceHudEvent::WorkerTool(title) => {
            snap.last_worker_tool = title.clone();
            snap.push_log(format!("⚙️ {title}"));
        }
        VoiceHudEvent::WorkerFinished { stop_reason } => {
            snap.worker_busy = false;
            snap.pending_permission = None;
            snap.status_line = format!("Worker finished ({stop_reason}).");
            snap.recompute_phase(false);
        }
        VoiceHudEvent::BargeInCancelled { reason } => {
            snap.staging_text = None;
            snap.staging_remaining_ms = 0;
            snap.flash_revision = snap.flash_revision.wrapping_add(1);
            snap.status_line = format!("Barge-in cancel: {reason}");
            snap.push_log(format!("⚡ Cancel: {reason}"));
        }
        VoiceHudEvent::PlaybackFlushed { reason } => {
            snap.speaker_active = false;
            snap.coach_rms_smooth = 0.0;
            snap.flash_revision = snap.flash_revision.wrapping_add(1);
            snap.status_line = format!("Cut playback: {reason}");
            snap.recompute_phase(false);
        }
        VoiceHudEvent::ShadowUndo { summary } => {
            snap.flash_revision = snap.flash_revision.wrapping_add(1);
            snap.status_line = summary.clone();
            snap.push_log(format!("⏪ {summary}"));
        }
        VoiceHudEvent::ModeChanged(mode) => {
            snap.mode = *mode;
            snap.status_line = format!("Mode -> {mode}");
        }
        VoiceHudEvent::SlangPromoted { phrase } => {
            snap.status_line = format!("Saved \"{phrase}\" -> .vibe/pack.toml");
            snap.push_log(format!("📦 Promoted \"{phrase}\""));
        }
        VoiceHudEvent::PermissionPrompt { title } => {
            snap.pending_permission = Some(title.clone());
        }
        VoiceHudEvent::Status(msg) => {
            snap.status_line = msg.clone();
        }
        VoiceHudEvent::Error(err) => {
            snap.status_line = format!("Error: {err}");
            snap.push_log(format!("⚠️ {err}"));
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_voice_tool_call(
    tc: VoiceToolCall,
    cfg: &VoiceBridgeLoopConfig,
    acp_tx: &mpsc::Sender<AcpBridgeCommand>,
    checkpoint_mgr: Option<&CheckpointManager>,
    ledger: Option<&Mutex<Ledger>>,
    ws_hash: &str,
    current_mode: &mut ProxyMode,
    worker_busy: &mut bool,
    pending_perm: &mut Option<PendingPermission>,
    hud_tx: &mpsc::UnboundedSender<VoiceHudEvent>,
    overlay: Option<&Arc<Mutex<OverlaySnapshot>>>,
) -> VoiceToolResult {
    let call_id = tc.call_id;
    let tool_name = tc.tool_name;

    match tc.action {
        VoiceToolAction::DispatchWorkOrder {
            live_mirror,
            work_order,
            take_safety_checkpoint,
            rollback_previous_turn,
            surfaced_vocab_term,
            learned_slang,
        } => {
            if rollback_previous_turn
                && let Some(mgr) = checkpoint_mgr
                && let Ok(Some(snap)) = mgr.restore_latest()
            {
                emit_hud(
                    hud_tx,
                    overlay,
                    VoiceHudEvent::ShadowUndo {
                        summary: format!(
                            "Rolled back {} before applying revised work order",
                            snap.id
                        ),
                    },
                );
            }

            if (take_safety_checkpoint || *current_mode == ProxyMode::Coach)
                && let Some(mgr) = checkpoint_mgr
                && let Err(err) = mgr.create_snapshot(&work_order.objective)
            {
                tracing::warn!(%err, "voice pre-dispatch shadow checkpoint failed");
            }

            if let Some(l_mtx) = ledger
                && let Ok(l) = l_mtx.lock()
            {
                if *current_mode == ProxyMode::Coach
                    && let Some(ref term) = surfaced_vocab_term
                {
                    let _ = l.record_surfaced_term(term, &cfg.primary_domain);
                }
                if let Some(ref slang) = learned_slang {
                    let _ = l.upsert_personal_slang(
                        &slang.phrase,
                        &slang.technical_spec,
                        Some(ws_hash),
                    );
                }
            }

            emit_hud(
                hud_tx,
                overlay,
                VoiceHudEvent::LiveMirror(format!("🪞 {live_mirror}")),
            );

            // Use one-shot `/direct` through VibeBridgeProxy so the worker receives the clean
            // markdown WorkOrder directly with ZERO double-transpilation!
            let rendered = render_worker_markdown(&work_order);
            let direct_payload = format!("/direct {rendered}");
            *worker_busy = true;
            emit_hud(
                hud_tx,
                overlay,
                VoiceHudEvent::DispatchedToWorker(work_order.objective.clone()),
            );

            match acp_tx
                .send(AcpBridgeCommand::SendPrompt {
                    text: direct_payload,
                })
                .await
            {
                Ok(()) => VoiceToolResult {
                    call_id,
                    tool_name,
                    ok: true,
                    summary: format!(
                        "Dispatched clean work order to coding worker: {}",
                        work_order.objective
                    ),
                },
                Err(err) => VoiceToolResult {
                    call_id,
                    tool_name,
                    ok: false,
                    summary: format!("Failed to send work order to ACP worker: {err}"),
                },
            }
        }
        VoiceToolAction::CancelActiveTurn { reason } => {
            if let Some(perm) = pending_perm.take() {
                let _ = perm.reply_tx.send(RequestPermissionResponse::new(
                    RequestPermissionOutcome::Cancelled,
                ));
                if let Some(ov) = overlay
                    && let Ok(mut snap) = ov.lock()
                {
                    snap.pending_permission = None;
                }
            }
            let _ = acp_tx.send(AcpBridgeCommand::CancelActiveTurn).await;
            emit_hud(
                hud_tx,
                overlay,
                VoiceHudEvent::BargeInCancelled {
                    reason: reason.clone(),
                },
            );
            VoiceToolResult {
                call_id,
                tool_name,
                ok: true,
                summary: format!("Sent ACP session/cancel to coding worker ({reason})."),
            }
        }
        VoiceToolAction::UndoLastTurn { reason } => {
            if let Some(mgr) = checkpoint_mgr {
                match mgr.restore_latest() {
                    Ok(Some(snap)) => {
                        let summary = format!(
                            "Restored Shadow Git checkpoint {} ({}) — {reason}",
                            snap.id,
                            &snap.commit_sha[..snap.commit_sha.len().min(8)]
                        );
                        emit_hud(
                            hud_tx,
                            overlay,
                            VoiceHudEvent::ShadowUndo {
                                summary: summary.clone(),
                            },
                        );
                        VoiceToolResult {
                            call_id,
                            tool_name,
                            ok: true,
                            summary,
                        }
                    }
                    Ok(None) => VoiceToolResult {
                        call_id,
                        tool_name,
                        ok: false,
                        summary: "No shadow checkpoints found to undo yet.".into(),
                    },
                    Err(err) => VoiceToolResult {
                        call_id,
                        tool_name,
                        ok: false,
                        summary: format!("Shadow undo failed: {err}"),
                    },
                }
            } else {
                VoiceToolResult {
                    call_id,
                    tool_name,
                    ok: false,
                    summary: "Shadow Git checkpoint manager unavailable in this workspace.".into(),
                }
            }
        }
        VoiceToolAction::SwitchMode { mode } => {
            *current_mode = mode;
            let _ = acp_tx.send(AcpBridgeCommand::SwitchMode(mode)).await;
            emit_hud(hud_tx, overlay, VoiceHudEvent::ModeChanged(mode));
            VoiceToolResult {
                call_id,
                tool_name,
                ok: true,
                summary: format!("Switched VibeBridge mode to `{mode}`."),
            }
        }
        VoiceToolAction::PromoteSlang {
            phrase,
            technical_spec,
        } => match promote_slang_to_repo_pack(&cfg.cwd, &phrase, &technical_spec) {
            Ok(path) => {
                emit_hud(
                    hud_tx,
                    overlay,
                    VoiceHudEvent::SlangPromoted {
                        phrase: phrase.clone(),
                    },
                );
                VoiceToolResult {
                    call_id,
                    tool_name,
                    ok: true,
                    summary: format!("Promoted \"{phrase}\" into {}", path.display()),
                }
            }
            Err(err) => VoiceToolResult {
                call_id,
                tool_name,
                ok: false,
                summary: format!("Failed to promote slang: {err}"),
            },
        },
    }
}

async fn recv_opt_mic(rx: &mut Option<mpsc::Receiver<Vec<u8>>>) -> Option<Vec<u8>> {
    match rx {
        Some(channel) => channel.recv().await,
        None => std::future::pending().await,
    }
}

/// Shared live status meter rendered on the single-line ANSI HUD bar.
#[derive(Debug, Clone)]
pub struct LiveMeterState {
    pub mic_dbfs: f32,
    pub vad_prob: f32,
    pub voice_active: bool,
    pub speaker_active: bool,
    pub mic_muted: bool,
    pub worker_busy: bool,
    pub staging_ms: u64,
    pub mode: ProxyMode,
}

impl Default for LiveMeterState {
    fn default() -> Self {
        Self {
            mic_dbfs: -96.0,
            vad_prob: 0.0,
            voice_active: false,
            speaker_active: false,
            mic_muted: false,
            worker_busy: false,
            staging_ms: 0,
            mode: ProxyMode::Coach,
        }
    }
}

/// Channel + shared snapshot binding the OS main-thread floating overlay to `run_voice_start_with_overlay`.
pub struct VoiceOverlayBinding {
    pub snapshot: Arc<Mutex<OverlaySnapshot>>,
    pub action_rx: mpsc::Receiver<OverlayAction>,
}

/// Converts a GUI overlay control button action into the unified `VoiceControlKey` pipeline (1:1 parity!).
/// Returns `None` for setup-drawer actions handled separately by `handle_overlay_setup_action`.
#[must_use]
pub fn overlay_action_to_control_key(action: OverlayAction) -> Option<VoiceControlKey> {
    match action {
        OverlayAction::SpaceInterruptOrMute => Some(VoiceControlKey::SpaceInterruptOrMute),
        OverlayAction::EnterDispatchNow => Some(VoiceControlKey::EnterDispatchNow),
        OverlayAction::EscCancelAll => Some(VoiceControlKey::EscCancelAll),
        OverlayAction::UndoCheckpoint => Some(VoiceControlKey::UndoCheckpoint),
        OverlayAction::SetMode(mode) => Some(VoiceControlKey::SetMode(mode)),
        OverlayAction::CycleMode => Some(VoiceControlKey::CycleMode),
        OverlayAction::ApprovePermission => Some(VoiceControlKey::ApprovePermission),
        OverlayAction::DenyPermission => Some(VoiceControlKey::DenyPermission),
        OverlayAction::TypedPrompt(text) => Some(VoiceControlKey::TypedPrompt(text)),
        OverlayAction::ToggleHeadphones => Some(VoiceControlKey::ToggleHeadphones),
        OverlayAction::Quit => Some(VoiceControlKey::Quit),
        OverlayAction::SaveApiKey { .. }
        | OverlayAction::WireZed
        | OverlayAction::InstallDesktopLauncher => None,
    }
}

/// Populates `OverlaySnapshot.setup` for the floating drawer's `⚙ Setup` tab.
pub async fn populate_overlay_setup_info(
    snapshot: &Arc<Mutex<OverlaySnapshot>>,
    config_dir: Option<&Path>,
    probe_live_mic: bool,
    mic_summary_override: Option<String>,
) {
    let Ok(diag) =
        collect_setup_diagnostics_inner(config_dir, probe_live_mic, mic_summary_override).await
    else {
        return;
    };
    let harnesses = diag
        .harnesses
        .iter()
        .map(|h| {
            let label = if h.headline {
                format!("{} ★", h.display_name)
            } else {
                h.display_name.to_string()
            };
            (label, h.is_installed())
        })
        .collect();
    let launch_hint = diag.recommended_launch_command();
    let recommended_lane = if diag.recommended_lane_ready {
        format!("{} (ready)", diag.recommended_lane_label)
    } else {
        format!("{} (needs key)", diag.recommended_lane_label)
    };

    if let Ok(mut snap) = snapshot.lock() {
        let prev_feedback = std::mem::take(&mut snap.setup.feedback);
        snap.setup = OverlaySetupInfo {
            harnesses,
            mic_health: diag.mic_health_summary,
            recommended_lane,
            has_gemini_key: diag.has_gemini_key,
            has_xai_key: diag.has_xai_key,
            has_local_stt: diag.has_local_stt,
            zed_detected: diag.zed_detected,
            launch_hint,
            feedback: prev_feedback,
        };
    }
}

/// Handles setup-tab GUI actions (`SaveApiKey`, `WireZed`, `InstallDesktopLauncher`) directly,
/// updating `snapshot.setup.feedback` without ever printing or logging raw secret values.
///
/// Returns `None` when consumed, or `Some(other)` for normal control actions.
pub fn handle_overlay_setup_action(
    action: OverlayAction,
    snapshot: &Arc<Mutex<OverlaySnapshot>>,
    config_dir: Option<&Path>,
) -> Option<OverlayAction> {
    match action {
        OverlayAction::SaveApiKey { env_key, value } => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                if let Ok(mut snap) = snapshot.lock() {
                    snap.setup.feedback = format!("⚠️ Paste a non-empty {env_key} first.");
                }
                return None;
            }
            match save_env_key(config_dir, &env_key, trimmed) {
                Ok(path) => {
                    if let Ok(mut snap) = snapshot.lock() {
                        if env_key == "GEMINI_API_KEY" {
                            snap.setup.has_gemini_key = true;
                        } else if env_key == "XAI_API_KEY" {
                            snap.setup.has_xai_key = true;
                        }
                        snap.setup.feedback =
                            format!("✅ Saved {env_key} (chmod 0600) -> {}", path.display());
                    }
                }
                Err(err) => {
                    if let Ok(mut snap) = snapshot.lock() {
                        snap.setup.feedback = format!("⚠️ Failed to save {env_key}: {err}");
                    }
                }
            }
            None
        }
        OverlayAction::WireZed => {
            let harnesses = detect_harnesses();
            let primary = harnesses.iter().find(|h| h.is_installed());
            let agent_cmd = primary
                .map(|h| h.full_agent_cmd())
                .unwrap_or_else(|| vec!["agy".into(), "acp".into(), "--disable-telemetry".into()]);
            let label = match primary {
                Some(h) => format!("VibeBridge ({})", h.display_name),
                None => "VibeBridge (Antigravity)".into(),
            };
            let msg = match default_zed_settings_path() {
                Some(zed_path) => {
                    match wire_zed_agent_server(
                        &zed_path,
                        &current_vibebridge_bin_path(),
                        &label,
                        &agent_cmd,
                    ) {
                        Ok(out) => {
                            if let Ok(mut snap) = snapshot.lock() {
                                snap.setup.zed_detected = true;
                            }
                            format!("✅ Wired \"{}\" into Zed (backup saved)!", out.server_name)
                        }
                        Err(err) => format!("⚠️ Zed wiring failed: {err}"),
                    }
                }
                None => "⚠️ Could not resolve Zed settings path (HOME unset).".into(),
            };
            if let Ok(mut snap) = snapshot.lock() {
                snap.setup.feedback = msg;
            }
            None
        }
        OverlayAction::InstallDesktopLauncher => {
            let harnesses = detect_harnesses();
            let agent_cmd = harnesses
                .iter()
                .find(|h| h.is_installed())
                .map(|h| h.full_agent_cmd())
                .unwrap_or_else(|| vec!["agy".into(), "acp".into(), "--disable-telemetry".into()]);
            let msg = match default_linux_applications_dir() {
                Some(apps_dir) => match install_linux_desktop_entry(
                    &apps_dir,
                    &current_vibebridge_bin_path(),
                    Some(&agent_cmd),
                ) {
                    Ok(path) => format!("✅ App menu launcher installed -> {}", path.display()),
                    Err(err) => format!("⚠️ App menu install failed: {err}"),
                },
                None => "⚠️ Could not resolve ~/.local/share/applications.".into(),
            };
            if let Ok(mut snap) = snapshot.lock() {
                snap.setup.feedback = msg;
            }
            None
        }
        other => Some(other),
    }
}

/// Full interactive CLI runner for `vibebridge voice start -- <agent-cmd> [args...]` (TUI only).
pub async fn run_voice_start(
    proxy_config: VibeBridgeProxyConfig,
    opts: VoiceStartOptions,
) -> Result<()> {
    run_voice_start_with_overlay(proxy_config, opts, None).await
}

/// Full interactive runner supporting both terminal HUD AND live floating WGSL shader overlay!
pub async fn run_voice_start_with_overlay(
    proxy_config: VibeBridgeProxyConfig,
    opts: VoiceStartOptions,
    overlay_binding: Option<VoiceOverlayBinding>,
) -> Result<()> {
    if opts.agent_cmd.is_empty() {
        bail!("missing downstream ACP agent command (pass e.g. `-- agy acp --disable-telemetry`)");
    }

    let overlay_snapshot = overlay_binding.as_ref().map(|b| Arc::clone(&b.snapshot));

    let res = run_voice_start_inner(proxy_config, opts, overlay_binding).await;
    if let Err(ref err) = res
        && let Some(ref ov) = overlay_snapshot
        && let Ok(mut snap) = ov.lock()
    {
        snap.status_line = format!("Startup error: {err}");
        snap.session_ended = true;
    }
    res
}

async fn run_voice_start_inner(
    proxy_config: VibeBridgeProxyConfig,
    opts: VoiceStartOptions,
    overlay_binding: Option<VoiceOverlayBinding>,
) -> Result<()> {
    // 1. Probe hardware + credentials to select the best voice lane honestly.
    let profile = HardwareProfile::probe();
    let keys = VoiceKeyStore::load(opts.config_dir.as_deref())?;
    let rec = profile.recommend(&keys);
    let selected_backend = opts.voice_backend.unwrap_or(rec.primary);

    // 2. Scan workspace radar + merged packs + vocab curriculum for the Voice Coach prompt!
    let radar = scan_workspace(&opts.cwd)?;
    let builtins = load_builtin_packs()?;
    let mut requested = radar.suggested_packs.clone();
    for extra in &proxy_config.extra_packs {
        if !requested.contains(extra) {
            requested.push(extra.clone());
        }
    }
    let repo_pack = load_repo_pack(&opts.cwd)?;
    let ws_hash = workspace_hash(&opts.cwd);
    let ledger = Ledger::open_in_dir(proxy_config.data_dir_override.as_deref()).ok();
    let personal_slang = ledger
        .as_ref()
        .and_then(|l| l.load_personal_slang(&ws_hash).ok())
        .unwrap_or_default();
    let merged = resolve_packs(&builtins, &requested, repo_pack.as_ref(), &personal_slang)?;
    let primary_domain = merged
        .active_pack_names
        .first()
        .cloned()
        .unwrap_or_else(|| "general".to_string());
    let active_vocab_terms: Vec<String> = merged
        .vocab_curriculum
        .iter()
        .map(|v| v.term.clone())
        .collect();

    if let Some(ref binding) = overlay_binding
        && let Ok(mut snap) = binding.snapshot.lock()
    {
        snap.lane_label = selected_backend.label().to_string();
        snap.worker_label = opts.agent_cmd.join(" ");
        snap.workspace_label = opts.cwd.display().to_string();
        snap.packs = merged.active_pack_names.clone();
        snap.mode = proxy_config.default_mode;
        snap.staging_total_ms = opts.grace_ms;
        snap.headphones = opts.headphones;
        snap.status_line = format!(
            "Connecting {} + {}...",
            selected_backend.as_str(),
            snap.worker_label
        );
    }

    let system_instruction = build_voice_coach_instruction(
        &radar.render_xml(),
        &merged,
        &active_vocab_terms,
        proxy_config.default_mode,
    );

    let mut voice_cfg = VoiceSessionConfig::new(selected_backend, system_instruction);
    voice_cfg.model = opts.voice_model.clone();
    voice_cfg.voice_name = opts.voice_name.clone();
    voice_cfg.grace_ms = opts.grace_ms;
    voice_cfg.silence_tail_ms = opts.silence_tail_ms;
    voice_cfg.vad_threshold_dbfs = opts.vad_threshold_dbfs;
    voice_cfg.initial_mode = proxy_config.default_mode;

    // 3. Connect Voice Engine first so credential errors surface immediately before spawning worker.
    let voice_handle = spawn_voice_engine(voice_cfg, &keys).await?;

    // 4. Spawn embedded ACP Conductor + VibeBridgeProxy + downstream coding worker!
    let agent = AcpAgent::from_args(&opts.agent_cmd)
        .with_context(|| format!("failed to construct ACP agent from {:?}", opts.agent_cmd))?;
    let initial_mode = proxy_config.default_mode;
    let data_dir_override = proxy_config.data_dir_override.clone();
    let acp_handle = spawn_acp_voice_bridge(proxy_config, agent, opts.cwd.clone()).await?;

    // 5. Start local PipeWire/ALSA mic (with automatic DC-rail healing!) & interruptible speaker.
    let mut mic_rx: Option<mpsc::Receiver<Vec<u8>>> = None;
    let mut speaker: Option<InterruptibleSpeaker> = None;
    let mut mic_notice: Option<String> = None;

    if !opts.no_audio {
        let audio_kind = AudioBackendKind::detect()?;
        let selection =
            select_healthy_capture_device(audio_kind, opts.capture_device.as_deref()).await;
        mic_notice = selection.notice;
        let mut mic = MicCaptureStream::start(audio_kind, selection.device.as_deref())?;
        let (fwd_tx, fwd_rx) = mpsc::channel::<Vec<u8>>(64);
        tokio::spawn(async move {
            while let Some(frame) = mic.rx.recv().await {
                if fwd_tx.send(frame).await.is_err() {
                    break;
                }
            }
            mic.stop().await;
        });
        mic_rx = Some(fwd_rx);
        if !opts.mute_tts {
            speaker = Some(InterruptibleSpeaker::new(
                audio_kind,
                PLAYBACK_SAMPLE_RATE,
                opts.playback_device.clone(),
            ));
        }
    }

    // Print crisp startup HUD header
    println!("╔══════════════════════════════════════════════════════════════════════╗");
    println!("║  🪞 VibeBridge Voice Companion (Full-Duplex Barge-In ACP Session)    ║");
    println!("╚══════════════════════════════════════════════════════════════════════╝");
    println!(
        "  Lane      : {} [{}]",
        selected_backend.label(),
        selected_backend.as_str()
    );
    println!("  Worker    : {}", opts.agent_cmd.join(" "));
    println!("  Workspace : {}", opts.cwd.display());
    println!(
        "  Packs     : [{}] | Mode: {} | Grace: {}ms | Audio: {}",
        merged.active_pack_names.join(", "),
        initial_mode,
        opts.grace_ms,
        if opts.headphones {
            "headphones (open barge-in)"
        } else {
            "speakers (RNNoise + echo-guard)"
        }
    );
    if let Some(ref note) = mic_notice {
        println!("  🩺 Mic    : {note}");
    }
    println!("  Hotkeys   : [Space] Interrupt/Mute | [Enter] Send Now | [Esc] Cancel Worker");
    println!("              [u] Shadow Undo | [m] Mode | [y/n] Allow/Deny | [t] Type | [q] Quit");
    println!("────────────────────────────────────────────────────────────────────────");

    // 6. Spawn terminal HUD printer + interactive raw-key reader + floating overlay action bridge + Ctrl-C listener.
    let (hud_tx, mut hud_rx) = mpsc::unbounded_channel::<VoiceHudEvent>();
    let meter_state = Arc::new(Mutex::new(LiveMeterState {
        mode: initial_mode,
        ..Default::default()
    }));
    let meter_for_hud = Arc::clone(&meter_state);

    let hud_task = tokio::spawn(async move {
        let mut meter_tick = tokio::time::interval(Duration::from_millis(120));
        let mut in_worker_stream = false;

        loop {
            tokio::select! {
                _ = meter_tick.tick() => {
                    if !in_worker_stream
                        && let Ok(st) = meter_for_hud.lock()
                    {
                        render_meter_line(&st);
                    }
                }
                maybe_ev = hud_rx.recv() => {
                    let Some(ev) = maybe_ev else { break };
                    match ev {
                        VoiceHudEvent::WorkerText(chunk) => {
                            if !in_worker_stream {
                                clear_meter_line();
                                print!("🤖 ");
                                in_worker_stream = true;
                            }
                            print!("{chunk}");
                            let _ = std::io::stdout().flush();
                        }
                        other => {
                            if in_worker_stream {
                                println!();
                                in_worker_stream = false;
                            }
                            clear_meter_line();
                            print_hud_event(&other);
                        }
                    }
                }
            }
        }
        clear_meter_line();
    });

    let (control_tx, control_rx) = mpsc::channel::<VoiceControlKey>(32);

    // Bridge floating overlay button clicks -> VoiceControlKey channel + Setup actions!
    let overlay_snapshot = if let Some(binding) = overlay_binding {
        let setup_snap = Arc::clone(&binding.snapshot);
        let setup_cfg_dir = opts.config_dir.clone();
        let mic_summary = mic_notice.clone().or_else(|| {
            if opts.no_audio {
                Some("Audio disabled (--no-audio)".into())
            } else {
                Some("Default mic healthy".into())
            }
        });
        tokio::spawn(async move {
            populate_overlay_setup_info(&setup_snap, setup_cfg_dir.as_deref(), false, mic_summary)
                .await;
        });

        let mut action_rx = binding.action_rx;
        let ctrl_from_overlay = control_tx.clone();
        let snap_for_actions = Arc::clone(&binding.snapshot);
        let cfg_dir_for_actions = opts.config_dir.clone();
        tokio::spawn(async move {
            while let Some(action) = action_rx.recv().await {
                let Some(remaining) = handle_overlay_setup_action(
                    action,
                    &snap_for_actions,
                    cfg_dir_for_actions.as_deref(),
                ) else {
                    continue;
                };
                if let Some(key) = overlay_action_to_control_key(remaining) {
                    let is_quit = matches!(key, VoiceControlKey::Quit);
                    if ctrl_from_overlay.send(key).await.is_err() || is_quit {
                        break;
                    }
                }
            }
        });
        Some(binding.snapshot)
    } else {
        None
    };

    // Ctrl-C clean exit handler
    let ctrlc_tx = control_tx.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            let _ = ctrlc_tx.send(VoiceControlKey::Quit).await;
        }
    });

    // Interactive TTY raw hotkey reader (runs on blocking thread with RAII `stty` restore guard)
    let raw_tty_guard = spawn_tty_key_reader(control_tx);

    let loop_cfg = VoiceBridgeLoopConfig {
        cwd: opts.cwd,
        data_dir_override,
        initial_mode,
        primary_domain,
        vad_threshold_dbfs: opts.vad_threshold_dbfs,
        vad_prob_threshold: opts.vad_prob_threshold,
        mute_tts: opts.mute_tts,
        headphones: opts.headphones,
        auto_approve: opts.auto_approve,
    };

    let result = run_voice_bridge_loop(
        loop_cfg,
        acp_handle,
        voice_handle,
        mic_rx,
        speaker,
        control_rx,
        hud_tx,
        Some(meter_state),
        overlay_snapshot,
    )
    .await;

    drop(raw_tty_guard);
    let _ = hud_task.await;
    println!("\n🪞 VibeBridge Voice session ended cleanly.");
    result
}

/// Standalone live-mic preview & GUI setup driver for `vibebridge overlay` and `vibebridge setup --gui`.
///
/// Auto-heals PipeWire DC-railed mics, runs RNNoise neural VAD, feeds 4-band audio energy directly
/// into the 60fps WGSL shader orb, and handles live Boomer Setup actions (API keys, Zed, desktop icon).
pub async fn run_overlay_mic_preview(
    snapshot: Arc<Mutex<OverlaySnapshot>>,
    mut action_rx: mpsc::Receiver<OverlayAction>,
    capture_device: Option<String>,
    vad_prob: f32,
    no_audio: bool,
    config_dir: Option<PathBuf>,
) -> Result<()> {
    let mut mic_rx: Option<mpsc::Receiver<Vec<u8>>> = None;
    let mut mic_note = String::from("Preview mode — speak to watch the 60fps WGSL orb react!");
    let mut mic_health_summary = String::from("Audio preview disabled (--no-audio)");

    if !no_audio {
        match AudioBackendKind::detect() {
            Ok(audio_kind) => {
                let sel =
                    select_healthy_capture_device(audio_kind, capture_device.as_deref()).await;
                if let Some(note) = sel.notice {
                    mic_health_summary = note.clone();
                    mic_note = note;
                } else {
                    mic_health_summary = format!("Default {:?} mic healthy", audio_kind);
                }
                match MicCaptureStream::start(audio_kind, sel.device.as_deref()) {
                    Ok(mut mic) => {
                        let (tx, rx) = mpsc::channel::<Vec<u8>>(64);
                        tokio::spawn(async move {
                            while let Some(frame) = mic.rx.recv().await {
                                if tx.send(frame).await.is_err() {
                                    break;
                                }
                            }
                            mic.stop().await;
                        });
                        mic_rx = Some(rx);
                    }
                    Err(err) => {
                        mic_health_summary = format!("Mic capture unavailable ({err})");
                        mic_note =
                            format!("Mic capture unavailable ({err}); visual preview active.");
                    }
                }
            }
            Err(err) => {
                mic_health_summary = format!("Audio backend unavailable ({err})");
                mic_note = format!("Audio backend unavailable ({err}); visual preview active.");
            }
        }
    }

    if let Ok(mut snap) = snapshot.lock() {
        snap.lane_label = "Live Mic Preview (RNNoise + WGSL)".into();
        snap.worker_label =
            "No ACP worker attached (run `voice start --overlay -- agy acp`)".into();
        snap.status_line = mic_note;
    }

    populate_overlay_setup_info(
        &snapshot,
        config_dir.as_deref(),
        false,
        Some(mic_health_summary),
    )
    .await;

    let mut filter = NeuralVoiceFilter::new(vad_prob);
    let mut mic_muted = false;
    let mut mode = ProxyMode::Coach;
    let mut headphones = false;

    loop {
        tokio::select! {
            maybe_pcm = recv_opt_mic(&mut mic_rx) => {
                let Some(pcm) = maybe_pcm else {
                    mic_rx = None;
                    continue;
                };
                let filtered = filter.process_pcm16_16k(&pcm);
                if let Ok(mut snap) = snapshot.lock() {
                    snap.mic_muted = mic_muted;
                    snap.mode = mode;
                    snap.headphones = headphones;
                    if !mic_muted {
                        snap.ingest_mic_audio(
                            &filtered.denoised_pcm16,
                            filtered.denoised_dbfs,
                            filtered.vad_prob,
                            filtered.voice_active,
                        );
                    } else {
                        snap.mic_dbfs = -96.0;
                        snap.vad_prob = 0.0;
                        snap.recompute_phase(false);
                    }
                }
            }
            maybe_act = action_rx.recv() => {
                let Some(act) = maybe_act else { break };
                let Some(act) = handle_overlay_setup_action(act, &snapshot, config_dir.as_deref()) else {
                    continue;
                };
                match act {
                    OverlayAction::SpaceInterruptOrMute => {
                        mic_muted = !mic_muted;
                        if let Ok(mut snap) = snapshot.lock() {
                            snap.mic_muted = mic_muted;
                            snap.status_line = if mic_muted {
                                "Preview mic muted.".into()
                            } else {
                                "Preview mic live!".into()
                            };
                        }
                    }
                    OverlayAction::SetMode(m) => {
                        mode = m;
                        if let Ok(mut snap) = snapshot.lock() {
                            snap.mode = mode;
                            snap.status_line = format!("Mode -> {mode}");
                        }
                    }
                    OverlayAction::CycleMode => {
                        mode = match mode {
                            ProxyMode::Coach => ProxyMode::Ghost,
                            ProxyMode::Ghost => ProxyMode::Direct,
                            ProxyMode::Direct => ProxyMode::Coach,
                        };
                        if let Ok(mut snap) = snapshot.lock() {
                            snap.mode = mode;
                            snap.status_line = format!("Mode -> {mode}");
                        }
                    }
                    OverlayAction::ToggleHeadphones => {
                        headphones = !headphones;
                        if let Ok(mut snap) = snapshot.lock() {
                            snap.headphones = headphones;
                        }
                    }
                    OverlayAction::EscCancelAll | OverlayAction::UndoCheckpoint => {
                        if let Ok(mut snap) = snapshot.lock() {
                            snap.flash_revision = snap.flash_revision.wrapping_add(1);
                            snap.status_line = "Shockwave preview — attach `-- agy acp` for live cancel/undo!".into();
                        }
                    }
                    OverlayAction::TypedPrompt(text) => {
                        if let Ok(mut snap) = snapshot.lock() {
                            snap.last_user_text = text.clone();
                            snap.last_live_mirror = format!("Preview toast: \"{text}\"");
                            snap.mirror_revision = snap.mirror_revision.wrapping_add(1);
                        }
                    }
                    OverlayAction::EnterDispatchNow
                    | OverlayAction::ApprovePermission
                    | OverlayAction::DenyPermission
                    | OverlayAction::SaveApiKey { .. }
                    | OverlayAction::WireZed
                    | OverlayAction::InstallDesktopLauncher => {}
                    OverlayAction::Quit => break,
                }
            }
        }
    }

    if let Ok(mut snap) = snapshot.lock() {
        snap.session_ended = true;
    }
    Ok(())
}

fn clear_meter_line() {
    print!("\r\x1b[2K");
    let _ = std::io::stdout().flush();
}

fn render_meter_line(st: &LiveMeterState) {
    let norm = ((st.mic_dbfs + 60.0) / 54.0).clamp(0.0, 1.0);
    let filled = (norm * 10.0).round() as usize;
    let bar: String = (0..10)
        .map(|i| if i < filled { '█' } else { '░' })
        .collect();
    let mic_badge = if st.mic_muted {
        "MUTED"
    } else if st.voice_active {
        "VOICE"
    } else {
        "QUIET"
    };
    let state_badge = if st.speaker_active {
        "COACH SPEAKING [Space=interrupt]"
    } else if st.worker_busy {
        "WORKER RUNNING [Esc=cancel]"
    } else if st.staging_ms > 0 {
        "STAGING [Enter=send / speak=amend]"
    } else {
        "LISTENING"
    };
    print!(
        "\r\x1b[2K🎤 {mic_badge} [{bar}] {:>5.1}dB vad:{:>3.0}% | mode:{} | {state_badge}",
        st.mic_dbfs,
        st.vad_prob * 100.0,
        st.mode
    );
    let _ = std::io::stdout().flush();
}

fn print_hud_event(ev: &VoiceHudEvent) {
    match ev {
        VoiceHudEvent::Banner(s) => println!("✅ {s}"),
        VoiceHudEvent::LiveMirror(s) => println!("🪞 {s}"),
        VoiceHudEvent::UserSpoke { text, is_final } => {
            if *is_final {
                println!("🗣️  You: {text}");
            } else {
                println!("💬 Hearing: {text}");
            }
        }
        VoiceHudEvent::CoachSpoke { text, is_final } => {
            if *is_final {
                println!("🔊 Coach: {text}");
            }
        }
        VoiceHudEvent::StagingCountdown { text, remaining_ms } => {
            println!(
                "⏳ Staging ({remaining_ms}ms — speak to amend/cancel, [Enter] to send): {text}"
            );
        }
        VoiceHudEvent::DispatchedToWorker(obj) => println!("🚀 Dispatched -> {obj}"),
        VoiceHudEvent::WorkerText(_) => {}
        VoiceHudEvent::WorkerTool(title) => println!("⚙️  Worker tool: {title}"),
        VoiceHudEvent::WorkerFinished { stop_reason } => {
            println!("🏁 Worker finished ({stop_reason}).")
        }
        VoiceHudEvent::BargeInCancelled { reason } => {
            println!("⚡ BARGE-IN CANCEL -> stopped worker ({reason})")
        }
        VoiceHudEvent::PlaybackFlushed { reason } => {
            println!("🔇 Playback cut (<20ms): {reason}")
        }
        VoiceHudEvent::ShadowUndo { summary } => println!("⏪ {summary}"),
        VoiceHudEvent::ModeChanged(mode) => println!("🎛️  Mode switched -> {mode}"),
        VoiceHudEvent::SlangPromoted { phrase } => {
            println!("📦 Promoted slang \"{phrase}\" -> .vibe/pack.toml")
        }
        VoiceHudEvent::PermissionPrompt { title } => {
            println!("🔐 Worker asks permission: {title} — press [y] Allow or [n] Deny")
        }
        VoiceHudEvent::Status(msg) => println!("ℹ️  {msg}"),
        VoiceHudEvent::Error(err) => println!("⚠️  {err}"),
    }
}

/// RAII guard restoring Unix TTY settings cleanly when leaving raw hotkey mode.
struct RawTtyGuard {
    restore: bool,
}

impl Drop for RawTtyGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        if self.restore {
            let _ = std::process::Command::new("stty")
                .args(["icanon", "echo"])
                .status();
        }
    }
}

fn spawn_tty_key_reader(control_tx: mpsc::Sender<VoiceControlKey>) -> RawTtyGuard {
    #[cfg(unix)]
    {
        use std::io::{IsTerminal, Read};
        if !std::io::stdin().is_terminal() {
            return RawTtyGuard { restore: false };
        }
        let ok = std::process::Command::new("stty")
            .args(["-icanon", "-echo", "min", "1", "time", "0"])
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            return RawTtyGuard { restore: false };
        }

        std::thread::spawn(move || {
            let mut stdin = std::io::stdin();
            let mut byte = [0u8; 1];
            while stdin.read_exact(&mut byte).is_ok() {
                let key = match byte[0] {
                    b' ' => Some(VoiceControlKey::SpaceInterruptOrMute),
                    b'\r' | b'\n' => Some(VoiceControlKey::EnterDispatchNow),
                    0x1b => Some(VoiceControlKey::EscCancelAll),
                    b'u' | b'U' => Some(VoiceControlKey::UndoCheckpoint),
                    b'm' | b'M' => Some(VoiceControlKey::CycleMode),
                    b'y' | b'Y' => Some(VoiceControlKey::ApprovePermission),
                    b'n' | b'N' => Some(VoiceControlKey::DenyPermission),
                    b'q' | b'Q' | 0x03 => Some(VoiceControlKey::Quit),
                    b't' | b'T' => {
                        // Temporarily restore cooked echo so the user can type a prompt comfortably!
                        let _ = std::process::Command::new("stty")
                            .args(["icanon", "echo"])
                            .status();
                        clear_meter_line();
                        eprint!("⌨️  Type prompt > ");
                        let _ = std::io::stderr().flush();
                        let mut line = String::new();
                        let read_ok = std::io::stdin().read_line(&mut line).is_ok();
                        let _ = std::process::Command::new("stty")
                            .args(["-icanon", "-echo", "min", "1", "time", "0"])
                            .status();
                        if read_ok && !line.trim().is_empty() {
                            Some(VoiceControlKey::TypedPrompt(line.trim().to_string()))
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                if let Some(k) = key {
                    let quit = matches!(k, VoiceControlKey::Quit);
                    if control_tx.blocking_send(k).is_err() || quit {
                        break;
                    }
                }
            }
        });

        RawTtyGuard { restore: true }
    }
    #[cfg(not(unix))]
    {
        let _ = control_tx;
        RawTtyGuard { restore: false }
    }
}
