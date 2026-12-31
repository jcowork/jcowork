//! WebSocket handler for real-time agent communication.

use axum::extract::ws::{Message, WebSocket};
use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::RwLock;

use jcowork_agent::r#loop as agent_loop;
use jcowork_agent::r#loop::{AgentOutputSink, AgentTurnOptions, AgentTurnResult};
use jcowork_cron::CronScheduler;
use jcowork_llm::LlmRouter;
use jcowork_logs::LogWriter;
use jcowork_memory::MemoryManager;
use jcowork_skills::SkillManager;
use jcowork_storage::UserStore;
use jcowork_tools::base::ToolContext;
use jcowork_tools::cron::{
    CronAddTool, CronListTool, CronRemoveTool, ReminderAddTool, ReminderListTool,
    ReminderRemoveTool,
};
use jcowork_tools::bing_search::WebSearchTool;
use jcowork_tools::doc_retrieve::{DocContentTool, DocRetrieveTool};
use jcowork_tools::doc_search::DocListTool;
use jcowork_tools::excel_db::ExcelDbTool;
use jcowork_tools::file_ops::{
    DirCreateTool, DirListTool, FileCopyTool, FileDeleteTool, FileInfoTool, FileListTool,
    FileMoveTool, FileReadTool, FileSearchTool, FileWriteTool,
};
use jcowork_tools::memory::{
    MemoryRecallTool, MemorySaveTool, MemorySearchTool, MemoryUpdateTool,
};
use jcowork_tools::pdf_parse::PdfParseTool;
use jcowork_tools::public_docs::{PublicDocContentTool, PublicDocSearchTool};
use jcowork_tools::registry::ToolRegistry;
use jcowork_tools::shell::ShellTool;

use crate::session::{RunningTask, SessionManager};

/// Incoming WebSocket message from client.
#[derive(Debug, Deserialize)]
pub struct WsInput {
    pub session_id: Option<String>,
    #[serde(rename = "type")]
    pub msg_type: Option<String>,
    pub content: Option<String>,
    pub model: Option<String>,
    pub engine: Option<String>,
    pub context_documents: Option<Vec<ContextDocument>>,
    pub history: Option<Vec<HistoryMessage>>,
    pub images: Option<Vec<ImageAttachment>>,
    /// Generative-UI interaction payload (`type: "ui_event"`).
    pub event: Option<crate::gen_ui::UiEvent>,
    /// Background task id (`type: "task_cancel"`).
    pub task_id: Option<String>,
}

/// An image attached to a chat message (data = data URL, e.g. "data:image/png;base64,...").
#[derive(Debug, Deserialize)]
pub struct ImageAttachment {
    pub name: String,
    pub data: String,
}

/// A reference document provided as context for a chat message.
#[derive(Debug, Deserialize)]
pub struct ContextDocument {
    pub name: String,
    pub path: Option<String>,
    pub content: String,
}

/// A historical message sent by the client to restore conversation context.
#[derive(Debug, Deserialize)]
pub struct HistoryMessage {
    pub role: String,
    pub content: String,
    /// Message kind carried over from the client store; "image_html" marks
    /// assistant messages that deliver converted image HTML (not answers).
    pub kind: Option<String>,
}

/// Outgoing WebSocket message to client.
#[derive(Debug, Serialize)]
#[serde(tag = "type")]
pub enum WsOutput {
    #[serde(rename = "text_delta")]
    TextDelta { content: String },
    #[serde(rename = "tool_call_start")]
    ToolCallStart { name: String, call_id: String },
    #[serde(rename = "tool_call_end")]
    ToolCallEnd { name: String, result: String },
    #[serde(rename = "reminder")]
    Reminder { id: String, message: String, fire_at: String },
    #[serde(rename = "done")]
    Done { usage: UsageInfo },
    #[serde(rename = "error")]
    Error { message: String },
}

#[derive(Debug, Serialize)]
pub struct UsageInfo {
    pub prompt_tokens: i32,
    pub completion_tokens: i32,
    pub total_tokens: i32,
}

/// Build the tool registry with the given CronScheduler and MemoryManager.
pub fn build_tool_registry(
    scheduler: Arc<CronScheduler>,
    memory_manager: Arc<MemoryManager>,
    log_writer: Arc<LogWriter>,
    lark_cli: jcowork_feishu::lark_cli::LarkCliRunner,
    feishu_config_store: Arc<jcowork_storage::FeishuConfigStore>,
    feishu_client_cache: Arc<dashmap::DashMap<String, Arc<jcowork_feishu::client::FeishuClient>>>,
) -> Arc<ToolRegistry> {
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(ReminderAddTool { scheduler: scheduler.clone() }));
    registry.register(Arc::new(ReminderListTool { scheduler: scheduler.clone() }));
    registry.register(Arc::new(ReminderRemoveTool { scheduler: scheduler.clone() }));
    registry.register(Arc::new(CronAddTool { scheduler: scheduler.clone() }));
    registry.register(Arc::new(CronListTool { scheduler: scheduler.clone() }));
    registry.register(Arc::new(CronRemoveTool { scheduler }));
    registry.register(Arc::new(MemorySaveTool { manager: memory_manager.clone() }));
    registry.register(Arc::new(MemoryUpdateTool { manager: memory_manager.clone() }));
    registry.register(Arc::new(MemoryRecallTool { manager: memory_manager.clone() }));
    registry.register(Arc::new(MemorySearchTool { manager: memory_manager }));
    registry.register(Arc::new(PdfParseTool::default()));
    registry.register(Arc::new(WebSearchTool::default().with_log_writer(log_writer)));
    registry.register(Arc::new(FileReadTool));
    registry.register(Arc::new(FileWriteTool));
    registry.register(Arc::new(FileListTool));
    registry.register(Arc::new(FileDeleteTool));
    registry.register(Arc::new(FileMoveTool));
    registry.register(Arc::new(FileCopyTool));
    registry.register(Arc::new(FileSearchTool));
    registry.register(Arc::new(DirCreateTool));
    registry.register(Arc::new(DirListTool));
    registry.register(Arc::new(FileInfoTool));
    registry.register(Arc::new(DocListTool));
    registry.register(Arc::new(DocRetrieveTool));
    registry.register(Arc::new(DocContentTool));
    registry.register(Arc::new(PublicDocSearchTool));
    registry.register(Arc::new(PublicDocContentTool));
    registry.register(Arc::new(ExcelDbTool));
    registry.register(Arc::new(ShellTool::new(120)));
    // Bound to the Feishu skill (see `filter_tools_by_skill`).
    registry.register(Arc::new(crate::lark_cli_tool::LarkCliTool::new(
        lark_cli,
        feishu_config_store,
        feishu_client_cache,
    )));
    Arc::new(registry)
}

// ─── WebSocket output sink ────────────────────────────────────────────

/// WebSocket output sink — implements AgentOutputSink to stream agent
/// events to the browser as JSON WebSocket messages.
struct WsSink<'a> {
    ws_sender: &'a mut futures::stream::SplitSink<WebSocket, Message>,
}

impl<'a> AgentOutputSink for WsSink<'a> {
    fn on_text_delta<'b>(&'b mut self, text: &'b str) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'b>> {
        Box::pin(async move {
            let _ = SinkExt::send(&mut self.ws_sender, Message::Text(
                serde_json::json!({"type": "text_delta", "content": text})
                    .to_string().into(),
            )).await;
        })
    }

    fn on_tool_call_start<'b>(&'b mut self, name: &'b str, call_id: &'b str, arguments: &'b str) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'b>> {
        let name = name.to_string();
        let call_id = call_id.to_string();
        let arguments = arguments.to_string();
        Box::pin(async move {
            let _ = SinkExt::send(&mut self.ws_sender, Message::Text(
                serde_json::json!({"type": "tool_call_start", "name": name, "call_id": call_id, "arguments": arguments})
                    .to_string().into(),
            )).await;
        })
    }

    fn on_tool_call_end<'b>(&'b mut self, name: &'b str, result: &'b str) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'b>> {
        let name = name.to_string();
        let result = result.to_string();
        Box::pin(async move {
            let _ = SinkExt::send(&mut self.ws_sender, Message::Text(
                serde_json::json!({"type": "tool_call_end", "name": name, "result": result})
                    .to_string().into(),
            )).await;
        })
    }

    fn on_done<'b>(&'b mut self, usage: Option<(i32, i32, i32)>) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'b>> {
        Box::pin(async move {
            let (pt, ct, tt) = usage.unwrap_or((0, 0, 0));
            let _ = SinkExt::send(&mut self.ws_sender, Message::Text(
                serde_json::json!({"type": "done", "usage": {"prompt_tokens": pt, "completion_tokens": ct, "total_tokens": tt}})
                    .to_string().into(),
            )).await;
        })
    }

    fn on_error<'b>(&'b mut self, message: &'b str) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'b>> {
        let message = message.to_string();
        Box::pin(async move {
            let _ = SinkExt::send(&mut self.ws_sender, Message::Text(
                serde_json::json!({"type": "error", "message": message})
                    .to_string().into(),
            )).await;
        })
    }

    fn on_status<'b>(&'b mut self, message: &'b str) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'b>> {
        let message = message.to_string();
        Box::pin(async move {
            let _ = SinkExt::send(&mut self.ws_sender, Message::Text(
                serde_json::json!({"type": "status", "message": message})
                    .to_string().into(),
            )).await;
        })
    }
}

// ─── WebSocket handler ────────────────────────────────────────────────

/// Task output sink — records every agent event into the RunningTask
/// (replay log + live broadcast), fully decoupled from any connection.
/// Shared with the voice channel (`crate::voice`).
pub(crate) struct TaskSink {
    pub(crate) task: Arc<RunningTask>,
}

impl AgentOutputSink for TaskSink {
    fn on_text_delta<'b>(&'b mut self, text: &'b str) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'b>> {
        let json = serde_json::json!({"type": "text_delta", "content": text}).to_string();
        let task = self.task.clone();
        Box::pin(async move {
            task.emit(json);
        })
    }

    fn on_tool_call_start<'b>(&'b mut self, name: &'b str, call_id: &'b str, arguments: &'b str) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'b>> {
        let json = serde_json::json!({"type": "tool_call_start", "name": name, "call_id": call_id, "arguments": arguments}).to_string();
        let task = self.task.clone();
        Box::pin(async move {
            task.emit(json);
        })
    }

    fn on_tool_call_end<'b>(&'b mut self, name: &'b str, result: &'b str) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'b>> {
        let json = serde_json::json!({"type": "tool_call_end", "name": name, "result": result}).to_string();
        let task = self.task.clone();
        Box::pin(async move {
            task.emit(json);
        })
    }

    fn on_done<'b>(&'b mut self, usage: Option<(i32, i32, i32)>) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'b>> {
        let (pt, ct, tt) = usage.unwrap_or((0, 0, 0));
        let json = serde_json::json!({"type": "done", "usage": {"prompt_tokens": pt, "completion_tokens": ct, "total_tokens": tt}}).to_string();
        let task = self.task.clone();
        Box::pin(async move {
            task.emit(json);
        })
    }

    fn on_error<'b>(&'b mut self, message: &'b str) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'b>> {
        let json = serde_json::json!({"type": "error", "message": message}).to_string();
        let task = self.task.clone();
        Box::pin(async move {
            task.emit(json);
        })
    }

    fn on_status<'b>(&'b mut self, message: &'b str) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'b>> {
        let json = serde_json::json!({"type": "status", "message": message}).to_string();
        let task = self.task.clone();
        Box::pin(async move {
            task.emit(json);
        })
    }
}

/// Handle a WebSocket connection for a specific user.
///
/// Agent turns run as detached background tasks (see [`RunningTask`]), so a
/// running task survives client disconnects — e.g. the desktop WebView being
/// suspended while the user switches OS apps. When the client reconnects it
/// sends `load_history`; if the recorded task belongs to that conversation
/// and its output was never delivered, the server replays the missed events
/// and streams the rest live.
pub async fn ws_handler(
    ws: WebSocket,
    user_id: String,
    conv: String,
    state: crate::router::AppState,
    username: String,
    project: Option<(String, String)>,
    session_manager: Arc<SessionManager>,
    llm_router: Arc<RwLock<LlmRouter>>,
    default_model: String,
    tool_registry: Arc<ToolRegistry>,
    cron_scheduler: Arc<CronScheduler>,
    log_writer: Arc<LogWriter>,
    memory_manager: Arc<MemoryManager>,
    skill_manager: Arc<SkillManager>,
    user_store: Arc<UserStore>,
    data_dir: String,
    daemon: Arc<jcowork_daemon::Daemon>,
) {
    let (mut ws_sender, mut ws_receiver) = ws.split();

    // Get or create UserActor for this user
    let _actor = session_manager.get(&user_id);

    let scoped = project.is_some();
    // Load user's custom agent identity from memory
    let custom_identity = if scoped { None } else { agent_loop::load_agent_identity(&memory_manager, &user_id).await };

    // Load enabled skills and build skill prompt blocks
    let (skill_prompt, enabled_skill_ids) =
        if scoped { Default::default() } else { agent_loop::build_skill_prompt(&memory_manager, &skill_manager, &user_id).await };

    // Conversation history for this connection
    let mut history: Vec<jcowork_llm::provider::ChatMessage> = Vec::new();

    // Model of the most recent chat turn on this connection. UI action
    // events carry no model of their own; they must run on the model the
    // user is chatting with, not the deployment default.
    let mut last_chat_model: Option<String> = None;

    // HTML contexts converted from uploaded images (name, html).
    // Re-injected into the system prompt on every message since the
    // system prompt is reset each turn.
    let mut image_html_contexts: Vec<(String, String)> = Vec::new();

    // Contents of assistant messages that deliver converted image HTML to
    // the chat. The client persists them (kind: "image_html") and they are
    // NOT answers — a reconnect must not mistake them for the response when
    // deciding whether the background task's answer was missed.
    let mut delivered_html_messages: Vec<String> = Vec::new();

    // System prompt
    // Project skills are refreshed per turn, including after switching back from Settings.
    let system_prompt = if scoped {
        String::new()
    } else {
        agent_loop::build_system_prompt_with_identity(custom_identity.as_deref(), &skill_prompt)
    };
    history.push(jcowork_llm::provider::ChatMessage {
        role: "system".to_string(),
        content: system_prompt.clone(),
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
        images: None,
    });

    // Subscribe to reminder notifications for this user
    let mut reminder_rx = cron_scheduler.subscribe();
    let user_id_for_reminder = user_id.clone();

    // Live event stream of the conversation's current background task.
    // `None` while no task is attached to this connection.
    let mut live_task_rx: Option<tokio::sync::broadcast::Receiver<String>> = None;

    // Daemon background-task events for this conversation (task cards).
    let mut daemon_rx = daemon.subscribe(&conv);
    // Finished task results queued for injection into the next user turn.
    let mut pending_task_results: Vec<String> = Vec::new();

    loop {
        tokio::select! {
            // ── Live events from the background agent task ──
            ev = async {
                match live_task_rx.as_mut() {
                    Some(rx) => match rx.recv().await {
                        Ok(ev) => Some(ev),
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                            Some(format!("__LAGGED__:{}", n))
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                            // Channel is gone; park this branch forever.
                            std::future::pending::<Option<String>>().await
                        }
                    },
                    None => std::future::pending::<Option<String>>().await,
                }
            } => {
                if let Some(ev) = ev {
                    if let Some(skipped) = ev.strip_prefix("__LAGGED__:") {
                        // This connection fell too far behind; drop it so the
                        // client reconnects and gets a clean full replay.
                        tracing::warn!(user_id = %user_id, conv = %conv, skipped = %skipped,
                            "Live event receiver lagged; closing connection for clean replay");
                        break;
                    }
                    let _ = ws_sender.send(Message::Text(ev.into())).await;
                }
            }
            // ── Daemon background-task events (task cards + result notices) ──
            dev = async {
                match daemon_rx.recv().await {
                    Ok(ev) => Some(ev),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => None,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        std::future::pending::<Option<jcowork_daemon::DaemonEvent>>().await
                    }
                }
            } => {
                if let Some(ev) = dev {
                    if ev.user_id() == user_id {
                        if let jcowork_daemon::DaemonEvent::TaskResult { snapshot, .. } = &ev {
                            let notice = jcowork_daemon::format_task_result_message(snapshot);
                            pending_task_results.push(notice);
                            if pending_task_results.len() > 8 {
                                pending_task_results.remove(0);
                            }
                        }
                        let _ = ws_sender
                            .send(Message::Text(ev.to_json().to_string().into()))
                            .await;
                    }
                }
            }
            // ── Incoming WebSocket messages from client ──
            msg = ws_receiver.next() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        // Parse incoming message
                        let mut input: WsInput = match serde_json::from_str(&text) {
                            Ok(v) => v,
                            Err(_) => {
                                let _ = ws_sender.send(Message::Text(
                                    serde_json::json!({"type": "error", "message": "Invalid JSON"})
                                        .to_string().into(),
                                )).await;
                                continue;
                            }
                        };

                        if scoped {
                            input.context_documents = None;
                            if matches!(input.msg_type.as_deref(), Some("task_cancel" | "task_list")) { continue; }
                        }
                        // Handle stop signal: abort the running background
                        // task for this conversation (if any).
                        if input.msg_type.as_deref() == Some("stop") {
                            tracing::info!(user_id = %user_id, "Received stop signal");
                            let mut stopped_sent = false;
                            if let Some(task) = session_manager.get_task(&conv) {
                                if task.abort() {
                                    // Broadcast the stopped event to live
                                    // subscribers and record it for replay.
                                    task.emit(
                                        serde_json::json!({"type": "stopped"}).to_string(),
                                    );
                                    stopped_sent = true;
                                }
                            }
                            if !stopped_sent {
                                // No running task — acknowledge directly.
                                let _ = ws_sender.send(Message::Text(
                                    serde_json::json!({"type": "stopped"}).to_string().into(),
                                )).await;
                            }
                            continue;
                        }

                        // Background task listing / cancellation from the UI.
                        if input.msg_type.as_deref() == Some("task_list") {
                            let tasks = daemon.list_tasks(&user_id, &conv, 20).await;
                            let _ = ws_sender.send(Message::Text(
                                serde_json::json!({"type": "task_list", "tasks": tasks})
                                    .to_string().into(),
                            )).await;
                            continue;
                        }
                        if input.msg_type.as_deref() == Some("task_cancel") {
                            let task_id = input.task_id.clone().unwrap_or_default();
                            let task_id = task_id.trim().to_string();
                            let payload = if task_id.is_empty() {
                                serde_json::json!({
                                    "type": "task_cancel_ack", "ok": false,
                                    "task_id": "", "error": "task_id 缺失",
                                })
                            } else {
                                match daemon.cancel_task(&user_id, &conv, &task_id).await {
                                    Ok(snap) => serde_json::json!({
                                        "type": "task_cancel_ack", "ok": true,
                                        "task_id": snap.id, "status": snap.status, "task": snap,
                                    }),
                                    Err(e) => serde_json::json!({
                                        "type": "task_cancel_ack", "ok": false,
                                        "task_id": task_id, "error": e.to_string(),
                                    }),
                                }
                            };
                            let _ = ws_sender.send(Message::Text(payload.to_string().into())).await;
                            continue;
                        }

                        // Handle history restore: replace connection history with
                        // the client's persisted conversation (keep system prompt)
                        if input.msg_type.as_deref() == Some("load_history") {
                            let system = history.first().cloned();
                            history.clear();
                            if let Some(sys) = system {
                                history.push(sys);
                            }
                            if let Some(msgs) = input.history {
                                for m in msgs {
                                    if m.role != "user" && m.role != "assistant" {
                                        continue;
                                    }
                                    if m.content.trim().is_empty() {
                                        continue;
                                    }
                                    if m.role == "assistant"
                                        && matches!(m.kind.as_deref(), Some("image_html") | Some("task_result"))
                                    {
                                        // Non-answer assistant notices restored from the
                                        // client's persisted history (converted HTML
                                        // delivery, background task results).
                                        delivered_html_messages.push(m.content.clone());
                                    }
                                    history.push(jcowork_llm::provider::ChatMessage {
                                        role: m.role,
                                        content: m.content,
                                        tool_calls: None,
                                        tool_call_id: None,
                                        reasoning_content: None,
                                        images: None,
                                    });
                                }
                            }
                            tracing::info!(user_id = %user_id, history_len = history.len(), "Conversation history restored");

                            // Rehydrate background task cards for this conversation.
                            let tasks = daemon.list_tasks(&user_id, &conv, 20).await;
                            let _ = ws_sender.send(Message::Text(
                                serde_json::json!({"type": "task_list", "tasks": tasks})
                                    .to_string().into(),
                            )).await;

                            // ── Re-attach to a background task for this conversation ──
                            // If the task that started with the client's last user
                            // message is still running (or finished while the
                            // client was disconnected and its output was never
                            // delivered), replay the missed events and continue
                            // streaming live.
                            let mut attached = false;
                            if let Some(task) = session_manager.get_task(&conv) {
                                if let Some(idx) = history.iter().rposition(|m| m.role == "user") {
                                    // An assistant message only counts as the response if it
                                    // is not a converted-HTML delivery message.
                                    let missed_response = !history[idx + 1..].iter().any(|m| {
                                        m.role == "assistant"
                                            && !delivered_html_messages.iter().any(|h| h == &m.content)
                                    });
                                    tracing::info!(
                                        missed_response,
                                        delivered_count = delivered_html_messages.len(),
                                        tail = ?history[idx + 1..].iter().map(|m| (m.role.as_str(), m.content.len())).collect::<Vec<_>>(),
                                        "re-attach check"
                                    );
                                    if missed_response && history[idx].content == task.start_message {
                                        let _ = ws_sender.send(Message::Text(
                                            serde_json::json!({"type": "task_resume"}).to_string().into(),
                                        )).await;
                                        let (rx, snapshot) = task.attach();
                                        for ev in snapshot {
                                            let _ = ws_sender.send(Message::Text(ev.into())).await;
                                        }
                                        live_task_rx = Some(rx);
                                        attached = true;
                                        // If the task already finished, adopt its
                                        // final history for follow-up context.
                                        if !task.is_running() {
                                            if let Some(h) = task.take_final_history() {
                                                history = h;
                                            }
                                        }
                                        tracing::info!(user_id = %user_id, conv = %conv,
                                            running = task.is_running(),
                                            "Client re-attached to background task");
                                    }
                                }
                            }
                            if !attached {
                                // Client is on a different conversation state;
                                // stop forwarding any previous task's events.
                                live_task_rx = None;
                            }
                            continue;
                        }

                        // ── Generative-UI interaction channel (声明式协议) ──
                        // value/context only update conversation state (never a
                        // turn); action becomes a normal agent turn whose user
                        // message is the canonical `[界面动作]` content.
                        if input.msg_type.as_deref() == Some("ui_event") {
                            let ack = |ok: bool, error: Option<String>| {
                                serde_json::json!({"type": "ui_event_ack", "ok": ok, "error": error})
                            };
                            let Some(ev) = input.event.take() else {
                                let _ = ws_sender.send(Message::Text(
                                    ack(false, Some("event 缺失".into())).to_string().into(),
                                )).await;
                                continue;
                            };
                            let state = session_manager.ui_state(&conv);
                            match ev.kind.as_str() {
                                "value" | "context" => {
                                    let result = {
                                        let mut s = state.lock().unwrap();
                                        if ev.kind == "value" { s.apply_value(&ev) } else { s.apply_context(&ev) }
                                    };
                                    let msg = match result {
                                        Ok(()) => ack(true, None),
                                        Err(e) => ack(false, Some(e)),
                                    };
                                    let _ = ws_sender.send(Message::Text(msg.to_string().into())).await;
                                    continue;
                                }
                                "action" => {
                                    if let Err(e) = crate::gen_ui::UiState::validate_action(&ev) {
                                        let _ = ws_sender.send(Message::Text(
                                            ack(false, Some(e)).to_string().into(),
                                        )).await;
                                        continue;
                                    }
                                    // Busy: reject WITHOUT consuming the idempotency
                                    // key so the client can retry the same requestId.
                                    if session_manager.get_task(&conv).map(|t| t.is_running()).unwrap_or(false) {
                                        let _ = ws_sender.send(Message::Text(
                                            ack(false, Some("当前对话已有任务正在运行，请等待完成后再试".into())).to_string().into(),
                                        )).await;
                                        continue;
                                    }
                                    let duplicate = {
                                        let mut s = state.lock().unwrap();
                                        let dup = s.seen_request(&ev.request_id);
                                        if !dup {
                                            s.apply_action(&ev);
                                        }
                                        dup
                                    };
                                    if duplicate {
                                        // Idempotent replay — acknowledge, no new turn.
                                        let _ = ws_sender.send(Message::Text(
                                            ack(true, None).to_string().into(),
                                        )).await;
                                        continue;
                                    }
                                    // Fall through to the normal turn path with the
                                    // canonical action content as the user message
                                    // (matches the client's persisted bubble and the
                                    // background-task fingerprint).
                                    input.content = Some(ev.content.clone());
                                    input.msg_type = None;
                                    input.images = None;
                                    input.context_documents = None;
                                    if input.model.is_none() {
                                        input.model = last_chat_model.clone();
                                    }
                                }
                                other => {
                                    let _ = ws_sender.send(Message::Text(
                                        ack(false, Some(format!("未知事件类型 {}", other))).to_string().into(),
                                    )).await;
                                    continue;
                                }
                            }
                        }

                        let user_content = input.content.clone().unwrap_or_default();

                        // Resolve model early — image handling needs it too
                        let account_default = llm_router.read().unwrap().for_user(&user_id).default_for(&default_model);
                        let engine = input.engine.as_deref().unwrap_or("default");
                        let use_cli = engine != "default";
                        let model_str = if use_cli { engine } else { input.model.as_deref().unwrap_or(&account_default) };
                        last_chat_model = (!use_cli).then(|| model_str.to_string());

                        // Reject a new task while one is already running for this
                        // conversation; adopt the finished task's history so
                        // follow-up messages keep the right context.
                        if let Some(task) = session_manager.get_task(&conv) {
                            if task.is_running() {
                                let _ = ws_sender.send(Message::Text(
                                    serde_json::json!({"type": "error", "message": "当前对话已有任务正在运行，请等待完成或点击停止后再发送"})
                                        .to_string().into(),
                                )).await;
                                continue;
                            }
                            if let Some(h) = task.take_final_history() {
                                history = h;
                            }
                        }

                        // Status: message received
                        let _ = ws_sender.send(Message::Text(
                            serde_json::json!({"type": "status", "message": "📨 收到消息，正在处理..."})
                                .to_string().into(),
                        )).await;

                        // Use the exact same registry for model schemas and dispatch.
                        let revoked = crate::router::projects::sharing::interruption(
                            user_id.clone(), project.as_ref().map(|(id,_)| id.clone()));
                        let (mut turn_prompt, registry) = if let Some((id, client_conv)) = &project {
                            match state.project_turn(&user_id, id, client_conv).await {
                                Ok(turn) => turn,
                                Err(e) => {
                                    let _ = ws_sender.send(Message::Text(
                                        serde_json::json!({"type":"error","message":e.to_string()}).to_string().into()
                                    )).await;
                                    continue;
                                }
                            }
                        } else {
                            (system_prompt.clone(), tool_registry.clone())
                        };
                        // Never register a turn's user message or project scope on the shared registry.
                        let task_tool = state.project_task_tool(
                            &username, project.as_ref().map(|(id, _)| id.as_str()), &user_content, &history,
                        );
                        let turn_registry = Arc::new(registry.with_tool(task_tool));
                        turn_prompt.push_str("\n左侧项目的任务、待办项（代办项）增删改查必须使用 project_tasks，不要替换成提醒、文档或飞书任务。仅执行用户明确要求的操作。未指定项目时优先使用对话选中的项目；未选中时按用户明确点名的项目操作，不得猜测或缩写。连续补充负责人、截止日期、进度等时沿用同一会话刚确定的项目和任务，用 update 仅补充新字段。用户回复“是的”等确认时执行刚才待确认的修改，不要要求重复项目名和任务名。切换话题或目标有歧义时先询问；删除必须在本条明确点名。先查任务核对原名和负责人，修改只传要变更的字段。只有工具返回成功才能说已保存，回复中写明项目名和任务标题。");
                        // Reset system prompt (in case previous message had docs appended)
                        if !history.is_empty() {
                            history[0].content = turn_prompt;
                        }

                        // Inject live generative-UI state (control values +
                        // browsing context). Reference only — the block itself
                        // marks it as non-instructions.
                        let ui_block = session_manager.ui_state(&conv).lock().unwrap().prompt_block();
                        if let Some(block) = ui_block {
                            if !history.is_empty() {
                                history[0].content.push_str(&block);
                            }
                        }

                        // ── Handle image attachments ──
                        // Plain image Q&A is answered natively by the chat model when it
                        // supports vision. HTML conversion only runs when the user
                        // explicitly asks for it — or as a fallback so a text-only chat
                        // model can still reason about the picture.
                        let html_msgs_base = delivered_html_messages.len();
                        let has_images = input.images.as_ref().map(|v| !v.is_empty()).unwrap_or(false);
                        let wants_image_html = has_images && user_wants_image_html(&user_content);
                        let native_images = has_images
                            && (use_cli || (!wants_image_html
                            && llm_router.read().map(|r| r.for_user(&user_id).model_supports_vision(model_str)).unwrap_or(false)));
                        if let Some(imgs) = &input.images {
                            if !imgs.is_empty() && !native_images {
                                // Live re-check skill enablement and read the skill config
                                // (enabled_skill_ids is computed once at connection start
                                // and may be stale).
                                let memory_entries = memory_manager
                                    .recall_all(&user_id)
                                    .await
                                    .unwrap_or_default();
                                let image_skill_enabled = memory_entries
                                    .iter()
                                    .any(|e| e.category == "skill_enabled" && e.content == "builtin:image_to_html");
                                if wants_image_html && !image_skill_enabled {
                                    let _ = ws_sender.send(Message::Text(
                                        serde_json::json!({"type": "error", "message": "无法处理图片输入：请先在「技能」页面开启「图片转HTML」技能"})
                                            .to_string().into(),
                                    )).await;
                                    continue;
                                }
                                // VL model chosen for this skill in the skills page (may be unset)
                                let configured_vl_model = memory_entries
                                    .into_iter()
                                    .find(|e| e.category == "skill_config:builtin:image_to_html")
                                    .map(|e| e.content);

                                // Resolve the vision model: user-configured one first, then auto-pick.
                                // The read guard must not live across the awaits below, so both
                                // outcomes are computed inside the block and handled after it.
                                let (vision_model, configured_invalid) = {
                                    let routers = llm_router.read().unwrap();
                                    let router = routers.for_user(&user_id);
                                    match &configured_vl_model {
                                        Some(m) if router.model_supports_vision(m) => (Some(m.clone()), None),
                                        Some(m) => (None, Some(m.clone())),
                                        None => (router.find_vision_model(model_str), None),
                                    }
                                };
                                if let Some(bad) = configured_invalid {
                                    let _ = ws_sender.send(Message::Text(
                                        serde_json::json!({"type": "error", "message": format!("技能「图片转HTML」选择的视觉模型 {} 已不可用或不支持视觉输入，请到「技能」页面重新选择", bad)})
                                            .to_string().into(),
                                    )).await;
                                    continue;
                                }
                                let vision_model = match vision_model {
                                    Some(m) => m,
                                    None => {
                                        let _ = ws_sender.send(Message::Text(
                                            serde_json::json!({"type": "error", "message": "没有可用的多模态模型：请在 providers 中为支持视觉的模型添加 \"vision\": true 标记"})
                                                .to_string().into(),
                                        )).await;
                                        continue;
                                    }
                                };

                                let vision_provider = {
                                    let routers = llm_router.read().unwrap();
                                    let router = routers.for_user(&user_id);
                                    router.get_provider(&vision_model)
                                };
                                let vision_provider = match vision_provider {
                                    Ok(p) => p,
                                    Err(e) => {
                                        let _ = ws_sender.send(Message::Text(
                                            serde_json::json!({"type": "error", "message": format!("多模态模型不可用: {}", e)})
                                                .to_string().into(),
                                        )).await;
                                        continue;
                                    }
                                };

                                let mut conversion_failed = false;
                                for img in imgs {
                                    let convert_note = if wants_image_html {
                                        format!("🖼 正在用 {} 将图片 {} 转换为 HTML ...", vision_model, img.name)
                                    } else {
                                        format!("🖼 对话模型不支持视觉输入，正用 {} 把图片 {} 转成文字描述供问答参考 ...", vision_model, img.name)
                                    };
                                    let _ = ws_sender.send(Message::Text(
                                        serde_json::json!({"type": "status", "message": convert_note})
                                            .to_string().into(),
                                    )).await;

                                    let convert_msgs = vec![jcowork_llm::provider::ChatMessage {
                                        role: "user".to_string(),
                                        content: agent_loop::build_image_to_html_prompt(),
                                        tool_calls: None,
                                        tool_call_id: None,
                                        reasoning_content: None,
                                        images: Some(vec![img.data.clone()]),
                                    }];

                                    // Run the conversion while keeping the connection loop
                                    // responsive: a stop signal cancels the conversion, other
                                    // messages get a busy notice, and a closed socket ends the handler.
                                    let convert_future = async {
                                        match tokio::time::timeout(
                                            std::time::Duration::from_secs(600),
                                            vision_provider.chat(&convert_msgs, &[]),
                                        ).await {
                                            Ok(Ok(resp)) => {
                                                let html = agent_loop::strip_html_fences(&resp.message.content);
                                                if html.is_empty() {
                                                    Err("模型返回为空".to_string())
                                                } else {
                                                    Ok(html)
                                                }
                                            }
                                            Ok(Err(e)) => Err(e.to_string()),
                                            Err(_) => Err("转换超时，请重试".to_string()),
                                        }
                                    };
                                    tokio::pin!(convert_future);

                                    let mut stopped = false;
                                    let html_result: Result<String, String> = loop {
                                        tokio::select! {
                                            r = &mut convert_future => break r,
                                            inc = ws_receiver.next() => match inc {
                                                Some(Ok(Message::Text(text))) => {
                                                    match serde_json::from_str::<WsInput>(&text) {
                                                        Ok(inp) if inp.msg_type.as_deref() == Some("stop") => {
                                                            // Dropping the future below cancels the in-flight request
                                                            stopped = true;
                                                        }
                                                        _ => {
                                                            let _ = ws_sender.send(Message::Text(
                                                                serde_json::json!({"type": "error", "message": "正在转换图片，请稍候再发送"})
                                                                    .to_string().into(),
                                                            )).await;
                                                        }
                                                    }
                                                }
                                                // Connection gone: cancel the conversion and end this handler
                                                Some(Ok(Message::Close(_))) | None => return,
                                                Some(Err(_)) => return,
                                                _ => {}
                                            }
                                        }
                                        if stopped {
                                            let _ = ws_sender.send(Message::Text(
                                                serde_json::json!({"type": "stopped"}).to_string().into(),
                                            )).await;
                                            break Err("stopped".to_string());
                                        }
                                    };

                                    match html_result {
                                        Ok(html) => {
                                            image_html_contexts.push((img.name.clone(), html.clone()));
                                            // Deliver the converted HTML to the chat as its
                                            // own assistant message BEFORE the answer turn:
                                            // the client shows and persists it immediately,
                                            // and it stays in history as ground truth for
                                            // follow-up questions (also across reconnects).
                                            let html_message = format!(
                                                "图片 {} 已转换为 HTML：\n\n```html\n{}\n```",
                                                img.name, html
                                            );
                                            delivered_html_messages.push(html_message.clone());
                                            let _ = ws_sender.send(Message::Text(
                                                serde_json::json!({"type": "image_html", "name": img.name, "html": html})
                                                    .to_string().into(),
                                            )).await;
                                            let _ = ws_sender.send(Message::Text(
                                                serde_json::json!({"type": "status", "message": format!("✅ 图片 {} 已转换为 HTML，并加入上下文", img.name)})
                                                    .to_string().into(),
                                            )).await;
                                        }
                                        Err(e) => {
                                            if !stopped {
                                                let _ = ws_sender.send(Message::Text(
                                                    serde_json::json!({"type": "error", "message": format!("图片 {} 转换失败: {}", img.name, e)})
                                                        .to_string().into(),
                                                )).await;
                                            }
                                            conversion_failed = true;
                                            break;
                                        }
                                    }
                                }
                                if conversion_failed {
                                    continue;
                                }
                            }
                        }

                        // Re-inject converted image HTML context every message
                        // (survives the system prompt reset above)
                        if !image_html_contexts.is_empty() {
                            agent_loop::inject_image_html_context(&mut history, &image_html_contexts);
                        }

                        // Inject context documents into system prompt
                        if let Some(docs) = &input.context_documents {
                            if !docs.is_empty() && !history.is_empty() {
                                let doc_count = docs.len();
                                let doc_names: Vec<&str> = docs.iter().map(|d| d.name.as_str()).collect();
                                let _ = ws_sender.send(Message::Text(
                                    serde_json::json!({"type": "status", "message": format!("📄 已加载 {} 个文档: {}", doc_count, doc_names.join(", "))})
                                        .to_string().into(),
                                )).await;

                                let doc_tuples: Vec<(String, Option<String>, String)> = docs.iter()
                                    .map(|d| (d.name.clone(), d.path.clone(), d.content.clone()))
                                    .collect();
                                agent_loop::inject_documents_to_system_prompt(&mut history, &doc_tuples);
                            }
                        }

                        // Inject Excel analysis guidance
                        let has_excel_docs = input.context_documents.as_ref().map(|docs| {
                            docs.iter().any(|doc| {
                                doc.name.ends_with(".xlsx") || doc.name.ends_with(".xls")
                                || doc.path.as_deref().map(|p| p.ends_with(".xlsx") || p.ends_with(".xls")).unwrap_or(false)
                            })
                        }).unwrap_or(false);
                        if let Some(extra_guidance) = agent_loop::build_excel_analysis_guidance(&user_content, has_excel_docs) {
                            if !history.is_empty() {
                                history[0].content.push_str(&extra_guidance);
                            }
                        }

                        // Add user message to history
                        let user_content = if user_content.trim().is_empty() && has_images {
                            if native_images {
                                "请描述这张图片的内容。".to_string()
                            } else {
                                "请基于图片转换得到的 HTML，介绍图片的内容。".to_string()
                            }
                        } else {
                            user_content
                        };
                        // Background task results that finished since the previous
                        // user turn are injected as assistant notices so the direct
                        // agent keeps full context.
                        let injected_notices = pending_task_results.len();
                        for notice in pending_task_results.drain(..) {
                            history.push(jcowork_llm::provider::ChatMessage {
                                role: "assistant".to_string(),
                                content: notice,
                                tool_calls: None,
                                tool_call_id: None,
                                reasoning_content: Some(String::new()),
                                images: None,
                            });
                        }
                        history.push(jcowork_llm::provider::ChatMessage {
                            role: "user".to_string(),
                            content: user_content.clone(),
                            tool_calls: None,
                            tool_call_id: None,
                            reasoning_content: None,
                            images: if native_images {
                                input.images.as_ref().map(|imgs| {
                                    imgs.iter().map(|i| i.data.clone()).collect()
                                })
                            } else {
                                None
                            },
                        });

                        // Record the converted HTML as the assistant's own messages right
                        // after the user message: the answering model sees its prior output,
                        // and clients that reconnect receive the HTML back via load_history.
                        for html_msg in &delivered_html_messages[html_msgs_base..] {
                            history.push(jcowork_llm::provider::ChatMessage {
                                role: "assistant".to_string(),
                                content: html_msg.clone(),
                                tool_calls: None,
                                tool_call_id: None,
                                // Thinking-mode providers (e.g. DeepSeek v4) reject any
                                // assistant message without `reasoning_content` when tools
                                // are passed. This turn has no real reasoning, but the
                                // field must be present — an empty string is accepted.
                                reasoning_content: Some(String::new()),
                                images: None,
                            });
                        }

                        // Resolve provider
                        let provider = if use_cli {
                            crate::cli::provider(&data_dir, &user_id, engine)
                        } else {
                            let routers = llm_router.read().unwrap();
                            let router = routers.for_user(&user_id);
                            router.get_provider(model_str)
                        };
                        let provider = match provider {
                            Ok(p) => p,
                            Err(e) => {
                                let _ = ws_sender.send(Message::Text(
                                    serde_json::json!({"type": "error", "message": e.to_string()})
                                        .to_string().into(),
                                )).await;
                                // Roll back everything this message added: the HTML
                                // delivery messages (if any), the user message and
                                // the injected task-result notices.
                                let added = delivered_html_messages.len() - html_msgs_base;
                                for _ in 0..=added + injected_notices {
                                    history.pop();
                                }
                                continue;
                            }
                        };

                        // Filter tools by enabled skills
                        let mut tools = if scoped {
                            turn_registry.all_schemas()
                        } else {
                            agent_loop::filter_tools_by_skill(&turn_registry.all_schemas(), &enabled_skill_ids)
                        };

                        // ── Public-account @mentions ──
                        // Mentions persist across the conversation: scan every
                        // user message in history (the current one is already
                        // appended) against the list of public accounts.
                        let public_users: Vec<(String, String)> = if scoped { vec![] } else { user_store
                            .list_public_users()
                            .await
                            .map(|users| users.into_iter().map(|u| (u.id, u.username)).collect())
                            .unwrap_or_default() };
                        let mut mentions: Vec<(String, String)> = Vec::new();
                        for m in history.iter().filter(|m| m.role == "user") {
                            for pair in agent_loop::extract_public_mentions(&m.content, &public_users) {
                                if !mentions.iter().any(|(id, _)| id == &pair.0) {
                                    mentions.push(pair);
                                }
                            }
                        }
                        // Without mentions the public tools are unavailable —
                        // hide them from the model entirely.
                        if mentions.is_empty() {
                            tools.retain(|t| {
                                t.function.name != "public_doc_search"
                                    && t.function.name != "public_doc_content"
                            });
                        } else {
                            let names: Vec<String> =
                                mentions.iter().map(|(_, n)| format!("@{}", n)).collect();
                            let _ = ws_sender.send(Message::Text(
                                serde_json::json!({"type": "status", "message": format!("👤 已识别公开用户 {}，可检索其公开文档", names.join("、"))})
                                    .to_string().into(),
                            )).await;
                        }
                        let mention_ctx_msg = agent_loop::build_public_mention_context_msg(&mentions);

                        // Compute per-user workspace root
                        let workspace_root = format!("{}/{}/workspace", data_dir, user_id);
                        let _ = tokio::fs::create_dir_all(&workspace_root).await;
                        let tool_ctx = ToolContext {
                            user_id: user_id.clone(),
                            workspace_root,
                            source_root: None,
                            mentioned_public_users: mentions,
                            model: Some(model_str.to_string()),
                        };
                        // Fetch active reminders/cron jobs for context injection
                        let active_reminders = if scoped { vec![] } else { cron_scheduler.list_reminders(&user_id).await };
                        let active_cron_jobs = if scoped { vec![] } else { cron_scheduler.list_cron_jobs(&user_id).await };
                        let reminder_ctx_msg = agent_loop::build_reminder_context_msg(&active_reminders, &active_cron_jobs);
                        // Merge reminder + mention context into the single
                        // pre_context slot of run_turn.
                        let pre_context_msg = agent_loop::merge_context_msgs(reminder_ctx_msg, mention_ctx_msg);

                        // ── Run agent turn as a detached background task ──
                        // The task keeps running even if this WebSocket drops
                        // (e.g. desktop app window suspended while the user
                        // switches OS apps). Events are recorded in the task
                        // log and broadcast to attached connections live.
                        let task = RunningTask::new(user_content.clone());
                        session_manager.set_task(&conv, task.clone());
                        let (task_rx, _empty_snapshot) = task.attach();
                        live_task_rx = Some(task_rx);

                        let history_snapshot = history.clone();
                        let user_id_task = user_id.clone();
                        let model_task = model_str.to_string();
                        let task_for_spawn = task.clone();
                        let tool_registry_task = turn_registry;
                        let log_writer_task = log_writer.clone();

                        let join = tokio::spawn(async move {
                            // Drop guard: always mark the task finished, even on
                            // panic or abort (stop signal).
                            struct RunGuard(Arc<RunningTask>);
                            impl Drop for RunGuard {
                                fn drop(&mut self) {
                                    self.0.set_finished();
                                }
                            }
                            let _guard = RunGuard(task_for_spawn.clone());

                            let mut sink = TaskSink { task: task_for_spawn.clone() };
                            let mut task_history = history_snapshot;

                            let run = agent_loop::run_turn(AgentTurnOptions {
                                history: &mut task_history,
                                tools: &tools,
                                provider,
                                tool_registry: tool_registry_task,
                                tool_ctx: &tool_ctx,
                                pre_context: pre_context_msg.as_ref(),
                                // Interactive chat budget. run_turn reserves the
                                // final round for a tools-off summary, so a turn
                                // always ends with a real conclusion.
                                max_turns: 30,
                                llm_timeout_secs: if use_cli { 300 } else { 60 },
                                stream_timeout_secs: 120,
                                tool_timeout_secs: if scoped { 125 } else { 30 },
                                output: &mut sink,
                                user_id: &user_id_task,
                                model: &model_task,
                                log_writer: Some(log_writer_task),
                            });
                            let result: AgentTurnResult = tokio::select! {
                                biased;
                                _ = revoked => {
                                    task_for_spawn.emit(serde_json::json!({"type":"error","message":"项目访问权限已变更，本轮已停止。"}).to_string());
                                    return;
                                }
                                result = run => result
                            };

                            // Fallback if run_turn didn't send a done event
                            if !result.completed && !use_cli {
                                let fallback_message = if result.turns_used > 0 {
                                    format!(
                                        "我已完成多轮工具探查，但还没来得及生成最终结论。你可以基于当前结果继续追问，或让我直接根据最近一次工具调用结果做总结。"
                                    )
                                } else {
                                    "我已完成处理流程，但模型没有产出最终文本回答。请直接重试一次，或让我基于当前已获取的数据继续总结。".to_string()
                                };
                                task_for_spawn.emit(
                                    serde_json::json!({"type": "text_delta", "content": fallback_message})
                                        .to_string(),
                                );
                                task_for_spawn.emit(
                                    serde_json::json!({"type": "done", "usage": {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0}})
                                        .to_string(),
                                );
                            }

                            // Publish the finished conversation history so the
                            // next connection (or follow-up message) can adopt it.
                            task_for_spawn.set_final_history(task_history);
                        });
                        task.set_abort_handle(join.abort_handle());
                    }
                    Some(Ok(Message::Close(_))) => break,
                    Some(Err(e)) => {
                        tracing::warn!(user_id = %user_id, err = %e, "WebSocket error");
                        break;
                    }
                    Some(Ok(_)) => {}
                    None => break,
                }
            }
            // ── Reminder notification from CronScheduler ──
            reminder = reminder_rx.recv(), if !scoped => {
                if let Ok(reminder) = reminder {
                    if reminder.user_id == user_id_for_reminder {
                        // Send reminder notification to client
                        let _ = ws_sender.send(Message::Text(
                            serde_json::to_string(&WsOutput::Reminder {
                                id: reminder.id.clone(),
                                message: reminder.message.clone(),
                                fire_at: reminder.fire_at.clone(),
                            }).unwrap().into(),
                        )).await;

                        // Cron-job reminders are executed by the background cron executor.
                        // Only execute one-time reminder actions here (no cron_job_id).
                        if reminder.cron_job_id.is_none() {
                            if let Some(action) = &reminder.action {
                                tracing::info!(action = %action, "Executing reminder action");

                                // Adopt the finished background task's history
                                // so the action runs with the full context.
                                if let Some(task) = session_manager.get_task(&conv) {
                                    if !task.is_running() {
                                        if let Some(h) = task.take_final_history() {
                                            history = h;
                                        }
                                    }
                                }

                                history.push(jcowork_llm::provider::ChatMessage {
                                    role: "user".to_string(),
                                    content: action.clone(),
                                    tool_calls: None,
                                    tool_call_id: None,
                                    reasoning_content: None,
                                    images: None,
                                });

                                let provider = {
                                    let routers = llm_router.read().unwrap();
                                    let router = routers.for_user(&user_id);
                                    router.get_provider(&router.default_for(&default_model))
                                };
                                if let Ok(provider) = provider {
                                    let tools = agent_loop::filter_tools_by_skill(
                                        &tool_registry.all_schemas(), &enabled_skill_ids,
                                    );
                                    let workspace_root = format!("{}/{}/workspace", data_dir, user_id);
                                    let _ = tokio::fs::create_dir_all(&workspace_root).await;
                                    let tool_ctx = ToolContext {
                                        user_id: user_id.clone(),
                                        workspace_root,
                                        source_root: None,
                                        mentioned_public_users: Vec::new(),
                                        model: Some(default_model.clone()),
                                    };
                                    let mut sink = WsSink {
                                        ws_sender: &mut ws_sender,
                                    };

                                    let _ = agent_loop::run_turn(AgentTurnOptions {
                                        history: &mut history,
                                        tools: &tools,
                                        provider,
                                        tool_registry: tool_registry.clone(),
                                        tool_ctx: &tool_ctx,
                                        pre_context: None,
                                        max_turns: 5,
                                        llm_timeout_secs: 60,
                                        stream_timeout_secs: 120,
                                        tool_timeout_secs: 30,
                                        output: &mut sink,
                                        user_id: &user_id,
                                        model: &default_model,
                                        log_writer: Some(log_writer.clone()),
                                    }).await;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// True when the message text explicitly asks to convert an uploaded image
/// into HTML / a web page, as opposed to asking questions about the image.
fn user_wants_image_html(text: &str) -> bool {
    let lower = text.to_lowercase();
    if !lower.contains("html") && !text.contains("网页") {
        return false;
    }
    ["转", "转换", "生成", "还原", "变", "变成", "做", "制作", "输出", "导出", "画"]
        .iter()
        .any(|kw| lower.contains(kw))
}

#[cfg(test)]
mod tests {
    use super::user_wants_image_html;

    #[test]
    fn html_intent_detection() {
        // Explicit conversion requests
        assert!(user_wants_image_html("把这张图转成html"));
        assert!(user_wants_image_html("帮我生成一个网页"));
        assert!(user_wants_image_html("还原成网页"));
        assert!(user_wants_image_html("输出HTML代码"));
        // Plain image Q&A — no conversion intent
        assert!(!user_wants_image_html("这张图里写了什么"));
        assert!(!user_wants_image_html("介绍一下图片内容"));
        assert!(!user_wants_image_html("图上有几个人"));
        // Mentions html but not as a conversion request
        assert!(!user_wants_image_html("html 是什么缩写"));
        assert!(!user_wants_image_html(""));
        assert!(!user_wants_image_html("这张网页截图好看吗"));
    }
}
