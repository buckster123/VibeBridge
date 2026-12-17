//! End-to-end in-process ACP v1 wire tests driving `ConductorImpl` + `VibeBridgeProxy` + a mock `Agent.v1()`.

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    AgentCapabilities, AvailableCommand, AvailableCommandsUpdate, CancelNotification,
    ClientCapabilities, ClientSessionCapabilities, ContentBlock, ContentChunk, InitializeRequest,
    InitializeResponse, NewSessionRequest, NewSessionResponse, NoticeCapabilities, PromptRequest,
    PromptResponse, SessionConfigId, SessionConfigOption, SessionConfigOptionValue,
    SessionConfigSelectOption, SessionId, SessionNotification, SessionUpdate,
    SetSessionConfigOptionRequest, SetSessionConfigOptionResponse, StopReason, TextContent,
    ToolCall, ToolCallId, ToolCallLocation, ToolCallUpdate, ToolCallUpdateFields,
};
use agent_client_protocol::{Agent, ByteStreams, Client, ConnectTo};
use agent_client_protocol_conductor::{ConductorImpl, ProxiesAndAgent};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::duplex;
use tokio::sync::Notify;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
use vibebridge_cli::proxy::{ProxyInspector, VibeBridgeProxy, VibeBridgeProxyConfig};
use vibebridge_core::config::ProxyMode;
use vibebridge_core::session::VIBEBRIDGE_MODE_CONFIG_ID;
use vibebridge_core::transpiler::{CleanWorkOrder, MockBackend, TranspileDecision};

#[derive(Debug, Default)]
struct MockAgentState {
    session_counter: usize,
    received_prompts: Vec<(String, String)>,
    received_config_ids: Vec<String>,
    received_cancels: Vec<SessionId>,
    emit_tool_locations: bool,
    block_prompt_until_cancel: bool,
    reject_second_session: bool,
    side_session_reply_json: Option<String>,
    corrupt_file_on_prompt: Option<(PathBuf, String)>,
    cancel_notify: Arc<Notify>,
    prompt_started: Arc<Notify>,
}

#[derive(Clone)]
struct MockAgent {
    state: Arc<Mutex<MockAgentState>>,
}

impl MockAgent {
    fn new() -> (Self, Arc<Mutex<MockAgentState>>) {
        let state = Arc::new(Mutex::new(MockAgentState::default()));
        (
            Self {
                state: Arc::clone(&state),
            },
            state,
        )
    }
}

fn worker_model_option(current: &str) -> SessionConfigOption {
    SessionConfigOption::select(
        SessionConfigId::new("model"),
        "Model",
        current.to_string(),
        vec![
            SessionConfigSelectOption::new("fast", "Fast"),
            SessionConfigSelectOption::new("pro", "Pro"),
        ],
    )
}

impl ConnectTo<Client> for MockAgent {
    async fn connect_to(
        self,
        client: impl ConnectTo<Agent>,
    ) -> Result<(), agent_client_protocol::Error> {
        let s_new = Arc::clone(&self.state);
        let s_cfg = Arc::clone(&self.state);
        let s_prompt = Arc::clone(&self.state);
        let s_cancel = Arc::clone(&self.state);

        Agent
            .v1()
            .name("mock-worker")
            .on_receive_request(
                async move |_req: InitializeRequest, responder, _cx| {
                    let resp = InitializeResponse::new(ProtocolVersion::V1)
                        .agent_capabilities(AgentCapabilities::new());
                    responder.respond(resp)
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_req: NewSessionRequest, responder, cx| {
                    let (n, reject_second) = {
                        let mut st = s_new.lock().unwrap();
                        st.session_counter += 1;
                        (st.session_counter, st.reject_second_session)
                    };
                    if n > 1 && reject_second {
                        return responder.respond_with_error(
                            agent_client_protocol::Error::invalid_request()
                                .data("single-session harness"),
                        );
                    }
                    let sid = SessionId::new(format!("sess-{n}"));
                    let resp = NewSessionResponse::new(sid.clone())
                        .config_options(vec![worker_model_option("fast")]);
                    responder.respond(resp)?;
                    cx.send_notification(SessionNotification::new(
                        sid,
                        SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(vec![
                            AvailableCommand::new("plan", "Worker native plan command"),
                        ])),
                    ))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |req: SetSessionConfigOptionRequest, responder, _cx| {
                    s_cfg
                        .lock()
                        .unwrap()
                        .received_config_ids
                        .push(req.config_id.0.to_string());
                    let next_val = match req.value {
                        SessionConfigOptionValue::ValueId { value } => value.0.to_string(),
                        _ => "fast".to_string(),
                    };
                    responder.respond(SetSessionConfigOptionResponse::new(vec![
                        worker_model_option(&next_val),
                    ]))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |req: PromptRequest, responder, cx| {
                    let text = req
                        .prompt
                        .iter()
                        .filter_map(|b| match b {
                            ContentBlock::Text(t) => Some(t.text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n");

                    let sid_str = req.session_id.0.to_string();
                    let (
                        emit_tools,
                        should_block,
                        side_reply,
                        corrupt_file,
                        cancel_notify,
                        prompt_started,
                    ) = {
                        let mut st = s_prompt.lock().unwrap();
                        st.received_prompts.push((sid_str.clone(), text.clone()));
                        (
                            st.emit_tool_locations,
                            st.block_prompt_until_cancel,
                            st.side_session_reply_json.clone(),
                            st.corrupt_file_on_prompt.clone(),
                            Arc::clone(&st.cancel_notify),
                            Arc::clone(&st.prompt_started),
                        )
                    };

                    // If this prompt targets the hidden Lane 1a side-session (`sess-2`),
                    // emit a decoy thought chunk + the scripted TranspileDecision JSON.
                    if sid_str != "sess-1"
                        && let Some(json_reply) = side_reply
                    {
                        cx.send_notification(SessionNotification::new(
                            req.session_id.clone(),
                            SessionUpdate::AgentThoughtChunk(ContentChunk::new(
                                ContentBlock::Text(TextContent::new(
                                    "SECRET_SIDE_SESSION_THOUGHT_MUST_NOT_LEAK",
                                )),
                            )),
                        ))?;
                        cx.send_notification(SessionNotification::new(
                            req.session_id,
                            SessionUpdate::AgentMessageChunk(ContentChunk::new(
                                ContentBlock::Text(TextContent::new(json_reply)),
                            )),
                        ))?;
                        return responder.respond(PromptResponse::new(StopReason::EndTurn));
                    }

                    if let Some((path, bad_contents)) = corrupt_file {
                        let _ = std::fs::write(path, bad_contents);
                    }

                    if emit_tools {
                        let tc = ToolCall::new(ToolCallId::new("tc-1"), "Edit movement").locations(
                            vec![
                                ToolCallLocation::new("/workspace/proj/src/movement.rs"),
                                ToolCallLocation::new("/workspace/proj/src/physics.rs"),
                            ],
                        );
                        cx.send_notification(SessionNotification::new(
                            req.session_id.clone(),
                            SessionUpdate::ToolCall(tc),
                        ))?;
                        let tcu = ToolCallUpdate::new(
                            ToolCallId::new("tc-1"),
                            ToolCallUpdateFields::new().locations(vec![
                                ToolCallLocation::new("/workspace/proj/src/camera.rs"),
                                ToolCallLocation::new("/workspace/proj/src/vfx.rs"),
                            ]),
                        );
                        cx.send_notification(SessionNotification::new(
                            req.session_id.clone(),
                            SessionUpdate::ToolCallUpdate(tcu),
                        ))?;
                    }

                    if should_block {
                        prompt_started.notify_waiters();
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
                            TextContent::new(format!("worker-echo:{text}")),
                        ))),
                    ))?;
                    responder.respond(PromptResponse::new(StopReason::EndTurn))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_notification(
                async move |notif: CancelNotification, _cx| {
                    let notify = {
                        let mut st = s_cancel.lock().unwrap();
                        st.received_cancels.push(notif.session_id);
                        Arc::clone(&st.cancel_notify)
                    };
                    notify.notify_waiters();
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .connect_to(client)
            .await
    }
}

struct TestHarness {
    conductor_task: tokio::task::JoinHandle<()>,
    inspector: ProxyInspector,
    agent_state: Arc<Mutex<MockAgentState>>,
    updates: Arc<Mutex<Vec<SessionUpdate>>>,
    _data_dir_guard: Option<tempfile::TempDir>,
}

fn heuristic_config() -> VibeBridgeProxyConfig {
    VibeBridgeProxyConfig {
        backend_override: Some(Arc::new(MockBackend::heuristic())),
        ..Default::default()
    }
}

async fn spawn_chain(
    mut config: VibeBridgeProxyConfig,
) -> (
    TestHarness,
    ByteStreams<
        tokio_util::compat::Compat<tokio::io::WriteHalf<tokio::io::DuplexStream>>,
        tokio_util::compat::Compat<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
    >,
) {
    let data_dir_guard = if config.data_dir_override.is_none() {
        let dir = tempfile::TempDir::new().unwrap();
        config.data_dir_override = Some(dir.path().to_path_buf());
        Some(dir)
    } else {
        None
    };

    let (mock_agent, agent_state) = MockAgent::new();
    let proxy = VibeBridgeProxy::new(config);
    let inspector = proxy.inspector();

    let (client_io, conductor_io) = duplex(65_536);
    let (client_read, client_write) = tokio::io::split(client_io);
    let (cond_read, cond_write) = tokio::io::split(conductor_io);

    let conductor_task = tokio::spawn(async move {
        let _ = ConductorImpl::new_agent(
            "vibebridge-test".to_string(),
            ProxiesAndAgent::new(mock_agent).proxy(proxy),
        )
        .run(ByteStreams::new(
            cond_write.compat_write(),
            cond_read.compat(),
        ))
        .await;
    });

    let harness = TestHarness {
        conductor_task,
        inspector,
        agent_state,
        updates: Arc::new(Mutex::new(Vec::new())),
        _data_dir_guard: data_dir_guard,
    };
    let client_stream = ByteStreams::new(client_write.compat_write(), client_read.compat());
    (harness, client_stream)
}

#[tokio::test]
async fn notices_capable_client_gets_notice_merged_options_and_commands() {
    let (harness, client_stream) = spawn_chain(heuristic_config()).await;
    let updates = Arc::clone(&harness.updates);
    let inspector = harness.inspector.clone();
    let agent_state = Arc::clone(&harness.agent_state);

    tokio::time::timeout(Duration::from_secs(10), async move {
        Client
            .v1()
            .name("test-client")
            .on_receive_notification(
                {
                    let updates = Arc::clone(&updates);
                    async move |notif: SessionNotification, _cx| {
                        updates.lock().unwrap().push(notif.update);
                        Ok(())
                    }
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .connect_with(client_stream, async move |cx| {
                let caps = ClientCapabilities::new()
                    .session(ClientSessionCapabilities::new().notices(NoticeCapabilities::new()));
                cx.send_request(
                    InitializeRequest::new(ProtocolVersion::V1).client_capabilities(caps),
                )
                .block_task()
                .await?;
                assert!(inspector.supports_notices());

                let new_resp = cx
                    .send_request(NewSessionRequest::new(PathBuf::from("/workspace/proj")))
                    .block_task()
                    .await?;
                let sid = new_resp.session_id.clone();

                let opt_ids: Vec<String> = new_resp
                    .config_options
                    .unwrap_or_default()
                    .into_iter()
                    .map(|o| o.id.0.to_string())
                    .collect();
                assert!(opt_ids.contains(&"model".to_string()), "{opt_ids:?}");
                assert!(
                    opt_ids.contains(&VIBEBRIDGE_MODE_CONFIG_ID.to_string()),
                    "{opt_ids:?}"
                );

                // Toggle vibebridge.mode locally -> worker must NOT see it, and `model` stays intact.
                let set_vb = cx
                    .send_request(SetSessionConfigOptionRequest::new(
                        sid.clone(),
                        SessionConfigId::new(VIBEBRIDGE_MODE_CONFIG_ID),
                        "ghost",
                    ))
                    .block_task()
                    .await?;
                let set_vb_ids: Vec<String> = set_vb
                    .config_options
                    .iter()
                    .map(|o| o.id.0.to_string())
                    .collect();
                assert!(set_vb_ids.contains(&"model".to_string()));
                assert!(set_vb_ids.contains(&VIBEBRIDGE_MODE_CONFIG_ID.to_string()));
                assert_eq!(inspector.session(&sid).unwrap().mode, ProxyMode::Ghost);
                assert!(agent_state.lock().unwrap().received_config_ids.is_empty());

                // Change worker's `model` option -> worker sees it AND `vibebridge.mode` survives!
                let set_model = cx
                    .send_request(SetSessionConfigOptionRequest::new(
                        sid.clone(),
                        SessionConfigId::new("model"),
                        "pro",
                    ))
                    .block_task()
                    .await?;
                let set_model_ids: Vec<String> = set_model
                    .config_options
                    .iter()
                    .map(|o| o.id.0.to_string())
                    .collect();
                assert!(set_model_ids.contains(&"model".to_string()));
                assert!(set_model_ids.contains(&VIBEBRIDGE_MODE_CONFIG_ID.to_string()));
                assert_eq!(
                    agent_state.lock().unwrap().received_config_ids,
                    vec!["model"]
                );

                // Send a prompt -> transpiles into CleanWorkOrder Markdown and emits Notice!
                let prompt_resp = cx
                    .send_request(PromptRequest::new(
                        sid.clone(),
                        vec![ContentBlock::Text(TextContent::new("hello world"))],
                    ))
                    .block_task()
                    .await?;
                assert_eq!(prompt_resp.stop_reason, StopReason::EndTurn);

                let captured = updates.lock().unwrap().clone();
                assert!(
                    captured
                        .iter()
                        .any(|u| matches!(u, SessionUpdate::Notice(_))),
                    "expected Notice update for notices-capable client, got: {captured:?}"
                );
                assert!(
                    !captured
                        .iter()
                        .any(|u| matches!(u, SessionUpdate::AgentThoughtChunk(_))),
                    "should not fall back to AgentThoughtChunk when notices are supported"
                );
                assert!(captured.iter().any(|u| match u {
                    SessionUpdate::AvailableCommandsUpdate(c) => {
                        let names: Vec<&str> = c
                            .available_commands
                            .iter()
                            .map(|x| x.name.as_str())
                            .collect();
                        names.contains(&"plan")
                            && names.contains(&"direct")
                            && names.contains(&"peek")
                    }
                    _ => false,
                }));

                let worker_prompts = agent_state.lock().unwrap().received_prompts.clone();
                assert_eq!(worker_prompts.len(), 1);
                assert!(worker_prompts[0].1.contains("## Objective"));
                assert!(worker_prompts[0].1.contains("## Technical Specification"));
                Ok(())
            })
            .await
            .expect("client connection succeeded");
    })
    .await
    .expect("test timed out");

    harness.conductor_task.abort();
}

#[tokio::test]
async fn client_without_notices_uses_thought_chunk_and_handles_local_slash_commands() {
    let (harness, client_stream) = spawn_chain(heuristic_config()).await;
    let updates = Arc::clone(&harness.updates);
    let inspector = harness.inspector.clone();
    let agent_state = Arc::clone(&harness.agent_state);

    tokio::time::timeout(Duration::from_secs(10), async move {
        Client
            .v1()
            .name("legacy-client")
            .on_receive_notification(
                {
                    let updates = Arc::clone(&updates);
                    async move |notif: SessionNotification, _cx| {
                        updates.lock().unwrap().push(notif.update);
                        Ok(())
                    }
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .connect_with(client_stream, async move |cx| {
                cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await?;
                assert!(!inspector.supports_notices());

                let sid = cx
                    .send_request(NewSessionRequest::new(PathBuf::from("/workspace/proj")))
                    .block_task()
                    .await?
                    .session_id;

                for cmd in [
                    "/peek",
                    "/ghost",
                    "/coach",
                    "/undo",
                    "/pack promote foo = bar",
                ] {
                    let resp = cx
                        .send_request(PromptRequest::new(
                            sid.clone(),
                            vec![ContentBlock::Text(TextContent::new(cmd))],
                        ))
                        .block_task()
                        .await?;
                    assert_eq!(resp.stop_reason, StopReason::EndTurn);
                }
                assert!(agent_state.lock().unwrap().received_prompts.is_empty());

                // One-shot `/direct <text>` strips the prefix and forwards directly untouched.
                let resp = cx
                    .send_request(PromptRequest::new(
                        sid.clone(),
                        vec![ContentBlock::Text(TextContent::new(
                            "/direct fix borrow error",
                        ))],
                    ))
                    .block_task()
                    .await?;
                assert_eq!(resp.stop_reason, StopReason::EndTurn);
                assert_eq!(
                    agent_state.lock().unwrap().received_prompts,
                    vec![("sess-1".to_string(), "fix borrow error".to_string())]
                );

                // Regular prompt in Coach mode falls back to AgentThoughtChunk (zero Notices).
                let resp = cx
                    .send_request(PromptRequest::new(
                        sid.clone(),
                        vec![ContentBlock::Text(TextContent::new(
                            "make jumps less unfair",
                        ))],
                    ))
                    .block_task()
                    .await?;
                assert_eq!(resp.stop_reason, StopReason::EndTurn);

                let captured = updates.lock().unwrap().clone();
                assert!(
                    !captured
                        .iter()
                        .any(|u| matches!(u, SessionUpdate::Notice(_))),
                    "must NEVER send Notice when client did not advertise session.notices"
                );
                assert!(
                    captured
                        .iter()
                        .any(|u| matches!(u, SessionUpdate::AgentThoughtChunk(_))),
                    "expected AgentThoughtChunk fallback"
                );
                Ok(())
            })
            .await
            .expect("client connection succeeded");
    })
    .await
    .expect("test timed out");

    harness.conductor_task.abort();
}

#[tokio::test]
async fn direct_mode_still_tracks_breadcrumbs_and_cancel_stashes_aborted_turn() {
    let (harness, client_stream) = spawn_chain(VibeBridgeProxyConfig {
        default_mode: ProxyMode::Direct,
        backend_override: Some(Arc::new(MockBackend::heuristic())),
        ..Default::default()
    })
    .await;
    let inspector = harness.inspector.clone();
    let agent_state = Arc::clone(&harness.agent_state);

    tokio::time::timeout(Duration::from_secs(10), async move {
        Client
            .v1()
            .name("breadcrumb-client")
            .connect_with(client_stream, async move |cx| {
                cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await?;
                let sid = cx
                    .send_request(NewSessionRequest::new(PathBuf::from("/workspace/proj")))
                    .block_task()
                    .await?
                    .session_id;

                agent_state.lock().unwrap().emit_tool_locations = true;
                cx.send_request(PromptRequest::new(
                    sid.clone(),
                    vec![ContentBlock::Text(TextContent::new("edit movement"))],
                ))
                .block_task()
                .await?;

                let snap = inspector.session(&sid).unwrap();
                assert_eq!(snap.mode, ProxyMode::Direct);
                assert_eq!(
                    snap.recent_files,
                    vec!["src/vfx.rs", "src/camera.rs", "src/physics.rs"]
                );

                // Flip to Coach mode and cancel a mid-flight prompt -> must stash AbortedTurn.
                cx.send_request(PromptRequest::new(
                    sid.clone(),
                    vec![ContentBlock::Text(TextContent::new("/coach"))],
                ))
                .block_task()
                .await?;

                let prompt_started = {
                    let mut st = agent_state.lock().unwrap();
                    st.emit_tool_locations = false;
                    st.block_prompt_until_cancel = true;
                    Arc::clone(&st.prompt_started)
                };

                let prompt_fut = cx
                    .send_request(PromptRequest::new(
                        sid.clone(),
                        vec![ContentBlock::Text(TextContent::new(
                            "less unfair ledge jumps",
                        ))],
                    ))
                    .block_task();

                let cancel_cx = cx.clone();
                let cancel_sid = sid.clone();
                let cancel_task = tokio::spawn(async move {
                    prompt_started.notified().await;
                    cancel_cx
                        .send_notification(CancelNotification::new(cancel_sid))
                        .expect("cancel notification sent");
                });

                let cancelled_resp = prompt_fut.await?;
                cancel_task.await.unwrap();
                assert_eq!(cancelled_resp.stop_reason, StopReason::Cancelled);

                let post_cancel = inspector.session(&sid).unwrap();
                let aborted = post_cancel
                    .aborted_turn
                    .expect("cancelled turn should be stashed for next-turn recovery");
                assert_eq!(aborted.raw_input, "less unfair ledge jumps");
                assert_eq!(agent_state.lock().unwrap().received_cancels, vec![sid]);
                Ok(())
            })
            .await
            .expect("client connection succeeded");
    })
    .await
    .expect("test timed out");

    harness.conductor_task.abort();
}

#[tokio::test]
async fn slash_undo_over_acp_restores_real_shadow_checkpoint_with_zero_worker_tokens() {
    let tmp = tempfile::TempDir::new().unwrap();
    let file = tmp.path().join("hero.rs");
    std::fs::write(&file, "const JUMP_MS: u32 = 120;\n").unwrap();

    let mgr = vibebridge_core::checkpoint::CheckpointManager::init(tmp.path()).unwrap();
    mgr.create_snapshot("before floaty jump tweak").unwrap();
    std::fs::write(&file, "const JUMP_MS: u32 = 9999; // garbanzo\n").unwrap();

    let (harness, client_stream) = spawn_chain(heuristic_config()).await;
    let agent_state = Arc::clone(&harness.agent_state);
    let cwd = tmp.path().to_path_buf();

    tokio::time::timeout(Duration::from_secs(10), async move {
        Client
            .v1()
            .name("undo-client")
            .connect_with(client_stream, async move |cx| {
                cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await?;
                let sid = cx
                    .send_request(NewSessionRequest::new(cwd))
                    .block_task()
                    .await?
                    .session_id;

                let resp = cx
                    .send_request(PromptRequest::new(
                        sid,
                        vec![ContentBlock::Text(TextContent::new("/undo"))],
                    ))
                    .block_task()
                    .await?;
                assert_eq!(resp.stop_reason, StopReason::EndTurn);
                assert!(agent_state.lock().unwrap().received_prompts.is_empty());
                Ok(())
            })
            .await
            .expect("client connection succeeded");
    })
    .await
    .expect("test timed out");

    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "const JUMP_MS: u32 = 120;\n"
    );
    harness.conductor_task.abort();
}

#[tokio::test]
async fn lane1a_acp_side_session_transpiles_without_leaking_notifications_and_populates_peek() {
    // Explicit `AcpSideSession` (Lane 1a zero-API-key default inside proxy!) with no override.
    let (harness, client_stream) = spawn_chain(VibeBridgeProxyConfig::default()).await;
    let updates = Arc::clone(&harness.updates);
    let inspector = harness.inspector.clone();
    let agent_state = Arc::clone(&harness.agent_state);

    let decision_json = serde_json::to_string(&TranspileDecision::Dispatch {
        live_mirror:
            "Translating \"wet noodle hits\" → 65ms impact freeze (devs call this **hitstop**)."
                .into(),
        take_safety_checkpoint: true,
        rollback_previous_turn: false,
        work_order: CleanWorkOrder {
            objective: "Add 65ms hitstop freeze and trauma shake on sword impact.".into(),
            target_files_or_modules: vec!["src/combat.rs".into()],
            technical_spec: vec!["Pause attacker/target animation timers for 65ms on hit.".into()],
            guardrails_and_constants: vec!["Expose HITSTOP_MS = 65 at top of module.".into()],
            verification_criteria: vec!["Impact visibly freezes for 65ms.".into()],
            terse_execution_only: false,
        },
        surfaced_vocab_term: Some("hitstop".into()),
        learned_slang: None,
    })
    .unwrap();
    agent_state.lock().unwrap().side_session_reply_json = Some(decision_json);

    tokio::time::timeout(Duration::from_secs(10), async move {
        Client
            .v1()
            .name("lane1a-client")
            .on_receive_notification(
                {
                    let updates = Arc::clone(&updates);
                    async move |notif: SessionNotification, _cx| {
                        updates.lock().unwrap().push(notif.update);
                        Ok(())
                    }
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .connect_with(client_stream, async move |cx| {
                let caps = ClientCapabilities::new()
                    .session(ClientSessionCapabilities::new().notices(NoticeCapabilities::new()));
                cx.send_request(
                    InitializeRequest::new(ProtocolVersion::V1).client_capabilities(caps),
                )
                .block_task()
                .await?;

                let sid = cx
                    .send_request(NewSessionRequest::new(PathBuf::from("/workspace/game")))
                    .block_task()
                    .await?
                    .session_id;

                let resp = cx
                    .send_request(PromptRequest::new(
                        sid.clone(),
                        vec![ContentBlock::Text(TextContent::new(
                            "hits feel like wet noodles",
                        ))],
                    ))
                    .block_task()
                    .await?;
                assert_eq!(resp.stop_reason, StopReason::EndTurn);

                // Side session was created and reused cleanly (`sess-2`), and last_work_order cached!
                let snap = inspector.session(&sid).unwrap();
                assert_eq!(
                    snap.side_session_id.as_ref().map(|s| s.0.as_ref()),
                    Some("sess-2")
                );
                assert!(snap.has_last_work_order);

                // Verify main worker `sess-1` received ONLY the transpiled Markdown CleanWorkOrder!
                let prompts = agent_state.lock().unwrap().received_prompts.clone();
                let main_prompts: Vec<&str> = prompts
                    .iter()
                    .filter(|(s, _)| s == "sess-1")
                    .map(|(_, p)| p.as_str())
                    .collect();
                assert_eq!(main_prompts.len(), 1);
                assert!(main_prompts[0].contains("## Objective\nAdd 65ms hitstop freeze"));
                assert!(!main_prompts[0].contains("wet noodles"));

                // Verify ZERO side-session thoughts or raw JSON leaked to the Client!
                let captured = updates.lock().unwrap().clone();
                for upd in &captured {
                    let serialized = serde_json::to_string(upd).unwrap();
                    assert!(
                        !serialized.contains("SECRET_SIDE_SESSION_THOUGHT_MUST_NOT_LEAK"),
                        "side-session notification leaked to Client: {serialized}"
                    );
                }
                assert!(captured.iter().any(|u| match u {
                    SessionUpdate::Notice(n) => n.title.contains("hitstop"),
                    _ => false,
                }));

                // `/peek` returns the cached CleanWorkOrder locally with zero worker prompts!
                let peek_resp = cx
                    .send_request(PromptRequest::new(
                        sid,
                        vec![ContentBlock::Text(TextContent::new("/peek"))],
                    ))
                    .block_task()
                    .await?;
                assert_eq!(peek_resp.stop_reason, StopReason::EndTurn);
                let main_count_after_peek = agent_state
                    .lock()
                    .unwrap()
                    .received_prompts
                    .iter()
                    .filter(|(s, _)| s == "sess-1")
                    .count();
                assert_eq!(main_count_after_peek, 1);
                Ok(())
            })
            .await
            .expect("client connection succeeded");
    })
    .await
    .expect("test timed out");

    harness.conductor_task.abort();
}

#[tokio::test]
async fn clarify_auto_checkpoint_and_rollback_only_work_end_to_end() {
    let tmp = tempfile::TempDir::new().unwrap();
    let hero_file = tmp.path().join("hero.rs");
    std::fs::write(&hero_file, "const DASH_SPEED: f32 = 10.0;\n").unwrap();

    let scripted = MockBackend::scripted([
        TranspileDecision::Clarify {
            kid_friendly_question: "Do you want a quick ground dash or a mid-air teleport?".into(),
            draft_intent_notes: "User asked for 'snappy dash'; need ground vs air clarification."
                .into(),
        },
        TranspileDecision::Dispatch {
            live_mirror: "Translating \"ground dash\" → burst ease-out dash with i-frames.".into(),
            // Even when frontline says false, boomer-proof Coach mode snapshots automatically!
            take_safety_checkpoint: false,
            rollback_previous_turn: false,
            work_order: CleanWorkOrder {
                objective: "Implement ground dash.".into(),
                target_files_or_modules: vec!["hero.rs".into()],
                technical_spec: vec!["Add burst ease-out velocity curve.".into()],
                guardrails_and_constants: vec![],
                verification_criteria: vec!["Dash feels snappy.".into()],
                terse_execution_only: false,
            },
            surfaced_vocab_term: Some("i-frames".into()),
            learned_slang: None,
        },
        TranspileDecision::RollbackOnly {
            user_confirmation_notice: "Garbanzo detected — rewinding your last turn!".into(),
        },
    ]);

    let (harness, client_stream) = spawn_chain(VibeBridgeProxyConfig {
        default_mode: ProxyMode::Coach,
        backend_override: Some(Arc::new(scripted)),
        ..Default::default()
    })
    .await;
    let inspector = harness.inspector.clone();
    let agent_state = Arc::clone(&harness.agent_state);
    // When worker runs Turn 2, simulate it writing garbanzo code into hero.rs!
    agent_state.lock().unwrap().corrupt_file_on_prompt = Some((
        hero_file.clone(),
        "const DASH_SPEED: f32 = 0.01; // garbanzo\n".into(),
    ));

    let cwd = tmp.path().to_path_buf();
    let hero_file_check = hero_file.clone();
    tokio::time::timeout(Duration::from_secs(10), async move {
        Client
            .v1()
            .name("boomer-proof-client")
            .connect_with(client_stream, async move |cx| {
                cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await?;
                let sid = cx
                    .send_request(NewSessionRequest::new(cwd))
                    .block_task()
                    .await?
                    .session_id;

                // Turn 1: Clarify -> zero worker prompts, scratchpad stores draft notes!
                cx.send_request(PromptRequest::new(
                    sid.clone(),
                    vec![ContentBlock::Text(TextContent::new(
                        "give me a snappy dash",
                    ))],
                ))
                .block_task()
                .await?;
                assert!(agent_state.lock().unwrap().received_prompts.is_empty());
                assert_eq!(inspector.session(&sid).unwrap().clarify_scratchpad_len, 1);

                // Turn 2: Dispatch -> boomer-proof Coach mode auto-snapshots hero.rs BEFORE worker corrupts it!
                cx.send_request(PromptRequest::new(
                    sid.clone(),
                    vec![ContentBlock::Text(TextContent::new("ground dash please"))],
                ))
                .block_task()
                .await?;
                assert_eq!(agent_state.lock().unwrap().received_prompts.len(), 1);
                assert_eq!(inspector.session(&sid).unwrap().clarify_scratchpad_len, 0);
                assert!(
                    std::fs::read_to_string(&hero_file_check)
                        .unwrap()
                        .contains("garbanzo")
                );

                // Turn 3: RollbackOnly -> restores hero.rs locally with ZERO worker tokens!
                cx.send_request(PromptRequest::new(
                    sid,
                    vec![ContentBlock::Text(TextContent::new("garbanzo, undo!"))],
                ))
                .block_task()
                .await?;
                assert_eq!(agent_state.lock().unwrap().received_prompts.len(), 1);
                Ok(())
            })
            .await
            .expect("client connection succeeded");
    })
    .await
    .expect("test timed out");

    assert_eq!(
        std::fs::read_to_string(&hero_file).unwrap(),
        "const DASH_SPEED: f32 = 10.0;\n"
    );
    harness.conductor_task.abort();
}

#[tokio::test]
async fn degraded_side_session_forwards_original_prompt_honestly() {
    let (harness, client_stream) = spawn_chain(VibeBridgeProxyConfig::default()).await;
    let updates = Arc::clone(&harness.updates);
    let agent_state = Arc::clone(&harness.agent_state);
    agent_state.lock().unwrap().reject_second_session = true;

    tokio::time::timeout(Duration::from_secs(10), async move {
        Client
            .v1()
            .name("degraded-client")
            .on_receive_notification(
                {
                    let updates = Arc::clone(&updates);
                    async move |notif: SessionNotification, _cx| {
                        updates.lock().unwrap().push(notif.update);
                        Ok(())
                    }
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .connect_with(client_stream, async move |cx| {
                let caps = ClientCapabilities::new()
                    .session(ClientSessionCapabilities::new().notices(NoticeCapabilities::new()));
                cx.send_request(
                    InitializeRequest::new(ProtocolVersion::V1).client_capabilities(caps),
                )
                .block_task()
                .await?;
                let sid = cx
                    .send_request(NewSessionRequest::new(PathBuf::from("/workspace/proj")))
                    .block_task()
                    .await?
                    .session_id;

                let resp = cx
                    .send_request(PromptRequest::new(
                        sid,
                        vec![ContentBlock::Text(TextContent::new(
                            "keep going even if side-session fails",
                        ))],
                    ))
                    .block_task()
                    .await?;
                assert_eq!(resp.stop_reason, StopReason::EndTurn);

                // Original raw prompt still reached the main worker cleanly!
                let prompts = agent_state.lock().unwrap().received_prompts.clone();
                assert_eq!(prompts.len(), 1);
                assert_eq!(prompts[0].1, "keep going even if side-session fails");

                // And the user received an honest degraded notice!
                let captured = updates.lock().unwrap().clone();
                assert!(captured.iter().any(|u| match u {
                    SessionUpdate::Notice(n) => n.title.contains("degraded"),
                    _ => false,
                }));
                Ok(())
            })
            .await
            .expect("client connection succeeded");
    })
    .await
    .expect("test timed out");

    harness.conductor_task.abort();
}

#[tokio::test]
async fn faded_scaffolding_ledger_and_pack_promote_work_end_to_end_over_acp() {
    let ws = tempfile::TempDir::new().unwrap();
    let data_dir = tempfile::TempDir::new().unwrap();
    std::fs::write(
        ws.path().join("Cargo.toml"),
        "[package]\nname = \"platformer\"\n[dependencies]\nbevy = \"0.15\"\n",
    )
    .unwrap();

    let (harness, client_stream) = spawn_chain(VibeBridgeProxyConfig {
        default_mode: ProxyMode::Coach,
        data_dir_override: Some(data_dir.path().to_path_buf()),
        backend_override: Some(Arc::new(MockBackend::heuristic())),
        ..Default::default()
    })
    .await;
    let agent_state = Arc::clone(&harness.agent_state);
    let cwd = ws.path().to_path_buf();
    let ledger_dir = data_dir.path().to_path_buf();

    tokio::time::timeout(Duration::from_secs(10), async move {
        Client
            .v1()
            .name("ledger-client")
            .connect_with(client_stream, async move |cx| {
                cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await?;
                let sid = cx
                    .send_request(NewSessionRequest::new(cwd.clone()))
                    .block_task()
                    .await?
                    .session_id;

                // Turn 1: raw sensory prompt -> heuristic teaches `coyote time` (Unseen -> Introduced).
                cx.send_request(PromptRequest::new(
                    sid.clone(),
                    vec![ContentBlock::Text(TextContent::new(
                        "make less unfair ledge jumps please",
                    ))],
                ))
                .block_task()
                .await?;

                let ledger =
                    vibebridge_core::ledger::Ledger::open_in_dir(Some(&ledger_dir)).unwrap();
                let after_t1 = ledger
                    .list_vocab()
                    .unwrap()
                    .into_iter()
                    .find(|r| r.term == "coyote time")
                    .expect("coyote time tracked");
                assert_eq!(
                    after_t1.stage,
                    vibebridge_core::ledger::VocabStage::Introduced
                );
                assert_eq!(after_t1.mirror_count, 1);

                // Turn 2: human naturally uses `coyote time` -> immediately graduates to Adopted!
                cx.send_request(PromptRequest::new(
                    sid.clone(),
                    vec![ContentBlock::Text(TextContent::new(
                        "bump coyote time to 150ms",
                    ))],
                ))
                .block_task()
                .await?;

                let after_t2 = ledger
                    .list_vocab()
                    .unwrap()
                    .into_iter()
                    .find(|r| r.term == "coyote time")
                    .expect("coyote time tracked");
                assert_eq!(after_t2.stage, vibebridge_core::ledger::VocabStage::Adopted);
                assert_eq!(after_t2.user_used_count, 1);

                let prompts_before_promote = agent_state.lock().unwrap().received_prompts.len();
                assert_eq!(prompts_before_promote, 2);

                // Turn 3: `/pack promote` persists into `.vibe/pack.toml` locally (0 worker tokens!).
                cx.send_request(PromptRequest::new(
                    sid,
                    vec![ContentBlock::Text(TextContent::new(
                        r#"/pack promote "big boom juice" = 65ms hitstop + trauma camera shake"#,
                    ))],
                ))
                .block_task()
                .await?;
                assert_eq!(
                    agent_state.lock().unwrap().received_prompts.len(),
                    prompts_before_promote
                );
                Ok(())
            })
            .await
            .expect("client connection succeeded");
    })
    .await
    .expect("test timed out");

    let repo_pack = vibebridge_core::packs::load_repo_pack(ws.path())
        .unwrap()
        .expect(".vibe/pack.toml should be created by /pack promote");
    assert_eq!(
        repo_pack
            .team_lingo
            .get("big boom juice")
            .map(String::as_str),
        Some("65ms hitstop + trauma camera shake")
    );
    harness.conductor_task.abort();
}
