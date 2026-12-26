use super::*;
use crate::executor::{BackgroundExecutor, ExecutionOutcome, ExecutionRequest, ExecutionSink};
use async_trait::async_trait;
use jcowork_llm::provider::MockLlmProvider;
use jcowork_llm::LlmRouter;
use jcowork_logs::LogWriter;
use jcowork_memory::MemoryManager;
use jcowork_skills::SkillManager;
use jcowork_storage::{BackgroundTaskRow, BackgroundTaskStore};
use jcowork_tools::base::{Tool, ToolContext};
use jcowork_tools::registry::ToolRegistry;
use std::collections::HashSet;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::broadcast;

struct DelayExecutor {
    delay_ms: u64,
}

#[async_trait]
impl BackgroundExecutor for DelayExecutor {
    fn name(&self) -> &str {
        "delay-test"
    }

    async fn execute(
        &self,
        req: ExecutionRequest,
        sink: Arc<dyn ExecutionSink>,
    ) -> anyhow::Result<ExecutionOutcome> {
        tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
        sink.on_progress("处理中".to_string(), 1);
        Ok(ExecutionOutcome {
            result: format!("完成: {}", req.objective),
            summary: format!("摘要: {}", req.objective),
            tool_calls: 1,
        })
    }
}

struct BlockingExecutor;

#[async_trait]
impl BackgroundExecutor for BlockingExecutor {
    fn name(&self) -> &str {
        "blocking-test"
    }

    async fn execute(
        &self,
        _req: ExecutionRequest,
        _sink: Arc<dyn ExecutionSink>,
    ) -> anyhow::Result<ExecutionOutcome> {
        std::future::pending::<()>().await;
        unreachable!()
    }
}

struct NamedTool(&'static str);

#[async_trait]
impl Tool for NamedTool {
    fn name(&self) -> &str {
        self.0
    }
    fn description(&self) -> &str {
        "dummy"
    }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type": "object"})
    }
    async fn execute(&self, args: &str, _ctx: &ToolContext) -> anyhow::Result<String> {
        Ok(format!("ran:{}", args))
    }
}

async fn make_daemon_with(
    executor: Arc<dyn BackgroundExecutor>,
    store: Option<Arc<BackgroundTaskStore>>,
    registry: ToolRegistry,
) -> Daemon {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let skill_manager = Arc::new(SkillManager::new(pool));
    let data_dir = std::env::temp_dir().join(format!(
        "jcowork-daemon-test-{}",
        uuid::Uuid::new_v4()
    ));
    Daemon::new(DaemonDeps {
        llm_router: Arc::new(RwLock::new(LlmRouter::from_mock(Arc::new(
            MockLlmProvider::new(),
        )))),
        tool_registry: Arc::new(registry),
        memory_manager: Arc::new(MemoryManager::new()),
        skill_manager,
        log_writer: Arc::new(LogWriter::new_disabled()),
        data_dir: data_dir.to_string_lossy().to_string(),
        default_model: "mock:test-model".to_string(),
        task_store: store,
        background_model: None,
        executor: Some(executor),
    })
}

async fn make_daemon(executor: Arc<dyn BackgroundExecutor>) -> Daemon {
    make_daemon_with(executor, None, ToolRegistry::new()).await
}

async fn wait_status(
    rx: &mut broadcast::Receiver<DaemonEvent>,
    id: &str,
    status: TaskStatus,
) -> TaskSnapshot {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!remaining.is_zero(), "timed out waiting for {} in {}", id, status.as_str());
        match tokio::time::timeout(remaining.min(Duration::from_millis(200)), rx.recv()).await {
            Ok(Ok(ev)) if ev.snapshot().id == id && ev.snapshot().status == status => {
                return ev.snapshot().clone();
            }
            Ok(Ok(_)) | Ok(Err(broadcast::error::RecvError::Lagged(_))) | Err(_) => continue,
            Ok(Err(broadcast::error::RecvError::Closed)) => panic!("daemon event channel closed"),
        }
    }
}

async fn wait_result(rx: &mut broadcast::Receiver<DaemonEvent>, id: &str) -> TaskSnapshot {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!remaining.is_zero(), "timed out waiting for result of {}", id);
        match tokio::time::timeout(remaining.min(Duration::from_millis(200)), rx.recv()).await {
            Ok(Ok(DaemonEvent::TaskResult { snapshot, .. })) if snapshot.id == id => {
                return snapshot;
            }
            Ok(Ok(_)) | Ok(Err(broadcast::error::RecvError::Lagged(_))) | Err(_) => continue,
            Ok(Err(broadcast::error::RecvError::Closed)) => panic!("daemon event channel closed"),
        }
    }
}

#[tokio::test]
async fn submit_task_completes_with_events() {
    let daemon = make_daemon(Arc::new(DelayExecutor { delay_ms: 20 })).await;
    let mut rx = daemon.subscribe("conv-1");
    let snap = daemon
        .submit_task("u1", "conv-1", TaskKind::Research, "调研 X", Some("背景"))
        .await
        .unwrap();
    assert_eq!(snap.status, TaskStatus::Queued);
    assert!(snap.id.starts_with("bg_"));
    let result = wait_result(&mut rx, &snap.id).await;
    assert_eq!(result.status, TaskStatus::Succeeded);
    assert!(result.result.unwrap().contains("调研 X"));
    assert!(result.result_summary.unwrap().contains("调研 X"));
    assert_eq!(result.tool_calls, 1);
}

#[tokio::test]
async fn announcements_are_fifo_and_require_active_call() {
    let daemon = make_daemon(Arc::new(DelayExecutor { delay_ms: 5 })).await;
    let mut rx = daemon.subscribe("conv-2");

    // No active call: task finishes but is not queued for announcement.
    let s1 = daemon
        .submit_task("u1", "conv-2", TaskKind::General, "任务一", None)
        .await
        .unwrap();
    wait_result(&mut rx, &s1.id).await;
    assert_eq!(daemon.pending_announcements("conv-2"), 0);
    assert!(daemon.pop_announcement("conv-2").await.is_none());

    // Active call: results enter the FIFO queue in completion order.
    let guard = daemon.begin_voice_call("conv-2");
    assert!(daemon.has_active_call("conv-2"));
    let a = daemon
        .submit_task("u1", "conv-2", TaskKind::Research, "任务A", None)
        .await
        .unwrap();
    wait_result(&mut rx, &a.id).await;
    let b = daemon
        .submit_task("u1", "conv-2", TaskKind::General, "任务B", None)
        .await
        .unwrap();
    wait_result(&mut rx, &b.id).await;
    assert_eq!(daemon.pending_announcements("conv-2"), 2);

    let first = daemon.pop_announcement("conv-2").await.unwrap();
    let second = daemon.pop_announcement("conv-2").await.unwrap();
    assert_eq!(first.id, a.id);
    assert_eq!(second.id, b.id);
    assert!(first.announced && second.announced);
    assert!(daemon.pop_announcement("conv-2").await.is_none());

    drop(guard);
    assert!(!daemon.has_active_call("conv-2"));
}

#[tokio::test]
async fn cancel_task_settles_running_task() {
    let daemon = make_daemon(Arc::new(BlockingExecutor)).await;
    let mut rx = daemon.subscribe("conv-3");
    let snap = daemon
        .submit_task("u1", "conv-3", TaskKind::Coding, "长任务", None)
        .await
        .unwrap();
    wait_status(&mut rx, &snap.id, TaskStatus::Running).await;

    // Wrong user/conv cannot cancel.
    assert!(daemon.cancel_task("u2", "conv-3", &snap.id).await.is_err());
    assert!(daemon.cancel_task("u1", "other-conv", &snap.id).await.is_err());

    let cancelled = daemon.cancel_task("u1", "conv-3", &snap.id).await.unwrap();
    assert_eq!(cancelled.status, TaskStatus::Cancelled);
    let result = wait_result(&mut rx, &snap.id).await;
    assert_eq!(result.status, TaskStatus::Cancelled);

    // Idempotent on terminal tasks.
    let again = daemon.cancel_task("u1", "conv-3", &snap.id).await.unwrap();
    assert_eq!(again.status, TaskStatus::Cancelled);
}

#[tokio::test]
async fn foreground_tool_whitelist_and_task_tools() {
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(NamedTool("shell")));
    registry.register(Arc::new(NamedTool("web_search")));
    registry.register(Arc::new(NamedTool("memory_recall")));
    let daemon = make_daemon_with(Arc::new(BlockingExecutor), None, registry).await;

    let enabled: HashSet<String> = ["builtin:web_search", "builtin:code_engineer"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let names: Vec<String> = daemon
        .foreground_tool_schemas(&enabled)
        .into_iter()
        .map(|t| t.function.name)
        .collect();
    assert_eq!(
        names,
        vec![
            "memory_recall".to_string(),
            "task_cancel".to_string(),
            "task_status".to_string(),
            "task_submit".to_string(),
            "web_search".to_string(),
        ]
    );

    // Heavy tools are rejected even though registered.
    let err = daemon
        .dispatch_foreground_tool("u1", "conv-4", None, "shell", "{}")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("不允许"));

    // Lightweight tools dispatch through the registry.
    let out = daemon
        .dispatch_foreground_tool("u1", "conv-4", None, "web_search", r#"{"q":"rust"}"#)
        .await
        .unwrap();
    assert_eq!(out, r#"ran:{"q":"rust"}"#);

    // task_submit / task_status / task_cancel roundtrip.
    let submitted = daemon
        .dispatch_foreground_tool(
            "u1",
            "conv-4",
            None,
            "task_submit",
            r#"{"objective":"写一份报告","kind":"research"}"#,
        )
        .await
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(&submitted).unwrap();
    assert_eq!(v["ok"], true);
    let task_id = v["task_id"].as_str().unwrap().to_string();

    let status = daemon
        .dispatch_foreground_tool(
            "u1",
            "conv-4",
            None,
            "task_status",
            &serde_json::json!({"task_id": task_id}).to_string(),
        )
        .await
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(&status).unwrap();
    assert_eq!(v["ok"], true);
    assert_eq!(v["task"]["objective"], "写一份报告");

    let cancel = daemon
        .dispatch_foreground_tool(
            "u1",
            "conv-4",
            None,
            "task_cancel",
            &serde_json::json!({"task_id": task_id}).to_string(),
        )
        .await
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(&cancel).unwrap();
    assert_eq!(v["ok"], true);
    assert_eq!(v["status"], "cancelled");

    // Empty objective is rejected as a tool error payload.
    let bad = daemon
        .dispatch_foreground_tool("u1", "conv-4", None, "task_submit", r#"{"objective":"  "}"#)
        .await
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(&bad).unwrap();
    assert_eq!(v["ok"], false);
}

#[tokio::test]
async fn foreground_interrupt_does_not_cancel_background_tasks() {
    let daemon = make_daemon(Arc::new(BlockingExecutor)).await;
    let mut rx = daemon.subscribe("conv-iso");
    let call = daemon.begin_voice_call("conv-iso");
    let snap = daemon
        .submit_task("u1", "conv-iso", TaskKind::General, "后台长任务", None)
        .await
        .unwrap();
    wait_status(&mut rx, &snap.id, TaskStatus::Running).await;

    // Foreground hangup/barge-in drops the call guard only; the background
    // task keeps running and is not cancelled.
    drop(call);
    assert!(!daemon.has_active_call("conv-iso"));
    let still = daemon.get_task("u1", "conv-iso", &snap.id).unwrap();
    assert_eq!(still.status, TaskStatus::Running);

    // A later call can cancel it explicitly; cancellation is announced while
    // that call is active.
    let call2 = daemon.begin_voice_call("conv-iso");
    let cancelled = daemon.cancel_task("u1", "conv-iso", &snap.id).await.unwrap();
    assert_eq!(cancelled.status, TaskStatus::Cancelled);
    let result = wait_result(&mut rx, &snap.id).await;
    assert_eq!(result.status, TaskStatus::Cancelled);
    assert_eq!(daemon.pending_announcements("conv-iso"), 1);
    drop(call2);
}

#[tokio::test]
async fn foreground_policy_and_model_resolution() {
    let daemon = make_daemon(Arc::new(DelayExecutor { delay_ms: 1 })).await;
    let prompt = daemon.foreground_system_prompt();
    assert!(prompt.contains("task_submit"));
    assert!(prompt.contains("task_cancel"));
    assert!(prompt.contains("task_status"));
    assert!(prompt.contains("web_search"));
    assert_eq!(
        daemon.resolve_background_model("u1").as_deref(),
        Some("mock:test-model")
    );
    let texts = serde_json::to_string(&daemon.foreground_tool_schemas(&HashSet::new())).unwrap();
    assert!(texts.contains("task_submit"));
}

#[tokio::test]
async fn task_persisted_and_announced_flag_saved() {
    let dir = std::env::temp_dir().join(format!(
        "jcowork-daemon-db-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&format!("sqlite:{}?mode=rwc", dir.join("test.db").display()))
        .await
        .unwrap();
    jcowork_storage::migration::run_migrations(&pool).await.unwrap();
    let store = Arc::new(BackgroundTaskStore::new(pool.clone()));
    let daemon =
        make_daemon_with(Arc::new(DelayExecutor { delay_ms: 5 }), Some(store.clone()), ToolRegistry::new())
            .await;
    let _call = daemon.begin_voice_call("conv-db");
    let mut rx = daemon.subscribe("conv-db");
    let snap = daemon
        .submit_task("u1", "conv-db", TaskKind::General, "写报告", None)
        .await
        .unwrap();
    wait_result(&mut rx, &snap.id).await;

    let mut rows = Vec::new();
    for _ in 0..100 {
        rows = store.list_by_conv("conv-db", 10).await.unwrap();
        if rows.iter().any(|r| r.id == snap.id && r.status == "succeeded") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(rows
        .iter()
        .any(|r| r.id == snap.id && r.status == "succeeded" && r.result.contains("写报告")));

    // DB-only history is merged into list_tasks.
    let listed = daemon.list_tasks("u1", "conv-db", 10).await;
    assert!(listed.iter().any(|t| t.id == snap.id));

    let popped = daemon.pop_announcement("conv-db").await.unwrap();
    assert!(popped.announced);
    assert!(store
        .list_by_conv("conv-db", 10)
        .await
        .unwrap()
        .iter()
        .any(|r| r.id == snap.id && r.announced));

    // Startup recovery marks stale running rows interrupted.
    let stale = BackgroundTaskRow {
        id: "bg_stale".into(),
        user_id: "u1".into(),
        conv_id: "conv-db".into(),
        kind: "general".into(),
        objective: "旧任务".into(),
        context: String::new(),
        status: "running".into(),
        result: String::new(),
        result_summary: String::new(),
        error: String::new(),
        created_at: "2026-01-01T00:00:00.000Z".into(),
        started_at: None,
        finished_at: None,
        announced: false,
        tool_calls: 0,
    };
    store.upsert(&stale).await.unwrap();
    let n = daemon.recover_interrupted().await;
    assert!(n >= 1);
    let recovered = store
        .list_by_conv("conv-db", 10)
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.id == "bg_stale")
        .unwrap();
    assert_eq!(recovered.status, "interrupted");
    assert!(!recovered.error.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}
