use super::*;
use chrono::{FixedOffset, NaiveDate, Utc};
use jcowork_storage::user_store::notices::{NoticePlan, ProjectNotice};
use std::time::Duration;

fn active(t: &Task) -> bool {
    !t.owner.is_empty() && t.status != "closed" && t.progress < 100
}
fn window(due: &str) -> Result<(i64, i64)> {
    let day = NaiveDate::parse_from_str(due, "%Y-%m-%d")?;
    let midnight = day
        .and_hms_opt(0, 0, 0)
        .context("截止日期无效")?
        .and_local_timezone(FixedOffset::east_opt(8 * 3600).unwrap())
        .single()
        .context("截止日期无效")?
        .timestamp();
    Ok((midnight - 15 * 3600, midnight))
}
pub(super) fn plan(
    user: &str,
    p: &Project,
    old: Option<&Task>,
    t: &Task,
    now: i64,
) -> Result<NoticePlan> {
    let assigned = old.is_none_or(|o| o.owner != t.owner);
    let reset = assigned || old.is_none_or(|o| o.due != t.due || active(o) != active(t));
    let mut out = NoticePlan {
        task: t.id.clone(),
        replace_assignment: assigned || !active(t),
        replace_reminder: reset || !active(t),
        jobs: vec![],
    };
    if !active(t) {
        return Ok(out);
    }
    let job = |kind: &str, run_at: i64, expires: i64| ProjectNotice {
        id: uid(),
        owner: user.into(),
        project: p.id.clone(),
        task: t.id.clone(),
        recipient: t.owner.clone(),
        kind: kind.into(),
        due: t.due.clone(),
        run_at,
        expires,
    };
    if assigned {
        out.jobs.push(job("assignment", now, now + 86400));
    }
    if reset && !t.due.is_empty() {
        let (at, end) = window(&t.due)?;
        // Don't deliver two messages together for a task assigned after 09:00.
        let at = if assigned && now >= at && now < end {
            now + ((end-now)/2).clamp(30,3600)
        } else {
            at.max(now)
        };
        if at < end {
            out.jobs.push(job("reminder", at, end))
        }
    }
    Ok(out)
}

fn message(p: &Project, t: &Task, reminder: bool) -> String {
    let heading = if reminder {
        "任务提醒 · 明天到期"
    } else {
        "新任务 · 请你负责"
    };
    let mut body = format!(
        "【{heading}】\n项目：{}\n任务：{}\n优先级：{}\n截止日期：{}",
        p.name,
        t.title,
        t.priority,
        if t.due.is_empty() {
            "未设置"
        } else {
            &t.due
        }
    );
    if reminder {
        body.push_str(&format!(
            "\n当前进度：{}% · {}\n请及时完成并更新任务状态。",
            t.progress,
            status(&t.status)
        ));
    }
    if !t.description.trim().is_empty() {
        body.push_str("\n说明：");
        body.push_str(jcowork_tools::base::truncate_str(
            t.description.trim(),
            3000,
        ));
    }
    if t.url.starts_with("https://") {
        body.push_str(&format!("\n{}", t.url))
    }
    body
}

fn current<'a>(p: &'a Project, j: &ProjectNotice, now: i64) -> Option<&'a Task> {
    if p.archived || now >= j.expires || now < j.run_at {
        return None;
    }
    p.tasks.iter().find(|t| {
        t.id == j.task
            && active(t)
            && t.owner == j.recipient
            && (j.kind == "assignment" || t.due == j.due)
    })
}

async fn send(api: &Feishu, p: &Project, t: &Task, j: &ProjectNotice) -> Result<bool> {
    let reminder = j.kind == "reminder";
    if reminder && !t.remote.is_empty() {
        let data = api
            .get(&format!("/task/v2/tasks/{}", ident(&t.remote)?), &[])
            .await?;
        let remote = &data["task"];
        ensure!(remote.is_object(), "飞书任务不可用");
        if completed(remote) {
            return Ok(false);
        }
        ensure!(
            remote["status"] == "todo"
                || remote["completed_at"] == "0"
                || remote["completed_at"] == 0,
            "无法核实飞书完成状态"
        );
        if let Some(due) = remote["due"]["timestamp"].as_str() {
            if due != "0" && due != task_payload(p, t)?["due"]["timestamp"] {
                return Ok(false);
            }
        }
    }
    let text = message(p, t, reminder);
    api.project_request(reqwest::Method::POST,"/im/v1/messages?receive_id_type=open_id",
        json!({"receive_id":t.owner,"msg_type":"text","content":json!({"text":text}).to_string(),"uuid":j.id})).await?;
    Ok(true)
}

// Caller holds the same per-account lock as project mutations.
pub(super) async fn deliver(state: &AppState, j: &ProjectNotice) -> Result<bool> {
    let db = &state.user_store;
    let now = Utc::now().timestamp();
    if !db.claim_project_notice(&j.id, now).await? {
        return Ok(false);
    }
    let result = tokio::time::timeout(Duration::from_secs(12), async {
        let p = load(state, &j.owner, &j.project).await?;
        let Some(t) = current(&p, j, now) else {
            return Ok(false);
        };
        let api = Feishu::for_user(state, &j.owner).await?;
        send(&api, &p, t, j).await
    })
    .await
    .map_err(|_| anyhow::anyhow!("飞书通知超时"))
    .and_then(|x| x);
    match result {
        Ok(sent) => {
            db.finish_project_notice(&j.id, sent).await?;
            Ok(sent)
        }
        Err(e) => {
            db.retry_project_notice(&j.id).await?;
            Err(e)
        }
    }
}

pub fn start(state: AppState) {
    tokio::spawn(async move {
        loop {
            match state
                .user_store
                .ready_project_notices(Utc::now().timestamp())
                .await
            {
                Ok(jobs) => {
                    for j in jobs {
                        let _guard = project_guard(&j.owner).await;
                        if let Err(e) = deliver(&state, &j).await {
                            tracing::warn!(notice=%j.id,"项目通知待重试: {e}");
                        }
                    }
                }
                Err(e) => tracing::warn!("项目通知读取失败: {e}"),
            }
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    });
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn feishu_direct_message_and_remote_completion() -> Result<()> {
        use axum::{
            routing::{get, post},
            Router,
        };
        let now = window("2030-01-03")?.0;
        let mut t = Task {
            id: "a".into(),
            owner: "ou_test".into(),
            due: "2030-01-03".into(),
            title: "交付".into(),
            status: "doing".into(),
            ..Default::default()
        };
        let p = Project {
            name: "演示".into(),
            tasks: vec![t.clone()],
            ..Default::default()
        };
        let jobs = plan("me", &p, None, &t, now - 1000)?.jobs;
        assert_eq!(jobs.len(), 2);
        assert!(current(&p, &jobs[1], now - 1).is_none());
        assert!(current(&p, &jobs[1], now).is_some());
        assert!(plan("me", &p, Some(&t), &t, now)?.jobs.is_empty());
        let mock = Router::new()
            .route(
                "/im/v1/messages",
                post(
                    |Query(q): Query<BTreeMap<String, String>>, Json(v): Json<Value>| async move {
                        assert_eq!(q["receive_id_type"], "open_id");
                        assert_eq!(v["receive_id"], "ou_test");
                        assert!(!string(&v, "uuid").is_empty());
                        assert!(string(&v, "content").contains("交付"));
                        Json(json!({"code":0}))
                    },
                ),
            )
            .route(
                "/task/v2/tasks/guid",
                get(|| async { Json(json!({"code":0,"data":{"task":{"status":"done"}}})) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let api = Feishu {
            base: format!("http://{}", listener.local_addr()?),
            http: reqwest::Client::builder().no_proxy().build()?,
            token: "mock".into(),
        };
        let worker = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        assert!(send(&api, &p, &t, &jobs[0]).await?);
        assert!(send(&api, &p, &t, &jobs[1]).await?);
        t.remote = "guid".into();
        assert!(!send(&api, &p, &t, &jobs[1]).await?);
        worker.abort();
        t.progress = 100;
        assert!(plan("me", &p, None, &t, now)?.jobs.is_empty());
        Ok(())
    }
}
