//! Per-user knowledge bases live in the workspace. Sync metadata stays outside it.
mod create;
mod sources;
mod docx;
mod skills;
pub(crate) mod chat;
use super::{AppState, AuthUser};
use anyhow::{bail, ensure, Context, Result};
use axum::{
    body::Bytes,
    extract::{Query, State},
    http::StatusCode,
    Extension, Json,
};
use jcowork_feishu::client::FeishuClient;
use jcowork_storage::{FileStore, WorkspaceIndex};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{Arc, LazyLock},
    time::Duration,
};
use tokio::{fs, sync::Mutex};

const ROOT: &str = "知识库";
const LIMIT: usize = 49 * 1024 * 1024;
type Api<T> = Result<Json<T>, (StatusCode, Json<Value>)>;
fn error(e: impl std::fmt::Display) -> (StatusCode, Json<Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"error":e.to_string()})),
    )
}

#[derive(Serialize, Deserialize, Default, Clone)]
struct Source {
    kind: String,
    token: String,
    #[serde(default)]
    additional: Vec<sources::Binding>,
    #[serde(default)]
    objects: HashSet<String>,
    paused: bool,
    last: Option<i64>,
    #[serde(default)]
    markdown_version: u8,
    #[serde(default)]
    block_counts: BTreeMap<String, usize>,
    message: String,
    // Keep stable paths even when multiple nodes have the same title.
    files: BTreeMap<String, String>,
    pending: HashSet<String>,
}
type Sources = BTreeMap<String, Source>;
static LOCKS: LazyLock<dashmap::DashMap<String, Arc<Mutex<()>>>> = LazyLock::new(Default::default);

struct Library<'a> {
    data_dir: &'a str,
    summary: Option<&'a Arc<crate::summary::SummaryService>>,
    user: &'a str,
    home: PathBuf,
}
impl<'a> Library<'a> {
    fn new(state: &'a AppState, user: &'a str) -> Self {
        Self {
            data_dir: &state.data_dir,
            summary: Some(&state.summary),
            user,
            home: PathBuf::from(&state.data_dir).join(user),
        }
    }
    fn lock(&self) -> Arc<Mutex<()>> {
        LOCKS
            .entry(self.home.to_string_lossy().into_owned())
            .or_default()
            .clone()
    }
    fn root(&self) -> PathBuf {
        self.home.join("workspace")
    }
    async fn sources(&self) -> Result<Sources> {
        match fs::read(self.home.join("knowledge.json")).await {
            Ok(data) => Ok(serde_json::from_slice(&data)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
            Err(e) => Err(e.into()),
        }
    }
    async fn save(&self, sources: &Sources) -> Result<()> {
        let tmp = self
            .home
            .join(format!("knowledge-{}.tmp", uuid::Uuid::new_v4()));
        fs::write(&tmp, serde_json::to_vec(sources)?).await?;
        fs::rename(tmp, self.home.join("knowledge.json")).await?;
        Ok(())
    }
    async fn directory(&self, path: &str) -> Result<PathBuf> {
        let mut dir = self.root();
        fs::create_dir_all(&dir).await?;
        for part in path.split('/') {
            valid(part)?;
            dir.push(part);
            match fs::create_dir(&dir).await {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    ensure!(fs::symlink_metadata(&dir).await?.is_dir(), "目录不可用")
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(dir)
    }
    async fn write(&self, path: &str, data: &[u8], replace: bool) -> Result<bool> {
        let (parent, file) = path.rsplit_once('/').context("路径无效")?;
        valid(file)?;
        ensure!(data.len() <= LIMIT, "超过 49 MB");
        let dir = self.directory(parent).await?;
        let dest = dir.join(file);
        if let Ok(meta) = fs::symlink_metadata(&dest).await {
            ensure!(replace && meta.is_file(), "同名文件已存在");
            if meta.len() == data.len() as u64 && fs::read(&dest).await? == data {
                return Ok(false);
            }
        }
        let tmp = dir.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
        fs::write(&tmp, data).await?;
        if let Err(e) = fs::rename(&tmp, dest).await {
            let _ = fs::remove_file(tmp).await;
            return Err(e.into());
        }
        Ok(true)
    }
    async fn index(&self, path: &str) -> Result<()> {
        WorkspaceIndex::cached(self.data_dir, self.user)
            .await?
            .add_document(path, &self.root().to_string_lossy())
            .await?;
        if let Some(summary) = self.summary {
            summary.ensure_doc_summary(self.data_dir, self.user, path);
        }
        Ok(())
    }
}
fn valid(s: &str) -> Result<()> {
    ensure!(
        !s.trim().is_empty()
            && s == s.trim()
            && !s.ends_with('.')
            && !s.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
            && !s.chars().any(char::is_control),
        "无效名称或路径：{s}"
    );
    Ok(())
}
fn supported(name: &str) -> bool {
    matches!(
        name.rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .as_deref(),
        Some(
            "pdf"
                | "md"
                | "markdown"
                | "txt"
                | "csv"
                | "html"
                | "htm"
                | "xlsx"
                | "xls"
                | "docx"
                | "doc"
                | "ppt"
                | "pptx"
        )
    )
}

pub(crate) async fn list(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthUser>,
) -> Api<Value> {
    let lib = Library::new(&state, &auth.user_id);
    let sources = lib.sources().await.map_err(error)?;
    lib.directory(ROOT).await.map_err(error)?;
    let mut items = vec![];
    for entry in FileStore::new(lib.root())
        .list_dir_detailed(ROOT)
        .await
        .map_err(error)?
    {
        if let Some(name) = entry.strip_suffix("\tdir") {
            let source = sources.get(name).map(
                |s| json!({"kind":s.kind,"count":1+s.additional.len(),"paused":s.paused,"last":s.last,"message":s.message}),
            );
            items.push(json!({"name":name,"source":source}));
        }
    }
    Ok(Json(
        json!({"items":items,"busy":lib.lock().try_lock().is_err()}),
    ))
}

#[derive(Deserialize)]
pub(crate) struct Upload {
    name: String,
    path: String,
}
pub(crate) async fn upload(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthUser>,
    Query(q): Query<Upload>,
    body: Bytes,
) -> Api<Value> {
    valid(&q.name).map_err(error)?;
    if !supported(&q.path) {
        return Err(error("不支持的文件格式"));
    }
    let lib = Library::new(&state, &auth.user_id);
    let lock = lib.lock();
    let _guard = lock.try_lock().map_err(|_| error("知识库正在同步"))?;
    let path = format!("{ROOT}/{}/{}", q.name, q.path);
    lib.write(&path, &body, false).await.map_err(error)?;
    Ok(Json(json!({"indexed":lib.index(&path).await.is_ok()})))
}

fn id(s: &str) -> Result<&str> {
    ensure!(
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
        "无效的飞书标识"
    );
    Ok(s)
}
fn parse(input: &str, space: bool) -> Result<Source> {
    let input = input.trim();
    let (kind, token) = if space && input.bytes().all(|b| b.is_ascii_digit()) {
        ("space", input.to_owned())
    } else {
        let url = reqwest::Url::parse(input).context("请填写飞书链接或知识库 ID")?;
        ensure!(
            url.scheme() == "https"
                && url
                    .host_str()
                    .is_some_and(|h| h == "feishu.cn" || h.ends_with(".feishu.cn")),
            "请填写飞书链接"
        );
        let parts: Vec<_> = url.path().trim_matches('/').split('/').collect();
        match parts.as_slice() {
            ["wiki", "settings" | "space", n] if space => ("space", n.to_string()),
            ["wiki", n] if space => ("resolve", n.to_string()),
            ["wiki" | "docx" | "docs", n] if !space => (
                match parts[0] {
                    "wiki" => "wiki",
                    "docs" => "docs",
                    _ => "docx",
                },
                n.to_string(),
            ),
            _ => bail!("请使用飞书文档、知识库节点链接或知识库 ID"),
        }
    };
    id(&token)?;
    Ok(Source {
        kind: kind.into(),
        token,
        ..Default::default()
    })
}

pub(super) struct Feishu {
    pub(super) http: reqwest::Client,
    pub(super) base: String,
    pub(super) token: String,
}
impl Feishu {
    async fn connect(state: &AppState, lib: &Library<'_>) -> Result<Self> {
        Self::for_user(state, lib.user).await
    }
    pub(super) async fn for_user(state: &AppState, user: &str) -> Result<Self> {
        let cfg = state
            .feishu_config_store
            .get_by_user(user)
            .await?
            .context("请先在飞书技能中配置应用凭证")?;
        let token = FeishuClient::new(cfg.app_id, cfg.app_secret)
            .tenant_token()
            .await
            .context("飞书认证失败，请检查应用凭证")?;
        let base = std::env::var("JCWORK_FEISHU_API_BASE")
            .unwrap_or_else(|_| "https://open.feishu.cn".into());
        Ok(Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(60))
                .build()?,
            base: format!("{}/open-apis", base.trim_end_matches('/')),
            token,
        })
    }
    pub(super) async fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        let response = self
            .http
            .get(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .query(query)
            .send()
            .await?;
        let status = response.status();
        let reply: Value = response.json().await?;
        ensure!(
            status.is_success() && reply["code"] == 0,
            "飞书 {}：{}",
            reply["code"],
            reply["msg"]
        );
        Ok(reply["data"].clone())
    }
    async fn node(&self, s: &Source) -> Result<Value> {
        self.lookup(&s.kind, &s.token).await
    }
    async fn lookup(&self, kind: &str, token: &str) -> Result<Value> {
        let mut q = vec![("token", token)];
        if matches!(kind, "docx" | "docs") {
            q.push(("obj_type", if kind == "docs" { "doc" } else { "docx" }))
        }
        let data = self.get("/wiki/v2/spaces/get_node", &q).await?;
        ensure!(data["node"].is_object(), "没有找到飞书节点");
        Ok(data["node"].clone())
    }
    async fn content(&self, n: &Value, title: &str) -> Result<(String, Vec<u8>)> {
        let token = id(field(n, "obj_token"))?;
        match field(n, "obj_type") {
            "doc" => {
                let path = format!("/doc/v2/{token}/raw_content");
                let data = self.get(&path, &[]).await?;
                let text = data["content"].as_str().context("文档正文不可用")?;
                Ok((
                    format!("{title}.md"),
                    format!("# {title}\n\n{text}").into_bytes(),
                ))
            }
            "file" if supported(title) => {
                let mut response = self
                    .http
                    .get(format!("{}/drive/v1/files/{token}/download", self.base))
                    .bearer_auth(&self.token)
                    .send()
                    .await?
                    .error_for_status()?;
                let mut data = vec![];
                while let Some(chunk) = response.chunk().await? {
                    ensure!(data.len() + chunk.len() <= LIMIT, "超过 49 MB");
                    data.extend_from_slice(&chunk)
                }
                Ok((title.into(), data))
            }
            kind => bail!("暂不支持 {kind}"),
        }
    }
}
fn field<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}
fn safe_title(n: &Value) -> String {
    let title: String = field(n, "title")
        .chars()
        .take(65)
        .map(|c| {
            if c.is_control() || "/\\:*?\"<>|".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let title = title.trim().trim_matches('.').trim();
    if title.is_empty() {
        field(n, "node_token").to_owned()
    } else {
        title.into()
    }
}

impl Feishu {
    async fn walk(&self, lib: &Library<'_>, name: &str, s: &mut Source) -> Result<String> {
        let mut queue = VecDeque::new();
        let mut seen = HashSet::new();
        let mut errors = vec![];
        let mut updated = 0;
        let root = format!("{ROOT}/{name}");
        self.resolve_space(s).await?;
        for (kind, token) in s.roots() {
            match self.root_node(kind, token, name).await {
                Ok(node) => queue.push_back((root.clone(), node)),
                Err(e) => errors.push(format!("读取飞书来源失败：{e}")),
            }
        }
        s.block_counts.clear();
        let mut visited = HashSet::new();
        while let Some((parent, n)) = queue.pop_front() {
            let key = field(&n, "node_token");
            let title = safe_title(&n);
            let mut dir = parent.clone();
            if !key.is_empty() {
                id(key)?;
                if !visited.insert(key.to_owned()) {
                    continue;
                }
                if let Ok(obj) = id(field(&n, "obj_token")) {
                    s.objects.insert(obj.to_owned());
                }
                dir = format!("{parent}/{title} [{key}]");
                if field(&n, "obj_type") != "folder" {
                    let result: Result<()> = async {
                        let (file, bytes) = if n["obj_type"] == "docx" {
                            let folder = s
                                .files
                                .get(key)
                                .and_then(|p| p.rsplit_once('/'))
                                .map(|(d, _)| d)
                                .unwrap_or(&dir);
                            (
                                format!("{title}.md"),
                                self.markdown(
                                    lib,
                                    folder,
                                    field(&n, "obj_token"),
                                    &title,
                                    &mut errors,
                                    &mut s.block_counts,
                                )
                                .await?,
                            )
                        } else {
                            self.content(&n, &title).await?
                        };
                        let path = s
                            .files
                            .get(key)
                            .cloned()
                            .unwrap_or_else(|| format!("{dir}/{file}"));
                        let changed = lib.write(&path, &bytes, s.files.contains_key(key)).await?;
                        s.files.insert(key.into(), path.clone());
                        seen.insert(key.to_owned());
                        if changed || s.pending.contains(key) {
                            s.pending.insert(key.into());
                            lib.index(&path).await.context("已保存，索引失败")?;
                            s.pending.remove(key);
                            updated += 1;
                        }
                        Ok(())
                    }
                    .await;
                    if let Err(e) = result {
                        errors.push(format!("{title}：{e}"))
                    }
                }
            }
            if n["has_child"] == true {
                let space = id(field(&n, "space_id"))?;
                let mut page = String::new();
                let mut pages = HashSet::new();
                loop {
                    let mut q = vec![("page_size", "50")];
                    if !key.is_empty() {
                        q.push(("parent_node_token", key))
                    }
                    if !page.is_empty() {
                        q.push(("page_token", &page))
                    }
                    let data = match self
                        .get(&format!("/wiki/v2/spaces/{space}/nodes"), &q)
                        .await
                    {
                        Ok(data) => data,
                        Err(e) => {
                            errors.push(format!("{title} 子目录：{e}"));
                            break;
                        }
                    };
                    for child in data["items"].as_array().context("飞书节点列表不可用")? {
                        queue.push_back((dir.clone(), child.clone()))
                    }
                    if data["has_more"] != true {
                        break;
                    }
                    page = field(&data, "page_token").to_owned();
                    ensure!(
                        !page.is_empty() && pages.insert(page.clone()),
                        "飞书分页异常"
                    );
                }
            }
        }
        let retained = s.files.len() - seen.len();
        let mut message = format!("已读取 {} 份，更新 {updated} 份", seen.len());
        if retained > 0 {
            message.push_str(&format!("，未读取到的 {retained} 份已保留"))
        }
        if !errors.is_empty() {
            message.push_str(&format!("，{} 项异常\n{}", errors.len(), errors.join("\n")))
        }
        Ok(message)
    }
}

async fn sync(
    state: &AppState,
    lib: &Library<'_>,
    sources: &mut Sources,
    name: &str,
) -> Result<()> {
    let s = sources.get_mut(name).context("未找到飞书来源")?;
    let result = async {
        let api = Feishu::connect(state, lib).await?;
        api.walk(lib, name, s).await
    }
    .await;
    s.markdown_version = 3;
    s.last = Some(chrono::Utc::now().timestamp());
    s.message = result.unwrap_or_else(|e| format!("同步失败：{e}"));
    lib.save(sources).await
}

#[derive(Deserialize)]
pub(crate) struct Command {
    name: String,
    action: String,
    #[serde(default)]
    input: String,
}
/// Caller holds the library lock. Keep the same lock order as draft approval.
async fn delete_base(
    state: &AppState,
    auth: &AuthUser,
    lib: &Library<'_>,
    name: &str,
    sources: &mut Sources,
) -> Result<()> {
    let _projects = super::projects::project_guard(lib.user).await;
    let root = lib.root();
    let parent = root.join(ROOT);
    ensure!(
        fs::symlink_metadata(&root).await?.is_dir()
            && fs::symlink_metadata(&parent).await?.is_dir(),
        "知识库目录不可用"
    );
    // Require the actual entry name even on case-insensitive volumes.
    let mut entries = fs::read_dir(&parent).await?;
    loop {
        let entry = entries
            .next_entry()
            .await?
            .context("知识库不存在，请刷新")?;
        if entry.file_name() == name {
            ensure!(
                entry.file_type().await?.is_dir(),
                "不能删除链接或非知识库目录"
            );
            break;
        }
    }
    let dir = parent.join(name);
    let prefix = format!("{ROOT}/{name}/");
    let index = WorkspaceIndex::cached(lib.data_dir, lib.user).await?;
    let docs = index.list_all(Some(&format!("{ROOT}/{name}"))).await?;
    let staged = lib.home.join(format!(".deleting-{}", uuid::Uuid::new_v4()));
    fs::rename(&dir, &staged).await?;
    let source = sources.remove(name);
    let update: Result<()> = async {
        if source.is_some() {
            lib.save(sources).await?;
        }
        // SQL LIKE treats % and _ in library names as wildcards.
        for doc in &docs {
            if doc.file_path.starts_with(&prefix) {
                index.remove_file(&doc.file_path).await?;
            }
        }
        let affected = state.user_store.unlink_knowledge_base(lib.user, name, &auth.username).await?;
        for id in affected {
            let recipients = state.user_store.project_collaborators(lib.user, &id).await.unwrap_or_default();
            super::projects::sharing::notify(lib.user,&id,&recipients,None,true);
        }
        Ok(())
    }
    .await;
    if let Err(err) = update {
        fs::rename(&staged, &dir)
            .await
            .context("恢复知识库目录失败")?;
        if let Some(source) = source {
            sources.insert(name.into(), source);
            lib.save(sources).await?;
        }
        for doc in docs.iter().filter(|d| d.file_path.starts_with(&prefix)) {
            let _ = lib.index(&doc.file_path).await;
        }
        return Err(err);
    }
    chat::discard_base(lib.user, &prefix);
    fs::remove_dir_all(staged)
        .await
        .context("已解除关联，但本地副本未完全清理")?;
    Ok(())
}

pub(crate) async fn change(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthUser>,
    Json(cmd): Json<Command>,
) -> Api<Value> {
    valid(&cmd.name).map_err(error)?;
    let lib = Library::new(&state, &auth.user_id);
    let guard = lib
        .lock()
        .try_lock_owned()
        .map_err(|_| error("知识库正在同步"))?;
    let mut sources = lib.sources().await.map_err(error)?;
    let name = cmd.name;
    match cmd.action.as_str() {
        "create_feishu" => {
            let source = sources.get(&name).ok_or_else(|| error("此知识库未绑定飞书来源"))?;
            let api = Feishu::connect(&state, &lib).await.map_err(error)?;
            let result = api.create_document(source, &cmd.input, "").await.map_err(error)?;
            return Ok(Json(result));
        }
        "delete" => {
            delete_base(&state, &auth, &lib, &name, &mut sources).await.map_err(error)?;
            return Ok(Json(json!({"deleted": name})));
        }
        "space" | "document" | "add_space" | "add_document" => {
            let adding = cmd.action.starts_with("add_");
            let mut source = parse(&cmd.input, cmd.action.ends_with("space")).map_err(error)?;
            let dir = lib.directory(ROOT).await.map_err(error)?.join(&name);
            if adding {
                if !fs::symlink_metadata(&dir).await.is_ok_and(|meta| meta.is_dir()) {
                    return Err(error("未找到已有知识库"));
                }
            } else if sources.contains_key(&name) || dir.exists() {
                return Err(error("请换一个未使用的知识库名称"));
            }
            let api = Feishu::connect(&state, &lib).await.map_err(error)?;
            if let Some(existing) = sources.get_mut(&name) {
                api.resolve_space(existing).await.map_err(error)?;
            }
            api.check_source(sources.get(&name), &mut source, &name).await.map_err(error)?;
            if !adding {
                fs::create_dir(dir).await.map_err(error)?;
            }
            if let Some(existing) = sources.get_mut(&name) {
                existing.additional.push(sources::Binding { kind: source.kind, token: source.token });
            } else {
                sources.insert(name.clone(), source);
            }
            lib.save(&sources).await.map_err(error)?;
        }
        "pause" | "resume" | "sync" => {
            let s = sources
                .get_mut(&name)
                .ok_or_else(|| error("未找到飞书来源"))?;
            if cmd.action != "sync" {
                s.paused = cmd.action == "pause";
                lib.save(&sources).await.map_err(error)?;
                if cmd.action == "pause" {
                    return Ok(Json(json!({})));
                }
            }
        }
        _ => return Err(error("无效操作")),
    }
    tokio::spawn(async move {
        let _guard = guard;
        let lib = Library::new(&state, &auth.user_id);
        if let Err(e) = sync(&state, &lib, &mut sources, &name).await {
            tracing::warn!("Knowledge sync: {e}")
        }
    });
    Ok(Json(json!({"started":true})))
}

// Start once per server or desktop backend, independent of the web view.
pub fn start(state: AppState) {
    tokio::spawn(async move {
        loop {
            if let Ok(users) = state.feishu_config_store.list_all().await {
                for user in users {
                    let lib = Library::new(&state, &user.user_id);
                    let Ok(_guard) = lib.lock().try_lock_owned() else {
                        continue;
                    };
                    let Ok(mut sources) = lib.sources().await else {
                        continue;
                    };
                    let now = chrono::Utc::now().timestamp();
                    for name in sources.keys().cloned().collect::<Vec<_>>() {
                        let s = &sources[&name];
                        if !s.paused
                            && (s.markdown_version < 3 || now - s.last.unwrap_or(0) >= 900)
                            && lib.root().join(ROOT).join(&name).is_dir()
                        {
                            if let Err(e) = sync(&state, &lib, &mut sources, &name).await {
                                tracing::warn!("Knowledge sync: {e}")
                            }
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn links() {
        let url = "https://team.feishu.cn/wiki/Node123?from=share";
        assert_eq!(parse(url, false).unwrap().kind, "wiki");
        assert_eq!(parse(url, true).unwrap().kind, "resolve");
        assert_eq!(parse("123456", true).unwrap().kind, "space");
        assert_eq!(
            parse("https://team.feishu.cn/docx/abc", false)
                .unwrap()
                .token,
            "abc"
        );
        assert!(parse("https://feishu.cn.example.org/wiki/x", false).is_err());
    }
    #[test]
    fn paths() {
        for s in ["..", ".", "a/b", "a\\b", "", "x\n"] {
            assert!(valid(s).is_err())
        }
        assert!(valid("团队资料").is_ok());
        assert!(supported("测试.PDF"));
        assert!(!supported("run.exe"));
    }
    #[tokio::test]
    async fn sync_updates_index_and_preserves_local_files() -> Result<()> {
        use axum::{routing::get, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let revision = Arc::new(AtomicUsize::new(1));
        let counter = revision.clone();
        let mock=Router::new()
 .route("/wiki/v2/spaces/get_node",get(||async {
    Json(json!({"code":0,"data":{"node":{"title":"Other","node_token":"extra","obj_token":"doc2","obj_type":"doc"}}}))
 }))
 .route("/doc/v2/doc2/raw_content",get(||async {
    Json(json!({"code":0,"data":{"content":"additional source"}}))
 }))
 .route("/wiki/v2/spaces/42/nodes",get(|Query(q):Query<BTreeMap<String,String>>|async move{
 let child=q.contains_key("parent_node_token");
 let node=if child {json!({"title":"Child","node_token":"c","obj_token":"doc1","obj_type":"docx"})}else{json!({"title":"Parent","node_token":"p","space_id":"42","obj_type":"folder","has_child":true})};
 Json(json!({"code":0,"data":{"items":[node],"has_more":false}}))
 }))
 .route("/docx/v1/documents/doc1",get(||async{Json(json!({"code":0,"data":{"document":{"revision_id":7}}}))}))
 .route("/docx/v1/documents/doc1/blocks/root/children",axum::routing::post(|Query(q):Query<BTreeMap<String,String>>,Json(body):Json<Value>|async move{
    assert_eq!(q["document_revision_id"],"7");
    assert_eq!(body["children"][0]["text"]["elements"][0]["text_run"]["content"],"追加段落");
    Json(json!({"code":0}))
 }))
 .route("/docx/v1/documents/doc1/blocks/batch_update",axum::routing::patch(|Query(q):Query<BTreeMap<String,String>>,Json(body):Json<Value>|async move{
    assert_eq!(q["document_revision_id"],"7");
    assert_eq!(body["requests"],json!([{"block_id":"text","update_text_elements":{"elements":[{"text_run":{"content":"新版 | <hi>"}}]}}]));
    Json(json!({"code":0}))
 }))
 .route("/docx/v1/documents/doc1/blocks",get(move ||async move{
 Json(json!({"code":0,"data":{"items":[
 {"block_id":"root","block_type":1,"children":["table","img","formula","board"]},
 {"block_id":"table","table":{"cells":["a","b","c","d"],"property":{"row_size":2,"column_size":2,"header_row":true,"merge_info":[{"col_span":2}]}}},
 {"block_id":"a","children":["text"]},{"block_id":"b"},{"block_id":"c","children":["img"]},{"block_id":"d"},
 {"block_id":"text","text":{"elements":[{"text_run":{"content":format!("revision{} | <hi>",counter.load(Ordering::Relaxed))}}]}},
 {"block_id":"formula","text":{"elements":[{"equation":{"content":"\\overline{a_r}\\neq0\n"}}]}},
 {"block_id":"board","block_type":43,"board":{"token":"drawing"}},
 {"block_id":"img","image":{"token":"picture","width":240}}
 ]}}))
 }))
 .route("/board/v1/whiteboards/drawing/download_as_image",get(||async {b"GIF89a".to_vec()}))
 .route("/drive/v1/medias/picture/download",get(||async {b"GIF89a".to_vec()}));
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", socket.local_addr()?);
        let task = tokio::spawn(async move { axum::serve(socket, mock).await.unwrap() });
        let api = Feishu {
            base,
            http: reqwest::Client::builder().no_proxy().build()?,
            token: "mock".into(),
        };
        let tmp = tempfile::tempdir()?;
        let lib = Library {
            data_dir: tmp.path().to_str().unwrap(),
            summary: None,
            user: "tester",
            home: tmp.path().join("tester"),
        };
        let local = "知识库/Local/sub/file.txt";
        assert!(lib.write(local, b"first", false).await?);
        assert!(lib.write(local, b"second", false).await.is_err());
        assert_eq!(fs::read(lib.root().join(local)).await?, b"first");
        let mut s = parse("42", true)?;
        for rev in [1, 2, 2] {
            revision.store(rev, Ordering::Relaxed);
            let message = api.walk(&lib, "Team", &mut s).await?;
            assert!(message.contains("已读取 1"), "{message}");
            let path = &s.files["c"];
            assert!(path.contains("Parent [p]/Child [c]"));
            let text = WorkspaceIndex::cached(lib.data_dir, lib.user)
                .await?
                .get_content(path)
                .await?
                .unwrap();
            assert!(text.contains("$$\n\\overline{a_r}\\neq0\n$$"));
            assert!(text.contains("media/board-drawing.gif"));
            assert!(text.contains("colspan=\"2\""));
            assert!(text.contains("| &lt;hi&gt;"));
            assert!(text.contains("<img src=\"media/picture.gif\""));
            assert!(text.contains("![](media/picture.gif"));
            assert!(lib
                .root()
                .join(path)
                .parent()
                .unwrap()
                .join("media/picture.gif")
                .is_file());
            assert!(
                text.contains(&format!("revision{rev}")),
                "{message}: {text}"
            );
        }
        assert!(api.walk(&lib, "Team", &mut s).await?.contains("更新 0"));
        let original = s.files["c"].clone();
        s.additional.push(sources::Binding { kind: "wiki".into(), token: "extra".into() });
        let message = api.walk(&lib, "Team", &mut s).await?;
        assert!(message.contains("已读取 2 份，更新 1 份"), "{message}");
        assert_eq!(s.files["c"], original);
        assert!(fs::read_to_string(lib.root().join(&s.files["extra"])).await?.contains("additional source"));
        assert!(api.walk(&lib, "Team", &mut s).await?.contains("更新 0"));
        let path=&s.files["c"];
        let dir=path.rsplit_once('/').unwrap().0;
        let before=fs::read_to_string(lib.root().join(path)).await?;
        let after=before.replace("revision2","新版");
        api.patch_text(&lib,dir,"doc1","Child",before.as_bytes(),&after).await?;
        api.patch_text(&lib,dir,"doc1","Child",before.as_bytes(),&format!("{before}\n追加段落\n")).await?;
        revision.store(3,Ordering::Relaxed);
        assert!(api.patch_text(&lib,dir,"doc1","Child",before.as_bytes(),&after).await.is_err());
        task.abort();
        Ok(())
    }
}
