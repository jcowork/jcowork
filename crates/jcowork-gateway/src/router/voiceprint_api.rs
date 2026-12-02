//! Self-service voiceprint enrollment (A4): normal-user routes under
//! `/api/voice/voiceprint`.
//!
//! - `GET`    → `{enrolled, created_at?, samples?}`
//! - `POST`   → `{samples: [base64 16 kHz s16le ×N]}`; each sample is embedded
//!   by the local sidecar's `/embed`, the mean is L2-normalized and stored as
//!   `{data_dir}/{user_id}/voiceprint.json`.
//! - `DELETE` → removes the enrollment (the gate goes back to fail-open).
//!
//! Enrollment requires the local sidecar (the cloud ASR path has no segment
//! audio to embed); when it is down the API answers 503 and nothing changes.

use axum::{extract::State, http::StatusCode, response::IntoResponse, Json};
use base64::Engine;
use serde::Deserialize;

use super::{AppState, AuthUser};
use crate::voiceprint;

/// Minimum sample length accepted for enrollment: 0.3 s of 16 kHz s16le,
/// matching the sidecar's own embedding floor.
const MIN_SAMPLE_BYTES: usize = 9600;
/// Enrollment guidance is 3 sentences; accept 1–5 so a retry of one bad
/// sample does not force re-recording everything.
const MAX_SAMPLES: usize = 5;

pub async fn get_voiceprint(
    State(state): State<AppState>,
    axum::Extension(auth): axum::Extension<AuthUser>,
) -> impl IntoResponse {
    match voiceprint::load(&state.data_dir, &auth.user_id).await {
        Some(vp) => Json(serde_json::json!({
            "enrolled": true,
            "created_at": vp.created_at,
            "samples": vp.samples,
        }))
        .into_response(),
        None => Json(serde_json::json!({"enrolled": false})).into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct EnrollRequest {
    /// Base64-encoded 16 kHz s16le mono PCM recordings.
    pub samples: Vec<String>,
}

/// Derive the sidecar's HTTP `/embed` URL from the configured ASR WS URL
/// (ws://host:port/asr → http://host:port/embed).
fn embed_url(local_asr_url: &str) -> Option<String> {
    let (scheme, rest) = if let Some(r) = local_asr_url.strip_prefix("ws://") {
        ("http", r)
    } else if let Some(r) = local_asr_url.strip_prefix("wss://") {
        ("https", r)
    } else {
        return None;
    };
    let authority = rest.split('/').next().filter(|a| !a.is_empty())?;
    Some(format!("{}://{}/embed", scheme, authority))
}

pub async fn enroll_voiceprint(
    State(state): State<AppState>,
    axum::Extension(auth): axum::Extension<AuthUser>,
    Json(req): Json<EnrollRequest>,
) -> impl IntoResponse {
    if req.samples.is_empty() || req.samples.len() > MAX_SAMPLES {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": format!("samples must contain 1–{} recordings", MAX_SAMPLES)})),
        )
            .into_response();
    }
    for s in &req.samples {
        let raw = match base64::engine::general_purpose::STANDARD.decode(s) {
            Ok(r) => r,
            Err(_) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({"error": "samples must be base64 16k s16le PCM"})),
                )
                    .into_response();
            }
        };
        if raw.len() < MIN_SAMPLE_BYTES || raw.len() % 2 != 0 {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "each sample must be at least 0.3s of 16k s16le PCM"})),
            )
                .into_response();
        }
    }

    let cfg = state.voice.read().expect("voice config lock poisoned").clone();
    let url = match embed_url(&cfg.local_asr_url) {
        Some(u) => u,
        None => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({"error": "local voice sidecar URL is not configured"})),
            )
                .into_response();
        }
    };
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": e.to_string()})),
            )
                .into_response();
        }
    };

    // Embed each sample on the sidecar; any failure aborts the enrollment
    // without touching the existing voiceprint.
    let mut embeddings: Vec<Vec<f32>> = Vec::with_capacity(req.samples.len());
    for (i, sample) in req.samples.iter().enumerate() {
        let resp = match client
            .post(&url)
            .json(&serde_json::json!({"audio": sample}))
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(error = %e, sample = i, "voiceprint enrollment: sidecar unreachable");
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(serde_json::json!({"error": "local voice sidecar unreachable; start it with scripts/start-voice-lite.sh"})),
                )
                    .into_response();
            }
        };
        let status = resp.status();
        if status == reqwest::StatusCode::SERVICE_UNAVAILABLE {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({"error": "voiceprint model not loaded on the sidecar; run scripts/setup-voice-lite.sh"})),
            )
                .into_response();
        }
        if !status.is_success() {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": format!("sample {} rejected by the embedder (too short or invalid)", i + 1)})),
            )
                .into_response();
        }
        let body: serde_json::Value = match resp.json().await {
            Ok(b) => b,
            Err(e) => {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(serde_json::json!({"error": format!("bad embedder response: {}", e)})),
                )
                    .into_response();
            }
        };
        let emb: Option<Vec<f32>> = body["embedding"].as_array().map(|a| {
            a.iter()
                .filter_map(|x| x.as_f64().map(|v| v as f32))
                .collect()
        });
        match emb {
            Some(e) if !e.is_empty() && e.iter().all(|x| x.is_finite()) => embeddings.push(e),
            _ => {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(serde_json::json!({"error": "embedder returned no usable embedding"})),
                )
                    .into_response();
            }
        }
    }

    let mean = match voiceprint::average_normalized(&embeddings) {
        Some(m) => m,
        None => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "samples produced inconsistent embeddings; re-record in a quiet room"})),
            )
                .into_response();
        }
    };
    let vp = voiceprint::Voiceprint {
        embedding: mean,
        created_at: chrono::Utc::now().to_rfc3339(),
        samples: embeddings.len() as u32,
    };
    let path = voiceprint::store_path(&state.data_dir, &auth.user_id);
    if let Some(parent) = path.parent() {
        if let Err(e) = tokio::fs::create_dir_all(parent).await {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": e.to_string()})),
            )
                .into_response();
        }
    }
    // Atomic replace: a crash mid-write must not leave a corrupt store
    // (the gate would fail open, but enrollment would silently vanish).
    let tmp = path.with_extension("json.tmp");
    let raw = serde_json::to_string(&vp).expect("voiceprint serializes");
    if let Err(e) = tokio::fs::write(&tmp, raw).await.and_then(|_| {
        // rename is sync-OK on tokio's blocking pool via std::fs
        std::fs::rename(&tmp, &path).map_err(std::io::Error::other)
    }) {
        let _ = tokio::fs::remove_file(&tmp).await;
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response();
    }
    tracing::info!(actor = %auth.user_id, samples = vp.samples, "Voiceprint enrolled");
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "enrolled": true,
            "created_at": vp.created_at,
            "samples": vp.samples,
        })),
    )
        .into_response()
}

pub async fn delete_voiceprint(
    State(state): State<AppState>,
    axum::Extension(auth): axum::Extension<AuthUser>,
) -> impl IntoResponse {
    let path = voiceprint::store_path(&state.data_dir, &auth.user_id);
    match tokio::fs::remove_file(&path).await {
        Ok(()) => {
            tracing::info!(actor = %auth.user_id, "Voiceprint removed");
            Json(serde_json::json!({"enrolled": false})).into_response()
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Json(serde_json::json!({"enrolled": false})).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embed_url_derivation() {
        assert_eq!(
            embed_url("ws://127.0.0.1:50061/asr").as_deref(),
            Some("http://127.0.0.1:50061/embed")
        );
        assert_eq!(
            embed_url("wss://voice.example.com/asr?x=1").as_deref(),
            Some("https://voice.example.com/embed")
        );
        assert_eq!(embed_url("http://127.0.0.1:50061/asr"), None);
        assert_eq!(embed_url("ws:///asr"), None);
    }
}