//! Moving and renaming media together with its saved metadata.
use super::*;

pub(crate) async fn persist_moved_metadata(
    state: &AppState,
    moves: &[(String, String)],
) -> Result<(), StatusCode> {
    let original_states = read_user_states(&state.user_state_path).await;
    let original_covers = read_folder_covers(&state.folder_covers_path).await;
    let original_ledger = read_storage_ledger(&state.storage_path).await;
    let mut states = original_states.clone();
    let mut covers = original_covers.clone();
    let mut ledger = original_ledger.clone();
    for (source, destination) in moves {
        rewrite_all_media_paths(&mut states, source, destination);
        covers = covers
            .into_iter()
            .map(|(path, cover)| (rewrite_path_prefix(&path, source, destination), cover))
            .collect();
        rewrite_storage_paths(&mut ledger, source, destination);
    }
    write_persisted_json(&state.user_state_path, &states).await?;
    if let Err(status) = write_folder_covers(&state.folder_covers_path, &covers).await {
        let _ = write_user_states(&state.user_state_path, &original_states).await;
        return Err(status);
    }
    if let Err(status) = write_storage_ledger(&state.storage_path, &ledger).await {
        let _ = write_user_states(&state.user_state_path, &original_states).await;
        let _ = write_folder_covers(&state.folder_covers_path, &original_covers).await;
        return Err(status);
    }
    Ok(())
}

pub(crate) fn next_available_name(destination_dir: &Path, requested_name: &std::ffi::OsStr) -> PathBuf {
    let requested = Path::new(requested_name);
    let stem = requested.file_stem().and_then(|value| value.to_str()).unwrap_or("item");
    let extension = requested.extension().and_then(|value| value.to_str());
    for index in 1..10_000usize {
        let candidate = match extension {
            Some(extension) if !extension.is_empty() => format!("{stem} ({index}).{extension}"),
            _ => format!("{stem} ({index})"),
        };
        let path = destination_dir.join(candidate);
        if !path.exists() {
            return path;
        }
    }
    destination_dir.join(requested_name)
}

pub(crate) fn next_available_name_excluding(
    destination_dir: &Path,
    requested_name: &std::ffi::OsStr,
    reserved: &HashSet<PathBuf>,
) -> PathBuf {
    let requested = Path::new(requested_name);
    let stem = requested.file_stem().and_then(|value| value.to_str()).unwrap_or("item");
    let extension = requested.extension().and_then(|value| value.to_str());
    for index in 1..10_000usize {
        let candidate = match extension {
            Some(extension) if !extension.is_empty() => format!("{stem} ({index}).{extension}"),
            _ => format!("{stem} ({index})"),
        };
        let path = destination_dir.join(candidate);
        if !path.exists() && !reserved.contains(&path) {
            return path;
        }
    }
    destination_dir.join(requested_name)
}

pub(crate) async fn move_media(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<MoveMediaRequest>,
) -> Result<Json<MediaMutationResponse>, StatusCode> {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return Err(StatusCode::UNAUTHORIZED);
    };
    let source_path = request.source_path.trim().replace('\\', "/");
    let destination_path = request.destination_path.trim().replace('\\', "/");
    let Some(source_library) = source_path
        .split('/')
        .next()
        .filter(|part| !part.is_empty())
    else {
        return Err(StatusCode::BAD_REQUEST);
    };
    let Some(destination_library) = destination_path
        .split('/')
        .next()
        .filter(|part| !part.is_empty())
    else {
        return Err(StatusCode::BAD_REQUEST);
    };
    if !safe_relative_path(&source_path)
        || !safe_relative_path(&destination_path)
        || !is_library_path(source_library)
        || !is_library_path(destination_library)
        || source_path == source_library
        || destination_path.starts_with(&format!("{source_path}/"))
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let libraries = read_libraries(&state).await;
    let can_move_in = |library: &str| {
        user.is_admin
            || libraries.get(library).is_some_and(|config| {
                config
                    .members
                    .iter()
                    .any(|member| member.name.eq_ignore_ascii_case(&user.name) && member.can_move)
            })
    };
    if !can_move_in(source_library)
        || !can_move_in(destination_library)
        || libraries
            .get(source_library)
            .is_some_and(|library| library.folder_structure_static)
        || libraries
            .get(destination_library)
            .is_some_and(|library| library.folder_structure_static)
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let source = state.library_root.join(&source_path);
    let destination_dir = state.library_root.join(&destination_path);
    if !(source.is_file() || source.is_dir()) || !destination_dir.is_dir() {
        return Err(StatusCode::NOT_FOUND);
    }
    let Some(name) = source.file_name() else {
        return Err(StatusCode::BAD_REQUEST);
    };
    let mut destination = destination_dir.join(name);
    if destination.exists() {
        if request.conflict_strategy == Some(ConflictStrategy::AutoRename) {
            destination = next_available_name(&destination_dir, name);
        } else {
            return Err(StatusCode::CONFLICT);
        }
    }
    let destination_name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_owned();
    let destination_item_path = format!(
        "{}/{}",
        destination_path.trim_end_matches('/'),
        destination_name
    );
    let _guard = state.persistence_lock.lock().await;
    match rename_with_retry(&source, &destination).await {
        Ok(()) => {
            if persist_moved_metadata(
                &state,
                &[(source_path.clone(), destination_item_path.clone())],
            )
            .await
            .is_err()
            {
                let _ = rename_with_retry(&destination, &source).await;
                return Err(StatusCode::INTERNAL_SERVER_ERROR);
            }
            invalidate_library_cache(&state).await;
            tracing::info!(event = "media_moved", user = %user.name, source = %source_path, destination = %destination_item_path, "Media moved");
            Ok(Json(MediaMutationResponse {
                path: destination_item_path,
                name: destination_name,
            }))
        }
        Err(error) => {
            tracing::error!(%error, source = %source_path, destination = %destination_path, "Media move failed");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

pub(crate) async fn move_media_batch(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<BatchMoveMediaRequest>,
) -> Result<Json<BatchMoveMediaResponse>, StatusCode> {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return Err(StatusCode::UNAUTHORIZED);
    };
    if request.source_paths.is_empty() || request.source_paths.len() > 5_000 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let destination_path = request.destination_path.trim().replace('\\', "/");
    let Some(destination_library) = destination_path
        .split('/')
        .next()
        .filter(|part| !part.is_empty())
    else {
        return Err(StatusCode::BAD_REQUEST);
    };
    if !safe_relative_path(&destination_path) || !is_library_path(destination_library) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let libraries = read_libraries(&state).await;
    let can_move_in = |library: &str| {
        user.is_admin
            || libraries.get(library).is_some_and(|config| {
                config
                    .members
                    .iter()
                    .any(|member| member.name.eq_ignore_ascii_case(&user.name) && member.can_move)
            })
    };
    if !can_move_in(destination_library)
        || libraries
            .get(destination_library)
            .is_some_and(|library| library.folder_structure_static)
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let destination_dir = state.library_root.join(&destination_path);
    if !destination_dir.is_dir() {
        return Err(StatusCode::NOT_FOUND);
    }

    let mut sources = HashSet::new();
    let mut destinations = HashSet::new();
    let mut moves = Vec::with_capacity(request.source_paths.len());
    for source_path in request.source_paths {
        let source_path = source_path.trim().replace('\\', "/");
        let Some(source_library) = source_path
            .split('/')
            .next()
            .filter(|part| !part.is_empty())
        else {
            return Err(StatusCode::BAD_REQUEST);
        };
        if !safe_relative_path(&source_path)
            || !is_library_path(source_library)
            || source_path == source_library
            || destination_path.starts_with(&format!("{source_path}/"))
            || !can_move_in(source_library)
            || libraries
                .get(source_library)
                .is_some_and(|library| library.folder_structure_static)
            || !sources.insert(source_path.clone())
        {
            return Err(StatusCode::BAD_REQUEST);
        }
        let source = state.library_root.join(&source_path);
        if !(source.is_file() || source.is_dir()) {
            return Err(StatusCode::NOT_FOUND);
        }
        let Some(name) = source.file_name() else {
            return Err(StatusCode::BAD_REQUEST);
        };
        let mut destination = destination_dir.join(name);
        if destination.exists() || destinations.contains(&destination) {
            if request.conflict_strategy == Some(ConflictStrategy::AutoRename) {
                destination = next_available_name_excluding(&destination_dir, name, &destinations);
            } else {
                return Err(StatusCode::CONFLICT);
            }
        }
        destinations.insert(destination.clone());
        let destination_item_path = format!(
            "{}/{}",
            destination_path.trim_end_matches('/'),
            destination
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
        );
        moves.push((source_path, source, destination_item_path, destination));
    }

    let _guard = state.persistence_lock.lock().await;
    let mut completed = 0usize;
    for (source_path, source, _destination_item_path, destination) in &moves {
        if let Err(error) = rename_with_retry(source, destination).await {
            for (_, moved_source, _, moved_destination) in moves[..completed].iter().rev() {
                let _ = rename_with_retry(moved_destination, moved_source).await;
            }
            tracing::error!(%error, source = %source_path, destination = %destination_path, "Batch media move failed");
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
        completed += 1;
    }
    let path_moves = moves
        .iter()
        .map(|(source, _, destination, _)| (source.clone(), destination.clone()))
        .collect::<Vec<_>>();
    if persist_moved_metadata(&state, &path_moves).await.is_err() {
        for (_, source, _, destination) in moves[..completed].iter().rev() {
            let _ = rename_with_retry(destination, source).await;
        }
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    invalidate_library_cache(&state).await;
    tracing::info!(
        event = "media_batch_moved",
        user = %user.name,
        destination = %destination_path,
        moved_count = moves.len(),
        "Media batch moved"
    );
    Ok(Json(BatchMoveMediaResponse {
        moved_count: moves.len(),
    }))
}

pub(crate) fn rewrite_path_prefix(value: &str, source: &str, destination: &str) -> String {
    if value == source {
        return destination.to_owned();
    }
    value
        .strip_prefix(source)
        .and_then(|suffix| suffix.strip_prefix('/'))
        .map(|suffix| format!("{destination}/{suffix}"))
        .unwrap_or_else(|| value.to_owned())
}

pub(crate) fn swap_exact_path(value: &str, left: &str, right: &str) -> String {
    if value == left {
        right.to_owned()
    } else if value == right {
        left.to_owned()
    } else {
        value.to_owned()
    }
}

pub(crate) fn swap_all_media_paths(states: &mut UserStates, left: &str, right: &str) {
    for user_state in states.users.values_mut() {
        user_state.favorites = user_state
            .favorites
            .iter()
            .map(|path| swap_exact_path(path, left, right))
            .collect();
        user_state.playback = user_state
            .playback
            .iter()
            .map(|(path, playback)| (swap_exact_path(path, left, right), playback.clone()))
            .collect();
        user_state.last_accessed = user_state
            .last_accessed
            .iter()
            .map(|(path, timestamp)| (swap_exact_path(path, left, right), *timestamp))
            .collect();
        user_state.tags = user_state
            .tags
            .iter()
            .map(|(path, tags)| (swap_exact_path(path, left, right), tags.clone()))
            .collect();
        for playlist in user_state.playlists.values_mut() {
            playlist.paths = playlist
                .paths
                .iter()
                .map(|path| swap_exact_path(path, left, right))
                .collect();
        }
    }
}

pub(crate) fn swap_storage_paths(ledger: &mut StorageLedger, left: &str, right: &str) {
    for allocation in &mut ledger.allocations {
        if allocation.trash_id.is_some() {
            continue;
        }
        allocation.path = swap_exact_path(&allocation.path, left, right);
    }
}

pub(crate) async fn rename_media(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<RenameMediaRequest>,
) -> Result<Json<MediaMutationResponse>, StatusCode> {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return Err(StatusCode::UNAUTHORIZED);
    };
    let source_path = request.source_path.trim().replace('\\', "/");
    let requested_name = request.new_name.trim();
    let Some((library_path, _)) = source_path.split_once('/') else {
        return Err(StatusCode::BAD_REQUEST);
    };
    if !safe_relative_path(&source_path)
        || !is_library_path(library_path)
        || requested_name.is_empty()
        || requested_name.chars().count() > 255
        || matches!(requested_name, "." | "..")
        || Path::new(requested_name)
            .file_name()
            .and_then(|name| name.to_str())
            != Some(requested_name)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let _guard = state.persistence_lock.lock().await;
    let original_libraries = read_libraries(&state).await;
    let allowed = user.is_admin
        || original_libraries.get(library_path).is_some_and(|config| {
            config
                .members
                .iter()
                .any(|member| member.name.eq_ignore_ascii_case(&user.name) && member.can_rename)
        });
    if !allowed {
        return Err(StatusCode::FORBIDDEN);
    }
    let source = state.library_root.join(&source_path);
    if !(source.is_file() || source.is_dir()) {
        return Err(StatusCode::NOT_FOUND);
    }
    // File extensions are format identifiers, not part of the user-editable
    // display name. Preserve them even if a client calls this endpoint directly.
    let mut new_name = if source.is_file() {
        match source.extension().and_then(|extension| extension.to_str()) {
            Some(extension) if !extension.is_empty() => {
                let duplicate_extension = Path::new(requested_name)
                    .extension()
                    .and_then(|value| value.to_str())
                    .is_some_and(|value| value.eq_ignore_ascii_case(extension));
                let stem = if duplicate_extension {
                    requested_name
                        .strip_suffix(&format!(".{extension}"))
                        .or_else(|| requested_name.rsplit_once('.').map(|(stem, _)| stem))
                        .unwrap_or(requested_name)
                } else {
                    requested_name
                };
                format!("{stem}.{extension}")
            }
            _ => requested_name.to_owned(),
        }
    } else {
        requested_name.to_owned()
    };
    if new_name.chars().count() > 255 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let Some(parent) = source.parent() else {
        return Err(StatusCode::BAD_REQUEST);
    };
    let mut destination = parent.join(&new_name);
    let mut destination_path = match Path::new(&source_path)
        .parent()
        .and_then(|parent| parent.to_str())
    {
        Some(parent) => format!("{}/{}", parent.replace('\\', "/"), new_name),
        None => return Err(StatusCode::BAD_REQUEST),
    };
    if destination_path == source_path {
        return Ok(Json(MediaMutationResponse {
            path: source_path,
            name: new_name,
        }));
    }
    let source_was_directory = source.is_dir();
    let mut destination_exists = destination.exists();
    if destination_exists && request.conflict_strategy == Some(ConflictStrategy::AutoRename) {
        destination = next_available_name(parent, std::ffi::OsStr::new(&new_name));
        new_name = destination
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(&new_name)
            .to_owned();
        destination_path = match Path::new(&source_path).parent().and_then(|parent| parent.to_str()) {
            Some(parent) => format!("{}/{}", parent.replace('\\', "/"), new_name),
            None => return Err(StatusCode::BAD_REQUEST),
        };
        destination_exists = false;
    }
    let swapping = destination_exists && source.is_file() && destination.is_file();
    if destination_exists && !swapping {
        return Err(StatusCode::CONFLICT);
    }
    if source_was_directory
        && original_libraries
            .get(library_path)
            .is_some_and(|library| library.folder_structure_static)
    {
        tracing::warn!(user = %user.name, source_path, "Rename rejected: folder structure is static");
        return Err(StatusCode::FORBIDDEN);
    }
    let original_states = read_user_states(&state.user_state_path).await;
    let original_covers = read_folder_covers(&state.folder_covers_path).await;
    let original_ledger = read_storage_ledger(&state.storage_path).await;
    let mut next_libraries = original_libraries.clone();
    if source_was_directory {
        let source_relative = source_path
            .strip_prefix(&format!("{library_path}/"))
            .unwrap_or("");
        let destination_relative = destination_path
            .strip_prefix(&format!("{library_path}/"))
            .unwrap_or("");
        if let Some(library) = next_libraries.get_mut(library_path) {
            library.title_folders = library
                .title_folders
                .iter()
                .map(|path| rewrite_path_prefix(path, source_relative, destination_relative))
                .collect();
        }
    }
    let mut next_states = original_states.clone();
    let mut next_covers = serde_json::Map::new();
    let mut next_ledger = original_ledger.clone();
    if swapping {
        swap_all_media_paths(&mut next_states, &source_path, &destination_path);
        for (path, cover) in &original_covers {
            next_covers.insert(
                swap_exact_path(path, &source_path, &destination_path),
                cover.clone(),
            );
        }
        swap_storage_paths(&mut next_ledger, &source_path, &destination_path);
    } else {
        rewrite_all_media_paths(&mut next_states, &source_path, &destination_path);
        for (path, cover) in &original_covers {
            next_covers.insert(
                rewrite_path_prefix(path, &source_path, &destination_path),
                cover.clone(),
            );
        }
        rewrite_storage_paths(&mut next_ledger, &source_path, &destination_path);
    }
    if swapping {
        let temp_name = format!(".tms-swap-{}-{}", std::process::id(), unix_now());
        let temporary = parent.join(&temp_name);
        if temporary.exists() {
            return Err(StatusCode::CONFLICT);
        }
        if let Err(error) = rename_with_retry(&source, &temporary).await {
            tracing::warn!(user = %user.name, source = %source_path, destination = %destination_path, %error, "Swap rename failed at first step");
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
        if let Err(error) = rename_with_retry(&destination, &source).await {
            let _ = rename_with_retry(&temporary, &source).await;
            tracing::warn!(user = %user.name, source = %source_path, destination = %destination_path, %error, "Swap rename failed at second step");
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
        if let Err(error) = rename_with_retry(&temporary, &destination).await {
            let _ = rename_with_retry(&source, &destination).await;
            let _ = rename_with_retry(&temporary, &source).await;
            tracing::warn!(user = %user.name, source = %source_path, destination = %destination_path, %error, "Swap rename failed at third step");
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    } else if let Err(error) = rename_with_retry(&source, &destination).await {
        tracing::warn!(
            user = %user.name,
            source = %source_path,
            destination = %destination_path,
            %error,
            "Rename failed"
        );
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    let libraries_status = write_libraries(&state.libraries_path, &next_libraries).await;
    let states_status = write_user_states(&state.user_state_path, &next_states).await;
    let covers_status = write_folder_covers(&state.folder_covers_path, &next_covers)
        .await
        .map(|_| StatusCode::NO_CONTENT)
        .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let storage_status = write_storage_ledger(&state.storage_path, &next_ledger).await;
    if libraries_status != StatusCode::NO_CONTENT
        || states_status != StatusCode::NO_CONTENT
        || covers_status != StatusCode::NO_CONTENT
        || storage_status.is_err()
    {
        if swapping {
            let temp_name = format!(".tms-swap-rollback-{}-{}", std::process::id(), unix_now());
            let temporary = parent.join(&temp_name);
            let _ = rename_with_retry(&destination, &temporary).await;
            let _ = rename_with_retry(&source, &destination).await;
            let _ = rename_with_retry(&temporary, &source).await;
        } else {
            let _ = rename_with_retry(&destination, &source).await;
        }
        let _ = write_libraries(&state.libraries_path, &original_libraries).await;
        let _ = write_user_states(&state.user_state_path, &original_states).await;
        let _ = write_folder_covers(&state.folder_covers_path, &original_covers).await;
        let _ = write_storage_ledger(&state.storage_path, &original_ledger).await;
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    {
        let mut durations = state.library_duration_cache.lock().await;
        if source_was_directory {
            let prefix = format!("{source_path}/");
            let to_update: Vec<(String, String, CachedLibraryDuration)> = durations
                .iter()
                .filter(|(path, _)| path.starts_with(&prefix))
                .map(|(path, duration)| {
                    (
                        path.clone(),
                        rewrite_path_prefix(path, &source_path, &destination_path),
                        duration.clone(),
                    )
                })
                .collect();
            for (old_path, new_path, duration) in to_update {
                durations.remove(&old_path);
                durations.insert(new_path, duration);
            }
        } else if swapping {
            let left = durations.remove(&source_path);
            let right = durations.remove(&destination_path);
            if let Some(duration) = right {
                durations.insert(source_path.clone(), duration);
            }
            if let Some(duration) = left {
                durations.insert(destination_path.clone(), duration);
            }
        } else if let Some(duration) = durations.remove(&source_path) {
            durations.insert(destination_path.clone(), duration);
        }
    }
    invalidate_library_cache(&state).await;
    tracing::info!(
        event = if swapping { "media_swapped" } else { "media_renamed" },
        user = %user.name,
        source = %source_path,
        destination = %destination_path,
        "Media renamed"
    );
    Ok(Json(MediaMutationResponse {
        path: destination_path,
        name: new_name,
    }))
}

// Antivirus, Explorer, and download clients can hold a handle briefly after a
// folder changes. Keep the delete request alive long enough for that handle to
// close, instead of making users repeatedly retry the same Trash action.
pub(crate) const RENAME_RETRY_ATTEMPTS: usize = 60;

pub(crate) const RENAME_RETRY_DELAY: Duration = Duration::from_millis(500);

pub(crate) fn is_transient_rename_error(error: &std::io::Error) -> bool {
    matches!(error.kind(), std::io::ErrorKind::PermissionDenied)
        || matches!(error.raw_os_error(), Some(32 | 33))
}

/// Windows may temporarily deny a rename while a media reader or downloader is
/// releasing a handle. A trash operation should wait through that brief lock
/// rather than failing immediately and leaving the item in the library.
pub(crate) async fn rename_with_retry(source: &Path, destination: &Path) -> std::io::Result<()> {
    for attempt in 0..RENAME_RETRY_ATTEMPTS {
        match move_path(source, destination).await {
            Ok(()) => return Ok(()),
            Err(error)
                if is_transient_rename_error(&error) && attempt + 1 < RENAME_RETRY_ATTEMPTS =>
            {
                tracing::debug!(
                    source = %source.display(),
                    destination = %destination.display(),
                    attempt = attempt + 1,
                    %error,
                    "Media path is temporarily locked; retrying rename"
                );
                tokio::time::sleep(RENAME_RETRY_DELAY).await;
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("rename retry loop always returns")
}

/// Windows Explorer can move folders that the lower-level rename APIs reject,
/// and it transparently handles a move between two drive volumes. Use its
/// filesystem provider for Trash and library moves on Windows; other platforms
/// use the normal filesystem rename operation.
pub(crate) async fn move_path(source: &Path, destination: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        // Files in the same library volume can use a direct rename. Starting
        // PowerShell for every selected track made large music moves look stuck.
        // Keep the Explorer-compatible provider for folders and as a fallback
        // for cross-volume file moves.
        if source.is_file() {
            match native_move(source, destination).await {
                Ok(()) => Ok(()),
                Err(_) => windows_shell_move(source, destination).await,
            }
        } else {
            windows_shell_move(source, destination).await
        }
    }
    #[cfg(not(windows))]
    {
        native_move(source, destination).await
    }
}

pub(crate) async fn native_move(source: &Path, destination: &Path) -> std::io::Result<()> {
    let source = source.to_owned();
    let destination = destination.to_owned();
    tokio::task::spawn_blocking(move || native_move_blocking(&source, &destination))
        .await
        .map_err(std::io::Error::other)?
}

pub(crate) fn native_move_blocking(source: &Path, destination: &Path) -> std::io::Result<()> {
    std::fs::rename(source, destination)
}

#[cfg(windows)]
pub(crate) async fn windows_shell_move(source: &Path, destination: &Path) -> std::io::Result<()> {
    let status = hidden_async_command("powershell.exe")
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Move-Item -LiteralPath $env:TMS_MOVE_SOURCE -Destination $env:TMS_MOVE_DESTINATION -ErrorAction Stop",
        ])
        .env("TMS_MOVE_SOURCE", source)
        .env("TMS_MOVE_DESTINATION", destination)
        .status()
        .await?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other("Windows shell move failed"))
    }
}
