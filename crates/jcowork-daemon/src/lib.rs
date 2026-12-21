//! Jcowork Daemon — coordination layer between the Host (browser/desktop),
//! the foreground realtime voice model (Qwen Omni Realtime) and the
//! background execution engine (DeepSeek via the in-process agent loop, or an
//! external ACP agent).
//!
//! Responsibilities:
//! - per-conversation runtimes with event fan-out (text WS + voice WS)
//! - delegated background task lifecycle (submit / status / cancel / persist)
//! - FIFO announcement queue for finished tasks while a voice call is active
//! - foreground tool routing with a minimal allowlist; heavy tools are only
//!   reachable through `task_submit`
//! - interrupt isolation: barge-in only affects the foreground turn; daemon
//!   background tasks keep running until they finish or are explicitly
//!   cancelled.

pub mod coordinator;
pub mod executor;
pub mod tasks;

pub use coordinator::{
    Daemon, DaemonDeps, DaemonEvent, VoiceCallGuard, FOREGROUND_SYSTEM_POLICY,
    FOREGROUND_TOOL_ALLOWLIST, TASK_TOOL_NAMES,
};
pub use executor::{
    AcpAgentExecutor, BackgroundExecutor, ExecutionOutcome, ExecutionRequest, ExecutionSink,
    InProcessAgentExecutor,
};
pub use tasks::{
    announcement_text, format_task_result_message, summarize_result, truncate_chars,
    BackgroundTask, TaskKind, TaskSnapshot, TaskStatus,
};

#[cfg(test)]
mod tests;
