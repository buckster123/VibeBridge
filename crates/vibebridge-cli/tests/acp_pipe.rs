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

#[derive(Debug, Default)]
struct MockAgentState {
    received_prompts: Vec<String>,
    received_config_ids: Vec<String>,
    received_cancels: Vec<SessionId>,
    emit_tool_locations: bool,
    block_prompt_until_cancel: bool,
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
                    let _ = &s_new;
                    let sid = SessionId::new("sess-1");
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

                    let (emit_tools, should_block, cancel_notify, prompt_started) = {
                        let mut st = s_prompt.lock().unwrap();
                        st.received_prompts.push(text.clone());
                        (
                            st.emit_tool_locations,
                            st.block_prompt_until_cancel,
                            Arc::clone(&st.cancel_notify),
                            Arc::clone(&st.prompt_started),
                        )
                    };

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
}

async fn spawn_chain(
    config: VibeBridgeProxyConfig,
) -> (
    TestHarness,
    ByteStreams<
        tokio_util::compat::Compat<tokio::io::WriteHalf<tokio::io::DuplexStream>>,
        tokio_util::compat::Compat<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
    >,
) {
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
    };
    let client_stream = ByteStreams::new(client_write.compat_write(), client_read.compat());
    (harness, client_stream)
}

#[tokio::test]
async fn notices_capable_client_gets_notice_merged_options_and_commands() {
    let (harness, client_stream) = spawn_chain(VibeBridgeProxyConfig::default()).await;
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

                // Both worker's `model` option and VibeBridge's `vibebridge.mode` must be present.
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

                // Send a normal prompt -> forwards cleanly and emits a Notice (since client supports notices).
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
                assert_eq!(
                    agent_state.lock().unwrap().received_prompts,
                    vec!["hello world"]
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
async fn client_without_notices_uses_thought_chunk_and_handles_local_slash_commands() {
    let (harness, client_stream) = spawn_chain(VibeBridgeProxyConfig::default()).await;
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
                // Default ClientCapabilities -> session.notices is None.
                cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await?;
                assert!(!inspector.supports_notices());

                let sid = cx
                    .send_request(NewSessionRequest::new(PathBuf::from("/workspace/proj")))
                    .block_task()
                    .await?
                    .session_id;

                // Local slash commands complete without ever reaching the mock worker.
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

                // One-shot `/direct <text>` strips the prefix and forwards directly.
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
                    vec!["fix borrow error"]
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

                // Enable tool-call emissions while in Direct mode.
                agent_state.lock().unwrap().emit_tool_locations = true;
                cx.send_request(PromptRequest::new(
                    sid.clone(),
                    vec![ContentBlock::Text(TextContent::new("edit movement"))],
                ))
                .block_task()
                .await?;

                // Passive 3-item reverse breadcrumbs must be populated even in Direct mode.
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

    // Capture a pre-turn shadow checkpoint in this plain (non-git) workspace.
    let mgr = vibebridge_core::checkpoint::CheckpointManager::init(tmp.path()).unwrap();
    mgr.create_snapshot("before floaty jump tweak").unwrap();
    std::fs::write(&file, "const JUMP_MS: u32 = 9999; // garbanzo\n").unwrap();

    let (harness, client_stream) = spawn_chain(VibeBridgeProxyConfig::default()).await;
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
                assert!(
                    agent_state.lock().unwrap().received_prompts.is_empty(),
                    "worker must receive zero tokens on /undo"
                );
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
