use super::*;
use crate::router::projects;
use jcowork_tools::{
    base::{truncate_str, Tool, ToolContext},
    registry::ToolRegistry,
};
use std::time::Instant;

struct Documents {
    state: AppState,
    project: String,
    conv: String,
}
pub(crate) fn registry(state: AppState, project: String, conv: String) -> Arc<ToolRegistry> {
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(Documents {
        state,
        project,
        conv,
    }));
    Arc::new(registry)
}

fn fingerprint(data: Option<&[u8]>) -> Option<[u8; 32]> {
    use sha2::{Digest, Sha256};
    data.map(|bytes| Sha256::digest(bytes).into())
}
#[derive(Clone)]
struct Draft {
    id: String,
    path: String,
    action: String,
    content: String,
    owner: String,
    project: String,
    conv: String,
    created: Instant,
    before: Option<[u8; 32]>,
    remote: Option<String>,
}
static DRAFTS: LazyLock<dashmap::DashMap<String, Draft>> = LazyLock::new(Default::default);
pub(super) fn discard_base(user: &str, prefix: &str) {
    DRAFTS.retain(|_, d| d.owner != user || !d.path.starts_with(prefix));
}

impl Draft {
    fn visible(&self, user: &str, p: &str, c: &str, bases: &[String]) -> bool {
        self.owner == user
            && self.project == p
            && self.conv == c
            && self.created.elapsed().as_secs() < 1800
            && scope(&self.path, bases).is_ok()
    }
}
fn scope(path: &str, bases: &[String]) -> Result<()> {
    let parts: Vec<_> = path.split('/').collect();
    ensure!(
        parts.len() >= 3
            && parts[0] == ROOT
            && bases.iter().any(|b| b == parts[1])
            && supported(path),
        "仅可操作项目已关联知识库中的文档"
    );
    for part in parts {
        valid(part)?;
        ensure!(!part.starts_with('.'), "禁止隐藏路径");
    }
    Ok(())
}
pub(super) async fn checked(lib: &Library<'_>, path: &str, create: bool) -> Result<PathBuf> {
    let mut dest = lib.root();
    ensure!(fs::symlink_metadata(&dest).await?.is_dir(), "工作区不可用");
    for (i, part) in path.split('/').enumerate() {
        valid(part)?;
        dest.push(part);
        match fs::symlink_metadata(&dest).await {
            Ok(m) => ensure!(!m.is_symlink(), "不支持符号链接"),
            Err(e) if create && i >= 2 && e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(dest)
}
async fn snapshot(lib: &Library<'_>, path: &str) -> Result<Option<Vec<u8>>> {
    let file = checked(lib, path, true).await?;
    match fs::metadata(&file).await {
        Ok(m) => {
            ensure!(m.is_file() && m.len() <= LIMIT as u64, "文档不可用或过大");
            Ok(Some(fs::read(file).await?))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
fn editable(path: &str) -> bool {
    matches!(
        path.rsplit('.')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str(),
        "md" | "markdown" | "txt" | "csv" | "html" | "htm"
    )
}
async fn read(lib: &Library<'_>, path: &str) -> Result<String> {
    let file = checked(lib, path, false).await?;
    if editable(path) {
        return Ok(fs::read_to_string(file).await?);
    }
    WorkspaceIndex::cached(lib.data_dir, lib.user)
        .await?
        .get_content(path)
        .await?
        .context("尚未解析")
}
async fn link(lib: &Library<'_>, path: &str) -> Result<Option<String>> {
    let sources = lib.sources().await?;
    let target = fs::canonicalize(lib.root().join(path)).await.ok();
    for s in sources.values() {
        for (key, p) in &s.files {
            if p == path {
                let (kind, token) = s.roots().find(|(k, t)| *k == "docx" && *t == key)
                    .unwrap_or((&s.kind, &s.token));
                return Ok(Some(format!("{kind}:{token}:{key}")));
            }
            // Reject filesystem aliases of a linked document on case-insensitive volumes.
            if target.is_none() || p.to_lowercase() != path.to_lowercase() {
                continue;
            }
            if let Ok(actual) = fs::canonicalize(lib.root().join(p)).await {
                ensure!(target != Some(actual), "请用知识库中的准确路径")
            }
        }
    }
    Ok(None)
}
#[async_trait::async_trait]
impl Tool for Documents {
    fn name(&self) -> &str {
        "project_documents"
    }
    fn description(&self) -> &str {
        "只访问当前项目知识库。list 列出文件和库名，search 按关键词查文件名与正文，read 读取。create 新建本地文档，create_feishu 在该库绑定的飞书文档下或飞书空间根目录新建飞书文档（path 为知识库/库名/标题.md，content 为纯文本，最多 2000 字），save 保存完整正文，replace 精确替换唯一的 old 为 content，delete 删除本地文件。写操作只生成待确认预览，用户确认后才执行。飞书文档请用 replace 修改文本，append 在文末追加纯文本段落，段落间用空行。offset 是读取字符或列表结果偏移。"
    }
    fn parameters(&self) -> Value {
        json!({"type":"object","required":["action"],"properties":{
        "action":{"type":"string","enum":["list","search","read","create","create_feishu","save","replace","append","delete"]},"path":{"type":"string","description":"知识库/库名/文件名.md"},"query":{"type":"string"},"old":{"type":"string"},"content":{"type":"string"},"offset":{"type":"integer","minimum":0}
        }})
    }
    async fn execute(&self, args: &str, ctx: &ToolContext) -> Result<String> {
        let a: Value = serde_json::from_str(args)?;
        let action = field(&a, "action");
        let path = field(&a, "path");
        let offset = a["offset"].as_u64().unwrap_or(0) as usize;
        let user = &ctx.user_id;
        let bases = projects::chat_bases(&self.state, user, &self.project).await?;
        ensure!(!bases.is_empty(), "请先在项目中关联知识库");
        let owner = self
            .state
            .user_store
            .project_owner(user, &self.project)
            .await?;
        ensure!(
            owner.id == *user || matches!(action, "list" | "search" | "read"),
            "仅项目创建者 {} 可编辑知识库",
            owner.username
        );
        let lib = Library::new(&self.state, &owner.id);
        if matches!(action, "list" | "search") {
            let store = FileStore::new(lib.root());
            let mut hits = vec![];
            let mut skipped = 0;
            let query = field(&a, "query").to_lowercase();
            ensure!(action == "list" || !query.trim().is_empty(), "需要关键词");
            'bases: for b in &bases {
                valid(b)?;
                let dir = format!("{ROOT}/{b}");
                checked(&lib, &dir, false).await?;
                for name in store.list_dir_recursive(&dir).await? {
                    let p = format!("{dir}/{name}");
                    if scope(&p, &bases).is_err() {
                        continue;
                    }
                    let mut snippet = String::new();
                    if action == "search" {
                        if let Ok(body) = read(&lib, &p).await {
                            if let Some(line) =
                                body.lines().find(|l| l.to_lowercase().contains(&query))
                            {
                                snippet = truncate_str(line, 500).into();
                            }
                        } else {
                            skipped += 1;
                        }
                        if snippet.is_empty() && !name.to_lowercase().contains(&query) {
                            continue;
                        }
                    }
                    hits.push(json!({"path":p,"snippet":snippet}));
                    if hits.len() > offset.saturating_add(50) {
                        break 'bases;
                    }
                }
            }
            return Ok(json!({"bases":bases,"unreadable":skipped,"more":hits.len()>offset.saturating_add(50),"results":hits.into_iter().skip(offset).take(50).collect::<Vec<_>>()}).to_string());
        }
        scope(path, &bases)?;
        if action == "read" {
            let body = read(&lib, path).await?;
            return Ok(json!({"text":body.chars().skip(offset).take(12000).collect::<String>(),"length":body.chars().count()}).to_string());
        }
        ensure!(
            matches!(action, "save" | "create" | "create_feishu" | "replace" | "append" | "delete"),
            "操作无效"
        );
        let lock = lib.lock();
        let _guard = lock.lock().await;
        let before = snapshot(&lib, path).await?;
        ensure!(
            before.is_none() == matches!(action, "create" | "create_feishu"),
            "文件不存在或新建路径已占用"
        );
        let mut remote = link(&lib, path).await?;
        ensure!(
            remote.is_none() || matches!(action, "save" | "replace" | "append"),
            "飞书源文件请在飞书中删除"
        );
        let mut content = String::new();
        if action != "delete" {
            ensure!(editable(path), "仅支持编辑文本文件");
            content = a["content"].as_str().context("缺少正文")?.into();
            if action == "append" {
                let original = std::str::from_utf8(before.as_deref().context("文件不存在")?)?;
                content = format!(
                    "{}\n\n{}\n",
                    original.strip_suffix('\n').unwrap_or(original),
                    content.trim()
                );
            }
            if action == "replace" {
                let old = field(&a, "old");
                let original = std::str::from_utf8(before.as_deref().unwrap_or_default())?;
                ensure!(
                    !old.is_empty() && original.matches(old).count() == 1,
                    "请提供唯一的原文片段"
                );
                content = original.replacen(old, &content, 1)
            }
            ensure!(content.len() <= 2_000_000, "文档过大");
        }
        if action == "create_feishu" {
            let (title, source) = creation_source(&lib, path).await?;
            create::validate(title, &content)?;
            remote = Some(format!("{}:{}", source.kind, source.token));
        }
        DRAFTS.retain(|_, d| {
            d.created.elapsed().as_secs() < 1800
                && !(d.owner == *user
                    && d.conv == self.conv
                    && d.project == self.project
                    && d.path == path)
        });
        ensure!(
            DRAFTS.iter().filter(|d| d.owner == *user).count() < 10,
            "请先处理待确认文档"
        );
        let id = uuid::Uuid::new_v4().to_string();
        DRAFTS.insert(
            id.clone(),
            Draft {
                id,
                path: path.into(),
                action: action.into(),
                content,
                owner: user.clone(),
                project: self.project.clone(),
                conv: self.conv.clone(),
                created: Instant::now(),
                before: fingerprint(before.as_deref()),
                remote,
            },
        );
        Ok("已生成预览，等待用户在输入框上方确认，尚未执行。".into())
    }
}

#[derive(Deserialize)]
pub(crate) struct Browse {
    base: String,
    file: Option<String>,
}

// Return plain text only. Never issue a general workspace URL or grant the
// caller the creator's file tools, even for previewing a single document.
pub(crate) async fn browse(
    State(state): State<AppState>,
    Extension(u): Extension<AuthUser>,
    axum::extract::Path(id): axum::extract::Path<String>,
    Query(q): Query<Browse>,
) -> Api<Value> {
    let owner = state
        .user_store
        .project_owner(&u.user_id, &id)
        .await
        .map_err(error)?;
    let lib = Library::new(&state, &owner.id);
    let lock = lib.lock();
    let _library = lock.lock().await;
    let _guard = projects::project_guard(&owner.id).await;
    let bases = projects::chat_bases(&state, &u.user_id, &id)
        .await
        .map_err(error)?;
    if !bases.contains(&q.base) {
        return Err(projects::sharing::forbidden("未关联此知识库"));
    }
    valid(&q.base).map_err(error)?;
    let dir = format!("{ROOT}/{}", q.base);
    if let Some(file) = q.file {
        let path = format!("{dir}/{file}");
        scope(&path, &bases).map_err(error)?;
        let body = read(&lib, &path).await.map_err(error)?;
        return Ok(Json(json!({"text":body})));
    }
    checked(&lib, &dir, false).await.map_err(error)?;
    let files = FileStore::new(lib.root())
        .list_dir_recursive(&dir)
        .await
        .map_err(error)?;
    Ok(Json(json!(
        files
            .into_iter()
            .filter(|f| scope(&format!("{dir}/{f}"), &bases).is_ok())
            .collect::<Vec<_>>()
    )))
}

#[derive(Deserialize)]
pub(crate) struct Session {
    conv: String,
}
pub(crate) async fn drafts(
    State(state): State<AppState>,
    Extension(u): Extension<AuthUser>,
    axum::extract::Path(p): axum::extract::Path<String>,
    Query(q): Query<Session>,
) -> Api<Value> {
    let bases = projects::chat_bases(&state, &u.user_id, &p)
        .await
        .map_err(error)?;
    let items:Vec<_>=DRAFTS.iter().filter(|d|d.visible(&u.user_id,&p,&q.conv,&bases)).map(|d|json!({"id":d.id,"action":d.action,"path":d.path,"content":d.content,"remote":d.remote.is_some()})).collect();
    Ok(Json(json!({"bases":bases,"items":items})))
}
#[derive(Deserialize)]
pub(crate) struct Decision {
    id: String,
    conv: String,
    approve: bool,
}
pub(crate) async fn decide(
    State(state): State<AppState>,
    Extension(u): Extension<AuthUser>,
    axum::extract::Path(p): axum::extract::Path<String>,
    Json(q): Json<Decision>,
) -> Api<Value> {
    let owner = state
        .user_store
        .project_owner(&u.user_id, &p)
        .await
        .map_err(error)?;
    if owner.id != u.user_id {
        return Err(projects::sharing::forbidden("仅项目创建者可审批文档"));
    }
    let lib = Library::new(&state, &u.user_id);
    let lock = lib.lock();
    let _guard = lock.lock().await;
    let _project = projects::project_guard(&u.user_id).await;
    let bases = projects::chat_bases(&state, &u.user_id, &p)
        .await
        .map_err(error)?;
    let d = DRAFTS
        .get(&q.id)
        .filter(|d| d.visible(&u.user_id, &p, &q.conv, &bases))
        .map(|d| d.clone())
        .ok_or_else(|| error("预览已失效，请重新操作"))?;
    if q.approve && d.action == "create_feishu" {
        let (title, source) = creation_source(&lib, &d.path).await.map_err(error)?;
        if d.remote != Some(format!("{}:{}", source.kind, source.token))
            || snapshot(&lib, &d.path).await.map_err(error)?.is_some()
        {
            return Err(error("文件或来源已变化，请重新生成预览"));
        }
        let api = Feishu::connect(&state, &lib).await.map_err(error)?;
        let result = api.create_document(&source, title, &d.content).await.map_err(error)?;
        DRAFTS.remove(&q.id);
        return Ok(Json(result));
    }
    if q.approve {
        apply(&state, &lib, &d).await.map_err(error)?;
    }
    DRAFTS.remove(&q.id);
    Ok(Json(json!({"ok":true})))
}

async fn creation_source<'a>(lib: &Library<'_>, path: &'a str) -> Result<(&'a str, Source)> {
    let mut parts = path.split('/').skip(1);
    let name = parts.next().context("缺少知识库名称")?;
    let title = parts.next().and_then(|p| p.strip_suffix(".md")).context("请使用知识库/库名/标题.md")?;
    ensure!(parts.next().is_none(), "请使用知识库/库名/标题.md");
    let source = lib.sources().await?.remove(name).context("此知识库未绑定飞书来源")?;
    Ok((title, source))
}

async fn apply(state: &AppState, lib: &Library<'_>, d: &Draft) -> Result<()> {
    let path = &d.path;
    let before = snapshot(lib, path).await?;
    ensure!(
        fingerprint(before.as_deref()) == d.before && link(lib, path).await? == d.remote,
        "文件或来源已变化，请重新读取"
    );
    if d.action == "delete" {
        ensure!(d.remote.is_none(), "飞书源文件请在飞书中删除");
        fs::remove_file(lib.root().join(path)).await?;
        WorkspaceIndex::cached(lib.data_dir, lib.user)
            .await?
            .remove_file(path)
            .await?;
    } else {
        if let Some(remote) = &d.remote {
            push(
                state,
                lib,
                path,
                remote,
                before.as_deref().context("文件不存在")?,
                &d.content,
            )
            .await?;
        }
        lib.write(path, d.content.as_bytes(), d.before.is_some())
            .await
            .context("本地保存失败，若已回写飞书请重新同步")?;
        lib.index(path).await.context("已保存，索引更新失败")?;
    }
    Ok(())
}

async fn push(
    state: &AppState,
    lib: &Library<'_>,
    path: &str,
    remote: &str,
    before: &[u8],
    content: &str,
) -> Result<()> {
    let api = Feishu::connect(state, lib).await?;
    let mut parts = remote.split(':');
    let kind = parts.next().context("来源无效")?;
    let source = parts.next().context("来源无效")?;
    let key = parts.next().context("来源无效")?;
    let (dir, file) = path.rsplit_once('/').context("路径错误")?;
    let mut title = file.trim_end_matches(".md").to_owned();
    let token = if kind == "docx" && source == key {
        key.to_owned()
    } else {
        let n = api
            .node(&Source {
                kind: "wiki".into(),
                token: key.into(),
                ..Default::default()
            })
            .await?;
        ensure!(n["obj_type"] == "docx", "仅支持回写新版飞书文档");
        title = safe_title(&n);
        field(&n, "obj_token").to_owned()
    };
    api.patch_text(lib, dir, id(&token)?, &title, before, content)
        .await
}

pub(crate) async fn editor(
    state: &AppState,
    user: &str,
    path: &str,
    content: &str,
    original: Option<&str>,
    confirmed: bool,
) -> Result<bool> {
    let lib = Library::new(state, user);
    let lock = lib.lock();
    let _guard = lock.lock().await;
    let Some(remote) = link(&lib, path).await? else {
        ensure!(!confirmed, "来源已变化");
        return Ok(false);
    };
    ensure!(confirmed, "feishu_confirmation_required");
    let before = snapshot(&lib, path).await?.context("文档不存在")?;
    ensure!(
        original.map(str::as_bytes) == Some(&before),
        "原文已更新，请重新打开文档"
    );
    push(state, &lib, path, &remote, &before, content).await?;
    lib.write(path, content.as_bytes(), true)
        .await
        .context("飞书已保存，本地写入失败，请重新同步")?;
    lib.index(path).await.context("已保存，索引更新失败")?;
    Ok(true)
}
