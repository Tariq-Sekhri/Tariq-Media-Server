//! Uploaded and automatic folder covers.
use super::*;

pub(crate) async fn folder_covers(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Map<String, Value>>, StatusCode> {
    let user = authenticated_user(&state, &headers)
        .await
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let libraries = read_libraries(&state).await;
    let mut covers = read_all_folder_covers(&state).await;
    covers.retain(|path, _| can_view_library_path(&user, &libraries, path));
    Ok(Json(covers))
}

/// Folder art must be an image, not a browser-decoded video: mobile browsers
/// routinely abandon muted preview videos while cards are scrolling. Generated
/// covers live separately from manually uploaded covers so resetting a custom
/// image goes back to the durable automatic JPEG instead of redoing FFmpeg.
pub(crate) async fn generate_automatic_folder_cover(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<AutomaticFolderCoverRequest>,
) -> Result<Json<Value>, StatusCode> {
    if !authenticated_user(&state, &headers)
        .await
        .is_some_and(|user| has_admin_capability(&user, |permissions| permissions.manage_libraries))
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let folder_path = request.folder_path.trim();
    let folder = safe_library_path(&state.library_root, folder_path)?;
    if !folder.is_dir() {
        return Err(StatusCode::NOT_FOUND);
    }
    // Title and season artwork comes from the metadata provider.  Never turn
    // a release screenshot, NFO-adjacent image, or episode frame into the
    // catalog poster just because it happens to live below a Movies & TV
    // folder.
    if is_movies_tv_folder_path(folder_path, &read_libraries(&state).await) {
        return Err(StatusCode::CONFLICT);
    }

    let custom_covers = read_folder_covers(&state.folder_covers_path).await;
    let replaced_custom_filename = custom_covers
        .get(folder_path)
        .and_then(Value::as_str)
        .map(str::to_owned);
    if !request.refresh {
        if let Some(filename) = replaced_custom_filename
            .as_deref()
            .filter(|filename| state.folder_covers_dir.join(filename).is_file())
        {
            return Ok(Json(serde_json::json!({ "filename": filename })));
        }
    }
    let automatic_covers = read_folder_covers(&state.automatic_folder_covers_path).await;
    let previous_filename = automatic_covers
        .get(folder_path)
        .and_then(Value::as_str)
        .map(str::to_owned);
    if !request.refresh {
        if let Some(filename) = previous_filename
            .as_deref()
            .filter(|filename| state.folder_covers_dir.join(filename).is_file())
        {
            return Ok(Json(serde_json::json!({ "filename": filename })));
        }
    }
    let previous_cover = previous_filename
        .as_deref()
        .map(|filename| state.folder_covers_dir.join(filename))
        .filter(|path| path.is_file())
        .or_else(|| {
            replaced_custom_filename
                .as_deref()
                .map(|filename| state.folder_covers_dir.join(filename))
                .filter(|path| path.is_file())
        });

    // Folder covers and trickplay share this lock: one low-priority FFmpeg
    // process is enough, and preview work must never compete with playback.
    let _preview_lock = state.trickplay_run_lock.lock().await;
    let seed = if request.refresh {
        format!("{folder_path}:{}", uuid::Uuid::new_v4())
    } else {
        folder_path.to_owned()
    };
    let candidate_seed = seed.clone();
    let scan_root = state.library_root.clone();
    let scan_folder = folder.clone();
    let candidate = tokio::task::spawn_blocking(move || {
        automatic_folder_cover_candidate(
            &scan_root,
            &scan_folder,
            &candidate_seed,
            previous_cover.as_deref(),
            request.refresh,
        )
    })
    .await
    .ok()
    .flatten()
    .ok_or(StatusCode::NOT_FOUND)?;

    if candidate.1 == "video" && !state.ffmpeg_path.is_file() {
        tracing::warn!(folder = %folder_path, ffmpeg = %state.ffmpeg_path.display(), "Cannot create automatic video folder cover because FFmpeg is unavailable");
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    tokio::fs::create_dir_all(&state.folder_covers_dir)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let filename = automatic_folder_cover_filename(
        folder_path,
        &candidate.0,
        candidate.1,
        request.refresh.then_some(seed.as_str()),
    );
    let output = state.folder_covers_dir.join(&filename);
    let staging_extension = if candidate.1 == "image" {
        candidate
            .0
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("jpg")
            .to_owned()
    } else {
        "jpg".to_owned()
    };
    let staging = state
        .folder_covers_dir
        .join(format!("{filename}.tmp.{staging_extension}"));
    let created = if candidate.1 == "image" {
        tokio::fs::copy(&candidate.0, &staging).await.is_ok()
    } else {
        create_video_folder_cover(&state, &candidate.0, &staging, folder_path).await
    };
    if !created || !staging.is_file() {
        let _ = tokio::fs::remove_file(&staging).await;
        tracing::warn!(folder = %folder_path, source = %candidate.0.display(), kind = candidate.1, "Could not create automatic folder cover");
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    tokio::fs::rename(&staging, &output)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let _guard = state.persistence_lock.lock().await;
    if request.refresh {
        let mut saved_custom_covers = read_folder_covers(&state.folder_covers_path).await;
        if let Some(previous_filename) = saved_custom_covers
            .remove(folder_path)
            .and_then(|value| value.as_str().map(str::to_owned))
        {
            write_folder_covers(&state.folder_covers_path, &saved_custom_covers).await?;
            let _ = tokio::fs::remove_file(state.folder_covers_dir.join(previous_filename)).await;
        }
    }
    let mut saved = read_folder_covers(&state.automatic_folder_covers_path).await;
    if request.refresh {
        if let Some(previous_filename) = saved
            .remove(folder_path)
            .and_then(|value| value.as_str().map(str::to_owned))
        {
            if previous_filename != filename {
                let _ =
                    tokio::fs::remove_file(state.folder_covers_dir.join(previous_filename)).await;
            }
        }
    }
    saved.insert(folder_path.to_owned(), Value::String(filename.clone()));
    write_folder_covers(&state.automatic_folder_covers_path, &saved).await?;
    tracing::info!(folder = %folder_path, source = %candidate.0.display(), kind = candidate.1, cover = %filename, "Generated persistent automatic folder cover");
    Ok(Json(serde_json::json!({ "filename": filename })))
}

pub(crate) async fn update_folder_cover(
    State(state): State<AppState>,
    headers: HeaderMap,
    bytes: Bytes,
) -> impl IntoResponse {
    if !authenticated_user(&state, &headers)
        .await
        .is_some_and(|user| has_admin_capability(&user, |permissions| permissions.manage_libraries))
    {
        return StatusCode::FORBIDDEN;
    }
    let Some(folder_path) = headers
        .get("x-folder-path")
        .and_then(|value| value.to_str().ok())
    else {
        return StatusCode::BAD_REQUEST;
    };
    let Some(content_type) = headers
        .get("content-type")
        .and_then(|value| value.to_str().ok())
    else {
        return StatusCode::BAD_REQUEST;
    };
    if folder_path.trim().is_empty()
        || !content_type.starts_with("image/")
        || bytes.is_empty()
        || bytes.len() > 25 * 1024 * 1024
    {
        return StatusCode::BAD_REQUEST;
    }
    let extension = match content_type.split(';').next().unwrap_or("") {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/avif" => "avif",
        _ => return StatusCode::UNSUPPORTED_MEDIA_TYPE,
    };
    let _guard = state.persistence_lock.lock().await;
    let mut hasher = DefaultHasher::new();
    folder_path.hash(&mut hasher);
    bytes.hash(&mut hasher);
    let filename = format!("{:016x}.{extension}", hasher.finish());
    if tokio::fs::create_dir_all(&state.folder_covers_dir)
        .await
        .is_err()
        || tokio::fs::write(state.folder_covers_dir.join(&filename), bytes)
            .await
            .is_err()
    {
        return StatusCode::INTERNAL_SERVER_ERROR;
    }
    let mut covers = read_folder_covers(&state.folder_covers_path).await;
    covers.insert(folder_path.to_owned(), Value::String(filename));
    if write_folder_covers(&state.folder_covers_path, &covers)
        .await
        .is_ok()
    {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

pub(crate) async fn clear_folder_cover(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !authenticated_user(&state, &headers)
        .await
        .is_some_and(|user| has_admin_capability(&user, |permissions| permissions.manage_libraries))
    {
        return StatusCode::FORBIDDEN;
    }
    let Some(folder_path) = headers
        .get("x-folder-path")
        .and_then(|value| value.to_str().ok())
    else {
        return StatusCode::BAD_REQUEST;
    };
    let _guard = state.persistence_lock.lock().await;
    let mut covers = read_folder_covers(&state.folder_covers_path).await;
    if let Some(filename) = covers
        .remove(folder_path)
        .and_then(|value| value.as_str().map(str::to_owned))
    {
        let _ = tokio::fs::remove_file(state.folder_covers_dir.join(filename)).await;
    }
    if write_folder_covers(&state.folder_covers_path, &covers)
        .await
        .is_ok()
    {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

pub(crate) async fn read_folder_covers(path: &Path) -> serde_json::Map<String, Value> {
    read_persisted_json(path).await.unwrap_or_default()
}

pub(crate) async fn read_all_folder_covers(state: &AppState) -> serde_json::Map<String, Value> {
    let mut covers = read_folder_covers(&state.automatic_folder_covers_path).await;
    // Older versions generated automatic covers for every folder.  Do not
    // return those legacy images for catalog folders; manually uploaded covers
    // below still take precedence and are intentionally retained.
    let libraries = read_libraries(state).await;
    covers.retain(|folder_path, _| !is_movies_tv_folder_path(folder_path, &libraries));
    covers.extend(read_folder_covers(&state.folder_covers_path).await);
    covers
}

pub(crate) fn is_movies_tv_folder_path(
    folder_path: &str,
    libraries: &BTreeMap<String, LibraryConfig>,
) -> bool {
    folder_path
        .split('/')
        .next()
        .and_then(|library_name| libraries.get(library_name))
        .is_some_and(|library| library.content_type == "movies_tv")
}

pub(crate) async fn write_folder_covers(
    path: &Path,
    covers: &serde_json::Map<String, Value>,
) -> Result<(), StatusCode> {
    write_persisted_json(path, covers).await
}

/// First-time automatic covers prefer a real image. A user-triggered refresh,
/// however, chooses from both images and video frames so "Change cover" can
/// actually rotate through all available artwork.
pub(crate) fn automatic_folder_cover_candidate(
    root: &Path,
    folder: &Path,
    seed: &str,
    previous_cover: Option<&Path>,
    include_videos_with_images: bool,
) -> Option<(PathBuf, &'static str)> {
    let mut image: Option<(u64, PathBuf)> = None;
    let mut video: Option<(u64, PathBuf)> = None;
    for entry in WalkDir::new(folder)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.into_path();
        let kind = if is_cover_image_file(&path) {
            "image"
        } else if is_folder_cover_video_file(&path) {
            "video"
        } else {
            continue;
        };
        // An automatic image is a direct copy of its source. When changing a
        // cover, skip that exact source so an available alternative is visibly
        // different rather than merely written under a new name.
        if kind == "image"
            && previous_cover.is_some_and(|previous| {
                previous.metadata().ok().map(|metadata| metadata.len())
                    == path.metadata().ok().map(|metadata| metadata.len())
                    && std::fs::read(previous).ok() == std::fs::read(&path).ok()
            })
        {
            continue;
        }
        let Ok(relative) = path.strip_prefix(root) else {
            continue;
        };
        let mut hasher = DefaultHasher::new();
        seed.hash(&mut hasher);
        relative.hash(&mut hasher);
        let scored = (hasher.finish(), path);
        let target = if kind == "image" {
            &mut image
        } else {
            &mut video
        };
        if target.as_ref().is_none_or(|(score, _)| scored.0 < *score) {
            *target = Some(scored);
        }
    }
    if include_videos_with_images {
        image
            .into_iter()
            .chain(video)
            .min_by_key(|(score, _)| *score)
            .map(|(_, path)| {
                let kind = if is_cover_image_file(&path) {
                    "image"
                } else {
                    "video"
                };
                (path, kind)
            })
    } else {
        image
            .map(|(_, path)| (path, "image"))
            .or_else(|| video.map(|(_, path)| (path, "video")))
    }
}

pub(crate) fn is_cover_image_file(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "jpg" | "jpeg" | "png" | "gif" | "webp" | "avif"
            )
        })
}

pub(crate) fn is_folder_cover_video_file(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "mp4"
                    | "mkv"
                    | "webm"
                    | "mov"
                    | "avi"
                    | "m4v"
                    | "mpeg"
                    | "mpg"
                    | "wmv"
                    | "3gp"
                    | "ts"
                    | "m2ts"
            )
        })
}

pub(crate) fn automatic_folder_cover_filename(
    folder_path: &str,
    source: &Path,
    kind: &str,
    variation: Option<&str>,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(folder_path.as_bytes());
    hasher.update(source.to_string_lossy().as_bytes());
    hasher.update(kind.as_bytes());
    if let Some(variation) = variation {
        hasher.update(variation.as_bytes());
    }
    let extension = if kind == "image" {
        source
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("jpg")
            .to_ascii_lowercase()
    } else {
        "jpg".to_owned()
    };
    format!("auto-{:x}.{extension}", hasher.finalize())
}

pub(crate) async fn create_video_folder_cover(
    state: &AppState,
    input: &Path,
    output: &Path,
    seed: &str,
) -> bool {
    let duration = hidden_async_command(&state.ffprobe_path)
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
        ])
        .arg(input)
        .output()
        .await
        .ok()
        .filter(|result| result.status.success())
        .and_then(|result| String::from_utf8(result.stdout).ok())
        .and_then(|text| text.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or(1.0);
    let mut hasher = DefaultHasher::new();
    seed.hash(&mut hasher);
    input.hash(&mut hasher);
    let frame_at = (hasher.finish() % 10_000) as f64 / 10_000.0 * (duration * 0.8).max(0.1);
    let mut command = hidden_async_command(&state.ffmpeg_path);
    command
        .args([
            "-y",
            "-v",
            "error",
            "-threads",
            "1",
            "-filter_threads",
            "1",
            "-ss",
            &format!("{frame_at:.3}"),
            "-i",
        ])
        .arg(input)
        .args([
            "-frames:v",
            "1",
            "-vf",
            "scale=640:-2:force_original_aspect_ratio=decrease",
            "-q:v",
            "4",
        ])
        .arg(output);
    #[cfg(windows)]
    command
        .as_std_mut()
        .creation_flags(0x0800_0000 | IDLE_PRIORITY_CLASS);
    command.status().await.is_ok_and(|status| status.success())
}
