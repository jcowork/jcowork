//! Qwen3.8-Omni-Flash-Realtime full-duplex foreground client.
//!
//! Unlike [`crate::omni_asr`] (which only consumes the input transcription and
//! cancels the model's own response), this client runs the realtime model as
//! the foreground dialog brain: spoken audio in (16 kHz s16le mono PCM),
//! spoken audio out (24 kHz s16le mono PCM deltas), text deltas for the chat
//! view, and function-call events for the minimal foreground tool surface.
//! Heavy work is delegated by the daemon through those tools.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use base64::Engine;
use futures::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

use crate::config::VoiceConfig;

/// One tool exposed to the realtime model (flat Realtime API shape).
#[derive(Debug, Clone)]
pub struct RealtimeTool {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
}

impl RealtimeTool {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: serde_json::Value,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            parameters,
        }
    }

    fn to_wire(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "function",
            "name": self.name,
            "description": self.description,
            "parameters": self.parameters,
        })
    }
}

/// Events surfaced to the voice gateway.
#[derive(Debug)]
pub enum RealtimeEvent {
    /// Session configured and ready to accept audio (`session.updated`).
    Ready,
    /// Server VAD detected speech start (foreground barge-in trigger).
    SpeechStarted,
    SpeechStopped,
    /// Streaming transcription preview: confirmed prefix + tentative suffix.
    TranscriptDelta { text: String, stash: String },
    /// Final transcript of one user utterance.
    TranscriptCompleted { transcript: String },
    /// The model started generating a response.
    ResponseCreated,
    /// Text/transcript delta for the chat view.
    ResponseTextDelta(String),
    /// 24 kHz 16-bit mono PCM chunk decoded from a base64 audio delta.
    ResponseAudioDelta(Vec<u8>),
    /// One complete function call emitted by the model.
    ToolCall {
        call_id: String,
        name: String,
        arguments: String,
    },
    /// The model finished the current response.
    ResponseDone,
    Error(String),
    /// The upstream connection closed.
    Closed,
}

#[derive(Default)]
struct ResponseGate {
    /// A response is currently in progress (`response.created` seen, not yet
    /// `response.done`).
    active: bool,
    /// A `response.create` was requested while a response was still active;
    /// flushed when that response finishes.
    pending: bool,
    /// `response.cancel` was already sent for the active response.
    cancelled: bool,
}

/// Handle to a running realtime session. Dropping it closes the connection.
pub struct OmniRealtimeClient {
    cmd_tx: mpsc::Sender<String>,
    gate: Arc<Mutex<ResponseGate>>,
}

#[derive(Default)]
struct CallAccum {
    name: String,
    arguments: String,
    emitted: bool,
}

#[derive(Default)]
struct ToolState {
    by_item: HashMap<String, String>,
    by_key: HashMap<String, CallAccum>,
}

impl ToolState {
    fn clear(&mut self) {
        self.by_item.clear();
        self.by_key.clear();
    }
}

/// Resolve (and register if new) the accumulator key for a function call.
/// Keyed by `call_id` when present, otherwise by `item_id`.
fn resolve_key(
    st: &mut ToolState,
    call_id: Option<&str>,
    item_id: Option<&str>,
) -> Option<String> {
    let call_id = call_id.filter(|s| !s.is_empty());
    let item_id = item_id.filter(|s| !s.is_empty());
    if let Some(cid) = call_id {
        if let Some(iid) = item_id {
            st.by_item.insert(iid.to_string(), cid.to_string());
        }
        if !st.by_key.contains_key(cid) {
            st.by_key.insert(cid.to_string(), CallAccum::default());
        }
        return Some(cid.to_string());
    }
    if let Some(iid) = item_id {
        if let Some(mapped) = st.by_item.get(iid) {
            return Some(mapped.clone());
        }
        st.by_item.insert(iid.to_string(), iid.to_string());
        st.by_key.insert(iid.to_string(), CallAccum::default());
        return Some(iid.to_string());
    }
    None
}

fn update_call(
    st: &mut ToolState,
    key: &str,
    name: Option<&str>,
    arguments: Option<&str>,
) {
    let Some(acc) = st.by_key.get_mut(key) else {
        return;
    };
    if let Some(name) = name.filter(|s| !s.is_empty()) {
        acc.name = name.to_string();
    }
    if let Some(args) = arguments.filter(|s| !s.is_empty()) {
        acc.arguments = args.to_string();
    }
}

/// Emit the call exactly once, once its name is known.
fn take_tool_event(st: &mut ToolState, key: &str) -> Option<RealtimeEvent> {
    let acc = st.by_key.get_mut(key)?;
    if acc.emitted || acc.name.is_empty() {
        return None;
    }
    acc.emitted = true;
    let arguments = if acc.arguments.trim().is_empty() {
        "{}".to_string()
    } else {
        acc.arguments.clone()
    };
    Some(RealtimeEvent::ToolCall {
        call_id: key.to_string(),
        name: acc.name.clone(),
        arguments,
    })
}

fn is_text_delta_event(ty: &str) -> bool {
    matches!(
        ty,
        "response.text.delta"
            | "response.output_text.delta"
            | "response.audio_transcript.delta"
            | "response.output_audio_transcript.delta"
    )
}

fn is_text_done_event(ty: &str) -> bool {
    matches!(
        ty,
        "response.text.done"
            | "response.output_text.done"
            | "response.audio_transcript.done"
            | "response.output_audio_transcript.done"
    )
}

/// Translate a DashScope JSON error payload into a user-facing message.
/// Handles both `{"type":"error","error":{...}}`-style frames and bare
/// `{code, message, request_id}` payloads. Returns None when `v` carries no
/// recognisable error fields (normal events).
fn upstream_error_message(v: &serde_json::Value) -> Option<String> {
    let code = v["code"]
        .as_str()
        .or_else(|| v["error"]["code"].as_str())
        .unwrap_or("");
    let top_message = v["message"]
        .as_str()
        .or_else(|| v["error"]["message"].as_str());
    if code.is_empty() && top_message.is_none() {
        return None;
    }
    let message = top_message.unwrap_or("unknown upstream error");
    let request_id = v["request_id"].as_str().filter(|s| !s.is_empty());
    let mut text = match code {
        "Arrearage" => format!(
            "阿里云百炼账号欠费或余额不足（Arrearage），请在阿里云百炼控制台充值后重试。上游返回: {message}"
        ),
        "" => format!("上游服务错误: {message}"),
        other => format!("上游服务错误（{other}）: {message}"),
    };
    if let Some(id) = request_id {
        text.push_str(&format!(" (request_id: {id})"));
    }
    Some(text)
}

impl OmniRealtimeClient {
    /// Connect and configure the session; returns the handle plus the event
    /// stream. The caller must keep draining the receiver.
    pub async fn connect(
        cfg: &VoiceConfig,
        instructions: &str,
        tools: &[RealtimeTool],
    ) -> Result<(Self, mpsc::Receiver<RealtimeEvent>)> {
        let mut req = cfg
            .asr_url
            .as_str()
            .into_client_request()
            .context("invalid realtime WebSocket URL")?;
        req.headers_mut().insert(
            "Authorization",
            format!("Bearer {}", cfg.api_key)
                .parse()
                .context("invalid realtime API key header")?,
        );
        let (ws, _resp) = tokio_tungstenite::connect_async(req)
            .await
            .context("connect Omni realtime endpoint")?;
        let (mut sink, mut stream) = ws.split();

        let (cmd_tx, mut cmd_rx) = mpsc::channel::<String>(256);
        let (event_tx, event_rx) = mpsc::channel::<RealtimeEvent>(256);
        let gate = Arc::new(Mutex::new(ResponseGate::default()));

        let wire_tools: Vec<serde_json::Value> = tools.iter().map(|t| t.to_wire()).collect();
        let voice = if cfg.realtime_voice.trim().is_empty() {
            "Tina"
        } else {
            cfg.realtime_voice.trim()
        };
        let session_update = serde_json::json!({
            "type": "session.update",
            "session": {
                "modalities": ["text", "audio"],
                "instructions": instructions,
                "audio": {
                    "input": {"format": {
                        "type": "pcm", "sample_rate": 16000,
                        "sample_format": "s16le", "channels": 1,
                        "packing": "interleaved", "channel_layout": "mono",
                    }},
                    "output": {
                        "format": {
                            "type": "pcm", "sample_rate": 24000,
                            "sample_format": "s16le", "channels": 1,
                        },
                        // Qwen3.8-Omni-Realtime expects the voice under
                        // audio.output; the legacy top-level `voice` field
                        // is compatibility-only and audio.output wins.
                        "voice": voice,
                    },
                },
                "input_audio_transcription": {"model": "qwen3-asr-flash-realtime"},
                "turn_detection": {
                    "type": "server_vad",
                    "threshold": 0.1,
                    "prefix_padding_ms": 500,
                    "silence_duration_ms": 700,
                },
                "tools": wire_tools,
                "tool_choice": "auto",
            },
        });
        let _ = cmd_tx.try_send(session_update.to_string());

        // Writer: forward queued client events to the socket.
        tokio::spawn(async move {
            while let Some(cmd) = cmd_rx.recv().await {
                if sink.send(Message::Text(cmd.into())).await.is_err() {
                    break;
                }
            }
            let _ = sink.close().await;
        });

        // Reader: map server events to RealtimeEvent.
        let reader_gate = gate.clone();
        let reader_cmd = cmd_tx.clone();
        tokio::spawn(async move {
            let mut text_variant: Option<String> = None;
            let mut text_forwarded = false;
            let mut tools = ToolState::default();
            let mut error_emitted = false;

            'outer: while let Some(msg) = stream.next().await {
                let text = match msg {
                    Ok(Message::Text(t)) => t,
                    Ok(Message::Close(_)) => break,
                    Ok(_) => continue,
                    Err(e) => {
                        // A protocol-level reset right after an explicit
                        // upstream error must not mask the real reason.
                        if !error_emitted {
                            let _ = event_tx.send(RealtimeEvent::Error(e.to_string())).await;
                        }
                        break;
                    }
                };
                let v: serde_json::Value = match serde_json::from_str(&text) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                let ty = v["type"].as_str().unwrap_or("");
                // DashScope reports fatal auth/billing failures as a bare
                // JSON payload ({code, message, request_id}) with no `type`
                // and then resets the TCP connection. Surface that reason
                // instead of "Connection reset without closing handshake".
                if ty.is_empty() {
                    if let Some(err) = upstream_error_message(&v) {
                        let _ = event_tx.send(RealtimeEvent::Error(err)).await;
                        error_emitted = true;
                        break 'outer;
                    }
                }
                let mut out: Vec<RealtimeEvent> = Vec::new();
                match ty {
                    "session.updated" => out.push(RealtimeEvent::Ready),
                    "input_audio_buffer.speech_started" => out.push(RealtimeEvent::SpeechStarted),
                    "input_audio_buffer.speech_stopped" => out.push(RealtimeEvent::SpeechStopped),
                    "conversation.item.input_audio_transcription.delta" => {
                        out.push(RealtimeEvent::TranscriptDelta {
                            text: v["text"].as_str().unwrap_or("").to_string(),
                            stash: v["stash"].as_str().unwrap_or("").to_string(),
                        });
                    }
                    "conversation.item.input_audio_transcription.completed" => {
                        out.push(RealtimeEvent::TranscriptCompleted {
                            transcript: v["transcript"].as_str().unwrap_or("").to_string(),
                        });
                    }
                    "response.created" => {
                        {
                            let mut g = reader_gate.lock().unwrap();
                            g.active = true;
                            g.cancelled = false;
                        }
                        text_variant = None;
                        text_forwarded = false;
                        tools.clear();
                        out.push(RealtimeEvent::ResponseCreated);
                    }
                    "response.output_item.added" => {
                        let item = &v["item"];
                        if item["type"].as_str() == Some("function_call") {
                            let call_id = item["call_id"].as_str().or_else(|| item["id"].as_str());
                            let item_id = item["id"].as_str();
                            if let Some(key) = resolve_key(&mut tools, call_id, item_id) {
                                update_call(
                                    &mut tools,
                                    &key,
                                    item["name"].as_str(),
                                    item["arguments"].as_str(),
                                );
                            }
                        }
                    }
                    "response.function_call_arguments.delta" => {
                        if let Some(key) = resolve_key(
                            &mut tools,
                            v["call_id"].as_str(),
                            v["item_id"].as_str(),
                        ) {
                            if let Some(acc) = tools.by_key.get_mut(&key) {
                                acc.arguments
                                    .push_str(v["delta"].as_str().unwrap_or(""));
                            }
                        }
                    }
                    "response.function_call_arguments.done" => {
                        if let Some(key) = resolve_key(
                            &mut tools,
                            v["call_id"].as_str(),
                            v["item_id"].as_str(),
                        ) {
                            update_call(&mut tools, &key, v["name"].as_str(), v["arguments"].as_str());
                            if let Some(ev) = take_tool_event(&mut tools, &key) {
                                out.push(ev);
                            }
                        }
                    }
                    "response.output_item.done" => {
                        let item = &v["item"];
                        if item["type"].as_str() == Some("function_call") {
                            let call_id = item["call_id"].as_str().or_else(|| item["id"].as_str());
                            let item_id = item["id"].as_str();
                            if let Some(key) = resolve_key(&mut tools, call_id, item_id) {
                                update_call(
                                    &mut tools,
                                    &key,
                                    item["name"].as_str(),
                                    item["arguments"].as_str(),
                                );
                                if let Some(ev) = take_tool_event(&mut tools, &key) {
                                    out.push(ev);
                                }
                            }
                        }
                    }
                    t if is_text_delta_event(t) => {
                        if text_variant.is_none() {
                            text_variant = Some(t.to_string());
                        }
                        if text_variant.as_deref() == Some(t) {
                            let delta = v["delta"]
                                .as_str()
                                .or_else(|| v["text"].as_str())
                                .unwrap_or("");
                            if !delta.is_empty() {
                                text_forwarded = true;
                                out.push(RealtimeEvent::ResponseTextDelta(delta.to_string()));
                            }
                        }
                    }
                    t if is_text_done_event(t) => {
                        // Some servers only deliver the full transcript at
                        // done; surface it when no deltas were seen.
                        if !text_forwarded {
                            let full = v["text"]
                                .as_str()
                                .or_else(|| v["transcript"].as_str())
                                .unwrap_or("");
                            if !full.is_empty() {
                                text_forwarded = true;
                                out.push(RealtimeEvent::ResponseTextDelta(full.to_string()));
                            }
                        }
                    }
                    "response.audio.delta" | "response.output_audio.delta" => {
                        if let Some(b64) = v["delta"].as_str() {
                            if let Ok(pcm) = base64::engine::general_purpose::STANDARD.decode(b64) {
                                if !pcm.is_empty() {
                                    out.push(RealtimeEvent::ResponseAudioDelta(pcm));
                                }
                            }
                        }
                    }
                    "response.done" => {
                        if let Some(items) = v["response"]["output"].as_array() {
                            for item in items {
                                if item["type"].as_str() != Some("function_call") {
                                    continue;
                                }
                                let call_id =
                                    item["call_id"].as_str().or_else(|| item["id"].as_str());
                                let item_id = item["id"].as_str();
                                if let Some(key) = resolve_key(&mut tools, call_id, item_id) {
                                    update_call(
                                        &mut tools,
                                        &key,
                                        item["name"].as_str(),
                                        item["arguments"].as_str(),
                                    );
                                    if let Some(ev) = take_tool_event(&mut tools, &key) {
                                        out.push(ev);
                                    }
                                }
                            }
                        }
                        tools.clear();
                        let request_next = {
                            let mut g = reader_gate.lock().unwrap();
                            g.active = false;
                            g.cancelled = false;
                            let pending = g.pending;
                            g.pending = false;
                            pending
                        };
                        out.push(RealtimeEvent::ResponseDone);
                        if request_next {
                            let _ = reader_cmd
                                .try_send(serde_json::json!({"type": "response.create"}).to_string());
                        }
                    }
                    "error" => {
                        let msg = if let Some(friendly) = upstream_error_message(&v) {
                            friendly
                        } else {
                            let raw = v["error"]["message"]
                                .as_str()
                                .or_else(|| v["error"].as_str())
                                .unwrap_or("unknown realtime error");
                            let code = v["error"]["code"]
                                .as_str()
                                .or_else(|| v["code"].as_str())
                                .unwrap_or("");
                            if code.is_empty() {
                                raw.to_string()
                            } else {
                                format!("{code}: {raw}")
                            }
                        };
                        error_emitted = true;
                        out.push(RealtimeEvent::Error(msg));
                    }
                    _ => {}
                }
                for ev in out {
                    if event_tx.send(ev).await.is_err() {
                        break 'outer;
                    }
                }
            }
            let _ = event_tx.send(RealtimeEvent::Closed).await;
        });

        Ok((Self { cmd_tx, gate }, event_rx))
    }

    /// Append a chunk of 16 kHz 16-bit mono PCM (non-blocking; audio frames
    /// are droppable under backpressure).
    pub fn append_audio(&self, pcm: &[u8]) {
        if pcm.is_empty() {
            return;
        }
        let msg = serde_json::json!({
            "type": "input_audio_buffer.append",
            "audio": base64::engine::general_purpose::STANDARD.encode(pcm),
        });
        let _ = self.cmd_tx.try_send(msg.to_string());
    }

    /// Append a JPEG frame (base64, no data-URL prefix) to the realtime image
    /// buffer for video understanding. Qwen3.8-Omni recommends ~1 frame/s and
    /// requires at least one audio frame to have been appended first.
    pub fn append_image_b64(&self, image_b64: &str) {
        if image_b64.is_empty() {
            return;
        }
        let msg = serde_json::json!({
            "type": "input_image_buffer.append",
            "image": image_b64,
        });
        let _ = self.cmd_tx.try_send(msg.to_string());
    }

    /// Cancel the in-progress model response (foreground barge-in only —
    /// background tasks are owned by the daemon and are unaffected).
    pub fn cancel_response(&self) {
        let should_cancel = {
            let mut g = self.gate.lock().unwrap();
            g.pending = false;
            if g.active && !g.cancelled {
                g.cancelled = true;
                true
            } else {
                false
            }
        };
        if should_cancel {
            let _ = self
                .cmd_tx
                .try_send(serde_json::json!({"type": "response.cancel"}).to_string());
        }
    }

    /// Return a function call result to the conversation item backlog.
    /// Call [`Self::request_response`] once all outputs of a response are in.
    pub fn send_tool_result(&self, call_id: &str, output: &str) {
        let msg = serde_json::json!({
            "type": "conversation.item.create",
            "item": {
                "type": "function_call_output",
                "call_id": call_id,
                "output": output,
            },
        });
        let _ = self.cmd_tx.try_send(msg.to_string());
    }

    /// Ask the model to generate a new response. If a response is still
    /// active the request is deferred until `response.done`.
    pub fn request_response(&self) {
        let send_now = {
            let mut g = self.gate.lock().unwrap();
            if g.active {
                g.pending = true;
                false
            } else {
                true
            }
        };
        if send_now {
            let _ = self
                .cmd_tx
                .try_send(serde_json::json!({"type": "response.create"}).to_string());
        }
    }

    /// Inject a user-side text message (generative-UI action turns) and ask
    /// for a response.
    pub fn send_user_text(&self, text: &str) {
        let msg = serde_json::json!({
            "type": "conversation.item.create",
            "item": {
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": text}],
            },
        });
        let _ = self.cmd_tx.try_send(msg.to_string());
        self.request_response();
    }

    pub fn is_response_active(&self) -> bool {
        self.gate.lock().unwrap().active
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use std::time::Duration;
    use tokio_tungstenite::tungstenite::Message as WsMessage;

    fn test_cfg(url: &str) -> VoiceConfig {
        let mut cfg = VoiceConfig::from_env();
        cfg.api_key = "sk-test".into();
        cfg.workspace_id = "ws-test".into();
        cfg.asr_url = url.into();
        cfg.backend = "cloud".into();
        cfg.hybrid = true;
        cfg.realtime_voice = "Tina".into();
        cfg
    }

    async fn next_json<S>(ws: &mut tokio_tungstenite::WebSocketStream<S>) -> serde_json::Value
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        loop {
            let msg = tokio::time::timeout(Duration::from_secs(3), ws.next())
                .await
                .expect("timed out waiting for client frame")
                .expect("stream closed")
                .expect("ws error");
            if let WsMessage::Text(t) = msg {
                return serde_json::from_str(&t).unwrap();
            }
        }
    }

    async fn next_event(rx: &mut mpsc::Receiver<RealtimeEvent>) -> RealtimeEvent {
        tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("timed out waiting for realtime event")
            .expect("event channel closed")
    }

    #[tokio::test]
    async fn configures_session_and_streams_events() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let update = next_json(&mut ws).await;
            assert_eq!(update["type"], "session.update");
            assert_eq!(update["session"]["modalities"][0], "text");
            assert_eq!(update["session"]["modalities"][1], "audio");
            assert!(update["session"].get("voice").is_none());
            assert_eq!(update["session"]["audio"]["output"]["voice"], "Tina");
            assert_eq!(update["session"]["tools"][0]["name"], "task_submit");
            assert_eq!(update["session"]["tools"][0]["type"], "function");
            assert_eq!(update["session"]["tool_choice"], "auto");
            assert_eq!(update["session"]["turn_detection"]["type"], "server_vad");
            assert_eq!(update["session"]["audio"]["input"]["format"]["sample_rate"], 16000);
            assert_eq!(update["session"]["audio"]["output"]["format"]["sample_rate"], 24000);

            ws.send(WsMessage::Text(
                serde_json::json!({"type": "session.updated"}).to_string().into(),
            ))
            .await
            .unwrap();
            ws.send(WsMessage::Text(
                serde_json::json!({"type": "input_audio_buffer.speech_started"})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
            ws.send(WsMessage::Text(
                serde_json::json!({
                    "type": "conversation.item.input_audio_transcription.delta",
                    "text": "你好", "stash": "吗",
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
            ws.send(WsMessage::Text(
                serde_json::json!({
                    "type": "conversation.item.input_audio_transcription.completed",
                    "transcript": "你好吗",
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
            ws.send(WsMessage::Text(
                serde_json::json!({"type": "response.created", "response": {"id": "resp_1"}})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
            let pcm = vec![1u8, 2, 3, 4];
            ws.send(WsMessage::Text(
                serde_json::json!({
                    "type": "response.audio.delta",
                    "delta": base64::engine::general_purpose::STANDARD.encode(&pcm),
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
            ws.send(WsMessage::Text(
                serde_json::json!({"type": "response.audio_transcript.delta", "delta": "好的"})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
            // Alternate text variant for the same response must be deduped.
            ws.send(WsMessage::Text(
                serde_json::json!({"type": "response.text.delta", "delta": "好的"})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
            ws.send(WsMessage::Text(
                serde_json::json!({
                    "type": "response.output_item.added",
                    "item": {"type": "function_call", "id": "item_1", "call_id": "call_1", "name": "task_submit", "arguments": ""},
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
            ws.send(WsMessage::Text(
                serde_json::json!({
                    "type": "response.function_call_arguments.delta",
                    "item_id": "item_1", "call_id": "call_1", "delta": "{\"objective\":\"写报告\"",
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
            ws.send(WsMessage::Text(
                serde_json::json!({
                    "type": "response.function_call_arguments.done",
                    "item_id": "item_1", "call_id": "call_1", "arguments": "{\"objective\":\"写报告\"}",
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
            // Arrives again in output_item.done / response.done: no duplicate.
            ws.send(WsMessage::Text(
                serde_json::json!({
                    "type": "response.output_item.done",
                    "item": {"type": "function_call", "id": "item_1", "call_id": "call_1", "name": "task_submit", "arguments": "{\"objective\":\"写报告\"}"},
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
            ws.send(WsMessage::Text(
                serde_json::json!({
                    "type": "response.done",
                    "response": {
                        "id": "resp_1",
                        "output": [{"type": "function_call", "id": "item_1", "call_id": "call_1", "name": "task_submit", "arguments": "{\"objective\":\"写报告\"}"}],
                    },
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();

            // Tool result + explicit response request (mic audio frames may
            // arrive before them — skip and record).
            let mut result = next_json(&mut ws).await;
            let mut saw_audio = false;
            while result["type"] == "input_audio_buffer.append" {
                saw_audio = true;
                result = next_json(&mut ws).await;
            }
            assert!(saw_audio, "expected an input_audio_buffer.append frame");
            assert_eq!(result["type"], "conversation.item.create");
            assert_eq!(result["item"]["type"], "function_call_output");
            assert_eq!(result["item"]["call_id"], "call_1");
            assert_eq!(result["item"]["output"], "{\"ok\":true}");
            let create = next_json(&mut ws).await;
            assert_eq!(create["type"], "response.create");

            // User text injection (ui action turn) also creates an item.
            let user_msg = next_json(&mut ws).await;
            assert_eq!(user_msg["item"]["type"], "message");
            assert_eq!(user_msg["item"]["role"], "user");
            assert_eq!(user_msg["item"]["content"][0]["text"], "打开页面");
            let create = next_json(&mut ws).await;
            assert_eq!(create["type"], "response.create");

            // Screen-share frames ride the dedicated image buffer.
            let image = next_json(&mut ws).await;
            assert_eq!(image["type"], "input_image_buffer.append");
            assert_eq!(image["image"], "aGVsbG8=");
        });

        let (client, mut rx) = OmniRealtimeClient::connect(
            &test_cfg(&format!("ws://{}/realtime", addr)),
            "你是语音助手",
            &[RealtimeTool::new(
                "task_submit",
                "提交后台任务",
                serde_json::json!({"type": "object"}),
            )],
        )
        .await
        .unwrap();

        assert!(matches!(next_event(&mut rx).await, RealtimeEvent::Ready));
        assert!(matches!(next_event(&mut rx).await, RealtimeEvent::SpeechStarted));
        match next_event(&mut rx).await {
            RealtimeEvent::TranscriptDelta { text, stash } => {
                assert_eq!(text, "你好");
                assert_eq!(stash, "吗");
            }
            other => panic!("unexpected event: {other:?}"),
        }
        match next_event(&mut rx).await {
            RealtimeEvent::TranscriptCompleted { transcript } => {
                assert_eq!(transcript, "你好吗");
            }
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(matches!(next_event(&mut rx).await, RealtimeEvent::ResponseCreated));
        match next_event(&mut rx).await {
            RealtimeEvent::ResponseAudioDelta(pcm) => assert_eq!(pcm, vec![1, 2, 3, 4]),
            other => panic!("unexpected event: {other:?}"),
        }
        match next_event(&mut rx).await {
            RealtimeEvent::ResponseTextDelta(t) => assert_eq!(t, "好的"),
            other => panic!("unexpected event: {other:?}"),
        }
        match next_event(&mut rx).await {
            RealtimeEvent::ToolCall { call_id, name, arguments } => {
                assert_eq!(call_id, "call_1");
                assert_eq!(name, "task_submit");
                assert_eq!(arguments, "{\"objective\":\"写报告\"}");
            }
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(matches!(next_event(&mut rx).await, RealtimeEvent::ResponseDone));

        client.append_audio(&[0u8; 640]);
        client.send_tool_result("call_1", "{\"ok\":true}");
        client.request_response();
        client.send_user_text("打开页面");
        client.append_image_b64("aGVsbG8=");

        server.await.unwrap();
    }

    #[tokio::test]
    async fn cancel_is_gated_and_pending_response_waits_for_done() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let _update = next_json(&mut ws).await;
            ws.send(WsMessage::Text(
                serde_json::json!({"type": "session.updated"}).to_string().into(),
            ))
            .await
            .unwrap();
            ws.send(WsMessage::Text(
                serde_json::json!({"type": "response.created"}).to_string().into(),
            ))
            .await
            .unwrap();

            // Exactly one response.cancel despite two cancel calls.
            let first = next_json(&mut ws).await;
            assert_eq!(first["type"], "response.cancel");
            // A pending response.create must wait for response.done.
            ws.send(WsMessage::Text(
                serde_json::json!({"type": "response.done"}).to_string().into(),
            ))
            .await
            .unwrap();
            let second = next_json(&mut ws).await;
            assert_eq!(second["type"], "response.create");
        });

        let (client, mut rx) = OmniRealtimeClient::connect(
            &test_cfg(&format!("ws://{}/realtime", addr)),
            "instruction",
            &[],
        )
        .await
        .unwrap();
        assert!(matches!(next_event(&mut rx).await, RealtimeEvent::Ready));
        assert!(matches!(next_event(&mut rx).await, RealtimeEvent::ResponseCreated));

        client.cancel_response();
        client.cancel_response();
        // Request while still active: deferred until response.done.
        client.request_response();
        assert!(matches!(next_event(&mut rx).await, RealtimeEvent::ResponseDone));
        // Cancel after done is a no-op.
        tokio::time::sleep(Duration::from_millis(50)).await;
        client.cancel_response();

        server.await.unwrap();
    }

    #[tokio::test]
    async fn surfaces_bare_upstream_error_payload() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let update = next_json(&mut ws).await;
            assert_eq!(update["type"], "session.update");
            // Same shape DashScope sends on billing/auth failures: no `type`,
            // followed by a TCP reset.
            ws.send(WsMessage::Text(
                serde_json::json!({
                    "code": "Arrearage",
                    "message": "Access denied, please make sure your account is in good standing.",
                    "request_id": "req-123",
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
        });

        let (_client, mut rx) = OmniRealtimeClient::connect(
            &test_cfg(&format!("ws://{addr}/realtime")),
            "instruction",
            &[],
        )
        .await
        .unwrap();
        match next_event(&mut rx).await {
            RealtimeEvent::Error(msg) => {
                assert!(msg.contains("Arrearage"), "{msg}");
                assert!(msg.contains("充值"), "{msg}");
                assert!(msg.contains("req-123"), "{msg}");
            }
            other => panic!("expected Error, got {other:?}"),
        }
        assert!(matches!(next_event(&mut rx).await, RealtimeEvent::Closed));
        server.abort();
    }
}
