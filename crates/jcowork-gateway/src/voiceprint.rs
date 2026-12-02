//! A4 voiceprint: per-user owner enrollment store and the cosine gate.
//!
//! The local ASR sidecar embeds each finalized utterance (CAM++ zh, 192-dim
//! L2-normalized). When the user has enrolled a voiceprint, a final whose
//! cosine against the enrolled embedding falls below the configured
//! threshold is rejected as a non-owner before the LLM semantic gate runs.
//!
//! Everything here is fail-open: a missing/corrupt enrollment, a missing
//! embedding (cloud ASR path, short utterances) or a dimension mismatch all
//! mean "no opinion" — the utterance passes, exactly as before enrollment
//! existed. Only a confident low score rejects.

use std::path::PathBuf;

/// One user's enrolled voiceprint: the mean of the enrollment samples,
/// L2-normalized, plus provenance for the Settings UI.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Voiceprint {
    pub embedding: Vec<f32>,
    /// RFC 3339 enrollment timestamp.
    pub created_at: String,
    /// Number of samples averaged into `embedding`.
    pub samples: u32,
}

/// Per-user store location, alongside the user's workspace directory.
pub fn store_path(data_dir: &str, user_id: &str) -> PathBuf {
    PathBuf::from(data_dir).join(user_id).join("voiceprint.json")
}

/// Load the enrollment. Missing, unreadable, unparsable or degenerate
/// embeddings all yield None so the gate skips the check (fail-open).
pub async fn load(data_dir: &str, user_id: &str) -> Option<Voiceprint> {
    let raw = tokio::fs::read_to_string(store_path(data_dir, user_id))
        .await
        .ok()?;
    let vp: Voiceprint = serde_json::from_str(&raw).ok()?;
    if vp.embedding.is_empty() || !vp.embedding.iter().all(|x| x.is_finite()) {
        return None;
    }
    Some(vp)
}

/// Cosine similarity; None on empty/mismatched/degenerate vectors so the
/// caller fails open instead of dividing by zero.
pub fn cosine(a: &[f32], b: &[f32]) -> Option<f32> {
    if a.is_empty() || a.len() != b.len() {
        return None;
    }
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let na = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let nb = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    if na < 1e-6 || nb < 1e-6 {
        return None;
    }
    Some(dot / (na * nb))
}

/// Mean of the enrollment embeddings, L2-normalized. None when the list is
/// empty, dimensions disagree, or the mean degenerates to zero.
pub fn average_normalized(embs: &[Vec<f32>]) -> Option<Vec<f32>> {
    let dim = embs.first()?.len();
    if dim == 0 || embs.iter().any(|e| e.len() != dim) {
        return None;
    }
    let mut mean = vec![0f32; dim];
    for e in embs {
        for (m, x) in mean.iter_mut().zip(e) {
            *m += x;
        }
    }
    let n = embs.len() as f32;
    for m in mean.iter_mut() {
        *m /= n;
    }
    let norm = mean.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm < 1e-6 {
        return None;
    }
    for m in mean.iter_mut() {
        *m /= norm;
    }
    Some(mean)
}

/// The gate verdict: `Some(score)` ONLY when the user is enrolled, the
/// utterance carries an embedding, and the cosine is below `threshold` —
/// i.e. a confident non-owner. Every other case returns None (pass):
/// not enrolled, no embedding (cloud path / too-short segment), dimension
/// mismatch, or a score at/above the threshold.
pub async fn reject_score(
    data_dir: &str,
    user_id: &str,
    speaker: Option<&[f32]>,
    threshold: f32,
) -> Option<f32> {
    let spk = speaker?;
    let vp = load(data_dir, user_id).await?;
    let score = cosine(&vp.embedding, spk)?;
    if score < threshold {
        Some(score)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(v: &[f32]) -> Vec<f32> {
        let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        v.iter().map(|x| x / n).collect()
    }

    async fn enroll(dir: &tempfile::TempDir, emb: Vec<f32>) {
        let vp = Voiceprint {
            embedding: emb,
            created_at: "2025-01-01T00:00:00Z".into(),
            samples: 3,
        };
        let path = store_path(dir.path().to_str().unwrap(), "u1");
        tokio::fs::create_dir_all(path.parent().unwrap()).await.unwrap();
        tokio::fs::write(&path, serde_json::to_string(&vp).unwrap()).await.unwrap();
    }

    #[tokio::test]
    async fn gate_four_branches() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().to_str().unwrap();
        let owner = unit(&[1.0, 0.0, 0.0]);
        let stranger = unit(&[0.0, 1.0, 0.0]);

        // 1) Not enrolled → pass even for a stranger embedding.
        assert_eq!(reject_score(data_dir, "u1", Some(&stranger), 0.5).await, None);

        enroll(&dir, owner.clone()).await;
        // 2) Enrolled + owner-like (cos 1.0 ≥ 0.5) → pass.
        assert_eq!(reject_score(data_dir, "u1", Some(&owner), 0.5).await, None);
        // 3) Enrolled + stranger (cos 0.0 < 0.5) → reject with the score.
        let score = reject_score(data_dir, "u1", Some(&stranger), 0.5).await;
        assert!(score.is_some_and(|s| s < 0.01));
        // 4) Enrolled but no embedding (cloud path / short segment) → pass.
        assert_eq!(reject_score(data_dir, "u1", None, 0.5).await, None);
    }

    #[tokio::test]
    async fn gate_fails_open_on_corrupt_store_and_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().to_str().unwrap();
        let path = store_path(data_dir, "u1");
        tokio::fs::create_dir_all(path.parent().unwrap()).await.unwrap();
        tokio::fs::write(&path, "not json").await.unwrap();
        assert_eq!(reject_score(data_dir, "u1", Some(&[1.0, 0.0]), 0.5).await, None);

        // Dimension mismatch between enrollment and utterance → pass.
        enroll(&dir, vec![1.0, 0.0, 0.0]).await;
        assert_eq!(reject_score(data_dir, "u1", Some(&[1.0, 0.0]), 0.5).await, None);
        // Zero utterance vector → pass (no division by zero).
        assert_eq!(reject_score(data_dir, "u1", Some(&[0.0, 0.0, 0.0]), 0.5).await, None);
    }

    #[tokio::test]
    async fn threshold_boundary_is_inclusive() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().to_str().unwrap();
        enroll(&dir, unit(&[1.0, 0.0])).await;
        // cos = 0.5 exactly at the threshold → pass (reject is strictly <).
        let at = vec![0.5f32, (0.75f32).sqrt()];
        assert_eq!(reject_score(data_dir, "u1", Some(&at), 0.5).await, None);
        // Just below → reject.
        let below = vec![0.49f32, (1.0 - 0.49 * 0.49f32).sqrt()];
        assert!(reject_score(data_dir, "u1", Some(&below), 0.5).await.is_some());
    }

    #[test]
    fn averaging_normalizes_and_rejects_bad_input() {
        let a = vec![1.0, 0.0];
        let b = vec![0.0, 1.0];
        let mean = average_normalized(&[a.clone(), b]).unwrap();
        let n = mean.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((n - 1.0).abs() < 1e-6);
        assert!((mean[0] - mean[1]).abs() < 1e-6);
        assert!(average_normalized(&[]).is_none());
        assert!(average_normalized(&[a, vec![0.0, 1.0, 0.0]]).is_none());
        assert!(average_normalized(&[vec![0.0, 0.0]]).is_none());
    }

    #[test]
    fn cosine_basic() {
        assert!((cosine(&[1.0, 0.0], &[1.0, 0.0]).unwrap() - 1.0).abs() < 1e-6);
        assert!(cosine(&[1.0, 0.0], &[0.0, 1.0]).unwrap().abs() < 1e-6);
        assert!(cosine(&[], &[]).is_none());
        assert!(cosine(&[1.0], &[1.0, 0.0]).is_none());
        assert!(cosine(&[0.0, 0.0], &[1.0, 0.0]).is_none());
    }
}