//! Remember this account on one browser. The public session ID travels in the
//! existing bearer/query slot; only the browser supplies the HttpOnly secret.
use super::{AppState, AuthUser};
use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

fn version() -> &'static str {
    static VERSION: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        let desktop: serde_json::Value =
            serde_json::from_str(include_str!("../../../jcowork-desktop/tauri.conf.json"))
                .expect("desktop config");
        format!(
            "{}:{}",
            env!("CARGO_PKG_VERSION"),
            desktop["version"].as_str().expect("desktop version")
        )
    });
    &VERSION
}
fn digest(id: &str, secret: &str) -> Vec<u8> {
    Sha256::digest(format!("{id}:{secret}")).to_vec()
}
fn cookie<'a>(headers: &'a HeaderMap, id: &str) -> Option<&'a str> {
    let key = format!("jc_{id}=");
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|s| s.split(';'))
        .find_map(|p| p.trim().strip_prefix(&key))
}
pub(super) fn invalid() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(serde_json::json!({"error":"Session invalid","code":"session_invalid"})),
    )
        .into_response()
}

pub(super) async fn identify(
    state: &AppState,
    headers: &HeaderMap,
    token: &str,
) -> Result<String, Response> {
    if !token.starts_with("dev_") {
        return crate::auth::verify_token(&state.auth_config, token)
            .map(|c| c.sub)
            .map_err(|_| invalid());
    }
    let secret = cookie(headers, token).ok_or_else(invalid)?;
    state
        .user_store
        .device_user(token, &digest(token, secret), version())
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
        .ok_or_else(invalid)
}

pub(super) async fn remember(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
    headers: HeaderMap,
) -> Response {
    let (id, secret) = if user.token.starts_with("dev_") {
        let Some(value) = cookie(&headers, &user.token) else {
            return invalid();
        };
        (user.token, value.to_owned())
    } else {
        let id = format!("dev_{}", Uuid::new_v4().simple());
        let secret = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        if state
            .user_store
            .remember_device(&user.user_id, &id, &digest(&id, &secret), version())
            .await
            .is_err()
        {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        (id, secret)
    };
    // Renew on startup. Browsers cap persistent cookie lifetime at 400 days.
    let secure = if headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|o| o.starts_with("https://"))
    {
        "; Secure"
    } else {
        ""
    };
    let set = format!(
        "jc_{id}={secret}; HttpOnly; SameSite=Strict; Path=/api/; Max-Age=34560000{secure}"
    );
    (
        [(header::SET_COOKIE, set)],
        Json(serde_json::json!({"token":id})),
    )
        .into_response()
}

pub(super) async fn forget(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
) -> Response {
    if !user.token.starts_with("dev_") {
        return StatusCode::NO_CONTENT.into_response();
    }
    if state
        .user_store
        .forget_device(&user.user_id, &user.token)
        .await
        .is_err()
    {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    (
        StatusCode::NO_CONTENT,
        [(
            header::SET_COOKIE,
            format!(
                "jc_{}=; HttpOnly; SameSite=Strict; Path=/api/; Max-Age=0",
                user.token
            ),
        )],
    )
        .into_response()
}
