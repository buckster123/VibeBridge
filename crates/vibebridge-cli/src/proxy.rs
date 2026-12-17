//! Transparent ACP v1 proxy (`Proxy.v1()`) and embedded conductor (`wrap`) runner.

use agent_client_protocol::v1::schema::{
    AvailableCommand, AvailableCommandsUpdate, CancelNotification, ConfigOptionUpdate,
    ContentBlock, ContentChunk, InitializeProxyRequest, InitializeResponse, LoadSessionRequest,
    NewSessionRequest, Notice, NoticeSeverity, PromptRequest, PromptResponse, ResumeSessionRequest,
    SessionConfigId, SessionConfigOption, SessionConfigOptionCategory, SessionConfigOptionValue,
    SessionConfigSelectOption, SessionId, SessionNotification, SessionUpdate,
    SetSessionConfigOptionRequest, SetSessionConfigOptionResponse, StopReason, TextContent,
};
use agent_client_protocol::{AcpAgent, Agent, Client, Conductor, ConnectTo, Proxy, Stdio};
use agent_client_protocol_conductor::{ConductorImpl, ProxiesAndAgent};
use anyhow::{Context, Result};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use vibebridge_core::checkpoint::CheckpointManager;
use vibebridge_core::config::{CheckpointPolicy, ProxyMode};
use vibebridge_core::session::{
    SessionCoreState, SlashCommandAction, TurnSnapshot, VIBEBRIDGE_MODE_CONFIG_ID,
    parse_slash_command,
};
use vibebridge_core::transpiler::render_worker_markdown;

/// Configuration passed into `VibeBridgeProxy` from the CLI or tests.
#[derive(Debug, Clone)]
pub struct VibeBridgeProxyConfig {
    pub default_mode: ProxyMode,
    pub checkpoint_override: Option<CheckpointPolicy>,
    pub extra_packs: Vec<String>,
}

impl Default for VibeBridgeProxyConfig {
    fn default() -> Self {
        Self {
            default_mode: ProxyMode::Coach,
            checkpoint_override: None,
            extra_packs: Vec::new(),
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
}

#[derive(Debug)]
struct SessionEntry {
    core: SessionCoreState,
    worker_config_options: Vec<SessionConfigOption>,
    worker_commands: Vec<AvailableCommand>,
}

#[derive(Debug, Default)]
struct ProxyRuntime {
    supports_notices: bool,
    sessions: HashMap<SessionId, SessionEntry>,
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
        })
    }
}

/// Transparent VibeBridge ACP v1 proxy component usable both standalone (`vibebridge proxy`)
/// and embedded in-process inside `ConductorImpl` (`vibebridge wrap -- <agent-cmd>`).
#[derive(Debug, Clone)]
pub struct VibeBridgeProxy {
    config: Arc<VibeBridgeProxyConfig>,
    runtime: Arc<Mutex<ProxyRuntime>>,
}

impl VibeBridgeProxy {
    /// Creates a new proxy component with the given configuration.
    #[must_use]
    pub fn new(config: VibeBridgeProxyConfig) -> Self {
        Self {
            config: Arc::new(config),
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
            // 4. `session/prompt`: slash commands, `/direct` bypass, Live Mirror, and turn tracking.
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
                            let msg = match CheckpointManager::init(&cwd)
                                .and_then(|mgr| mgr.restore_latest())
                            {
                                Ok(Some(meta)) => format!(
                                    "🪞 Restored shadow checkpoint `{}` (\"{}\"). Real git HEAD and staged hunks were untouched.",
                                    meta.id, meta.reason
                                ),
                                Ok(None) => {
                                    "🪞 No VibeBridge shadow checkpoints available to restore in this workspace."
                                        .to_string()
                                }
                                Err(err) => {
                                    format!("🪞 Shadow checkpoint rollback failed: {err}")
                                }
                            };
                            emit_agent_message(&cx, req.session_id, msg)?;
                            return responder.respond(PromptResponse::new(StopReason::EndTurn));
                        }
                        SlashCommandAction::PackPromote {
                            phrase,
                            technical_spec,
                        } => {
                            emit_agent_message(
                                &cx,
                                req.session_id,
                                format!(
                                    "🪞 `/pack promote` persistence into `.vibe/pack.toml` lands in Slice S4 (parsed \"{phrase}\" → \"{technical_spec}\")."
                                ),
                            )?;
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

                    let (mode, should_send_pipe_notice, supports_notices) = {
                        let mut rt = rt_prompt.lock().expect("proxy runtime lock poisoned");
                        let supports_notices = rt.supports_notices;
                        let entry =
                            ensure_session_entry(&mut rt.sessions, &req.session_id, &cfg_prompt);
                        let mode = entry.core.mode;
                        if mode == ProxyMode::Direct {
                            (mode, false, supports_notices)
                        } else {
                            entry.core.begin_turn(
                                raw_text.clone(),
                                format!("transparent S1 pipe ({mode} mode)"),
                            );
                            let send_notice = !entry.core.pipe_notice_sent;
                            entry.core.pipe_notice_sent = true;
                            (mode, send_notice, supports_notices)
                        }
                    };

                    if mode == ProxyMode::Direct {
                        return cx
                            .prepare_request_to(Agent, req)
                            .forwarded_from(&responder)
                            .forward_response_to(responder);
                    }

                    if should_send_pipe_notice {
                        emit_live_mirror(
                            &cx,
                            req.session_id.clone(),
                            supports_notices,
                            format!(
                                "VibeBridge {mode} pipe active — forwarding cleanly to worker (transpiler activates in S3)."
                            ),
                        )?;
                    }

                    let session_id = req.session_id.clone();
                    let rt_done = Arc::clone(&rt_prompt);
                    cx.prepare_request_to(Agent, req)
                        .forwarded_from(&responder)
                        .on_receiving_result(async move |result| {
                            {
                                let mut guard =
                                    rt_done.lock().expect("proxy runtime lock poisoned");
                                if let Some(entry) = guard.sessions.get_mut(&session_id) {
                                    entry.core.finish_turn();
                                }
                            }
                            match result {
                                Ok(resp) => responder.respond(resp),
                                Err(err) => responder.respond_with_error(err),
                            }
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
            // 6. `session/update` from `Agent`: preserve synthetic options/commands and harvest passive breadcrumbs.
            .on_receive_notification_from(
                Agent,
                async move |mut notif: SessionNotification, cx| {
                    {
                        let mut rt = rt_agent_notif.lock().expect("proxy runtime lock poisoned");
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
