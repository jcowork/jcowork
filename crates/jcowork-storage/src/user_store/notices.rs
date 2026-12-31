//! Persist task notifications in the same SQLite transaction as the project.
use super::UserStore;
use anyhow::Result;
use sqlx::SqlitePool;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ProjectNotice {
    pub id: String,
    pub owner: String,
    pub project: String,
    pub task: String,
    pub recipient: String,
    pub kind: String,
    pub due: String,
    pub run_at: i64,
    pub expires: i64,
}
pub struct NoticePlan {
    pub task: String,
    pub replace_assignment: bool,
    pub replace_reminder: bool,
    pub jobs: Vec<ProjectNotice>,
}

pub(super) async fn migrate(pool: &SqlitePool) -> Result<()> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS project_notices(
        id TEXT PRIMARY KEY, owner TEXT NOT NULL, project TEXT NOT NULL,
        task TEXT NOT NULL, recipient TEXT NOT NULL, kind TEXT NOT NULL,
        due TEXT NOT NULL, run_at INTEGER NOT NULL, expires INTEGER NOT NULL,
        attempts INTEGER NOT NULL DEFAULT 0, sent INTEGER,
        FOREIGN KEY(owner,project) REFERENCES projects(owner,id) ON DELETE CASCADE
    )",
    )
    .execute(pool)
    .await?;
    sqlx::query("CREATE INDEX IF NOT EXISTS project_notices_ready ON project_notices(run_at) WHERE sent IS NULL").execute(pool).await?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS project_notices_task ON project_notices(owner,project,task)",
    )
    .execute(pool)
    .await?;
    Ok(())
}

impl UserStore {
    pub async fn project_write(
        &self,
        user: &str,
        id: &str,
        revision: i64,
        summary: &str,
        body: &str,
        plan: Option<&NoticePlan>,
        sharing: Option<&super::shares::ShareChange>,
    ) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let result = if revision == 1 {
            sqlx::query(
                "INSERT INTO projects(owner,id,revision,summary,body,updated_at)
                VALUES(?,?,1,?,?,unixepoch()) ON CONFLICT(owner,id) DO NOTHING",
            )
            .bind(user)
            .bind(id)
            .bind(summary)
            .bind(body)
            .execute(&mut *tx)
            .await?
        } else {
            sqlx::query(
                "UPDATE projects SET revision=?,summary=?,body=?,updated_at=unixepoch()
                WHERE owner=? AND id=? AND revision=?",
            )
            .bind(revision)
            .bind(summary)
            .bind(body)
            .bind(user)
            .bind(id)
            .bind(revision - 1)
            .execute(&mut *tx)
            .await?
        };
        if result.rows_affected() != 1 {
            return Ok(false);
        }
        if let Some(change) = sharing {
            change.apply(&mut tx, user, id).await?;
        }
        if let Some(plan) = plan {
            sqlx::query("DELETE FROM project_notices WHERE owner=? AND project=? AND task=? AND sent IS NULL
                AND ((kind='assignment' AND ?) OR (kind='reminder' AND ?))")
                .bind(user).bind(id).bind(&plan.task).bind(plan.replace_assignment).bind(plan.replace_reminder).execute(&mut *tx).await?;
            for j in &plan.jobs {
                sqlx::query("INSERT INTO project_notices(id,owner,project,task,recipient,kind,due,run_at,expires)
                    SELECT ?,?,?,?,?,?,?,?,? WHERE NOT EXISTS(
                      SELECT 1 FROM project_notices WHERE owner=? AND project=? AND task=? AND recipient=?
                      AND kind='reminder' AND due=? AND sent IS NOT NULL AND ?='reminder')")
                    .bind(&j.id).bind(user).bind(id).bind(&plan.task).bind(&j.recipient).bind(&j.kind).bind(&j.due).bind(j.run_at).bind(j.expires)
                    .bind(user).bind(id).bind(&plan.task).bind(&j.recipient).bind(&j.due).bind(&j.kind).execute(&mut *tx).await?;
            }
        }
        tx.commit().await?;
        Ok(true)
    }
    pub async fn ready_project_notices(&self, now: i64) -> Result<Vec<ProjectNotice>> {
        sqlx::query("DELETE FROM project_notices WHERE sent IS NULL AND expires<=?")
            .bind(now)
            .execute(&self.pool)
            .await?;
        Ok(sqlx::query_as("SELECT n.* FROM project_notices n JOIN users u ON u.id=n.owner
            WHERE u.deleted_at IS NULL AND n.sent IS NULL AND n.run_at<=? ORDER BY n.run_at LIMIT 50")
            .bind(now).fetch_all(&self.pool).await?)
    }
    pub async fn claim_project_notice(&self, id: &str, now: i64) -> Result<bool> {
        // A crashed sender leaves a short lease. Retries reuse the original Feishu UUID.
        let r=sqlx::query("UPDATE project_notices SET run_at=?+90,attempts=attempts+1 WHERE id=? AND sent IS NULL
            AND run_at<=? AND expires>? AND EXISTS(SELECT 1 FROM users WHERE id=project_notices.owner AND deleted_at IS NULL)")
            .bind(now).bind(id).bind(now).bind(now).execute(&self.pool).await?;
        Ok(r.rows_affected() == 1)
    }
    pub async fn finish_project_notice(&self, id: &str, delivered: bool) -> Result<()> {
        let sql = if delivered {
            "UPDATE project_notices SET sent=unixepoch() WHERE id=?"
        } else {
            "DELETE FROM project_notices WHERE id=? AND sent IS NULL"
        };
        sqlx::query(sql).bind(id).execute(&self.pool).await?;
        Ok(())
    }
    pub async fn retry_project_notice(&self, id: &str) -> Result<()> {
        sqlx::query(
            "UPDATE project_notices SET run_at=unixepoch()+min(1800,60*(1 << min(5,attempts-1)))
            WHERE id=? AND sent IS NULL",
        )
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}
