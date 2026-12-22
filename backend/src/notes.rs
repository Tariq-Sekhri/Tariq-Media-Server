//! Notes shared between administrators.
use super::*;

#[derive(Default, Deserialize, Serialize)]
pub(crate) struct SharedTodo {
    #[serde(default)]
    pub(crate) text: String,
}

pub(crate) async fn read_shared_todo(path: &Path) -> SharedTodo {
    tokio::fs::read(path)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice::<SharedTodo>(&bytes).ok())
        .unwrap_or_default()
}

pub(crate) async fn shared_todo(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<SharedTodo>, StatusCode> {
    let user = authenticated_user(&state, &headers)
        .await
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if !has_admin_capability(&user, |permissions| permissions.access_admin_panel) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(Json(read_shared_todo(&state.shared_todo_path).await))
}

pub(crate) async fn update_shared_todo(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<SharedTodo>,
) -> Result<StatusCode, StatusCode> {
    let user = authenticated_user(&state, &headers)
        .await
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if !has_admin_capability(&user, |permissions| permissions.access_admin_panel) {
        return Err(StatusCode::FORBIDDEN);
    }
    if payload.text.len() > 50_000_000 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let _guard = state.persistence_lock.lock().await;
    write_persisted_json(&state.shared_todo_path, &payload).await?;
    Ok(StatusCode::NO_CONTENT)
}
