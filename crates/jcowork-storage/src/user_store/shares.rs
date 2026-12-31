//! Project ACLs are independent of Feishu assignees and group membership.
use super::UserStore;
use anyhow::{Result, ensure};
use serde::Serialize;
use sqlx::{Sqlite, SqlitePool, Transaction};

#[derive(sqlx::FromRow, Serialize)]
pub struct Account {
    pub id: String,
    pub username: String,
}

pub(super) async fn migrate(pool: &SqlitePool) -> Result<()> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS project_shares(
        owner_id TEXT NOT NULL, project_id TEXT NOT NULL,
        user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        role TEXT NOT NULL DEFAULT 'collaborator' CHECK(role='collaborator'),
        created_at INTEGER NOT NULL DEFAULT (unixepoch()), created_by TEXT NOT NULL,
        PRIMARY KEY(owner_id,project_id,user_id),
        CHECK(owner_id<>user_id AND created_by=owner_id),
        FOREIGN KEY(owner_id,project_id) REFERENCES projects(owner,id) ON DELETE CASCADE
    )",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS project_shares_user ON project_shares(user_id,project_id)",
    )
    .execute(pool)
    .await?;
    Ok(())
}

pub enum ShareChange {
    Grant(Vec<String>),
    Remove(String),
}

impl ShareChange {
    pub(super) async fn apply(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        owner: &str,
        project: &str,
    ) -> Result<()> {
        match self {
            Self::Grant(ids) => {
                for id in ids {
                    let result = sqlx::query(
                        "INSERT INTO project_shares(owner_id,project_id,user_id,created_by)
                        SELECT ?,?,id,? FROM users WHERE id=? AND deleted_at IS NULL",
                    )
                    .bind(owner)
                    .bind(project)
                    .bind(owner)
                    .bind(id)
                    .execute(&mut **tx)
                    .await?;
                    ensure!(result.rows_affected() == 1, "账号不可用，请刷新后重试");
                }
            }
            Self::Remove(id) => {
                let result = sqlx::query(
                    "DELETE FROM project_shares WHERE owner_id=? AND project_id=? AND user_id=?",
                )
                .bind(owner)
                .bind(project)
                .bind(id)
                .execute(&mut **tx)
                .await?;
                ensure!(result.rows_affected() == 1, "共享已取消，请刷新");
            }
        }
        Ok(())
    }
}

// Use the authenticated viewer, never a client-supplied owner. Legacy project IDs
// are unique only within an owner, so ambiguous lookups must fail closed.
const VISIBLE: &str = " FROM projects p JOIN users u ON u.id=p.owner
    LEFT JOIN project_shares s ON s.owner_id=p.owner AND s.project_id=p.id AND s.user_id=?1
    WHERE u.deleted_at IS NULL AND (p.owner=?1 OR s.user_id IS NOT NULL)";

impl UserStore {
    pub async fn project_list(&self, viewer: &str) -> Result<Vec<String>> {
        let sql = format!("SELECT json_set(p.summary,'$.creator',u.username,'$.role',
            CASE WHEN p.owner=?1 THEN 'owner' ELSE s.role END) {VISIBLE} ORDER BY p.updated_at DESC");
        Ok(sqlx::query_scalar(&sql)
            .bind(viewer)
            .fetch_all(&self.pool)
            .await?)
    }

    pub async fn project_read(&self, viewer: &str, id: &str) -> Result<Option<String>> {
        let sql = format!("SELECT p.body {VISIBLE} AND p.id=?2 LIMIT 2");
        let mut rows = sqlx::query_scalar(&sql)
            .bind(viewer)
            .bind(id)
            .fetch_all(&self.pool)
            .await?;
        ensure!(rows.len() <= 1, "项目标识重复");
        Ok(rows.pop())
    }

    pub async fn project_owner(&self, viewer: &str, id: &str) -> Result<Account> {
        let sql = format!("SELECT u.id,u.username {VISIBLE} AND p.id=?2 LIMIT 2");
        let mut rows = sqlx::query_as(&sql)
            .bind(viewer)
            .bind(id)
            .fetch_all(&self.pool)
            .await?;
        ensure!(rows.len() == 1, "项目不存在或已取消共享");
        Ok(rows.remove(0))
    }

    pub async fn project_collaborators(&self, owner: &str, id: &str) -> Result<Vec<Account>> {
        Ok(sqlx::query_as(
            "SELECT u.id,u.username FROM project_shares s JOIN users u ON u.id=s.user_id
            WHERE s.owner_id=? AND s.project_id=? ORDER BY u.username",
        )
        .bind(owner)
        .bind(id)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn share_candidates(
        &self,
        owner: &str,
        id: &str,
        query: &str,
    ) -> Result<Vec<Account>> {
        // Private accounts require an exact match. Never return email, phone or login secrets.
        Ok(sqlx::query_as("SELECT id,username FROM users u WHERE deleted_at IS NULL AND id<>?1
            AND (username=?3 OR id=?3 OR (is_public=1 AND instr(lower(username),lower(?3))>0))
            AND NOT EXISTS(SELECT 1 FROM project_shares WHERE owner_id=?1 AND project_id=?2 AND user_id=u.id)
            ORDER BY username=?3 DESC,username LIMIT 20")
            .bind(owner).bind(id).bind(query).fetch_all(&self.pool).await?)
    }

    pub async fn delete_archived_project(&self, owner: &str, id: &str, rev: i64) -> Result<bool> {
        Ok(sqlx::query("DELETE FROM projects WHERE owner=? AND id=? AND revision=? AND json_extract(body,'$.archived')=1")
            .bind(owner).bind(id).bind(rev).execute(&self.pool).await?.rows_affected()==1)
    }
}
