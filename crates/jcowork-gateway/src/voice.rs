//! Full-duplex voice call channel.
//!
//! Browser mic PCM (16 kHz s16le mono, binary WS frames) is relayed to the
//! Qwen Omni realtime ASR session; server VAD segments utterances and the
//! final transcript runs through the regular agent loop (same RunningTask
//! machinery as the text chat, so "stop" and task occupancy interoperate).
//! Reply text deltas are forwarded to the client verbatim (detailed chat
//! view), while a separate spoken-summary LLM pass rewrites the finished
//! reply into concise colloquial speech for the TTS session, whose PCM audio
//! (24 kHz) streams back as base64 `tts_audio` events.
//!
//! Barge-in: `input_audio_buffer.speech_started` aborts the running agent
//! task, drops the TTS connection and tells the client to flush playback.
//!
//! Semantic gate: before a final transcript starts an agent turn, a cheap
//! heuristic, the owner-voiceprint cosine check (A4, local embeddings only)
//! and a short LLM verdict decide whether the utterance is meaningful
//! speech from the owner (not mic noise / ASR hallucination / bystanders).
//! Rejected text is surfaced as `asr_ignored` and never reaches the agent.
//! Fail-open: any gate error or timeout lets the utterance through.

use axum::extract::ws::{Message, WebSocket};
use base64::Engine;
use futures::{SinkExt, StreamExt};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

use jcowork_agent::r#loop as agent_loop;
use jcowork_agent::r#loop::AgentTurnOptions;
use jcowork_daemon::DaemonEvent;
use jcowork_logs::{build_llm_input, build_llm_output, build_voice_stage, LogEntry, LogWriter};
use jcowork_llm::provider::{LlmProvider, StreamChunk};
use jcowork_tools::base::ToolContext;
use jcowork_voice::{
    AsrEvent, AsrSession, OmniRealtimeClient, RealtimeEvent, RealtimeTool, SpeechSegmenter,
    TtsEvent, TtsSession, VoiceConfig,
};

use crate::router::AppState;
use crate::session::RunningTask;
use crate::ws::TaskSink;

type WsSender = futures::stream::SplitSink<WebSocket, Message>;

async fn send_ev(sender: &mut WsSender, v: serde_json::Value) {
    let _ = sender.send(Message::Text(v.to_string().into())).await;
}

/// Fire-and-forget a voice pipeline milestone into the daily JSONL log so
/// end-to-end latency (ASR → agent → TTS) can be attributed after the fact.
fn log_stage(
    state: &AppState,
    user_id: &str,
    conv: &str,
    epoch: Instant,
    stage: &str,
    data: serde_json::Value,
) {
    let writer = state.log_writer.clone();
    let entry = build_voice_stage(user_id, conv, stage, epoch.elapsed().as_millis() as u64, data);
    tokio::spawn(async move {
        writer.write(&entry).await;
    });
}

/// Per-call TTS measurement state for the stage log.
#[derive(Default)]
struct TtsTrace {
    connect_at: Option<Instant>,
    first_audio_logged: bool,
    bytes: u64,
}

/// Spoken-channel rewrite instruction: the chat list keeps the full detailed
/// reply, while TTS speaks a concise, natural colloquial summary of it.
const SPOKEN_SYSTEM_PROMPT: &str = "你是全双工语音助手的播报改写器。把用户给出的助手回复改写成适合「听」的播报稿：简洁、自然、口语化，1–3 句话、尽量不超过 120 字；保留关键结论、数字与行动建议；不要 Markdown、列表、表格、代码或表情符号；不要新增信息、不要客套开场；使用与回复相同的语言。直接输出播报稿正文。";

/// Rewrite the detailed reply into spoken form and stream it to the voice
/// loop. On any failure falls back to speaking the detailed reply verbatim
/// so the caller still hears an answer.
async fn spoken_summary(
    provider: std::sync::Arc<dyn LlmProvider>,
    detailed: String,
    tx: mpsc::Sender<String>,
    writer: std::sync::Arc<LogWriter>,
    user_id: String,
    conv: String,
    epoch: Instant,
    model: String,
) {
    let start = Instant::now();
    let messages = vec![
        jcowork_llm::provider::ChatMessage {
            role: "system".to_string(),
            content: SPOKEN_SYSTEM_PROMPT.to_string(),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            images: None,
        },
        jcowork_llm::provider::ChatMessage {
            role: "user".to_string(),
            content: detailed.clone(),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            images: None,
        },
    ];
    let mut spoken = String::new();
    let mut usage = None;
    let mut ok = false;
    if let Ok(Ok(mut stream)) = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        provider.chat_stream(&messages, &[]),
    )
    .await
    {
        while let Some(chunk) = stream.next().await {
            match chunk {
                Ok(StreamChunk::Delta(t)) => {
                    spoken.push_str(&t);
                    if tx.send(t).await.is_err() {
                        return; // call hung up / barged in
                    }
                }
                Ok(StreamChunk::Done(u)) => {
                    usage = Some((u.prompt_tokens, u.completion_tokens, u.total_tokens));
                    ok = true;
                    break;
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }
    if !ok || spoken.trim().is_empty() {
        let _ = tx.send(detailed.clone()).await;
        writer
            .write(&build_voice_stage(
                &user_id,
                &conv,
                "spoken_fallback",
                epoch.elapsed().as_millis() as u64,
                serde_json::json!({"completed": ok}),
            ))
            .await;
    }
    let entry = LogEntry::LlmRequest {
        timestamp: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        user_id,
        provider: provider.name().to_string(),
        model,
        duration_ms: start.elapsed().as_millis() as u64,
        input: build_llm_input(&[("system", SPOKEN_SYSTEM_PROMPT), ("user", detailed.as_str())]),
        output: build_llm_output(&spoken, 0, Vec::new(), usage),
    };
    writer.write(&entry).await;
}

/// Ordered spoken source for one reply (路线二 in the full-duplex call):
/// prose markdown goes through the colloquial rewrite, while each interface's
/// `speech` script is read verbatim in reply order — the broadcast script is
/// authoritative, never rewritten. The description JSON never reaches TTS on
/// any path, including the rewrite-failure fallback.
async fn spoken_plan(
    provider: std::sync::Arc<dyn LlmProvider>,
    detailed: String,
    tx: mpsc::Sender<String>,
    writer: std::sync::Arc<LogWriter>,
    user_id: String,
    conv: String,
    epoch: Instant,
    model: String,
) {
    let parts = crate::gen_ui::spoken_parts(&detailed);
    if parts.len() == 1 && matches!(parts[0], crate::gen_ui::SpokenPart::Markdown(_)) {
        // Plain reply: unchanged single-rewrite path.
        return spoken_summary(provider, detailed, tx, writer, user_id, conv, epoch, model).await;
    }
    let mut sent = false;
    for part in parts {
        match part {
            crate::gen_ui::SpokenPart::Speech(script) => {
                writer
                    .write(&build_voice_stage(
                        &user_id,
                        &conv,
                        "ui_speech",
                        epoch.elapsed().as_millis() as u64,
                        serde_json::json!({"chars": script.chars().count()}),
                    ))
                    .await;
                if tx.send(script).await.is_err() {
                    return; // call hung up / barged in
                }
                sent = true;
            }
            crate::gen_ui::SpokenPart::Markdown(md) => {
                // Pump the rewrite deltas in order; the rewrite's own
                // fallback speaks this fence-free prose verbatim.
                let (mtx, mut mrx) = mpsc::channel::<String>(64);
                let join = tokio::spawn(spoken_summary(
                    provider.clone(),
                    md,
                    mtx,
                    writer.clone(),
                    user_id.clone(),
                    conv.clone(),
                    epoch,
                    model.clone(),
                ));
                while let Some(t) = mrx.recv().await {
                    if tx.send(t).await.is_err() {
                        join.abort();
                        return;
                    }
                    sent = true;
                }
                let _ = join.await;
            }
        }
    }
    if !sent {
        // Reply consisted only of invalid interface descriptions: the chat
        // list shows the degraded card; nothing is audible.
        writer
            .write(&build_voice_stage(
                &user_id,
                &conv,
                "spoken_fallback",
                epoch.elapsed().as_millis() as u64,
                serde_json::json!({"reason": "ui_only_invalid"}),
            ))
            .await;
    }
}

/// Semantic-gate instruction: decide whether an ASR final is intentional,
/// meaningful speech before it is allowed to start an agent turn.
const GATE_SYSTEM_PROMPT: &str = "你是语音助手的输入把关器。用户对着麦克风说话，ASR 把音频转成文本。判断这句文本是否是用户有意说出、有意义的内容：完整的问题/请求/陈述，或对助手的简短指令（如“继续”“停”“好的”）都算有意义。麦克风杂音导致的识别幻觉、无意义语气词堆砌、无法理解的半截碎片判 NO。拿不准时判 YES。只输出 YES 或 NO，不要解释。";

/// Cheap pre-filter for transcripts that are obviously not speech: only
/// punctuation, or a couple of filler sounds ("嗯", "啊啊啊"). Everything
/// else goes to the LLM verdict.
fn obvious_noise(text: &str) -> bool {
    const FILLERS: &[char] = &[
        '嗯', '啊', '呃', '哦', '唔', '嘶', '唉', '哎', '呵', '哈', '嘿', '喂', '嘛', '噢',
    ];
    let core: Vec<char> = text
        .chars()
        .filter(|c| {
            !c.is_whitespace()
                && !c.is_ascii_punctuation()
                && !matches!(
                    c,
                    '，' | '。' | '？' | '！' | '、' | '…' | '·' | '～'
                        | '“' | '”' | '‘' | '’' | '（' | '）' | '—' | '：' | '；'
                )
        })
        .collect();
    if core.is_empty() {
        return true;
    }
    core.len() <= 3 && core.iter().all(|c| FILLERS.contains(c))
}

/// LLM decision model for the ASR final. Returns whether the utterance may
/// proceed to the agent. Fail-open: only a completed, explicit "NO" rejects;
/// timeouts, stream errors and unparsable verdicts all accept so a flaky
/// model can never mute the user. The verdict is logged as an llm_request.
async fn semantic_gate(
    provider: std::sync::Arc<dyn LlmProvider>,
    transcript: &str,
    writer: std::sync::Arc<LogWriter>,
    user_id: String,
    model: String,
) -> bool {
    let start = Instant::now();
    let messages = vec![
        jcowork_llm::provider::ChatMessage {
            role: "system".to_string(),
            content: GATE_SYSTEM_PROMPT.to_string(),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            images: None,
        },
        jcowork_llm::provider::ChatMessage {
            role: "user".to_string(),
            content: transcript.to_string(),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            images: None,
        },
    ];
    let mut verdict = String::new();
    let mut completed = false;
    if let Ok(Ok(mut stream)) = tokio::time::timeout(
        std::time::Duration::from_secs(6),
        provider.chat_stream(&messages, &[]),
    )
    .await
    {
        while let Some(chunk) = stream.next().await {
            match chunk {
                Ok(StreamChunk::Delta(t)) => {
                    verdict.push_str(&t);
                    if verdict.len() > 32 {
                        break;
                    }
                }
                Ok(StreamChunk::Done(_)) => {
                    completed = true;
                    break;
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }
    let upper = verdict.to_uppercase();
    let first_word = upper
        .split(|c: char| !c.is_ascii_alphabetic())
        .find(|s| !s.is_empty());
    let accept = !(completed && first_word == Some("NO"));
    let entry = LogEntry::LlmRequest {
        timestamp: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        user_id,
        provider: provider.name().to_string(),
        model,
        duration_ms: start.elapsed().as_millis() as u64,
        input: build_llm_input(&[("system", GATE_SYSTEM_PROMPT), ("user", transcript)]),
        output: build_llm_output(&verdict, 0, Vec::new(), None),
    };
    writer.write(&entry).await;
    accept
}

/// Lazily (re)connect the per-reply TTS session. `force_local` pins the
/// reconnect to the local sidecar after a cloud TTS session failed mid-call.
#[allow(clippy::too_many_arguments)]
async fn ensure_tts(
    cfg: &VoiceConfig,
    tts: &mut Option<TtsSession>,
    tts_rx: &mut Option<mpsc::Receiver<TtsEvent>>,
    sender: &mut WsSender,
    state: &AppState,
    user_id: &str,
    conv: &str,
    epoch: Instant,
    trace: &mut TtsTrace,
    force_local: bool,
) {
    if tts.is_some() {
        return;
    }
    let connect_at = Instant::now();
    match TtsSession::connect_with_fallback(cfg, force_local).await {
        Ok((client, rx, fell_back)) => {
            let backend = client.backend();
            *tts = Some(client);
            *tts_rx = Some(rx);
            *trace = TtsTrace { connect_at: Some(Instant::now()), ..Default::default() };
            log_stage(state, user_id, conv, epoch, "tts_connect", serde_json::json!({
                "connect_ms": connect_at.elapsed().as_millis() as u64,
                "backend": backend,
            }));
            if fell_back {
                log_stage(state, user_id, conv, epoch, "backend_fallback", serde_json::json!({
                    "component": "tts", "from": "cloud", "to": "local",
                }));
            }
        }
        Err(e) => {
            log_stage(state, user_id, conv, epoch, "tts_error", serde_json::json!({
                "source": "connect", "message": e.to_string(),
            }));
            send_ev(sender, serde_json::json!({
                "type": "error", "message": format!("语音合成连接失败: {}", e),
            }))
            .await;
        }
    }
}

/// Handle one voice call WebSocket.
///
/// Routes to the hybrid full-duplex pipeline (Qwen Omni realtime foreground +
/// daemon background tasks) when enabled and cloud-configured; otherwise the
/// legacy ASR + agent loop + TTS pipeline runs. Fallback switch:
/// `JCWORK_VOICE_HYBRID=off` (or admin `hybrid=false`), local backend, or
/// missing cloud/workspace credentials.
pub async fn voice_ws_handler(ws: WebSocket, user_id: String, conv: String, state: AppState) {
    // Snapshot the live config: an admin edit mid-call applies to the next
    // call, not to the speech sessions already open on this one.
    let voice_cfg = state.voice.read().expect("voice config lock poisoned").clone();

    if !voice_cfg.is_configured() {
        let (mut ws_sender, _) = ws.split();
        send_ev(&mut ws_sender, serde_json::json!({
            "type": "error",
            "message": "语音服务未配置：请配置云端 DASHSCOPE_API_KEY + JCWORK_VOICE_WORKSPACE_ID，或启动本地语音服务（scripts/setup-voice-lite.sh）",
        }))
        .await;
        return;
    }

    if voice_cfg.hybrid_enabled() {
        hybrid_voice_ws_handler(ws, user_id, conv, state, voice_cfg).await;
    } else {
        voice_ws_handler_legacy(ws, user_id, conv, state, voice_cfg).await;
    }
}

/// Legacy voice call pipeline: Omni ASR → agent loop → spoken rewrite → TTS.
async fn voice_ws_handler_legacy(
    ws: WebSocket,
    user_id: String,
    conv: String,
    state: AppState,
    voice_cfg: VoiceConfig,
) {
    let (mut ws_sender, mut ws_receiver) = ws.split();

    // ── Wait for the start message (history + model) ──
    let mut history: Vec<jcowork_llm::provider::ChatMessage> = Vec::new();
    let mut model = state.llm_router.read().unwrap().for_user(&user_id).default_for(&state.default_model);
    loop {
        match ws_receiver.next().await {
            Some(Ok(Message::Text(text))) => {
                let v: serde_json::Value = match serde_json::from_str(&text) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                match v["type"].as_str().unwrap_or("") {
                    "start" => {
                        if let Some(m) = v["model"].as_str() {
                            if !m.is_empty() {
                                model = m.to_string();
                            }
                        }
                        if let Some(msgs) = v["history"].as_array() {
                            for m in msgs {
                                let role = m["role"].as_str().unwrap_or("");
                                let content = m["content"].as_str().unwrap_or("");
                                if (role == "user" || role == "assistant") && !content.trim().is_empty() {
                                    history.push(jcowork_llm::provider::ChatMessage {
                                        role: role.to_string(),
                                        content: content.to_string(),
                                        tool_calls: None,
                                        tool_call_id: None,
                                        reasoning_content: None,
                                        images: None,
                                    });
                                }
                            }
                        }
                        break;
                    }
                    "stop" => return,
                    _ => continue,
                }
            }
            Some(Ok(Message::Close(_))) | None => return,
            Some(Err(_)) => return,
            _ => continue,
        }
    }

    // ── Identity, skills and system prompt (same as the text chat) ──
    let call_epoch = Instant::now();
    // Semantic gate on ASR finals; JCWORK_VOICE_SEMANTIC_GATE=off disables it.
    let gate_enabled = !matches!(
        std::env::var("JCWORK_VOICE_SEMANTIC_GATE").as_deref(),
        Ok("off") | Ok("0") | Ok("false")
    );
    // Confirmed barge-in (default): a raw VAD edge no longer kills the TTS
    // session — mic echo / bystander speech kept cutting replies before the
    // first audio packet. The interruption lands only when an ASR final
    // passes the gates. JCWORK_VOICE_BARGEIN=instant restores the old behavior.
    let bargein_instant = matches!(
        std::env::var("JCWORK_VOICE_BARGEIN").as_deref(),
        Ok("instant")
    );
    log_stage(&state, &user_id, &conv, call_epoch, "session_start", serde_json::json!({
        "model": model, "history_len": history.len(), "backend": voice_cfg.backend,
    }));
    let mut turn_epoch: Option<Instant> = None;
    let mut turn_seq: u32 = 0;
    let mut first_text_logged = false;
    let mut tts_trace = TtsTrace::default();
    // Dual output: chat gets the detailed deltas verbatim (reply_text), TTS
    // gets a concise colloquial rewrite streamed over spoken_rx.
    let mut reply_text = String::new();
    let mut spoken_rx: Option<mpsc::Receiver<String>> = None;
    let mut spoken_join: Option<tokio::task::JoinHandle<()>> = None;
    let mut spoken_start_at: Option<Instant> = None;
    let mut spoken_first_logged = false;
    let custom_identity = agent_loop::load_agent_identity(&state.memory_manager, &user_id).await;
    let (skill_prompt, enabled_skill_ids) =
        agent_loop::build_skill_prompt(&state.memory_manager, &state.skill_manager, &user_id).await;
    let system_prompt =
        agent_loop::build_system_prompt_with_identity(custom_identity.as_deref(), &skill_prompt);
    history.insert(0, jcowork_llm::provider::ChatMessage {
        role: "system".to_string(),
        content: system_prompt.clone(),
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
        images: None,
    });

    // ── Upstream ASR session (cloud-preferred with automatic local fallback) ──
    let (mut asr, mut asr_rx, asr_fell_back) =
        match AsrSession::connect_with_fallback(&voice_cfg).await {
            Ok(v) => v,
            Err(e) => {
                log_stage(&state, &user_id, &conv, call_epoch, "asr_error", serde_json::json!({
                    "source": "connect", "message": e.to_string(),
                }));
                send_ev(&mut ws_sender, serde_json::json!({
                    "type": "error", "message": format!("语音识别连接失败: {}", e),
                }))
                .await;
                return;
            }
        };
    let mut asr_backend = asr.backend();
    // Once the call fell back to local, never bounce back to cloud mid-call.
    let mut asr_fell_back = asr_fell_back;
    if asr_fell_back {
        log_stage(&state, &user_id, &conv, call_epoch, "backend_fallback", serde_json::json!({
            "component": "asr", "from": "cloud", "to": "local", "source": "connect",
        }));
    }

    let mut live_task_rx: Option<tokio::sync::broadcast::Receiver<String>> = None;
    let mut tts: Option<TtsSession> = None;
    let mut tts_rx: Option<mpsc::Receiver<TtsEvent>> = None;
    // Set after a cloud TTS session errors mid-call: subsequent reconnects
    // go straight to the local sidecar.
    let mut force_local_tts = false;
    let mut segmenter = SpeechSegmenter::new();
    // Model of the turn currently running (session model, or a per-event
    // override for generative-UI actions) — the spoken rewrite must use the
    // same model as the turn it summarizes.
    let mut turn_model = model.clone();

    // Shared turn bootstrap: a voice utterance and a generative-UI action run
    // the same detached background task (shared with the text chat), so the
    // spoken rewrite, barge-in and history semantics stay identical.
    macro_rules! spawn_turn {
        ($content:expr, $provider:expr, $turn_model:expr) => {{
            let content = $content;
            let provider = $provider;
            turn_model = $turn_model;
            // A text-chat task may still be running for this
            // conversation — voice input interrupts it.
            if let Some(task) = state.session_manager.get_task(&conv) {
                if task.is_running() {
                    task.abort();
                    task.emit(serde_json::json!({"type": "stopped"}).to_string());
                } else if let Some(h) = task.take_final_history() {
                    history = h;
                }
            }

            // Reset the system prompt and append the utterance.
            if !history.is_empty() {
                history[0].content = system_prompt.clone();
                // Live generative-UI state (control values + browsing
                // context) — reference only, same block as the text chat.
                let ui_block = state.session_manager.ui_state(&conv).lock().unwrap().prompt_block();
                if let Some(block) = ui_block {
                    history[0].content.push_str(&block);
                }
            }
            history.push(jcowork_llm::provider::ChatMessage {
                role: "user".to_string(),
                content: content.clone(),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                images: None,
            });

            let mut tools = agent_loop::filter_tools_by_skill(
                &state.tool_registry.all_schemas(), &enabled_skill_ids,
            );
            // Public-account tools need @mentions, which voice
            // input does not carry.
            tools.retain(|t| {
                t.function.name != "public_doc_search"
                    && t.function.name != "public_doc_content"
            });

            let workspace_root = format!("{}/{}/workspace", state.data_dir, user_id);
            let _ = tokio::fs::create_dir_all(&workspace_root).await;
            let tool_ctx = ToolContext {
                user_id: user_id.clone(),
                workspace_root,
                source_root: None,
                mentioned_public_users: Vec::new(),
                model: Some(turn_model.clone()),
            };
            let active_reminders = state.cron_scheduler.list_reminders(&user_id).await;
            let active_cron_jobs = state.cron_scheduler.list_cron_jobs(&user_id).await;
            let pre_context = agent_loop::build_reminder_context_msg(
                &active_reminders, &active_cron_jobs,
            );

            // Run the turn as a detached background task keyed by
            // the conversation — shared with the text chat.
            let task = RunningTask::new(content.clone());
            state.session_manager.set_task(&conv, task.clone());
            let (task_rx, _snapshot) = task.attach();
            live_task_rx = Some(task_rx);
            if let Some(j) = spoken_join.take() {
                j.abort();
            }
            spoken_rx = None;
            reply_text.clear();
            segmenter = SpeechSegmenter::new();

            let history_snapshot = history.clone();
            let user_id_task = user_id.clone();
            let model_task = turn_model.clone();
            let task_for_spawn = task.clone();
            let tool_registry_task = state.tool_registry.clone();
            let log_writer_task = state.log_writer.clone();

            let join = tokio::spawn(async move {
                struct RunGuard(std::sync::Arc<RunningTask>);
                impl Drop for RunGuard {
                    fn drop(&mut self) {
                        self.0.set_finished();
                    }
                }
                let _guard = RunGuard(task_for_spawn.clone());

                let mut sink = TaskSink { task: task_for_spawn.clone() };
                let mut task_history = history_snapshot;

                let result = agent_loop::run_turn(AgentTurnOptions {
                    history: &mut task_history,
                    tools: &tools,
                    provider,
                    tool_registry: tool_registry_task,
                    tool_ctx: &tool_ctx,
                    pre_context: pre_context.as_ref(),
                    max_turns: 30,
                    llm_timeout_secs: 60,
                    stream_timeout_secs: 120,
                    tool_timeout_secs: 30,
                    output: &mut sink,
                    user_id: &user_id_task,
                    model: &model_task,
                    log_writer: Some(log_writer_task),
                }).await;

                if !result.completed {
                    task_for_spawn.emit(
                        serde_json::json!({"type": "text_delta", "content": "我已完成处理，但没有生成最终回答，请再问我一次。"})
                            .to_string(),
                    );
                    task_for_spawn.emit(
                        serde_json::json!({"type": "done", "usage": {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0}})
                            .to_string(),
                    );
                }
                task_for_spawn.set_final_history(task_history);
            });
            task.set_abort_handle(join.abort_handle());
        }};
    }

    loop {
        tokio::select! {
            // ── Client frames: binary mic audio / JSON control ──
            msg = ws_receiver.next() => {
                match msg {
                    Some(Ok(Message::Binary(buf))) => asr.append_audio(&buf),
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                            match v["type"].as_str().unwrap_or("") {
                                "stop" => break,
                                "ui_event" => {
                                    // Generative-UI interaction during the call:
                                    // same three-kind contract as the chat WS.
                                    let ack = |ok: bool, error: Option<String>| {
                                        serde_json::json!({"type": "ui_event_ack", "ok": ok, "error": error})
                                    };
                                    let ev: crate::gen_ui::UiEvent =
                                        match serde_json::from_value(v["event"].clone()) {
                                            Ok(e) => e,
                                            Err(_) => {
                                                send_ev(&mut ws_sender, ack(false, Some("event 缺失或非法".into()))).await;
                                                continue;
                                            }
                                        };
                                    let ui = state.session_manager.ui_state(&conv);
                                    match ev.kind.as_str() {
                                        "value" | "context" => {
                                            let result = {
                                                let mut s = ui.lock().unwrap();
                                                if ev.kind == "value" { s.apply_value(&ev) } else { s.apply_context(&ev) }
                                            };
                                            let msg = match result {
                                                Ok(()) => ack(true, None),
                                                Err(e) => ack(false, Some(e)),
                                            };
                                            send_ev(&mut ws_sender, msg).await;
                                            continue;
                                        }
                                        "action" => {
                                            if let Err(e) = crate::gen_ui::UiState::validate_action(&ev) {
                                                send_ev(&mut ws_sender, ack(false, Some(e))).await;
                                                continue;
                                            }
                                            // Busy: reject WITHOUT consuming the
                                            // idempotency key so the tap stays retryable.
                                            if state.session_manager.get_task(&conv).map(|t| t.is_running()).unwrap_or(false) {
                                                send_ev(&mut ws_sender, ack(false, Some("当前对话已有任务正在运行，请等待完成后再试".into()))).await;
                                                continue;
                                            }
                                            // Per-event model override — same contract
                                            // as the chat WS; falls back to the call's
                                            // session model. Resolve BEFORE dedup and
                                            // before cutting playback: a tap that cannot
                                            // run must ack false once, stay retryable
                                            // (key unconsumed), not silence the call nor
                                            // leave an orphan ui_turn bubble.
                                            let ev_model = v["model"].as_str()
                                                .filter(|m| !m.is_empty())
                                                .unwrap_or(&model)
                                                .to_string();
                                            let provider = {
                                                let router = state.llm_router.read().unwrap();
                                                router.for_user(&user_id).get_provider(&ev_model)
                                            };
                                            let provider = match provider {
                                                Ok(p) => p,
                                                Err(e) => {
                                                    send_ev(&mut ws_sender, ack(false, Some(e.to_string()))).await;
                                                    continue;
                                                }
                                            };
                                            let duplicate = {
                                                let mut s = ui.lock().unwrap();
                                                let dup = s.seen_request(&ev.request_id);
                                                if !dup {
                                                    s.apply_action(&ev);
                                                }
                                                dup
                                            };
                                            send_ev(&mut ws_sender, ack(true, None)).await;
                                            if duplicate {
                                                // Idempotent replay — no new turn.
                                                continue;
                                            }
                                            // A tap is an explicit interruption: cut
                                            // playback like a confirmed barge-in, then
                                            // run the turn on THIS channel so the answer
                                            // is spoken through the call TTS.
                                            tts = None;
                                            tts_rx = None;
                                            if let Some(j) = spoken_join.take() {
                                                j.abort();
                                            }
                                            send_ev(&mut ws_sender, serde_json::json!({"type": "tts_cancel"})).await;
                                            turn_seq += 1;
                                            turn_epoch = Some(Instant::now());
                                            first_text_logged = false;
                                            log_stage(&state, &user_id, &conv, call_epoch, "ui_action", serde_json::json!({
                                                "seq": turn_seq, "ui": ev.ui_id, "action": ev.action_id,
                                            }));
                                            send_ev(&mut ws_sender, serde_json::json!({
                                                "type": "ui_turn", "text": ev.content,
                                            })).await;
                                            spawn_turn!(ev.content.clone(), provider, ev_model);
                                        }
                                        other => {
                                            send_ev(&mut ws_sender, ack(false, Some(format!("未知事件类型 {}", other)))).await;
                                            continue;
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    _ => {}
                }
            }
            // ── ASR events ──
            ev = asr_rx.recv() => {
                match ev {
                    Some(AsrEvent::Ready) => {
                        log_stage(&state, &user_id, &conv, call_epoch, "asr_ready", serde_json::json!({
                            "backend": asr_backend,
                        }));
                        send_ev(&mut ws_sender, serde_json::json!({"type": "voice_ready"})).await;
                    }
                    Some(AsrEvent::SpeechStarted) => {
                        if bargein_instant {
                            // Legacy barge-in: abort any running reply and flush
                            // audio on the raw VAD edge.
                            let mut aborted = false;
                            if let Some(task) = state.session_manager.get_task(&conv) {
                                if task.abort() {
                                    aborted = true;
                                    task.emit(serde_json::json!({"type": "stopped"}).to_string());
                                }
                            }
                            log_stage(&state, &user_id, &conv, call_epoch, "barge_in", serde_json::json!({
                                "aborted_task": aborted,
                            }));
                            tts = None;
                            tts_rx = None;
                            if let Some(j) = spoken_join.take() {
                                j.abort();
                            }
                            spoken_rx = None;
                            reply_text.clear();
                            segmenter = SpeechSegmenter::new();
                            send_ev(&mut ws_sender, serde_json::json!({"type": "tts_cancel"})).await;
                            send_ev(&mut ws_sender, serde_json::json!({"type": "user_speaking"})).await;
                        } else {
                            // Confirmed mode: only note the candidate; playback
                            // and the running reply survive until a final passes
                            // the gates (see TranscriptCompleted).
                            log_stage(&state, &user_id, &conv, call_epoch, "barge_in_candidate", serde_json::json!({}));
                        }
                    }
                    Some(AsrEvent::TranscriptDelta { text, stash }) => {
                        send_ev(&mut ws_sender, serde_json::json!({
                            "type": "asr_partial", "text": format!("{}{}", text, stash),
                        })).await;
                    }
                    Some(AsrEvent::TranscriptCompleted { transcript, speaker }) => {
                        let transcript = transcript.trim().to_string();
                        if transcript.is_empty() {
                            continue;
                        }
                        let provider = {
                            let router = state.llm_router.read().unwrap();
                            router.for_user(&user_id).get_provider(&model)
                        };
                        let provider = match provider {
                            Ok(p) => p,
                            Err(e) => {
                                send_ev(&mut ws_sender, serde_json::json!({
                                    "type": "error", "message": e.to_string(),
                                })).await;
                                continue;
                            }
                        };

                        // Gates in cost order: heuristic noise → owner
                        // voiceprint (local cosine, ~0 ms, saves the LLM call
                        // on bystander speech) → LLM semantic verdict. Only
                        // meaningful speech from the owner starts an agent
                        // turn; every rejection is fail-open on gate errors.
                        let gate_at = Instant::now();
                        let mut decision: Option<(bool, &str, serde_json::Value)> = None;
                        if gate_enabled && obvious_noise(&transcript) {
                            decision = Some((false, "heuristic", serde_json::json!({})));
                        }
                        if decision.is_none() {
                            if let Some(score) = crate::voiceprint::reject_score(
                                &state.data_dir,
                                &user_id,
                                speaker.as_deref(),
                                voice_cfg.voiceprint_threshold,
                            )
                            .await
                            {
                                decision = Some((false, "voiceprint", serde_json::json!({"score": score})));
                            }
                        }
                        if decision.is_none() && gate_enabled {
                            let ok = semantic_gate(
                                provider.clone(),
                                &transcript,
                                state.log_writer.clone(),
                                user_id.clone(),
                                model.clone(),
                            )
                            .await;
                            decision = Some((ok, "llm", serde_json::json!({})));
                        }
                        if let Some((accept, reason, extra)) = decision {
                            let mut data = serde_json::json!({
                                "decision": if accept { "accept" } else { "reject" },
                                "reason": reason,
                                "gate_ms": gate_at.elapsed().as_millis() as u64,
                                "text": transcript,
                            });
                            if let (Some(obj), Some(extra)) = (data.as_object_mut(), extra.as_object()) {
                                for (k, v) in extra {
                                    obj.insert(k.clone(), v.clone());
                                }
                            }
                            log_stage(&state, &user_id, &conv, call_epoch, "asr_gate", data);
                            if !accept {
                                send_ev(&mut ws_sender, serde_json::json!({
                                    "type": "asr_ignored", "text": transcript,
                                })).await;
                                continue;
                            }
                        }

                        // Confirmed barge-in: the utterance passed every gate,
                        // so NOW cut the previous reply (task abort happens
                        // below) and flush client playback. Rejected finals
                        // never reach this point — TTS keeps playing.
                        if !bargein_instant {
                            log_stage(&state, &user_id, &conv, call_epoch, "barge_in_confirmed", serde_json::json!({
                                "text": transcript,
                            }));
                            tts = None;
                            tts_rx = None;
                            send_ev(&mut ws_sender, serde_json::json!({"type": "tts_cancel"})).await;
                            send_ev(&mut ws_sender, serde_json::json!({"type": "user_speaking"})).await;
                        }

                        turn_seq += 1;
                        turn_epoch = Some(Instant::now());
                        first_text_logged = false;
                        log_stage(&state, &user_id, &conv, call_epoch, "asr_final", serde_json::json!({
                            "seq": turn_seq, "text": transcript,
                        }));
                        send_ev(&mut ws_sender, serde_json::json!({
                            "type": "asr_final", "text": transcript,
                        })).await;

                        // A text-chat task may still be running for this
                        // conversation — voice input interrupts it.
                        spawn_turn!(transcript.clone(), provider.clone(), model.clone());
                    }
                    Some(AsrEvent::Error(e)) => {
                        // A cloud ASR failure mid-call: try the local sidecar
                        // once before surfacing the error to the caller.
                        if asr_backend == "cloud" && !asr_fell_back {
                            let mut lcfg = voice_cfg.clone();
                            lcfg.backend = "local".to_string();
                            if let Ok((new_asr, new_rx)) = AsrSession::connect(&lcfg).await {
                                log_stage(&state, &user_id, &conv, call_epoch, "backend_fallback", serde_json::json!({
                                    "component": "asr", "from": "cloud", "to": "local",
                                    "source": "error", "reason": e,
                                }));
                                asr = new_asr;
                                asr_rx = new_rx;
                                asr_backend = "local";
                                asr_fell_back = true;
                                continue;
                            }
                        }
                        log_stage(&state, &user_id, &conv, call_epoch, "asr_error", serde_json::json!({
                            "message": e, "backend": asr_backend,
                        }));
                        send_ev(&mut ws_sender, serde_json::json!({
                            "type": "error", "message": format!("语音识别错误: {}", e),
                        })).await;
                    }
                    Some(AsrEvent::Closed) | None => {
                        // Same fallback on a dropped cloud connection: keep
                        // the call alive on the local sidecar when possible.
                        if asr_backend == "cloud" && !asr_fell_back {
                            let mut lcfg = voice_cfg.clone();
                            lcfg.backend = "local".to_string();
                            if let Ok((new_asr, new_rx)) = AsrSession::connect(&lcfg).await {
                                log_stage(&state, &user_id, &conv, call_epoch, "backend_fallback", serde_json::json!({
                                    "component": "asr", "from": "cloud", "to": "local", "source": "closed",
                                }));
                                asr = new_asr;
                                asr_rx = new_rx;
                                asr_backend = "local";
                                asr_fell_back = true;
                                continue;
                            }
                        }
                        log_stage(&state, &user_id, &conv, call_epoch, "asr_closed", serde_json::json!({
                            "backend": asr_backend,
                        }));
                        send_ev(&mut ws_sender, serde_json::json!({
                            "type": "error", "message": "语音识别连接已断开",
                        })).await;
                        break;
                    }
                    Some(AsrEvent::SpeechStopped) => {}
                }
            }
            // ── TTS audio / lifecycle ──
            ev = async {
                match tts_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                match ev {
                    Some(TtsEvent::AudioDelta(pcm)) => {
                        tts_trace.bytes += pcm.len() as u64;
                        if !tts_trace.first_audio_logged {
                            tts_trace.first_audio_logged = true;
                            if let Some(at) = tts_trace.connect_at {
                                log_stage(&state, &user_id, &conv, call_epoch, "tts_first_audio", serde_json::json!({
                                    "ttfa_ms": at.elapsed().as_millis() as u64,
                                    "bytes": pcm.len(),
                                }));
                            }
                        }
                        send_ev(&mut ws_sender, serde_json::json!({
                            "type": "tts_audio",
                            "data": base64::engine::general_purpose::STANDARD.encode(&pcm),
                        })).await;
                    }
                    Some(TtsEvent::Error(e)) => {
                        log_stage(&state, &user_id, &conv, call_epoch, "tts_error", serde_json::json!({
                            "message": e, "backend": tts.as_ref().map(|t| t.backend()),
                        }));
                        // A broken cloud TTS session pins the rest of the
                        // call to local; drop it so the next sentence
                        // reconnects through ensure_tts.
                        if tts.as_ref().map(|t| t.backend()) == Some("cloud") {
                            force_local_tts = true;
                            tts = None;
                            tts_rx = None;
                        }
                        send_ev(&mut ws_sender, serde_json::json!({
                            "type": "error", "message": format!("语音合成错误: {}", e),
                        })).await;
                    }
                    Some(TtsEvent::Closed) | None => {
                        log_stage(&state, &user_id, &conv, call_epoch, "tts_closed", serde_json::json!({
                            "bytes": tts_trace.bytes,
                        }));
                        tts = None;
                        tts_rx = None;
                    }
                    Some(TtsEvent::ResponseDone) => {
                        log_stage(&state, &user_id, &conv, call_epoch, "tts_done", serde_json::json!({
                            "bytes": tts_trace.bytes,
                            "audio_ms": tts_trace.bytes / 48,
                            "synth_ms": tts_trace.connect_at.map(|at| at.elapsed().as_millis() as u64),
                        }));
                    }
                }
            }
            // ── Spoken-summary stream: the only feed into TTS ──
            chunk = async {
                match spoken_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                match chunk {
                    Some(text) => {
                        if !spoken_first_logged {
                            spoken_first_logged = true;
                            if let Some(at) = spoken_start_at {
                                log_stage(&state, &user_id, &conv, call_epoch, "spoken_first_text", serde_json::json!({
                                    "seq": turn_seq,
                                    "spoken_ms": at.elapsed().as_millis() as u64,
                                }));
                            }
                        }
                        for sentence in segmenter.push(&text) {
                            ensure_tts(&voice_cfg, &mut tts, &mut tts_rx, &mut ws_sender, &state, &user_id, &conv, call_epoch, &mut tts_trace, force_local_tts).await;
                            if let Some(t) = tts.as_ref() {
                                t.append_text(&sentence);
                            }
                        }
                    }
                    None => {
                        // Rewrite stream finished: flush the tail and close.
                        if let Some(rest) = segmenter.flush() {
                            ensure_tts(&voice_cfg, &mut tts, &mut tts_rx, &mut ws_sender, &state, &user_id, &conv, call_epoch, &mut tts_trace, force_local_tts).await;
                            if let Some(t) = tts.as_ref() {
                                t.append_text(&rest);
                            }
                        }
                        if let Some(t) = tts.as_ref() {
                            t.finish();
                        }
                        spoken_rx = None;
                        spoken_join = None;
                    }
                }
            }
            // ── Agent task events: forward to client + collect for rewrite ──
            ev = async {
                match live_task_rx.as_mut() {
                    Some(rx) => match rx.recv().await {
                        Ok(ev) => Some(ev),
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                            Some(format!("__LAGGED__:{}", n))
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                            std::future::pending::<Option<String>>().await
                        }
                    },
                    None => std::future::pending::<Option<String>>().await,
                }
            } => {
                let Some(ev) = ev else { continue };
                if ev.starts_with("__LAGGED__:") {
                    // Voice audio cannot be replayed meaningfully — drop the
                    // connection so the client ends the call cleanly.
                    tracing::warn!(user_id = %user_id, conv = %conv, "Voice event receiver lagged; closing");
                    break;
                }
                let _ = ws_sender.send(Message::Text(ev.clone().into())).await;

                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&ev) {
                    match v["type"].as_str().unwrap_or("") {
                        "text_delta" => {
                            let content = v["content"].as_str().unwrap_or("");
                            if !first_text_logged {
                                first_text_logged = true;
                                if let Some(te) = turn_epoch {
                                    log_stage(&state, &user_id, &conv, call_epoch, "reply_first_text", serde_json::json!({
                                        "seq": turn_seq,
                                        "turn_ms": te.elapsed().as_millis() as u64,
                                    }));
                                }
                            }
                            // Chat view only — TTS is fed by the spoken rewrite.
                            reply_text.push_str(content);
                        }
                        "done" => {
                            log_stage(&state, &user_id, &conv, call_epoch, "turn_done", serde_json::json!({
                                "seq": turn_seq,
                                "turn_ms": turn_epoch.map(|te| te.elapsed().as_millis() as u64),
                            }));
                            let detailed = std::mem::take(&mut reply_text);
                            if detailed.trim().is_empty() {
                                continue;
                            }
                            if let Some(j) = spoken_join.take() {
                                j.abort();
                            }
                            spoken_start_at = Some(Instant::now());
                            spoken_first_logged = false;
                            log_stage(&state, &user_id, &conv, call_epoch, "spoken_start", serde_json::json!({
                                "seq": turn_seq,
                                "chars": detailed.chars().count(),
                            }));
                            let provider = {
                                let router = state.llm_router.read().unwrap();
                                router.for_user(&user_id).get_provider(&turn_model)
                            };
                            match provider {
                                Ok(p) => {
                                    let (tx, rx) = mpsc::channel::<String>(64);
                                    spoken_rx = Some(rx);
                                    let writer = state.log_writer.clone();
                                    let uid = user_id.clone();
                                    let cv = conv.clone();
                                    let mdl = turn_model.clone();
                                    spoken_join = Some(tokio::spawn(spoken_plan(
                                        p, detailed, tx, writer, uid, cv, call_epoch, mdl,
                                    )));
                                }
                                Err(e) => {
                                    // No provider: speak the interface-free
                                    // source verbatim (prose + speech scripts).
                                    log_stage(&state, &user_id, &conv, call_epoch, "spoken_fallback", serde_json::json!({
                                        "reason": e.to_string(),
                                    }));
                                    let fallback = crate::gen_ui::spoken_fallback(&detailed);
                                    if !fallback.trim().is_empty() {
                                        let (tx, rx) = mpsc::channel::<String>(8);
                                        spoken_rx = Some(rx);
                                        let _ = tx.try_send(fallback);
                                    }
                                }
                            }
                        }
                        "stopped" => {
                            log_stage(&state, &user_id, &conv, call_epoch, "turn_stopped", serde_json::json!({
                                "seq": turn_seq,
                                "turn_ms": turn_epoch.map(|te| te.elapsed().as_millis() as u64),
                            }));
                            tts = None;
                            tts_rx = None;
                            if let Some(j) = spoken_join.take() {
                                j.abort();
                            }
                            spoken_rx = None;
                            reply_text.clear();
                            segmenter = SpeechSegmenter::new();
                            send_ev(&mut ws_sender, serde_json::json!({"type": "tts_cancel"})).await;
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    // Hang up: drop the speech sessions. A running agent task keeps running
    // (same semantics as the text chat) and its result is replayable there.
    log_stage(&state, &user_id, &conv, call_epoch, "session_end", serde_json::json!({
        "turns": turn_seq,
    }));
    if let Some(j) = spoken_join.take() {
        j.abort();
    }
    drop(asr);
    drop(tts);
}

/// Hybrid full-duplex voice pipeline: Qwen Omni Realtime is the foreground
/// conversational brain (speech in → speech + transcript + tool calls out),
/// while the daemon executes heavy work asynchronously and queues finished
/// results into a FIFO announcement channel spoken during speech gaps.
///
/// Barge-in isolation: `speech_started` only cancels the foreground response
/// and flushes client playback; daemon background tasks keep running and
/// their results are re-announced once the line is idle again.
async fn hybrid_voice_ws_handler(
    ws: WebSocket,
    user_id: String,
    conv: String,
    state: AppState,
    voice_cfg: VoiceConfig,
) {
    let (mut ws_sender, mut ws_receiver) = ws.split();

    // ── Wait for the start message (history + model) ──
    let mut history: Vec<jcowork_llm::provider::ChatMessage> = Vec::new();
    let mut model = state.llm_router.read().unwrap().for_user(&user_id).default_for(&state.default_model);
    loop {
        match ws_receiver.next().await {
            Some(Ok(Message::Text(text))) => {
                let v: serde_json::Value = match serde_json::from_str(&text) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                match v["type"].as_str().unwrap_or("") {
                    "start" => {
                        if let Some(m) = v["model"].as_str() {
                            if !m.is_empty() {
                                model = m.to_string();
                            }
                        }
                        if let Some(msgs) = v["history"].as_array() {
                            for m in msgs {
                                let role = m["role"].as_str().unwrap_or("");
                                let content = m["content"].as_str().unwrap_or("");
                                if (role == "user" || role == "assistant")
                                    && !content.trim().is_empty()
                                {
                                    history.push(jcowork_llm::provider::ChatMessage {
                                        role: role.to_string(),
                                        content: content.to_string(),
                                        tool_calls: None,
                                        tool_call_id: None,
                                        reasoning_content: None,
                                        images: None,
                                    });
                                }
                            }
                        }
                        break;
                    }
                    "stop" => return,
                    _ => continue,
                }
            }
            Some(Ok(Message::Close(_))) | None => return,
            Some(Err(_)) => return,
            _ => continue,
        }
    }

    let call_epoch = Instant::now();
    log_stage(&state, &user_id, &conv, call_epoch, "session_start", serde_json::json!({
        "model": model,
        "history_len": history.len(),
        "backend": "hybrid",
        "asr_model": voice_cfg.asr_model,
        "realtime_voice": voice_cfg.realtime_voice,
    }));

    // ── Foreground instructions + minimal tool surface ──
    let custom_identity = agent_loop::load_agent_identity(&state.memory_manager, &user_id).await;
    let (skill_prompt, enabled_skill_ids) =
        agent_loop::build_skill_prompt(&state.memory_manager, &state.skill_manager, &user_id).await;
    let base_prompt =
        agent_loop::build_system_prompt_with_identity(custom_identity.as_deref(), &skill_prompt);
    let mut instructions = String::new();
    instructions.push_str(&base_prompt);
    instructions.push_str("\n\n");
    instructions.push_str(state.daemon.foreground_system_prompt());
    // Compact recap of recent turns so the realtime model has continuity with
    // the text conversation without shipping the full transcript.
    let recap: Vec<&jcowork_llm::provider::ChatMessage> = history.iter().rev().take(8).collect();
    if !recap.is_empty() {
        instructions.push_str("\n\n【最近对话上下文】\n");
        for m in recap.into_iter().rev() {
            let label = if m.role == "user" { "用户" } else { "助手" };
            let snippet = jcowork_daemon::truncate_chars(&m.content, 200);
            instructions.push_str(&format!("{}：{}\n", label, snippet));
        }
    }
    let realtime_tools: Vec<RealtimeTool> = state
        .daemon
        .foreground_tool_schemas(&enabled_skill_ids)
        .into_iter()
        .map(|t| {
            RealtimeTool::new(t.function.name, t.function.description, t.function.parameters)
        })
        .collect();
    let tool_names: Vec<String> = realtime_tools.iter().map(|t| t.name.clone()).collect();

    // Register the foreground call so finished background tasks are queued in
    // the FIFO announcement channel instead of being pushed as messages.
    let _call_guard = state.daemon.begin_voice_call(&conv);
    let mut daemon_rx = state.daemon.subscribe(&conv);

    // ── Upstream realtime session (Qwen Omni full-duplex foreground) ──
    let connected = tokio::time::timeout(
        Duration::from_secs(10),
        OmniRealtimeClient::connect(&voice_cfg, &instructions, &realtime_tools),
    )
    .await;
    let (realtime, mut realtime_rx) = match connected {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            log_stage(&state, &user_id, &conv, call_epoch, "realtime_error", serde_json::json!({
                "source": "connect", "message": e.to_string(),
            }));
            send_ev(&mut ws_sender, serde_json::json!({
                "type": "error",
                "message": format!("语音实时会话连接失败: {}", e),
            }))
            .await;
            return;
        }
        Err(_) => {
            log_stage(&state, &user_id, &conv, call_epoch, "realtime_error", serde_json::json!({
                "source": "connect", "message": "timeout",
            }));
            send_ev(&mut ws_sender, serde_json::json!({
                "type": "error", "message": "语音实时会话连接超时",
            }))
            .await;
            return;
        }
    };

    // Foreground tool results keyed by the epoch they were started in, so a
    // result finishing after a barge-in is discarded instead of being
    // injected into the wrong turn.
    let (tool_tx, mut tool_rx) = mpsc::channel::<(u64, String, String, String)>(32);

    let mut tts: Option<TtsSession> = None;
    let mut tts_rx: Option<mpsc::Receiver<TtsEvent>> = None;
    let mut tts_trace = TtsTrace::default();
    let mut force_local_tts = false;
    let mut announce_speaking = false;
    let mut realtime_ready = false;
    let mut realtime_active = false;
    // Set once an upstream error has been forwarded, so the follow-up socket
    // close does not overwrite it with the generic "disconnected" message.
    let mut realtime_failed = false;
    let mut user_speaking = false;
    let mut pending_tool_calls: usize = 0;
    let mut screen_frames: u64 = 0;
    let mut turn_pending = false;
    let mut turn_pending_at: Option<Instant> = None;
    let mut epoch: u64 = 0;
    let mut turn_seq: u32 = 0;
    let mut turn_epoch: Option<Instant> = None;
    let mut first_audio_logged = false;

    let mut tick = tokio::time::interval(Duration::from_millis(200));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            // ── Client frames: binary mic audio / JSON control ──
            msg = ws_receiver.next() => {
                match msg {
                    Some(Ok(Message::Binary(buf))) => realtime.append_audio(&buf),
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                            match v["type"].as_str().unwrap_or("") {
                                "stop" => break,
                                "screen_share" => {
                                    // Screen sharing on/off (camera button in the
                                    // call panel): frames follow as screen_frame.
                                    log_stage(&state, &user_id, &conv, call_epoch, "screen_share", serde_json::json!({
                                        "active": v["active"].as_bool().unwrap_or(false),
                                    }));
                                }
                                "screen_frame" => {
                                    // JPEG base64 frame from the browser's screen
                                    // capture, forwarded to the realtime image
                                    // buffer for multimodal understanding.
                                    if let Some(image) = v["data"].as_str() {
                                        if image.len() <= 400_000 {
                                            realtime.append_image_b64(image);
                                            screen_frames += 1;
                                            if screen_frames == 1 {
                                                log_stage(&state, &user_id, &conv, call_epoch, "screen_frame_first", serde_json::json!({
                                                    "b64_len": image.len(),
                                                }));
                                            }
                                        }
                                    }
                                }
                                "ui_event" => {
                                    // Generative-UI interaction during the call:
                                    // same three-kind contract as the chat WS.
                                    let ack = |ok: bool, error: Option<String>| {
                                        serde_json::json!({"type": "ui_event_ack", "ok": ok, "error": error})
                                    };
                                    let ev: crate::gen_ui::UiEvent =
                                        match serde_json::from_value(v["event"].clone()) {
                                            Ok(e) => e,
                                            Err(_) => {
                                                send_ev(&mut ws_sender, ack(false, Some("event 缺失或非法".into()))).await;
                                                continue;
                                            }
                                        };
                                    let ui = state.session_manager.ui_state(&conv);
                                    match ev.kind.as_str() {
                                        "value" | "context" => {
                                            let result = {
                                                let mut s = ui.lock().unwrap();
                                                if ev.kind == "value" { s.apply_value(&ev) } else { s.apply_context(&ev) }
                                            };
                                            let msg = match result {
                                                Ok(()) => ack(true, None),
                                                Err(e) => ack(false, Some(e)),
                                            };
                                            send_ev(&mut ws_sender, msg).await;
                                            continue;
                                        }
                                        "action" => {
                                            if let Err(e) = crate::gen_ui::UiState::validate_action(&ev) {
                                                send_ev(&mut ws_sender, ack(false, Some(e))).await;
                                                continue;
                                            }
                                            let duplicate = {
                                                let mut s = ui.lock().unwrap();
                                                let dup = s.seen_request(&ev.request_id);
                                                if !dup {
                                                    s.apply_action(&ev);
                                                }
                                                dup
                                            };
                                            send_ev(&mut ws_sender, ack(true, None)).await;
                                            if duplicate {
                                                // Idempotent replay — no new turn.
                                                continue;
                                            }
                                            // A tap is an explicit interruption: cut
                                            // the foreground reply and announcement
                                            // audio, then hand the action prompt
                                            // to the realtime model.
                                            epoch += 1;
                                            pending_tool_calls = 0;
                                            realtime.cancel_response();
                                            tts = None;
                                            tts_rx = None;
                                            announce_speaking = false;
                                            send_ev(&mut ws_sender, serde_json::json!({"type": "tts_cancel"})).await;
                                            turn_seq += 1;
                                            turn_epoch = Some(Instant::now());
                                            first_audio_logged = false;
                                            log_stage(&state, &user_id, &conv, call_epoch, "ui_action", serde_json::json!({
                                                "seq": turn_seq, "ui": ev.ui_id, "action": ev.action_id,
                                            }));
                                            send_ev(&mut ws_sender, serde_json::json!({
                                                "type": "ui_turn", "text": ev.content,
                                            })).await;
                                            turn_pending = true;
                                            turn_pending_at = Some(Instant::now());
                                            realtime.send_user_text(&ev.content);
                                        }
                                        other => {
                                            send_ev(&mut ws_sender, ack(false, Some(format!("未知事件类型 {}", other)))).await;
                                            continue;
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    _ => {}
                }
            }
            // ── Realtime foreground events ──
            ev = realtime_rx.recv() => {
                match ev {
                    Some(RealtimeEvent::Ready) => {
                        realtime_ready = true;
                        log_stage(&state, &user_id, &conv, call_epoch, "realtime_ready", serde_json::json!({
                            "model": voice_cfg.asr_model,
                            "voice": voice_cfg.realtime_voice,
                            "tools": tool_names,
                        }));
                        send_ev(&mut ws_sender, serde_json::json!({
                            "type": "voice_ready", "mode": "hybrid",
                        })).await;
                    }
                    Some(RealtimeEvent::SpeechStarted) => {
                        // Barge-in: cut the foreground reply and any queued
                        // announcement, but never daemon background tasks.
                        user_speaking = true;
                        epoch += 1;
                        pending_tool_calls = 0;
                        turn_pending = false;
                        turn_pending_at = None;
                        realtime.cancel_response();
                        tts = None;
                        tts_rx = None;
                        announce_speaking = false;
                        log_stage(&state, &user_id, &conv, call_epoch, "barge_in", serde_json::json!({
                            "epoch": epoch,
                        }));
                        send_ev(&mut ws_sender, serde_json::json!({"type": "tts_cancel"})).await;
                        send_ev(&mut ws_sender, serde_json::json!({"type": "user_speaking"})).await;
                    }
                    Some(RealtimeEvent::SpeechStopped) => {
                        user_speaking = false;
                    }
                    Some(RealtimeEvent::TranscriptDelta { text, stash }) => {
                        send_ev(&mut ws_sender, serde_json::json!({
                            "type": "asr_partial", "text": format!("{}{}", text, stash),
                        })).await;
                    }
                    Some(RealtimeEvent::TranscriptCompleted { transcript }) => {
                        let transcript = transcript.trim().to_string();
                        if transcript.is_empty() {
                            continue;
                        }
                        user_speaking = false;
                        turn_seq += 1;
                        turn_epoch = Some(Instant::now());
                        first_audio_logged = false;
                        turn_pending = true;
                        turn_pending_at = Some(Instant::now());
                        log_stage(&state, &user_id, &conv, call_epoch, "asr_final", serde_json::json!({
                            "seq": turn_seq, "text": transcript,
                        }));
                        send_ev(&mut ws_sender, serde_json::json!({
                            "type": "asr_final", "text": transcript,
                        })).await;
                    }
                    Some(RealtimeEvent::ResponseCreated) => {
                        realtime_active = true;
                        first_audio_logged = false;
                        // The foreground reply takes audio priority over any
                        // announcement currently being spoken.
                        if announce_speaking {
                            tts = None;
                            tts_rx = None;
                            announce_speaking = false;
                            send_ev(&mut ws_sender, serde_json::json!({"type": "tts_cancel"})).await;
                        }
                        log_stage(&state, &user_id, &conv, call_epoch, "response_created", serde_json::json!({
                            "seq": turn_seq,
                        }));
                    }
                    Some(RealtimeEvent::ResponseTextDelta(text)) => {
                        send_ev(&mut ws_sender, serde_json::json!({
                            "type": "text_delta", "content": text,
                        })).await;
                    }
                    Some(RealtimeEvent::ResponseAudioDelta(pcm)) => {
                        if !first_audio_logged {
                            first_audio_logged = true;
                            log_stage(&state, &user_id, &conv, call_epoch, "reply_first_audio", serde_json::json!({
                                "seq": turn_seq,
                                "turn_ms": turn_epoch.map(|te| te.elapsed().as_millis() as u64),
                                "bytes": pcm.len(),
                            }));
                        }
                        send_ev(&mut ws_sender, serde_json::json!({
                            "type": "tts_audio",
                            "data": base64::engine::general_purpose::STANDARD.encode(&pcm),
                        })).await;
                    }
                    Some(RealtimeEvent::ToolCall { call_id, name, arguments }) => {
                        pending_tool_calls += 1;
                        send_ev(&mut ws_sender, serde_json::json!({
                            "type": "tool_call_start",
                            "name": name,
                            "call_id": call_id,
                            "arguments": arguments,
                        })).await;
                        let call_epoch_id = epoch;
                        let daemon = state.daemon.clone();
                        let tx = tool_tx.clone();
                        let uid = user_id.clone();
                        let cv = conv.clone();
                        let tool_name = name.clone();
                        tokio::spawn(async move {
                            let output = match daemon
                                .dispatch_foreground_tool(&uid, &cv, None, &tool_name, &arguments)
                                .await
                            {
                                Ok(out) => out,
                                Err(e) => serde_json::json!({"ok": false, "error": e.to_string()}).to_string(),
                            };
                            let _ = tx.send((call_epoch_id, call_id, tool_name, output)).await;
                        });
                    }
                    Some(RealtimeEvent::ResponseDone) => {
                        realtime_active = false;
                        if pending_tool_calls == 0 {
                            turn_pending = false;
                            turn_pending_at = None;
                            log_stage(&state, &user_id, &conv, call_epoch, "turn_done", serde_json::json!({
                                "seq": turn_seq,
                                "turn_ms": turn_epoch.map(|te| te.elapsed().as_millis() as u64),
                            }));
                            send_ev(&mut ws_sender, serde_json::json!({
                                "type": "done",
                                "usage": {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0},
                            })).await;
                        }
                    }
                    Some(RealtimeEvent::Error(e)) => {
                        log_stage(&state, &user_id, &conv, call_epoch, "realtime_error", serde_json::json!({
                            "message": e,
                        }));
                        if !e.to_ascii_lowercase().contains("cancel") {
                            realtime_failed = true;
                            send_ev(&mut ws_sender, serde_json::json!({
                                "type": "error",
                                "message": format!("语音实时会话错误: {}", e),
                            })).await;
                        }
                    }
                    Some(RealtimeEvent::Closed) | None => {
                        log_stage(&state, &user_id, &conv, call_epoch, "realtime_closed", serde_json::json!({"notified": realtime_failed}));
                        if !realtime_failed {
                            send_ev(&mut ws_sender, serde_json::json!({
                                "type": "error", "message": "语音实时会话连接已断开",
                            })).await;
                        }
                        break;
                    }
                }
            }
            // ── Foreground tool results (epoch-gated) ──
            Some((call_epoch_id, call_id, name, output)) = tool_rx.recv() => {
                if call_epoch_id != epoch {
                    // Barge-in happened while the tool was running: drop the
                    // stale result instead of injecting it into the new turn.
                    log_stage(&state, &user_id, &conv, call_epoch, "tool_result_stale", serde_json::json!({
                        "name": name, "call_id": call_id,
                    }));
                    continue;
                }
                let clipped = jcowork_daemon::truncate_chars(&output, 4000);
                send_ev(&mut ws_sender, serde_json::json!({
                    "type": "tool_call_end",
                    "name": name,
                    "result": clipped,
                })).await;
                realtime.send_tool_result(&call_id, &clipped);
                pending_tool_calls = pending_tool_calls.saturating_sub(1);
                if pending_tool_calls == 0 {
                    realtime.request_response();
                }
            }
            // ── Daemon background task events ──
            dev = async {
                match daemon_rx.recv().await {
                    Ok(ev) => Some(ev),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => None,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        std::future::pending::<Option<DaemonEvent>>().await
                    }
                }
            } => {
                if let Some(ev) = dev {
                    if ev.user_id() == user_id {
                        if let DaemonEvent::TaskResult { snapshot, .. } = &ev {
                            log_stage(&state, &user_id, &conv, call_epoch, "task_result", serde_json::json!({
                                "task_id": snapshot.id,
                                "status": snapshot.status,
                                "objective": jcowork_daemon::truncate_chars(&snapshot.objective, 120),
                            }));
                        }
                        send_ev(&mut ws_sender, ev.to_json()).await;
                    }
                }
            }
            // ── Announcement TTS audio / lifecycle ──
            ev = async {
                match tts_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                match ev {
                    Some(TtsEvent::AudioDelta(pcm)) => {
                        tts_trace.bytes += pcm.len() as u64;
                        if !tts_trace.first_audio_logged {
                            tts_trace.first_audio_logged = true;
                            if let Some(at) = tts_trace.connect_at {
                                log_stage(&state, &user_id, &conv, call_epoch, "tts_first_audio", serde_json::json!({
                                    "ttfa_ms": at.elapsed().as_millis() as u64,
                                    "bytes": pcm.len(),
                                }));
                            }
                        }
                        send_ev(&mut ws_sender, serde_json::json!({
                            "type": "tts_audio",
                            "data": base64::engine::general_purpose::STANDARD.encode(&pcm),
                        })).await;
                    }
                    Some(TtsEvent::Error(e)) => {
                        log_stage(&state, &user_id, &conv, call_epoch, "tts_error", serde_json::json!({
                            "message": e, "backend": tts.as_ref().map(|t| t.backend()),
                        }));
                        if tts.as_ref().map(|t| t.backend()) == Some("cloud") {
                            force_local_tts = true;
                        }
                        tts = None;
                        tts_rx = None;
                        announce_speaking = false;
                        send_ev(&mut ws_sender, serde_json::json!({
                            "type": "error", "message": format!("语音播报失败: {}", e),
                        })).await;
                    }
                    Some(TtsEvent::Closed) | None => {
                        tts = None;
                        tts_rx = None;
                        announce_speaking = false;
                    }
                    Some(TtsEvent::ResponseDone) => {
                        log_stage(&state, &user_id, &conv, call_epoch, "tts_done", serde_json::json!({
                            "bytes": tts_trace.bytes,
                            "audio_ms": tts_trace.bytes / 48,
                        }));
                        announce_speaking = false;
                        tts = None;
                        tts_rx = None;
                    }
                }
            }
            // ── Idle tick: stale-turn expiry + FIFO announcement pump ──
            _ = tick.tick() => {
                if turn_pending
                    && !realtime_active
                    && !user_speaking
                    && pending_tool_calls == 0
                    && turn_pending_at
                        .map(|t| t.elapsed() >= Duration::from_secs(30))
                        .unwrap_or(true)
                {
                    turn_pending = false;
                    turn_pending_at = None;
                }
                let idle = realtime_ready
                    && !realtime_active
                    && !user_speaking
                    && !announce_speaking
                    && pending_tool_calls == 0
                    && !turn_pending;
                if idle {
                    if let Some(snap) = state.daemon.pop_announcement(&conv).await {
                        let text = jcowork_daemon::announcement_text(&snap);
                        log_stage(&state, &user_id, &conv, call_epoch, "announcement_start", serde_json::json!({
                            "task_id": snap.id,
                            "status": snap.status,
                            "text": jcowork_daemon::truncate_chars(&text, 160),
                        }));
                        ensure_tts(
                            &voice_cfg,
                            &mut tts,
                            &mut tts_rx,
                            &mut ws_sender,
                            &state,
                            &user_id,
                            &conv,
                            call_epoch,
                            &mut tts_trace,
                            force_local_tts,
                        ).await;
                        if let Some(t) = tts.as_ref() {
                            t.append_text(&text);
                            t.finish();
                            announce_speaking = true;
                        }
                    }
                }
            }
        }
    }

    // Hang up: drop only the foreground speech sessions. Background tasks
    // keep running in the daemon and their results stay replayable in the
    // text chat.
    log_stage(&state, &user_id, &conv, call_epoch, "session_end", serde_json::json!({
        "turns": turn_seq, "mode": "hybrid",
    }));
    drop(realtime);
    drop(tts);
}

// The WebSocket handshake alone doesn't mean the recognizer accepted the
// session. Wait for session.updated (cloud) or ready (local) before flushing PCM.
async fn ready_recognizer(cfg: &VoiceConfig) -> anyhow::Result<(AsrSession, mpsc::Receiver<AsrEvent>)> {
    let (session, mut rx) = AsrSession::connect(cfg).await?;
    match tokio::time::timeout(Duration::from_secs(5), rx.recv()).await {
        Ok(Some(AsrEvent::Ready)) => Ok((session, rx)),
        Ok(Some(AsrEvent::Error(e))) => anyhow::bail!("{e}"),
        Err(_) => anyhow::bail!("语音识别服务响应超时"),
        _ => anyhow::bail!("语音识别服务未就绪"),
    }
}

async fn start_dictation(cfg: &VoiceConfig) -> anyhow::Result<(AsrSession, mpsc::Receiver<AsrEvent>, bool)> {
    match ready_recognizer(cfg).await {
        Ok((session, rx)) => Ok((session, rx, false)),
        Err(e) if !cfg.prefer_local() && !cfg.local_asr_url.trim().is_empty() => {
            let mut local = cfg.clone();
            local.backend = "local".into();
            let (session, rx) = ready_recognizer(&local).await.map_err(|local_err| {
                anyhow::anyhow!("云端识别失败（{e}），本地识别也不可用（{local_err}）")
            })?;
            Ok((session, rx, true))
        }
        Err(e) => Err(e),
    }
}

/// Dictation-only voice channel (`/api/voice/dictation`).
///
/// Streams browser mic PCM to the ASR session and returns `partial` /
/// `final` transcripts only — no agent turn, no TTS, no semantic gate:
/// the composer shows the text and owns the send decision (manual send
/// or its idle auto-send timer). On client `stop` the gateway feeds ~0.8s
/// of silence so server VAD endpoints the utterance even though the mic
/// already stopped, then drains trailing finals for a short grace window.
pub async fn dictation_ws_handler(ws: WebSocket, user_id: String, state: AppState) {
    let (mut ws_sender, mut ws_receiver) = ws.split();
    let voice_cfg = state.voice.read().expect("voice config lock poisoned").clone();
    if !voice_cfg.is_configured() {
        send_ev(&mut ws_sender, serde_json::json!({
            "type": "error",
            "message": "语音服务未配置：请配置云端 DASHSCOPE_API_KEY + JCWORK_VOICE_WORKSPACE_ID，或启动本地语音服务（scripts/setup-voice-lite.sh）",
        }))
        .await;
        return;
    }

    // Wait for the client start frame (mic permission granted client-side).
    loop {
        match ws_receiver.next().await {
            Some(Ok(Message::Text(text))) => {
                let v: serde_json::Value = match serde_json::from_str(&text) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                match v["type"].as_str().unwrap_or("") {
                    "start" => break,
                    "stop" => return,
                    _ => continue,
                }
            }
            Some(Ok(Message::Close(_))) | None => return,
            Some(Err(_)) => return,
            _ => continue,
        }
    }

    let (asr, mut asr_rx, fell_back) = match start_dictation(&voice_cfg).await {
        Ok(v) => v,
        Err(e) => {
            send_ev(&mut ws_sender, serde_json::json!({
                "type": "error", "message": format!("语音识别连接失败: {}", e),
            }))
            .await;
            return;
        }
    };
    tracing::debug!(user = %user_id, backend = asr.backend(), fell_back, "dictation session ready");
    send_ev(&mut ws_sender, serde_json::json!({
        "type": "ready", "backend": asr.backend(), "fell_back": fell_back,
    }))
    .await;

    let mut stopping = false;
    let mut grace = tokio::time::Instant::now();
    loop {
        tokio::select! {
            incoming = ws_receiver.next() => match incoming {
                Some(Ok(Message::Binary(buf))) => { if !stopping { asr.append_audio(&buf); } }
                Some(Ok(Message::Text(text))) => {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                        if v["type"].as_str() == Some("stop") && !stopping {
                            stopping = true;
                            // 0.8s of silence (16 kHz s16le) in 40 ms frames.
                            let silence = vec![0u8; 16000 * 2 * 4 / 5];
                            for chunk in silence.chunks(640 * 2) { asr.append_audio(chunk); }
                            grace = tokio::time::Instant::now() + std::time::Duration::from_millis(1800);
                        }
                    }
                }
                Some(Ok(Message::Close(_))) | None => break,
                Some(Err(_)) => break,
                _ => {}
            },
            ev = asr_rx.recv() => match ev {
                Some(AsrEvent::TranscriptDelta { text, stash }) => {
                    if !stopping {
                        send_ev(&mut ws_sender, serde_json::json!({
                            "type": "partial", "text": format!("{}{}", text, stash),
                        }))
                        .await;
                    }
                }
                Some(AsrEvent::TranscriptCompleted { transcript, .. }) => {
                    let t = transcript.trim().to_string();
                    if !t.is_empty() {
                        send_ev(&mut ws_sender, serde_json::json!({ "type": "final", "text": t }))
                            .await;
                    }
                }
                Some(AsrEvent::Error(e)) => {
                    send_ev(&mut ws_sender, serde_json::json!({
                        "type": "error", "message": format!("语音识别失败: {e}"),
                    })).await;
                    break;
                }
                Some(AsrEvent::Closed) | None => {
                    if !stopping {
                        send_ev(&mut ws_sender, serde_json::json!({
                            "type": "error", "message": "语音识别连接已中断，请重试",
                        })).await;
                    }
                    break;
                }
                Some(_) => {}
            },
            _ = tokio::time::sleep_until(grace), if stopping => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jcowork_llm::provider::{ChatResponse, ChatStream, MockLlmProvider, ToolDefinition, Usage};

    #[tokio::test]
    async fn dictation_retries_locally_when_cloud_rejects_session_after_upgrade() {
        async fn endpoint(reply: &'static str) -> String {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                ws.send(tokio_tungstenite::tungstenite::Message::text(reply)).await.unwrap();
                while let Some(Ok(_)) = ws.next().await {}
            });
            format!("ws://{addr}/")
        }

        let mut cfg = VoiceConfig::from_env();
        cfg.backend = "cloud".into();
        cfg.api_key = "test".into();
        cfg.asr_url = endpoint(r#"{"type":"error","error":{"message":"rejected"}}"#).await;
        cfg.local_asr_url = endpoint(r#"{"type":"ready"}"#).await;
        let (session, _, fell_back) = start_dictation(&cfg).await.unwrap();
        assert!(fell_back);
        assert_eq!(session.backend(), "local");
    }

    struct FailingProvider;

    #[async_trait::async_trait]
    impl LlmProvider for FailingProvider {
        fn name(&self) -> &str {
            "failing"
        }
        async fn chat(
            &self,
            _: &[jcowork_llm::provider::ChatMessage],
            _: &[ToolDefinition],
        ) -> anyhow::Result<ChatResponse> {
            unreachable!()
        }
        async fn chat_stream(
            &self,
            _: &[jcowork_llm::provider::ChatMessage],
            _: &[ToolDefinition],
        ) -> anyhow::Result<ChatStream> {
            Err(anyhow::anyhow!("boom"))
        }
        fn context_length(&self) -> usize {
            1000
        }
        fn with_model(&self, _: &str) -> std::sync::Arc<dyn LlmProvider> {
            std::sync::Arc::new(FailingProvider)
        }
    }

    /// Completes without emitting any text delta.
    struct EmptyProvider;

    #[async_trait::async_trait]
    impl LlmProvider for EmptyProvider {
        fn name(&self) -> &str {
            "empty"
        }
        async fn chat(
            &self,
            _: &[jcowork_llm::provider::ChatMessage],
            _: &[ToolDefinition],
        ) -> anyhow::Result<ChatResponse> {
            unreachable!()
        }
        async fn chat_stream(
            &self,
            _: &[jcowork_llm::provider::ChatMessage],
            _: &[ToolDefinition],
        ) -> anyhow::Result<ChatStream> {
            Ok(Box::pin(futures::stream::iter(vec![Ok(StreamChunk::Done(Usage {
                prompt_tokens: 1,
                completion_tokens: 0,
                total_tokens: 1,
            }))])))
        }
        fn context_length(&self) -> usize {
            1000
        }
        fn with_model(&self, _: &str) -> std::sync::Arc<dyn LlmProvider> {
            std::sync::Arc::new(EmptyProvider)
        }
    }

    async fn collect_spoken(detailed: &str, provider: std::sync::Arc<dyn LlmProvider>) -> String {
        let (tx, mut rx) = mpsc::channel(16);
        let writer = std::sync::Arc::new(LogWriter::new_disabled());
        tokio::spawn(spoken_summary(
            provider,
            detailed.to_string(),
            tx,
            writer,
            "u1".to_string(),
            "c1".to_string(),
            Instant::now(),
            "mock:m".to_string(),
        ));
        let mut got = String::new();
        while let Some(t) = rx.recv().await {
            got.push_str(&t);
        }
        got
    }

    #[tokio::test]
    async fn rewrite_streams_spoken_text_not_the_detail() {
        let got = collect_spoken(
            "a very long detailed reply",
            std::sync::Arc::new(MockLlmProvider::new()),
        )
        .await;
        assert_eq!(got, "Mock response for testing.");
    }

    #[tokio::test]
    async fn rewrite_failure_falls_back_to_verbatim_detail() {
        let got = collect_spoken("detailed reply", std::sync::Arc::new(FailingProvider)).await;
        assert_eq!(got, "detailed reply");
    }

    #[tokio::test]
    async fn empty_rewrite_falls_back_to_verbatim_detail() {
        let got = collect_spoken("detailed reply", std::sync::Arc::new(EmptyProvider)).await;
        assert_eq!(got, "detailed reply");
    }

    async fn collect_plan(detailed: &str, provider: std::sync::Arc<dyn LlmProvider>) -> String {
        let (tx, mut rx) = mpsc::channel(64);
        let writer = std::sync::Arc::new(LogWriter::new_disabled());
        tokio::spawn(spoken_plan(
            provider,
            detailed.to_string(),
            tx,
            writer,
            "u1".to_string(),
            "c1".to_string(),
            Instant::now(),
            "mock:m".to_string(),
        ));
        let mut got = String::new();
        while let Some(t) = rx.recv().await {
            got.push_str(&t);
        }
        got
    }

    #[tokio::test]
    async fn plan_reads_speech_verbatim_between_rewrites() {
        let detailed = "intro prose\n```a2ui\n{\"speech\":\"温度26度，eco已开启。\",\"root\":{}}\n```\ntail prose";
        let got = collect_plan(detailed, std::sync::Arc::new(MockLlmProvider::new())).await;
        // Markdown parts rewritten (mock marker), speech verbatim, in order.
        assert_eq!(
            got,
            "Mock response for testing.温度26度，eco已开启。Mock response for testing."
        );
        assert!(!got.contains("```"));
        assert!(!got.contains("root"));
    }

    #[tokio::test]
    async fn plan_fallback_never_speaks_json() {
        let detailed = "prose\n```a2ui\n{\"speech\":\"播报稿\",\"root\":{}}\n```";
        let got = collect_plan(detailed, std::sync::Arc::new(FailingProvider)).await;
        assert!(got.contains("prose"));
        assert!(got.contains("播报稿"));
        assert!(!got.contains("```"));
        assert!(!got.contains("root"));
    }

    #[tokio::test]
    async fn plan_invalid_ui_only_reply_is_silent() {
        let got = collect_plan("```a2ui\n{bad json}\n```", std::sync::Arc::new(MockLlmProvider::new())).await;
        assert_eq!(got, "");
    }

    #[tokio::test]
    async fn plan_plain_reply_keeps_single_rewrite() {
        let got = collect_plan("plain detailed reply", std::sync::Arc::new(MockLlmProvider::new())).await;
        assert_eq!(got, "Mock response for testing.");
    }

    /// Always answers NO — used to prove the gate rejects on an explicit verdict.
    struct NoProvider;

    #[async_trait::async_trait]
    impl LlmProvider for NoProvider {
        fn name(&self) -> &str {
            "no"
        }
        async fn chat(
            &self,
            _: &[jcowork_llm::provider::ChatMessage],
            _: &[ToolDefinition],
        ) -> anyhow::Result<ChatResponse> {
            unreachable!()
        }
        async fn chat_stream(
            &self,
            _: &[jcowork_llm::provider::ChatMessage],
            _: &[ToolDefinition],
        ) -> anyhow::Result<ChatStream> {
            Ok(Box::pin(futures::stream::iter(vec![
                Ok(StreamChunk::Delta("NO".to_string())),
                Ok(StreamChunk::Done(Usage {
                    prompt_tokens: 1,
                    completion_tokens: 1,
                    total_tokens: 2,
                })),
            ])))
        }
        fn context_length(&self) -> usize {
            1000
        }
        fn with_model(&self, _: &str) -> std::sync::Arc<dyn LlmProvider> {
            std::sync::Arc::new(NoProvider)
        }
    }

    async fn gate_verdict(transcript: &str, provider: std::sync::Arc<dyn LlmProvider>) -> bool {
        semantic_gate(
            provider,
            transcript,
            std::sync::Arc::new(LogWriter::new_disabled()),
            "u1".to_string(),
            "mock:m".to_string(),
        )
        .await
    }

    #[test]
    fn heuristic_rejects_fillers_and_punctuation_only() {
        assert!(obvious_noise("嗯"));
        assert!(obvious_noise("啊啊啊"));
        assert!(obvious_noise("，。？！"));
        assert!(obvious_noise("   "));
        assert!(!obvious_noise("继续"));
        assert!(!obvious_noise("好吧"));
        assert!(!obvious_noise("你好，帮我查一下天气"));
    }

    #[tokio::test]
    async fn gate_rejects_only_on_explicit_no() {
        assert!(!gate_verdict("杂音碎片", std::sync::Arc::new(NoProvider)).await);
    }

    #[tokio::test]
    async fn gate_accepts_meaningful_and_fails_open() {
        // Mock verdict is not NO -> accept.
        assert!(gate_verdict("帮我查天气", std::sync::Arc::new(MockLlmProvider::new())).await);
        // Provider error / empty stream -> fail-open accept.
        assert!(gate_verdict("帮我查天气", std::sync::Arc::new(FailingProvider)).await);
        assert!(gate_verdict("帮我查天气", std::sync::Arc::new(EmptyProvider)).await);
    }
}