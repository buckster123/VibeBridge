//! Google Gemini Live (`BidiGenerateContent` WebSocket) full-duplex voice engine.
//!
//! Default cloud voice lane (`D11`): streams 16 kHz mono PCM16 up via `realtimeInput.audio`,
//! receives 24 kHz mono PCM16 down, natively detects vocal tone/prosody and server-side
//! `START_OF_ACTIVITY_INTERRUPTS` barge-in, and invokes the 5 shared VibeBridge ACP tools.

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

/// Canonical Gemini Live v1beta bidirectional WebSocket endpoint.
pub const GEMINI_LIVE_WS_URL: &str = "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";

/// Default late-2026 Gemini Live native-audio model (overrideable via `--voice-model`).
pub const DEFAULT_GEMINI_LIVE_MODEL: &str = "gemini-3.1-flash-live-preview";

/// Default energetic prebuilt voice for VibeBridge Coach.
pub const DEFAULT_GEMINI_VOICE: &str = "Puck";

/// Normalizes a Gemini model ID to always include the `models/` resource prefix.
#[must_use]
pub fn normalize_gemini_model(model: &str) -> String {
    let trimmed = model.trim();
    if trimmed.starts_with("models/") {
        trimmed.to_string()
    } else {
        format!("models/{trimmed}")
    }
}

/// Builds the initial `setup` JSON frame for `BidiGenerateContent`.
///
/// Strictly contains only the single root key `"setup"`.
#[must_use]
pub fn build_gemini_setup_frame(config: &VoiceSessionConfig, model: &str) -> Value {
    let voice_name = config
        .voice_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(DEFAULT_GEMINI_VOICE);

    let function_declarations: Vec<Value> = shared_voice_tool_defs()
        .into_iter()
        .map(|(name, description, parameters)| {
            json!({
                "name": name,
                "description": description,
                "parameters": parameters,
            })
        })
        .collect();

    json!({
        "setup": {
            "model": normalize_gemini_model(model),
            "generationConfig": {
                "responseModalities": ["AUDIO"],
                "speechConfig": {
                    "voiceConfig": {
                        "prebuiltVoiceConfig": {
                            "voiceName": voice_name
                        }
                    }
                }
            },
            "systemInstruction": {
                "parts": [
                    { "text": config.system_instruction }
                ]
            },
            "inputAudioTranscription": {},
            "outputAudioTranscription": {},
            "realtimeInputConfig": {
                "automaticActivityDetection": {
                    "disabled": false,
                    "startOfSpeechSensitivity": "START_SENSITIVITY_LOW",
                    "endOfSpeechSensitivity": "END_SENSITIVITY_LOW",
                    "prefixPaddingMs": 120,
                    "silenceDurationMs": 650
                },
                "activityHandling": "START_OF_ACTIVITY_INTERRUPTS"
            },
            "tools": [
                {
                    "functionDeclarations": function_declarations
                }
            ]
        }
    })
}

/// Builds a `realtimeInput.audio` frame for 16 kHz mono PCM16 bytes.
#[must_use]
pub fn build_gemini_audio_frame(pcm16_16k: &[u8]) -> Value {
    json!({
        "realtimeInput": {
            "audio": {
                "mimeType": "audio/pcm;rate=16000",
                "data": BASE64.encode(pcm16_16k)
            }
        }
    })
}

/// Builds a `clientContent` text turn frame (used for typed prompts or worker status updates).
#[must_use]
pub fn build_gemini_text_turn_frame(text: &str) -> Value {
    json!({
        "clientContent": {
            "turns": [
                {
                    "role": "user",
                    "parts": [{ "text": text }]
                }
            ],
            "turnComplete": true
        }
    })
}

/// Builds a `toolResponse` frame answering an asynchronous `toolCall`.
#[must_use]
pub fn build_gemini_tool_response_frame(res: &VoiceToolResult) -> Value {
    json!({
        "toolResponse": {
            "functionResponses": [
                {
                    "id": res.call_id,
                    "name": res.tool_name,
                    "response": {
                        "ok": res.ok,
                        "summary": res.summary
                    }
                }
            ]
        }
    })
}

/// Pure parser turning one Gemini Live server JSON payload into zero or more `VoiceEvent`s.
#[must_use]
pub fn parse_gemini_server_message(raw_json: &str) -> Vec<VoiceEvent> {
    let mut events = Vec::new();
    let Ok(val) = serde_json::from_str::<Value>(raw_json) else {
        return events;
    };

    if val.get("setupComplete").is_some() {
        events.push(VoiceEvent::Status(
            "Gemini Live setup complete — full-duplex audio active.".into(),
        ));
    }

    if let Some(go_away) = val.get("goAway") {
        let time_left = go_away
            .get("timeLeft")
            .and_then(Value::as_str)
            .unwrap_or("soon");
        events.push(VoiceEvent::Status(format!(
            "Gemini Live session rotating ({time_left}); reconnect if audio pauses."
        )));
    }

    if let Some(sc) = val.get("serverContent") {
        if sc
            .get("interrupted")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            events.push(VoiceEvent::InterruptPlayback {
                reason: "gemini-live serverContent.interrupted".into(),
            });
        }

        if let Some(text) = sc
            .pointer("/inputTranscription/text")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            events.push(VoiceEvent::UserTranscript {
                text: text.to_string(),
                is_final: false,
            });
        }

        if let Some(text) = sc
            .pointer("/outputTranscription/text")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            events.push(VoiceEvent::CoachTranscript {
                text: text.to_string(),
                is_final: false,
            });
        }

        if let Some(parts) = sc.pointer("/modelTurn/parts").and_then(Value::as_array) {
            for part in parts {
                if let Some(inline) = part.get("inlineData") {
                    let mime = inline
                        .get("mimeType")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if mime.starts_with("audio/pcm")
                        && let Some(b64) = inline.get("data").and_then(Value::as_str)
                        && let Ok(pcm) = BASE64.decode(b64)
                        && !pcm.is_empty()
                    {
                        events.push(VoiceEvent::AudioOutPcm24k(pcm));
                    }
                } else if let Some(text) = part
                    .get("text")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    events.push(VoiceEvent::CoachTranscript {
                        text: text.to_string(),
                        is_final: false,
                    });
                }
            }
        }

        if sc
            .get("turnComplete")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            events.push(VoiceEvent::TurnComplete);
        }
    }

    if let Some(calls) = val
        .pointer("/toolCall/functionCalls")
        .and_then(Value::as_array)
    {
        for call in calls {
            let call_id = call
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("gemini-call")
                .to_string();
            let name = call.get("name").and_then(Value::as_str).unwrap_or_default();
            let args = call.get("args").cloned().unwrap_or_else(|| json!({}));
            match parse_voice_tool_call(call_id, name, &args) {
                Ok(tc) => events.push(VoiceEvent::ToolCall(Box::new(tc))),
                Err(err) => events.push(VoiceEvent::Error(format!(
                    "failed to parse Gemini tool call '{name}': {err}"
                ))),
            }
        }
    }

    if let Some(ids) = val
        .pointer("/toolCallCancellation/ids")
        .and_then(Value::as_array)
        && !ids.is_empty()
    {
        events.push(VoiceEvent::Status(format!(
            "Gemini Live cancelled {} superseded tool call(s) due to barge-in.",
            ids.len()
        )));
    }

    events
}

/// Connects to Gemini Live `BidiGenerateContent` and spawns the background duplex WebSocket actor.
pub async fn spawn_gemini_live(
    config: VoiceSessionConfig,
    api_key: RedactedSecret,
) -> Result<VoiceSessionHandle> {
    let model = config
        .model
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_GEMINI_LIVE_MODEL.to_string());

    let base_url = config
        .endpoint_override
        .clone()
        .unwrap_or_else(|| GEMINI_LIVE_WS_URL.to_string());

    // Google's BidiGenerateContent WebSocket gateway requires `?key=` on the WS URI
    // (x-goog-api-key header is rejected on WS upgrade). Never log `ws_url`!
    let secret = api_key.expose().to_string();
    let ws_url = if base_url.contains('?') {
        format!("{base_url}&key={secret}")
    } else {
        format!("{base_url}?key={secret}")
    };

    let (ws_stream, _resp) = connect_async(&ws_url).await.map_err(|err| {
        anyhow::anyhow!(
            "Gemini Live WebSocket connection failed: {}",
            sanitize_secret(&err.to_string(), &secret)
        )
    })?;

    let (mut ws_sink, mut ws_source) = ws_stream.split();
    let setup_frame = build_gemini_setup_frame(&config, &model);
    ws_sink
        .send(Message::Text(setup_frame.to_string().into()))
        .await
        .context("failed to send Gemini Live setup frame")?;

    let (cmd_tx, mut cmd_rx) = mpsc::channel::<VoiceCommand>(128);
    let (event_tx, event_rx) = mpsc::channel::<VoiceEvent>(256);

    let _ = event_tx
        .send(VoiceEvent::Connected {
            backend: VoiceBackendKind::GeminiLive,
            model: model.clone(),
            summary: format!("Connected to Google Gemini Live ({model})"),
        })
        .await;

    tokio::spawn(async move {
        loop {
            tokio::select! {
                cmd = cmd_rx.recv() => {
                    let Some(cmd) = cmd else { break };
                    let frame_opt: Option<Value> = match cmd {
                        VoiceCommand::AudioChunkPcm16(pcm) => Some(build_gemini_audio_frame(&pcm)),
                        VoiceCommand::TextPrompt(text) => Some(build_gemini_text_turn_frame(&text)),
                        VoiceCommand::CommitTurn => Some(json!({
                            "realtimeInput": { "audioStreamEnd": true }
                        })),
                        VoiceCommand::Interrupt => {
                            let _ = event_tx.send(VoiceEvent::InterruptPlayback {
                                reason: "manual user interrupt".into(),
                            }).await;
                            None
                        }
                        VoiceCommand::SpeakText(text) => Some(build_gemini_text_turn_frame(&format!(
                            "[speak-concisely] {text}"
                        ))),
                        VoiceCommand::ToolResponse(res) => Some(build_gemini_tool_response_frame(&res)),
                        VoiceCommand::WorkerStatusUpdate { summary, .. } => {
                            Some(build_gemini_text_turn_frame(&format!("[worker-status] {summary}")))
                        }
                        VoiceCommand::Shutdown => {
                            let _ = ws_sink.send(Message::Close(None)).await;
                            break;
                        }
                    };
                    if let Some(frame) = frame_opt
                        && let Err(err) = ws_sink.send(Message::Text(frame.to_string().into())).await
                    {
                        let _ = event_tx.send(VoiceEvent::Error(sanitize_secret(
                            &format!("Gemini Live send error: {err}"),
                            &secret,
                        ))).await;
                        break;
                    }
                }
                incoming = ws_source.next() => {
                    match incoming {
                        Some(Ok(Message::Text(txt))) => {
                            for ev in parse_gemini_server_message(&txt) {
                                if event_tx.send(ev).await.is_err() {
                                    return;
                                }
                            }
                        }
                        Some(Ok(Message::Binary(bin))) => {
                            // Google BidiGenerateContent often delivers JSON frames as WS Binary payloads.
                            if let Ok(txt) = std::str::from_utf8(&bin) {
                                for ev in parse_gemini_server_message(txt) {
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
                            let _ = event_tx.send(VoiceEvent::Status("Gemini Live WebSocket closed.".into())).await;
                            break;
                        }
                        Some(Err(err)) => {
                            let _ = event_tx.send(VoiceEvent::Error(sanitize_secret(
                                &format!("Gemini Live receive error: {err}"),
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
        backend: VoiceBackendKind::GeminiLive,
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
    use tokio_tungstenite::accept_async;

    #[test]
    fn setup_frame_has_single_root_key_and_five_tools() {
        let cfg = VoiceSessionConfig::new(VoiceBackendKind::GeminiLive, "Coach test".into());
        let frame = build_gemini_setup_frame(&cfg, DEFAULT_GEMINI_LIVE_MODEL);
        let obj = frame.as_object().unwrap();
        assert_eq!(obj.len(), 1);
        assert!(obj.contains_key("setup"));
        assert_eq!(
            frame.pointer("/setup/model").and_then(Value::as_str),
            Some("models/gemini-3.1-flash-live-preview")
        );
        assert_eq!(
            frame
                .pointer("/setup/realtimeInputConfig/activityHandling")
                .and_then(Value::as_str),
            Some("START_OF_ACTIVITY_INTERRUPTS")
        );
        let decls = frame
            .pointer("/setup/tools/0/functionDeclarations")
            .and_then(Value::as_array)
            .unwrap();
        assert_eq!(decls.len(), 5);
    }

    #[test]
    fn parses_barge_in_audio_out_transcripts_and_tool_call() {
        let b64 = BASE64.encode([1u8, 2, 3, 4]);
        let msg = json!({
            "serverContent": {
                "interrupted": true,
                "inputTranscription": { "text": "wait no undo that" },
                "outputTranscription": { "text": "Reverting now!" },
                "modelTurn": {
                    "parts": [
                        { "inlineData": { "mimeType": "audio/pcm;rate=24000", "data": b64 } }
                    ]
                },
                "turnComplete": true
            },
            "toolCall": {
                "functionCalls": [
                    {
                        "id": "fc_99",
                        "name": "undo_last_turn",
                        "args": { "reason": "user yelled undo" }
                    }
                ]
            }
        });

        let events = parse_gemini_server_message(&msg.to_string());
        assert!(
            events
                .iter()
                .any(|e| matches!(e, VoiceEvent::InterruptPlayback { .. }))
        );
        assert!(events.iter().any(
            |e| matches!(e, VoiceEvent::UserTranscript { text, .. } if text == "wait no undo that")
        ));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, VoiceEvent::AudioOutPcm24k(bytes) if bytes == &[1, 2, 3, 4]))
        );
        assert!(events.iter().any(|e| matches!(
            e,
            VoiceEvent::ToolCall(tc) if tc.call_id == "fc_99" && matches!(tc.action, VoiceToolAction::UndoLastTurn { .. })
        )));
        assert!(events.iter().any(|e| matches!(e, VoiceEvent::TurnComplete)));
    }

    #[tokio::test]
    async fn loopback_mock_gemini_ws_round_trip_handles_binary_frames_and_tools() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(tcp).await.unwrap();

            // 1. Expect initial setup JSON frame.
            let first = ws.next().await.unwrap().unwrap();
            let setup_val: Value = serde_json::from_str(&first.into_text().unwrap()).unwrap();
            assert!(setup_val.get("setup").is_some());

            // 2. Reply with setupComplete as a WS Binary JSON frame (real Gemini Live behavior!).
            ws.send(Message::Binary(br#"{"setupComplete":{}}"#.to_vec().into()))
                .await
                .unwrap();

            // 3. Wait for an audio chunk, then emit interrupted + toolCall.
            let audio_msg = ws.next().await.unwrap().unwrap();
            let audio_val: Value = serde_json::from_str(&audio_msg.into_text().unwrap()).unwrap();
            assert_eq!(
                audio_val
                    .pointer("/realtimeInput/audio/mimeType")
                    .and_then(Value::as_str),
                Some("audio/pcm;rate=16000")
            );

            ws.send(Message::Text(
                json!({
                    "serverContent": { "interrupted": true },
                    "toolCall": {
                        "functionCalls": [{
                            "id": "call_cancel_1",
                            "name": "cancel_active_turn",
                            "args": { "reason": "stop!" }
                        }]
                    }
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();

            // 4. Expect toolResponse back from client.
            let resp_msg = ws.next().await.unwrap().unwrap();
            let resp_val: Value = serde_json::from_str(&resp_msg.into_text().unwrap()).unwrap();
            assert_eq!(
                resp_val
                    .pointer("/toolResponse/functionResponses/0/id")
                    .and_then(Value::as_str),
                Some("call_cancel_1")
            );
        });

        let mut cfg = VoiceSessionConfig::new(VoiceBackendKind::GeminiLive, "Test coach".into());
        cfg.endpoint_override = Some(format!("ws://{addr}/ws"));
        let mut handle = spawn_gemini_live(
            cfg,
            RedactedSecret::new("test-key-never-logged", SecretSource::ExplicitFlag),
        )
        .await
        .unwrap();

        // Drain Connected + setupComplete
        assert!(matches!(
            handle.event_rx.recv().await.unwrap(),
            VoiceEvent::Connected { .. }
        ));
        assert!(matches!(
            handle.event_rx.recv().await.unwrap(),
            VoiceEvent::Status(_)
        ));

        // Send 16 kHz PCM chunk
        handle
            .cmd_tx
            .send(VoiceCommand::AudioChunkPcm16(vec![0u8; 640]))
            .await
            .unwrap();

        // Expect InterruptPlayback + ToolCall
        assert!(matches!(
            handle.event_rx.recv().await.unwrap(),
            VoiceEvent::InterruptPlayback { .. }
        ));
        let tc = match handle.event_rx.recv().await.unwrap() {
            VoiceEvent::ToolCall(tc) => tc,
            other => panic!("expected ToolCall, got {other:?}"),
        };
        assert_eq!(tc.call_id, "call_cancel_1");

        // Send ToolResponse and shut down cleanly
        handle
            .cmd_tx
            .send(VoiceCommand::ToolResponse(VoiceToolResult {
                call_id: tc.call_id,
                tool_name: tc.tool_name,
                ok: true,
                summary: "Cancelled worker".into(),
            }))
            .await
            .unwrap();
        handle.cmd_tx.send(VoiceCommand::Shutdown).await.unwrap();
        server.await.unwrap();
    }
}
