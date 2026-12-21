//! Persistence for daemon background tasks (`background_tasks` table).
//!
//! The daemon keeps live task state in memory; this store is the durable
//! mirror so task history and results survive restarts and reconnects.

use anyhow::Result;
use sqlx::{Row, SqlitePool};

/// One persisted background task row.
#[derive(Debug, Clone)]
pub struct BackgroundTaskRow {
    pub id: String,
    pub user_id: String,
    pub conv_id: String,
    pub kind: String,
    pub objective: String,
    pub context: String,
    pub status: String,
    pub result: String,
    pub result_summary: String,
    pub error: String,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub announced: bool,
    pub tool_calls: i64,
}

pub struct BackgroundTaskStore {
    pool: SqlitePool,
}

impl BackgroundTaskStore {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub async fn upsert(&self, row: &BackgroundTaskRow) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO background_tasks (
                id, user_id, conv_id, kind, objective, context, status,
                result, result_summary, error, created_at, started_at,
                finished_at, announced, tool_calls
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(id) DO UPDATE SET
                status = excluded.status,
                result = excluded.result,
                result_summary = excluded.result_summary,
                error = excluded.error,
                started_at = excluded.started_at,
                finished_at = excluded.finished_at,
                announced = excluded.announced,
                tool_calls = excluded.tool_calls
            "#,
        )
        .bind(&row.id)
        .bind(&row.user_id)
        .bind(&row.conv_id)
        .bind(&row.kind)
        .bind(&row.objective)
        .bind(&row.context)
        .bind(&row.status)
        .bind(&row.result)
        .bind(&row.result_summary)
        .bind(&row.error)
        .bind(&row.created_at)
        .bind(&row.started_at)
        .bind(&row.finished_at)
        .bind(row.announced as i64)
        .bind(row.tool_calls)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn set_announced(&self, id: &str) -> Result<()> {
        sqlx::query("UPDATE background_tasks SET announced = 1 WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Mark tasks that were queued/running when the process stopped as
    /// interrupted. They cannot be resumed (their in-process future is gone).
    pub async fn mark_in_flight_interrupted(&self) -> Result<u64> {
        let res = sqlx::query(
            r#"
            UPDATE background_tasks
            SET status = 'interrupted',
                finished_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
                error = CASE WHEN error = '' THEN '服务重启，任务已中断' ELSE error END
            WHERE status IN ('queued', 'running')
            "#,
        )
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected())
    }

    pub async fn list_by_conv(&self, conv_id: &str, limit: i64) -> Result<Vec<BackgroundTaskRow>> {
        let rows = sqlx::query(
            r#"
            SELECT id, user_id, conv_id, kind, objective, context, status,
                   result, result_summary, error, created_at, started_at,
                   finished_at, announced, tool_calls
            FROM background_tasks
            WHERE conv_id = ?
            ORDER BY created_at DESC
            LIMIT ?
            "#,
        )
        .bind(conv_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| BackgroundTaskRow {
                id: r.get("id"),
                user_id: r.get("user_id"),
                conv_id: r.get("conv_id"),
                kind: r.get("kind"),
                objective: r.get("objective"),
                context: r.get("context"),
                status: r.get("status"),
                result: r.get("result"),
                result_summary: r.get("result_summary"),
                error: r.get("error"),
                created_at: r.get("created_at"),
                started_at: r.get("started_at"),
                finished_at: r.get("finished_at"),
                announced: r.get::<i64, _>("announced") != 0,
                tool_calls: r.get("tool_calls"),
            })
            .collect())
    }
}
