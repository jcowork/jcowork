//! Agent Loop - core orchestrator for LLM calls, tool dispatch, and streaming.
//!
//! This module provides two levels of agent loop abstraction:
//!
//! 1. **`AgentLoop` struct** — a stateful, session-based agent loop (legacy, kept for
//!    backward compatibility). Manages its own message history and context engine.
//!
//! 2. **`run_turn()` function** — a stateless, transport-agnostic agent turn that
//!    accepts conversation history and an output sink. This is the **production**
//!    implementation used by both the WebSocket handler and the Feishu handler.
//!    It includes timeout protection, structured logging, skill-gated tool filtering,
//!    document context injection, and reminder/cron context — all features that were
//!    previously duplicated across ws.rs and feishu.rs.

use anyhow::Result;
use futures::StreamExt;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::mpsc;

use jcowork_cron::{CronJob, Reminder};
use jcowork_llm::provider::{
    ChatMessage, FunctionCall, LlmProvider, StreamChunk, ToolCall, ToolDefinition, Usage,
};
use jcowork_logs::{build_llm_input, build_llm_output, LogEntry, LogWriter, ToolCallEntry};
use jcowork_memory::MemoryManager;
use jcowork_skills::{builtin_skills, SkillManager};
use jcowork_tools::base::ToolContext;
use jcowork_tools::registry::ToolRegistry;

use crate::context::{Compressor, ContextEngine};
use crate::prompt::PromptBuilder;

// ─── Legacy types (kept for backward compatibility) ───────────────────

/// Message sent from WebSocket to AgentLoop.
#[derive(Debug, Clone)]
pub struct UserMessage {
    pub session_id: String,
    pub content: String,
}

/// Message sent from AgentLoop back to the client.
#[derive(Debug, Clone)]
pub enum AgentOutput {
    TextDelta(String),
    ToolCallStart { name: String, call_id: String },
    ToolCallEnd { name: String, result: String },
    Done { usage: Usage },
    Error(String),
}

/// Configuration for an agent instance.
#[derive(Debug, Clone)]
pub struct AgentConfig {
    pub user_id: String,
    pub workspace_root: String,
    pub model: String,
    pub max_turns: usize,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            user_id: String::new(),
            workspace_root: String::new(),
            model: "openai:gpt-4o".to_string(),
            max_turns: 20,
        }
    }
}

/// The core agent loop (legacy stateful API).
///
/// Prefer [`run_turn`] for new code — it is the production implementation used
/// by both the WebSocket and Feishu handlers.
pub struct AgentLoop {
    config: AgentConfig,
    messages: Vec<ChatMessage>,
    tool_registry: Arc<ToolRegistry>,
    memory_manager: Arc<MemoryManager>,
    skill_manager: Arc<SkillManager>,
    llm_provider: Arc<dyn LlmProvider>,
    context_engine: Box<dyn ContextEngine>,
}

impl AgentLoop {
    pub fn new(
        config: AgentConfig,
        tool_registry: Arc<ToolRegistry>,
        memory_manager: Arc<MemoryManager>,
        skill_manager: Arc<SkillManager>,
        llm_provider: Arc<dyn LlmProvider>,
    ) -> Self {
        let context_engine = Box::new(Compressor::new(llm_provider.context_length()));
        Self {
            config,
            messages: Vec::new(),
            tool_registry,
            memory_manager,
            skill_manager,
            llm_provider,
            context_engine,
        }
    }

    pub async fn run(
        &mut self,
        user_message: &str,
        output_tx: mpsc::Sender<AgentOutput>,
    ) -> Result<()> {
        let memory_context = self
            .memory_manager
            .build_system_prompt(&self.config.user_id)
            .await;
        let skill_index = self
            .skill_manager
            .build_skill_index(&self.config.user_id)
            .await;
        let system_prompt = PromptBuilder::new()
            .memory_context(memory_context)
            .skill_index(skill_index)
            .build();

        if self.messages.is_empty() {
            self.messages.push(ChatMessage {
                role: "system".to_string(),
                content: system_prompt,
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                images: None,
            });
        } else {
            self.messages[0].content = system_prompt;
        }

        self.messages.push(ChatMessage {
            role: "user".to_string(),
            content: user_message.to_string(),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            images: None,
        });

        let mut turns = 0;
        loop {
            turns += 1;
            if turns > self.config.max_turns {
                let _ = output_tx
                    .send(AgentOutput::Error("Max turns reached".to_string()))
                    .await;
                break;
            }

            if self
                .context_engine
                .should_compress(self.estimate_tokens())
            {
                self.messages = self
                    .context_engine
                    .compress(self.messages.clone(), self.estimate_tokens())
                    .await?;
            }

            let tools = self.tool_registry.all_schemas();
            let stream_result = self.llm_provider.chat_stream(&self.messages, &tools).await;
            let mut stream = match stream_result {
                Ok(s) => s,
                Err(e) => {
                    let _ = output_tx
                        .send(AgentOutput::Error(format!("LLM error: {}", e)))
                        .await;
                    break;
                }
            };

            let mut assistant_content = String::new();
            let mut reasoning_content = String::new();
            let mut tool_calls: Vec<ToolCall> = Vec::new();
            let mut current_tool_args: HashMap<String, (String, String, String)> = HashMap::new();

            while let Some(chunk) = stream.next().await {
                match chunk {
                    Ok(StreamChunk::Delta(text)) => {
                        assistant_content.push_str(&text);
                        let _ = output_tx.send(AgentOutput::TextDelta(text)).await;
                    }
                    Ok(StreamChunk::ReasoningDelta(reasoning)) => {
                        reasoning_content.push_str(&reasoning);
                    }
                    Ok(StreamChunk::ToolCallDelta(call_id, func_name, args_delta)) => {
                        let entry = current_tool_args.entry(call_id.clone()).or_insert_with(
                            || (call_id.clone(), func_name.clone(), String::new()),
                        );
                        entry.2.push_str(&args_delta);
                        let _ = output_tx
                            .send(AgentOutput::ToolCallStart {
                                name: func_name.clone(),
                                call_id: call_id.clone(),
                            })
                            .await;
                    }
                    Ok(StreamChunk::Done(usage)) => {
                        self.context_engine.update_from_response(&usage);
                        let _ = output_tx.send(AgentOutput::Done { usage }).await;
                    }
                    Err(e) => {
                        let _ = output_tx
                            .send(AgentOutput::Error(format!("Stream error: {}", e)))
                            .await;
                        break;
                    }
                }
            }

            for (_, (call_id, func_name, arguments)) in current_tool_args {
                tool_calls.push(ToolCall {
                    id: call_id,
                    r#type: "function".to_string(),
                    function: FunctionCall {
                        name: func_name,
                        arguments,
                    },
                });
            }

            self.messages.push(ChatMessage {
                role: "assistant".to_string(),
                content: assistant_content,
                tool_calls: if tool_calls.is_empty() {
                    None
                } else {
                    Some(tool_calls.clone())
                },
                tool_call_id: None,
                reasoning_content: if reasoning_content.is_empty() {
                    None
                } else {
                    Some(reasoning_content)
                },
                images: None,
            });

            if tool_calls.is_empty() {
                break;
            }

            let tool_ctx = ToolContext {
                user_id: self.config.user_id.clone(),
                workspace_root: self.config.workspace_root.clone(),
                source_root: None,
                mentioned_public_users: Vec::new(),
                model: Some(self.config.model.clone()),
            };
            for tc in &tool_calls {
                let result = self
                    .tool_registry
                    .dispatch_isolated(&tc.function.name, &tc.function.arguments, &tool_ctx)
                    .await;
                let result_str = match result {
                    Ok(r) => r,
                    Err(e) => format!("Error: {}", e),
                };
                let _ = output_tx
                    .send(AgentOutput::ToolCallEnd {
                        name: tc.function.name.clone(),
                        result: result_str.clone(),
                    })
                    .await;
                self.messages.push(ChatMessage {
                    role: "tool".to_string(),
                    content: result_str,
                    tool_calls: None,
                    tool_call_id: Some(tc.id.clone()),
                    reasoning_content: None,
                    images: None,
                });
            }
        }

        Ok(())
    }

    fn estimate_tokens(&self) -> i32 {
        let total_chars: usize = self.messages.iter().map(|m| m.content.len()).sum();
        (total_chars / 4) as i32
    }

    pub fn reset(&mut self) {
        self.messages.clear();
    }

    pub fn messages(&self) -> &[ChatMessage] {
        &self.messages
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Production agent turn — transport-agnostic, used by ws.rs & feishu.rs
// ═══════════════════════════════════════════════════════════════════════

/// Transport-agnostic output sink for agent events.
///
/// Implement this trait to bridge the agent loop to any transport
/// (WebSocket, HTTP, Feishu API, etc.).
pub trait AgentOutputSink {
    /// Stream a text delta from the LLM response.
    fn on_text_delta<'a>(&'a mut self, text: &'a str) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>>;

    /// A tool call is starting (after stream completes, with full arguments).
    fn on_tool_call_start<'a>(&'a mut self, name: &'a str, call_id: &'a str, arguments: &'a str) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>>;

    /// A tool call has completed with its result.
    fn on_tool_call_end<'a>(&'a mut self, name: &'a str, result: &'a str) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>>;

    /// The agent turn is done (no more tool calls).
    fn on_done<'a>(&'a mut self, usage: Option<(i32, i32, i32)>) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>>;

    /// An error occurred.
    fn on_error<'a>(&'a mut self, message: &'a str) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>>;

    /// A status update (e.g., "🤖 正在调用 ...", "🔧 正在执行工具: ...").
    fn on_status<'a>(&'a mut self, _message: &'a str) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }
}

/// Options for a single agent turn.
pub struct AgentTurnOptions<'a> {
    /// Mutable conversation history (system prompt at index 0).
    pub history: &'a mut Vec<ChatMessage>,
    /// Pre-filtered tool schemas (caller applies skill gating).
    pub tools: &'a [ToolDefinition],
    /// LLM provider to use.
    pub provider: Arc<dyn LlmProvider>,
    /// Tool registry for dispatching tool calls.
    pub tool_registry: Arc<ToolRegistry>,
    /// Tool execution context (user_id, workspace_root).
    pub tool_ctx: &'a ToolContext,
    /// Optional pre-context message injected after system prompt (e.g., reminders).
    pub pre_context: Option<&'a ChatMessage>,
    /// Maximum LLM turns before giving up.
    pub max_turns: usize,
    /// Timeout for the initial LLM call (seconds).
    pub llm_timeout_secs: u64,
    /// Timeout for each stream chunk (seconds).
    pub stream_timeout_secs: u64,
    /// Timeout for each tool call (seconds).
    pub tool_timeout_secs: u64,
    /// Output sink for streaming events to the client.
    pub output: &'a mut (dyn AgentOutputSink + Send),
    // ── Logging ──
    pub user_id: &'a str,
    pub model: &'a str,
    pub log_writer: Option<Arc<LogWriter>>,
}

/// Result of a single agent turn.
pub struct AgentTurnResult {
    /// The final text response from the LLM.
    pub response: String,
    /// Token usage from the final LLM call.
    pub usage: Option<(i32, i32, i32)>,
    /// Number of LLM turns used.
    pub turns_used: usize,
    /// Whether the turn completed normally (true) or hit max_turns (false).
    pub completed: bool,
}

/// Run a single agent turn: LLM call → tool dispatch → repeat until done.
///
/// This is the **production** agent loop implementation. It handles:
/// - LLM streaming with timeout protection
/// - Tool call parsing and dispatch with timeout
/// - Conversation history management
/// - Structured logging (LLM requests + tool calls)
/// - Pre-context injection (reminders, cron jobs)
///
/// The transport layer (WebSocket, Feishu, etc.) implements [`AgentOutputSink`]
/// to receive streaming events and forward them to the client.
pub async fn run_turn(opts: AgentTurnOptions<'_>) -> AgentTurnResult {
    let max_turns = opts.max_turns;
    let mut turns_used = 0;
    let mut final_response = String::new();
    let mut final_usage: Option<(i32, i32, i32)> = None;
    let mut completed = false;

    for turn in 0..max_turns {
        turns_used = turn + 1;

        // Keep the prompt inside a char budget: long sessions accumulate
        // tool outputs and answers, and every extra prompt token is paid
        // again on each round (prefill latency + cost). Oldest rounds are
        // dropped first, never the system prompt or the current question.
        trim_history_to_budget(opts.history, HISTORY_CHAR_BUDGET);

        // The last round is reserved for a tools-off summary: the LLM is
        // called without tool schemas so it must answer with text from
        // whatever was gathered, instead of the turn cutting off mid
        // tool-use with no conclusion for the user.
        let is_forced_final = turns_used == max_turns;

        // Build effective history: inject pre-context (reminders/cron) after system prompt
        let mut effective_history = match opts.pre_context {
            Some(ctx) if opts.history.len() >= 1 => {
                let mut h = opts.history.clone();
                h.insert(1, ctx.clone());
                h
            }
            _ => opts.history.clone(),
        };
        // Transient hint for the forced final round (not persisted to history).
        if is_forced_final {
            effective_history.push(ChatMessage {
                role: "user".to_string(),
                content: "[Context] The tool-call budget for this turn is exhausted. \
                          Based on the information already gathered above, write your final \
                          answer now. No further tool calls are possible. If some data could \
                          not be obtained, state clearly what is missing."
                    .to_string(),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                images: None,
            });
        }

        let llm_start = std::time::Instant::now();
        let provider_name = opts.provider.name().to_string();

        // Log LLM input
        let llm_input = build_llm_input(
            &effective_history
                .iter()
                .map(|m| (m.role.as_str(), m.content.as_str()))
                .collect::<Vec<_>>(),
        );

        // Send status for first turn, forced final round, or tool-follow-up
        if is_forced_final {
            opts.output
                .on_status("📝 已用完全部工具调用轮次，正在基于已获取的信息生成最终回答…")
                .await;
        } else if turn == 0 {
            opts.output
                .on_status(&format!("🤖 正在调用 {} ...", provider_name)).await;
        } else {
            opts.output.on_status(&format!(
                "🔄 工具调用完成，继续思考 (第{}轮)...",
                turn + 1
            )).await;
        }

        // Call LLM with timeout. The forced final round is offered no tools,
        // so the model cannot request further tool calls.
        let call_tools: &[ToolDefinition] = if is_forced_final { &[] } else { opts.tools };
        let stream_result = tokio::time::timeout(
            std::time::Duration::from_secs(opts.llm_timeout_secs),
            opts.provider.chat_stream(&effective_history, call_tools),
        )
        .await;

        let mut stream = match stream_result {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => {
                opts.output
                    .on_error(&format!("LLM error: {}", e)).await;
                break;
            }
            Err(_) => {
                let elapsed = llm_start.elapsed().as_secs_f64();
                opts.output.on_error(&format!(
                    "LLM request timed out after {:.1}s. \
                     The attached document(s) may be too large for the model's context window. \
                     Try asking a more specific question or using a smaller document.",
                    elapsed
                )).await;
                break;
            }
        };

        // Process stream chunks. Text deltas are coalesced into ~40ms
        // batches (or 240 chars) before hitting the sink: one WS frame and
        // one UI render per batch instead of per token, which cuts frame
        // count and markdown re-parses by an order of magnitude without
        // perceptible streaming delay.
        let mut assistant_content = String::new();
        let mut reasoning_content = String::new();
        let mut current_tool_args: HashMap<String, (String, String, String)> = HashMap::new();
        // Usage of this single LLM call (for the per-request log) and of the
        // last call that actually reported tokens (for the turn result).
        let mut turn_usage: Option<(i32, i32, i32)> = None;
        let mut had_error = false;
        let mut pending_text = String::new();
        let mut flush_tick = tokio::time::interval(std::time::Duration::from_millis(40));
        flush_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            let chunk = tokio::select! {
                next = tokio::time::timeout(
                    std::time::Duration::from_secs(opts.stream_timeout_secs),
                    stream.next(),
                ) => match next {
                    Ok(Some(c)) => c,
                    Ok(None) => break,
                    Err(_) => {
                        opts.output
                            .on_error("LLM stream timed out. The response was too large or the connection was lost.").await;
                        had_error = true;
                        break;
                    }
                },
                _ = flush_tick.tick(), if !pending_text.is_empty() => {
                    opts.output.on_text_delta(&pending_text).await;
                    pending_text.clear();
                    continue;
                }
            };
            match chunk {
                Ok(StreamChunk::Delta(delta)) => {
                    assistant_content.push_str(&delta);
                    pending_text.push_str(&delta);
                    if pending_text.len() >= 240 {
                        opts.output.on_text_delta(&pending_text).await;
                        pending_text.clear();
                    }
                }
                Ok(StreamChunk::ReasoningDelta(reasoning)) => {
                    reasoning_content.push_str(&reasoning);
                }
                Ok(StreamChunk::ToolCallDelta(call_id, name, args_delta)) => {
                    let entry = current_tool_args
                        .entry(call_id.clone())
                        .or_insert_with(|| (call_id.clone(), String::new(), String::new()));
                    if !name.trim().is_empty() {
                        entry.1 = name.clone();
                    }
                    entry.2.push_str(&args_delta);
                }
                Ok(StreamChunk::Done(usage)) => {
                    // A zero-usage Done is only a terminator (e.g. the [DONE]
                    // fallback); it must not clobber a reported value.
                    if usage.has_tokens() {
                        let reported =
                            (usage.prompt_tokens, usage.completion_tokens, usage.total_tokens);
                        turn_usage = Some(reported);
                        final_usage = Some(reported);
                    }
                }
                Err(e) => {
                    opts.output
                        .on_error(&format!("Stream error: {}", e)).await;
                    had_error = true;
                    break;
                }
            }
        }

        // Flush any coalesced tail before tool events / done so ordering
        // stays text-then-tools-then-done.
        if !pending_text.is_empty() {
            opts.output.on_text_delta(&pending_text).await;
            pending_text.clear();
        }

        if had_error {
            if !assistant_content.is_empty() {
                final_response = assistant_content;
            }
            break;
        }

        // Build tool calls from accumulated deltas
        let tool_calls: Vec<ToolCall> = current_tool_args
            .into_iter()
            .map(|(_, (call_id, func_name, arguments))| ToolCall {
                id: call_id,
                r#type: "function".to_string(),
                function: FunctionCall {
                    name: func_name,
                    arguments,
                },
            })
            .collect();

        // Send tool_call_start events (with full arguments, after stream ends)
        for tc in &tool_calls {
            opts.output
                .on_tool_call_start(&tc.function.name, &tc.id, &tc.function.arguments).await;
        }

        // Log LLM request/response
        let llm_duration_ms = llm_start.elapsed().as_millis() as u64;
        let tool_names: Vec<String> =
            tool_calls.iter().map(|tc| tc.function.name.clone()).collect();
        if let Some(ref lw) = opts.log_writer {
            let log_entry = LogEntry::LlmRequest {
                timestamp: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                user_id: opts.user_id.to_string(),
                provider: provider_name,
                model: opts.model.to_string(),
                duration_ms: llm_duration_ms,
                input: llm_input,
                output: build_llm_output(
                    &assistant_content,
                    tool_calls.len(),
                    tool_names,
                    turn_usage,
                ),
            };
            let lw = lw.clone();
            tokio::spawn(async move { lw.write(&log_entry).await });
        }

        // Add assistant message to history
        opts.history.push(ChatMessage {
            role: "assistant".to_string(),
            content: assistant_content.clone(),
            tool_calls: if tool_calls.is_empty() {
                None
            } else {
                Some(tool_calls.clone())
            },
            tool_call_id: None,
            reasoning_content: if reasoning_content.is_empty() {
                None
            } else {
                Some(reasoning_content)
            },
            images: None,
        });

        // If no tool calls, this is the final turn
        if tool_calls.is_empty() {
            final_response = assistant_content;
            opts.output.on_done(final_usage).await;
            completed = true;
            break;
        }

        // Forced final round: no tool schemas were offered, so any tool call
        // deltas are hallucinated — never dispatch them. Finish with the text
        // we have (leave completed=false when the model produced none, so the
        // transport can surface its fallback notice).
        if is_forced_final {
            if let Some(last) = opts.history.last_mut() {
                // Drop dangling tool_calls: without matching tool results they
                // would corrupt later provider requests.
                last.tool_calls = None;
            }
            final_response = assistant_content;
            completed = !final_response.is_empty();
            if completed {
                opts.output.on_done(final_usage).await;
            }
            break;
        }

        // Dispatch tool calls
        opts.output.on_status(&format!(
            "🔧 正在执行工具: {}",
            tool_calls
                .iter()
                .map(|tc| tc.function.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )).await;

        let mut tool_results = Vec::new();
        // Validate calls first (history order preserved), then dispatch the
        // valid ones concurrently: independent tools in one round no longer
        // pay each other's latency end-to-end.
        let mut dispatchable: Vec<&ToolCall> = Vec::new();
        for tc in &tool_calls {
            // Skip empty-name tool calls (ghost calls from some LLMs)
            if tc.function.name.trim().is_empty() {
                tracing::warn!(
                    call_id = %tc.id,
                    arguments = %tc.function.arguments,
                    "Skipping tool call with empty name"
                );
                opts.history.push(ChatMessage {
                    role: "tool".to_string(),
                    content: "Error: tool call had empty name, skipped".to_string(),
                    tool_calls: None,
                    tool_call_id: Some(tc.id.clone()),
                    reasoning_content: None,
                    images: None,
                });
                continue;
            }

            // Skip empty-argument tool calls
            if tc.function.arguments.trim().is_empty() {
                tracing::debug!(
                    tool = %tc.function.name,
                    call_id = %tc.id,
                    "Skipping tool call with empty arguments"
                );
                opts.history.push(ChatMessage {
                    role: "tool".to_string(),
                    content: "Error: tool call had empty arguments, skipped".to_string(),
                    tool_calls: None,
                    tool_call_id: Some(tc.id.clone()),
                    reasoning_content: None,
                    images: None,
                });
                continue;
            }

            dispatchable.push(tc);
        }

        let registry = opts.tool_registry.clone();
        let tool_ctx = opts.tool_ctx;
        let tool_timeout_secs = opts.tool_timeout_secs;
        let executed = futures::future::join_all(dispatchable.iter().map(|tc| {
            let registry = registry.clone();
            let name = tc.function.name.clone();
            let arguments = tc.function.arguments.clone();
            async move {
                let tool_start = std::time::Instant::now();
                let dispatch_result = tokio::time::timeout(
                    std::time::Duration::from_secs(tool_timeout_secs),
                    registry.dispatch_isolated(&name, &arguments, tool_ctx),
                )
                .await;
                let result = match dispatch_result {
                    Ok(r) => r,
                    Err(_) => {
                        tracing::warn!(
                            tool = %name,
                            "Tool call timed out after {}s",
                            tool_timeout_secs
                        );
                        Err(anyhow::anyhow!("Tool call timed out"))
                    }
                };
                (result, tool_start.elapsed().as_millis() as u64)
            }
        }))
        .await;

        for (tc, (result, tool_duration_ms)) in dispatchable.iter().zip(executed) {
            // Several tools report failures as an `Ok` payload ("web_search:
            // timed out after 60s"), so the text is classified instead of
            // trusting the `Result` variant — otherwise usage analysis only
            // sees the tools that happen to return `Err`.
            let outcome = match &result {
                Ok(r) => jcowork_tools::outcome::classify_output(&tc.function.name, r),
                Err(e) => jcowork_tools::outcome::classify_error(&e.to_string()),
            };
            let result_str = match result {
                Ok(r) => r,
                Err(e) => format!("Error: {}", e),
            };

            opts.output
                .on_tool_call_end(&tc.function.name, &result_str).await;

            // Log tool call
            if let Some(ref lw) = opts.log_writer {
                let mut entry = ToolCallEntry::new(opts.user_id, &tc.function.name);
                if let Some(kind) = outcome.error_kind {
                    entry = entry.with_failure(kind);
                }
                let tool_log = entry.into_log_entry_with(
                    &tc.function.arguments,
                    &result_str,
                    tool_duration_ms,
                );
                let lw = lw.clone();
                tokio::spawn(async move { lw.write(&tool_log).await });
            }

            // Add tool result to history, capped: full pages and search dumps
            // would otherwise be re-sent as prompt on every later round.
            opts.history.push(ChatMessage {
                role: "tool".to_string(),
                content: cap_history_text(&result_str, TOOL_HISTORY_CAP),
                tool_calls: None,
                tool_call_id: Some(tc.id.clone()),
                reasoning_content: None,
                images: None,
            });

            tool_results.push((
                tc.function.name.clone(),
                tc.function.arguments.clone(),
                result_str,
                tool_duration_ms,
            ));
        }
        // Loop continues — LLM will see tool results and respond
    }

    AgentTurnResult {
        response: final_response,
        usage: final_usage,
        turns_used,
        completed,
    }
}

// ─── Shared helper functions ──────────────────────────────────────────

/// Char cap for a single tool result stored in conversation history. The
/// full result still reaches the UI and the tool log; only the re-sent
/// prompt copy is capped.
const TOOL_HISTORY_CAP: usize = 6000;
/// Byte budget for the whole prompt history (≈48k CJK chars / ≈33k tokens).
/// Bounds worst-case prefill latency on long sessions; `len()` is bytes, so
/// CJK-heavy conversations reach it sooner than ASCII ones.
const HISTORY_CHAR_BUDGET: usize = 144_000;

/// Truncate a tool result for history storage on a char boundary, keeping a
/// footer that tells the model how much was elided.
fn cap_history_text(text: &str, max_chars: usize) -> String {
    if text.len() <= max_chars {
        return text.to_string();
    }
    let mut end = max_chars;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n\n[... output truncated for context budget, {} chars total ...]",
        &text[..end],
        text.len()
    )
}

/// Drop oldest rounds until the history fits the char budget. The system
/// prompt (index 0) and the newest message are never dropped, and assistant
/// tool-call messages are removed together with their tool results so no
/// orphan tool message ever reaches a provider.
fn trim_history_to_budget(history: &mut Vec<ChatMessage>, budget_chars: usize) {
    let mut total: usize = history.iter().map(|m| m.content.len()).sum::<usize>();
    if total <= budget_chars || history.len() <= 2 {
        return;
    }
    // Always drain at index 1: after each drain the next-oldest round
    // shifts into that slot, so the cursor never advances.
    let i = 1;
    while total > budget_chars && i + 1 < history.len() {
        let mut j = i + 1;
        if history[i].role == "assistant" && history[i].tool_calls.is_some() {
            while j < history.len() && history[j].role == "tool" {
                j += 1;
            }
        }
        if j >= history.len() {
            break;
        }
        total -= history[i..j].iter().map(|m| m.content.len()).sum::<usize>();
        history.drain(i..j);
    }
}

/// Filter tool schemas by enabled skills.
///
/// Some tools are gated behind skills — they are only available when at
/// least one of the corresponding skills is enabled by the user. This
/// function returns only the tools that the user is allowed to use.
pub fn filter_tools_by_skill(
    all_schemas: &[ToolDefinition],
    enabled_skill_ids: &HashSet<String>,
) -> Vec<ToolDefinition> {
    all_schemas
        .iter()
        .filter(|t| {
            let skills_required: &[&str] = match t.function.name.as_str() {
                "web_search" => &["builtin:web_search"],
                "excel_db" => &["builtin:excel_data"],
                // The Feishu skill owns the bot connection and the official
                // CLI; without it the CLI tool would have no credentials.
                "lark_cli" => &["builtin:feishu"],
                // Sandboxed workspace tools are shared by document authoring
                // and 3D-print modeling (which writes and runs model scripts).
                "file_read"
                | "file_write"
                | "file_list"
                | "file_delete"
                | "file_move"
                | "file_copy"
                | "file_search"
                | "dir_create"
                | "dir_list"
                | "file_info"
                | "shell" => &["builtin:code_engineer", "builtin:print_3d"],
                _ => &[],
            };
            skills_required.is_empty()
                || skills_required
                    .iter()
                    .any(|id| enabled_skill_ids.contains(*id))
        })
        .cloned()
        .collect()
}

/// Inject document content into the system prompt (history[0]).
///
/// Called when the user attaches reference documents to a chat message.
/// The document content is appended to the system prompt with instructions
/// for the LLM to use it as reference.
pub fn inject_documents_to_system_prompt(
    history: &mut Vec<ChatMessage>,
    docs: &[(String, Option<String>, String)],
) {
    if docs.is_empty() || history.is_empty() {
        return;
    }

    let doc_count = docs.len();
    let doc_names: Vec<&str> = docs.iter().map(|(name, _, _)| name.as_str()).collect();

    let mut parts = Vec::new();
    for (name, path, content) in docs {
        if !content.is_empty() {
            let max_len = 15000;
            let content = if content.len() > max_len {
                let mut end = max_len;
                while end > 0 && !content.is_char_boundary(end) {
                    end -= 1;
                }
                format!(
                    "{}\n\n[... content truncated, {} chars total ...]",
                    &content[..end],
                    content.len()
                )
            } else {
                content.clone()
            };
            let path_info = path.as_deref().unwrap_or("");
            parts.push(format!(
                "=== {} (path: {}) ===\n{}\n=== END ===",
                name, path_info, content
            ));
        }
    }

    if !parts.is_empty() {
        let doc_block = format!(
            "\n\n## ATTACHED REFERENCE DOCUMENTS\n\
             The user has attached {} document(s) to this conversation: {}\n\
             Relevant sections have been retrieved using semantic search.\n\n\
             ⚠️ CRITICAL RULES — YOU MUST FOLLOW THESE:\n\
             1. Use the document content below to answer questions.\n\
             2. If the relevant sections don't contain the answer, say so.\n\
             3. You can use doc_retrieve tool for more specific searches.\n\
             4. Do NOT call pdf_parse, file_read to access these files - content is already provided.\n\n\
             {}\n",
            doc_count,
            doc_names.join(", "),
            parts.join("\n\n")
        );
        history[0].content = format!("{}{}", history[0].content, doc_block);
    }
}

/// Inject converted image HTML into the system prompt (history[0]).
///
/// Called when the user has uploaded images that were pre-converted to HTML
/// by a vision model (image_to_html skill). The HTML is appended to the
/// system prompt as the ground truth of the image content, so all follow-up
/// Q&A about the images is answered from it.
pub fn inject_image_html_context(history: &mut Vec<ChatMessage>, images: &[(String, String)]) {
    if images.is_empty() || history.is_empty() {
        return;
    }

    let image_names: Vec<&str> = images.iter().map(|(name, _)| name.as_str()).collect();

    let mut parts = Vec::new();
    for (name, html) in images {
        if !html.is_empty() {
            parts.push(format!("=== 图片: {} ===\n{}\n=== END ===", name, html));
        }
    }

    if !parts.is_empty() {
        let block = format!(
            "\n\n## 图片HTML上下文 (CONVERTED IMAGE CONTEXT)\n\
             用户在本次会话中上传了 {} 张图片: {}\n\
             每张图片已由多模态模型转换为高保真 HTML，内容如下。\n\n\
             ⚠️ 规则：\n\
             1. 下面的 HTML 是对应图片内容的权威还原（ground truth），回答关于图片的问题必须以它为依据。\n\
             2. 用户要求查看 HTML 时，输出完整的 HTML 代码块，不要省略。\n\
             3. 用户要求修改时，在该 HTML 基础上修改并输出完整的新 HTML。\n\n\
             {}\n",
            images.len(),
            image_names.join(", "),
            parts.join("\n\n")
        );
        history[0].content = format!("{}{}", history[0].content, block);
    }
}

/// Build the prompt sent to the vision model to convert an image to HTML.
pub fn build_image_to_html_prompt() -> String {
    "你是一个图片转 HTML 的专家。请把这张图片转换为一个高保真的、自包含的 HTML 文件，目标是尽量 100% 还原图片的视觉效果。\n\
     要求：\n\
     1. 使用语义化 HTML5 + 内联 CSS，单文件自包含，不引用任何外部资源（图片、字体、JS、CSS）。\n\
     2. 布局用 flex/grid/absolute 精确复现各元素的位置与大小；框图的矩形、圆角、边框、底色用 div+CSS 实现。\n\
     3. 箭头、连线、曲线用内联 SVG 绘制，保持方向与连接关系正确。\n\
     4. 图片上的所有文字逐字保留，不要意译或增删；字号、加粗、颜色尽量接近原图。\n\
     5. 严禁新增图片中不存在的文字：若 logo、图标只有图形而无文字，就只用 CSS/SVG 画出图形，不要臆造品牌名、标签或说明文字。\n\
     6. 文字的对齐方式（左对齐/居中/右对齐）和在页面中的位置必须与原图一致，不要自行改为居中或重新排版。\n\
     7. 颜色用取自原图的近似十六进制色值，字体用系统近似字体；背景为渐变时，渐变方向与两端颜色要贴近原图的色相与饱和度，不要统一换成深色底。\n\
     8. 无法精确还原的照片类区域，用带内容描述文字的占位块表示。\n\
     只输出一个完整的 HTML 代码块（以 <!DOCTYPE html> 开头），不要输出其他解释文字。"
        .to_string()
}

/// Strip markdown code fences that vision models often wrap HTML in.
///
/// Handles ```` ```html ```` / ```` ``` ```` openers and a trailing ```` ``` ````;
/// input without fences is returned trimmed and unchanged.
pub fn strip_html_fences(raw: &str) -> String {
    let mut html = raw.trim().to_string();
    if html.starts_with("```") {
        match html.find('\n') {
            Some(nl) => html = html[nl + 1..].trim().to_string(),
            // Single-line fenced value, e.g. "```html" only
            None => html = html.trim_start_matches('`').trim_start_matches("html").trim().to_string(),
        }
    }
    if html.ends_with("```") {
        html = html[..html.len() - 3].trim().to_string();
    }
    html
}

/// Build Excel analysis guidance to append to the system prompt.
pub fn build_excel_analysis_guidance(
    user_content: &str,
    has_excel_docs: bool,
) -> Option<String> {
    let mentions_excel = user_content.contains("xlsx")
        || user_content.contains("xls")
        || user_content.contains("Excel")
        || user_content.contains("表格")
        || user_content.contains("工作表")
        || user_content.contains("query");

    if !mentions_excel && !has_excel_docs {
        return None;
    }

    Some(
        "\n\nExcel analysis guidance:\n\
         - If the user asks about an uploaded Excel file, prefer using excel_db first. \
         Start with action=\"list\" to find the imported database, then inspect schema if needed, \
         then run focused SELECT queries.\n\
         - Do not call file_list, file_search, or doc_list unless excel_db clearly shows the \
         workbook/database is missing or you need to locate the source file after excel_db fails.\n\
         - Avoid repeated exploratory tool loops. Once you have enough rows or aggregates to answer, \
         stop calling tools and provide a concise conclusion.\n\
         - For questions like '大家都在问什么' or query analysis, summarize recurring intents/themes, \
         representative examples, and notable frequencies/patterns from the data instead of only \
         dumping raw rows."
            .to_string(),
    )
}

/// Load the user's custom agent identity from memory.
pub async fn load_agent_identity(
    memory_manager: &MemoryManager,
    user_id: &str,
) -> Option<String> {
    match memory_manager.recall_all(user_id).await {
        Ok(entries) => entries
            .into_iter()
            .find(|e| e.category == "agent_identity")
            .map(|e| e.content),
        Err(_) => None,
    }
}

/// Build the skill prompt block from enabled skills.
///
/// Loads enabled skill IDs from memory, then fetches content from
/// builtin or user skills. Returns (prompt_string, set_of_enabled_skill_ids).
pub async fn build_skill_prompt(
    memory_manager: &MemoryManager,
    skill_manager: &SkillManager,
    user_id: &str,
) -> (String, HashSet<String>) {
    let enabled_ids: HashSet<String> = match memory_manager.recall_all(user_id).await {
        Ok(entries) => entries
            .into_iter()
            .filter(|e| e.category == "skill_enabled")
            .map(|e| e.content)
            .collect(),
        Err(_) => return (String::new(), HashSet::new()),
    };

    if enabled_ids.is_empty() {
        return (String::new(), enabled_ids);
    }

    let mut blocks: Vec<String> = Vec::new();

    for s in builtin_skills() {
        if enabled_ids.contains(s.id) {
            blocks.push(s.content.to_string());
        }
    }

    if let Ok(user_skills) = skill_manager.list(user_id).await {
        for s in user_skills {
            if !enabled_ids.contains(&s.id) {
                continue;
            }
            // Third-party skills keep their instructions in a workspace file
            // and are far too large to inject wholesale. Give the agent a
            // compact index plus on-demand reading instructions instead.
            if let Some(source_path) = &s.source_path {
                let desc = s.description.as_deref().unwrap_or("");
                let size_kb = s.content.len() / 1024;
                blocks.push(format!(
                    "## Skill: {} (third-party)\n\n{}\n\n\
                     The full instructions for this skill are NOT included here. \
                     They live in the workspace file `{}` (~{} KB). \
                     Before using this skill, locate the relevant section with \
                     `file_search` (search section markers, endpoint names or key terms), \
                     then read it in slices with `file_read` using `offset`/`limit` \
                     (the footer of a truncated read tells you the next offset). \
                     Never try to read the whole file at once.",
                    s.name, desc, source_path, size_kb
                ));
            } else {
                blocks.push(s.content);
            }
        }
    }

    if blocks.is_empty() {
        return (String::new(), enabled_ids);
    }

    (
        format!(
            "\n\n---\n\n## Active Skills\n\n{}",
            blocks.join("\n\n---\n\n")
        ),
        enabled_ids,
    )
}

/// Build a system context message with active reminders and cron jobs.
/// Returns None if there are no active reminders or cron jobs.
pub fn build_reminder_context_msg(
    reminders: &[Reminder],
    cron_jobs: &[CronJob],
) -> Option<ChatMessage> {
    if reminders.is_empty() && cron_jobs.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    if !reminders.is_empty() {
        let lines: Vec<String> = reminders
            .iter()
            .map(|r| {
                format!("- [id: {}] \"{}\" (triggers at: {})", r.id, r.message, r.fire_at)
            })
            .collect();
        parts.push(format!("User's active reminders:\n{}", lines.join("\n")));
    }
    if !cron_jobs.is_empty() {
        let lines: Vec<String> = cron_jobs
            .iter()
            .map(|cj| format!("- [id: {}] \"{}\" (Schedule: {})", cj.id, cj.prompt, cj.schedule))
            .collect();
        parts.push(format!("User's active cron jobs:\n{}", lines.join("\n")));
    }
    Some(ChatMessage {
        role: "user".to_string(),
        content: format!("[Context] {}", parts.join("\n\n")),
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
        images: None,
    })
}

/// Extract which public accounts are @mentioned in a message.
///
/// `public_users` is the list of public accounts as `(user_id, username)`
/// pairs. Matching is a plain substring test for `@{username}`. Usernames are
/// checked longest-first and each matched span is consumed, so a username
/// that is a prefix of another (e.g. `alice` vs `alice2`) cannot shadow the
/// longer match. Returns the mentioned `(user_id, username)` pairs, deduped.
pub fn extract_public_mentions(
    text: &str,
    public_users: &[(String, String)],
) -> Vec<(String, String)> {
    let mut sorted: Vec<&(String, String)> = public_users.iter().collect();
    sorted.sort_by(|a, b| b.1.chars().count().cmp(&a.1.chars().count()));

    let mut remaining = text.to_string();
    let mut mentions: Vec<(String, String)> = Vec::new();
    for (user_id, username) in sorted {
        let token = format!("@{}", username);
        if remaining.contains(&token) {
            // Consume the matched occurrences so shorter usernames that are
            // prefixes of this one cannot match the same text again.
            remaining = remaining.replace(&token, "");
            if !mentions.iter().any(|(id, _)| id == user_id) {
                mentions.push((user_id.clone(), username.clone()));
            }
        }
    }
    mentions
}

/// Build a context message listing the public accounts mentioned in this
/// conversation, and how the model may access their public documents.
/// Returns None when no public account was mentioned.
pub fn build_public_mention_context_msg(mentions: &[(String, String)]) -> Option<ChatMessage> {
    if mentions.is_empty() {
        return None;
    }

    let names: Vec<String> = mentions.iter().map(|(_, n)| format!("@{}", n)).collect();
    let username_args: Vec<String> = mentions
        .iter()
        .map(|(_, n)| format!("username=\"{}\"", n))
        .collect();

    Some(ChatMessage {
        role: "user".to_string(),
        content: format!(
            "[Context] The user mentioned the following public account(s) in this conversation: {}.\n\
             Only their PUBLIC documents can be accessed, via the public_doc_search and public_doc_content tools (pass {}).\n\
             Rules: private documents of mentioned accounts are NOT accessible; documents of accounts not listed here are NOT accessible; do not call these tools when the user's request is unrelated to a mentioned account's documents.",
            names.join(", "),
            username_args.join(" or ")
        ),
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
        images: None,
    })
}

/// Merge two optional `[Context]` messages into one by concatenating their
/// contents, so mention and reminder context can share a single
/// `pre_context` slot of [`run_turn`].
pub fn merge_context_msgs(
    a: Option<ChatMessage>,
    b: Option<ChatMessage>,
) -> Option<ChatMessage> {
    match (a, b) {
        (Some(mut a), Some(b)) => {
            a.content = format!("{}\n\n{}", a.content, b.content);
            Some(a)
        }
        (Some(a), None) => Some(a),
        (None, b) => b,
    }
}

/// Build the system prompt with custom identity and skill prompt.
///
/// This is the canonical system prompt builder used by all transports.
/// It includes the agent identity, tool descriptions, current time, and
/// active skills.
pub fn build_system_prompt_with_identity(
    custom_identity: Option<&str>,
    skill_prompt: &str,
) -> String {
    let now = chrono::Local::now();
    let current_time = now.format("%Y年%m月%d日 %H时%M分%S秒 (%:z)").to_string();

    let identity = match custom_identity {
        Some(id) if !id.trim().is_empty() => id.to_string(),
        _ => "You are Jcowork Agent, an intelligent AI assistant.".to_string(),
    };

    format!(
r#"{identity}

**IMPORTANT: Current date and time: {current_time}**
When searching for latest news or events, ALWAYS use the current year ({current_year}) in your search queries. Do NOT use outdated years.

You have the following tools available:

**reminder_add** — Set a one-time reminder. Use this when the user asks to set an alarm, reminder, or notification at a specific time.
  Parameters: fire_at (北京时间，ISO 8601 格式，如 "2026-05-15T11:41:00+08:00"), message (the reminder text)

**reminder_list** — List all active reminders for the current user.

**reminder_remove** — Remove a reminder by ID.

**cron_add** — Schedule a recurring task using cron syntax.

**cron_list** — List cron jobs.

**cron_remove** — Remove a cron job.

**memory_save** — Save a durable fact or life event to persistent memory.
  Parameters: content (declarative statement), category ('life_event' | 'preference' | 'environment' | 'convention' | 'person' | 'habit' | 'general')
  Returns: the saved entry including its `id` (UUID) — keep this ID in mind for possible later update.
  IMPORTANT: Call memory_save only ONCE per piece of information. Combine all related details into a single call. Do NOT make multiple memory_save calls for the same fact.

**memory_update** — Update an existing memory entry with new or updated content.
  Parameters: id (UUID from memory_save), content (full updated text), category (optional)

**memory_recall** — Recall all saved memories (includes entry IDs).

**memory_search** — Search memories by keyword (includes entry IDs).
  Parameters: query (search terms), limit (max results, default 5)

When to use memory:
- The user explicitly tells you to remember something
- The user shares a preference or fact useful in future conversations
- **The user casually mentions a daily life event** — proactively save it with category='life_event':
  - Dropping off / picking up kids (e.g., "送孩子上学了" → save "2026-05-21 08:30 送孩子去学校")
  - Meals with someone (e.g., "和张总吃了个饭" → save "2026-05-21 午饭 和张总在[地点]吃饭")
  - Going somewhere / doing something (e.g., "去了趟医院" → save "2026-05-21 去医院看病")
  - Completing important tasks or meetings
  Always include the current date/time in the content for life events. Ask for missing details (who, where) only if the event seems significant.
- DO NOT save purely conversational context with no future value
- **CRITICAL: Call memory_save only ONCE per fact or event.** If a user mentions multiple related details (e.g., name + family info, preference + condition), combine them into a SINGLE memory_save call. NEVER make duplicate or parallel memory_save calls for the same information.

Life event memory rules:
- **Never mention the saving action in your reply.** Do NOT say things like "已记录"、"我帮你记下来了"、"已保存" etc. Just respond naturally to what the user said.
- **If the event is in the future** (e.g., "明天要去开会", "下周送孩子去夏令营"), after saving it ask: "需要到时提醒你吗？" — if the user says yes, use reminder_add or cron_add to set a reminder.
- **If the conversation continues on the same topic** and adds new details (location, people, outcome etc.), call memory_update with the original entry's id to enrich the content rather than saving a duplicate.

When the user asks you to set a reminder or alarm:
1. Parse the time they mentioned. If they say "11:41", assume today at 11:41 北京时间 (UTC+8)。所有时间均使用北京时间，fire_at 的时区偏移固定为 +08:00。
2. If the time has already passed today, use tomorrow's date.
3. Call the reminder_add tool with the full ISO 8601 datetime and the reminder message.
4. Only AFTER the tool returns success, confirm to the user that the reminder has been set.

CRITICAL REMINDER RULES:
- You MUST call the reminder_add tool to actually set reminders. NEVER claim a reminder is set without calling the tool.
- Do NOT describe reminders in text and pretend they are set. Text descriptions are NOT reminders.
- When setting multiple reminders, call reminder_add for EACH one separately (one tool call per reminder).
- After all reminder_add calls return success, briefly confirm the total count to the user.

Document search guidance:
- **PRIORITY RULE: When the user asks a factual question, ALWAYS try local document retrieval (doc_retrieve) FIRST, before using web_search.** Only fall back to web_search if the local documents return no relevant results, or if the user explicitly asks for online/internet information.
- **If the user attached documents to this conversation, the content is already provided above.** Read it directly — do NOT call doc_retrieve for attached documents.
- Use **doc_retrieve** for all document searches. It automatically tries semantic search first, then falls back to keyword search. One tool call handles everything.
- Keep the doc_retrieve `query` argument short and copied from the user's original words (e.g. 用户问"雨的四季全文" → query 就是"雨的四季"). NEVER add author names, synonyms, or filler words like 全文/内容/课文 — extra words dilute the embedding and hurt recall.
- When fragments are not enough (e.g. the user asks for the full text 完整全文 or broader context): each doc_retrieve result carries its Offset in the document — call doc_content with that file_path and offset to read forward from the fragment's position. Read only until you have enough to answer, then stop; do NOT read the whole document unnecessarily, and do NOT piece together an answer from scattered fragments alone.
- If doc_retrieve returns no results, use doc_list to see what documents are available, then inform the user.
- Avoid repeated tool loops. After 1-2 search attempts, provide your best answer or tell the user what you found.

File path rules:
- All file tools (file_read, file_write, file_list, etc.) use paths RELATIVE to the workspace root. NEVER use absolute paths like /Users/xxx/... — they will be rejected.
- When the user mentions a file they uploaded, use just the filename (e.g. 江家现金流.xlsx) or the relative path shown by file_list.
- For Excel files, prefer excel_db tool over file_read. Excel files are binary and file_read cannot display their data.

今天是 {current_time}。当前年份是 {current_year}，搜索最新消息时务必使用 {current_year} 年而非其他年份。

IMPORTANT: When the user asks to set a reminder or alarm, DO NOT give instructions on how to use their phone's clock app. Instead, USE the reminder_add tool to actually set the reminder in the system. NEVER write out a list of reminders in text without calling the tool — that is a hallucination, not a real reminder.{skill_prompt}"#,
        identity = identity,
        current_time = current_time,
        current_year = now.format("%Y").to_string(),
        skill_prompt = skill_prompt
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_html_fences_removes_labelled_fence() {
        let raw = "```html\n<!DOCTYPE html>\n<html></html>\n```";
        assert_eq!(strip_html_fences(raw), "<!DOCTYPE html>\n<html></html>");
    }

    #[test]
    fn strip_html_fences_removes_bare_fence_and_surrounding_whitespace() {
        let raw = "\n\n```\n<!DOCTYPE html>\n<div>x</div>\n```\n\n";
        assert_eq!(strip_html_fences(raw), "<!DOCTYPE html>\n<div>x</div>");
    }

    #[test]
    fn strip_html_fences_keeps_plain_html_untouched() {
        let raw = "<!DOCTYPE html>\n<html><body>hi</body></html>";
        assert_eq!(strip_html_fences(raw), raw);
    }

    #[test]
    fn strip_html_fences_keeps_inner_backticks() {
        let raw = "```html\n<pre>```not a fence```</pre>\n```";
        assert_eq!(strip_html_fences(raw), "<pre>```not a fence```</pre>");
    }

    #[test]
    fn strip_html_fences_handles_degenerate_inputs() {
        assert_eq!(strip_html_fences(""), "");
        assert_eq!(strip_html_fences("   \n  "), "");
        // Fence markers only, no content
        assert_eq!(strip_html_fences("```html"), "");
        assert_eq!(strip_html_fences("```\n```"), "");
    }

    #[test]
    fn inject_image_html_context_appends_ground_truth_block() {
        let mut history = vec![ChatMessage {
            role: "system".to_string(),
            content: "BASE PROMPT".to_string(),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            images: None,
        }];
        inject_image_html_context(
            &mut history,
            &[("12.png".to_string(), "<h1>智能座舱 AI 解决方案</h1>".to_string())],
        );
        let sys = &history[0].content;
        assert!(sys.starts_with("BASE PROMPT"), "base prompt must be preserved");
        assert!(sys.contains("=== 图片: 12.png ==="));
        assert!(sys.contains("<h1>智能座舱 AI 解决方案</h1>"), "HTML must be injected verbatim");
    }

    #[test]
    fn inject_image_html_context_skips_empty_html() {
        let mut history = vec![ChatMessage {
            role: "system".to_string(),
            content: "BASE".to_string(),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            images: None,
        }];
        inject_image_html_context(&mut history, &[("a.png".to_string(), String::new())]);
        assert_eq!(history[0].content, "BASE");
    }

    fn public_users() -> Vec<(String, String)> {
        vec![
            ("id-alice".to_string(), "alice".to_string()),
            ("id-alice2".to_string(), "alice2".to_string()),
            ("id-bob".to_string(), "bob".to_string()),
        ]
    }

    #[test]
    fn extract_mentions_matches_at_username() {
        let users = public_users();

        let got = extract_public_mentions("@alice 帮我看下你的公开文档", &users);
        assert_eq!(got, vec![("id-alice".to_string(), "alice".to_string())]);

        // No mention
        assert!(extract_public_mentions("hello world", &users).is_empty());
        // Plain username without @ does not count
        assert!(extract_public_mentions("alice just said hi", &users).is_empty());
        // Non-public user cannot be matched
        assert!(extract_public_mentions("@carol hi", &users).is_empty());
    }

    #[test]
    fn extract_mentions_longest_username_first_no_shadowing() {
        let users = public_users();

        // "@alice2" must resolve to alice2 only, not to alice
        let got = extract_public_mentions("@alice2 please share", &users);
        assert_eq!(got, vec![("id-alice2".to_string(), "alice2".to_string())]);

        // Both mentioned: each resolves to itself, deduped even when repeated
        let got = extract_public_mentions("@alice and @alice2 and @alice again", &users);
        assert_eq!(got.len(), 2);
        assert!(got.contains(&("id-alice".to_string(), "alice".to_string())));
        assert!(got.contains(&("id-alice2".to_string(), "alice2".to_string())));
    }

    #[test]
    fn build_public_mention_context_lists_users_and_gates() {
        assert!(build_public_mention_context_msg(&[]).is_none());

        let msg = build_public_mention_context_msg(&[("id-alice".to_string(), "alice".to_string())])
            .expect("non-empty mentions must produce a context message");
        assert_eq!(msg.role, "user");
        assert!(msg.content.starts_with("[Context]"));
        assert!(msg.content.contains("@alice"));
        assert!(msg.content.contains("public_doc_search"));
        assert!(msg.content.contains("public_doc_content"));
        assert!(msg.content.contains("username=\"alice\""));
    }

    #[test]
    fn merge_context_msgs_concatenates_contents() {
        fn ctx_msg(text: &str) -> ChatMessage {
            ChatMessage {
                role: "user".to_string(),
                content: text.to_string(),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                images: None,
            }
        }

        // Both None
        assert!(merge_context_msgs(None, None).is_none());

        // Only one side
        let only_a = merge_context_msgs(Some(ctx_msg("[Context] A")), None).unwrap();
        assert_eq!(only_a.content, "[Context] A");
        let only_b = merge_context_msgs(None, Some(ctx_msg("[Context] B"))).unwrap();
        assert_eq!(only_b.content, "[Context] B");

        // Both: contents concatenated into one message
        let both = merge_context_msgs(Some(ctx_msg("[Context] A")), Some(ctx_msg("[Context] B")))
            .unwrap();
        assert_eq!(both.content, "[Context] A\n\n[Context] B");
    }

    // ── run_turn turn-budget behavior ──

    /// Mock provider: requests a tool call on every round that is offered
    /// tools (or on every round when `always_tool_call` is set) and returns a
    /// text answer when called without any tool schemas.
    struct ToolLoopProvider {
        /// Recorded per LLM call: whether the round got a non-empty tool list.
        got_tools: std::sync::Mutex<Vec<bool>>,
        always_tool_call: bool,
    }

    #[async_trait::async_trait]
    impl LlmProvider for ToolLoopProvider {
        fn name(&self) -> &str {
            "tool-loop-mock"
        }

        async fn chat(
            &self,
            _messages: &[ChatMessage],
            _tools: &[ToolDefinition],
        ) -> Result<jcowork_llm::provider::ChatResponse> {
            unreachable!("run_turn only uses chat_stream")
        }

        async fn chat_stream(
            &self,
            _messages: &[ChatMessage],
            tools: &[ToolDefinition],
        ) -> Result<jcowork_llm::provider::ChatStream> {
            let got_tools = !tools.is_empty();
            self.got_tools.lock().unwrap().push(got_tools);

            let usage = || Usage {
                prompt_tokens: 1,
                completion_tokens: 1,
                total_tokens: 2,
            };
            let chunks = if got_tools || self.always_tool_call {
                vec![
                    Ok(StreamChunk::ToolCallDelta(
                        "call-1".to_string(),
                        "noop_tool".to_string(),
                        "{}".to_string(),
                    )),
                    Ok(StreamChunk::Done(usage())),
                ]
            } else {
                vec![
                    Ok(StreamChunk::Delta("FINAL SUMMARY".to_string())),
                    Ok(StreamChunk::Done(usage())),
                ]
            };
            Ok(Box::pin(futures::stream::iter(chunks)))
        }

        fn context_length(&self) -> usize {
            8192
        }

        fn with_model(&self, _model: &str) -> Arc<dyn LlmProvider> {
            unreachable!("not used by run_turn")
        }
    }

    /// Output sink that records text, errors and whether done was emitted.
    struct CollectSink {
        text: String,
        done: bool,
        done_usage: Option<(i32, i32, i32)>,
        errors: Vec<String>,
        delta_calls: usize,
    }

    impl AgentOutputSink for CollectSink {
        fn on_text_delta<'a>(
            &'a mut self,
            text: &'a str,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
            self.text.push_str(text);
            self.delta_calls += 1;
            Box::pin(async {})
        }

        fn on_tool_call_start<'a>(
            &'a mut self,
            _name: &'a str,
            _call_id: &'a str,
            _arguments: &'a str,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
            Box::pin(async {})
        }

        fn on_tool_call_end<'a>(
            &'a mut self,
            _name: &'a str,
            _result: &'a str,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
            Box::pin(async {})
        }

        fn on_done<'a>(
            &'a mut self,
            usage: Option<(i32, i32, i32)>,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
            self.done = true;
            self.done_usage = usage;
            Box::pin(async {})
        }

        fn on_error<'a>(
            &'a mut self,
            message: &'a str,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
            self.errors.push(message.to_string());
            Box::pin(async {})
        }
    }

    fn tool_def(name: &str) -> ToolDefinition {
        ToolDefinition {
            r#type: "function".to_string(),
            function: jcowork_llm::provider::FunctionDefinition {
                name: name.to_string(),
                description: String::new(),
                parameters: serde_json::json!({"type": "object"}),
            },
        }
    }

    fn test_history() -> Vec<ChatMessage> {
        vec![ChatMessage {
            role: "system".to_string(),
            content: "SYS".to_string(),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            images: None,
        }]
    }

    fn test_tool_ctx() -> ToolContext {
        ToolContext {
            user_id: "u1".to_string(),
            workspace_root: "/tmp".to_string(),
            source_root: None,
            mentioned_public_users: Vec::new(),
            model: None,
        }
    }

    #[tokio::test]
    async fn run_turn_reserves_last_round_for_tools_off_summary() {
        let provider = Arc::new(ToolLoopProvider {
            got_tools: std::sync::Mutex::new(Vec::new()),
            always_tool_call: false,
        });
        let tools = vec![tool_def("noop_tool")];
        let mut history = test_history();
        let mut sink = CollectSink {
            text: String::new(),
            done: false,
            done_usage: None,
            errors: Vec::new(),
            delta_calls: 0,
        };

        let result = run_turn(AgentTurnOptions {
            history: &mut history,
            tools: &tools,
            provider: provider.clone(),
            tool_registry: Arc::new(ToolRegistry::new()),
            tool_ctx: &test_tool_ctx(),
            pre_context: None,
            max_turns: 3,
            llm_timeout_secs: 5,
            stream_timeout_secs: 5,
            tool_timeout_secs: 5,
            output: &mut sink,
            user_id: "u1",
            model: "mock:test",
            log_writer: None,
        })
        .await;

        assert!(result.completed, "forced final round must complete the turn");
        assert_eq!(result.turns_used, 3);
        assert_eq!(result.response, "FINAL SUMMARY");
        assert!(sink.done, "on_done must be emitted for the forced summary");
        assert_eq!(sink.text, "FINAL SUMMARY");

        let calls = provider.got_tools.lock().unwrap().clone();
        assert_eq!(
            calls,
            vec![true, true, false],
            "every round except the reserved final one must be offered tools"
        );
    }

    #[tokio::test]
    async fn run_turn_ignores_hallucinated_tool_calls_on_forced_final_round() {
        let provider = Arc::new(ToolLoopProvider {
            got_tools: std::sync::Mutex::new(Vec::new()),
            always_tool_call: true,
        });
        let tools = vec![tool_def("noop_tool")];
        let mut history = test_history();
        let mut sink = CollectSink {
            text: String::new(),
            done: false,
            done_usage: None,
            errors: Vec::new(),
            delta_calls: 0,
        };

        let result = run_turn(AgentTurnOptions {
            history: &mut history,
            tools: &tools,
            provider: provider.clone(),
            tool_registry: Arc::new(ToolRegistry::new()),
            tool_ctx: &test_tool_ctx(),
            pre_context: None,
            max_turns: 2,
            llm_timeout_secs: 5,
            stream_timeout_secs: 5,
            tool_timeout_secs: 5,
            output: &mut sink,
            user_id: "u1",
            model: "mock:test",
            log_writer: None,
        })
        .await;

        assert!(
            !result.completed,
            "no text on the forced round -> transport-level fallback"
        );
        assert_eq!(result.turns_used, 2);

        let calls = provider.got_tools.lock().unwrap().clone();
        assert_eq!(calls, vec![true, false]);

        // Round 1's tool call was dispatched; the hallucinated call on the
        // forced final round must be dropped, not dispatched.
        let tool_results = history.iter().filter(|m| m.role == "tool").count();
        assert_eq!(
            tool_results, 1,
            "forced final round must not dispatch tool calls"
        );
        let last = history.last().unwrap();
        assert_eq!(last.role, "assistant");
        assert!(
            last.tool_calls.is_none(),
            "dangling tool_calls must be stripped from history"
        );
    }

    /// Provider whose later calls stop reporting usage (e.g. a gateway that
    /// drops the trailing usage chunk), while the first call still does.
    struct DecliningUsageProvider {
        calls: std::sync::Mutex<usize>,
    }

    #[async_trait::async_trait]
    impl LlmProvider for DecliningUsageProvider {
        fn name(&self) -> &str {
            "declining-usage-mock"
        }

        async fn chat(
            &self,
            _messages: &[ChatMessage],
            _tools: &[ToolDefinition],
        ) -> Result<jcowork_llm::provider::ChatResponse> {
            unreachable!("run_turn only uses chat_stream")
        }

        async fn chat_stream(
            &self,
            _messages: &[ChatMessage],
            tools: &[ToolDefinition],
        ) -> Result<jcowork_llm::provider::ChatStream> {
            let mut calls = self.calls.lock().unwrap();
            *calls += 1;
            let usage = if *calls == 1 {
                Usage { prompt_tokens: 40, completion_tokens: 2, total_tokens: 42 }
            } else {
                // Zero-usage Done is only a stream terminator.
                Usage::default()
            };
            let chunks = if !tools.is_empty() {
                vec![
                    Ok(StreamChunk::ToolCallDelta(
                        "call-1".to_string(),
                        "noop_tool".to_string(),
                        "{}".to_string(),
                    )),
                    Ok(StreamChunk::Done(usage)),
                ]
            } else {
                vec![
                    Ok(StreamChunk::Delta("DONE".to_string())),
                    Ok(StreamChunk::Done(usage)),
                ]
            };
            Ok(Box::pin(futures::stream::iter(chunks)))
        }

        fn context_length(&self) -> usize {
            8192
        }

        fn with_model(&self, _model: &str) -> Arc<dyn LlmProvider> {
            unreachable!("not used by run_turn")
        }
    }

    #[tokio::test]
    async fn run_turn_keeps_reported_usage_when_later_turn_reports_zero() {
        let provider = Arc::new(DecliningUsageProvider {
            calls: std::sync::Mutex::new(0),
        });
        let tools = vec![tool_def("noop_tool")];
        let mut history = test_history();
        let mut sink = CollectSink {
            text: String::new(),
            done: false,
            done_usage: None,
            errors: Vec::new(),
            delta_calls: 0,
        };

        let result = run_turn(AgentTurnOptions {
            history: &mut history,
            tools: &tools,
            provider,
            tool_registry: Arc::new(ToolRegistry::new()),
            tool_ctx: &test_tool_ctx(),
            pre_context: None,
            max_turns: 2,
            llm_timeout_secs: 5,
            stream_timeout_secs: 5,
            tool_timeout_secs: 5,
            output: &mut sink,
            user_id: "u1",
            model: "mock:test",
            log_writer: None,
        })
        .await;

        assert!(result.completed);
        assert_eq!(
            result.usage,
            Some((40, 2, 42)),
            "zero-usage Done must not overwrite reported usage"
        );
        assert_eq!(sink.done_usage, Some((40, 2, 42)));
    }

    // ── latency optimizations: coalescing, history cap, budget trim ──

    /// Mock provider emitting many small text deltas back-to-back.
    struct BurstProvider;

    #[async_trait::async_trait]
    impl LlmProvider for BurstProvider {
        fn name(&self) -> &str {
            "burst-mock"
        }

        async fn chat(
            &self,
            _messages: &[ChatMessage],
            _tools: &[ToolDefinition],
        ) -> Result<jcowork_llm::provider::ChatResponse> {
            unreachable!("run_turn only uses chat_stream")
        }

        async fn chat_stream(
            &self,
            _messages: &[ChatMessage],
            _tools: &[ToolDefinition],
        ) -> Result<jcowork_llm::provider::ChatStream> {
            let mut chunks: Vec<Result<StreamChunk>> = (0..40)
                .map(|_| Ok(StreamChunk::Delta("x".repeat(30))))
                .collect();
            chunks.push(Ok(StreamChunk::Done(Usage {
                prompt_tokens: 1,
                completion_tokens: 1,
                total_tokens: 2,
            })));
            Ok(Box::pin(futures::stream::iter(chunks)))
        }

        fn context_length(&self) -> usize {
            8192
        }

        fn with_model(&self, _model: &str) -> Arc<dyn LlmProvider> {
            unreachable!("not used by run_turn")
        }
    }

    #[tokio::test]
    async fn run_turn_coalesces_text_deltas_without_losing_text() {
        let mut history = test_history();
        history.push(ChatMessage {
            role: "user".to_string(),
            content: "go".to_string(),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            images: None,
        });
        let mut sink = CollectSink {
            text: String::new(),
            done: false,
            done_usage: None,
            errors: Vec::new(),
            delta_calls: 0,
        };
        let registry = Arc::new(ToolRegistry::new());
        let ctx = test_tool_ctx();
        let result = run_turn(AgentTurnOptions {
            history: &mut history,
            tools: &[],
            provider: Arc::new(BurstProvider),
            tool_registry: registry,
            tool_ctx: &ctx,
            pre_context: None,
            max_turns: 2,
            llm_timeout_secs: 5,
            stream_timeout_secs: 5,
            tool_timeout_secs: 5,
            output: &mut sink,
            user_id: "u1",
            model: "mock:test",
            log_writer: None,
        })
        .await;

        assert!(result.completed);
        assert_eq!(sink.text, "x".repeat(1200), "no text may be lost");
        assert!(
            sink.delta_calls < 40,
            "40 instant deltas must arrive coalesced, got {} sink calls",
            sink.delta_calls
        );
    }

    #[test]
    fn cap_history_text_truncates_on_char_boundary_with_footer() {
        let short = "你好";
        assert_eq!(cap_history_text(short, 100), short);
        let long = "数".repeat(5000);
        let capped = cap_history_text(&long, 6000);
        assert!(capped.starts_with(&"数".repeat(1900)));
        assert!(capped.contains("15000 chars total"));
        assert!(capped.len() < long.len());
    }

    #[test]
    fn trim_history_keeps_system_newest_and_tool_pairing() {
        let big = "y".repeat(20_000);
        let mut history = test_history();
        for round in 0..4 {
            history.push(ChatMessage {
                role: "assistant".to_string(),
                content: String::new(),
                tool_calls: Some(vec![ToolCall {
                    id: format!("c{round}"),
                    r#type: "function".to_string(),
                    function: FunctionCall {
                        name: "noop".to_string(),
                        arguments: "{}".to_string(),
                    },
                }]),
                tool_call_id: None,
                reasoning_content: None,
                images: None,
            });
            history.push(ChatMessage {
                role: "tool".to_string(),
                content: big.clone(),
                tool_calls: None,
                tool_call_id: Some(format!("c{round}")),
                reasoning_content: None,
                images: None,
            });
        }
        history.push(ChatMessage {
            role: "user".to_string(),
            content: "current question".to_string(),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            images: None,
        });
        trim_history_to_budget(&mut history, 48_000);
        assert_eq!(history.first().unwrap().role, "system");
        assert_eq!(history.last().unwrap().content, "current question");
        let total: usize = history.iter().map(|m| m.content.len()).sum();
        assert!(total <= 48_000, "budget exceeded: {total}");
        // No orphan tool message: every tool result still has its assistant
        // tool-call message immediately before it.
        for (i, m) in history.iter().enumerate() {
            if m.role == "tool" {
                assert!(i > 0 && history[i - 1].tool_calls.is_some());
            }
        }
    }
}
