//! Whole-file uploads. Resumable uploads live in `uploads`.
use super::*;

pub(crate) async fn upload_file(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> StatusCode {
    let Some(user) = authenticated_user(&state, &headers).await else {
        tracing::warn!("Upload rejected: no authenticated user");
        return StatusCode::UNAUTHORIZED;
    };
    let upload_started_at = Instant::now();
    let mut parent_path = None;
    let mut relative_path = None;
    let mut declared_size = None;
    loop {
        let mut field = match multipart.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(error) => {
                tracing::warn!(%error, user = %user.name, "Upload rejected: invalid multipart request");
                return StatusCode::BAD_REQUEST;
            }
        };
        let field_name = field.name().map(str::to_owned);
        if field_name.as_deref() == Some("parent_path") {
            parent_path = match field.text().await {
                Ok(path) => Some(path.trim().replace('\\', "/")),
                Err(error) => {
                    tracing::warn!(%error, user = %user.name, "Upload rejected: could not read parent path");
                    return StatusCode::BAD_REQUEST;
                }
            };
            continue;
        }
        if field_name.as_deref() == Some("relative_path") {
            // Plain (non-folder) file pickers, including phone galleries,
            // report an empty relative path; the file name is used instead.
            relative_path = match field.text().await {
                Ok(path) => Some(path.trim().replace('\\', "/")).filter(|path| !path.is_empty()),
                Err(error) => {
                    tracing::warn!(%error, user = %user.name, "Upload rejected: could not read relative path");
                    return StatusCode::BAD_REQUEST;
                }
            };
            continue;
        }
        if field_name.as_deref() == Some("file_size") {
            declared_size = field
                .text()
                .await
                .ok()
                .and_then(|value| value.trim().parse::<u64>().ok())
                .filter(|value| *value > 0);
            if declared_size.is_none() {
                tracing::warn!(user = %user.name, "Upload rejected: missing or invalid file size");
                return StatusCode::BAD_REQUEST;
            }
            continue;
        }
        if field_name.as_deref() != Some("file") {
            continue;
        }
        let Some(parent_path) = parent_path.as_deref() else {
            tracing::warn!(user = %user.name, "Upload rejected: file sent before parent path");
            return StatusCode::BAD_REQUEST;
        };
        let Some(declared_size) = declared_size else {
            tracing::warn!(user = %user.name, parent_path, "Upload rejected: file sent before file size");
            return StatusCode::BAD_REQUEST;
        };
        let Some(filename) = field
            .file_name()
            .and_then(|name| Path::new(name).file_name())
            .and_then(|name| name.to_str())
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
        else {
            tracing::warn!(user = %user.name, parent_path, file_name = ?field.file_name(), "Upload rejected: missing or invalid file name");
            return StatusCode::BAD_REQUEST;
        };
        let relative_path = relative_path.as_deref().unwrap_or(&filename);
        tracing::info!(event = "upload_started", user = %user.name, parent_path, relative_path, request_bytes = ?headers.get("content-length").and_then(|value| value.to_str().ok()), "Upload started");
        let uploads::UploadTarget {
            content_type,
            destination_dir,
            destination,
        } = match uploads::resolve_upload_target(&state, &user, parent_path, relative_path, &filename).await {
            Ok(target) => target,
            Err((status, _)) => return status,
        };
        let Some(destination_parent) = destination.parent() else {
            return StatusCode::BAD_REQUEST;
        };
        if let Err(error) = tokio::fs::create_dir_all(destination_parent).await {
            tracing::error!(%error, destination = %destination.display(), "Upload failed: could not create destination folders");
            return StatusCode::INTERNAL_SERVER_ERROR;
        }
        let reservation_id = format!("upload-{}", uuid::Uuid::new_v4());
        {
            let _guard = state.persistence_lock.lock().await;
            let mut ledger = read_storage_ledger(&state.storage_path).await;
            reconcile_storage_ledger(&state, &mut ledger).await;
            if !reserve_storage(&mut ledger, &user, &reservation_id, "upload", declared_size) {
                tracing::warn!(user = %user.name, parent_path, filename, declared_size, "Upload rejected: storage quota exceeded");
                return StatusCode::INSUFFICIENT_STORAGE;
            }
            if write_storage_ledger(&state.storage_path, &ledger)
                .await
                .is_err()
            {
                return StatusCode::INTERNAL_SERVER_ERROR;
            }
        }
        let temporary =
            destination_parent.join(format!(".{filename}.{}.uploading", uuid::Uuid::new_v4()));
        let mut file = match tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .await
        {
            Ok(file) => file,
            Err(error) => {
                tracing::error!(%error, temporary = %temporary.display(), "Upload failed: could not create temporary file");
                release_persisted_reservation(&state, &reservation_id).await;
                return StatusCode::INTERNAL_SERVER_ERROR;
            }
        };
        let mut received_bytes = 0_u64;
        loop {
            let chunk = match field.chunk().await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                Err(error) => {
                    tracing::error!(%error, filename, "Upload failed while receiving file data");
                    let _ = tokio::fs::remove_file(&temporary).await;
                    release_persisted_reservation(&state, &reservation_id).await;
                    return StatusCode::INTERNAL_SERVER_ERROR;
                }
            };
            received_bytes = received_bytes.saturating_add(chunk.len() as u64);
            if received_bytes > declared_size {
                tracing::warn!(user = %user.name, parent_path, filename, declared_size, received_bytes, "Upload rejected: file is larger than its declared size");
                drop(file);
                let _ = tokio::fs::remove_file(&temporary).await;
                release_persisted_reservation(&state, &reservation_id).await;
                return StatusCode::INSUFFICIENT_STORAGE;
            }
            if let Err(error) = file.write_all(&chunk).await {
                tracing::error!(%error, temporary = %temporary.display(), "Upload failed while writing file data");
                let _ = tokio::fs::remove_file(&temporary).await;
                release_persisted_reservation(&state, &reservation_id).await;
                return StatusCode::INTERNAL_SERVER_ERROR;
            }
        }
        if received_bytes == 0 {
            tracing::warn!(user = %user.name, parent_path, filename, "Upload rejected: file is empty");
            drop(file);
            let _ = tokio::fs::remove_file(&temporary).await;
            release_persisted_reservation(&state, &reservation_id).await;
            return StatusCode::BAD_REQUEST;
        }
        if let Err(error) = file.flush().await {
            tracing::error!(%error, temporary = %temporary.display(), "Upload failed while flushing file");
            let _ = tokio::fs::remove_file(&temporary).await;
            release_persisted_reservation(&state, &reservation_id).await;
            return StatusCode::INTERNAL_SERVER_ERROR;
        }
        if let Err(error) = tokio::fs::rename(&temporary, &destination).await {
            tracing::error!(%error, temporary = %temporary.display(), destination = %destination.display(), "Upload failed while finalizing file");
            let _ = tokio::fs::remove_file(&temporary).await;
            release_persisted_reservation(&state, &reservation_id).await;
            return StatusCode::INTERNAL_SERVER_ERROR;
        }
        let mut final_path = format!("{}/{}", parent_path.trim_end_matches('/'), relative_path);
        if upload_should_organize_movie_tv(&content_type, relative_path) {
            match organize_movie_tv_media(&state, &destination, &destination_dir, &filename, None)
                .await
            {
                Ok(result) => {
                    if let Some((_, organized)) = result.moves.first()
                        && let Ok(relative) = organized.strip_prefix(&state.library_root)
                    {
                        final_path = relative.to_string_lossy().replace('\\', "/");
                    }
                    tracing::info!(user = %user.name, parent_path, relative_path, episodes = result.moved, "Uploaded Movies & TV media organized into the library");
                }
                Err(error) => {
                    tracing::info!(user = %user.name, parent_path, relative_path, error = %error.message, "Uploaded Movies & TV media was left in its selected folder")
                }
            }
        }
        {
            let _guard = state.persistence_lock.lock().await;
            let mut ledger = read_storage_ledger(&state.storage_path).await;
            finalize_storage_reservation(
                &mut ledger,
                &reservation_id,
                user.id,
                "upload",
                None,
                &[(final_path.clone(), received_bytes)],
            );
            let saved = write_storage_ledger(&state.storage_path, &ledger)
                .await
                .is_ok();
            drop(_guard);
            if !saved {
                let _ = tokio::fs::remove_file(state.library_root.join(&final_path)).await;
                release_persisted_reservation(&state, &reservation_id).await;
                return StatusCode::INTERNAL_SERVER_ERROR;
            }
        }
        let upload_elapsed = upload_started_at.elapsed();
        let upload_mebibytes_per_second =
            received_bytes as f64 / (1024.0 * 1024.0) / upload_elapsed.as_secs_f64().max(0.001);
        tracing::info!(
            event = "upload_completed",
            user = %user.name,
            parent_path,
            relative_path,
            uploaded_bytes = received_bytes,
            upload_duration_ms = upload_elapsed.as_millis() as u64,
            upload_mebibytes_per_second,
            "Upload completed"
        );
        invalidate_library_cache(&state).await;
        return StatusCode::CREATED;
    }
    tracing::warn!(user = %user.name, "Upload rejected: no file field supplied");
    StatusCode::BAD_REQUEST
}

pub(crate) fn valid_upload_extension(content_type: &str, extension: &str) -> bool {
    const VIDEO: [&str; 12] = [
        "mp4", "mkv", "webm", "mov", "avi", "m4v", "mpeg", "mpg", "wmv", "3gp", "ts", "m2ts",
    ];
    const AUDIO: [&str; 11] = [
        "mp3", "m4a", "aac", "wav", "flac", "ogg", "oga", "opus", "wma", "aiff", "alac",
    ];
    const IMAGE: [&str; 11] = [
        "jpg", "jpeg", "png", "gif", "webp", "bmp", "tif", "tiff", "avif", "heic", "heif",
    ];
    content_type == "files"
        || VIDEO.contains(&extension)
        || (content_type != "movies_tv"
            && (AUDIO.contains(&extension) || IMAGE.contains(&extension)))
}

pub(crate) fn upload_should_organize_movie_tv(content_type: &str, _relative_path: &str) -> bool {
    content_type == "movies_tv"
}
