//! Browser-playable copies of media.
use super::*;

pub(crate) const BROWSER_MEDIA_PIPELINE_VERSION: &str = "v1-h264-copy-aac-stereo";

pub(crate) const BROWSER_MEDIA_COMPLETE_MARKER: &str = ".complete";

pub(crate) fn audio_codec_is_browser_compatible(codec: &str) -> bool {
    matches!(codec, "aac" | "mp3" | "opus" | "vorbis" | "flac")
}

pub(crate) fn video_codec_is_remux_safe(codec: &str) -> bool {
    matches!(codec, "h264")
}

pub(crate) fn browser_media_cache_key(video_path: &str, metadata: &std::fs::Metadata) -> String {
    let mut hasher = Sha256::new();
    hasher.update(BROWSER_MEDIA_PIPELINE_VERSION.as_bytes());
    hasher.update(video_path.as_bytes());
    hasher.update(metadata.len().to_le_bytes());
    hasher.update(file_modified_secs(metadata).to_le_bytes());
    format!("{:x}", hasher.finalize())
}

pub(crate) fn browser_media_paths(browser_media_dir: &Path, key: &str) -> (PathBuf, PathBuf, PathBuf) {
    (
        browser_media_dir.join(format!("{key}.mp4")),
        browser_media_dir.join(format!("{key}.part")),
        browser_media_dir.join(format!("{key}{BROWSER_MEDIA_COMPLETE_MARKER}")),
    )
}

pub(crate) fn browser_media_is_complete(browser_media_dir: &Path, key: &str) -> bool {
    let (output, _, marker) = browser_media_paths(browser_media_dir, key);
    output.is_file() && marker.is_file()
}

pub(crate) fn probe_primary_stream_codecs(
    ffprobe_path: &Path,
    input: &Path,
) -> (Option<String>, Option<String>) {
    let probe = |stream: &str| -> Option<String> {
        let output = hidden_sync_command(ffprobe_path)
            .args([
                "-v",
                "error",
                "-select_streams",
                stream,
                "-show_entries",
                "stream=codec_name",
                "-of",
                "default=noprint_wrappers=1:nokey=1",
            ])
            .arg(input)
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let codec = String::from_utf8_lossy(&output.stdout)
            .trim()
            .to_ascii_lowercase();
        (!codec.is_empty()).then_some(codec)
    };
    (probe("v:0"), probe("a:0"))
}

pub(crate) fn file_needs_browser_media_remux(ffprobe_path: &Path, input: &Path) -> bool {
    let (video_codec, audio_codec) = probe_primary_stream_codecs(ffprobe_path, input);
    let Some(audio_codec) = audio_codec else {
        return false;
    };
    if audio_codec_is_browser_compatible(&audio_codec) {
        return false;
    }
    video_codec.is_some_and(|codec| video_codec_is_remux_safe(&codec))
}

pub(crate) fn is_browser_media_video_extension(extension: &str) -> bool {
    matches!(
        extension,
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
}

pub(crate) async fn browser_media_ready_url(
    state: &AppState,
    input: &Path,
    video_path: &str,
) -> Option<String> {
    let metadata = tokio::fs::metadata(input).await.ok()?;
    let key = browser_media_cache_key(video_path, &metadata);
    if browser_media_is_complete(&state.browser_media_dir, &key) {
        Some(format!("/browser-media/{key}.mp4"))
    } else {
        None
    }
}

pub(crate) fn schedule_browser_media_library(state: AppState, library: String) {
    if !is_library_path(&library) {
        return;
    }
    tokio::spawn(async move {
        let started_at = unix_now();
        {
            let mut active = state.active_browser_media_libraries.lock().await;
            if active.contains_key(&library) {
                return;
            }
            active.insert(
                library.clone(),
                ActiveBrowserMedia {
                    started_at,
                    initiated_by: None,
                    ffmpeg_pid: None,
                    current_file: None,
                    completed_files: 0,
                    total_files: 0,
                    inventory_complete: false,
                    scanned_files: 0,
                    scan_total: 0,
                    paused_until: None,
                    max_speed: false,
                },
            );
        }
        state
            .finished_browser_media_libraries
            .lock()
            .await
            .remove(&library);

        let (files, mut completed_files, total_files, inventory_failures) =
            browser_media_inventory(&state, &library).await;
        {
            let mut active = state.active_browser_media_libraries.lock().await;
            if let Some(browser_media) = active.get_mut(&library) {
                browser_media.total_files = total_files;
                browser_media.completed_files = completed_files;
                browser_media.inventory_complete = true;
            }
        }
        let mut generated_files = 0;
        let mut failed_files = inventory_failures;
        if files.is_empty() {
            finish_browser_media_run(
                &state,
                &library,
                FinishedBrowserMedia {
                    started_at,
                    initiated_by: None,
                    total_files,
                    generated_files,
                    failed_files,
                },
            )
            .await;
            return;
        }

        loop {
            if browser_media_max_speed(&state, &library).await
                || trickplay_idle_window(&state).await
            {
                break;
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(60)) => {},
                _ = state.browser_media_control_notify.notified() => {},
            }
        }

        let _run_lock = state.thumbnail_run_lock.lock().await;
        for file in files {
            if !wait_for_browser_media_resume(&state, &library).await {
                state
                    .active_browser_media_libraries
                    .lock()
                    .await
                    .remove(&library);
                return;
            }
            {
                let mut active = state.active_browser_media_libraries.lock().await;
                if let Some(browser_media) = active.get_mut(&library) {
                    browser_media.current_file = file
                        .file_name()
                        .and_then(|name| name.to_str())
                        .map(ToOwned::to_owned);
                }
            }

            // A remux reads the whole file, so the playback policy can stop it
            // mid-file; it is retried once playback ends.
            let success = loop {
                wait_for_playback_throttle(&state).await;
                let success = generate_browser_media_file(&state, &library, &file).await;
                if success || !playback_diagnostics::signal().pauses_background() {
                    break success;
                }
            };
            if success {
                generated_files += 1;
                completed_files += 1;
            } else {
                failed_files += 1;
            }

            let mut active = state.active_browser_media_libraries.lock().await;
            if let Some(browser_media) = active.get_mut(&library) {
                browser_media.completed_files = completed_files;
                browser_media.current_file = None;
            }
        }

        finish_browser_media_run(
            &state,
            &library,
            FinishedBrowserMedia {
                started_at,
                initiated_by: None,
                total_files,
                generated_files,
                failed_files,
            },
        )
        .await;
    });
}

pub(crate) async fn finish_browser_media_run(state: &AppState, library: &str, finished: FinishedBrowserMedia) {
    tracing::info!(library, total = finished.total_files, generated = finished.generated_files, failed = finished.failed_files, "Browser audio preparation finished");
    state
        .finished_browser_media_libraries
        .lock()
        .await
        .insert(library.to_owned(), finished);
    state
        .active_browser_media_libraries
        .lock()
        .await
        .remove(library);
}

pub(crate) async fn browser_media_inventory(state: &AppState, library: &str) -> (Vec<PathBuf>, usize, usize, usize) {
    let root = state.library_root.join(library);
    let library_root = state.library_root.clone();
    let browser_media_dir = state.browser_media_dir.clone();
    let ffprobe_path = state.ffprobe_path.clone();
    let active = state.active_browser_media_libraries.clone();
    let library = library.to_owned();
    let runtime = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        let files = walkdir::WalkDir::new(root)
            .follow_links(true)
            .into_iter()
            .filter_map(Result::ok)
            .map(|entry| entry.into_path())
            .filter(|path| path.is_file())
            .filter(|path| {
                path.extension()
                    .and_then(|value| value.to_str())
                    .map(|value| is_browser_media_video_extension(&value.to_lowercase()))
                    .unwrap_or(false)
            })
            .collect::<Vec<_>>();
        runtime.block_on(async {
            if let Some(work) = active.lock().await.get_mut(&library) {
                work.scan_total = files.len();
            }
        });
        tracing::info!(library, files = files.len(), "Scanning browser audio compatibility");
        let mut pending = Vec::new();
        let mut complete = 0;
        let mut failed = 0;
        for (index, path) in files.into_iter().enumerate() {
            if let (Ok(relative), Ok(metadata)) = (path.strip_prefix(&library_root), path.metadata()) {
                let key = browser_media_cache_key(&relative.to_string_lossy().replace('\\', "/"), &metadata);
                let compatible = browser_media_dir.join(format!("{key}.compatible"));
                if browser_media_is_complete(&browser_media_dir, &key) {
                    complete += 1;
                } else if !compatible.is_file() {
                    let (video, audio) = probe_primary_stream_codecs(&ffprobe_path, &path);
                    if audio.as_deref().is_some_and(|codec| !audio_codec_is_browser_compatible(codec))
                        && video.as_deref().is_some_and(video_codec_is_remux_safe) {
                        pending.push(path);
                    } else if video.is_some() && audio.is_some() {
                        // Cache only successful probes. The key changes when the source changes.
                        let _ = std::fs::create_dir_all(&browser_media_dir);
                        let _ = std::fs::write(compatible, b"compatible");
                    } else if video.is_none() {
                        failed += 1;
                    }
                }
            } else {
                failed += 1;
            }
            runtime.block_on(async {
                if let Some(work) = active.lock().await.get_mut(&library) {
                    work.scanned_files = index + 1;
                }
            });
        }
        let total = complete + pending.len() + failed;
        (pending, complete, total, failed)
    })
    .await
    .unwrap_or_default()
}

pub(crate) async fn generate_browser_media_file(state: &AppState, library: &str, input: &Path) -> bool {
    if !state.ffmpeg_path.is_file() || !state.ffprobe_path.is_file() {
        return false;
    }
    let Ok(relative) = input.strip_prefix(&state.library_root) else {
        return false;
    };
    let video_path = relative.to_string_lossy().replace('\\', "/");
    let Ok(metadata) = tokio::fs::metadata(input).await else {
        return false;
    };
    if !file_needs_browser_media_remux(&state.ffprobe_path, input) {
        return true;
    }
    let key = browser_media_cache_key(&video_path, &metadata);
    if browser_media_is_complete(&state.browser_media_dir, &key) {
        return true;
    }
    let (output, partial, marker) = browser_media_paths(&state.browser_media_dir, &key);
    let _ = tokio::fs::create_dir_all(&state.browser_media_dir).await;
    let _ = tokio::fs::remove_file(&partial).await;
    let _ = tokio::fs::remove_file(&marker).await;
    let playback_limit = if playback_diagnostics::signal().limit().is_some() {
        background_ffmpeg_limit(input, probe_duration_seconds(state, input).await)
    } else {
        None
    };
    let mut command = hidden_async_command(&state.ffmpeg_path);
    #[cfg(windows)]
    if playback_limit.is_some() {
        command.as_std_mut().creation_flags(0x0800_0000 | IDLE_PRIORITY_CLASS);
    }
    let mut child = match command
        .arg("-y")
        .args(playback_limit.unwrap_or_default())
        .arg("-i")
        .arg(input)
        .args([
            "-map",
            "0:v:0",
            "-map",
            "0:a:0?",
            "-c:v",
            "copy",
            "-c:a",
            "aac",
            "-ac",
            "2",
            "-ar",
            "48000",
            "-b:a",
            "256k",
            "-movflags",
            "+faststart",
            // The atomic output ends in .part, so FFmpeg cannot infer MP4.
            "-f",
            "mp4",
        ])
        .arg(&partial)
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return false,
    };
    {
        let mut active = state.active_browser_media_libraries.lock().await;
        if let Some(browser_media) = active.get_mut(library) {
            browser_media.ffmpeg_pid = child.id();
        }
    }
    let status = loop {
        tokio::select! {
            status = child.wait() => break status,
            _ = tokio::time::sleep(Duration::from_secs(3)) => {
                if playback_diagnostics::signal().pauses_background() {
                    tracing::info!(video_path = %video_path, "Stopping browser audio remux for playback");
                    let _ = child.start_kill();
                }
            }
        }
    };
    {
        let mut active = state.active_browser_media_libraries.lock().await;
        if let Some(browser_media) = active.get_mut(library) {
            browser_media.ffmpeg_pid = None;
        }
    }
    let Ok(status) = status else {
        let _ = tokio::fs::remove_file(&partial).await;
        return false;
    };
    if !status.success() {
        let _ = tokio::fs::remove_file(&partial).await;
        tracing::warn!(video_path = %video_path, "Browser audio remux failed");
        return false;
    }
    if tokio::fs::rename(&partial, &output).await.is_err() {
        let _ = tokio::fs::remove_file(&partial).await;
        return false;
    }
    let _ = tokio::fs::write(&marker, b"ok").await;
    tracing::info!(video_path = %video_path, output = %output.display(), "Prepared browser-compatible audio remux");
    true
}

pub(crate) async fn remove_browser_media_for_trash_entry(state: &AppState, entry: &TrashEntry) {
    let original_path = entry.original_path.replace('\\', "/");
    let stored = state.trash_dir.join(&entry.stored_name);
    let Ok(metadata) = tokio::fs::metadata(&stored).await else {
        return;
    };
    let key = browser_media_cache_key(&original_path, &metadata);
    let (output, partial, marker) = browser_media_paths(&state.browser_media_dir, &key);
    let _ = tokio::fs::remove_file(output).await;
    let _ = tokio::fs::remove_file(partial).await;
    let _ = tokio::fs::remove_file(marker).await;
}

pub(crate) async fn browser_media_max_speed(state: &AppState, library: &str) -> bool {
    state
        .active_browser_media_libraries
        .lock()
        .await
        .get(library)
        .is_some_and(|browser_media| browser_media.max_speed)
}

pub(crate) async fn wait_for_browser_media_resume(state: &AppState, library: &str) -> bool {
    loop {
        let paused_until = state
            .active_browser_media_libraries
            .lock()
            .await
            .get(library)
            .and_then(|browser_media| browser_media.paused_until);
        let Some(paused_until) = paused_until else {
            return true;
        };
        if paused_until <= unix_now() {
            let mut active = state.active_browser_media_libraries.lock().await;
            if let Some(browser_media) = active.get_mut(library) {
                browser_media.paused_until = None;
            }
            return true;
        }
        let remaining = paused_until.saturating_sub(unix_now());
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(remaining.min(60))) => {},
            _ = state.browser_media_control_notify.notified() => {},
        }
    }
}
