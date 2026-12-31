//! Shared project workspaces. Feishu recipients only receive explicitly
//! dispatched tasks or reports, never access to the owner's document tree.
mod chat_tasks;
pub(crate) mod sharing;
pub(super) mod notices;
use super::{knowledge::Feishu, AppState, AuthUser};
use anyhow::{bail, ensure, Context, Result};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Extension, Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, LazyLock},
};
use tokio::sync::Mutex;
use uuid::Uuid;

type Api = Result<Json<Value>, (StatusCode, Json<Value>)>;
fn fail(e: impl std::fmt::Display) -> (StatusCode, Json<Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"error":e.to_string()})),
    )
}
fn uid() -> String {
    Uuid::new_v4().to_string()
}
fn ident(s: &str) -> Result<&str> {
    ensure!(
        !s.is_empty()
            && s.len() < 160
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
        "无效标识"
    );
    Ok(s)
}
fn string<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}
fn dates(start: &str, end: &str) -> Result<()> {
    for s in [start, end] {
        if !s.is_empty() {
            chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").context("日期格式错误")?;
        }
    }
    ensure!(end.is_empty() || start <= end, "结束日期不能早于开始日期");
    Ok(())
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
struct Contact {
    id: String,
    name: String,
    role: String,
}
#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
struct Task {
    id: String,
    title: String,
    description: String,
    owner: String,
    stage: String,
    priority: String,
    start: String,
    due: String,
    progress: u8,
    status: String,
    depends: Vec<String>,
    milestone: bool,
    remote: String,
    url: String,
    estimate: u32,
}
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Project {
    id: String,
    rev: i64,
    name: String,
    goal: String,
    start: String,
    due: String,
    archived: bool,
    members: Vec<Contact>,
    #[serde(alias = "group", deserialize_with = "read_groups")]
    groups: Vec<Contact>,
    bases: Vec<String>,
    tasks: Vec<Task>,
    history: Vec<Value>,
}
// Old projects stored a nullable single "group". Save only "groups" on the next edit.
fn read_groups<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Contact>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Groups {
        Many(Vec<Contact>),
        One(Option<Contact>),
    }
    Ok(match Groups::deserialize(d)? {
        Groups::Many(groups) => groups,
        Groups::One(group) => group.into_iter().collect(),
    })
}

impl Project {
    fn group(&self, id: &str) -> Result<&Contact> {
        if id.is_empty() && self.groups.len() == 1 {
            return Ok(&self.groups[0]);
        }
        self.groups.iter().find(|g| g.id == id).context("请选择已绑定的工作群")
    }

    fn bind_groups(&mut self, groups: Vec<Contact>) -> Result<Vec<Contact>> {
        let mut added = vec![];
        for g in groups {
            ensure!(ident(&g.id)?.starts_with("oc_") && !g.name.trim().is_empty(), "请选择飞书群");
            if !self.groups.iter().any(|old| old.id == g.id) {
                self.groups.push(g.clone());
                added.push(g);
            }
        }
        ensure!(!added.is_empty(), "所选工作群已绑定或为空");
        Ok(added)
    }

    fn summary(&self) -> Value {
        json!({"id":self.id,"rev":self.rev,"name":self.name,"archived":self.archived,"due":self.due,"total":self.tasks.len(),"closed":self.tasks.iter().filter(|t|t.status=="closed").count()})
    }
    fn validate(&self) -> Result<()> {
        ensure!(
            !self.name.trim().is_empty() && self.name.len() <= 300,
            "请填写项目名称"
        );
        dates(&self.start, &self.due)?;
        let tasks: BTreeMap<_, _> = self.tasks.iter().map(|t| (t.id.as_str(), t)).collect();
        ensure!(tasks.len() == self.tasks.len(), "重复任务");
        let mut links: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        let mut remaining = BTreeMap::new();
        let mut ready = vec![];
        for t in &self.tasks {
            ensure!(
                !t.title.trim().is_empty() && t.title.len() <= 450,
                "请填写任务标题（最多 150 个汉字）"
            );
            ensure!(
                t.owner.is_empty() || self.members.iter().any(|m| m.id == t.owner),
                "负责人必须是项目成员"
            );
            ensure!(
                matches!(t.priority.as_str(), "P0" | "P1" | "P2" | "P3"),
                "优先级无效"
            );
            ensure!(
                matches!(
                    t.status.as_str(),
                    "todo" | "doing" | "blocked" | "review" | "closed"
                ) && t.progress <= 100,
                "任务状态或进度无效"
            );
            dates(&t.start, &t.due)?;
            for dep in &t.depends {
                let parent = tasks.get(dep.as_str()).context("前置任务不存在")?;
                ensure!(
                    t.status != "closed" || parent.status == "closed",
                    "请先关闭前置任务，或先重开依赖此任务的后续任务"
                );
                links.entry(dep).or_default().push(&t.id);
            }
            remaining.insert(t.id.as_str(), t.depends.len());
            if t.depends.is_empty() {
                ready.push(t.id.as_str())
            }
        }
        let mut visited = 0;
        while let Some(id) = ready.pop() {
            visited += 1;
            for child in links.get(id).into_iter().flatten() {
                let n = remaining.get_mut(child).context("无效依赖")?;
                *n -= 1;
                if *n == 0 {
                    ready.push(*child)
                }
            }
        }
        ensure!(visited == tasks.len(), "任务依赖不能形成循环");
        Ok(())
    }
}
pub(crate) async fn list(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
) -> Api {
    let rows = state
        .user_store
        .project_list(&user.user_id)
        .await
        .map_err(fail)?;
    let items = rows
        .iter()
        .map(|s| serde_json::from_str::<Value>(s))
        .collect::<Result<Vec<_>, _>>()
        .map_err(fail)?;
    Ok(Json(json!(items)))
}
pub(super) async fn chat_bases(state: &AppState, user: &str, id: &str) -> Result<Vec<String>> {
    Ok(chat_project(state, user, id).await?.1)
}
pub(super) async fn chat_project(
    state: &AppState,
    user: &str,
    id: &str,
) -> Result<(String, Vec<String>)> {
    let p = load(state, user, ident(id)?).await?;
    ensure!(!p.archived, "项目已归档");
    Ok((p.name, p.bases))
}
async fn load(state: &AppState, user: &str, id: &str) -> Result<Project> {
    let raw = state
        .user_store
        .project_read(user, id)
        .await?
        .context("找不到项目")?;
    Ok(serde_json::from_str(&raw)?)
}
pub(crate) async fn read(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
    Path(id): Path<String>,
) -> Api {
    let project = load(&state, &user.user_id, &id).await.map_err(fail)?;
    sharing::view(&state, &user.user_id, &project).await
}

#[derive(Deserialize)]
pub(crate) struct Directory {
    kind: String,
    #[serde(default)]
    parent: String,
    #[serde(default)]
    page: String,
}
pub(crate) async fn directory(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
    Query(q): Query<Directory>,
) -> Api {
    let api = Feishu::for_user(&state, &user.user_id)
        .await
        .map_err(fail)?;
    if q.kind == "scope" {
        return scoped_page(&api, &q.page).await.map(Json).map_err(fail);
    }
    let parent = if q.parent.is_empty() {
        "0"
    } else {
        ident(&q.parent).map_err(fail)?
    };
    let mut args = vec![("page_size", "50"), ("user_id_type", "open_id")];
    if !q.page.is_empty() {
        args.push(("page_token", &q.page))
    }
    let (url, key) = match q.kind.as_str() {
        "groups" => ("/im/v1/chats".to_string(), "chat_id"),
        "groupMembers" => (format!("/im/v1/chats/{parent}/members"), "member_id"),
        "departments" => {
            args.push(("department_id_type", "open_department_id"));
            (
                format!("/contact/v3/departments/{parent}/children"),
                "open_department_id",
            )
        }
        "members" => {
            args.extend([
                ("department_id_type", "open_department_id"),
                ("department_id", parent),
            ]);
            ("/contact/v3/users/find_by_department".to_owned(), "open_id")
        }
        _ => return Err(fail("目录类型错误")),
    };
    if q.kind == "groupMembers" {
        args.retain(|(k, _)| *k != "user_id_type");
        args.push(("member_id_type", "open_id"))
    }
    let data = directory_get(&api, &q.kind, &url, &args)
        .await
        .map_err(fail)?;
    let items = entries(&data, key);
    Ok(Json(
        json!({"items":items,"next":if data["has_more"]==true{string(&data,"page_token")}else{""}}),
    ))
}

fn permission_hint(kind: &str, body: &Value) -> String {
    let fallback = match kind {
        "members" => "contact:user.base:readonly",
        "departments" => "contact:department.base:readonly",
        "groupMembers" => "im:chat.members:read",
        "groups" => "im:chat:readonly",
        _ => "contact:contact.base:readonly",
    };
    let wanted = body["error"]["permission_violations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v["subject"].as_str())
        .find(|s| {
            s.starts_with(if kind.starts_with("group") {
                "im:"
            } else {
                "contact:"
            }) && s.contains("read")
                && s.len() < 85
        });
    let code = body["code"].as_i64().unwrap_or(403);
    if code == 40004 {
        return "所选部门不在飞书应用的通讯录授权范围内，请选择其他部门或从工作群添加。".into();
    }
    let label = match kind {
        "groups" => "群列表",
        "groupMembers" => "群成员",
        "members" => "联系人",
        "departments" => "部门",
        _ => "通讯录",
    };
    format!(
        "飞书未授权读取{label}（{code}）。请管理员检查 {} 和可见范围，发布应用后重试。",
        wanted.unwrap_or(fallback)
    )
}

async fn directory_get(
    api: &Feishu,
    kind: &str,
    path: &str,
    args: &[(&str, &str)],
) -> Result<Value> {
    let response = api
        .http
        .get(format!("{}{path}", api.base))
        .bearer_auth(&api.token)
        .query(args)
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("连接飞书失败，请稍后重试"))?;
    let status = response.status();
    let body = response.json::<Value>().await.unwrap_or(Value::Null);
    let code = body["code"].as_i64().unwrap_or(-1);
    if status.as_u16() == 403 || matches!(code, 99991672 | 99991663 | 99991679) {
        bail!("{}", permission_hint(kind, &body))
    }
    ensure!(
        status.is_success() && code == 0,
        "飞书读取失败（HTTP {}，错误码 {}），请稍后重试",
        status.as_u16(),
        code
    );
    Ok(body["data"].clone())
}

// Fetch every page before merging, so a failed read cannot leave a partial roster.
async fn import_members(api: &Feishu, groups: &[Contact], members: &mut Vec<Contact>) -> Result<usize> {
    let mut known: BTreeSet<String> = members.iter().map(|m| m.id.clone()).collect();
    let mut added = Vec::new();
    for group in groups {
        let url = format!("/im/v1/chats/{}/members", ident(&group.id)?);
        let mut tokens = BTreeSet::new();
        let mut page = String::new();
        loop {
            let mut args = vec![("page_size", "50"), ("member_id_type", "open_id")];
            if !page.is_empty() {
                args.push(("page_token", &page));
            }
            let data = directory_get(api, "groupMembers", &url, &args)
                .await.map_err(|e| anyhow::anyhow!("{} 导入失败：{e}", group.name))?;
            ensure!(data["items"].is_array(), "{} 群成员列表异常", group.name);
            for item in entries(&data, "member_id") {
                let id = string(&item, "id");
                if id.starts_with("ou_") && ident(id).is_ok() && known.insert(id.to_owned()) {
                    added.push(Contact {
                        id: id.to_owned(),
                        name: string(&item, "name").to_owned(),
                        role: "项目成员".into(),
                    });
                }
            }
            if data["has_more"] != true {
                break;
            }
            page = string(&data, "page_token").to_owned();
            ensure!(!page.is_empty() && tokens.insert(page.clone()), "{} 群成员分页异常", group.name);
        }
    }
    let count = added.len();
    members.extend(added);
    Ok(count)
}

fn entries(data: &Value, key: &str) -> Vec<Value> {
    data["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| {
            let id = string(v, key);
            if id.is_empty() || v["status"]["is_resigned"] == true || v["chat_mode"] == "p2p" {
                return None;
            }
            let name = string(v, "name");
            Some(json!({"id":id,"name":if name.is_empty(){id}else{name}}))
        })
        .collect()
}

// The root department is not accessible to apps with partial contact scopes.
// Start from Feishu's authorized user and department IDs, then resolve names.
async fn scoped_page(api: &Feishu, page: &str) -> Result<Value> {
    let mut args = vec![
        ("page_size", "50"),
        ("department_id_type", "open_department_id"),
        ("user_id_type", "open_id"),
    ];
    if !page.is_empty() {
        args.push(("page_token", page))
    }
    let scope = directory_get(api, "scope", "/contact/v3/scopes", &args).await?;
    let mut items = Vec::new();
    let mut departments = Vec::new();
    let mut warnings = vec![];
    for (kind, field, key, path) in [
        ("members", "user_ids", "open_id", "/contact/v3/users/batch"),
        (
            "departments",
            "department_ids",
            "open_department_id",
            "/contact/v3/departments/batch",
        ),
    ] {
        let ids = scope[field]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>();
        for chunk in ids.chunks(50) {
            let mut params = vec![
                ("user_id_type", "open_id"),
                ("department_id_type", "open_department_id"),
            ];
            params.extend(chunk.iter().map(|id| (field, *id)));
            match directory_get(api, kind, path, &params).await {
                Ok(data) => {
                    if kind == "members" {
                        items.extend(entries(&data, key))
                    } else {
                        departments.extend(entries(&data, key))
                    }
                }
                Err(e) => warnings.push(e.to_string()),
            }
        }
    }
    Ok(
        json!({"items":items,"departments":departments,"warnings":warnings,"next":if scope["has_more"]==true{string(&scope,"page_token")}else{""}}),
    )
}

impl Feishu {
    async fn project_request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Value,
    ) -> Result<Value> {
        let response = self
            .http
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await?;
        let v: Value = response.json().await.context("飞书响应异常")?;
        ensure!(v["code"] == 0, "飞书 {}：{}", v["code"], v["msg"]);
        Ok(v["data"].clone())
    }
}
fn task_payload(p: &Project, t: &Task) -> Result<Value> {
    let mut v = json!({"summary":format!("【{}】{}",p.name,t.title),"description":t.description,
 "due":{"timestamp":"0","is_all_day":false}});
    if !t.due.is_empty() {
        let day = chrono::NaiveDate::parse_from_str(&t.due, "%Y-%m-%d")?;
        let millis = day
            .and_hms_opt(0, 0, 0)
            .context("日期错误")?
            .and_utc()
            .timestamp_millis();
        v["due"] = json!({"timestamp":millis.to_string(),"is_all_day":true});
    }
    Ok(v)
}

// Patch only changed fields: editing a title must never reopen a task
// that an assignee already completed in Feishu.
fn task_patch(p: &Project, old: &Task, new: &Task) -> Result<Value> {
    let values = task_payload(p, new)?;
    let mut task = json!({});
    let mut fields = vec![];
    for (key, changed) in [
        ("summary", old.title != new.title),
        ("description", old.description != new.description),
        ("due", old.due != new.due),
    ] {
        if changed {
            fields.push(key);
            task[key] = values[key].clone()
        }
    }
    if (old.status == "closed") != (new.status == "closed") {
        fields.push("completed_at");
        task["completed_at"] = json!(if new.status == "closed" {
            chrono::Utc::now().timestamp_millis().to_string()
        } else {
            "0".into()
        });
    }
    Ok(json!({"task":task,"update_fields":fields}))
}

#[derive(Deserialize)]
pub(crate) struct Action {
    #[serde(default)]
    id: String,
    #[serde(default)]
    rev: i64,
    action: String,
    #[serde(default)]
    data: Value,
}
static LOCKS: LazyLock<dashmap::DashMap<String, Arc<Mutex<()>>>> = LazyLock::new(Default::default);
pub(super) async fn project_guard(user: &str) -> tokio::sync::OwnedMutexGuard<()> {
    let lock = LOCKS.entry(user.to_owned()).or_default().clone();
    lock.lock_owned().await
}
pub(crate) async fn change(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
    Json(cmd): Json<Action>,
) -> Api {
    save(&state, &user.user_id, &user.username, cmd).await
}

async fn save(state: &AppState, viewer: &str, actor: &str, cmd: Action) -> Api {
    let store = &state.user_store;
    let owner = if cmd.action == "create" {
        viewer.to_owned()
    } else {
        store.project_owner(viewer, &cmd.id).await.map_err(fail)?.id
    };
    let user = owner.as_str();
    let is_owner = user == viewer;
    let _guard = project_guard(user).await;
    let mut p = if cmd.action == "create" {
        Project {
            id: uid(),
            ..Default::default()
        }
    } else {
        // Recheck access after taking the creator's lock, including queued writes.
        let creator = store.project_owner(viewer, &cmd.id).await.map_err(fail)?;
        if creator.id != owner
            || (!is_owner
                && !matches!(
                    cmd.action.as_str(),
                    "edit" | "task" | "deleteTask" | "note" | "leave"
                ))
        {
            return Err(sharing::forbidden(&format!(
                "仅项目创建者 {} 可执行此操作",
                creator.username
            )));
        }
        load(state, user, &cmd.id).await.map_err(fail)?
    };
    if p.rev != cmd.rev {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({"error":"项目有新改动，请刷新后重试"})),
        ));
    }
    let current = store
        .project_collaborators(user, &p.id)
        .await
        .map_err(fail)?;
    if cmd.action == "delete" {
        if !p.archived || string(&cmd.data, "name") != p.name {
            return Err(fail("请先归档项目，并输入完整项目名称确认删除"));
        }
        if !store
            .delete_archived_project(user, &p.id, p.rev)
            .await
            .map_err(fail)?
        {
            return Err(fail("项目已变更，请刷新"));
        }
        sharing::notify(user, &p.id, &current, None, true);
        return Ok(Json(json!({"deleted":true})));
    }
    if p.archived && !matches!(cmd.action.as_str(), "restore" | "unshare" | "leave") {
        return Err(fail("请先恢复已归档项目"));
    }
    let deleting = cmd.action == "deleteTask";
    let schedule = matches!(cmd.action.as_str(), "task" | "sync");
    let old = p
        .tasks
        .iter()
        .find(|t| t.id == string(&cmd.data, "id"))
        .cloned();
    let invalidate = matches!(cmd.action.as_str(), "archive" | "unlinkBase");
    let leaving = cmd.action == "leave";
    let mut sharing_change = None;
    let (event, task) = if matches!(cmd.action.as_str(), "share" | "unshare" | "leave") {
        let (text, change) = sharing::prepare(state, user, viewer, &cmd, &current)
            .await
            .map_err(fail)?;
        sharing_change = Some(change);
        (text, String::new())
    } else {
        apply(state, user, &mut p, cmd).await.map_err(fail)?
    };
    p.validate().map_err(fail)?;
    let plan = if deleting {
        Some(jcowork_storage::user_store::notices::NoticePlan {
            task: task.clone(),
            replace_assignment: true,
            replace_reminder: true,
            jobs: vec![],
        })
    } else if schedule {
        let t = p
            .tasks
            .iter()
            .find(|t| t.id == task)
            .ok_or_else(|| fail("任务不存在"))?;
        Some(
            notices::plan(user, &p, old.as_ref(), t, chrono::Utc::now().timestamp())
                .map_err(fail)?,
        )
    } else {
        None
    };
    p.rev += 1;
    p.history.push(
        json!({"at":chrono::Utc::now().timestamp_millis(),"text":event,"task":task,"actor":actor}),
    );
    let raw = serde_json::to_string(&p).map_err(fail)?;
    let ok = state
        .user_store
        .project_write(
            user,
            &p.id,
            p.rev,
            &p.summary().to_string(),
            &raw,
            plan.as_ref(),
            sharing_change.as_ref(),
        )
        .await
        .map_err(fail)?;
    if !ok {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({"error":"项目已更新，请刷新"})),
        ));
    }
    sharing::notify(user, &p.id, &current, sharing_change.as_ref(), invalidate);
    if leaving {
        return Ok(Json(json!({"left":true})));
    }
    let Json(mut response) = sharing::view(state, viewer, &p).await?;
    if let Some(job) = plan
        .as_ref()
        .and_then(|plan| plan.jobs.iter().find(|j| j.kind == "assignment"))
    {
        response["notification"] = match notices::deliver(state, job).await {
            Ok(true) => json!("sent"),
            Ok(false) => json!("pending"),
            Err(e) => {
                tracing::warn!(notice=%job.id,"项目通知待重试: {e}");
                json!("pending")
            }
        };
    }
    Ok(Json(response))
}

fn completed(remote:&Value)->bool{
    remote["status"]=="done" || remote["completed_at"].as_i64().unwrap_or(0)>0 ||
        string(remote,"completed_at").parse::<i64>().unwrap_or(0)>0
}
async fn apply(
    state: &AppState,
    user: &str,
    p: &mut Project,
    c: Action,
) -> Result<(String, String)> {
    let d = c.data;
    let get = |k: &str| string(&d, k);
    let mut key = get("id").to_owned();
    let note = get("note").trim();
    let event = match c.action.as_str() {
        "create" | "edit" => {
            p.name = get("name").trim().into();
            p.goal = get("goal").into();
            p.start = get("start").into();
            p.due = get("due").into();
            if c.action == "create" {
                "创建项目"
            } else {
                "更新项目设置"
            }
            .into()
        }
        "archive" => {
            ensure!(
                p.tasks.iter().all(|t| t.status == "closed"),
                "还有未关闭的任务"
            );
            p.archived = true;
            "归档项目".into()
        }
        "restore" => {
            p.archived = false;
            "恢复项目".into()
        }
        "member" => {
            let person: Contact = serde_json::from_value(d.clone())?;
            ensure!(ident(&person.id)?.starts_with("ou_") && !person.name.is_empty(), "请从飞书选择联系人");
            key.clear();
            let text = format!("设置成员 {} · {}", person.name, person.role);
            p.members.retain(|m| m.id != person.id);
            p.members.push(person);
            text
        }
        "group" | "syncGroup" => {
            let syncing = c.action == "syncGroup";
            let groups = if syncing {
                vec![p.group(&key)?.clone()]
            } else {
                let incoming = match d.get("groups") {
                    Some(list) => serde_json::from_value(list.clone())?,
                    None => vec![serde_json::from_value(d.clone())?],
                };
                p.bind_groups(incoming)?
            };
            key.clear();
            let names = groups.iter().map(|g| g.name.as_str()).collect::<Vec<_>>().join("、");
            let mut text = format!("{}工作群 {}", if syncing { "同步" } else { "绑定" }, names);
            if syncing || d["importMembers"] != false {
                let api = Feishu::for_user(state, user).await?;
                let count = import_members(&api, &groups, &mut p.members).await?;
                text.push_str(&format!("，新增 {count} 位项目成员"));
            }
            text
        }
        "removeMember" => {
            ensure!(
                !p.tasks.iter().any(|t| t.owner == key),
                "请先转交成员名下的任务"
            );
            let i = p
                .members
                .iter()
                .position(|m| m.id == key)
                .context("成员不存在")?;
            key.clear();
            format!("移除成员 {}", p.members.remove(i).name)
        }
        "unlinkGroup" => {
            let group = p.group(&key)?.clone();
            p.groups.retain(|g| g.id != group.id);
            key.clear();
            format!("解除工作群关联 {}", group.name)
        }
        "base" | "unlinkBase" => {
            let name = get("name");
            p.bases.retain(|x| x != name);
            if c.action == "base" {
                ensure!(
                    !name.is_empty() && !name.contains(['/', '\\']) && name != "." && name != "..",
                    "名称无效"
                );
                let root = std::path::Path::new(&state.data_dir)
                    .join(user)
                    .join("workspace");
                let path = jcowork_storage::FileStore::new(root)
                    .validate_path_public(&format!("知识库/{name}"))?;
                ensure!(path.is_dir(), "知识库不存在");
                p.bases.push(name.into());
                format!("关联知识库 {name}")
            } else {
                format!("解除知识库关联 {name}")
            }
        }
        "deleteTask" => {
            let i = p.tasks.iter().position(|t| t.id == key).context("任务不存在")?;
            ensure!(p.tasks[i].remote.is_empty(), "任务已委派到飞书，不能直接删除");
            ensure!(!p.tasks.iter().any(|t| t.depends.contains(&key)), "请先解除其他任务对此任务的依赖");
            format!("删除任务「{}」", p.tasks.remove(i).title)
        }
        "task" => {
            let mut t: Task = serde_json::from_value(d.clone())?;
            t.title = t.title.trim().into();
            t.remote.clear();
            t.url.clear();
            if t.status == "closed" {
                t.progress = 100
            }
            if t.status == "todo" {
                t.progress = 0
            }
            let i = p.tasks.iter().position(|x| x.id == key);
            let mut event = if key.is_empty() {
                key = uid();
                t.id = key.clone();
                format!("新增任务「{}」", t.title)
            } else {
                let old = &p.tasks[i.context("任务不存在")?];
                t.remote = old.remote.clone();
                t.url = old.url.clone();
                ensure!(
                    t.remote.is_empty() || t.owner == old.owner,
                    "已委派的飞书任务不能直接更换负责人"
                );
                format!(
                    "更新「{}」 · {}% → {}% · {}",
                    t.title,
                    old.progress,
                    t.progress,
                    status(&t.status)
                )
            };
            if let Some(m) = p.members.iter().find(|m| m.id == t.owner) {
                event.push_str(&format!(" · {}", m.name))
            }
            if !note.is_empty() {
                event.push_str(&format!("\n{note}"))
            }
            if let Some(i) = i {
                let old = std::mem::replace(&mut p.tasks[i], t);
                p.validate()?;
                let new = &p.tasks[i];
                if !new.remote.is_empty()
                    && (old.title != new.title
                        || old.description != new.description
                        || old.due != new.due
                        || (old.status == "closed") != (new.status == "closed"))
                {
                    let patch = task_patch(p, &old, new)?;
                    let path = format!("/task/v2/tasks/{}", ident(&new.remote)?);
                    Feishu::for_user(state, user)
                        .await?
                        .project_request(reqwest::Method::PATCH, &path, patch)
                        .await?;
                }
            } else {
                p.tasks.push(t)
            }
            event
        }
        "delegate" | "sync" => {
            let i = p
                .tasks
                .iter()
                .position(|t| t.id == key)
                .context("任务不存在")?;
            let t = &p.tasks[i];
            let api = Feishu::for_user(state, user).await?;
            if c.action == "delegate" {
                ensure!(
                    t.remote.is_empty() && t.status != "closed" && !t.owner.is_empty(),
                    "请选择未委派的任务并指定负责人"
                );
                let mut v = task_payload(p, t)?;
                if t.due.is_empty() {
                    v.as_object_mut().unwrap().remove("due");
                }
                v["members"] = json!([{"id":t.owner,"type":"user","role":"assignee"}]);
                v["client_token"] = json!(t.id);
                let reply = api
                    .project_request(
                        reqwest::Method::POST,
                        "/task/v2/tasks?user_id_type=open_id",
                        v,
                    )
                    .await?;
                let remote = &reply["task"];
                let guid = ident(string(remote, "guid"))?;
                let t = &mut p.tasks[i];
                t.remote = guid.into();
                t.url = string(remote, "url").into();
                format!("已委派「{}」到飞书", t.title)
            } else {
                let reply = api
                    .get(&format!("/task/v2/tasks/{}", ident(&t.remote)?), &[])
                    .await?;
                let remote = &reply["task"];
                ensure!(remote.is_object(), "飞书任务不可用");
                let closed = completed(remote);
                let t = &mut p.tasks[i];
                if closed {
                    t.status = "closed".into();
                    t.progress = 100
                } else if t.status == "closed" {
                    t.status = "doing".into();
                    t.progress = 0
                }
                format!("同步飞书完成状态「{}」 · {}", t.title, status(&t.status))
            }
        }
        "report" | "remind" => {
            let (kind, to, who) = if c.action == "report" {
                let g = p.group(get("groupId"))?;
                ("chat_id", &g.id, &g.name)
            } else {
                let t = p.tasks.iter().find(|t| t.id == key).context("任务不存在")?;
                let m = p
                    .members
                    .iter()
                    .find(|m| m.id == t.owner)
                    .context("请先指定负责人")?;
                ("open_id", &m.id, &m.name)
            };
            ensure!(!note.is_empty() && note.len() <= 12000, "消息为空或过长");
            let path = format!("/im/v1/messages?receive_id_type={kind}");
            let body = json!({"receive_id":to,"msg_type":"text","content":json!({"text":note}).to_string()});
            Feishu::for_user(state, user)
                .await?
                .project_request(reqwest::Method::POST, &path, body)
                .await?;
            format!("已向 {who} 发送飞书消息\n{note}")
        }
        "note" => {
            ensure!(!note.is_empty(), "请输入跟进内容");
            note.into()
        }
        _ => bail!("未知操作"),
    };
    Ok((event, key))
}
fn status(s: &str) -> &str {
    match s {
        "todo" => "待开始",
        "doing" => "进行中",
        "blocked" => "受阻",
        "review" => "待验收",
        "closed" => "已关闭",
        _ => "未知",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn remote_patch_preserves_unrelated_fields() {
        let p = Project::default();
        let t = Task {
            title: "Old".into(),
            status: "doing".into(),
            ..Default::default()
        };
        let mut changed = t.clone();
        changed.title = "New".into();
        let patch = task_patch(&p, &t, &changed).unwrap();
        assert_eq!(patch["update_fields"], json!(["summary"]));
        assert!(patch["task"].get("completed_at").is_none());
        changed.status = "closed".into();
        let reopen = task_patch(&p, &changed, &t).unwrap();
        assert_eq!(reopen["task"]["completed_at"], "0");
    }
    #[test]
    fn dependency_rules() {
        let mut p = Project {
            name: "Example".into(),
            ..Default::default()
        };
        let a = Task {
            id: "a".into(),
            title: "A".into(),
            status: "todo".into(),
            priority: "P1".into(),
            ..Default::default()
        };
        let b = Task {
            id: "b".into(),
            depends: vec!["a".into()],
            ..a.clone()
        };
        p.tasks = vec![a, b];
        assert!(p.validate().is_ok());
        p.tasks[0].depends.push("b".into());
        assert!(p.validate().is_err());
        p.tasks[0].depends.clear();
        p.tasks[1].status = "closed".into();
        assert!(p.validate().is_err());
        p.tasks[0].status = "closed".into();
        assert!(p.validate().is_ok());
        p.tasks[1].owner = "unknown".into();
        assert!(p.validate().is_err());
    }
}

#[cfg(test)]
mod directory_tests {
    use super::*;

    #[test]
    fn legacy_group_and_explicit_recipients() -> Result<()> {
        let mut p: Project = serde_json::from_value(json!({"group":{"id":"oc_old","name":"旧群"}}))?;
        assert_eq!(p.group("")?.id, "oc_old");
        let new = Contact { id: "oc_new".into(), name: "新群".into(), ..Default::default() };
        let added = p.bind_groups(vec![p.groups[0].clone(), new.clone(), new])?;
        assert_eq!(added.len(), 1);
        let stored = json!(p);
        assert!(stored.get("group").is_none());
        let restored: Project = serde_json::from_value(stored)?;
        assert_eq!(restored.groups.len(), 2);
        assert!(restored.group("").is_err());
        assert!(restored.group("oc_unknown").is_err());
        assert_eq!(restored.group("oc_new")?.name, "新群");
        assert!(serde_json::from_value::<Project>(json!({"group":null}))?.groups.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn import_paged_groups_preserves_roles_and_is_atomic() -> Result<()> {
        use axum::{routing::get, Router};
        let svc = Router::new().route("/im/v1/chats/{id}/members", get(
            |Path(id): Path<String>, Query(q): Query<BTreeMap<String, String>>| async move {
                assert_eq!(q["member_id_type"], "open_id");
                let data = match (id.as_str(), q.get("page_token").map(String::as_str)) {
                    ("oc_a", None) => json!({"has_more":true,"page_token":"p2","items":[
                        {"member_id":"ou_old","name":"旧成员"},{"member_id":"ou_a","name":"甲"}]}),
                    ("oc_a", Some("p2")) => json!({"items":[{"member_id":"ou_b","name":"乙"}]}),
                    ("oc_b", _) => json!({"items":[{"member_id":"ou_b"},{"member_id":"ou_c","name":"丙"},
                        {"member_id":"bot_1"},{"member_id":"ou_left","status":{"is_resigned":true}}]}),
                    ("oc_loop", _) => json!({"items":[],"has_more":true,"page_token":"same"}),
                    _ => return Json(json!({"code":99991672})),
                };
                Json(json!({"code":0,"data":data}))
            },
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let api = Feishu {
            base: format!("http://{}", listener.local_addr()?),
            http: reqwest::Client::builder().no_proxy().build()?,
            token: "mock".into(),
        };
        let worker = tokio::spawn(async move { axum::serve(listener, svc).await.unwrap() });
        let group = |id: &str| Contact { id: id.into(), name: id.into(), ..Default::default() };
        let mut members = vec![Contact { id: "ou_old".into(), name: "原名".into(), role: "经理".into() }];
        for invalid in ["oc_denied", "oc_loop"] {
            assert!(import_members(&api, &[group("oc_a"),group(invalid)], &mut members).await.is_err());
            assert_eq!(members.len(), 1);
        }
        let groups = [group("oc_a"),group("oc_b")];
        assert_eq!(import_members(&api, &groups, &mut members).await?, 3);
        assert_eq!(import_members(&api, &groups, &mut members).await?, 0);
        assert_eq!(members[0].role, "经理");
        assert_eq!(members[0].name, "原名");
        assert_eq!(members[2].name, "乙");
        assert_eq!(members[3].role, "项目成员");
        worker.abort();
        Ok(())
    }

    #[tokio::test]
    async fn limited_scope_resolves_people_without_root_department() {
        use axum::{routing::get, Router};
        let svc = Router::new()
            .route("/contact/v3/scopes", get(|| async {
                Json(json!({"code":0,"data":{"user_ids":["ou_1"],"department_ids":["od-2"],"has_more":true,"page_token":"next"}}))
            }))
            .route("/contact/v3/users/batch", get(|Query(q):Query<BTreeMap<String,String>>| async move {
                assert_eq!(q["user_ids"],"ou_1");
                Json(json!({"code":0,"data":{"items":[{"open_id":"ou_1","name":"Example"}]}}))
            }))
            .route("/contact/v3/departments/batch", get(|| async {
                (StatusCode::FORBIDDEN, Json(json!({"code":40004})))
            }));
        let sock = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = Feishu {
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            base: format!("http://{}", sock.local_addr().unwrap()),
            token: "fixture".into(),
        };
        let task = tokio::spawn(async move { axum::serve(sock, svc).await.unwrap() });
        let page = scoped_page(&api, "").await.unwrap();
        assert_eq!(page["items"][0]["name"], "Example");
        assert_eq!(page["next"], "next");
        assert!(page["warnings"][0].as_str().unwrap().contains("授权范围"));
        task.abort();
    }
}
