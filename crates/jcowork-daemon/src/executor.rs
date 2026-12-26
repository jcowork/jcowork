//! Background execution engines.
//!
//! The daemon talks to executors through [`BackgroundExecutor`]. The default
//! implementation runs the jcowork agent loop in-process on the configured
//! background model (DeepSeek); [`AcpAgentExecutor`] is the pluggable
//! alternative that drives an external ACP-compatible agent over JSON-RPC on
//! stdio (`JCWORK_ACP_COMMAND`).

use anyhow::{Context, Result};
use async_trait::async_trait;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use tokio::io::AsyncBufReadExt;

use jcowork_agent::r#loop as agent_loop;
use jcowork_agent::r#loop::{AgentOutputSink, AgentTurnOptions};
use jcowork_llm::provider::{ChatMessage, ToolDefinition};
use jcowork_llm::LlmRouter;
use jcowork_logs::LogWriter;
use jcowork_memory::MemoryManager;
use jcowork_skills::SkillManager;
use jcowork_tools::base::ToolContext;
use jcowork_tools::registry::ToolRegistry;

use crate::tasks::{summarize_result, TaskKind};

/// Extra system instruction appended for in-process background runs.
pub const BACKGROUND_SYSTEM_POLICY: &str = "\
【后台执行引擎模式】
你正在作为独立的后台任务执行引擎运行，用户此刻不在实时对话中，无法追问你。
请自主规划并完整执行任务目标：充分利用可用工具、多步推理，必要时读写工作区文件。
不要反问用户；信息不足时基于合理假设继续执行，并在最终结果中说明假设。
最终输出一份结构清晰、可直接交付的结果（可使用 Markdown），开头先给出简明结论，再给出必要细节。";

/// One delegated task handed to an executor.
#[derive(Debug, Clone)]
pub struct ExecutionRequest {
    pub task_id: String,
    pub user_id: String,
    pub conv_id: String,
    pub kind: TaskKind,
    pub objective: String,
    pub context: String,
    pub workspace_root: String,
    /// Fully-qualified model string, e.g. `deepseek:deepseek-v4-flash`.
    pub model: String,
}

/// Result of a successful background execution.
#[derive(Debug, Clone)]
pub struct ExecutionOutcome {
    pub result: String,
    pub summary: String,
    pub tool_calls: usize,
}

/// Progress callbacks from an executor back into the daemon.
pub trait ExecutionSink: Send + Sync {
    fn on_progress(&self, progress: String, tool_calls: usize);
}

/// Pluggable background execution backend.
#[async_trait]
pub trait BackgroundExecutor: Send + Sync {
    fn name(&self) -> &str;
    async fn execute(
        &self,
        req: ExecutionRequest,
        sink: Arc<dyn ExecutionSink>,
    ) -> Result<ExecutionOutcome>;
}

// ─── In-process agent executor (DeepSeek via the shared LLM router) ──

pub struct InProcessAgentExecutor {
    llm_router: Arc<RwLock<LlmRouter>>,
    tool_registry: Arc<ToolRegistry>,
    memory_manager: Arc<MemoryManager>,
    skill_manager: Arc<SkillManager>,
    log_writer: Arc<LogWriter>,
}

impl InProcessAgentExecutor {
    pub fn new(
        llm_router: Arc<RwLock<LlmRouter>>,
        tool_registry: Arc<ToolRegistry>,
        memory_manager: Arc<MemoryManager>,
        skill_manager: Arc<SkillManager>,
        log_writer: Arc<LogWriter>,
    ) -> Self {
        Self {
            llm_router,
            tool_registry,
            memory_manager,
            skill_manager,
            log_writer,
        }
    }
}

struct ProgressSink {
    sink: Arc<dyn ExecutionSink>,
    tool_calls: usize,
}

impl AgentOutputSink for ProgressSink {
    fn on_text_delta<'a>(
        &'a mut self,
        _text: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }

    fn on_tool_call_start<'a>(
        &'a mut self,
        name: &'a str,
        _call_id: &'a str,
        _arguments: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        self.tool_calls += 1;
        let progress = format!("正在调用工具 {}", name);
        let count = self.tool_calls;
        let sink = self.sink.clone();
        Box::pin(async move {
            sink.on_progress(progress, count);
        })
    }

    fn on_tool_call_end<'a>(
        &'a mut self,
        name: &'a str,
        _result: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        let progress = format!("工具 {} 已完成", name);
        let count = self.tool_calls;
        let sink = self.sink.clone();
        Box::pin(async move {
            sink.on_progress(progress, count);
        })
    }

    fn on_done<'a>(
        &'a mut self,
        _usage: Option<(i32, i32, i32)>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }

    fn on_error<'a>(
        &'a mut self,
        _message: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }

    fn on_status<'a>(
        &'a mut self,
        message: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        let progress = message.to_string();
        let count = self.tool_calls;
        let sink = self.sink.clone();
        Box::pin(async move {
            sink.on_progress(progress, count);
        })
    }
}

#[async_trait]
impl BackgroundExecutor for InProcessAgentExecutor {
    fn name(&self) -> &str {
        "in-process"
    }

    async fn execute(
        &self,
        req: ExecutionRequest,
        sink: Arc<dyn ExecutionSink>,
    ) -> Result<ExecutionOutcome> {
        let provider = {
            let router = self.llm_router.read().unwrap();
            router.for_user(&req.user_id).get_provider(&req.model)?
        };

        let custom_identity =
            agent_loop::load_agent_identity(&self.memory_manager, &req.user_id).await;
        let (skill_prompt, enabled_skill_ids) =
            agent_loop::build_skill_prompt(&self.memory_manager, &self.skill_manager, &req.user_id)
                .await;
        let base_prompt =
            agent_loop::build_system_prompt_with_identity(custom_identity.as_deref(), &skill_prompt);
        let system_prompt = format!("{}\n\n{}", base_prompt, BACKGROUND_SYSTEM_POLICY);

        // Background agents get every skill-gated tool except public-account
        // tools (they need @mentions the background task does not have).
        let mut tools: Vec<ToolDefinition> =
            agent_loop::filter_tools_by_skill(&self.tool_registry.all_schemas(), &enabled_skill_ids);
        tools.retain(|t| {
            !matches!(
                t.function.name.as_str(),
                "public_doc_search" | "public_doc_content"
            )
        });

        let mut user_prompt = format!(
            "【后台任务】\n任务 ID：{}\n任务类型：{}（{}）\n任务目标：\n{}",
            req.task_id,
            req.kind.label(),
            req.kind.as_str(),
            req.objective.trim()
        );
        if !req.context.trim().is_empty() {
            user_prompt.push_str(&format!("\n\n补充上下文：\n{}", req.context.trim()));
        }

        let mut history = vec![
            ChatMessage {
                role: "system".to_string(),
                content: system_prompt,
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                images: None,
            },
            ChatMessage {
                role: "user".to_string(),
                content: user_prompt,
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                images: None,
            },
        ];

        let tool_ctx = ToolContext {
            user_id: req.user_id.clone(),
            workspace_root: req.workspace_root.clone(),
            source_root: None,
            mentioned_public_users: Vec::new(),
            model: Some(req.model.clone()),
        };

        let mut progress = ProgressSink {
            sink: sink.clone(),
            tool_calls: 0,
        };

        sink.on_progress("后台任务开始执行".to_string(), 0);
        let result = agent_loop::run_turn(AgentTurnOptions {
            history: &mut history,
            tools: &tools,
            provider,
            tool_registry: self.tool_registry.clone(),
            tool_ctx: &tool_ctx,
            pre_context: None,
            max_turns: 60,
            llm_timeout_secs: 120,
            stream_timeout_secs: 180,
            tool_timeout_secs: 120,
            output: &mut progress,
            user_id: &req.user_id,
            model: &req.model,
            log_writer: Some(self.log_writer.clone()),
        })
        .await;

        let text = result.response.trim().to_string();
        if text.is_empty() {
            if !result.completed {
                anyhow::bail!("后台任务用完 {} 轮仍未生成最终结果", result.turns_used);
            }
            anyhow::bail!("后台任务未生成最终结果");
        }
        let summary = summarize_result(&text, 160);
        Ok(ExecutionOutcome {
            result: text,
            summary,
            tool_calls: progress.tool_calls.max(result.turns_used.saturating_sub(1)),
        })
    }
}

// ─── ACP-compatible external agent executor (JSON-RPC over stdio) ─────

/// Drives an external ACP-compatible agent process over newline-delimited
/// JSON-RPC on stdio:
///
/// 1. `initialize`           → `{ "protocolVersion": 1, ... }`
/// 2. `tasks/run`            → result `{ result|text, summary?, tool_calls? }`
/// 3. notifications `tasks/progress` `{ progress, tool_calls? }`
///
/// Configured through `JCWORK_ACP_COMMAND` (+ optional `JCWORK_ACP_ARGS`).
pub struct AcpAgentExecutor {
    command: String,
    args: Vec<String>,
}

impl AcpAgentExecutor {
    pub fn new(command: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            command: command.into(),
            args,
        }
    }

    pub fn from_env() -> Option<Self> {
        let command = std::env::var("JCWORK_ACP_COMMAND").ok()?;
        if command.trim().is_empty() {
            return None;
        }
        let args = std::env::var("JCWORK_ACP_ARGS")
            .map(|raw| raw.split_whitespace().map(|s| s.to_string()).collect())
            .unwrap_or_default();
        Some(Self::new(command.trim(), args))
    }
}

async fn write_acp_line(
    stdin: &mut tokio::process::ChildStdin,
    value: &serde_json::Value,
) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut line = serde_json::to_string(value)?;
    line.push('\n');
    stdin.write_all(line.as_bytes()).await?;
    stdin.flush().await?;
    Ok(())
}

async fn read_acp_response(
    lines: &mut tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>,
    id: u64,
    sink: &Arc<dyn ExecutionSink>,
) -> Result<serde_json::Value> {
    while let Some(line) = lines.next_line().await? {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let v: serde_json::Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if v.get("id").and_then(|x| x.as_u64()) == Some(id)
            && (v.get("result").is_some() || v.get("error").is_some())
        {
            return Ok(v);
        }
        if v.get("method").and_then(|m| m.as_str()) == Some("tasks/progress") {
            let params = &v["params"];
            let progress = params["progress"].as_str().unwrap_or("").to_string();
            let tool_calls = params["tool_calls"].as_u64().unwrap_or(0) as usize;
            sink.on_progress(progress, tool_calls);
        }
    }
    anyhow::bail!("ACP agent 在响应前关闭了 stdout")
}

#[async_trait]
impl BackgroundExecutor for AcpAgentExecutor {
    fn name(&self) -> &str {
        "acp"
    }

    async fn execute(
        &self,
        req: ExecutionRequest,
        sink: Arc<dyn ExecutionSink>,
    ) -> Result<ExecutionOutcome> {
        use tokio::io::BufReader;
        use tokio::process::Command;

        let mut child = Command::new(&self.command)
            .args(&self.args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("启动 ACP agent '{}' 失败", self.command))?;
        let mut stdin = child.stdin.take().context("ACP stdin 不可用")?;
        let stdout = child.stdout.take().context("ACP stdout 不可用")?;
        let mut lines = BufReader::new(stdout).lines();

        let init = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientInfo": {
                    "name": "jcowork-daemon",
                    "version": env!("CARGO_PKG_VERSION"),
                }
            }
        });
        write_acp_line(&mut stdin, &init).await?;
        let init_resp = read_acp_response(&mut lines, 1, &sink).await?;
        if let Some(err) = init_resp.get("error") {
            anyhow::bail!("ACP initialize 失败: {}", err);
        }

        let run = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tasks/run",
            "params": {
                "taskId": req.task_id,
                "userId": req.user_id,
                "convId": req.conv_id,
                "kind": req.kind.as_str(),
                "objective": req.objective,
                "context": req.context,
                "workspaceRoot": req.workspace_root,
                "model": req.model,
            }
        });
        write_acp_line(&mut stdin, &run).await?;
        let resp = read_acp_response(&mut lines, 2, &sink).await?;
        if let Some(err) = resp.get("error") {
            anyhow::bail!("ACP 任务失败: {}", err);
        }
        let result = resp.get("result").cloned().unwrap_or(serde_json::Value::Null);
        let text = result
            .get("result")
            .and_then(|v| v.as_str())
            .or_else(|| result.get("text").and_then(|v| v.as_str()))
            .unwrap_or("")
            .trim()
            .to_string();
        if text.is_empty() {
            anyhow::bail!("ACP agent 返回了空结果");
        }
        let summary = result
            .get("summary")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| summarize_result(&text, 160));
        let tool_calls = result
            .get("tool_calls")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;
        drop(stdin);
        let _ = child.kill().await;
        Ok(ExecutionOutcome {
            result: text,
            summary,
            tool_calls,
        })
    }
}

/// Resolve the workspace directory for a user.
pub fn workspace_root_for(data_dir: &str, user_id: &str) -> String {
    PathBuf::from(data_dir)
        .join(user_id)
        .join("workspace")
        .to_string_lossy()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use jcowork_llm::provider::MockLlmProvider;
    use std::sync::Mutex;

    struct RecSink(Mutex<Vec<(String, usize)>>);
    impl ExecutionSink for RecSink {
        fn on_progress(&self, progress: String, tool_calls: usize) {
            self.0.lock().unwrap().push((progress, tool_calls));
        }
    }

    fn test_req(model: &str) -> ExecutionRequest {
        ExecutionRequest {
            task_id: "bg_test".into(),
            user_id: "u1".into(),
            conv_id: "c1".into(),
            kind: TaskKind::General,
            objective: "测试目标".into(),
            context: String::new(),
            workspace_root: "/tmp".into(),
            model: model.into(),
        }
    }

    #[tokio::test]
    async fn in_process_executor_runs_agent_loop_with_mock_provider() {
        let temp = std::env::temp_dir().join(format!("jcowork-daemon-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&temp).unwrap();
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect(&format!("sqlite:{}?mode=rwc", temp.join("test.db").display()))
            .await
            .unwrap();
        jcowork_storage::migration::run_migrations(&pool).await.unwrap();
        let memory_manager = Arc::new(MemoryManager::new());
        let skill_manager = Arc::new(SkillManager::new(pool.clone()));
        let router = Arc::new(RwLock::new(LlmRouter::from_mock(Arc::new(
            MockLlmProvider::new(),
        ))));
        let exec = InProcessAgentExecutor::new(
            router,
            Arc::new(ToolRegistry::new()),
            memory_manager,
            skill_manager,
            Arc::new(LogWriter::new_disabled()),
        );
        let sink = Arc::new(RecSink(Mutex::new(Vec::new())));
        let outcome = exec
            .execute(test_req("mock:test-model"), sink.clone())
            .await
            .unwrap();
        assert!(outcome.result.contains("Mock response"));
        assert!(!outcome.summary.is_empty());
        let progress = sink.0.lock().unwrap();
        assert!(progress.iter().any(|(p, _)| p.contains("开始执行")));
        let _ = std::fs::remove_dir_all(&temp);
    }

    #[tokio::test]
    async fn acp_executor_speaks_jsonrpc_over_stdio() {
        let script = r#"IFS= read -r first
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"ok":true}}'
IFS= read -r second
printf '%s\n' '{"jsonrpc":"2.0","method":"tasks/progress","params":{"progress":"working","tool_calls":1}}'
printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"result":"acp done","summary":"acp summary","tool_calls":2}}'
"#;
        let exec = AcpAgentExecutor::new("/bin/sh", vec!["-c".into(), script.into()]);
        let sink = Arc::new(RecSink(Mutex::new(Vec::new())));
        let outcome = exec
            .execute(test_req("deepseek:deepseek-v4-flash"), sink.clone())
            .await
            .unwrap();
        assert_eq!(outcome.result, "acp done");
        assert_eq!(outcome.summary, "acp summary");
        assert_eq!(outcome.tool_calls, 2);
        let progress = sink.0.lock().unwrap();
        assert_eq!(progress[0].0, "working");
    }
}
