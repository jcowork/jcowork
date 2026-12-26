//! LLM providers belong to the authenticated account.
use super::{mask_secret, AppState, AuthUser};
use axum::{extract::State, http::StatusCode, Extension, Json};
use jcowork_llm::{LlmRouter, ProviderEntry};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;

type Api = Result<Json<Value>, (StatusCode, Json<Value>)>;
fn fail(s: &str) -> (StatusCode, Json<Value>) {
    (StatusCode::BAD_REQUEST, Json(json!({"error":s})))
}
fn path(state: &AppState, user: &AuthUser) -> PathBuf {
    PathBuf::from(&state.data_dir)
        .join(&user.user_id)
        .join("llm-providers.json")
}
fn load(file: &std::path::Path) -> Result<Vec<ProviderEntry>, (StatusCode, Json<Value>)> {
    if !file.exists() {
        return Ok(vec![]);
    }
    LlmRouter::load_entries_from_file(&file.to_string_lossy())
        .map_err(|_| fail("账号配置文件读取失败，请检查配置"))
}
pub(crate) async fn list_providers(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
) -> Api {
    let routers = state.llm_router.read().unwrap();
    let r = routers.for_user(&user.user_id);
    Ok(Json(
        json!({"providers":r.providers_info(),"default_model":r.default_for(&state.default_model)}),
    ))
}
pub(crate) async fn list_provider_entries(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
) -> Api {
    let mut entries = load(&path(&state, &user))?;
    let masked: Vec<_> = entries
        .iter_mut()
        .map(|e| {
            let set = !e.api_key.is_empty();
            e.api_key = if set {
                mask_secret(&e.api_key)
            } else {
                String::new()
            };
            let mut value = json!(e);
            value["api_key_set"] = json!(set);
            value
        })
        .collect();
    // Only the bundled, key-free catalog is shared. Never use the legacy account file for presets.
    let presets: Vec<jcowork_llm::ProviderConfig> =
        serde_json::from_str(include_str!("../../../../providers.json")).unwrap_or_default();
    Ok(Json(json!({"entries":masked,"presets":presets})))
}
#[derive(Deserialize)]
pub(crate) struct SaveProvidersRequest {
    entries: Vec<ProviderEntry>,
}

fn write(file: &std::path::Path, entries: &[ProviderEntry]) -> anyhow::Result<()> {
    use std::io::Write;
    let dir = file.parent().unwrap();
    std::fs::create_dir_all(dir)?;
    let temp = dir.join(format!(".llm-{}.tmp", uuid::Uuid::new_v4()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut out = options.open(&temp)?;
    let result = (|| -> anyhow::Result<()> {
        out.write_all(&serde_json::to_vec_pretty(entries)?)?;
        out.sync_all()?;
        drop(out);
        std::fs::rename(&temp, file)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

pub(crate) async fn save_providers(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
    Json(mut req): Json<SaveProvidersRequest>,
) -> Api {
    let file = path(&state, &user);
    let mut routers = state.llm_router.write().unwrap();
    let old = load(&file)?;
    let mut ids = std::collections::HashSet::new();
    for e in &mut req.entries {
        if e.id.is_empty()
            || e.id.contains(':')
            || !ids.insert(e.id.clone())
            || e.default_model.trim().is_empty()
        {
            return Err(fail("请填写唯一的服务 ID 和默认模型"));
        }
        e.base_url = e.base_url.trim().trim_end_matches('/').to_owned();
        let url = reqwest::Url::parse(&e.base_url).map_err(|_| fail("服务地址无效"))?;
        if !matches!(url.scheme(), "https" | "http")
            || url.host().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(fail("请填写不含密钥和查询参数的服务地址"));
        }
        e.api_key = e.api_key.trim().to_owned();
        if e.api_key.is_empty() || e.api_key.starts_with('*') {
            let previous = old
                .iter()
                .find(|v| v.id == e.id && v.base_url == e.base_url);
            e.api_key = previous.map(|v| v.api_key.clone()).unwrap_or_default();
        }
        if (e.api_key.is_empty() && !e.local_endpoint())
            || !e.api_key.is_ascii()
            || e.api_key.chars().any(char::is_control)
        {
            return Err(fail("请填写本账号的 API Key，更改服务地址后须重新输入"));
        }
        if !e.models.iter().any(|m| m.id == e.default_model) {
            e.models.insert(
                0,
                jcowork_llm::ModelInfo {
                    id: e.default_model.clone(),
                    name: e.default_model.clone(),
                    context_length: e.context_length,
                    vision: e.default_model == "gpt-6.3-astra",
                },
            );
        }
    }
    write(&file, &req.entries).map_err(|_| fail("保存账号配置失败"))?;
    routers.set_account(&user.user_id, &req.entries);
    Ok(Json(json!({"status":"saved","count":req.entries.len()})))
}
