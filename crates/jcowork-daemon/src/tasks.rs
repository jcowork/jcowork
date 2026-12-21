//! Background task model: status, snapshots and event/announcement text.

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use tokio::sync::Notify;
use tokio::task::AbortHandle;

/// Lifecycle state of one background task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    Interrupted,
}

impl TaskStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "queued" => Some(Self::Queued),
            "running" => Some(Self::Running),
            "succeeded" => Some(Self::Succeeded),
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            "interrupted" => Some(Self::Interrupted),
            _ => None,
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Cancelled | Self::Interrupted
        )
    }
}

/// Semantic task category (used for routing context / UI labels).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    #[default]
    General,
    Research,
    Coding,
    Cua,
    Analysis,
}

impl TaskKind {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("research") | Some("deep_research") => Self::Research,
            Some("coding") | Some("code") => Self::Coding,
            Some("cua") | Some("computer") | Some("computer_use") => Self::Cua,
            Some("analysis") | Some("analyze") | Some("data_analysis") => Self::Analysis,
            _ => Self::General,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Research => "research",
            Self::Coding => "coding",
            Self::Cua => "cua",
            Self::Analysis => "analysis",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::General => "通用任务",
            Self::Research => "调研任务",
            Self::Coding => "编码任务",
            Self::Cua => "电脑操作任务",
            Self::Analysis => "分析任务",
        }
    }
}

/// Serializable snapshot of a background task (events, tool output, UI).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSnapshot {
    pub id: String,
    pub conv_id: String,
    pub user_id: String,
    pub kind: TaskKind,
    pub objective: String,
    #[serde(default)]
    pub context: String,
    pub status: TaskStatus,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub result: Option<String>,
    pub result_summary: Option<String>,
    pub error: Option<String>,
    pub announced: bool,
    pub tool_calls: usize,
    pub progress: Option<String>,
}

impl TaskSnapshot {
    /// JSON event payload with a `type` tag (`task_update` / `task_result`).
    pub fn to_event_json(&self, event_type: &str) -> serde_json::Value {
        let mut v = serde_json::to_value(self).unwrap_or_default();
        if let Some(obj) = v.as_object_mut() {
            obj.insert("type".to_string(), serde_json::json!(event_type));
        }
        v
    }
}

/// Shared mutable handle for one background task.
pub struct BackgroundTask {
    state: Mutex<TaskSnapshot>,
    cancel_requested: AtomicBool,
    cancel_notify: Notify,
    abort_handle: Mutex<Option<AbortHandle>>,
}

impl BackgroundTask {
    pub fn new(snapshot: TaskSnapshot) -> Self {
        Self {
            state: Mutex::new(snapshot),
            cancel_requested: AtomicBool::new(false),
            cancel_notify: Notify::new(),
            abort_handle: Mutex::new(None),
        }
    }

    pub fn snapshot(&self) -> TaskSnapshot {
        self.state.lock().unwrap().clone()
    }

    pub fn is_terminal(&self) -> bool {
        self.state.lock().unwrap().status.is_terminal()
    }

    pub fn is_cancel_requested(&self) -> bool {
        self.cancel_requested.load(Ordering::SeqCst)
    }

    pub fn request_cancel(&self) {
        self.cancel_requested.store(true, Ordering::SeqCst);
        self.cancel_notify.notify_waiters();
        if let Some(h) = self.abort_handle.lock().unwrap().as_ref() {
            h.abort();
        }
    }

    /// Resolves once cancellation has been requested (immediately if it
    /// already was). Safe against notify-before-wait races via `enable()`.
    pub async fn wait_cancelled(&self) {
        loop {
            if self.cancel_requested.load(Ordering::SeqCst) {
                return;
            }
            let notified = self.cancel_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.cancel_requested.load(Ordering::SeqCst) {
                return;
            }
            notified.await;
        }
    }

    pub fn set_abort_handle(&self, handle: AbortHandle) {
        *self.abort_handle.lock().unwrap() = Some(handle);
    }

    /// Mutate the snapshot in place and return the updated copy.
    pub fn update<F: FnOnce(&mut TaskSnapshot)>(&self, f: F) -> TaskSnapshot {
        let mut s = self.state.lock().unwrap();
        f(&mut s);
        s.clone()
    }

    /// Mark the task as running. Returns `None` when it already finished or
    /// was cancelled before it started.
    pub fn mark_running(&self, at: String) -> Option<TaskSnapshot> {
        let mut s = self.state.lock().unwrap();
        if s.status != TaskStatus::Queued || self.cancel_requested.load(Ordering::SeqCst) {
            return None;
        }
        s.status = TaskStatus::Running;
        s.started_at = Some(at);
        Some(s.clone())
    }

    /// Transition to a terminal state exactly once; subsequent calls are
    /// no-ops and return `None`.
    pub fn finalize(
        &self,
        status: TaskStatus,
        result: Option<String>,
        summary: Option<String>,
        error: Option<String>,
        finished_at: String,
    ) -> Option<TaskSnapshot> {
        let mut s = self.state.lock().unwrap();
        if s.status.is_terminal() {
            return None;
        }
        s.status = status;
        s.finished_at = Some(finished_at);
        if let Some(r) = result {
            s.result = Some(r);
        }
        if let Some(sm) = summary {
            s.result_summary = Some(sm);
        }
        if let Some(e) = error {
            s.error = Some(e);
        }
        Some(s.clone())
    }
}

/// Collapse whitespace and truncate to `max_chars` characters, appending an
/// ellipsis when truncated.
pub fn truncate_chars(raw: &str, max_chars: usize) -> String {
    let collapsed: String = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let mut out: String = collapsed.chars().take(max_chars).collect();
    out.push('…');
    out
}

/// Build a short result summary for the announcement / UI card.
pub fn summarize_result(result: &str, max_chars: usize) -> String {
    // Prefer the first non-empty line, then collapse.
    let first = result
        .lines()
        .map(|l| l.trim().trim_start_matches('#').trim_start_matches('-').trim())
        .find(|l| !l.is_empty())
        .unwrap_or(result);
    truncate_chars(first, max_chars)
}

/// Spoken announcement text for a finished task.
pub fn announcement_text(snap: &TaskSnapshot) -> String {
    let objective = truncate_chars(snap.objective.trim(), 24);
    match snap.status {
        TaskStatus::Succeeded => {
            let detail = snap
                .result_summary
                .clone()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| snap.result.clone())
                .unwrap_or_default();
            let detail = truncate_chars(detail.trim(), 120);
            if detail.is_empty() {
                format!("后台任务「{}」已完成，可以查看结果了。", objective)
            } else {
                format!("后台任务「{}」已完成：{}", objective, detail)
            }
        }
        TaskStatus::Failed => {
            let err = truncate_chars(snap.error.clone().unwrap_or_default().trim(), 80);
            if err.is_empty() {
                format!("后台任务「{}」执行失败。", objective)
            } else {
                format!("后台任务「{}」执行失败：{}", objective, err)
            }
        }
        TaskStatus::Cancelled => format!("后台任务「{}」已取消。", objective),
        TaskStatus::Interrupted => format!("后台任务「{}」已中断。", objective),
        _ => format!("后台任务「{}」有新进展。", objective),
    }
}

/// Chat-history message text injected when a task result arrives so follow-up
/// turns know what the background task produced.
pub fn format_task_result_message(snap: &TaskSnapshot) -> String {
    let objective = snap.objective.trim();
    match snap.status {
        TaskStatus::Succeeded => {
            let body = snap
                .result
                .clone()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| snap.result_summary.clone())
                .unwrap_or_default();
            let body = truncate_chars(&body, 4000);
            format!(
                "[后台任务结果]\n任务：{}\n状态：已完成\n结果：{}",
                objective, body
            )
        }
        TaskStatus::Failed => format!(
            "[后台任务结果]\n任务：{}\n状态：失败\n错误：{}",
            objective,
            snap.error.clone().unwrap_or_default()
        ),
        TaskStatus::Cancelled => format!(
            "[后台任务结果]\n任务：{}\n状态：已取消",
            objective
        ),
        TaskStatus::Interrupted => format!(
            "[后台任务结果]\n任务：{}\n状态：已中断",
            objective
        ),
        other => format!(
            "[后台任务结果]\n任务：{}\n状态：{}",
            objective,
            other.as_str()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(status: TaskStatus) -> TaskSnapshot {
        TaskSnapshot {
            id: "bg_1".into(),
            conv_id: "c1".into(),
            user_id: "u1".into(),
            kind: TaskKind::Research,
            objective: "调研 skydive 项目".into(),
            context: String::new(),
            status,
            created_at: "t0".into(),
            started_at: None,
            finished_at: None,
            result: None,
            result_summary: None,
            error: None,
            announced: false,
            tool_calls: 0,
            progress: None,
        }
    }

    #[test]
    fn status_and_kind_parse_roundtrip() {
        for s in [
            TaskStatus::Queued,
            TaskStatus::Running,
            TaskStatus::Succeeded,
            TaskStatus::Failed,
            TaskStatus::Cancelled,
            TaskStatus::Interrupted,
        ] {
            assert_eq!(TaskStatus::parse(s.as_str()), Some(s));
        }
        assert_eq!(TaskStatus::parse("bogus"), None);
        assert!(!TaskStatus::Running.is_terminal());
        assert!(TaskStatus::Succeeded.is_terminal());

        assert_eq!(TaskKind::parse(None), TaskKind::General);
        assert_eq!(TaskKind::parse(Some("coding")), TaskKind::Coding);
        assert_eq!(TaskKind::parse(Some("CUA")), TaskKind::Cua);
        assert_eq!(TaskKind::parse(Some("deep_research")), TaskKind::Research);
        assert_eq!(TaskKind::parse(Some("analysis")), TaskKind::Analysis);
    }

    #[test]
    fn finalize_is_idempotent() {
        let task = BackgroundTask::new(sample(TaskStatus::Queued));
        assert_eq!(
            task.mark_running("t1".into()).map(|s| s.status),
            Some(TaskStatus::Running)
        );
        let first = task.finalize(
            TaskStatus::Succeeded,
            Some("ok".into()),
            Some("summary".into()),
            None,
            "t2".into(),
        );
        assert!(first.is_some());
        let second = task.finalize(
            TaskStatus::Failed,
            None,
            None,
            Some("late".into()),
            "t3".into(),
        );
        assert!(second.is_none());
        let snap = task.snapshot();
        assert_eq!(snap.status, TaskStatus::Succeeded);
        assert_eq!(snap.result.as_deref(), Some("ok"));
        assert_eq!(snap.error, None);
    }

    #[test]
    fn cancelled_before_start_never_runs() {
        let task = BackgroundTask::new(sample(TaskStatus::Queued));
        task.request_cancel();
        assert!(task.mark_running("t1".into()).is_none());
    }

    #[test]
    fn announcement_text_variants() {
        let mut s = sample(TaskStatus::Succeeded);
        s.result_summary = Some("结论是 A。".into());
        let text = announcement_text(&s);
        assert!(text.contains("调研 skydive 项目"));
        assert!(text.contains("结论是 A。"));

        let mut s = sample(TaskStatus::Failed);
        s.error = Some("网络错误".into());
        assert!(announcement_text(&s).contains("执行失败"));
        assert!(announcement_text(&s).contains("网络错误"));

        let s = sample(TaskStatus::Cancelled);
        assert!(announcement_text(&s).contains("已取消"));

        let s = sample(TaskStatus::Interrupted);
        assert!(announcement_text(&s).contains("已中断"));
    }

    #[test]
    fn result_message_contains_objective_and_body() {
        let mut s = sample(TaskStatus::Succeeded);
        s.result = Some("详细结果".into());
        let msg = format_task_result_message(&s);
        assert!(msg.contains("[后台任务结果]"));
        assert!(msg.contains("调研 skydive 项目"));
        assert!(msg.contains("详细结果"));
    }

    #[test]
    fn summarize_prefers_first_line() {
        assert_eq!(
            summarize_result("# 结论\n\n这里是正文", 20),
            "结论"
        );
        assert_eq!(
            summarize_result("- 第一行内容\n第二行", 20),
            "第一行内容"
        );
    }
}
