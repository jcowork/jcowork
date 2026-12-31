use super::*;
use axum::extract::ws::{Message, WebSocketUpgrade};
use axum::response::IntoResponse;
use jcowork_storage::user_store::shares::{Account, ShareChange};
use tokio::sync::broadcast;

pub(crate) fn forbidden(message: &str) -> (StatusCode, Json<Value>) {
    (StatusCode::FORBIDDEN, Json(json!({"error":message})))
}

pub(super) async fn view(state: &AppState, viewer: &str, p: &Project) -> Api {
    let creator = state
        .user_store
        .project_owner(viewer, &p.id)
        .await
        .map_err(fail)?;
    let accounts = state
        .user_store
        .project_collaborators(&creator.id, &p.id)
        .await
        .map_err(fail)?;
    let mut data = json!(p);
    data["creator"] = json!(creator.username);
    data["sharedCount"] = json!(accounts.len());
    if creator.id == viewer {
        data["role"] = json!("owner");
        data["collaborators"] = json!(accounts);
    } else {
        data["role"] = json!("collaborator");
    }
    Ok(Json(data))
}

#[derive(Deserialize)]
pub(crate) struct Search {
    q: String,
}

pub(crate) async fn candidates(
    State(state): State<AppState>,
    Extension(user): Extension<AuthUser>,
    Path(id): Path<String>,
    Query(search): Query<Search>,
) -> Api {
    let owner = state
        .user_store
        .project_owner(&user.user_id, &id)
        .await
        .map_err(fail)?;
    if owner.id != user.user_id {
        return Err(forbidden("仅项目创建者可管理共享"));
    }
    let query = search.q.trim();
    if query.is_empty() {
        return Ok(Json(json!([])));
    }
    let users = state
        .user_store
        .share_candidates(&owner.id, &id, query)
        .await
        .map_err(fail)?;
    Ok(Json(json!(users)))
}

pub(super) async fn prepare(
    state: &AppState,
    owner: &str,
    viewer: &str,
    cmd: &Action,
    current: &[Account],
) -> Result<(String, ShareChange)> {
    match cmd.action.as_str() {
        "share" => {
            let ids: BTreeSet<String> = serde_json::from_value(cmd.data["users"].clone())?;
            ensure!(!ids.is_empty(), "请选择共享用户");
            let mut names = vec![];
            for id in &ids {
                ensure!(
                    id != owner && !current.iter().any(|u| u.id == *id),
                    "不能重复添加创建者或已有协作者"
                );
                let user = state
                    .user_store
                    .get_user_by_id(id)
                    .await?
                    .filter(|u| u.deleted_at.is_none())
                    .context("共享账号不可用")?;
                names.push(user.username);
            }
            Ok((
                format!("共享项目给 {}", names.join("、")),
                ShareChange::Grant(ids.into_iter().collect()),
            ))
        }
        "unshare" | "leave" => {
            let leaving = cmd.action == "leave";
            let id = if leaving {
                viewer
            } else {
                string(&cmd.data, "user")
            };
            let account = current
                .iter()
                .find(|u| u.id == id)
                .context("未找到协作者")?;
            let text = if leaving {
                "退出共享项目".into()
            } else {
                format!("取消与 {} 的共享", account.username)
            };
            Ok((text, ShareChange::Remove(id.into())))
        }
        _ => bail!("未知共享操作"),
    }
}

// The browser receives only an invalidation signal. Data is fetched again with
// current permissions. Include former participants so revoked views close.
struct Update {
    project: String,
    recipients: BTreeSet<String>,
    interrupt: Option<String>,
}
static UPDATES: LazyLock<broadcast::Sender<Arc<Update>>> =
    LazyLock::new(|| broadcast::channel(256).0);

pub(crate) fn notify(
    owner: &str,
    project: &str,
    current: &[Account],
    change: Option<&ShareChange>,
    invalidate: bool,
) {
    let mut recipients: BTreeSet<_> = current.iter().map(|a| a.id.clone()).collect();
    recipients.insert(owner.into());
    let mut interrupt = invalidate.then(String::new);
    match change {
        Some(ShareChange::Grant(ids)) => recipients.extend(ids.iter().cloned()),
        Some(ShareChange::Remove(id)) => interrupt = Some(id.clone()),
        None => {}
    }
    let _ = UPDATES.send(Arc::new(Update {
        project: project.into(),
        recipients,
        interrupt,
    }));
}

pub(crate) async fn updates(
    ws: WebSocketUpgrade,
    Extension(user): Extension<AuthUser>,
) -> impl IntoResponse {
    let mut rx = UPDATES.subscribe();
    ws.on_upgrade(move |mut socket| async move {
        loop {
            tokio::select! {
                incoming = socket.recv() => if !matches!(incoming, Some(Ok(msg)) if !matches!(msg, Message::Close(_))) { break; },
                event = rx.recv() => {
                    match event {
                        Ok(update) if !update.recipients.contains(&user.user_id) => continue,
                        Err(broadcast::error::RecvError::Closed) => break,
                        _ => {}
                    }
                    if socket.send(Message::Text("refresh".into())).await.is_err() { break; }
                }
            }
        }
    })
}

pub(crate) fn interruption(
    user: String,
    project: Option<String>,
) -> impl std::future::Future<Output = ()> {
    let mut rx = UPDATES.subscribe();
    async move {
        let Some(id) = project else {
            return std::future::pending().await;
        };
        while let Ok(update) = rx.recv().await {
            if update.project == id
                && update.recipients.contains(&user)
                && update
                    .interrupt
                    .as_ref()
                    .is_some_and(|who| who.is_empty() || who == &user)
            {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn revocation_interrupts_only_the_removed_collaborators_turn() {
        let project = uid();
        let owner = uid();
        let removed = uid();
        let accounts = [Account {
            id: removed.clone(),
            username: "Alice".into(),
        }];
        let owner_turn = interruption(owner.clone(), Some(project.clone()));
        let removed_turn = interruption(removed.clone(), Some(project.clone()));
        notify(
            &owner,
            &project,
            &accounts,
            Some(&ShareChange::Remove(removed)),
            false,
        );
        tokio::time::timeout(std::time::Duration::from_secs(1), removed_turn)
            .await
            .unwrap();
        assert!(futures::FutureExt::now_or_never(owner_turn).is_none());
    }
}
