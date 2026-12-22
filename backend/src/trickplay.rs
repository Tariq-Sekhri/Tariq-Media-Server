//! Timeline previews and the rules for when background work may run.
use super::*;

pub(crate) const TRICKPLAY_INTERVAL_SECONDS: f64 = 10.0;

pub(crate) const TRICKPLAY_COMPLETE_MARKER: &str = ".complete";

// Timeline frames are 960px wide. Version their directory so earlier 480px
// previews remain on disk but are never selected for playback.
pub(crate) const TRICKPLAY_CACHE_VERSION: &str = "trickplay-v2-960";

pub(crate) fn file_modified_secs(metadata: &std::fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |value| value.as_secs())
}

pub(crate) fn media_cache_key(video_path: &str, metadata: &std::fs::Metadata) -> String {
    let modified = file_modified_secs(metadata);
    let mut hasher = Sha256::new();
    hasher.update(video_path.as_bytes());
    hasher.update(metadata.len().to_le_bytes());
    hasher.update(modified.to_le_bytes());
    format!("{:x}", hasher.finalize())
}

pub(crate) fn trickplay_key(video_path: &str, metadata: &std::fs::Metadata) -> String {
    format!(
        "{TRICKPLAY_CACHE_VERSION}-{}",
        media_cache_key(video_path, metadata)
    )
}

pub(crate) const TRICKPLAY_IDLE_DELAY: Duration = Duration::from_secs(10 * 60);

pub(crate) const TRICKPLAY_PLAYBACK_GRACE: Duration = Duration::from_secs(45);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrickplayRun {
    Automatic,
    Manual,
}

// Mutations wake discovery promptly; the fallback covers files copied by other apps.
// Discovery never bypasses idle, pause, or single-FFmpeg scheduling policies.
pub(crate) const PREVIEW_DISCOVERY_POLL: Duration = Duration::from_secs(30);

pub(crate) const PREVIEW_DISCOVERY_DEBOUNCE: Duration = Duration::from_millis(250);

pub(crate) fn spawn_preview_discovery_worker(state: AppState) {
    supervise("preview-discovery", move || {
        let state = state.clone();
        async move {
            let mut last_scan = Instant::now();
            let mut known_pending = preview_discovery::PendingWork::default();
            let mut poll = tokio::time::interval(PREVIEW_DISCOVERY_POLL);
            poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            poll.tick().await;
            loop {
                tokio::select! {
                    _ = state.preview_discovery.notify.notified() => {
                        tokio::time::sleep(PREVIEW_DISCOVERY_DEBOUNCE).await;
                    },
                    _ = poll.tick() => {},
                }
                let change = state.preview_discovery.take_change();
                let started = Instant::now();
                let mut scanned = 0;
                let mut busy = 0;
                let mut pending = 0;
                let mut queued = 0;
                for (library, config) in read_libraries(&state).await {
                    if !config.trickplay_enabled { continue; }
                    if state.active_trickplay_libraries.lock().await.contains_key(&library) {
                        busy += 1;
                        continue;
                    }
                    let inventory = trickplay_inventory(&state, &library).await;
                    scanned += 1;
                    pending += inventory.0.len();
                    let paths = inventory.0.clone();
                    let root = state.library_root.clone();
                    let keys = tokio::task::spawn_blocking(move || paths.iter().filter_map(|path| {
                        let relative = path.strip_prefix(&root).ok()?;
                        let metadata = path.metadata().ok()?;
                        Some(trickplay_key(&relative.to_string_lossy().replace('\\', "/"), &metadata))
                    }).collect()).await.unwrap_or_default();
                    if known_pending.has_new(&library, keys) && !inventory.0.is_empty() {
                        queued += 1;
                        schedule_trickplay_inventory(state.clone(), library.clone(), TrickplayRun::Automatic, None, Some(inventory));
                        schedule_thumbnail_library(state.clone(), library);
                    }
                }
                let detected = Instant::now();
                let details = serde_json::json!({
                    "trigger": if change.is_some() { "change" } else { "poll" },
                    "signal_to_detection_ms": change.map(|at| detected.duration_since(at).as_millis() as u64),
                    "scan_duration_ms": started.elapsed().as_millis() as u64,
                    "scan_gap_ms": detected.duration_since(last_scan).as_millis() as u64,
                    "poll_interval_ms": PREVIEW_DISCOVERY_POLL.as_millis() as u64,
                    "scanned_libraries": scanned,
                    "busy_libraries": busy,
                    "pending_videos": pending,
                    "queued_libraries": queued,
                });
                tracing::info!(target: SERVER_METRICS_TARGET, event = "preview_discovery", details = %details, "Preview discovery timing");
                last_scan = detected;
            }
        }
    });
}

pub(crate) fn schedule_library_preload(
    state: AppState,
    library: String,
    run: TrickplayRun,
    initiated_by: Option<String>,
) {
    schedule_trickplay_library(state.clone(), library.clone(), run, initiated_by);
    schedule_thumbnail_library(state, library);
}

pub(crate) fn schedule_trickplay_library(
    state: AppState,
    library: String,
    run: TrickplayRun,
    initiated_by: Option<String>,
) {
    schedule_trickplay_inventory(state, library, run, initiated_by, None);
}

pub(crate) fn schedule_trickplay_inventory(
    state: AppState,
    library: String,
    run: TrickplayRun,
    initiated_by: Option<String>,
    inventory: Option<(Vec<PathBuf>, usize, usize)>,
) {
    tokio::spawn(async move {
        let started_at = unix_now();
        {
            let mut active = state.active_trickplay_libraries.lock().await;
            if active.contains_key(&library) {
                return;
            }
            active.insert(
                library.clone(),
                ActiveTrickplay {
                    started_at,
                    initiated_by: initiated_by.clone(),
                    ffmpeg_pid: None,
                    current_video: None,
                    current_output_dir: None,
                    current_video_started_at: None,
                    current_expected_frames: None,
                    completed_videos: 0,
                    total_videos: 0,
                    inventory_complete: false,
                    paused_until: None,
                    max_speed: false,
                    waits_for_idle: run == TrickplayRun::Automatic,
                },
            );
        }
        state
            .finished_trickplay_libraries
            .lock()
            .await
            .remove(&library);
        // Recognising finished previews must not wait for the idle window, or a
        // library that has nothing left to do would sit at 0% for as long as
        // somebody is using the computer.
        let (videos, mut completed_videos, mut total_videos) = match inventory {
            Some(inventory) => inventory,
            None => trickplay_inventory(&state, &library).await,
        };
        {
            let mut active = state.active_trickplay_libraries.lock().await;
            if let Some(trickplay) = active.get_mut(&library) {
                trickplay.total_videos = total_videos;
                trickplay.completed_videos = completed_videos;
                trickplay.inventory_complete = true;
            }
        }
        let mut generated_videos = 0;
        let mut failed_videos = 0;
        if videos.is_empty() {
            tracing::info!(library = %library, videos = total_videos, "Every timeline preview already exists; nothing to generate");
            finish_trickplay_run(
                &state,
                &library,
                FinishedTrickplay {
                    started_at,
                    initiated_by,
                    total_videos,
                    generated_videos,
                    failed_videos,
                },
            )
            .await;
            return;
        }
        if run == TrickplayRun::Automatic {
            tracing::info!(library = %library, pending = videos.len(), "Trickplay generation queued until the computer is idle");
        }
        // Only one FFmpeg trickplay job may run at a time. An automatic job
        // checks again after waiting in case the computer became busy in queue.
        let _run_lock = loop {
            if !trickplay_is_enabled(&state, &library).await {
                state
                    .active_trickplay_libraries
                    .lock()
                    .await
                    .remove(&library);
                return;
            }
            let max_speed = trickplay_max_speed(&state, &library).await;
            if run == TrickplayRun::Automatic && !max_speed {
                while !trickplay_max_speed(&state, &library).await
                    && !trickplay_idle_window(&state).await
                {
                    if !trickplay_is_enabled(&state, &library).await {
                        state
                            .active_trickplay_libraries
                            .lock()
                            .await
                            .remove(&library);
                        return;
                    }
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs(60)) => {},
                        _ = state.trickplay_control_notify.notified() => {},
                    }
                }
            }
            wait_for_playback_throttle(&state).await;
            let run_lock = state.trickplay_run_lock.lock().await;
            if run == TrickplayRun::Manual || max_speed || trickplay_idle_window(&state).await {
                break run_lock;
            }
            drop(run_lock);
        };
        tracing::info!(library = %library, videos = total_videos, pending = videos.len(), manual = run == TrickplayRun::Manual, "Starting resource-limited trickplay generation");
        let mut stopped_early = false;
        for video in videos {
            if !trickplay_is_enabled(&state, &library).await {
                tracing::info!(library = %library, "Stopped trickplay generation because previews were disabled");
                stopped_early = true;
                break;
            }
            if !wait_for_trickplay_resume(&state, &library).await {
                stopped_early = true;
                break;
            }
            let result = loop {
                wait_for_playback_throttle(&state).await;
                match generate_trickplay_video(&state, &library, &video).await {
                    TrickplayVideoResult::Preempted if trickplay_is_enabled(&state, &library).await => continue,
                    result => break result,
                }
            };
            match result {
                TrickplayVideoResult::Generated => {
                    generated_videos += 1;
                    completed_videos += 1;
                }
                TrickplayVideoResult::AlreadyGenerated => completed_videos += 1,
                TrickplayVideoResult::Skipped => total_videos = total_videos.saturating_sub(1),
                TrickplayVideoResult::Failed | TrickplayVideoResult::Preempted => failed_videos += 1,
            }
            let mut active = state.active_trickplay_libraries.lock().await;
            if let Some(trickplay) = active.get_mut(&library) {
                trickplay.completed_videos = completed_videos;
                trickplay.total_videos = total_videos;
            }
        }
        tracing::info!(library = %library, videos = total_videos, generated = generated_videos, failed = failed_videos, stopped_early, "Finished background trickplay generation");
        if stopped_early {
            state
                .active_trickplay_libraries
                .lock()
                .await
                .remove(&library);
            return;
        }
        finish_trickplay_run(
            &state,
            &library,
            FinishedTrickplay {
                started_at,
                initiated_by,
                total_videos,
                generated_videos,
                failed_videos,
            },
        )
        .await;
    });
}

pub(crate) async fn finish_trickplay_run(state: &AppState, library: &str, finished: FinishedTrickplay) {
    state
        .finished_trickplay_libraries
        .lock()
        .await
        .insert(library.to_owned(), finished);
    state
        .active_trickplay_libraries
        .lock()
        .await
        .remove(library);
}

/// Returns the videos still needing previews, how many are already generated,
/// and the library total. Cached durations answer completeness without probing,
/// which keeps a library of thousands of videos reporting its real percentage
/// within a moment of startup.
pub(crate) async fn trickplay_inventory(state: &AppState, library: &str) -> (Vec<PathBuf>, usize, usize) {
    let root = state.library_root.join(library);
    let library_root = state.library_root.clone();
    let trickplay_dir = state.trickplay_dir.clone();
    let durations = state.library_duration_cache.lock().await.clone();
    tokio::task::spawn_blocking(move || scan_trickplay_inventory(&root, &library_root, &trickplay_dir, &durations))
        .await
        .unwrap_or_default()
}

pub(crate) fn scan_trickplay_inventory(
    root: &Path,
    library_root: &Path,
    trickplay_dir: &Path,
    durations: &HashMap<String, CachedLibraryDuration>,
) -> (Vec<PathBuf>, usize, usize) {
    let mut pending = Vec::new();
    let mut complete = 0;
    let mut total = 0;
    // WalkDir already knows each entry's type. Do not stat every image/folder,
    // then stat each video twice again in separate filtering passes.
    for entry in WalkDir::new(root).follow_links(true).into_iter().filter_map(Result::ok) {
        if !entry.file_type().is_file() || !is_video_file(entry.path()) { continue; }
        let path = entry.path();
        let (Ok(relative), Ok(metadata)) = (path.strip_prefix(library_root), entry.metadata()) else {
            total += 1;
            pending.push(entry.into_path());
            continue;
        };
        let video_path = relative.to_string_lossy().replace('\\', "/");
        let output = trickplay_dir.join(trickplay_key(&video_path, &metadata));
        if output.join("no-video").is_file() { continue; }
        total += 1;
        let duration = durations.get(&video_path)
            .filter(|cached| cached.size == metadata.len() && cached.modified_at == file_modified_secs(&metadata))
            .and_then(|cached| cached.duration);
        if trickplay_is_complete(&output, duration) {
            complete += 1;
        } else {
            pending.push(entry.into_path());
        }
    }
    (pending, complete, total)
}

pub(crate) fn trickplay_keys_under(root: &Path, logical_prefix: &str) -> Vec<String> {
    if root.is_file() {
        if !is_video_file(root) {
            return Vec::new();
        }
        return root
            .metadata()
            .ok()
            .map(|metadata| vec![trickplay_key(logical_prefix, &metadata)])
            .unwrap_or_default();
    }
    WalkDir::new(root)
        .follow_links(true)
        .into_iter()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_file() || !is_video_file(path) {
                return None;
            }
            let relative = path.strip_prefix(root).ok()?;
            let metadata = path.metadata().ok()?;
            let video_path = format!(
                "{logical_prefix}/{}",
                relative.to_string_lossy().replace('\\', "/")
            );
            Some(trickplay_key(&video_path, &metadata))
        })
        .collect()
}

/// Trashed media keeps its previews so a restore stays instant; only permanent
/// deletion discards them.
pub(crate) async fn remove_trickplay_for_trash_entry(state: &AppState, entry: &TrashEntry) {
    let stored = trash_storage_path(state, entry);
    let trickplay_dir = state.trickplay_dir.clone();
    let original_path = entry.original_path.clone();
    let removed = tokio::task::spawn_blocking(move || {
        trickplay_keys_under(&stored, &original_path)
            .into_iter()
            .filter(|key| {
                let directory = trickplay_dir.join(key);
                directory.is_dir() && std::fs::remove_dir_all(&directory).is_ok()
            })
            .count()
    })
    .await
    .unwrap_or(0);
    if removed > 0 {
        tracing::info!(path = %entry.original_path, removed, "Discarded timeline previews for permanently deleted media");
    }
}

/// Previews for media that vanished without passing through Trash (an outside
/// deletion, a rename, or a move) would otherwise sit in the cache forever.
pub(crate) fn spawn_trickplay_cache_sweep(state: AppState) {
    tokio::spawn(async move {
        let entries = read_trash(&state).await;
        let trickplay_dir = state.trickplay_dir.clone();
        let library_root = state.library_root.clone();
        let trash_dir = state.trash_dir.clone();
        let trash_paths = entries
            .iter()
            .map(|entry| {
                (
                    trash_storage_path(&state, entry),
                    entry.original_path.clone(),
                )
            })
            .collect::<Vec<_>>();
        let removed = tokio::task::spawn_blocking(move || {
            // Losing the trash list would make every trashed item look gone, so
            // stop rather than discard previews a restore still needs.
            if trash_paths.is_empty()
                && WalkDir::new(&trash_dir)
                    .into_iter()
                    .filter_map(Result::ok)
                    .any(|entry| entry.path().is_file() && is_video_file(entry.path()))
            {
                tracing::warn!(
                    "Skipped the timeline-preview sweep because trashed media has no trash record"
                );
                return 0;
            }
            // Listing the cache before scanning media means a preview created
            // while the scan runs is never mistaken for an orphan.
            let cached = std::fs::read_dir(&trickplay_dir)
                .into_iter()
                .flatten()
                .flatten()
                .filter(|entry| entry.path().is_dir())
                .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
                // Legacy unversioned 480px directories are intentionally
                // retained. They are no longer read now that the cache key has
                // a version prefix, but deleting them would defeat migration.
                .filter(|name| {
                    name.strip_prefix(&format!("{TRICKPLAY_CACHE_VERSION}-"))
                        .is_some_and(|key| {
                            key.len() == 64 && key.bytes().all(|byte| byte.is_ascii_hexdigit())
                        })
                })
                .collect::<Vec<_>>();
            if cached.is_empty() {
                return 0;
            }
            let mut referenced = HashSet::new();
            // Mounted folders are junctions; missing the media behind one would
            // discard previews that are still in use.
            for entry in WalkDir::new(&library_root)
                .follow_links(true)
                .into_iter()
                .filter_entry(|entry| entry.file_name() != OsStr::new(".tms-data"))
                .filter_map(Result::ok)
            {
                let path = entry.path();
                if !path.is_file() || !is_video_file(path) {
                    continue;
                }
                let Ok(relative) = path.strip_prefix(&library_root) else {
                    continue;
                };
                let Ok(metadata) = path.metadata() else {
                    continue;
                };
                referenced.insert(trickplay_key(
                    &relative.to_string_lossy().replace('\\', "/"),
                    &metadata,
                ));
            }
            for (stored, original_path) in &trash_paths {
                referenced.extend(trickplay_keys_under(stored, original_path));
            }
            cached
                .into_iter()
                .filter(|key| !referenced.contains(key))
                .filter(|key| std::fs::remove_dir_all(trickplay_dir.join(key)).is_ok())
                .count()
        })
        .await
        .unwrap_or(0);
        if removed > 0 {
            tracing::info!(
                removed,
                "Removed timeline previews for media that no longer exists"
            );
        }
    });
}

pub(crate) async fn trickplay_is_enabled(state: &AppState, library: &str) -> bool {
    read_libraries(state)
        .await
        .get(library)
        .is_some_and(|config| config.trickplay_enabled)
}

pub(crate) async fn trickplay_max_speed(state: &AppState, library: &str) -> bool {
    state
        .active_trickplay_libraries
        .lock()
        .await
        .get(library)
        .is_some_and(|trickplay| trickplay.max_speed)
}

pub(crate) async fn wait_for_trickplay_resume(state: &AppState, library: &str) -> bool {
    loop {
        if !trickplay_is_enabled(state, library).await {
            return false;
        }
        let paused_until = state
            .active_trickplay_libraries
            .lock()
            .await
            .get(library)
            .and_then(|trickplay| trickplay.paused_until);
        let now = unix_now();
        let Some(until) = paused_until.filter(|until| *until > now) else {
            return true;
        };
        tokio::time::sleep(Duration::from_secs((until - now).min(60))).await;
    }
}

pub(crate) fn preview_completion(total: usize, failed: usize) -> f64 {
    if total == 0 { 1.0 } else { total.saturating_sub(failed) as f64 / total as f64 }
}

pub(crate) fn background_work_status(running: bool, paused: bool, inventoried: bool, idle: bool, max_speed: bool) -> &'static str {
    if paused { "paused" }
    else if running { "running" }
    else if !inventoried { "scanning library" }
    else if !idle && !max_speed { "waiting for computer idle" }
    else { "waiting for worker" }
}

// Completed HLS output remains available to viewers. Only the process registry
// is cleaned up; finished children must not keep the idle scheduler blocked.
pub(crate) async fn reap_finished_transcodes(state: &AppState) {
    prune_finished_transcodes(&mut *state.active_transcodes.lock().await);
}

pub(crate) fn prune_finished_transcodes(active: &mut BTreeMap<String, ActiveTranscode>) {
    active.retain(|key, transcode| {
        match transcode.child.try_wait() {
            Ok(Some(status)) => {
                tracing::info!(transcode_key = %key, success = status.success(), "Removed exited FFmpeg from active work");
                false
            }
            Ok(None) => true,
            Err(error) => {
                tracing::warn!(transcode_key = %key, %error, "Could not check FFmpeg process status");
                true
            }
        }
    });
}

pub(crate) async fn trickplay_idle_window(state: &AppState) -> bool {
    reap_finished_transcodes(state).await;
    if !state.active_downloads.lock().await.is_empty() {
        return false;
    }
    // The administrator's playback policy decides whether playback blocks
    // background work ("pause") or lets it run throttled or unchanged.
    if playback_in_progress(state).await && playback_diagnostics::signal().pauses_background() {
        return false;
    }
    user_idle_for(TRICKPLAY_IDLE_DELAY)
}

/// Shared "someone is playing" signal for background work. Segment and media
/// range traffic and player heartbeats mark it; live FFmpeg playback work and
/// recent play/resume events count too. Background jobs (trickplay, thumbnails,
/// browser media, subtitle OCR, library indexing) consult
/// `playback_diagnostics::signal()` through this and `wait_for_playback_throttle`.
pub(crate) async fn playback_in_progress(state: &AppState) -> bool {
    let transcoding = !state.active_transcodes.lock().await.is_empty();
    let reported = {
        let mut playback = state.active_playback.lock().await;
        playback.retain(|_, playback| playback.started_at.elapsed() < TRICKPLAY_PLAYBACK_GRACE);
        !playback.is_empty()
    };
    if transcoding || reported {
        playback_diagnostics::signal().mark();
    }
    playback_diagnostics::signal().active()
}

/// Waits while the playback policy pauses background work. Heavy jobs call
/// this between files; it returns at once when nothing is playing.
pub(crate) async fn wait_for_playback_throttle(state: &AppState) {
    while playback_in_progress(state).await && playback_diagnostics::signal().pauses_background() {
        playback_diagnostics::signal().wait_until_background_allowed().await;
    }
}

/// FFmpeg arguments and Windows priority for background media work while
/// playback is active in "limit" mode. `None` when no limit applies.
pub(crate) fn background_ffmpeg_limit(input: &Path, duration: Option<f64>) -> Option<Vec<String>> {
    let limit = playback_diagnostics::signal().limit()?;
    let mut args = vec!["-threads".to_owned(), "1".to_owned()];
    let size = std::fs::metadata(input).map(|meta| meta.len()).unwrap_or(0);
    if let Some(rate) = duration.and_then(|duration| limit.ffmpeg_readrate(size, duration)) {
        args.push("-readrate".to_owned());
        args.push(format!("{rate:.2}"));
    }
    Some(args)
}

pub(crate) fn user_idle_for(minimum: Duration) -> bool {
    #[cfg(windows)]
    unsafe {
        let mut input = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if GetLastInputInfo(&mut input) == 0 {
            return false;
        }
        return GetTickCount().wrapping_sub(input.dwTime) as u64 >= minimum.as_millis() as u64;
    }
    #[cfg(not(windows))]
    {
        let _ = minimum;
        true
    }
}

// FFmpeg's fps filter maps each source timestamp to the nearest output slot, so
// a ten-second interval yields round(duration / 10) thumbnails rather than one
// per started interval. Measured against the bundled FFmpeg build on both sides
// of several interval boundaries; guessing high here makes every affected video
// look unfinished and regenerate on every run.
pub(crate) fn trickplay_expected_frames(duration: f64) -> u64 {
    if !duration.is_finite() || duration <= 0.0 {
        return 1;
    }
    ((duration / TRICKPLAY_INTERVAL_SECONDS) + 0.5)
        .floor()
        .clamp(1.0, u32::MAX as f64) as u64
}

pub(crate) fn trickplay_frame_name(index: u64) -> String {
    format!("{index:08}.jpg")
}

pub(crate) fn trickplay_frames_on_disk(output_dir: &Path) -> (u64, Option<u64>) {
    let mut count = 0;
    let mut highest = None;
    for entry in std::fs::read_dir(output_dir)
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(index) = name
            .strip_suffix(".jpg")
            .filter(|index| index.len() == 8)
            .and_then(|index| index.parse::<u64>().ok())
        else {
            continue;
        };
        count += 1;
        if highest.is_none_or(|current| index > current) {
            highest = Some(index);
        }
    }
    (count, highest)
}

pub(crate) fn trickplay_eta_seconds(output_dir: &Path, started_at: u64, expected_frames: u64) -> Option<u64> {
    // Estimate this file's remaining encode time from frames written in the
    // current run; the library's cached-video percentage is not item progress.
    let now = unix_now();
    let elapsed = now.saturating_sub(started_at);
    if elapsed < 5 || expected_frames == 0 {
        return None;
    }
    let completed_frames = std::fs::read_dir(output_dir)
        .ok()?
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { return false };
            let is_frame = name
                .strip_suffix(".jpg")
                .is_some_and(|index| index.len() == 8 && index.bytes().all(|byte| byte.is_ascii_digit()));
            is_frame
                && entry
                    .metadata()
                    .and_then(|metadata| metadata.modified())
                    .ok()
                    .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
                    .is_some_and(|modified| modified.as_secs() >= started_at)
        })
        .count() as u64;
    if completed_frames >= expected_frames {
        return Some(1);
    }
    if completed_frames == 0 {
        return None;
    }
    let remaining = expected_frames - completed_frames;
    Some(
        ((elapsed as f64 * remaining as f64 / completed_frames as f64).ceil() as u64)
            .clamp(1, 86_400),
    )
}

pub(crate) fn write_trickplay_marker(output_dir: &Path, last_frame: u64) {
    let _ = std::fs::write(
        output_dir.join(TRICKPLAY_COMPLETE_MARKER),
        trickplay_frame_name(last_frame),
    );
}

pub(crate) fn trickplay_marker_is_valid(output_dir: &Path) -> bool {
    std::fs::read_to_string(output_dir.join(TRICKPLAY_COMPLETE_MARKER))
        .ok()
        .map(|frame| frame.trim().to_owned())
        .filter(|frame| !frame.is_empty())
        .is_some_and(|frame| output_dir.join(frame).is_file())
}

/// Previews finished before markers existed are recognised by their frames, and
/// recording a marker keeps every later check down to two file lookups. One
/// missing tail frame still counts as finished so a video whose real frame count
/// differs from the estimate is never rebuilt forever.
pub(crate) fn trickplay_is_complete(output_dir: &Path, duration: Option<f64>) -> bool {
    if trickplay_marker_is_valid(output_dir) {
        return true;
    }
    let Some(duration) = duration.filter(|duration| duration.is_finite() && *duration > 0.0) else {
        return false;
    };
    let expected = trickplay_expected_frames(duration);
    let (present, highest) = trickplay_frames_on_disk(output_dir);
    let Some(highest) = highest.filter(|_| present >= expected.saturating_sub(1).max(1)) else {
        return false;
    };
    write_trickplay_marker(output_dir, highest);
    true
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrickplayVideoResult {
    AlreadyGenerated,
    Generated,
    Skipped,
    Failed,
    /// Stopped because playback started under the "pause" policy; retried.
    Preempted,
}

pub(crate) fn preview_color_repair(codec: &str, color_space: &str) -> Option<&'static str> {
    if color_space != "reserved" { return None; }
    match codec {
        "h264" => Some("h264_metadata=matrix_coefficients=1"),
        "hevc" => Some("hevc_metadata=matrix_coefficients=1"),
        "av1" => Some("av1_metadata=matrix_coefficients=1"),
        _ => None,
    }
}

pub(crate) fn timeline_preview_filter(duration: Option<f64>) -> String {
    let sampling = if duration.is_some_and(|duration| duration < TRICKPLAY_INTERVAL_SECONDS) {
        "select=eq(n\\,0)".to_owned()
    } else if duration.is_none() {
        format!("fps=1/{TRICKPLAY_INTERVAL_SECONDS}:round=up")
    } else {
        format!("fps=1/{TRICKPLAY_INTERVAL_SECONDS}")
    };
    format!("{sampling},scale=960:-2:force_original_aspect_ratio=decrease")
}

pub(crate) async fn preview_stderr_tail(mut stderr: impl tokio::io::AsyncRead + Unpin) -> String {
    const LIMIT: usize = 8192;
    let mut tail = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        match stderr.read(&mut buffer).await {
            Ok(0) => break,
            Ok(count) => {
                tail.extend_from_slice(&buffer[..count]);
                if tail.len() > LIMIT { tail.drain(..tail.len() - LIMIT); }
            }
            Err(error) => {
                return format!("{} [stderr read failed: {error}]", String::from_utf8_lossy(&tail));
            }
        }
    }
    String::from_utf8_lossy(&tail).trim().to_owned()
}

pub(crate) async fn generate_trickplay_video(
    state: &AppState,
    library: &str,
    input: &Path,
) -> TrickplayVideoResult {
    if !state.ffmpeg_path.is_file() || !state.ffprobe_path.is_file() {
        tracing::warn!(library, input = %input.display(), "Timeline-preview tools are missing");
        return TrickplayVideoResult::Failed;
    }
    let Ok(relative) = input.strip_prefix(&state.library_root) else {
        return TrickplayVideoResult::Failed;
    };
    let video_path = relative.to_string_lossy().replace('\\', "/");
    if !video_path.starts_with(&format!("{library}/")) {
        return TrickplayVideoResult::Failed;
    }
    let metadata = match tokio::fs::metadata(input).await {
        Ok(metadata) => metadata,
        Err(error) => {
            tracing::warn!(library, video_path, %error, "Could not read timeline-preview source");
            return TrickplayVideoResult::Failed;
        }
    };
    let key = trickplay_key(&video_path, &metadata);
    let output_dir = state.trickplay_dir.join(key);
    if output_dir.join("no-video").is_file() {
        return TrickplayVideoResult::Skipped;
    }
    if trickplay_marker_is_valid(&output_dir) {
        return TrickplayVideoResult::AlreadyGenerated;
    }
    let probe = hidden_async_command(&state.ffprobe_path)
        .args([
            "-v",
            "error",
            "-select_streams",
            "V:0",
            "-show_entries",
            "stream=codec_name,color_space:format=duration",
            "-of",
            "json",
        ])
        .arg(input)
        .output()
        .await;
    let probe_json = probe
        .as_ref().ok()
        .filter(|result| result.status.success())
        .and_then(|result| serde_json::from_slice::<Value>(&result.stdout).ok());
    if probe_json.as_ref().and_then(|probe| probe["streams"].as_array()).is_some_and(Vec::is_empty) {
        if let Err(error) = tokio::fs::create_dir_all(&output_dir).await {
            tracing::warn!(library, video_path, %error, "Could not record audio-only preview exclusion");
            return TrickplayVideoResult::Failed;
        }
        if let Err(error) = tokio::fs::write(output_dir.join("no-video"), b"no video stream").await {
            tracing::warn!(library, video_path, %error, "Could not record audio-only preview exclusion");
            return TrickplayVideoResult::Failed;
        }
        tracing::info!(library, video_path, "Skipped timeline previews for media without a video stream");
        return TrickplayVideoResult::Skipped;
    }
    let duration = probe_json.as_ref()
        .and_then(|probe| probe["format"]["duration"].as_str())
        .and_then(|text| text.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value > 0.0);
    if probe_json.as_ref().and_then(|probe| probe["streams"].as_array()).is_none() {
        match probe {
            Ok(output) => tracing::warn!(library, video_path, exit_code = ?output.status.code(), stderr = %String::from_utf8_lossy(&output.stderr), stdout = %String::from_utf8_lossy(&output.stdout), "Timeline-preview duration probe failed"),
            Err(error) => tracing::warn!(library, video_path, %error, "Could not launch timeline-preview probe"),
        }
        return TrickplayVideoResult::Failed;
    }
    if duration.is_none() {
        tracing::info!(library, video_path, "Generating timeline previews without duration metadata");
    }
    if trickplay_is_complete(&output_dir, duration) {
        return TrickplayVideoResult::AlreadyGenerated;
    }
    if let Err(error) = tokio::fs::create_dir_all(&output_dir).await {
        tracing::warn!(library, video_path, output = %output_dir.display(), %error, "Could not create timeline-preview output directory");
        return TrickplayVideoResult::Failed;
    }
    let pattern = output_dir.join("%08d.jpg");
    let playback_limit = background_ffmpeg_limit(&input, duration);
    let max_speed = trickplay_max_speed(state, library).await && playback_limit.is_none();
    let video = probe_json.as_ref().and_then(|probe| probe["streams"].as_array()).and_then(|streams| streams.first());
    let color_repair = video.and_then(|video| preview_color_repair(video["codec_name"].as_str().unwrap_or(""), video["color_space"].as_str().unwrap_or("")));
    let mut command = hidden_async_command(&state.ffmpeg_path);
    command
        .args([
            "-y",
            "-v",
            "error",
            "-threads",
            if max_speed { "0" } else { "1" },
            "-filter_threads",
            if max_speed { "0" } else { "1" },
        ]);
    if let Some(limit) = &playback_limit {
        command.args(limit);
        tracing::info!(library, video_path, limit = ?limit, "Limiting timeline-preview generation during playback");
    }
    if let Some(repair) = color_repair {
        command.args(["-bsf:v", repair]);
        tracing::info!(library, video_path, repair, "Correcting reserved color metadata for preview decoding");
    }
    command.arg("-i").arg(input)
        .args(["-map", "0:V:0", "-an", "-vf", &timeline_preview_filter(duration), "-q:v", "5", "-start_number", "0"])
        .arg(pattern)
        .stderr(Stdio::piped());
    #[cfg(windows)]
    command.as_std_mut().creation_flags(
        0x0800_0000
            | if max_speed {
                HIGH_PRIORITY_CLASS
            } else {
                IDLE_PRIORITY_CLASS
            },
    );
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            tracing::warn!(library, video_path, %error, "Could not launch FFmpeg timeline-preview generation");
            return TrickplayVideoResult::Failed;
        }
    };
    let stderr_reader = child.stderr.take().map(|stderr| tokio::spawn(preview_stderr_tail(stderr)));
    let pid = child.id();
    tracing::info!(library = %library, video_path = %video_path, pid = ?pid, max_speed, "Launched FFmpeg timeline-preview generation");
    {
        let mut active = state.active_trickplay_libraries.lock().await;
        if let Some(trickplay) = active.get_mut(library) {
            trickplay.ffmpeg_pid = pid;
            trickplay.current_video = Some(video_path.clone());
            trickplay.current_output_dir = Some(output_dir.clone());
            trickplay.current_video_started_at = Some(unix_now());
            trickplay.current_expected_frames = duration.map(trickplay_expected_frames);
        }
    }
    // Under the "pause" policy, playback that starts mid-video stops this
    // FFmpeg run; the worker waits and regenerates the video afterwards.
    let mut preempted = false;
    let status = loop {
        tokio::select! {
            status = child.wait() => break status,
            _ = tokio::time::sleep(Duration::from_secs(3)) => {
                if playback_diagnostics::signal().pauses_background() {
                    tracing::info!(library = %library, video_path = %video_path, pid = ?pid, "Stopping timeline-preview generation for playback");
                    let _ = child.start_kill();
                    preempted = true;
                }
            }
        }
    };
    let stderr = match stderr_reader {
        Some(reader) => reader.await.unwrap_or_else(|error| format!("stderr reader failed: {error}")),
        None => String::new(),
    };
    {
        let mut active = state.active_trickplay_libraries.lock().await;
        if let Some(trickplay) = active.get_mut(library) {
            trickplay.ffmpeg_pid = None;
            trickplay.current_output_dir = None;
            trickplay.current_video_started_at = None;
            trickplay.current_expected_frames = None;
        }
    }
    if preempted {
        return TrickplayVideoResult::Preempted;
    }
    let succeeded = status.as_ref().is_ok_and(|value| value.success());
    let frames = trickplay_frames_on_disk(&output_dir);
    tracing::info!(library = %library, video_path = %video_path, pid = ?pid, success = succeeded, frames = frames.0, expected_frames = ?duration.map(trickplay_expected_frames), "Finished FFmpeg timeline-preview generation");
    // The marker records the frame FFmpeg actually wrote last, so a rerun never
    // depends on predicting that count a second time.
    match frames.1.filter(|_| succeeded) {
        Some(last_frame) => {
            write_trickplay_marker(&output_dir, last_frame);
            TrickplayVideoResult::Generated
        }
        None => {
            tracing::warn!(library, video_path, pid = ?pid, exit_code = ?status.as_ref().ok().and_then(|status| status.code()), wait_error = ?status.as_ref().err(), frames = frames.0, expected_frames = ?duration.map(trickplay_expected_frames), %stderr, "FFmpeg timeline-preview generation failed");
            TrickplayVideoResult::Failed
        }
    }
}
