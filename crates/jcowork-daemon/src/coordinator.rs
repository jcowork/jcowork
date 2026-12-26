//! Daemon coordinator: conversation runtimes, background task lifecycle,
//! FIFO announcement queues and foreground tool routing.
//!
//! Layering (Qwen-Live-Harness style):
//! - Host (desktop/browser) sends raw audio and receives events.
//! - Daemon (this crate) owns sessions, delegates heavy work to a background
//!   executor, keeps a delegated-task list and re-injects results at a
//!   suitable moment (announcement queue).
//! - Foreground (Qwen realtime) holds only a minimal tool surface
//!   ([`FOREGROUND_TOOL_ALLOWLIST`]); everything heavy goes through
//!   `task_submit`.

use crate::executor::{
    workspace_root_for, AcpAgentExecutor, BackgroundExecutor, ExecutionRequest, ExecutionSink,
    InProcessAgentExecutor,
};
use crate::tasks::*;

use anyhow::{anyhow, Result};
use dashmap::DashMap;
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::broadcast;

use jcowork_agent::r#loop as agent_loop;
use jcowork_llm::provider::{FunctionDefinition, ToolDefinition};
use jcowork_llm::LlmRouter;
use jcowork_logs::LogWriter;
use jcowork_memory::MemoryManager;
use jcowork_skills::SkillManager;
use jcowork_storage::{BackgroundTaskRow, BackgroundTaskStore};
use jcowork_tools::base::ToolContext;
use jcowork_tools::registry::ToolRegistry;

/// Tools the foreground realtime model may call directly. Everything else
/// (shell, files, excel, docs, lark, heavy chains) is only reachable through
/// the background executor via `task_submit`.
pub const FOREGROUND_TOOL_ALLOWLIST: &[&str] = &[
    "web_search",
    "memory_recall",
    "memory_search",
    "task_submit",
    "task_cancel",
    "task_status",
];

/// Daemon-provided task tools (not part of the shared ToolRegistry).
pub const TASK_TOOL_NAMES: &[&str] = &["task_submit", "task_cancel", "task_status"];

/// Foreground conversation policy appended to the realtime system prompt.
pub const FOREGROUND_SYSTEM_POLICY: &str = "\
【全双工语音前台策略】
你正在和用户进行实时语音通话，直接口语交流：回答要简短、自然、口语化（通常 1–3 句话），不要朗读 Markdown、列表或代码。
你的工具面保持极简，只有：web_search、memory_recall、memory_search、task_submit、task_cancel、task_status。
- 简单问答、闲聊、常识、以及需要快速查一下的当前信息：直接回答，或只调用 web_search / memory_recall / memory_search。
- 任何耗时、多步骤、需要大量工具或深入分析的任务（深度调研与报告、编写或修改代码、文件批量处理、数据分析、电脑操作等）：不要自己展开执行，立刻调用 task_submit 提交完整、独立的任务目标，然后用一句话简短向用户确认（例如“好的，我已经安排后台处理，完成后会告诉你”），随后保持安静。
- 用户询问进度时调用 task_status；用户要求取消某个后台任务时调用 task_cancel。
- 后台任务完成后系统会在对话空闲时异步播报结果；用户打断只影响当前语音对话，不会打断已在后台执行的任务。
- 不要声称已经完成尚未真正完成的事情；提交任务后等待后台结果通知。";

/// Events broadcast to subscribers of a conversation (text WS, voice WS).
#[derive(Debug, Clone)]
pub enum DaemonEvent {
    /// Task state/progress changed (queued/running/progress/cancelled...).
    TaskUpdate {
        user_id: String,
        snapshot: TaskSnapshot,
    },
    /// Task reached a terminal state (succeeded/failed/cancelled/interrupted).
    TaskResult {
        user_id: String,
        snapshot: TaskSnapshot,
    },
}

impl DaemonEvent {
    pub fn user_id(&self) -> &str {
        match self {
            Self::TaskUpdate { user_id, .. } | Self::TaskResult { user_id, .. } => user_id,
        }
    }

    pub fn snapshot(&self) -> &TaskSnapshot {
        match self {
            Self::TaskUpdate { snapshot, .. } | Self::TaskResult { snapshot, .. } => snapshot,
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        match self {
            Self::TaskUpdate { snapshot, .. } => snapshot.to_event_json("task_update"),
            Self::TaskResult { snapshot, .. } => {
                let mut v = snapshot.to_event_json("task_result");
                if let Some(obj) = v.as_object_mut() {
                    // Spoken notification (persisted by clients as the chat
                    // notice) and the longer LLM-facing result summary.
                    obj.insert(
                        "announcement".to_string(),
                        serde_json::json!(announcement_text(snapshot)),
                    );
                    obj.insert(
                        "notice".to_string(),
                        serde_json::json!(format_task_result_message(snapshot)),
                    );
                }
                v
            }
        }
    }
}

/// Per-conversation runtime: event fan-out, active foreground calls and the
/// FIFO announcement queue.
pub struct ConversationRuntime {
    pub conv_id: String,
    event_tx: broadcast::Sender<DaemonEvent>,
    active_calls: AtomicUsize,
    announcements: Mutex<VecDeque<String>>,
}

impl ConversationRuntime {
    fn new(conv_id: &str) -> Self {
        let (event_tx, _) = broadcast::channel(512);
        Self {
            conv_id: conv_id.to_string(),
            event_tx,
            active_calls: AtomicUsize::new(0),
            announcements: Mutex::new(VecDeque::new()),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<DaemonEvent> {
        self.event_tx.subscribe()
    }

    fn emit(&self, event: DaemonEvent) {
        let _ = self.event_tx.send(event);
    }

    fn push_announcement(&self, task_id: String) {
        let mut q = self.announcements.lock().unwrap();
        if !q.iter().any(|id| id == &task_id) {
            q.push_back(task_id);
        }
    }

    fn pop_announcement(&self) -> Option<String> {
        self.announcements.lock().unwrap().pop_front()
    }

    pub fn has_active_call(&self) -> bool {
        self.active_calls.load(Ordering::SeqCst) > 0
    }

    pub fn active_call_count(&self) -> usize {
        self.active_calls.load(Ordering::SeqCst)
    }

    pub fn pending_announcements(&self) -> usize {
        self.announcements.lock().unwrap().len()
    }
}

/// RAII guard keeping a conversation marked as having an active foreground
/// voice call. Dropping it (hang-up) decrements the counter; background tasks
/// keep running untouched.
pub struct VoiceCallGuard {
    runtime: Arc<ConversationRuntime>,
}

impl Drop for VoiceCallGuard {
    fn drop(&mut self) {
        self.runtime.active_calls.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Daemon dependencies.
pub struct DaemonDeps {
    pub llm_router: Arc<RwLock<LlmRouter>>,
    pub tool_registry: Arc<ToolRegistry>,
    pub memory_manager: Arc<MemoryManager>,
    pub skill_manager: Arc<SkillManager>,
    pub log_writer: Arc<LogWriter>,
    pub data_dir: String,
    pub default_model: String,
    pub task_store: Option<Arc<BackgroundTaskStore>>,
    /// Explicit background model (`provider:model`); falls back to
    /// `JCWORK_BACKGROUND_MODEL`, then to the DeepSeek models, then to the
    /// default chat model.
    pub background_model: Option<String>,
    /// Custom background executor (defaults to the in-process agent loop, or
    /// an ACP agent when `JCWORK_ACP_COMMAND` is set).
    pub executor: Option<Arc<dyn BackgroundExecutor>>,
}

struct DaemonInner {
    llm_router: Arc<RwLock<LlmRouter>>,
    tool_registry: Arc<ToolRegistry>,
    data_dir: String,
    default_model: String,
    background_model: Option<String>,
    task_store: Option<Arc<BackgroundTaskStore>>,
    executor: Arc<dyn BackgroundExecutor>,
    conversations: DashMap<String, Arc<ConversationRuntime>>,
    tasks: DashMap<String, Arc<BackgroundTask>>,
}

/// Central coordinator handle (cheap to clone — shares one inner state).
#[derive(Clone)]
pub struct Daemon {
    inner: Arc<DaemonInner>,
}

impl Daemon {
    pub fn new(deps: DaemonDeps) -> Self {
        let executor: Arc<dyn BackgroundExecutor> = deps.executor.clone().unwrap_or_else(|| {
            if let Some(acp) = AcpAgentExecutor::from_env() {
                Arc::new(acp)
            } else {
                Arc::new(InProcessAgentExecutor::new(
                    deps.llm_router.clone(),
                    deps.tool_registry.clone(),
                    deps.memory_manager.clone(),
                    deps.skill_manager.clone(),
                    deps.log_writer.clone(),
                ))
            }
        });
        tracing::info!(executor = executor.name(), "Daemon background executor ready");
        let background_model = deps
            .background_model
            .clone()
            .or_else(|| {
                std::env::var("JCWORK_BACKGROUND_MODEL")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            });
        Self {
            inner: Arc::new(DaemonInner {
                llm_router: deps.llm_router,
                tool_registry: deps.tool_registry,
                data_dir: deps.data_dir,
                default_model: deps.default_model,
                background_model,
                task_store: deps.task_store,
                executor,
                conversations: DashMap::new(),
                tasks: DashMap::new(),
            }),
        }
    }

    // ── Conversation runtime / subscriptions ─────────────────────────

    fn runtime(&self, conv: &str) -> Arc<ConversationRuntime> {
        if let Some(rt) = self.inner.conversations.get(conv) {
            return rt.clone();
        }
        self.inner
            .conversations
            .entry(conv.to_string())
            .or_insert_with(|| Arc::new(ConversationRuntime::new(conv)))
            .clone()
    }

    /// Subscribe to task events for a conversation.
    pub fn subscribe(&self, conv: &str) -> broadcast::Receiver<DaemonEvent> {
        self.runtime(conv).subscribe()
    }

    /// Register an active foreground voice call. While active, finished
    /// background tasks are queued for spoken announcements.
    pub fn begin_voice_call(&self, conv: &str) -> VoiceCallGuard {
        let runtime = self.runtime(conv);
        runtime.active_calls.fetch_add(1, Ordering::SeqCst);
        VoiceCallGuard { runtime }
    }

    pub fn has_active_call(&self, conv: &str) -> bool {
        self.inner
            .conversations
            .get(conv)
            .map(|r| r.has_active_call())
            .unwrap_or(false)
    }

    // ── Foreground tool surface ──────────────────────────────────────

    /// Minimal foreground tool schemas: skill-gated `web_search` /
    /// `memory_recall` / `memory_search` from the registry plus the daemon's
    /// task tools.
    pub fn foreground_tool_schemas(
        &self,
        enabled_skill_ids: &HashSet<String>,
    ) -> Vec<ToolDefinition> {
        let all = self.inner.tool_registry.all_schemas();
        let filtered = agent_loop::filter_tools_by_skill(&all, enabled_skill_ids);
        let mut tools: Vec<ToolDefinition> = filtered
            .into_iter()
            .filter(|t| {
                FOREGROUND_TOOL_ALLOWLIST.contains(&t.function.name.as_str())
                    && !TASK_TOOL_NAMES.contains(&t.function.name.as_str())
            })
            .collect();
        tools.push(task_submit_tool());
        tools.push(task_cancel_tool());
        tools.push(task_status_tool());
        tools.sort_by(|a, b| a.function.name.cmp(&b.function.name));
        tools
    }

    pub fn foreground_system_prompt(&self) -> &'static str {
        FOREGROUND_SYSTEM_POLICY
    }

    /// Route one foreground tool call. Only allowlisted tools are accepted;
    /// task tools are handled by the daemon, the rest dispatch through the
    /// shared registry.
    pub async fn dispatch_foreground_tool(
        &self,
        user_id: &str,
        conv: &str,
        model: Option<&str>,
        name: &str,
        arguments: &str,
    ) -> Result<String> {
        if !FOREGROUND_TOOL_ALLOWLIST.contains(&name) {
            return Err(anyhow!("语音前台不允许调用工具 '{}'", name));
        }
        let parsed = || -> Result<serde_json::Value> {
            if arguments.trim().is_empty() {
                Ok(serde_json::json!({}))
            } else {
                serde_json::from_str(arguments)
                    .map_err(|e| anyhow!("{} 参数不是合法 JSON: {}", name, e))
            }
        };
        match name {
            "task_submit" => {
                let v = parsed()?;
                let objective = v["objective"].as_str().unwrap_or("").trim();
                if objective.is_empty() {
                    return Ok(
                        serde_json::json!({"ok": false, "error": "objective 不能为空"})
                            .to_string(),
                    );
                }
                let kind = TaskKind::parse(v["kind"].as_str());
                let context = v["context"].as_str();
                match self
                    .submit_task(user_id, conv, kind, objective, context)
                    .await
                {
                    Ok(snap) => Ok(serde_json::json!({
                        "ok": true,
                        "task_id": snap.id,
                        "status": "queued",
                        "kind": snap.kind,
                        "message": format!(
                            "已提交后台{}，任务编号 {}，完成后会自动通知你。",
                            snap.kind.label(),
                            snap.id
                        ),
                    })
                    .to_string()),
                    Err(e) => Ok(
                        serde_json::json!({"ok": false, "error": e.to_string()}).to_string(),
                    ),
                }
            }
            "task_cancel" => {
                let v = parsed()?;
                let task_id = v["task_id"].as_str().unwrap_or("").trim();
                if task_id.is_empty() {
                    return Ok(
                        serde_json::json!({"ok": false, "error": "task_id 不能为空"})
                            .to_string(),
                    );
                }
                match self.cancel_task(user_id, conv, task_id).await {
                    Ok(snap) => Ok(serde_json::json!({
                        "ok": true,
                        "task_id": snap.id,
                        "status": snap.status,
                    })
                    .to_string()),
                    Err(e) => Ok(
                        serde_json::json!({"ok": false, "error": e.to_string()}).to_string(),
                    ),
                }
            }
            "task_status" => {
                let v = parsed()?;
                let task_id = v["task_id"].as_str().unwrap_or("").trim();
                if !task_id.is_empty() {
                    match self.get_task(user_id, conv, task_id) {
                        Some(snap) => {
                            Ok(serde_json::json!({"ok": true, "task": snap}).to_string())
                        }
                        None => Ok(serde_json::json!({"ok": false, "error": "任务不存在"})
                            .to_string()),
                    }
                } else {
                    let tasks = self.list_tasks(user_id, conv, 10).await;
                    Ok(serde_json::json!({"ok": true, "tasks": tasks}).to_string())
                }
            }
            _ => {
                if !self.inner.tool_registry.has(name) {
                    return Err(anyhow!("工具 '{}' 当前不可用", name));
                }
                let workspace_root = workspace_root_for(&self.inner.data_dir, user_id);
                let _ = tokio::fs::create_dir_all(&workspace_root).await;
                let ctx = ToolContext {
                    user_id: user_id.to_string(),
                    workspace_root,
                    source_root: None,
                    mentioned_public_users: Vec::new(),
                    model: model.map(|s| s.to_string()),
                };
                match self
                    .inner
                    .tool_registry
                    .dispatch_isolated(name, arguments, &ctx)
                    .await
                {
                    Ok(out) => Ok(out),
                    Err(e) => Err(anyhow!("{} 执行失败: {}", name, e)),
                }
            }
        }
    }

    // ── Background execution engine selection ───────────────────────

    /// Resolve the background model: explicit config → `JCWORK_BACKGROUND_MODEL`
    /// → DeepSeek candidates → deployment default model.
    pub fn resolve_background_model(&self,user_id:&str) -> Option<String> {
        let routers = self.inner.llm_router.read().unwrap();
        let router=routers.for_user(user_id);
        if let Some(explicit) = &self.inner.background_model {
            if router.get_provider(explicit).is_ok() {
                return Some(explicit.clone());
            }
            tracing::warn!(model = %explicit, "Configured background model unavailable; trying defaults");
        }
        for candidate in [
            "deepseek:deepseek-v4-flash",
            "deepseek:deepseek-v4.1-flash",
            "deepseek:deepseek-v4-pro",
        ] {
            if router.get_provider(candidate).is_ok() {
                return Some(candidate.to_string());
            }
        }
        if router.get_provider(&self.inner.default_model).is_ok() {
            return Some(self.inner.default_model.clone());
        }
        let fallback = router.default_for(&self.inner.default_model);
        router.get_provider(&fallback).ok().map(|_|fallback)
    }

    // ── Task lifecycle ──────────────────────────────────────────────

    pub async fn submit_task(
        &self,
        user_id: &str,
        conv: &str,
        kind: TaskKind,
        objective: &str,
        context: Option<&str>,
    ) -> Result<TaskSnapshot> {
        let objective = objective.trim();
        if objective.is_empty() {
            return Err(anyhow!("任务目标不能为空"));
        }
        let model = self
            .resolve_background_model(user_id)
            .ok_or_else(|| anyhow!("没有可用的后台执行模型，请检查 LLM 提供商配置"))?;
        let id = format!("bg_{}", uuid::Uuid::new_v4().simple());
        let snapshot = TaskSnapshot {
            id: id.clone(),
            conv_id: conv.to_string(),
            user_id: user_id.to_string(),
            kind,
            objective: objective.to_string(),
            context: context.unwrap_or("").trim().to_string(),
            status: TaskStatus::Queued,
            created_at: now_string(),
            started_at: None,
            finished_at: None,
            result: None,
            result_summary: None,
            error: None,
            announced: false,
            tool_calls: 0,
            progress: None,
        };
        let task = Arc::new(BackgroundTask::new(snapshot.clone()));
        self.inner.tasks.insert(id.clone(), task.clone());
        self.persist(&snapshot).await;
        self.runtime(conv).emit(DaemonEvent::TaskUpdate {
            user_id: user_id.to_string(),
            snapshot: snapshot.clone(),
        });
        tracing::info!(task_id = %id, user_id, conv, kind = kind.as_str(), model = %model,
            "Background task submitted");
        let daemon = self.clone();
        let task_for_spawn = task.clone();
        let join = tokio::spawn(async move {
            daemon.run_background_task(task_for_spawn, model).await;
        });
        task.set_abort_handle(join.abort_handle());
        Ok(snapshot)
    }

    async fn run_background_task(&self, task: Arc<BackgroundTask>, model: String) {
        let snap = task.snapshot();
        let Some(running) = task.mark_running(now_string()) else {
            if let Some(finished) =
                task.finalize(TaskStatus::Cancelled, None, None, None, now_string())
            {
                self.after_finalize(finished);
            }
            return;
        };
        self.persist(&running).await;
        self.runtime(&running.conv_id).emit(DaemonEvent::TaskUpdate {
            user_id: running.user_id.clone(),
            snapshot: running.clone(),
        });

        // Drop guard: if the spawned future is aborted (cancel signal) or
        // panics before finalizing, settle the task instead of leaving it
        // stuck in `running`.
        struct TaskGuard {
            daemon: Daemon,
            task: Arc<BackgroundTask>,
            finished: bool,
        }
        impl Drop for TaskGuard {
            fn drop(&mut self) {
                if self.finished {
                    return;
                }
                let status = if self.task.is_cancel_requested() {
                    TaskStatus::Cancelled
                } else {
                    TaskStatus::Interrupted
                };
                let err = if status == TaskStatus::Interrupted {
                    Some("任务执行被中断".to_string())
                } else {
                    None
                };
                if let Some(snap) = self.task.finalize(status, None, None, err, now_string()) {
                    self.daemon.after_finalize(snap);
                }
            }
        }
        let mut guard = TaskGuard {
            daemon: self.clone(),
            task: task.clone(),
            finished: false,
        };

        let workspace_root = workspace_root_for(&self.inner.data_dir, &snap.user_id);
        let _ = tokio::fs::create_dir_all(&workspace_root).await;
        let req = ExecutionRequest {
            task_id: snap.id.clone(),
            user_id: snap.user_id.clone(),
            conv_id: snap.conv_id.clone(),
            kind: snap.kind,
            objective: snap.objective.clone(),
            context: snap.context.clone(),
            workspace_root,
            model,
        };
        let sink = Arc::new(DaemonSink {
            daemon: self.clone(),
            task: task.clone(),
        });
        // Select against cancellation so a cancel settles the task even if
        // the abort handle has not been installed yet.
        let outcome = tokio::select! {
            res = self.inner.executor.execute(req, sink) => res,
            _ = task.wait_cancelled() => {
                guard.finished = true;
                if let Some(finished) =
                    task.finalize(TaskStatus::Cancelled, None, None, None, now_string())
                {
                    self.after_finalize(finished);
                }
                return;
            }
        };
        guard.finished = true;

        if task.is_cancel_requested() {
            if let Some(finished) =
                task.finalize(TaskStatus::Cancelled, None, None, None, now_string())
            {
                self.after_finalize(finished);
            }
            return;
        }
        match outcome {
            Ok(out) => {
                let summary = if out.summary.trim().is_empty() {
                    summarize_result(&out.result, 160)
                } else {
                    out.summary
                };
                task.update(|s| {
                    s.tool_calls = s.tool_calls.max(out.tool_calls);
                });
                if let Some(finished) = task.finalize(
                    TaskStatus::Succeeded,
                    Some(out.result),
                    Some(summary),
                    None,
                    now_string(),
                ) {
                    self.after_finalize(finished);
                }
            }
            Err(e) => {
                if let Some(finished) = task.finalize(
                    TaskStatus::Failed,
                    None,
                    None,
                    Some(e.to_string()),
                    now_string(),
                ) {
                    self.after_finalize(finished);
                }
            }
        }
    }

    fn after_finalize(&self, snap: TaskSnapshot) {
        self.spawn_persist(snap.clone());
        let runtime = self.runtime(&snap.conv_id);
        runtime.emit(DaemonEvent::TaskUpdate {
            user_id: snap.user_id.clone(),
            snapshot: snap.clone(),
        });
        runtime.emit(DaemonEvent::TaskResult {
            user_id: snap.user_id.clone(),
            snapshot: snap.clone(),
        });
        if runtime.has_active_call() {
            runtime.push_announcement(snap.id.clone());
        }
        tracing::info!(task_id = %snap.id, status = snap.status.as_str(), "Background task finished");
    }

    /// Cancel a task owned by `user_id` in `conv`. Idempotent on terminal
    /// tasks.
    pub async fn cancel_task(
        &self,
        user_id: &str,
        conv: &str,
        task_id: &str,
    ) -> Result<TaskSnapshot> {
        let task = self
            .inner
            .tasks
            .get(task_id)
            .map(|r| r.clone())
            .ok_or_else(|| anyhow!("任务不存在: {}", task_id))?;
        let snap = task.snapshot();
        if snap.user_id != user_id || snap.conv_id != conv {
            return Err(anyhow!("无权操作该任务"));
        }
        if snap.status.is_terminal() {
            return Ok(snap);
        }
        task.request_cancel();
        if let Some(finished) =
            task.finalize(TaskStatus::Cancelled, None, None, None, now_string())
        {
            self.after_finalize(finished.clone());
            return Ok(finished);
        }
        Ok(task.snapshot())
    }

    pub fn get_task(&self, user_id: &str, conv: &str, task_id: &str) -> Option<TaskSnapshot> {
        let task = self.inner.tasks.get(task_id)?;
        let snap = task.snapshot();
        if snap.user_id == user_id && snap.conv_id == conv {
            Some(snap)
        } else {
            None
        }
    }

    /// Recent tasks of a conversation (live memory merged with the durable
    /// store, newest first).
    pub async fn list_tasks(&self, user_id: &str, conv: &str, limit: usize) -> Vec<TaskSnapshot> {
        let mut out: Vec<TaskSnapshot> = self
            .inner
            .tasks
            .iter()
            .filter_map(|entry| {
                let s = entry.value().snapshot();
                if s.user_id == user_id && s.conv_id == conv {
                    Some(s)
                } else {
                    None
                }
            })
            .collect();
        if let Some(store) = &self.inner.task_store {
            if let Ok(rows) = store.list_by_conv(conv, limit as i64).await {
                for row in rows {
                    if row.user_id != user_id || out.iter().any(|s| s.id == row.id) {
                        continue;
                    }
                    out.push(snapshot_from_row(&row));
                }
            }
        }
        out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        out.truncate(limit);
        out
    }

    // ── FIFO announcement queue ─────────────────────────────────────

    /// Pop the oldest unannounced finished task for a conversation and mark
    /// it announced (memory + durable store).
    pub async fn pop_announcement(&self, conv: &str) -> Option<TaskSnapshot> {
        let runtime = self.inner.conversations.get(conv)?.clone();
        loop {
            let id = runtime.pop_announcement()?;
            let Some(task) = self.inner.tasks.get(&id).map(|r| r.clone()) else {
                continue;
            };
            let snap = task.snapshot();
            if !snap.status.is_terminal() || snap.announced {
                continue;
            }
            let updated = task.update(|s| {
                s.announced = true;
            });
            if let Some(store) = self.inner.task_store.clone() {
                if let Err(e) = store.set_announced(&id).await {
                    tracing::warn!(task_id = %id, error = %e, "Failed to persist announced flag");
                }
            }
            return Some(updated);
        }
    }

    pub fn pending_announcements(&self, conv: &str) -> usize {
        self.inner
            .conversations
            .get(conv)
            .map(|r| r.pending_announcements())
            .unwrap_or(0)
    }

    /// Mark in-flight tasks from a previous process as interrupted.
    pub async fn recover_interrupted(&self) -> u64 {
        let Some(store) = &self.inner.task_store else {
            return 0;
        };
        match store.mark_in_flight_interrupted().await {
            Ok(n) => {
                if n > 0 {
                    tracing::info!(count = n, "Marked interrupted background tasks after restart");
                }
                n
            }
            Err(e) => {
                tracing::warn!(error = %e, "Failed to recover interrupted background tasks");
                0
            }
        }
    }

    // ── Persistence helpers ─────────────────────────────────────────

    async fn persist(&self, snap: &TaskSnapshot) {
        let Some(store) = self.inner.task_store.clone() else {
            return;
        };
        let row = row_from_snapshot(snap);
        if let Err(e) = store.upsert(&row).await {
            tracing::warn!(task_id = %snap.id, error = %e, "Failed to persist background task");
        }
    }

    fn spawn_persist(&self, snap: TaskSnapshot) {
        let Some(store) = self.inner.task_store.clone() else {
            return;
        };
        let row = row_from_snapshot(&snap);
        tokio::spawn(async move {
            if let Err(e) = store.upsert(&row).await {
                tracing::warn!(task_id = %row.id, error = %e, "Failed to persist background task");
            }
        });
    }
}

struct DaemonSink {
    daemon: Daemon,
    task: Arc<BackgroundTask>,
}

impl ExecutionSink for DaemonSink {
    fn on_progress(&self, progress: String, tool_calls: usize) {
        if self.task.is_terminal() {
            return;
        }
        let snap = self.task.update(|s| {
            s.progress = Some(progress);
            s.tool_calls = s.tool_calls.max(tool_calls);
        });
        self.daemon.runtime(&snap.conv_id).emit(DaemonEvent::TaskUpdate {
            user_id: snap.user_id.clone(),
            snapshot: snap.clone(),
        });
        self.daemon.spawn_persist(snap);
    }
}

fn now_string() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn row_from_snapshot(s: &TaskSnapshot) -> BackgroundTaskRow {
    BackgroundTaskRow {
        id: s.id.clone(),
        user_id: s.user_id.clone(),
        conv_id: s.conv_id.clone(),
        kind: s.kind.as_str().to_string(),
        objective: s.objective.clone(),
        context: s.context.clone(),
        status: s.status.as_str().to_string(),
        result: s.result.clone().unwrap_or_default(),
        result_summary: s.result_summary.clone().unwrap_or_default(),
        error: s.error.clone().unwrap_or_default(),
        created_at: s.created_at.clone(),
        started_at: s.started_at.clone(),
        finished_at: s.finished_at.clone(),
        announced: s.announced,
        tool_calls: s.tool_calls as i64,
    }
}

fn snapshot_from_row(r: &BackgroundTaskRow) -> TaskSnapshot {
    let opt = |s: &str| if s.is_empty() { None } else { Some(s.to_string()) };
    TaskSnapshot {
        id: r.id.clone(),
        conv_id: r.conv_id.clone(),
        user_id: r.user_id.clone(),
        kind: TaskKind::parse(Some(&r.kind)),
        objective: r.objective.clone(),
        context: r.context.clone(),
        status: TaskStatus::parse(&r.status).unwrap_or(TaskStatus::Interrupted),
        created_at: r.created_at.clone(),
        started_at: r.started_at.clone(),
        finished_at: r.finished_at.clone(),
        result: opt(&r.result),
        result_summary: opt(&r.result_summary),
        error: opt(&r.error),
        announced: r.announced,
        tool_calls: r.tool_calls.max(0) as usize,
        progress: None,
    }
}

fn tool_def(name: &str, description: &str, parameters: serde_json::Value) -> ToolDefinition {
    ToolDefinition {
        r#type: "function".to_string(),
        function: FunctionDefinition {
            name: name.to_string(),
            description: description.to_string(),
            parameters,
        },
    }
}

fn task_submit_tool() -> ToolDefinition {
    tool_def(
        "task_submit",
        "把一个耗时、多步骤、需要大量工具调用的任务提交给后台执行引擎（DeepSeek）。提交后立即返回 task_id；任务在后台独立运行，完成后系统会异步通知并在对话空闲时播报结果。适合：深度调研与报告、长文或代码编写、文件批量处理、数据分析、需要多轮工具调用的复杂任务。简单的当前对话或快速查询不要使用。",
        serde_json::json!({
            "type": "object",
            "properties": {
                "objective": {
                    "type": "string",
                    "description": "给后台执行引擎的完整、独立、可执行的任务目标（包含全部必要背景，后台引擎看不到当前语音对话）"
                },
                "kind": {
                    "type": "string",
                    "enum": ["general", "research", "coding", "cua", "analysis"],
                    "description": "任务类型，默认 general"
                },
                "context": {
                    "type": "string",
                    "description": "可选补充上下文（用户背景、约束、参考资料等）"
                }
            },
            "required": ["objective"]
        }),
    )
}

fn task_cancel_tool() -> ToolDefinition {
    tool_def(
        "task_cancel",
        "取消一个仍在排队或执行中的后台任务。",
        serde_json::json!({
            "type": "object",
            "properties": {
                "task_id": {
                    "type": "string",
                    "description": "要取消的后台任务 ID（task_submit 返回的编号）"
                }
            },
            "required": ["task_id"]
        }),
    )
}

fn task_status_tool() -> ToolDefinition {
    tool_def(
        "task_status",
        "查询后台任务的进度与结果。传入 task_id 查询单个任务；不传则返回当前对话最近的后台任务列表。",
        serde_json::json!({
            "type": "object",
            "properties": {
                "task_id": {
                    "type": "string",
                    "description": "可选：要查询的后台任务 ID"
                }
            }
        }),
    )
}
