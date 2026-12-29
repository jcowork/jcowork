//! Per-turn project board access. Project IDs come from the authenticated user's
//! store, never from model arguments or retrieved documents.
use super::*;
use jcowork_tools::base::{Tool, ToolContext};

use jcowork_llm::provider::ChatMessage;

#[derive(Default)]
struct Previous {
    text: String,
    // A successful write is stronger evidence than an assistant's prose.
    saved: Vec<(String, String, String)>,
    confirmation: bool,
}

fn recent(history: &[ChatMessage]) -> Vec<Previous> {
    let start = history
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, m)| m.role == "user")
        .nth(5)
        .map_or(0, |(i, _)| i);
    let mut turns = Vec::new();
    let mut calls = BTreeSet::new();
    for m in &history[start..] {
        if m.role == "user" {
            calls.clear();
            turns.push(Previous {
                text: m.content.clone(),
                ..Default::default()
            });
            continue;
        }
        let Some(turn) = turns.last_mut() else {
            continue;
        };
        if m.role == "assistant" {
            for call in m.tool_calls.iter().flatten() {
                if call.function.name == "project_tasks" {
                    calls.insert(call.id.as_str());
                }
            }
            turn.confirmation = ["确认", "是否", "对吗", "是吗", "吗？", "吗?"]
                .iter()
                .any(|w| m.content.contains(w));
        } else if m.role == "tool"
            && m.tool_call_id
                .as_deref()
                .is_some_and(|id| calls.contains(id))
        {
            if let Ok(v) = serde_json::from_str::<Value>(&m.content) {
                if let (Some(name), Some(id)) = (v["project"].as_str(), v["taskId"].as_str()) {
                    turn.saved
                        .push((name.into(), string(&v, "projectId").into(), id.into()));
                }
            }
        }
    }
    turns.reverse();
    turns
}

fn affirmative(s: &str) -> bool {
    matches!(
        s.trim().trim_end_matches(['。', '！', '!', '.']),
        "是" | "是的"
            | "对"
            | "对的"
            | "没错"
            | "确认"
            | "确定"
            | "可以"
            | "好"
            | "好的"
            | "确认修改"
            | "就这样"
            | "yes"
    )
}

fn edit_text(s: &str) -> bool {
    [
        "负责人",
        "截止",
        "到期",
        "改为",
        "改成",
        "改到",
        "改下",
        "改一下",
        "修改",
        "调整",
        "设置",
        "设为",
        "进度",
        "优先级",
        "标记",
        "完成",
        "延期",
        "分配",
        "指派",
        "跟进",
        "阶段",
        "描述",
        "工时",
        "开始日期",
        "里程碑",
        "P0",
        "P1",
        "P2",
        "P3",
    ]
    .iter()
    .any(|word| s.contains(word))
}

// Only carry context through uninterrupted edits in this conversation.
// A different topic, project, multiple targets or deleted task ends the chain.
fn continuation<'a>(
    rows: &'a [Summary],
    scope: Option<&str>,
    history: &[Previous],
    text: &str,
    req: &Request,
) -> Result<Option<(&'a Summary, Option<String>, String)>> {
    if !matches!(req.action.as_str(), "update" | "list") || history.is_empty() {
        return Ok(None);
    }
    let confirming = affirmative(text);
    let mut prior = history;
    let mut edit = text;
    if confirming {
        let last = &history[0];
        ensure!(
            last.confirmation && last.saved.is_empty() && edit_text(&last.text),
            "没有待确认的任务修改，请说明需要更新的内容"
        );
        edit = &last.text;
        prior = &history[1..];
    }
    if !edit_text(edit) {
        return Ok(None);
    }
    let names = |s: &str| mentions(s, rows.iter().map(|p| p.name.as_str()));
    let current = names(edit);
    ensure!(current.len() <= 1, "本轮涉及多个项目，请指定一个项目");
    if !current.is_empty() && !req.project.is_empty() {
        ensure!(current.contains(req.project.trim()), "本轮项目与请求不一致");
    }
    let selected = scope
        .map(|id| resolve(rows, Some(id), edit, req.project.trim()))
        .transpose()?;
    let mut context = edit.to_owned();
    for turn in prior {
        let referenced = names(&turn.text);
        if let Some(row) = selected {
            if referenced.iter().any(|name| *name != row.name)
                || turn
                    .saved
                    .iter()
                    .any(|(name, id, _)| name != &row.name || (!id.is_empty() && id != &row.id))
            {
                break;
            }
        }
        ensure!(referenced.len() <= 1, "上轮涉及多个项目，请明确项目名称");
        if turn.saved.is_empty()
            && referenced.is_empty()
            && !edit_text(&turn.text)
            && !["待办", "代办", "任务"]
                .iter()
                .any(|w| turn.text.contains(w))
        {
            break;
        }
        if let Some((project, project_id, task_id)) = turn.saved.first() {
            if !current.is_empty() && !current.contains(project.as_str()) {
                break;
            }
            ensure!(turn.saved.len() == 1, "上轮操作了多个任务，请明确任务标题");
            let row = resolve(rows, scope, project, req.project.trim())?;
            ensure!(
                project_id.is_empty() || project_id == &row.id,
                "原项目已变化，请重新选择项目"
            );
            return Ok(Some((row, Some(task_id.clone()), context)));
        }
        context.push('\n');
        context.push_str(&turn.text);
        if !referenced.is_empty() || scope.is_some() && !edit_text(&turn.text) {
            if !current.is_empty() && current != referenced {
                break;
            }
            let row = resolve(rows, scope, &turn.text, req.project.trim())?;
            return Ok(Some((row, None, context)));
        }
    }
    if confirming && !current.is_empty() {
        return Ok(Some((
            resolve(rows, scope, edit, req.project.trim())?,
            None,
            edit.to_owned(),
        )));
    }
    Ok(None)
}

struct Board {
    history: Vec<Previous>,
    state: AppState,
    actor: String,
    scope: Option<String>,
    message: String,
}

impl AppState {
    pub fn project_task_tool(
        &self,
        actor: &str,
        scope: Option<&str>,
        message: &str,
        history: &[ChatMessage],
    ) -> Arc<dyn Tool> {
        Arc::new(Board {
            history: recent(history),
            state: self.clone(),
            actor: actor.into(),
            scope: scope.map(str::to_owned),
            message: message.into(),
        })
    }
}

#[derive(Deserialize)]
struct Summary {
    id: String,
    name: String,
    archived: bool,
}

// Discard a shorter name only when that occurrence is contained in a longer
// match. "星河二期" and "星河、星河二期" must resolve differently.
fn mentions<'a>(text: &str, names: impl Iterator<Item = &'a str>) -> BTreeSet<&'a str> {
    let mut spans = vec![];
    for name in names.filter(|n| !n.is_empty()) {
        for (start, _) in text.match_indices(name) {
            let end = start + name.len();
            if name.starts_with(|c: char| c.is_ascii_alphanumeric())
                && text[..start].ends_with(|c: char| c.is_ascii_alphanumeric())
                || name.ends_with(|c: char| c.is_ascii_alphanumeric())
                    && text[end..].starts_with(|c: char| c.is_ascii_alphanumeric())
            {
                continue;
            }
            // A fragment within a quoted title is not an explicit reference.
            let before = &text[..start];
            let after = &text[end..];
            let quoted_fragment = [
                ('「', '」'),
                ('“', '”'),
                ('《', '》'),
                ('【', '】'),
                ('"', '"'),
            ]
            .iter()
            .any(|&(l, r)| {
                (before.ends_with(l) && !after.starts_with(r) && after.contains(r))
                    || (after.starts_with(r) && !before.ends_with(l) && before.contains(l))
            });
            if !quoted_fragment {
                spans.push((start, end, name));
            }
        }
    }
    spans.sort_unstable_by_key(|&(a, b, _)| (a, std::cmp::Reverse(b)));
    let mut last = 0;
    let mut found = BTreeSet::new();
    for (_, end, name) in spans {
        if end > last {
            found.insert(name);
            last = end;
        }
    }
    found
}

fn resolve<'a>(
    rows: &'a [Summary],
    scope: Option<&str>,
    message: &str,
    requested: &str,
) -> Result<&'a Summary> {
    let names = mentions(message, rows.iter().map(|p| p.name.as_str()));
    ensure!(names.len() <= 1, "本轮提到多个项目，请一次指定一个项目");
    let named = names.first().copied();
    let row = if let Some(id) = scope {
        let current = rows.iter().find(|p| p.id == id).context("当前项目不存在")?;
        ensure!(
            named.is_none_or(|name| name == current.name),
            "消息中的项目与当前项目不一致，请切换项目后重试"
        );
        current
    } else {
        let name = named.context("请在本条消息中写明左侧项目全名，或先选中项目")?;
        let mut matching = rows.iter().filter(|p| p.name == name);
        let row = matching.next().context("项目不存在")?;
        ensure!(
            matching.next().is_none(),
            "存在同名项目，请在任务对话中先选中具体项目"
        );
        row
    };
    ensure!(
        requested.is_empty() || requested == row.name,
        "项目名称不匹配，请核对完整项目名"
    );
    ensure!(!row.archived, "项目已归档");
    Ok(row)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    action: String,
    #[serde(default)]
    project: String,
    #[serde(default)]
    target: String,
    #[serde(default)]
    changes: serde_json::Map<String, Value>,
}

fn command(p: &Project, message: &str, req: Request) -> Result<Action> {
    let creating = req.action == "create";
    let deleting = req.action == "delete";
    ensure!(
        creating || deleting || req.action == "update",
        "无效任务操作"
    );
    let mut task = if creating {
        ensure!(req.target.is_empty(), "新增只需设置 changes.title");
        Task {
            status: "todo".into(),
            priority: "P2".into(),
            ..Default::default()
        }
    } else {
        let target = req.target.trim();
        ensure!(!target.is_empty(), "请指定原任务完整标题");
        let named = mentions(message, p.tasks.iter().map(|t| t.title.as_str()));
        let mut matches = p
            .tasks
            .iter()
            .filter(|t| t.title == target || t.id == target);
        let old = matches
            .next()
            .context("没有匹配的任务，请核对原任务完整标题")?;
        ensure!(
            matches.next().is_none(),
            "有多个同名任务，请先列出任务并指定任务 ID"
        );
        ensure!(
            (target == old.title && named.contains(target))
                || (target == old.id && message.contains(target)),
            "请在本条指令中明确指定原任务标题或 ID"
        );
        old.clone()
    };
    let data = if deleting {
        let lower = message.replace(&task.title, "").to_lowercase();
        let lower: String = lower.split_whitespace().collect();
        ensure!(
            lower.contains("删除")
                || lower.contains("删掉")
                || lower.contains("删去")
                || lower.contains("移除")
                || lower.contains("去掉")
                || lower.contains("清除")
                || lower.contains("delete")
                || lower.contains("remove"),
            "请明确指定删除操作"
        );
        ensure!(
            ![
                "不要",
                "别删",
                "不删",
                "不移除",
                "不想删",
                "勿删",
                "不要移除",
                "别移除",
                "不能删",
                "如何删",
                "怎么删",
                "是否删",
                "能否删",
                "don't",
                "don’t",
                "donot",
                "howto"
            ]
            .iter()
            .any(|word| lower.contains(word)),
            "请明确确认要删除的任务"
        );
        ensure!(
            message
                .match_indices(req.target.trim())
                .any(|(start, name)| {
                    let tail = &message[start + name.len()..];
                    tail.is_empty()
                        || !tail.starts_with(char::is_alphanumeric)
                        || [
                            "任务",
                            "待办",
                            "代办",
                            "这条",
                            "这个",
                            "这一项",
                            "从",
                            "删",
                            "移除",
                            "去掉",
                            "清除",
                            "吧",
                            "了",
                        ]
                        .iter()
                        .any(|word| tail.starts_with(word))
                }),
            "请用引号标明要删除的完整任务标题"
        );
        ensure!(req.changes.is_empty(), "删除时不要传修改内容");
        json!({"id":task.id})
    } else {
        ensure!(!req.changes.is_empty(), "请提供要设置的字段");
        let mut fields = json!(task);
        for (k, v) in &req.changes {
            match k.as_str() {
                "owner" => {
                    let name = v.as_str().context("请提供负责人姓名")?.trim();
                    if name.is_empty() {
                        fields[k] = json!("");
                    } else {
                        let mut members =
                            p.members.iter().filter(|m| m.name == name || m.id == name);
                        let m = members.next().context("负责人不在项目成员中")?;
                        ensure!(members.next().is_none(), "项目成员同名，请核实成员 ID");
                        fields[k] = json!(m.id);
                    }
                }
                "title" | "description" | "priority" | "stage" | "status" | "progress"
                | "start" | "due" | "estimate" | "milestone" => fields[k] = v.clone(),
                _ => bail!("不支持修改字段 {k}"),
            }
        }
        let previous = task.status;
        task = serde_json::from_value(fields)?;
        task.title = task.title.trim().into();
        ensure!(
            !p.tasks.iter().any(|t| t.id != task.id
                && t.title == task.title
                && (creating || req.changes.contains_key("title"))),
            "已存在同名任务，请核对后再操作"
        );
        if !req.changes.contains_key("status") && req.changes.contains_key("progress") {
            if task.progress == 100 {
                task.status = "closed".into();
            } else if matches!(task.status.as_str(), "todo" | "closed") {
                task.status = if task.progress == 0 { "todo" } else { "doing" }.into();
            }
        } else if previous == "closed"
            && task.status != "closed"
            && !req.changes.contains_key("progress")
        {
            task.progress = 0;
        }
        json!(task)
    };
    Ok(Action {
        id: p.id.clone(),
        rev: p.rev,
        action: if deleting { "deleteTask" } else { "task" }.into(),
        data,
    })
}

#[async_trait::async_trait]
impl Tool for Board {
    fn name(&self) -> &str {
        "project_tasks"
    }
    fn description(&self) -> &str {
        "管理左侧项目看板的任务/待办项/代办项。projects 查项目，list 查任务和成员。create 新增，update 修改，delete 仅在用户明确要求时删除。支持连续补充和肯定答复，目标不唯一时先澄清。"
    }
    fn parameters(&self) -> Value {
        json!({"type":"object","additionalProperties":false,"required":["action"],"properties":{
            "action":{"type":"string","enum":["projects","list","create","update","delete"]},
            "project":{"type":"string","description":"当前或连续追问中已明确的完整项目名称，选中项目时可省略"},
            "target":{"type":"string","description":"原任务完整标题，连续修改同一任务可省略，删除时必须明确标题，重名时使用用户提供的任务 ID"},
            "changes":{"type":"object","additionalProperties":false,"description":"仅填写用户指定的新增或修改字段，新增必填 title","properties":{
                "title":{"type":"string"},"description":{"type":"string"},"owner":{"type":"string","description":"项目成员全名，空字符串取消负责人"},
                "priority":{"type":"string","enum":["P0","P1","P2","P3"]},"stage":{"type":"string"},
                "status":{"type":"string","enum":["todo","doing","blocked","review","closed"]},
                "progress":{"type":"integer","minimum":0,"maximum":100},"estimate":{"type":"integer","minimum":0},
                "start":{"type":"string","description":"YYYY-MM-DD"},"due":{"type":"string","description":"YYYY-MM-DD"},
                "milestone":{"type":"boolean"}
            }}
        }})
    }
    async fn execute(&self, args: &str, ctx: &ToolContext) -> Result<String> {
        let mut req: Request = serde_json::from_str(args)?;
        let user = &ctx.user_id;
        let rows = self
            .state
            .user_store
            .project_list(user)
            .await?
            .iter()
            .map(|s| serde_json::from_str::<Summary>(s))
            .collect::<Result<Vec<_>, _>>()?;
        if req.action == "projects" {
            let names: Vec<_> = rows
                .iter()
                .filter(|r| !r.archived && self.scope.as_ref().is_none_or(|id| *id == r.id))
                .map(|r| &r.name)
                .collect();
            return Ok(json!({"projects":names}).to_string());
        }
        let scope = self.scope.as_deref();
        if scope.is_some() {
            if matches!(
                req.project.trim(),
                "当前项目" | "本项目" | "这个项目" | "该项目" | "current"
            ) {
                req.project.clear();
            }
            resolve(&rows, scope, &self.message, req.project.trim())?;
        }
        let context = continuation(&rows, scope, &self.history, &self.message, &req)?;
        let (row, last_id, mut evidence) = match context {
            Some(c) => c,
            None => (
                resolve(&rows, scope, &self.message, req.project.trim())?,
                None,
                self.message.clone(),
            ),
        };
        let p = load(&self.state, user, &row.id).await?;
        ensure!(p.name == row.name && !p.archived, "项目已变更，请重新核对");
        if req.action == "list" {
            return Ok(json!({"project":p.name,"members":p.members,"tasks":p.tasks}).to_string());
        }
        if req.action == "update" {
            let named = |text: &str| mentions(text, p.tasks.iter().map(|t| t.title.as_str()));
            let instruction = if affirmative(&self.message) {
                self.history
                    .first()
                    .context("缺少待确认的修改")?
                    .text
                    .as_str()
            } else {
                &self.message
            };
            let explicit = named(instruction);
            if !explicit.is_empty() {
                evidence = instruction.to_owned();
                if explicit.len() == 1 && req.target.is_empty() {
                    req.target = explicit.first().unwrap().to_string();
                }
            } else if let Some(id) = last_id {
                let task = p
                    .tasks
                    .iter()
                    .find(|t| t.id == id)
                    .context("上一条任务不存在，请重新指定")?;
                ensure!(
                    req.target.is_empty() || req.target == id || req.target == task.title,
                    "目标与上一条任务不一致，请指明任务标题"
                );
                req.target = id.clone();
                evidence = id;
            } else if evidence != self.message {
                let targets = named(&evidence);
                ensure!(
                    targets.len() == 1,
                    "无法唯一确定上文任务，请指明完整任务标题"
                );
                if req.target.is_empty() {
                    req.target = targets.first().unwrap().to_string();
                }
            }
        }
        let cmd = command(&p, &evidence, req)?;
        let Json(saved) = save(&self.state, user, &self.actor, cmd)
            .await
            .map_err(|(_, Json(e))| anyhow::anyhow!("{}", string(&e, "error")))?;
        let event = saved["history"]
            .as_array()
            .and_then(|h| h.last())
            .context("缺少任务记录")?;
        let task = saved["tasks"]
            .as_array()
            .and_then(|ts| ts.iter().find(|t| t["id"] == event["task"]));
        Ok(json!({"project":p.name,"projectId":p.id,"result":event["text"],"taskId":event["task"],"savedTask":task,"notification":saved["notification"]}).to_string())
    }
}
