//! Deleting, restoring and purging media.
use super::*;

// Called while persistence_lock is held by the media or library mutation.
pub(crate) async fn clear_delete_requests_for_path(state: &AppState, path: &str) {
    let mut requests = read_persisted_json::<Vec<DeleteRequest>>(&state.delete_requests_path).await.unwrap_or_default();
    requests.retain(|request| request.path != path && !request.path.starts_with(&format!("{path}/")));
    if let Err(status) = write_persisted_json(&state.delete_requests_path, &requests).await {
        tracing::error!(?status, path, "Could not clear delete requests for removed media");
    }
}

pub(crate) async fn request_media_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<DeleteMediaRequest>,
) -> Result<Json<DeleteRequest>, StatusCode> {
    let user = authenticated_user(&state, &headers).await.ok_or(StatusCode::UNAUTHORIZED)?;
    let path = request.path.trim().replace('\\', "/");
    let library_path = path.split('/').next().ok_or(StatusCode::BAD_REQUEST)?;
    if !safe_relative_path(&path) || !path.contains('/') || !is_library_path(library_path) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let _guard = state.persistence_lock.lock().await;
    let libraries = read_libraries(&state).await;
    let library = libraries.get(library_path).ok_or(StatusCode::NOT_FOUND)?;
    if !user.is_admin && !library.members.iter().any(|member| member.name.eq_ignore_ascii_case(&user.name) && member.can_view) {
        return Err(StatusCode::FORBIDDEN);
    }
    let metadata = tokio::fs::metadata(state.library_root.join(&path)).await.map_err(|_| StatusCode::NOT_FOUND)?;
    if !metadata.is_file() && !metadata.is_dir() {
        return Err(StatusCode::NOT_FOUND);
    }
    if metadata.is_dir() && library.folder_structure_static {
        return Err(StatusCode::FORBIDDEN);
    }
    let mut requests = read_persisted_json::<Vec<DeleteRequest>>(&state.delete_requests_path).await.unwrap_or_default();
    if let Some(existing) = requests.iter().find(|entry| entry.path == path && entry.requested_by == user.id) {
        return Ok(Json(existing.clone()));
    }
    let entry = DeleteRequest {
        id: uuid::Uuid::new_v4().to_string(),
        path,
        requested_by: user.id,
        requested_by_name: user.name.clone(),
        requested_at: current_unix_timestamp(),
    };
    requests.push(entry.clone());
    write_persisted_json(&state.delete_requests_path, &requests).await?;
    tracing::info!(event = "media_delete_requested", user = %user.name, path = %entry.path, "Media deletion requested");
    Ok(Json(entry))
}

pub(crate) async fn my_delete_requests(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<DeleteRequest>>, StatusCode> {
    let user = authenticated_user(&state, &headers).await.ok_or(StatusCode::UNAUTHORIZED)?;
    let _guard = state.persistence_lock.lock().await;
    let requests = read_persisted_json::<Vec<DeleteRequest>>(&state.delete_requests_path).await.unwrap_or_default();
    Ok(Json(requests.into_iter().filter(|entry| entry.requested_by == user.id).collect()))
}

pub(crate) async fn admin_delete_requests(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<DeleteRequest>>, StatusCode> {
    let user = authenticated_user(&state, &headers).await.ok_or(StatusCode::UNAUTHORIZED)?;
    if !user.is_admin { return Err(StatusCode::FORBIDDEN); }
    let _guard = state.persistence_lock.lock().await;
    Ok(Json(read_persisted_json(&state.delete_requests_path).await.unwrap_or_default()))
}

pub(crate) async fn resolve_delete_request(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Json(request): Json<ResolveDeleteRequest>,
) -> StatusCode {
    let Some(user) = authenticated_user(&state, &headers).await else { return StatusCode::UNAUTHORIZED; };
    if !user.is_admin { return StatusCode::FORBIDDEN; }
    if request.action != "trash" && request.action != "dismiss" { return StatusCode::BAD_REQUEST; }
    let entry = {
        let _guard = state.persistence_lock.lock().await;
        read_persisted_json::<Vec<DeleteRequest>>(&state.delete_requests_path).await.unwrap_or_default()
            .into_iter().find(|entry| entry.id == id)
    };
    let Some(entry) = entry else { return StatusCode::NOT_FOUND; };
    if request.action == "trash" {
        let status = delete_media(State(state.clone()), headers, Json(DeleteMediaRequest { path: entry.path.clone() })).await;
        if status != StatusCode::NO_CONTENT { return status; }
    }
    let _guard = state.persistence_lock.lock().await;
    let mut requests = read_persisted_json::<Vec<DeleteRequest>>(&state.delete_requests_path).await.unwrap_or_default();
    requests.retain(|pending| pending.id != id);
    if write_persisted_json(&state.delete_requests_path, &requests).await.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR;
    }
    tracing::info!(event = "media_delete_request_resolved", admin = %user.name, path = %entry.path, action = %request.action, "Media deletion request resolved");
    StatusCode::NO_CONTENT
}

pub(crate) async fn delete_media(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<DeleteMediaRequest>,
) -> StatusCode {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return StatusCode::UNAUTHORIZED;
    };
    let path = request.path.trim().replace('\\', "/");
    let Some(library_path) = path.split('/').next().filter(|segment| !segment.is_empty()) else {
        return StatusCode::BAD_REQUEST;
    };
    if !safe_relative_path(&path) || !is_library_path(library_path) {
        return StatusCode::BAD_REQUEST;
    }
    let libraries = read_libraries(&state).await;
    let allowed = user.is_admin
        || libraries.get(library_path).is_some_and(|library| {
            library
                .members
                .iter()
                .any(|member| member.name.eq_ignore_ascii_case(&user.name) && member.can_delete)
        });
    // Delete access covers what is inside a library. Removing a whole library
    // belongs to library management.
    let is_library_root = !path.contains('/');
    if !allowed || (is_library_root && !user.is_admin) {
        tracing::warn!(user = %user.name, path, "Delete rejected: permission denied");
        return StatusCode::FORBIDDEN;
    }
    let target = state.library_root.join(&path);
    let metadata = match tokio::fs::metadata(&target).await {
        Ok(metadata) => metadata,
        Err(error) => {
            tracing::warn!(
                user = %user.name,
                requested_path = %path,
                resolved_path = %target.display(),
                %error,
                "Delete target was not found"
            );
            return StatusCode::NOT_FOUND;
        }
    };
    let kind = if metadata.is_dir() {
        "folder"
    } else if metadata.is_file() {
        "file"
    } else {
        return StatusCode::NOT_FOUND;
    };
    if kind == "folder"
        && libraries
            .get(library_path)
            .is_some_and(|library| library.folder_structure_static)
    {
        tracing::warn!(user = %user.name, path, "Delete rejected: folder structure is static");
        return StatusCode::FORBIDDEN;
    }
    let _guard = state.persistence_lock.lock().await;
    // An active TMS HLS transcode keeps its input file open on Windows. Stop
    // only transcodes that read the item being trashed (or a file beneath a
    // folder being trashed), so the recoverable move is not blocked by our own
    // FFmpeg child process.
    stop_transcodes_for_path(&state, &path).await;
    if let Some(entry) = move_to_trash(&state, &target, &path, kind, user.id, None).await {
        let mut ledger = read_storage_ledger(&state.storage_path).await;
        mark_storage_trashed(&mut ledger, &path, &entry.id);
        if write_storage_ledger(&state.storage_path, &ledger)
            .await
            .is_err()
        {
            return StatusCode::INTERNAL_SERVER_ERROR;
        }
        invalidate_library_cache(&state).await;
        clear_delete_requests_for_path(&state, &path).await;
        tracing::info!(event = "media_trashed", user = %user.name, path, "Media moved to trash");
        StatusCode::NO_CONTENT
    } else {
        tracing::error!(user = %user.name, path, "Could not move media to trash");
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

pub(crate) async fn trash(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<TrashEntry>>, StatusCode> {
    let user = authenticated_user(&state, &headers)
        .await
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if !user.is_admin {
        return Err(StatusCode::FORBIDDEN);
    }
    let _guard = state.persistence_lock.lock().await;
    let mut entries = read_trash(&state).await;
    purge_expired_trash(&state, &mut entries).await?;
    entries.sort_by(|left, right| right.deleted_at.cmp(&left.deleted_at));
    Ok(Json(entries))
}

pub(crate) async fn restore_trash(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> StatusCode {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return StatusCode::UNAUTHORIZED;
    };
    if !user.is_admin {
        return StatusCode::FORBIDDEN;
    }
    let _guard = state.persistence_lock.lock().await;
    let mut entries = read_trash(&state).await;
    if purge_expired_trash(&state, &mut entries).await.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR;
    }
    let Some(index) = entries.iter().position(|entry| entry.id == id) else {
        return StatusCode::NOT_FOUND;
    };
    let entry = entries[index].clone();
    if !user.is_admin && entry.deleted_by != user.id {
        return StatusCode::FORBIDDEN;
    }
    if !safe_relative_path(&entry.original_path) {
        return StatusCode::BAD_REQUEST;
    }
    if entry.library_config.is_some() && !user.is_admin {
        return StatusCode::FORBIDDEN;
    }
    let destination = state.library_root.join(&entry.original_path);
    if destination.exists() {
        return StatusCode::CONFLICT;
    }
    let Some(parent) = destination.parent() else {
        return StatusCode::BAD_REQUEST;
    };
    if tokio::fs::create_dir_all(parent).await.is_err()
        || rename_with_retry(trash_storage_path(&state, &entry).as_path(), &destination)
            .await
            .is_err()
    {
        return StatusCode::INTERNAL_SERVER_ERROR;
    }
    if let Some(config) = entry.library_config.clone() {
        let mut libraries = read_libraries(&state).await;
        if libraries.contains_key(&entry.original_path) {
            let _ =
                rename_with_retry(&destination, trash_storage_path(&state, &entry).as_path()).await;
            return StatusCode::CONFLICT;
        }
        libraries.insert(entry.original_path.clone(), config);
        if write_libraries(&state.libraries_path, &libraries).await != StatusCode::NO_CONTENT {
            let _ =
                rename_with_retry(&destination, trash_storage_path(&state, &entry).as_path()).await;
            return StatusCode::INTERNAL_SERVER_ERROR;
        }
    }
    entries.remove(index);
    if write_trash(&state.trash_path, &entries).await != StatusCode::NO_CONTENT {
        return StatusCode::INTERNAL_SERVER_ERROR;
    }
    let mut ledger = read_storage_ledger(&state.storage_path).await;
    restore_storage_from_trash(&mut ledger, &entry.id);
    if write_storage_ledger(&state.storage_path, &ledger)
        .await
        .is_err()
    {
        return StatusCode::INTERNAL_SERVER_ERROR;
    }
    invalidate_library_cache(&state).await;
    tracing::info!(user = %user.name, path = %entry.original_path, "Trash item restored");
    StatusCode::NO_CONTENT
}

pub(crate) async fn permanently_delete_trash(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> StatusCode {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return StatusCode::UNAUTHORIZED;
    };
    if !user.is_admin {
        return StatusCode::FORBIDDEN;
    }
    let _guard = state.persistence_lock.lock().await;
    let mut entries = read_trash(&state).await;
    if purge_expired_trash(&state, &mut entries).await.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR;
    }
    let Some(index) = entries.iter().position(|entry| entry.id == id) else {
        return StatusCode::NOT_FOUND;
    };
    let entry = entries[index].clone();
    if !user.is_admin && entry.deleted_by != user.id {
        return StatusCode::FORBIDDEN;
    }
    remove_trickplay_for_trash_entry(&state, &entry).await;
    remove_browser_media_for_trash_entry(&state, &entry).await;
    if remove_transcodes_for_trash_entry(&state, &entry).await.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR;
    }
    if remove_trash_storage(&state, &entry).await.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR;
    }
    entries.remove(index);
    if write_trash(&state.trash_path, &entries).await != StatusCode::NO_CONTENT {
        return StatusCode::INTERNAL_SERVER_ERROR;
    }
    let mut ledger = read_storage_ledger(&state.storage_path).await;
    release_storage_from_trash(&mut ledger, &entry.id);
    match write_storage_ledger(&state.storage_path, &ledger).await {
        Ok(()) => {
            tracing::info!(event = "trash_permanently_deleted", user = %user.name, path = %entry.original_path, kind = %entry.kind, "Trash item permanently deleted");
            StatusCode::NO_CONTENT
        }
        Err(status) => status,
    }
}

pub(crate) async fn empty_trash(State(state): State<AppState>, headers: HeaderMap) -> StatusCode {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return StatusCode::UNAUTHORIZED;
    };
    if !user.is_admin {
        return StatusCode::FORBIDDEN;
    }
    let _guard = state.persistence_lock.lock().await;
    let mut entries = read_trash(&state).await;
    if purge_expired_trash(&state, &mut entries).await.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR;
    }
    let mut retained = Vec::new();
    let mut removed_ids = Vec::new();
    for entry in entries {
        if user.is_admin || entry.deleted_by == user.id {
            remove_trickplay_for_trash_entry(&state, &entry).await;
            remove_browser_media_for_trash_entry(&state, &entry).await;
            if remove_transcodes_for_trash_entry(&state, &entry).await.is_err()
                || remove_trash_storage(&state, &entry).await.is_err() {
                retained.push(entry);
            } else {
                removed_ids.push(entry.id);
            }
        } else {
            retained.push(entry);
        }
    }
    if write_trash(&state.trash_path, &retained).await != StatusCode::NO_CONTENT {
        return StatusCode::INTERNAL_SERVER_ERROR;
    }
    let mut ledger = read_storage_ledger(&state.storage_path).await;
    let removed_count = removed_ids.len();
    for id in removed_ids {
        release_storage_from_trash(&mut ledger, &id);
    }
    match write_storage_ledger(&state.storage_path, &ledger).await {
        Ok(()) => {
            tracing::info!(event = "trash_emptied", user = %user.name, removed_count, "Trash emptied");
            StatusCode::NO_CONTENT
        }
        Err(status) => status,
    }
}

pub(crate) const TRASH_RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);

pub(crate) async fn read_trash(state: &AppState) -> Vec<TrashEntry> {
    read_persisted_json(&state.trash_path)
        .await
        .unwrap_or_default()
}

pub(crate) async fn write_trash(path: &Path, entries: &[TrashEntry]) -> StatusCode {
    match write_persisted_json(path, &entries.to_vec()).await {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(status) => status,
    }
}

pub(crate) fn trash_storage_path(state: &AppState, entry: &TrashEntry) -> PathBuf {
    state.trash_dir.join(&entry.stored_name)
}

pub(crate) async fn remove_trash_storage(state: &AppState, entry: &TrashEntry) -> std::io::Result<()> {
    let path = trash_storage_path(state, entry);
    let result = if entry.kind == "folder" {
        tokio::fs::remove_dir_all(path).await
    } else {
        tokio::fs::remove_file(path).await
    };
    if result.is_ok() {
        remove_empty_trash_parents(state, &trash_storage_path(state, entry)).await?;
    }
    result
}

pub(crate) async fn remove_empty_trash_parents(state: &AppState, path: &Path) -> std::io::Result<()> {
    let mut parent = path.parent();
    while let Some(directory) = parent {
        if directory == state.trash_dir {
            break;
        }
        match tokio::fs::remove_dir(directory).await {
            Ok(()) => parent = directory.parent(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                parent = directory.parent()
            }
            Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => break,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub(crate) async fn purge_expired_trash(
    state: &AppState,
    entries: &mut Vec<TrashEntry>,
) -> Result<(), StatusCode> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let mut retained = Vec::new();
    let mut removed_ids = Vec::new();
    for entry in entries.drain(..) {
        if now.saturating_sub(entry.deleted_at) >= TRASH_RETENTION.as_secs() {
            remove_trickplay_for_trash_entry(state, &entry).await;
            let cleanup = match remove_transcodes_for_trash_entry(state, &entry).await {
                Ok(()) => remove_trash_storage(state, &entry).await,
                Err(error) => Err(error),
            };
            if let Err(error) = cleanup {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::error!(%error, id = %entry.id, "Expired trash cleanup failed");
                    retained.push(entry);
                } else {
                    removed_ids.push(entry.id);
                }
            } else {
                removed_ids.push(entry.id);
            }
        } else {
            retained.push(entry);
        }
    }
    *entries = retained;
    if write_trash(&state.trash_path, entries).await != StatusCode::NO_CONTENT {
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    if !removed_ids.is_empty() {
        let mut ledger = read_storage_ledger(&state.storage_path).await;
        for id in removed_ids {
            release_storage_from_trash(&mut ledger, &id);
        }
        write_storage_ledger(&state.storage_path, &ledger).await?;
    }
    Ok(())
}

pub(crate) async fn move_to_trash(
    state: &AppState,
    source: &Path,
    original_path: &str,
    kind: &str,
    deleted_by: u64,
    library_config: Option<LibraryConfig>,
) -> Option<TrashEntry> {
    let name = source.file_name()?.to_string_lossy().to_string();
    let metadata = tokio::fs::metadata(source).await.ok()?;
    tokio::fs::create_dir_all(&state.trash_dir).await.ok()?;
    let id = uuid::Uuid::new_v4().to_string();
    let entry = TrashEntry {
        id: id.clone(),
        original_path: original_path.to_owned(),
        // Each deletion gets its own snapshot directory, then retains the
        // library-relative path below it: <trash>/<id>/Library/Show/Season.
        stored_name: trash_stored_name(&id, original_path)?,
        name,
        kind: kind.to_owned(),
        size: metadata.len(),
        deleted_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
        deleted_by,
        library_config,
    };
    let destination = trash_storage_path(state, &entry);
    tokio::fs::create_dir_all(destination.parent()?)
        .await
        .ok()?;
    if let Err(error) = rename_with_retry(source, &destination).await {
        tracing::error!(
            source = %source.display(),
            destination = %destination.display(),
            %error,
            "Could not move item to trash"
        );
        return None;
    }
    let mut entries = read_trash(state).await;
    if purge_expired_trash(state, &mut entries).await.is_err() {
        let _ = rename_with_retry(&destination, source).await;
        return None;
    }
    entries.push(entry.clone());
    if write_trash(&state.trash_path, &entries).await != StatusCode::NO_CONTENT {
        let _ = rename_with_retry(&destination, source).await;
        return None;
    }
    Some(entry)
}

pub(crate) fn trash_stored_name(id: &str, original_path: &str) -> Option<String> {
    safe_relative_path(original_path).then(|| format!("{id}/{original_path}"))
}
