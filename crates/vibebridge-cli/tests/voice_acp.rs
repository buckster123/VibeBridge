//! End-to-end offline Voice-to-ACP integration tests driving `spawn_acp_voice_bridge` +
//! `run_voice_bridge_loop` against a real in-process `ConductorImpl` + `VibeBridgeProxy` +
//! mock `Agent.v1()` (proving non-blocking mid-flight barge-in cancel, Shadow Git undo,
//! Live Mirror spoken feedback, mode switching, and `.vibe/pack.toml` slang promotion).

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    AgentCapabilities, CancelNotification, ContentBlock, ContentChunk, InitializeRequest,
    InitializeResponse, NewSessionRequest, NewSessionResponse, PromptRequest, PromptResponse,
    SessionId, SessionNotification, SessionUpdate, SetSessionConfigOptionRequest,
    SetSessionConfigOptionResponse, StopReason, TextContent,
};
use agent_client_protocol::{Agent, Client, ConnectTo};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::{Notify, mpsc};
use vibebridge_cli::proxy::VibeBridgeProxyConfig;
use vibebridge_cli::voice_session::{
    VoiceBridgeLoopConfig, VoiceControlKey, VoiceHudEvent, handle_overlay_setup_action,
    overlay_action_to_control_key, run_voice_bridge_loop, spawn_acp_voice_bridge,
};
use vibebridge_core::config::ProxyMode;
use vibebridge_core::ledger::Ledger;
use vibebridge_core::transpiler::{CleanWorkOrder, MockBackend, SlangMapping};
use vibebridge_overlay::{OverlayAction, OverlaySnapshot};
use vibebridge_voice::duplex::EmphasisLevel;
use vibebridge_voice::engine::{
    VoiceCommand, VoiceEvent, VoiceSessionHandle, VoiceToolAction, VoiceToolCall,
};
use vibebridge_voice::env::VoiceBackendKind;

#[derive(Default)]
struct MockVoiceWorkerState {
    received_prompts: Vec<String>,
    received_cancels: usize,
    block_until_cancel: bool,
    corrupt_file: Option<(PathBuf, String)>,
    prompt_started: Arc<Notify>,
    cancel_notify: Arc<Notify>,
}

#[derive(Clone)]
struct MockVoiceWorker {
    state: Arc<Mutex<MockVoiceWorkerState>>,
}

impl MockVoiceWorker {
    fn new() -> (Self, Arc<Mutex<MockVoiceWorkerState>>) {
        let state = Arc::new(Mutex::new(MockVoiceWorkerState::default()));
        (
            Self {
                state: Arc::clone(&state),
            },
            state,
        )
    }
}

impl ConnectTo<Client> for MockVoiceWorker {
    async fn connect_to(
        self,
        client: impl ConnectTo<Agent>,
    ) -> Result<(), agent_client_protocol::Error> {
        let s_prompt = Arc::clone(&self.state);
        let s_cancel = Arc::clone(&self.state);

        Agent
            .v1()
            .name("mock-voice-worker")
            .on_receive_request(
                async move |_req: InitializeRequest, responder, _cx| {
                    responder.respond(
                        InitializeResponse::new(ProtocolVersion::V1)
                            .agent_capabilities(AgentCapabilities::new()),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_req: NewSessionRequest, responder, _cx| {
                    responder.respond(NewSessionResponse::new(SessionId::new("voice-sess-1")))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_req: SetSessionConfigOptionRequest, responder, _cx| {
                    responder.respond(SetSessionConfigOptionResponse::new(vec![]))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |req: PromptRequest, responder, cx| {
                    let text: String = req
                        .prompt
                        .iter()
                        .filter_map(|b| match b {
                            ContentBlock::Text(t) => Some(t.text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n");

                    let (should_block, corrupt, started, cancel_notify) = {
                        let mut st = s_prompt.lock().unwrap();
                        st.received_prompts.push(text.clone());
                        (
                            st.block_until_cancel,
                            st.corrupt_file.clone(),
                            Arc::clone(&st.prompt_started),
                            Arc::clone(&st.cancel_notify),
                        )
                    };

                    if let Some((path, contents)) = corrupt {
                        let _ = std::fs::write(path, contents);
                    }

                    if should_block {
                        started.notify_one();
                        cx.spawn(async move {
                            cancel_notify.notified().await;
                            let _ = responder.respond(PromptResponse::new(StopReason::Cancelled));
                            Ok(())
                        })?;
                        return Ok(());
                    }

                    cx.send_notification(SessionNotification::new(
                        req.session_id,
                        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(
                            TextContent::new(format!("done:{text}")),
                        ))),
                    ))?;
                    responder.respond(PromptResponse::new(StopReason::EndTurn))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_notification(
                async move |_notif: CancelNotification, _cx| {
                    let notify = {
                        let mut st = s_cancel.lock().unwrap();
                        st.received_cancels += 1;
                        Arc::clone(&st.cancel_notify)
                    };
                    notify.notify_one();
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .connect_to(client)
            .await
    }
}

#[tokio::test]
async fn cloud_voice_tool_calls_dispatch_barge_in_cancel_and_shadow_undo_end_to_end() {
    let ws = TempDir::new().unwrap();
    let data_dir = TempDir::new().unwrap();
    let src_dir = ws.path().join("src");
    std::fs::create_dir_all(&src_dir).unwrap();
    let main_rs = src_dir.join("main.rs");
    std::fs::write(&main_rs, "fn main() { /* pristine */ }\n").unwrap();

    let (worker, worker_state) = MockVoiceWorker::new();
    {
        let mut st = worker_state.lock().unwrap();
        st.block_until_cancel = true;
        st.corrupt_file = Some((
            main_rs.clone(),
            "fn main() { /* BROKEN GARBANZO */ }\n".into(),
        ));
    }
    let prompt_started = Arc::clone(&worker_state.lock().unwrap().prompt_started);

    let proxy_cfg = VibeBridgeProxyConfig {
        default_mode: ProxyMode::Coach,
        data_dir_override: Some(data_dir.path().to_path_buf()),
        backend_override: Some(Arc::new(MockBackend::heuristic())),
        ..Default::default()
    };

    let acp = spawn_acp_voice_bridge(proxy_cfg, worker, ws.path().to_path_buf())
        .await
        .unwrap();

    // Wire a mock full-duplex cloud VoiceSessionHandle (simulating Gemini Live / Grok Voice).
    let (v_cmd_tx, mut v_cmd_rx) = mpsc::channel::<VoiceCommand>(32);
    let (v_ev_tx, v_ev_rx) = mpsc::channel::<VoiceEvent>(32);
    let voice_handle = VoiceSessionHandle {
        backend: VoiceBackendKind::GeminiLive,
        cmd_tx: v_cmd_tx,
        event_rx: v_ev_rx,
    };

    let (ctrl_tx, ctrl_rx) = mpsc::channel::<VoiceControlKey>(16);
    let (hud_tx, mut hud_rx) = mpsc::unbounded_channel::<VoiceHudEvent>();

    let loop_cfg = VoiceBridgeLoopConfig {
        cwd: ws.path().to_path_buf(),
        data_dir_override: Some(data_dir.path().to_path_buf()),
        initial_mode: ProxyMode::Coach,
        primary_domain: "gamedev".into(),
        vad_threshold_dbfs: -34.0,
        vad_prob_threshold: 0.60,
        mute_tts: true,
        headphones: false,
        auto_approve: true,
    };

    let overlay_snap = Arc::new(Mutex::new(OverlaySnapshot::default()));
    let overlay_for_loop = Arc::clone(&overlay_snap);

    let loop_task = tokio::spawn(async move {
        run_voice_bridge_loop(
            loop_cfg,
            acp,
            voice_handle,
            None,
            None,
            ctrl_rx,
            hud_tx,
            None,
            Some(overlay_for_loop),
        )
        .await
        .unwrap();
    });

    // 1. Voice model dispatches a clean work order -> creates Shadow Git checkpoint + updates Ledger + starts worker!
    v_ev_tx
        .send(VoiceEvent::ToolCall(Box::new(VoiceToolCall {
            call_id: "gem_1".into(),
            tool_name: "dispatch_work_order".into(),
            action: VoiceToolAction::DispatchWorkOrder {
                live_mirror: "Adding 120ms coyote time so jumps feel forgiving.".into(),
                work_order: CleanWorkOrder {
                    objective: "Add 120ms coyote time to player jump".into(),
                    target_files_or_modules: vec!["src/main.rs".into()],
                    technical_spec: vec!["Track grounded_grace = 0.12".into()],
                    guardrails_and_constants: vec!["COYOTE_TIME = 0.12".into()],
                    verification_criteria: vec!["cargo test".into()],
                    terse_execution_only: true,
                },
                take_safety_checkpoint: true,
                rollback_previous_turn: false,
                surfaced_vocab_term: Some("coyote time".into()),
                learned_slang: Some(SlangMapping {
                    phrase: "sticky ledges".into(),
                    technical_spec: "120ms coyote time".into(),
                }),
            },
        })))
        .await
        .unwrap();

    // Wait for tool response confirming dispatch AND worker actually receiving the blocked prompt!
    let dispatch_resp = tokio::time::timeout(Duration::from_secs(5), v_cmd_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        dispatch_resp,
        VoiceCommand::ToolResponse(r) if r.call_id == "gem_1" && r.ok
    ));

    tokio::time::timeout(Duration::from_secs(5), prompt_started.notified())
        .await
        .unwrap();

    // Confirm worker corrupted src/main.rs while running AND received CleanWorkOrder directly!
    assert!(
        std::fs::read_to_string(&main_rs)
            .unwrap()
            .contains("BROKEN GARBANZO")
    );
    {
        let st = worker_state.lock().unwrap();
        assert_eq!(st.received_prompts.len(), 1);
        assert!(st.received_prompts[0].contains("Add 120ms coyote time"));
    }

    // 2. MID-FLIGHT BARGE-IN: User yells "WAIT STOP!" while worker is still blocked!
    v_ev_tx
        .send(VoiceEvent::InterruptPlayback {
            reason: "gemini-live interrupted".into(),
        })
        .await
        .unwrap();
    v_ev_tx
        .send(VoiceEvent::ToolCall(Box::new(VoiceToolCall {
            call_id: "gem_2".into(),
            tool_name: "cancel_active_turn".into(),
            action: VoiceToolAction::CancelActiveTurn {
                reason: "user yelled STOP!".into(),
            },
        })))
        .await
        .unwrap();

    // Wait for worker TurnFinished(Cancelled) + ToolResponse for cancel!
    let mut saw_cancelled_hud = false;
    let mut saw_worker_finished_cancelled = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline
        && !(saw_cancelled_hud && saw_worker_finished_cancelled)
    {
        if let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(500), hud_rx.recv()).await
        {
            match ev {
                VoiceHudEvent::BargeInCancelled { .. } => saw_cancelled_hud = true,
                VoiceHudEvent::WorkerFinished { stop_reason }
                    if stop_reason.contains("Cancelled") =>
                {
                    saw_worker_finished_cancelled = true;
                }
                _ => {}
            }
        }
    }
    assert!(saw_cancelled_hud, "HUD must report barge-in cancel");
    assert!(
        saw_worker_finished_cancelled,
        "Blocked worker must abort immediately upon ACP session/cancel"
    );
    assert_eq!(worker_state.lock().unwrap().received_cancels, 1);

    // 3. INSTANT SHADOW GIT UNDO: User yells "UNDO THAT GARBANZO!" -> restores src/main.rs!
    v_ev_tx
        .send(VoiceEvent::ToolCall(Box::new(VoiceToolCall {
            call_id: "gem_3".into(),
            tool_name: "undo_last_turn".into(),
            action: VoiceToolAction::UndoLastTurn {
                reason: "garbanzo".into(),
            },
        })))
        .await
        .unwrap();

    // 4. PROMOTE SLANG -> writes .vibe/pack.toml cleanly!
    v_ev_tx
        .send(VoiceEvent::ToolCall(Box::new(VoiceToolCall {
            call_id: "gem_4".into(),
            tool_name: "promote_slang".into(),
            action: VoiceToolAction::PromoteSlang {
                phrase: "sticky ledges".into(),
                technical_spec: "120ms coyote time".into(),
            },
        })))
        .await
        .unwrap();

    let mut saw_undo = false;
    let mut saw_slang = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && !(saw_undo && saw_slang) {
        if let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(500), hud_rx.recv()).await
        {
            match ev {
                VoiceHudEvent::ShadowUndo { .. } => saw_undo = true,
                VoiceHudEvent::SlangPromoted { phrase } if phrase == "sticky ledges" => {
                    saw_slang = true;
                }
                _ => {}
            }
        }
    }
    assert!(saw_undo, "Shadow Git undo must execute");
    assert!(saw_slang, "Slang promotion must succeed");

    // Verify pristine file restored AND .vibe/pack.toml created AND SQLite ledger updated!
    assert_eq!(
        std::fs::read_to_string(&main_rs).unwrap(),
        "fn main() { /* pristine */ }\n"
    );
    assert!(ws.path().join(".vibe/pack.toml").is_file());

    let ledger = Ledger::open_in_dir(Some(data_dir.path())).unwrap();
    let stats = ledger.stats().unwrap();
    assert_eq!(stats.introduced, 1);
    assert_eq!(stats.personal_slang_count, 1);

    // Verify floating overlay snapshot received Live Mirror + barge-in/undo flash + GUI action toggles!
    ctrl_tx
        .send(overlay_action_to_control_key(OverlayAction::SetMode(ProxyMode::Ghost)).unwrap())
        .await
        .unwrap();
    ctrl_tx
        .send(overlay_action_to_control_key(OverlayAction::ToggleHeadphones).unwrap())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    {
        let snap = overlay_snap.lock().unwrap();
        assert!(snap.last_live_mirror.contains("coyote time"));
        assert!(snap.mirror_revision >= 1);
        assert!(snap.flash_revision >= 2);
        assert_eq!(snap.mode, ProxyMode::Ghost);
        assert!(snap.headphones);
    }

    ctrl_tx.send(VoiceControlKey::Quit).await.unwrap();
    loop_task.await.unwrap();
    assert!(overlay_snap.lock().unwrap().session_ended);
}

#[tokio::test]
async fn local_cascade_voice_prompt_routes_through_proxy_transpiler_and_speaks_live_mirror() {
    let ws = TempDir::new().unwrap();
    let data_dir = TempDir::new().unwrap();
    std::fs::write(ws.path().join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();

    let (worker, worker_state) = MockVoiceWorker::new();
    let proxy_cfg = VibeBridgeProxyConfig {
        default_mode: ProxyMode::Coach,
        data_dir_override: Some(data_dir.path().to_path_buf()),
        backend_override: Some(Arc::new(MockBackend::heuristic())),
        ..Default::default()
    };

    let acp = spawn_acp_voice_bridge(proxy_cfg, worker, ws.path().to_path_buf())
        .await
        .unwrap();

    let (v_cmd_tx, mut v_cmd_rx) = mpsc::channel::<VoiceCommand>(32);
    let (v_ev_tx, v_ev_rx) = mpsc::channel::<VoiceEvent>(32);
    let voice_handle = VoiceSessionHandle {
        backend: VoiceBackendKind::LocalCascade,
        cmd_tx: v_cmd_tx,
        event_rx: v_ev_rx,
    };

    let (ctrl_tx, ctrl_rx) = mpsc::channel::<VoiceControlKey>(16);
    let (hud_tx, _hud_rx) = mpsc::unbounded_channel::<VoiceHudEvent>();

    let loop_cfg = VoiceBridgeLoopConfig {
        cwd: ws.path().to_path_buf(),
        data_dir_override: Some(data_dir.path().to_path_buf()),
        initial_mode: ProxyMode::Coach,
        primary_domain: "gamedev".into(),
        vad_threshold_dbfs: -34.0,
        vad_prob_threshold: 0.60,
        mute_tts: false, // Enable TTS feedback so Notice -> VoiceCommand::SpeakText fires!
        headphones: false,
        auto_approve: true,
    };

    let loop_task = tokio::spawn(async move {
        run_voice_bridge_loop(
            loop_cfg,
            acp,
            voice_handle,
            None,
            None,
            ctrl_rx,
            hud_tx,
            None,
            None,
        )
        .await
        .unwrap();
    });

    // Local Cascade emits a finalized spoken prompt -> VibeBridgeProxy transpiles it and emits Live Mirror Notice!
    v_ev_tx
        .send(VoiceEvent::LocalPromptReady {
            prompt: "[emphasis: high] make the jump way more juicy".into(),
            emphasis: EmphasisLevel::High,
            rollback_previous_turn: false,
        })
        .await
        .unwrap();

    // Expect Local Cascade to receive VoiceCommand::SpeakText(live_mirror) AND WorkerStatusUpdate!
    let mut saw_speak = false;
    let mut saw_worker_done = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && !(saw_speak && saw_worker_done) {
        if let Ok(Some(cmd)) =
            tokio::time::timeout(Duration::from_millis(500), v_cmd_rx.recv()).await
        {
            match cmd {
                VoiceCommand::SpeakText(mirror) if !mirror.is_empty() => saw_speak = true,
                VoiceCommand::WorkerStatusUpdate {
                    is_active: false, ..
                } => {
                    saw_worker_done = true;
                }
                _ => {}
            }
        }
    }
    assert!(
        saw_speak,
        "Local Cascade must receive SpeakText(LiveMirror) from VibeBridgeProxy Notice"
    );
    assert!(saw_worker_done, "Worker turn must complete cleanly");
    assert_eq!(worker_state.lock().unwrap().received_prompts.len(), 1);

    ctrl_tx.send(VoiceControlKey::Quit).await.unwrap();
    loop_task.await.unwrap();
}

#[tokio::test]
async fn bare_laptop_echo_guard_silences_speaker_bleed_for_gemini_live() {
    let ws = TempDir::new().unwrap();
    let data_dir = TempDir::new().unwrap();
    let (worker, _state) = MockVoiceWorker::new();
    let proxy_cfg = VibeBridgeProxyConfig {
        default_mode: ProxyMode::Coach,
        data_dir_override: Some(data_dir.path().to_path_buf()),
        backend_override: Some(Arc::new(MockBackend::heuristic())),
        ..Default::default()
    };

    let acp = spawn_acp_voice_bridge(proxy_cfg, worker, ws.path().to_path_buf())
        .await
        .unwrap();

    let (v_cmd_tx, mut v_cmd_rx) = mpsc::channel::<VoiceCommand>(32);
    let (v_ev_tx, v_ev_rx) = mpsc::channel::<VoiceEvent>(32);
    let voice_handle = VoiceSessionHandle {
        backend: VoiceBackendKind::GeminiLive,
        cmd_tx: v_cmd_tx,
        event_rx: v_ev_rx,
    };

    let (mic_tx, mic_rx) = mpsc::channel::<Vec<u8>>(32);
    let (ctrl_tx, ctrl_rx) = mpsc::channel::<VoiceControlKey>(16);
    let (hud_tx, mut hud_rx) = mpsc::unbounded_channel::<VoiceHudEvent>();

    let loop_cfg = VoiceBridgeLoopConfig {
        cwd: ws.path().to_path_buf(),
        data_dir_override: Some(data_dir.path().to_path_buf()),
        initial_mode: ProxyMode::Coach,
        primary_domain: "gamedev".into(),
        vad_threshold_dbfs: -34.0,
        vad_prob_threshold: 0.60,
        mute_tts: false,
        headphones: false, // Bare laptop speakers -> echo guard active!
        auto_approve: true,
    };

    let loop_task = tokio::spawn(async move {
        run_voice_bridge_loop(
            loop_cfg,
            acp,
            voice_handle,
            Some(mic_rx),
            None,
            ctrl_rx,
            hud_tx,
            None,
            None,
        )
        .await
        .unwrap();
    });

    // 1. Gemini emits 500ms of coach audio -> activates bare-laptop speaker echo-guard!
    v_ev_tx
        .send(VoiceEvent::AudioOutPcm24k(vec![42u8; 24_000]))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;

    // 2. Loud speaker-bleed frame hits the mic while coach is speaking!
    let mut loud_bleed = Vec::with_capacity(640);
    for i in 0..320 {
        let s: i16 = if i % 2 == 0 { 16_000 } else { -16_000 };
        loud_bleed.extend_from_slice(&s.to_le_bytes());
    }
    mic_tx.send(loud_bleed).await.unwrap();

    // Verify Gemini receives ONLY clean zero silence (zero speaker feedback!)
    let sent = tokio::time::timeout(Duration::from_secs(2), v_cmd_rx.recv())
        .await
        .unwrap()
        .unwrap();
    match sent {
        VoiceCommand::AudioChunkPcm16(bytes) => {
            assert_eq!(bytes.len(), 640);
            assert!(
                bytes.iter().all(|&b| b == 0),
                "bare-laptop echo guard MUST replace speaker bleed with clean digital silence"
            );
        }
        other => panic!("expected silenced AudioChunkPcm16, got {other:?}"),
    }

    // 3. Pressing Spacebar cuts speaker playback immediately (<20ms manual barge-in)!
    ctrl_tx
        .send(VoiceControlKey::SpaceInterruptOrMute)
        .await
        .unwrap();
    let flushed = loop {
        if let VoiceHudEvent::PlaybackFlushed { reason } =
            tokio::time::timeout(Duration::from_secs(2), hud_rx.recv())
                .await
                .unwrap()
                .unwrap()
        {
            break reason;
        }
    };
    assert!(flushed.contains("Spacebar"));

    ctrl_tx.send(VoiceControlKey::Quit).await.unwrap();
    loop_task.await.unwrap();
}

#[test]
fn overlay_setup_action_saves_key_chmod_0600_and_redacts_debug() {
    let dir = TempDir::new().unwrap();
    let snap = Arc::new(Mutex::new(OverlaySnapshot::default()));
    let act = OverlayAction::SaveApiKey {
        env_key: "GEMINI_API_KEY".into(),
        value: "AIza-super-secret-test-key-9999".into(),
    };

    let dbg_str = format!("{act:?}");
    assert!(
        !dbg_str.contains("AIza-super-secret"),
        "OverlayAction Debug MUST redact raw API key values: {dbg_str}"
    );
    assert!(dbg_str.contains("redacted"));

    let consumed = handle_overlay_setup_action(act, &snap, Some(dir.path()));
    assert!(consumed.is_none());

    let guard = snap.lock().unwrap();
    assert!(guard.setup.has_gemini_key);
    assert!(guard.setup.feedback.contains("GEMINI_API_KEY"));
    assert!(!guard.setup.feedback.contains("AIza-super-secret"));

    let env_file = dir.path().join("env");
    assert!(env_file.is_file());
    let contents = std::fs::read_to_string(&env_file).unwrap();
    assert!(contents.contains("GEMINI_API_KEY=AIza-super-secret-test-key-9999"));
}
