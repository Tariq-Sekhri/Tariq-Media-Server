//! Grid thumbnails and single preview frames.
use super::*;

pub(crate) async fn grid_thumb(
    State(state): State<AppState>,
    Query(query): Query<GridThumbQuery>,
) -> Result<Response, Response> {
    let started_at = Instant::now();
    let input = safe_library_path(&state.library_root, &query.path)
        .map_err(|_| StatusCode::NOT_FOUND.into_response())?;

    let fallback_redirect = || {
        Redirect::temporary(&format!(
            "/media/{}",
            query
                .path
                .split('/')
                .map(urlencoding::encode)
                .collect::<Vec<_>>()
                .join("/")
        ))
        .into_response()
    };

    if !input.is_file() {
        return Err(fallback_redirect());
    }
    let metadata = tokio::fs::metadata(&input)
        .await
        .map_err(|_| fallback_redirect())?;

    let key = grid_thumb_key(&query.path, &metadata);
    let thumb_path = state.grid_thumbs_dir.join(format!("{}.jpg", key));
    let cache_state = if thumb_path.is_file() {
        "disk-hit"
    } else {
        "generated"
    };

    if let Some(library) = query.path.split('/').next() {
        if is_library_path(library) {
            schedule_thumbnail_library(state.clone(), library.to_owned());
            schedule_browser_media_library(state.clone(), library.to_owned());
        }
    }

    if generate_grid_thumb_for_file(&state, &input).await {
        if let Ok(bytes) = tokio::fs::read(&thumb_path).await {
            tracing::info!(
                target: "tms_server::image",
                event = "grid_thumb",
                cache = cache_state,
                path = %truncate_log_value(&query.path, 1_000),
                bytes = bytes.len(),
                duration_ms = started_at.elapsed().as_millis() as u64,
                "Grid thumbnail served"
            );
            return Ok((
                [
                    ("content-type", "image/jpeg"),
                    ("cache-control", "public, max-age=31536000, immutable"),
                ],
                bytes,
            )
                .into_response());
        }
    }

    tracing::warn!(
        target: "tms_server::image",
        event = "grid_thumb",
        cache = "fallback",
        path = %truncate_log_value(&query.path, 1_000),
        duration_ms = started_at.elapsed().as_millis() as u64,
        "Grid thumbnail unavailable"
    );
    // A video cannot be decoded as an <img>. Redirecting this thumbnail miss
    // to the original MP4 makes the browser download media that is guaranteed
    // to fail image decoding, tying up its connection slots for seconds.
    // Images retain the source fallback; video cards use their normal preview
    // path until the background thumbnail cache has a frame.
    if is_video_file(&input) {
        Err(StatusCode::NOT_FOUND.into_response())
    } else {
        Err(fallback_redirect())
    }
}

// Trickplay frames are always generated ahead of viewing.  This endpoint only reads
// the already-created frame, so moving across the seek bar can never start FFmpeg.
pub(crate) async fn preview_frame(
    State(state): State<AppState>,
    Query(query): Query<PreviewFrameQuery>,
) -> Result<Response, StatusCode> {
    if !query.time.is_finite() || query.time < 0.0 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let input = safe_library_path(&state.library_root, &query.video_path)?;
    let Some(library_name) = query
        .video_path
        .split('/')
        .next()
        .filter(|name| is_library_path(name))
    else {
        return Err(StatusCode::BAD_REQUEST);
    };
    let libraries = read_libraries(&state).await;
    if !libraries
        .get(library_name)
        .is_some_and(|library| library.trickplay_enabled)
        || !input.is_file()
    {
        return Err(StatusCode::NOT_FOUND);
    }
    let metadata = tokio::fs::metadata(&input)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;
    let key = trickplay_key(&query.video_path, &metadata);
    let frame_index = (query.time / TRICKPLAY_INTERVAL_SECONDS).round() as u64;
    let frame = if let Some(subtitle_stream) = query.subtitle_stream {
        let embedded = embedded_subtitle_streams(&state, &input).await;
        if !embedded
            .iter()
            .any(|track| track.index == subtitle_stream && track.image)
        {
            return Err(StatusCode::BAD_REQUEST);
        }
        let subtitle_dir = state
            .trickplay_dir
            .join(key)
            .join(format!("subtitle-{subtitle_stream}"));
        let frame = subtitle_dir.join(format!("{frame_index:08}.jpg"));
        if !frame.is_file() {
            // Subtitle overlays are rendered on demand. Allow one extraction at
            // a time and skip (not queue) hovers that arrive meanwhile, so a
            // scrub cannot fan out into many ffmpeg processes.
            static PREVIEW_EXTRACTION: std::sync::OnceLock<tokio::sync::Semaphore> =
                std::sync::OnceLock::new();
            let Ok(_extraction) = PREVIEW_EXTRACTION
                .get_or_init(|| tokio::sync::Semaphore::new(1))
                .try_acquire()
            else {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            };
            tokio::fs::create_dir_all(&subtitle_dir)
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            let temporary = subtitle_dir.join(format!("{frame_index:08}.tmp.jpg"));
            let mut command = hidden_async_command(&state.ffmpeg_path);
            command
                .args([
                    "-y",
                    "-v",
                    "error",
                    "-ss",
                    &query.time.to_string(),
                    // Keep PGS and video timestamps aligned after an input seek.
                    // Without this, a seek-preview can show an empty/black frame.
                    "-copyts",
                    "-start_at_zero",
                    "-i",
                ])
                .arg(&input)
                .args([
                    "-filter_complex",
                    &format!(
                        "[0:v:0][0:{subtitle_stream}]overlay,scale=960:-2:force_original_aspect_ratio=decrease"
                    ),
                    "-frames:v",
                    "1",
                    "-q:v",
                    "5",
                ])
                .arg(&temporary);
            // A dropped (stale) request kills its extraction, and a slow one
            // is capped instead of holding the only extraction slot.
            command.kill_on_drop(true);
            let output = tokio::time::timeout(Duration::from_secs(8), command.output())
                .await
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
            if !output.status.success() || !temporary.is_file() {
                let _ = tokio::fs::remove_file(&temporary).await;
                return Err(StatusCode::UNPROCESSABLE_ENTITY);
            }
            tokio::fs::rename(&temporary, &frame)
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        }
        frame
    } else {
        state
            .trickplay_dir
            .join(key)
            .join(format!("{frame_index:08}.jpg"))
    };
    let bytes = tokio::fs::read(frame)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;
    Ok((
        [
            ("content-type", "image/jpeg"),
            ("cache-control", "public, max-age=31536000, immutable"),
        ],
        bytes,
    )
        .into_response())
}

// Grid cards do not need the larger trickplay frames used by the watch page.
// Version this key so 480px cache files are never served after reducing the
// card-preview budget; the thumbnail worker refills the new cache lazily.
pub(crate) const GRID_THUMB_MAX_WIDTH: u32 = 140;

pub(crate) const GRID_THUMB_CACHE_VERSION: &str = "grid-v3-140";

pub(crate) fn grid_thumb_key(path: &str, metadata: &std::fs::Metadata) -> String {
    // API paths always use '/', while Path::strip_prefix yields '\\' on
    // Windows. Cache keys must be based on the logical library path or a
    // pre-generated thumbnail is saved under a different key than the one the
    // browser later asks for.
    let logical_path = path.replace('\\', "/");
    format!(
        "{GRID_THUMB_CACHE_VERSION}-{}",
        media_cache_key(&logical_path, metadata)
    )
}

pub(crate) fn schedule_thumbnail_library(state: AppState, library: String) {
    if !is_library_path(&library) {
        return;
    }
    tokio::spawn(async move {
        let started_at = unix_now();
        {
            let mut active = state.active_thumbnail_libraries.lock().await;
            if active.contains_key(&library) {
                return;
            }
            active.insert(
                library.clone(),
                ActiveThumbnails {
                    started_at,
                    initiated_by: None,
                    current_file: None,
                    completed_files: 0,
                    total_files: 0,
                    inventory_complete: false,
                    paused_until: None,
                },
            );
        }

        let (files, mut completed_files, total_files) = thumbnail_inventory(&state, &library).await;
        {
            let mut active = state.active_thumbnail_libraries.lock().await;
            if let Some(thumb) = active.get_mut(&library) {
                thumb.total_files = total_files;
                thumb.completed_files = completed_files;
                thumb.inventory_complete = true;
            }
        }
        if files.is_empty() {
            finish_thumbnail_run(&state, &library).await;
            return;
        }

        // Wait for idle to save resources
        loop {
            if trickplay_idle_window(&state).await {
                break;
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(60)) => {},
                _ = state.thumbnail_control_notify.notified() => {},
            }
        }

        let _run_lock = state.thumbnail_run_lock.lock().await;
        for file in files {
            {
                let mut active = state.active_thumbnail_libraries.lock().await;
                if let Some(thumb) = active.get_mut(&library) {
                    thumb.current_file = file
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(ToOwned::to_owned);
                }
            }

            wait_for_playback_throttle(&state).await;
            let success = generate_grid_thumb_for_file(&state, &file).await;
            if success {
                completed_files += 1;
            }

            let mut active = state.active_thumbnail_libraries.lock().await;
            if let Some(thumb) = active.get_mut(&library) {
                thumb.completed_files = completed_files;
            }
        }

        finish_thumbnail_run(&state, &library).await;
    });
}

pub(crate) async fn finish_thumbnail_run(state: &AppState, library: &str) {
    state
        .active_thumbnail_libraries
        .lock()
        .await
        .remove(library);
}

pub(crate) async fn thumbnail_inventory(state: &AppState, library: &str) -> (Vec<PathBuf>, usize, usize) {
    let root = state.library_root.join(library);
    let library_root = state.library_root.clone();
    let grid_thumbs_dir = state.grid_thumbs_dir.clone();
    tokio::task::spawn_blocking(move || {
        let files = walkdir::WalkDir::new(root)
            .follow_links(true)
            .into_iter()
            .filter_map(Result::ok)
            .map(|entry| entry.into_path())
            .filter(|path| path.is_file())
            .filter(|path| {
                let extension = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_lowercase();
                matches!(
                    extension.as_str(),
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
                        | "jpg"
                        | "jpeg"
                        | "png"
                        | "gif"
                        | "webp"
                        | "bmp"
                        | "tif"
                        | "tiff"
                        | "avif"
                        | "heic"
                        | "heif"
                )
            })
            .collect::<Vec<_>>();
        let total = files.len();
        let (complete, pending): (Vec<_>, Vec<_>) = files.into_iter().partition(|path| {
            let Ok(relative) = path.strip_prefix(&library_root) else {
                return false;
            };
            let Ok(metadata) = path.metadata() else {
                return false;
            };
            let key = grid_thumb_key(relative.to_str().unwrap_or(""), &metadata);
            grid_thumbs_dir.join(format!("{}.jpg", key)).is_file()
        });
        (pending, complete.len(), total)
    })
    .await
    .unwrap_or_default()
}

pub(crate) async fn generate_grid_thumb_for_file(state: &AppState, input: &Path) -> bool {
    let Ok(relative) = input.strip_prefix(&state.library_root) else {
        return false;
    };
    let Ok(metadata) = tokio::fs::metadata(input).await else {
        return false;
    };
    let relative_path = relative.to_str().unwrap_or("");
    let key = grid_thumb_key(relative_path, &metadata);
    let thumb_path = state.grid_thumbs_dir.join(format!("{}.jpg", key));

    if thumb_path.is_file() {
        return true;
    }
    let _ = tokio::fs::create_dir_all(&state.grid_thumbs_dir).await;

    let extension = input
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    let is_video = matches!(
        extension.as_str(),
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
    );

    if is_video {
        let trickplay_path = state
            .trickplay_dir
            .join(trickplay_key(relative_path, &metadata))
            .join("00000000.jpg");
        if trickplay_path.is_file() {
            let trickplay_path = trickplay_path.clone();
            let thumb_path = thumb_path.clone();
            return tokio::task::spawn_blocking(move || {
                let Ok(img) = image::open(&trickplay_path) else {
                    return false;
                };
                let resized = if img.width() > GRID_THUMB_MAX_WIDTH {
                    img.resize(
                        GRID_THUMB_MAX_WIDTH,
                        u32::MAX,
                        image::imageops::FilterType::Lanczos3,
                    )
                } else {
                    img
                };
                resized
                    .save_with_format(thumb_path, image::ImageFormat::Jpeg)
                    .is_ok()
            })
            .await
            .unwrap_or(false);
        }
        let scale_filter =
            format!("scale={GRID_THUMB_MAX_WIDTH}:-2:force_original_aspect_ratio=decrease");
        let output = hidden_async_command(&state.ffmpeg_path)
            .args(["-y", "-v", "error", "-i"])
            .arg(input)
            .args(["-vframes", "1", "-vf"])
            .arg(scale_filter)
            .args(["-q:v", "5"])
            .arg(&thumb_path)
            .output()
            .await;
        return output.is_ok() && thumb_path.is_file();
    } else {
        let input_clone = input.to_path_buf();
        let thumb_path_clone = thumb_path.clone();
        tokio::task::spawn_blocking(move || {
            if let Ok(img) = image::open(&input_clone) {
                let resized = if img.width() > GRID_THUMB_MAX_WIDTH {
                    img.resize(
                        GRID_THUMB_MAX_WIDTH,
                        u32::MAX,
                        image::imageops::FilterType::Lanczos3,
                    )
                } else {
                    img
                };
                let mut bytes = Vec::new();
                let mut cursor = std::io::Cursor::new(&mut bytes);
                if resized
                    .write_to(&mut cursor, image::ImageFormat::Jpeg)
                    .is_ok()
                {
                    let _ = std::fs::write(&thumb_path_clone, &bytes);
                    return true;
                }
            }
            false
        })
        .await
        .unwrap_or(false)
    }
}
