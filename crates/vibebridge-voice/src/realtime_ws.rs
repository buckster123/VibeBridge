//! Shared `/v1/realtime` WebSocket full-duplex engine powering:
//! - **xAI Grok Voice Realtime** (`wss://api.x.ai/v1/realtime?model=grok-voice-latest`)
//! - **OpenAI Realtime Voice** (`wss://api.openai.com/v1/realtime?model=gpt-realtime`)
//! - **Local Full-Duplex STS WebSocket** (`VIBEBRIDGE_LOCAL_VOICE_WS`, e.g. Kyutai Unmute / PersonaPlex bridge)
//!
//! Upsamples incoming 16 kHz mic PCM16 to 24 kHz mono PCM16 cleanly so the host audio
//! capture pipeline stays universally 16 kHz while Realtime endpoints receive native 24 kHz PCM.

use crate::audio::{CAPTURE_SAMPLE_RATE, PLAYBACK_SAMPLE_RATE, resample_pcm16_mono};
use crate::engine::{
    VoiceCommand, VoiceEvent, VoiceSessionConfig, VoiceSessionHandle, VoiceToolResult,
    parse_voice_tool_call, sanitize_secret, shared_voice_tool_defs,
};
use crate::env::{RedactedSecret, VoiceBackendKind};
use anyhow::{Context, Result};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::{AUTHORIZATION, HeaderName, HeaderValue};

pub const XAI_REALTIME_BASE_URL: &str = "wss://api.x.ai/v1/realtime";
pub const DEFAULT_GROK_VOICE_MODEL: &str = "grok-voice-latest";
pub const DEFAULT_GROK_VOICE_NAME: &str = "eve";

pub const OPENAI_REALTIME_BASE_URL: &str = "wss://api.openai.com/v1/realtime";
pub const DEFAULT_OPENAI_REALTIME_MODEL: &str = "gpt-realtime";
pub const DEFAULT_OPENAI_VOICE_NAME: &str = "alloy";

/// Builds the initial `session.update` JSON payload configuring voice, server VAD barge-in,
/// and all 5 shared VibeBridge ACP tools.
#[must_use]
pub fn build_realtime_session_update(config: &VoiceSessionConfig) -> Value {
    let default_voice = match config.backend {
        VoiceBackendKind::GrokLive => DEFAULT_GROK_VOICE_NAME,
        VoiceBackendKind::OpenAiRealtime => DEFAULT_OPENAI_VOICE_NAME,
        _ => "default",
    };
    let voice = config
        .voice_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(default_voice);

    let tools: Vec<Value> = shared_voice_tool_defs()
        .into_iter()
        .map(|(name, description, parameters)| {
            json!({
                "type": "function",
                "name": name,
                "description": description,
                "parameters": parameters,
            })
        })
        .collect();

    json!({
        "type": "session.update",
        "session": {
            "voice": voice,
            "instructions": config.system_instruction,
            "input_audio_format": "pcm16",
            "output_audio_format": "pcm16",
            "input_audio_transcription": {
                "model": "whisper-1"
            },
            "turn_detection": {
                "type": "server_vad",
                "create_response": true,
                "interrupt_response": true
            },
            "tools": tools
        }
    })
}

/// Builds an `input_audio_buffer.append` frame, upsampling 16 kHz capture PCM to 24 kHz PCM16.
#[must_use]
pub fn build_realtime_audio_append_frame(pcm16_16k: &[u8]) -> Value {
    let pcm24k = resample_pcm16_mono(pcm16_16k, CAPTURE_SAMPLE_RATE, PLAYBACK_SAMPLE_RATE);
    json!({
        "type": "input_audio_buffer.append",
        "audio": BASE64.encode(pcm24k)
    })
}

/// Builds the pair of frames answering a Realtime function call (`conversation.item.create` + `response.create`).
#[must_use]
pub fn build_realtime_tool_response_frames(res: &VoiceToolResult) -> [Value; 2] {
    let output_json = json!({
        "ok": res.ok,
        "summary": res.summary
    })
    .to_string();
    [
        json!({
            "type": "conversation.item.create",
            "item": {
                "type": "function_call_output",
                "call_id": res.call_id,
                "output": output_json
            }
        }),
        json!({
            "type": "response.create"
        }),
    ]
}

/// Pure parser turning one Realtime server event JSON string into zero or more `VoiceEvent`s.
#[must_use]
pub fn parse_realtime_server_event(raw_json: &str) -> Vec<VoiceEvent> {
    let mut events = Vec::new();
    let Ok(val) = serde_json::from_str::<Value>(raw_json) else {
        return events;
    };
    let Some(ev_type) = val.get("type").and_then(Value::as_str) else {
        return events;
    };

    match ev_type {
        "session.created" | "session.updated" => {
            events.push(VoiceEvent::Status(format!("Realtime WS: {ev_type}")));
        }
        "input_audio_buffer.speech_started" => {
            events.push(VoiceEvent::InterruptPlayback {
                reason: "realtime server_vad speech_started".into(),
            });
        }
        "conversation.item.input_audio_transcription.completed" => {
            if let Some(txt) = val
                .get("transcript")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                events.push(VoiceEvent::UserTranscript {
                    text: txt.to_string(),
                    is_final: true,
                });
            }
        }
        "response.output_audio.delta" | "response.audio.delta" => {
            if let Some(b64) = val.get("delta").and_then(Value::as_str)
                && let Ok(pcm) = BASE64.decode(b64)
                && !pcm.is_empty()
            {
                events.push(VoiceEvent::AudioOutPcm24k(pcm));
            }
        }
        "response.output_audio_transcript.delta" | "response.audio_transcript.delta" => {
            if let Some(txt) = val
                .get("delta")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                events.push(VoiceEvent::CoachTranscript {
                    text: txt.to_string(),
                    is_final: false,
                });
            }
        }
        "response.output_audio_transcript.done" | "response.audio_transcript.done" => {
            if let Some(txt) = val
                .get("transcript")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                events.push(VoiceEvent::CoachTranscript {
                    text: txt.to_string(),
                    is_final: true,
                });
            }
        }
        "response.function_call_arguments.done" => {
            let call_id = val
                .get("call_id")
                .and_then(Value::as_str)
                .unwrap_or("rt-call")
                .to_string();
            let name = val.get("name").and_then(Value::as_str).unwrap_or_default();
            let args_val = match val.get("arguments") {
                Some(Value::String(s)) => {
                    serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({}))
                }
                Some(v) => v.clone(),
                None => json!({}),
            };
            match parse_voice_tool_call(call_id, name, &args_val) {
                Ok(tc) => events.push(VoiceEvent::ToolCall(Box::new(tc))),
                Err(err) => events.push(VoiceEvent::Error(format!(
                    "failed to parse Realtime tool call '{name}': {err}"
                ))),
            }
        }
        "response.done" => {
            events.push(VoiceEvent::TurnComplete);
        }
        "error" => {
            let msg = val
                .pointer("/error/message")
                .and_then(Value::as_str)
                .or_else(|| val.get("message").and_then(Value::as_str))
                .unwrap_or("unknown realtime API error");
            events.push(VoiceEvent::Error(format!("Realtime API error: {msg}")));
        }
        _ => {}
    }

    events
}

/// Connects to xAI Grok Voice, OpenAI Realtime, or a Local Duplex WS server and spawns the actor.
pub async fn spawn_realtime_ws(
    config: VoiceSessionConfig,
    api_key: Option<RedactedSecret>,
    explicit_url: Option<String>,
) -> Result<VoiceSessionHandle> {
    let (default_base, default_model) = match config.backend {
        VoiceBackendKind::GrokLive => (XAI_REALTIME_BASE_URL, DEFAULT_GROK_VOICE_MODEL),
        VoiceBackendKind::OpenAiRealtime => {
            (OPENAI_REALTIME_BASE_URL, DEFAULT_OPENAI_REALTIME_MODEL)
        }
        _ => ("ws://127.0.0.1:8998", "local-duplex"),
    };

    let model = config
        .model
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| default_model.to_string());

    let ws_url = if let Some(u) = explicit_url.or_else(|| config.endpoint_override.clone()) {
        u
    } else if default_base.contains('?') {
        format!("{default_base}&model={model}")
    } else {
        format!("{default_base}?model={model}")
    };

    let secret = api_key
        .as_ref()
        .map(|s| s.expose().to_string())
        .unwrap_or_default();

    let mut request = ws_url
        .as_str()
        .into_client_request()
        .context("failed to build Realtime WebSocket request")?;

    if !secret.is_empty() {
        let auth_val = HeaderValue::from_str(&format!("Bearer {secret}"))
            .context("invalid characters in API key header")?;
        request.headers_mut().insert(AUTHORIZATION, auth_val);
    }
    if config.backend == VoiceBackendKind::OpenAiRealtime {
        request.headers_mut().insert(
            HeaderName::from_static("openai-beta"),
            HeaderValue::from_static("realtime=v1"),
        );
    }

    let (ws_stream, _resp) = connect_async(request).await.map_err(|err| {
        anyhow::anyhow!(
            "{} WebSocket connection failed: {}",
            config.backend.label(),
            sanitize_secret(&err.to_string(), &secret)
        )
    })?;

    let (mut ws_sink, mut ws_source) = ws_stream.split();
    let update = build_realtime_session_update(&config);
    ws_sink
        .send(Message::Text(update.to_string().into()))
        .await
        .context("failed to send Realtime session.update frame")?;

    let (cmd_tx, mut cmd_rx) = mpsc::channel::<VoiceCommand>(128);
    let (event_tx, event_rx) = mpsc::channel::<VoiceEvent>(256);

    let backend = config.backend;
    let _ = event_tx
        .send(VoiceEvent::Connected {
            backend,
            model: model.clone(),
            summary: format!("Connected to {} ({model})", backend.label()),
        })
        .await;

    tokio::spawn(async move {
        loop {
            tokio::select! {
                cmd = cmd_rx.recv() => {
                    let Some(cmd) = cmd else { break };
                    let frames: Vec<Value> = match cmd {
                        VoiceCommand::AudioChunkPcm16(pcm) => {
                            vec![build_realtime_audio_append_frame(&pcm)]
                        }
                        VoiceCommand::TextPrompt(text) => vec![
                            json!({
                                "type": "conversation.item.create",
                                "item": {
                                    "type": "message",
                                    "role": "user",
                                    "content": [{ "type": "input_text", "text": text }]
                                }
                            }),
                            json!({ "type": "response.create" }),
                        ],
                        VoiceCommand::CommitTurn => vec![
                            json!({ "type": "input_audio_buffer.commit" }),
                            json!({ "type": "response.create" }),
                        ],
                        VoiceCommand::Interrupt => {
                            let _ = event_tx.send(VoiceEvent::InterruptPlayback {
                                reason: "manual user interrupt".into(),
                            }).await;
                            vec![json!({ "type": "response.cancel" })]
                        }
                        VoiceCommand::SpeakText(text) => vec![
                            json!({
                                "type": "response.create",
                                "response": {
                                    "instructions": format!("Speak this single sentence cleanly: {text}")
                                }
                            }),
                        ],
                        VoiceCommand::ToolResponse(res) => {
                            build_realtime_tool_response_frames(&res).into_iter().collect()
                        }
                        VoiceCommand::WorkerStatusUpdate { summary, .. } => vec![
                            json!({
                                "type": "conversation.item.create",
                                "item": {
                                    "type": "message",
                                    "role": "user",
                                    "content": [{ "type": "input_text", "text": format!("[worker-status] {summary}") }]
                                }
                            }),
                            json!({ "type": "response.create" }),
                        ],
                        VoiceCommand::Shutdown => {
                            let _ = ws_sink.send(Message::Close(None)).await;
                            break;
                        }
                    };

                    for frame in frames {
                        if let Err(err) = ws_sink.send(Message::Text(frame.to_string().into())).await {
                            let _ = event_tx.send(VoiceEvent::Error(sanitize_secret(
                                &format!("{} send error: {err}", backend.label()),
                                &secret,
                            ))).await;
                            return;
                        }
                    }
                }
                incoming = ws_source.next() => {
                    match incoming {
                        Some(Ok(Message::Text(txt))) => {
                            for ev in parse_realtime_server_event(&txt) {
                                if event_tx.send(ev).await.is_err() {
                                    return;
                                }
                            }
                        }
                        Some(Ok(Message::Binary(bin))) => {
                            if let Ok(txt) = std::str::from_utf8(&bin) {
                                for ev in parse_realtime_server_event(txt) {
                                    if event_tx.send(ev).await.is_err() {
                                        return;
                                    }
                                }
                            }
                        }
                        Some(Ok(Message::Ping(payload))) => {
                            let _ = ws_sink.send(Message::Pong(payload)).await;
                        }
                        Some(Ok(Message::Close(_))) | None => {
                            let _ = event_tx.send(VoiceEvent::Status(format!(
                                "{} WebSocket closed.",
                                backend.label()
                            ))).await;
                            break;
                        }
                        Some(Err(err)) => {
                            let _ = event_tx.send(VoiceEvent::Error(sanitize_secret(
                                &format!("{} receive error: {err}", backend.label()),
                                &secret,
                            ))).await;
                            break;
                        }
                        _ => {}
                    }
                }
            }
        }
    });

    Ok(VoiceSessionHandle {
        backend,
        cmd_tx,
        event_rx,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::VoiceToolAction;
    use crate::env::SecretSource;
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_hdr_async;
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

    #[test]
    fn session_update_configures_server_vad_barge_in_and_five_tools() {
        let cfg = VoiceSessionConfig::new(VoiceBackendKind::GrokLive, "Test coach".into());
        let frame = build_realtime_session_update(&cfg);
        assert_eq!(
            frame.get("type").and_then(Value::as_str),
            Some("session.update")
        );
        assert_eq!(
            frame.pointer("/session/voice").and_then(Value::as_str),
            Some("eve")
        );
        assert_eq!(
            frame
                .pointer("/session/turn_detection/interrupt_response")
                .and_then(Value::as_bool),
            Some(true)
        );
        let tools = frame
            .pointer("/session/tools")
            .and_then(Value::as_array)
            .unwrap();
        assert_eq!(tools.len(), 5);
    }

    #[test]
    fn parses_barge_in_audio_delta_and_function_call() {
        let barge = parse_realtime_server_event(r#"{"type":"input_audio_buffer.speech_started"}"#);
        assert!(matches!(
            barge.first(),
            Some(VoiceEvent::InterruptPlayback { .. })
        ));

        let audio = parse_realtime_server_event(
            &json!({
                "type": "response.output_audio.delta",
                "delta": BASE64.encode([9u8, 8, 7, 6])
            })
            .to_string(),
        );
        assert!(matches!(
            audio.first(),
            Some(VoiceEvent::AudioOutPcm24k(b)) if b == &[9, 8, 7, 6]
        ));

        let fn_call = parse_realtime_server_event(
            &json!({
                "type": "response.function_call_arguments.done",
                "call_id": "grok_call_7",
                "name": "switch_mode",
                "arguments": "{\"mode\":\"direct\"}"
            })
            .to_string(),
        );
        assert!(matches!(
            fn_call.first(),
            Some(VoiceEvent::ToolCall(tc))
                if tc.call_id == "grok_call_7"
                && matches!(tc.action, VoiceToolAction::SwitchMode { .. })
        ));
    }

    #[tokio::test]
    async fn loopback_mock_grok_realtime_verifies_bearer_auth_upsample_and_tools() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut saw_auth = false;
            let mut ws = accept_hdr_async(tcp, |req: &Request, resp: Response| {
                if let Some(auth) = req.headers().get("authorization") {
                    saw_auth = auth == "Bearer xai-secret-test-key";
                }
                Ok(resp)
            })
            .await
            .unwrap();
            assert!(saw_auth, "expected Authorization: Bearer header");

            // 1. Expect session.update
            let first = ws.next().await.unwrap().unwrap();
            let v: Value = serde_json::from_str(&first.into_text().unwrap()).unwrap();
            assert_eq!(
                v.get("type").and_then(Value::as_str),
                Some("session.update")
            );

            ws.send(Message::Text(r#"{"type":"session.updated"}"#.into()))
                .await
                .unwrap();

            // 2. Receive 16 kHz audio appended as upsampled 24 kHz PCM16
            let audio_msg = ws.next().await.unwrap().unwrap();
            let av: Value = serde_json::from_str(&audio_msg.into_text().unwrap()).unwrap();
            assert_eq!(
                av.get("type").and_then(Value::as_str),
                Some("input_audio_buffer.append")
            );
            let decoded = BASE64
                .decode(av.get("audio").and_then(Value::as_str).unwrap())
                .unwrap();
            assert_eq!(
                decoded.len(),
                960,
                "640B @ 16kHz must upsample to 960B @ 24kHz"
            );

            // 3. Emit speech_started barge-in + tool call
            ws.send(Message::Text(
                r#"{"type":"input_audio_buffer.speech_started"}"#.into(),
            ))
            .await
            .unwrap();
            ws.send(Message::Text(
                json!({
                    "type": "response.function_call_arguments.done",
                    "call_id": "xai_undo_1",
                    "name": "undo_last_turn",
                    "arguments": "{\"reason\":\"revert now\"}"
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();

            // 4. Expect function_call_output + response.create
            let out_msg = ws.next().await.unwrap().unwrap();
            let ov: Value = serde_json::from_str(&out_msg.into_text().unwrap()).unwrap();
            assert_eq!(
                ov.pointer("/item/call_id").and_then(Value::as_str),
                Some("xai_undo_1")
            );
            let create_msg = ws.next().await.unwrap().unwrap();
            let cv: Value = serde_json::from_str(&create_msg.into_text().unwrap()).unwrap();
            assert_eq!(
                cv.get("type").and_then(Value::as_str),
                Some("response.create")
            );
        });

        let mut cfg = VoiceSessionConfig::new(VoiceBackendKind::GrokLive, "Coach".into());
        cfg.endpoint_override = Some(format!("ws://{addr}/v1/realtime"));
        let mut handle = spawn_realtime_ws(
            cfg,
            Some(RedactedSecret::new(
                "xai-secret-test-key",
                SecretSource::ExplicitFlag,
            )),
            None,
        )
        .await
        .unwrap();

        assert!(matches!(
            handle.event_rx.recv().await.unwrap(),
            VoiceEvent::Connected { .. }
        ));
        assert!(matches!(
            handle.event_rx.recv().await.unwrap(),
            VoiceEvent::Status(_)
        ));

        handle
            .cmd_tx
            .send(VoiceCommand::AudioChunkPcm16(vec![0u8; 640]))
            .await
            .unwrap();

        assert!(matches!(
            handle.event_rx.recv().await.unwrap(),
            VoiceEvent::InterruptPlayback { .. }
        ));
        let tc = match handle.event_rx.recv().await.unwrap() {
            VoiceEvent::ToolCall(tc) => tc,
            other => panic!("expected ToolCall, got {other:?}"),
        };
        assert_eq!(tc.call_id, "xai_undo_1");

        handle
            .cmd_tx
            .send(VoiceCommand::ToolResponse(VoiceToolResult {
                call_id: tc.call_id,
                tool_name: tc.tool_name,
                ok: true,
                summary: "Restored shadow checkpoint".into(),
            }))
            .await
            .unwrap();
        handle.cmd_tx.send(VoiceCommand::Shutdown).await.unwrap();
        server.await.unwrap();
    }
}
