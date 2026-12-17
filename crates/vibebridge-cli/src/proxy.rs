//! Transparent ACP v1 proxy (`Proxy.v1()`), Lane 1a ACP side-session transpiler,
//! boomer-proof pre-dispatch checkpointing, and embedded conductor (`wrap`) runner.

use agent_client_protocol::v1::schema::{
    AvailableCommand, AvailableCommandsUpdate, CancelNotification, ConfigOptionUpdate,
    ContentBlock, ContentChunk, InitializeProxyRequest, InitializeResponse, LoadSessionRequest,
    NewSessionRequest, Notice, NoticeSeverity, PromptRequest, PromptResponse, ResumeSessionRequest,
    SessionConfigId, SessionConfigKind, SessionConfigOption, SessionConfigOptionCategory,
    SessionConfigOptionValue, SessionConfigSelectOption, SessionConfigSelectOptions, SessionId,
    SessionNotification, SessionUpdate, SetSessionConfigOptionRequest,
    SetSessionConfigOptionResponse, StopReason, TextContent,
};
use agent_client_protocol::{AcpAgent, Agent, Client, Conductor, ConnectTo, Proxy, Stdio};
use agent_client_protocol_conductor::{ConductorImpl, ProxiesAndAgent};
use anyhow::{Context, Result};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use vibebridge_core::checkpoint::CheckpointManager;
use vibebridge_core::config::{CheckpointPolicy, ProxyMode, TranspilerConfig};
use vibebridge_core::ledger::{Ledger, workspace_hash};
use vibebridge_core::packs::{
    DomainPack, MergedPack, load_builtin_packs, load_repo_pack, promote_slang_to_repo_pack,
    resolve_packs,
};
use vibebridge_core::radar::scan_workspace;
use vibebridge_core::session::{
    SessionCoreState, SlashCommandAction, TurnSnapshot, VIBEBRIDGE_MODE_CONFIG_ID,
    parse_slash_command,
};
use vibebridge_core::transpiler::{
    ActiveVocabItem, TranspileDecision, TranspileInput, TranspilerBackend, build_external_backend,
    build_harness_prompt, parse_decision_json, render_worker_markdown,
};

/// Configuration passed into `VibeBridgeProxy` from the CLI or tests.
#[derive(Clone)]
pub struct VibeBridgeProxyConfig {
    pub default_mode: ProxyMode,
    pub checkpoint_override: Option<CheckpointPolicy>,
    pub extra_packs: Vec<String>,
    pub transpiler: TranspilerConfig,
    /// Optional override for the local SQLite mastery ledger directory (defaults to XDG/env).
    pub data_dir_override: Option<PathBuf>,
    /// Optional injected backend (used by tests to drive scripted or heuristic `MockBackend`).
    pub backend_override: Option<Arc<dyn TranspilerBackend>>,
}

impl std::fmt::Debug for VibeBridgeProxyConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VibeBridgeProxyConfig")
            .field("default_mode", &self.default_mode)
            .field("checkpoint_override", &self.checkpoint_override)
            .field("extra_packs", &self.extra_packs)
            .field("transpiler", &self.transpiler)
            .field("data_dir_override", &self.data_dir_override)
            .field(
                "backend_override",
                &self.backend_override.as_ref().map(|b| b.name()),
            )
            .finish()
    }
}

impl Default for VibeBridgeProxyConfig {
    fn default() -> Self {
        Self {
            default_mode: ProxyMode::Coach,
            checkpoint_override: None,
            extra_packs: Vec::new(),
            transpiler: TranspilerConfig::default(),
            data_dir_override: None,
            backend_override: None,
        }
    }
}

/// Snapshot of runtime state exposed for deterministic integration test assertions.
#[derive(Debug, Clone)]
pub struct SessionInspection {
    pub mode: ProxyMode,
    pub recent_files: Vec<String>,
    pub aborted_turn: Option<TurnSnapshot>,
    pub in_flight_turn: Option<TurnSnapshot>,
    pub has_last_work_order: bool,
    pub clarify_scratchpad_len: usize,
    pub side_session_id: Option<SessionId>,
}

#[derive(Debug)]
struct SessionEntry {
    core: SessionCoreState,
    worker_config_options: Vec<SessionConfigOption>,
    worker_commands: Vec<AvailableCommand>,
    side_session_id: Option<SessionId>,
}

#[derive(Debug, Default)]
struct ProxyRuntime {
    supports_notices: bool,
    sessions: HashMap<SessionId, SessionEntry>,
    /// Buffers `AgentMessageChunk` text for hidden Lane 1a ACP side-sessions so ZERO
    /// side-session notifications ever leak to the user's editor UI.
    side_session_buffers: HashMap<SessionId, String>,
}

/// Shared handle allowing tests or observers to inspect proxy runtime state without breaking encapsulation.
#[derive(Debug, Clone, Default)]
pub struct ProxyInspector {
    runtime: Arc<Mutex<ProxyRuntime>>,
}

impl ProxyInspector {
    /// Returns whether the connected client advertised `session.notices`.
    #[must_use]
    pub fn supports_notices(&self) -> bool {
        self.runtime
            .lock()
            .expect("proxy runtime lock poisoned")
            .supports_notices
    }

    /// Returns a snapshot of tracked session state for `session_id`, if registered.
    #[must_use]
    pub fn session(&self, session_id: &SessionId) -> Option<SessionInspection> {
        let rt = self.runtime.lock().expect("proxy runtime lock poisoned");
        let entry = rt.sessions.get(session_id)?;
        Some(SessionInspection {
            mode: entry.core.mode,
            recent_files: entry
                .core
                .recent_files
                .items()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            aborted_turn: entry.core.aborted_turn.clone(),
            in_flight_turn: entry.core.in_flight_turn.clone(),
            has_last_work_order: entry.core.last_work_order.is_some(),
            clarify_scratchpad_len: entry.core.clarify_scratchpad.len(),
            side_session_id: entry.side_session_id.clone(),
        })
    }
}

/// Transparent VibeBridge ACP v1 proxy component usable both standalone (`vibebridge proxy`)
/// and embedded in-process inside `ConductorImpl` (`vibebridge wrap -- <agent-cmd>`).
#[derive(Clone)]
pub struct VibeBridgeProxy {
    config: Arc<VibeBridgeProxyConfig>,
    builtins: Arc<BTreeMap<String, DomainPack>>,
    runtime: Arc<Mutex<ProxyRuntime>>,
}

impl VibeBridgeProxy {
    /// Creates a new proxy component with the given configuration.
    #[must_use]
    pub fn new(config: VibeBridgeProxyConfig) -> Self {
        let builtins = load_builtin_packs().unwrap_or_else(|err| {
            tracing::error!(%err, "failed to load built-in VibeBridge packs");
            BTreeMap::new()
        });
        Self {
            config: Arc::new(config),
            builtins: Arc::new(builtins),
            runtime: Arc::new(Mutex::new(ProxyRuntime::default())),
        }
    }

    /// Returns a read-only inspector handle sharing the same runtime state.
    #[must_use]
    pub fn inspector(&self) -> ProxyInspector {
        ProxyInspector {
            runtime: Arc::clone(&self.runtime),
        }
    }
}

impl ConnectTo<Conductor> for VibeBridgeProxy {
    async fn connect_to(
        self,
        client: impl ConnectTo<Proxy>,
    ) -> Result<(), agent_client_protocol::Error> {
        let config = self.config;
        let builtins = self.builtins;
        let runtime = self.runtime;

        let rt_init = Arc::clone(&runtime);
        let rt_new = Arc::clone(&runtime);
        let cfg_new = Arc::clone(&config);
        let rt_load = Arc::clone(&runtime);
        let cfg_load = Arc::clone(&config);
        let rt_resume = Arc::clone(&runtime);
        let cfg_resume = Arc::clone(&config);
        let rt_set_cfg = Arc::clone(&runtime);
        let cfg_set_cfg = Arc::clone(&config);
        let rt_prompt = Arc::clone(&runtime);
        let cfg_prompt = Arc::clone(&config);
        let builtins_prompt = Arc::clone(&builtins);
        let rt_cancel = Arc::clone(&runtime);
        let rt_agent_notif = Arc::clone(&runtime);
        let cfg_agent_notif = Arc::clone(&config);

        Proxy
            .v1()
            .name("vibebridge")
            // 1. Capture client capabilities (`session.notices`) during `proxy/initialize`.
            .on_receive_request_from(
                Client,
                async move |req: InitializeProxyRequest, responder, cx| {
                    let supports_notices = req
                        .initialize
                        .client_capabilities
                        .session
                        .as_ref()
                        .is_some_and(|s| s.notices.is_some());
                    {
                        let mut rt = rt_init.lock().expect("proxy runtime lock poisoned");
                        rt.supports_notices = supports_notices;
                    }
                    tracing::info!(supports_notices, "initialized VibeBridge ACP proxy");

                    cx.prepare_request_to(Agent, req.initialize)
                        .on_receiving_result(async move |result| match result {
                            Ok(resp) => {
                                let resp: InitializeResponse = resp;
                                responder.respond(resp.into())
                            }
                            Err(err) => responder.respond_with_error(err),
                        })
                },
                agent_client_protocol::on_receive_request!(),
            )
            // 2a. `session/new`: register session, inject `vibebridge.mode`, advertise slash commands.
            .on_receive_request_from(
                Client,
                async move |req: NewSessionRequest, responder, cx| {
                    let cwd = req.cwd.clone();
                    let rt = Arc::clone(&rt_new);
                    let cfg = Arc::clone(&cfg_new);
                    let cx_out = cx.clone();

                    cx.prepare_request_to(Agent, req)
                        .forwarded_from(&responder)
                        .on_receiving_result(async move |result| match result {
                            Ok(mut resp) => {
                                let session_id = resp.session_id.clone();
                                let (merged_opts, merged_cmds) = register_session_options(
                                    &rt,
                                    &cfg,
                                    session_id.clone(),
                                    cwd,
                                    resp.config_options.take(),
                                );
                                resp.config_options = Some(merged_opts);
                                responder.respond(resp)?;
                                send_available_commands(&cx_out, session_id, merged_cmds)
                            }
                            Err(err) => responder.respond_with_error(err),
                        })
                },
                agent_client_protocol::on_receive_request!(),
            )
            // 2b. `session/load`: preserve `vibebridge.mode` and slash commands on loaded sessions.
            .on_receive_request_from(
                Client,
                async move |req: LoadSessionRequest, responder, cx| {
                    let session_id = req.session_id.clone();
                    let cwd = req.cwd.clone();
                    let rt = Arc::clone(&rt_load);
                    let cfg = Arc::clone(&cfg_load);
                    let cx_out = cx.clone();

                    cx.prepare_request_to(Agent, req)
                        .forwarded_from(&responder)
                        .on_receiving_result(async move |result| match result {
                            Ok(mut resp) => {
                                let (merged_opts, merged_cmds) = register_session_options(
                                    &rt,
                                    &cfg,
                                    session_id.clone(),
                                    cwd,
                                    resp.config_options.take(),
                                );
                                resp.config_options = Some(merged_opts);
                                responder.respond(resp)?;
                                send_available_commands(&cx_out, session_id, merged_cmds)
                            }
                            Err(err) => responder.respond_with_error(err),
                        })
                },
                agent_client_protocol::on_receive_request!(),
            )
            // 2c. `session/resume`: preserve `vibebridge.mode` and slash commands on resumed sessions.
            .on_receive_request_from(
                Client,
                async move |req: ResumeSessionRequest, responder, cx| {
                    let session_id = req.session_id.clone();
                    let cwd = req.cwd.clone();
                    let rt = Arc::clone(&rt_resume);
                    let cfg = Arc::clone(&cfg_resume);
                    let cx_out = cx.clone();

                    cx.prepare_request_to(Agent, req)
                        .forwarded_from(&responder)
                        .on_receiving_result(async move |result| match result {
                            Ok(mut resp) => {
                                let (merged_opts, merged_cmds) = register_session_options(
                                    &rt,
                                    &cfg,
                                    session_id.clone(),
                                    cwd,
                                    resp.config_options.take(),
                                );
                                resp.config_options = Some(merged_opts);
                                responder.respond(resp)?;
                                send_available_commands(&cx_out, session_id, merged_cmds)
                            }
                            Err(err) => responder.respond_with_error(err),
                        })
                },
                agent_client_protocol::on_receive_request!(),
            )
            // 3. `session/set_config_option`: handle `vibebridge.mode` locally; preserve it on worker updates.
            .on_receive_request_from(
                Client,
                async move |req: SetSessionConfigOptionRequest, responder, cx| {
                    if req.config_id.0.as_ref() == VIBEBRIDGE_MODE_CONFIG_ID {
                        let raw_val = match &req.value {
                            SessionConfigOptionValue::ValueId { value } => value.0.as_ref(),
                            _ => {
                                return responder.respond_with_error(
                                    agent_client_protocol::Error::invalid_params().data(
                                        "vibebridge.mode expects a string value (coach | ghost | direct)",
                                    ),
                                );
                            }
                        };

                        let new_mode = match ProxyMode::from_str(raw_val) {
                            Ok(m) => m,
                            Err(err) => {
                                return responder.respond_with_error(
                                    agent_client_protocol::Error::invalid_params()
                                        .data(err.to_string()),
                                );
                            }
                        };

                        let (merged_opts, supports_notices) = {
                            let mut rt = rt_set_cfg.lock().expect("proxy runtime lock poisoned");
                            let supports_notices = rt.supports_notices;
                            let entry = ensure_session_entry(
                                &mut rt.sessions,
                                &req.session_id,
                                &cfg_set_cfg,
                            );
                            entry.core.mode = new_mode;
                            let merged =
                                merge_config_options(&entry.worker_config_options, entry.core.mode);
                            (merged, supports_notices)
                        };

                        responder.respond(SetSessionConfigOptionResponse::new(merged_opts))?;
                        return emit_live_mirror(
                            &cx,
                            req.session_id,
                            supports_notices,
                            format!("VibeBridge mode set to {}", new_mode.label()),
                        );
                    }

                    let session_id = req.session_id.clone();
                    let rt = Arc::clone(&rt_set_cfg);
                    let cfg = Arc::clone(&cfg_set_cfg);
                    cx.prepare_request_to(Agent, req)
                        .forwarded_from(&responder)
                        .on_receiving_result(async move |result| match result {
                            Ok(mut resp) => {
                                let merged = {
                                    let mut guard = rt.lock().expect("proxy runtime lock poisoned");
                                    let entry =
                                        ensure_session_entry(&mut guard.sessions, &session_id, &cfg);
                                    entry.worker_config_options =
                                        strip_vibebridge_option(&resp.config_options);
                                    merge_config_options(
                                        &entry.worker_config_options,
                                        entry.core.mode,
                                    )
                                };
                                resp.config_options = merged;
                                responder.respond(resp)
                            }
                            Err(err) => responder.respond_with_error(err),
                        })
                },
                agent_client_protocol::on_receive_request!(),
            )
            // 4. `session/prompt`: slash commands, `/direct` bypass, 3-lane transpiler, Live Mirror,
            //    boomer-proof pre-dispatch checkpoints, Clarify, and RollbackOnly.
            .on_receive_request_from(
                Client,
                async move |mut req: PromptRequest, responder, cx| {
                    let raw_text = extract_prompt_text(&req.prompt);
                    let action = parse_slash_command(&raw_text);

                    match action {
                        SlashCommandAction::SetMode(new_mode) => {
                            let (merged_opts, supports_notices) = {
                                let mut rt = rt_prompt.lock().expect("proxy runtime lock poisoned");
                                let supports_notices = rt.supports_notices;
                                let entry = ensure_session_entry(
                                    &mut rt.sessions,
                                    &req.session_id,
                                    &cfg_prompt,
                                );
                                entry.core.mode = new_mode;
                                let merged = merge_config_options(
                                    &entry.worker_config_options,
                                    entry.core.mode,
                                );
                                (merged, supports_notices)
                            };
                            cx.send_notification_to(
                                Client,
                                SessionNotification::new(
                                    req.session_id.clone(),
                                    SessionUpdate::ConfigOptionUpdate(ConfigOptionUpdate::new(
                                        merged_opts,
                                    )),
                                ),
                            )?;
                            emit_live_mirror(
                                &cx,
                                req.session_id.clone(),
                                supports_notices,
                                format!("Switched VibeBridge mode → {}", new_mode.label()),
                            )?;
                            emit_agent_message(
                                &cx,
                                req.session_id,
                                format!("🪞 VibeBridge mode is now **{}**.", new_mode.label()),
                            )?;
                            return responder.respond(PromptResponse::new(StopReason::EndTurn));
                        }
                        SlashCommandAction::Peek => {
                            let msg = {
                                let mut rt = rt_prompt.lock().expect("proxy runtime lock poisoned");
                                let entry = ensure_session_entry(
                                    &mut rt.sessions,
                                    &req.session_id,
                                    &cfg_prompt,
                                );
                                match &entry.core.last_work_order {
                                    Some(order) => format!(
                                        "🪞 Last transpiled `CleanWorkOrder`:\n\n{}",
                                        render_worker_markdown(order)
                                    ),
                                    None => "🪞 No transpiled `CleanWorkOrder` recorded yet in this session.".to_string(),
                                }
                            };
                            emit_agent_message(&cx, req.session_id, msg)?;
                            return responder.respond(PromptResponse::new(StopReason::EndTurn));
                        }
                        SlashCommandAction::Undo => {
                            let cwd = {
                                let mut rt = rt_prompt.lock().expect("proxy runtime lock poisoned");
                                let entry = ensure_session_entry(
                                    &mut rt.sessions,
                                    &req.session_id,
                                    &cfg_prompt,
                                );
                                entry.core.aborted_turn = None;
                                entry.core.cwd.clone()
                            };
                            let msg = restore_checkpoint_message(&cwd, None);
                            emit_agent_message(&cx, req.session_id, msg)?;
                            return responder.respond(PromptResponse::new(StopReason::EndTurn));
                        }
                        SlashCommandAction::PackPromote {
                            phrase,
                            technical_spec,
                        } => {
                            let cwd = {
                                let mut rt = rt_prompt.lock().expect("proxy runtime lock poisoned");
                                ensure_session_entry(
                                    &mut rt.sessions,
                                    &req.session_id,
                                    &cfg_prompt,
                                )
                                .core
                                .cwd
                                .clone()
                            };
                            let msg = match promote_slang_to_repo_pack(&cwd, &phrase, &technical_spec)
                            {
                                Ok(pack_path) => {
                                    if let Ok(ledger) =
                                        Ledger::open_in_dir(cfg_prompt.data_dir_override.as_deref())
                                    {
                                        let ws = workspace_hash(&cwd);
                                        let _ = ledger.upsert_personal_slang(
                                            &phrase,
                                            &technical_spec,
                                            Some(&ws),
                                        );
                                    }
                                    format!(
                                        "🪞 Promoted \"{phrase}\" → \"{technical_spec}\" into `{}` (commit `.vibe/pack.toml` to share with co-devs!).",
                                        pack_path.display()
                                    )
                                }
                                Err(err) => {
                                    format!("🪞 Failed to promote slang into `.vibe/pack.toml`: {err}")
                                }
                            };
                            emit_agent_message(&cx, req.session_id, msg)?;
                            return responder.respond(PromptResponse::new(StopReason::EndTurn));
                        }
                        SlashCommandAction::PackUsage(usage) => {
                            emit_agent_message(&cx, req.session_id, format!("🪞 {usage}"))?;
                            return responder.respond(PromptResponse::new(StopReason::EndTurn));
                        }
                        SlashCommandAction::DirectOnce(stripped) => {
                            replace_prompt_text(&mut req.prompt, stripped);
                            return cx
                                .prepare_request_to(Agent, req)
                                .forwarded_from(&responder)
                                .forward_response_to(responder);
                        }
                        SlashCommandAction::NotACommand => {}
                    }

                    let mode = {
                        let mut rt = rt_prompt.lock().expect("proxy runtime lock poisoned");
                        ensure_session_entry(&mut rt.sessions, &req.session_id, &cfg_prompt)
                            .core
                            .mode
                    };

                    if mode == ProxyMode::Direct {
                        return cx
                            .prepare_request_to(Agent, req)
                            .forwarded_from(&responder)
                            .forward_response_to(responder);
                    }

                    // Spawn async transpilation + dispatch outside the dispatch loop so ACP traffic
                    // (including Lane 1a side-session responses/notifications) never deadlocks!
                    let rt_task = Arc::clone(&rt_prompt);
                    let cfg_task = Arc::clone(&cfg_prompt);
                    let builtins_task = Arc::clone(&builtins_prompt);
                    let cx_task = cx.clone();
                    cx.spawn(async move {
                        handle_transpiled_prompt(
                            req,
                            raw_text,
                            responder,
                            cx_task,
                            rt_task,
                            cfg_task,
                            builtins_task,
                        )
                        .await
                    })
                },
                agent_client_protocol::on_receive_request!(),
            )
            // 5. `session/cancel`: stash aborted turn context and forward cancel immediately.
            .on_receive_notification_from(
                Client,
                async move |notif: CancelNotification, cx| {
                    {
                        let mut rt = rt_cancel.lock().expect("proxy runtime lock poisoned");
                        if let Some(entry) = rt.sessions.get_mut(&notif.session_id)
                            && let Some(aborted) = entry.core.record_cancel()
                        {
                            tracing::info!(
                                session_id = %notif.session_id,
                                raw_input = %aborted.raw_input,
                                "stashed cancelled turn for next-turn recovery"
                            );
                        }
                    }
                    cx.send_notification_to(Agent, notif)
                },
                agent_client_protocol::on_receive_notification!(),
            )
            // 6. `session/update` from `Agent`: intercept hidden side-sessions (zero UI leak!),
            //    preserve synthetic options/commands, and harvest passive breadcrumbs.
            .on_receive_notification_from(
                Agent,
                async move |mut notif: SessionNotification, cx| {
                    {
                        let mut rt = rt_agent_notif.lock().expect("proxy runtime lock poisoned");
                        if let Some(buf) = rt.side_session_buffers.get_mut(&notif.session_id) {
                            if let SessionUpdate::AgentMessageChunk(ref chunk) = notif.update
                                && let ContentBlock::Text(ref t) = chunk.content
                            {
                                buf.push_str(&t.text);
                            }
                            // Swallow ALL notifications belonging to hidden transpiler side-sessions.
                            return Ok(());
                        }

                        let entry = ensure_session_entry(
                            &mut rt.sessions,
                            &notif.session_id,
                            &cfg_agent_notif,
                        );
                        match &mut notif.update {
                            SessionUpdate::ConfigOptionUpdate(cfg_update) => {
                                entry.worker_config_options =
                                    strip_vibebridge_option(&cfg_update.config_options);
                                cfg_update.config_options = merge_config_options(
                                    &entry.worker_config_options,
                                    entry.core.mode,
                                );
                            }
                            SessionUpdate::AvailableCommandsUpdate(cmd_update) => {
                                entry.worker_commands =
                                    strip_vibebridge_commands(&cmd_update.available_commands);
                                cmd_update.available_commands =
                                    merge_available_commands(&entry.worker_commands);
                            }
                            SessionUpdate::ToolCall(tc) => {
                                for loc in &tc.locations {
                                    entry.core.recent_files.record(&entry.core.cwd, &loc.path);
                                }
                            }
                            SessionUpdate::ToolCallUpdate(tcu) => {
                                if let Some(ref locs) = tcu.fields.locations {
                                    for loc in locs {
                                        entry.core.recent_files.record(&entry.core.cwd, &loc.path);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    cx.send_notification_to(Client, notif)
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .connect_to(client)
            .await
    }
}

/// Runs inside `cx.spawn` outside the ACP dispatch loop: executes 3-lane frontline transpilation,
/// applies Clarify / RollbackOnly / Dispatch + boomer-proof checkpoints, and relays to `Agent`.
async fn handle_transpiled_prompt(
    mut req: PromptRequest,
    raw_text: String,
    responder: agent_client_protocol::v1::Responder<PromptResponse>,
    cx: agent_client_protocol::v1::ConnectionTo<Conductor>,
    runtime: Arc<Mutex<ProxyRuntime>>,
    config: Arc<VibeBridgeProxyConfig>,
    builtins: Arc<BTreeMap<String, DomainPack>>,
) -> Result<(), agent_client_protocol::Error> {
    let session_id = req.session_id.clone();

    let (
        cwd,
        mode,
        checkpoint_policy,
        recent_files,
        clarify_scratchpad,
        aborted_turn,
        supports_notices,
    ) = {
        let mut rt = runtime.lock().expect("proxy runtime lock poisoned");
        let supports_notices = rt.supports_notices;
        let entry = ensure_session_entry(&mut rt.sessions, &session_id, &config);
        (
            entry.core.cwd.clone(),
            entry.core.mode,
            entry.core.effective_checkpoint_policy(),
            entry
                .core
                .recent_files
                .items()
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>(),
            entry.core.clarify_scratchpad.clone(),
            entry.core.aborted_turn.clone(),
            supports_notices,
        )
    };

    let ws_hash = workspace_hash(&cwd);
    let ledger = match Ledger::open_in_dir(config.data_dir_override.as_deref()) {
        Ok(l) => Some(l),
        Err(err) => {
            tracing::warn!(%err, "SQLite mastery ledger unavailable; continuing without local vocab persistence");
            None
        }
    };

    let personal_slang = ledger
        .as_ref()
        .and_then(|l| l.load_personal_slang(&ws_hash).ok())
        .unwrap_or_default();

    let (radar_xml, merged_pack) =
        build_workspace_context(&cwd, &builtins, &config.extra_packs, &personal_slang);
    let primary_domain = merged_pack
        .active_pack_names
        .first()
        .cloned()
        .unwrap_or_else(|| "general".to_string());

    // Pre-transpile vocabulary promotion: seed curriculum, graduate any term the user used naturally.
    let (active_vocab, adopted_vocab) = if let Some(ref l) = ledger {
        let _ = l.seed_curriculum(&primary_domain, &merged_pack.vocab_curriculum);
        if let Ok(graduated) = l.scan_and_promote_user_prompt(&raw_text)
            && !graduated.is_empty()
        {
            tracing::info!(
                ?graduated,
                "graduated vocabulary terms from natural user usage"
            );
        }
        l.build_vocab_context(&merged_pack).unwrap_or_else(|_| {
            (
                merged_pack
                    .vocab_curriculum
                    .iter()
                    .cloned()
                    .map(|entry| ActiveVocabItem {
                        entry,
                        stage: "unseen".to_string(),
                    })
                    .collect(),
                Vec::new(),
            )
        })
    } else {
        (
            merged_pack
                .vocab_curriculum
                .iter()
                .cloned()
                .map(|entry| ActiveVocabItem {
                    entry,
                    stage: "unseen".to_string(),
                })
                .collect(),
            Vec::new(),
        )
    };

    let input = TranspileInput {
        mode,
        user_prompt: raw_text.clone(),
        repo_radar_xml: radar_xml,
        merged_pack,
        active_vocab,
        adopted_vocab,
        recent_files,
        clarify_scratchpad,
        aborted_turn,
    };

    let decision_result =
        run_frontline_decision(&input, &session_id, &cwd, &cx, &runtime, &config).await;

    let decision = match decision_result {
        Ok(d) => d,
        Err(err) => {
            tracing::warn!(%err, "frontline transpiler degraded; forwarding raw prompt cleanly");
            let _ = emit_live_mirror(
                &cx,
                session_id.clone(),
                supports_notices,
                format!(
                    "Frontline transpiler degraded ({err}) — forwarding your prompt untouched."
                ),
            );
            return forward_to_worker_and_finish(
                req,
                raw_text,
                "degraded pass-through".to_string(),
                responder,
                cx,
                runtime,
            )
            .await;
        }
    };

    match decision {
        TranspileDecision::Clarify {
            kid_friendly_question,
            draft_intent_notes,
        } => {
            {
                let mut rt = runtime.lock().expect("proxy runtime lock poisoned");
                if let Some(entry) = rt.sessions.get_mut(&session_id) {
                    entry.core.clarify_scratchpad.push(draft_intent_notes);
                }
            }
            emit_agent_message(&cx, session_id, format!("🪞 {kid_friendly_question}"))?;
            responder.respond(PromptResponse::new(StopReason::EndTurn))
        }
        TranspileDecision::RollbackOnly {
            user_confirmation_notice,
        } => {
            {
                let mut rt = runtime.lock().expect("proxy runtime lock poisoned");
                if let Some(entry) = rt.sessions.get_mut(&session_id) {
                    entry.core.aborted_turn = None;
                    entry.core.clarify_scratchpad.clear();
                }
            }
            let msg = restore_checkpoint_message(&cwd, Some(&user_confirmation_notice));
            emit_agent_message(&cx, session_id, msg)?;
            responder.respond(PromptResponse::new(StopReason::EndTurn))
        }
        TranspileDecision::Dispatch {
            live_mirror,
            take_safety_checkpoint,
            rollback_previous_turn,
            work_order,
            surfaced_vocab_term,
            learned_slang,
        } => {
            if let Some(ref l) = ledger {
                if mode == ProxyMode::Coach
                    && let Some(ref term) = surfaced_vocab_term
                    && let Err(err) = l.record_surfaced_term(term, &primary_domain)
                {
                    tracing::warn!(%err, term, "failed to record surfaced vocabulary term");
                }
                if let Some(ref slang) = learned_slang
                    && let Err(err) = l.upsert_personal_slang(
                        &slang.phrase,
                        &slang.technical_spec,
                        Some(&ws_hash),
                    )
                {
                    tracing::warn!(%err, phrase = %slang.phrase, "failed to persist learned personal slang");
                }
            }
            if rollback_previous_turn {
                match CheckpointManager::init(&cwd).and_then(|m| m.restore_latest()) {
                    Ok(Some(meta)) => {
                        tracing::info!(id = %meta.id, "rewound previous turn before dispatching replacement");
                    }
                    Ok(None) => {
                        tracing::info!(
                            "rollback_previous_turn requested, but no prior checkpoint existed"
                        );
                    }
                    Err(err) => {
                        tracing::warn!(%err, "pre-dispatch rollback failed");
                    }
                }
            }

            if checkpoint_policy.should_snapshot(take_safety_checkpoint) {
                match CheckpointManager::init(&cwd).and_then(|m| m.create_snapshot(&live_mirror)) {
                    Ok(meta) => {
                        tracing::info!(id = %meta.id, "captured pre-dispatch shadow checkpoint");
                    }
                    Err(err) => {
                        tracing::debug!(%err, cwd = %cwd.display(), "skipped pre-dispatch shadow checkpoint");
                    }
                }
            }

            emit_live_mirror(
                &cx,
                session_id.clone(),
                supports_notices,
                live_mirror.clone(),
            )?;

            {
                let mut rt = runtime.lock().expect("proxy runtime lock poisoned");
                if let Some(entry) = rt.sessions.get_mut(&session_id) {
                    entry.core.last_work_order = Some(work_order.clone());
                    entry.core.clarify_scratchpad.clear();
                    entry.core.aborted_turn = None;
                }
            }

            let worker_md = render_worker_markdown(&work_order);
            replace_prompt_text(&mut req.prompt, worker_md);
            forward_to_worker_and_finish(req, raw_text, live_mirror, responder, cx, runtime).await
        }
    }
}

async fn forward_to_worker_and_finish(
    req: PromptRequest,
    raw_text: String,
    mirror_summary: String,
    responder: agent_client_protocol::v1::Responder<PromptResponse>,
    cx: agent_client_protocol::v1::ConnectionTo<Conductor>,
    runtime: Arc<Mutex<ProxyRuntime>>,
) -> Result<(), agent_client_protocol::Error> {
    let session_id = req.session_id.clone();
    {
        let mut rt = runtime.lock().expect("proxy runtime lock poisoned");
        if let Some(entry) = rt.sessions.get_mut(&session_id) {
            entry.core.begin_turn(raw_text, mirror_summary);
        }
    }

    let result = cx
        .prepare_request_to(Agent, req)
        .forwarded_from(&responder)
        .block_task()
        .await;

    {
        let mut rt = runtime.lock().expect("proxy runtime lock poisoned");
        if let Some(entry) = rt.sessions.get_mut(&session_id) {
            entry.core.finish_turn();
        }
    }

    match result {
        Ok(resp) => responder.respond(resp),
        Err(err) => responder.respond_with_error(err),
    }
}

async fn run_frontline_decision(
    input: &TranspileInput,
    main_session_id: &SessionId,
    cwd: &Path,
    cx: &agent_client_protocol::v1::ConnectionTo<Conductor>,
    runtime: &Arc<Mutex<ProxyRuntime>>,
    config: &VibeBridgeProxyConfig,
) -> Result<TranspileDecision> {
    if let Some(ref override_backend) = config.backend_override {
        return override_backend.transpile(input).await;
    }

    if let Some(external) = build_external_backend(&config.transpiler, true)? {
        return external.transpile(input).await;
    }

    // Lane 1a: Zero-API-key hidden ACP side-session on the connected downstream harness!
    run_acp_side_session_transpile(input, main_session_id, cwd, cx, runtime).await
}

async fn run_acp_side_session_transpile(
    input: &TranspileInput,
    main_session_id: &SessionId,
    cwd: &Path,
    cx: &agent_client_protocol::v1::ConnectionTo<Conductor>,
    runtime: &Arc<Mutex<ProxyRuntime>>,
) -> Result<TranspileDecision> {
    let existing_side = {
        let rt = runtime.lock().expect("proxy runtime lock poisoned");
        rt.sessions
            .get(main_session_id)
            .and_then(|e| e.side_session_id.clone())
    };

    let side_sid = match existing_side {
        Some(sid) => sid,
        None => {
            let new_resp = cx
                .send_request_to(Agent, NewSessionRequest::new(cwd.to_path_buf()))
                .block_task()
                .await
                .map_err(|err| anyhow::anyhow!("side-session `session/new` failed: {err}"))?;
            let sid = new_resp.session_id.clone();
            {
                let mut rt = runtime.lock().expect("proxy runtime lock poisoned");
                rt.side_session_buffers.insert(sid.clone(), String::new());
                if let Some(entry) = rt.sessions.get_mut(main_session_id) {
                    entry.side_session_id = Some(sid.clone());
                }
            }
            // If the harness exposes a `thought_level` selector with `low`/`none`, prefer low latency.
            if let Some(low_val) = find_fast_thought_level(new_resp.config_options.as_deref()) {
                let _ = cx
                    .send_request_to(
                        Agent,
                        SetSessionConfigOptionRequest::new(
                            sid.clone(),
                            SessionConfigId::new("thought_level"),
                            low_val.as_str(),
                        ),
                    )
                    .block_task()
                    .await;
            }
            sid
        }
    };

    {
        let mut rt = runtime.lock().expect("proxy runtime lock poisoned");
        rt.side_session_buffers
            .entry(side_sid.clone())
            .and_modify(String::clear)
            .or_default();
    }

    let prompt_text = build_harness_prompt(input);
    cx.send_request_to(
        Agent,
        PromptRequest::new(
            side_sid.clone(),
            vec![ContentBlock::Text(TextContent::new(prompt_text))],
        ),
    )
    .block_task()
    .await
    .map_err(|err| anyhow::anyhow!("side-session `session/prompt` failed: {err}"))?;

    let captured = {
        let mut rt = runtime.lock().expect("proxy runtime lock poisoned");
        rt.side_session_buffers
            .get_mut(&side_sid)
            .map(std::mem::take)
            .unwrap_or_default()
    };

    parse_decision_json(&captured)
}

fn find_fast_thought_level(options: Option<&[SessionConfigOption]>) -> Option<String> {
    let opts = options?;
    let opt = opts.iter().find(|o| o.id.0.as_ref() == "thought_level")?;
    let SessionConfigKind::Select(select) = &opt.kind else {
        return None;
    };
    let choices: Vec<&str> = match &select.options {
        SessionConfigSelectOptions::Ungrouped(items) => {
            items.iter().map(|i| i.value.0.as_ref()).collect()
        }
        SessionConfigSelectOptions::Grouped(groups) => groups
            .iter()
            .flat_map(|g| g.options.iter().map(|i| i.value.0.as_ref()))
            .collect(),
        _ => Vec::new(),
    };
    for preferred in ["low", "minimal", "none"] {
        if choices.contains(&preferred) {
            return Some(preferred.to_string());
        }
    }
    None
}

fn build_workspace_context(
    cwd: &Path,
    builtins: &BTreeMap<String, DomainPack>,
    extra_packs: &[String],
    personal_slang: &BTreeMap<String, String>,
) -> (String, MergedPack) {
    let (radar_xml, mut requested) = match scan_workspace(cwd) {
        Ok(radar) => (radar.render_xml(), radar.suggested_packs),
        Err(_) => (
            format!("<repo_radar>\nworkspace: {}\n</repo_radar>", cwd.display()),
            vec!["tools-backend".to_string()],
        ),
    };
    for pack in extra_packs {
        if !requested.contains(pack) {
            requested.push(pack.clone());
        }
    }

    let repo_pack = load_repo_pack(cwd).ok().flatten();
    let merged = resolve_packs(builtins, &requested, repo_pack.as_ref(), personal_slang)
        .unwrap_or_else(|err| {
            tracing::warn!(%err, "failed to resolve packs; falling back to defaults");
            MergedPack {
                active_pack_names: Vec::new(),
                behavior: Default::default(),
                stack_summary: None,
                guardrail_rules: Vec::new(),
                lingo: BTreeMap::new(),
                vocab_curriculum: Vec::new(),
            }
        });
    (radar_xml, merged)
}

fn restore_checkpoint_message(cwd: &Path, prefix: Option<&str>) -> String {
    let lead = prefix
        .map(|p| format!("🪞 {p} — "))
        .unwrap_or_else(|| "🪞 ".to_string());
    match CheckpointManager::init(cwd).and_then(|mgr| mgr.restore_latest()) {
        Ok(Some(meta)) => format!(
            "{lead}Restored shadow checkpoint `{}` (\"{}\"). Real git HEAD and staged hunks were untouched.",
            meta.id, meta.reason
        ),
        Ok(None) => format!(
            "{lead}No VibeBridge shadow checkpoints available to restore in this workspace."
        ),
        Err(err) => format!("{lead}Shadow checkpoint rollback failed: {err}"),
    }
}

/// Runs `vibebridge wrap -- <agent-cmd> [args...]` with an embedded in-process ACP conductor.
pub async fn run_wrap(config: VibeBridgeProxyConfig, agent_cmd: Vec<String>) -> Result<()> {
    let worker = AcpAgent::from_args(agent_cmd)
        .map_err(|err| anyhow::anyhow!("failed to parse downstream agent command: {err}"))?;
    let proxy = VibeBridgeProxy::new(config);
    ConductorImpl::new_agent(
        "vibebridge".to_string(),
        ProxiesAndAgent::new(worker).proxy(proxy),
    )
    .run(Stdio::new())
    .await
    .map_err(|err| anyhow::anyhow!("ACP conductor exited with error: {err}"))
    .context("vibebridge wrap failed")
}

/// Runs `vibebridge proxy` as a standalone composable `Proxy.v1()` component over stdio.
pub async fn run_proxy(config: VibeBridgeProxyConfig) -> Result<()> {
    let proxy = VibeBridgeProxy::new(config);
    proxy
        .connect_to(Stdio::new())
        .await
        .map_err(|err| anyhow::anyhow!("ACP proxy exited with error: {err}"))
        .context("vibebridge proxy failed")
}

fn ensure_session_entry<'a>(
    sessions: &'a mut HashMap<SessionId, SessionEntry>,
    session_id: &SessionId,
    config: &VibeBridgeProxyConfig,
) -> &'a mut SessionEntry {
    sessions
        .entry(session_id.clone())
        .or_insert_with(|| SessionEntry {
            core: SessionCoreState::new(
                PathBuf::from("."),
                config.default_mode,
                config.checkpoint_override,
            ),
            worker_config_options: Vec::new(),
            worker_commands: Vec::new(),
            side_session_id: None,
        })
}

fn register_session_options(
    runtime: &Arc<Mutex<ProxyRuntime>>,
    config: &VibeBridgeProxyConfig,
    session_id: SessionId,
    cwd: PathBuf,
    raw_options: Option<Vec<SessionConfigOption>>,
) -> (Vec<SessionConfigOption>, Vec<AvailableCommand>) {
    let worker_opts = raw_options
        .map(|opts| strip_vibebridge_option(&opts))
        .unwrap_or_default();
    let mut rt = runtime.lock().expect("proxy runtime lock poisoned");
    let entry = rt
        .sessions
        .entry(session_id)
        .or_insert_with(|| SessionEntry {
            core: SessionCoreState::new(
                cwd.clone(),
                config.default_mode,
                config.checkpoint_override,
            ),
            worker_config_options: Vec::new(),
            worker_commands: Vec::new(),
            side_session_id: None,
        });
    entry.core.cwd = cwd;
    entry.worker_config_options = worker_opts;
    let merged_opts = merge_config_options(&entry.worker_config_options, entry.core.mode);
    let merged_cmds = merge_available_commands(&entry.worker_commands);
    (merged_opts, merged_cmds)
}

fn vibebridge_mode_option(current: ProxyMode) -> SessionConfigOption {
    SessionConfigOption::select(
        SessionConfigId::new(VIBEBRIDGE_MODE_CONFIG_ID),
        "VibeBridge Mode",
        current.as_str(),
        vec![
            SessionConfigSelectOption::new(ProxyMode::Coach.as_str(), ProxyMode::Coach.label())
                .description(
                    "Transpile vibes into crisp specs with 1-line Live Mirror + vocab hints",
                ),
            SessionConfigSelectOption::new(ProxyMode::Ghost.as_str(), ProxyMode::Ghost.label())
                .description(
                    "Transpile silently with compact Live Mirror and zero teaching glosses",
                ),
            SessionConfigSelectOption::new(ProxyMode::Direct.as_str(), ProxyMode::Direct.label())
                .description(
                    "Pass prompts straight to the worker agent while keeping file breadcrumbs",
                ),
        ],
    )
    .description("Control how VibeBridge transpiles prompts and teaches vocabulary.")
    .category(SessionConfigOptionCategory::Other(
        "_vibebridge".to_string(),
    ))
}

fn strip_vibebridge_option(options: &[SessionConfigOption]) -> Vec<SessionConfigOption> {
    options
        .iter()
        .filter(|opt| opt.id.0.as_ref() != VIBEBRIDGE_MODE_CONFIG_ID)
        .cloned()
        .collect()
}

fn merge_config_options(
    worker_options: &[SessionConfigOption],
    mode: ProxyMode,
) -> Vec<SessionConfigOption> {
    let mut merged = strip_vibebridge_option(worker_options);
    merged.push(vibebridge_mode_option(mode));
    merged
}

const VIBEBRIDGE_COMMAND_NAMES: &[&str] = &["coach", "ghost", "direct", "peek", "undo", "pack"];

fn vibebridge_commands() -> Vec<AvailableCommand> {
    vec![
        AvailableCommand::new("coach", "Switch VibeBridge to Coach mode (Mirror + Learn)"),
        AvailableCommand::new(
            "ghost",
            "Switch VibeBridge to Ghost mode (Silent Transpile)",
        ),
        AvailableCommand::new(
            "direct",
            "Toggle Direct pass-through mode, or prefix a single prompt (`/direct <prompt>`)",
        ),
        AvailableCommand::new("peek", "Inspect the last transpiled CleanWorkOrder locally"),
        AvailableCommand::new("undo", "Restore the latest VibeBridge shadow checkpoint"),
        AvailableCommand::new(
            "pack",
            "Promote personal slang into `.vibe/pack.toml` (`/pack promote <phrase> = <spec>`)",
        ),
    ]
}

fn strip_vibebridge_commands(commands: &[AvailableCommand]) -> Vec<AvailableCommand> {
    commands
        .iter()
        .filter(|cmd| !VIBEBRIDGE_COMMAND_NAMES.contains(&cmd.name.as_str()))
        .cloned()
        .collect()
}

fn merge_available_commands(worker_commands: &[AvailableCommand]) -> Vec<AvailableCommand> {
    let mut seen = HashSet::new();
    let mut merged = Vec::with_capacity(worker_commands.len() + VIBEBRIDGE_COMMAND_NAMES.len());
    for cmd in worker_commands {
        if seen.insert(cmd.name.clone()) {
            merged.push(cmd.clone());
        }
    }
    for cmd in vibebridge_commands() {
        if seen.insert(cmd.name.clone()) {
            merged.push(cmd);
        }
    }
    merged
}

fn send_available_commands(
    cx: &agent_client_protocol::v1::ConnectionTo<Conductor>,
    session_id: SessionId,
    commands: Vec<AvailableCommand>,
) -> Result<(), agent_client_protocol::Error> {
    cx.send_notification_to(
        Client,
        SessionNotification::new(
            session_id,
            SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(commands)),
        ),
    )
}

fn emit_live_mirror(
    cx: &agent_client_protocol::v1::ConnectionTo<Conductor>,
    session_id: SessionId,
    supports_notices: bool,
    summary: String,
) -> Result<(), agent_client_protocol::Error> {
    let update = if supports_notices {
        SessionUpdate::Notice(Notice::new(NoticeSeverity::Info, format!("🪞 {summary}")))
    } else {
        SessionUpdate::AgentThoughtChunk(ContentChunk::new(ContentBlock::Text(TextContent::new(
            format!("*🪞 {summary}*\n"),
        ))))
    };
    cx.send_notification_to(Client, SessionNotification::new(session_id, update))
}

fn emit_agent_message(
    cx: &agent_client_protocol::v1::ConnectionTo<Conductor>,
    session_id: SessionId,
    text: String,
) -> Result<(), agent_client_protocol::Error> {
    cx.send_notification_to(
        Client,
        SessionNotification::new(
            session_id,
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(
                TextContent::new(text),
            ))),
        ),
    )
}

fn extract_prompt_text(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(t) => Some(t.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn replace_prompt_text(blocks: &mut Vec<ContentBlock>, new_text: String) {
    let non_text: Vec<ContentBlock> = blocks
        .drain(..)
        .filter(|b| !matches!(b, ContentBlock::Text(_)))
        .collect();
    blocks.push(ContentBlock::Text(TextContent::new(new_text)));
    blocks.extend(non_text);
}
