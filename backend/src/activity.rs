//! Playback, access and download activity.
use super::*;

pub(crate) async fn playback_activity(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(activity): Json<PlaybackActivity>,
) -> StatusCode {
    const VALID_EVENTS: [&str; 5] = ["started", "resumed", "paused", "stopped", "completed"];
    let Some(user) = authenticated_user(&state, &headers).await else {
        return StatusCode::UNAUTHORIZED;
    };
    if !VALID_EVENTS.contains(&activity.event.as_str())
        || activity.media_name.trim().is_empty()
        || activity.path.trim().is_empty()
        || !activity.position.is_finite()
        || !activity.duration.is_finite()
        || safe_library_path(&state.library_root, &activity.path).is_err()
    {
        return StatusCode::BAD_REQUEST;
    }
    let activity_key = format!("{}:{}", user.id, activity.path);
    let mut active_playback = state.active_playback.lock().await;
    let playback_session = match activity.event.as_str() {
        "started" | "resumed" => {
            playback_diagnostics::signal().mark();
            active_playback.insert(
                activity_key,
                ActivePlayback {
                    started_at: Instant::now(),
                    started_position: activity.position.max(0.0),
                    user_name: user.name.clone(),
                    video_path: activity.path.clone(),
                    reported_at: unix_now(),
                },
            );
            None
        }
        "paused" | "stopped" | "completed" => active_playback.remove(&activity_key),
        _ => None,
    };
    drop(active_playback);
    tracing::info!(
        target: "tms_server::playback",
        event = %activity.event,
        user = %user.name,
        media = %activity.media_name,
        path = %activity.path,
        position_seconds = activity.position.max(0.0).round() as u64,
        duration_seconds = activity.duration.max(0.0).round() as u64,
        session_seconds = playback_session.as_ref().map(|session| session.started_at.elapsed().as_secs()).unwrap_or(0),
        watched_seconds = playback_session.as_ref().map(|session| (activity.position - session.started_position).max(0.0).round() as u64).unwrap_or(0),
        "Playback activity"
    );
    queue_playback_activity_write(&state, user.id, activity);
    StatusCode::NO_CONTENT
}

pub(crate) const MEDIA_READ_CHUNK_BYTES: usize = 4 * 1024 * 1024;

/// Progress reports arrive every few seconds per player. Persisting each one
/// rewrites the whole user-state file under the shared persistence lock, so on
/// a busy disk they queued up for seconds and starved other writers. Reports
/// are queued and one background writer applies every pending report in a
/// single read/write; the client keeps its own local copy of progress.
pub(crate) static PENDING_PLAYBACK_ACTIVITY: std::sync::Mutex<Vec<(u64, PlaybackActivity, u64)>> = std::sync::Mutex::new(Vec::new());

pub(crate) static PLAYBACK_ACTIVITY_WRITER_SCHEDULED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn queue_playback_activity_write(state: &AppState, user_id: u64, activity: PlaybackActivity) {
    PENDING_PLAYBACK_ACTIVITY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push((user_id, activity, current_unix_timestamp()));
    if PLAYBACK_ACTIVITY_WRITER_SCHEDULED.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    let state = state.clone();
    tokio::spawn(async move {
        let lock_wait_started = Instant::now();
        let _guard = state.persistence_lock.lock().await;
        // Clear the flag before draining: a report queued after the drain
        // schedules another writer, which waits for this one's lock.
        PLAYBACK_ACTIVITY_WRITER_SCHEDULED.store(false, std::sync::atomic::Ordering::Release);
        let pending = std::mem::take(&mut *PENDING_PLAYBACK_ACTIVITY.lock().unwrap_or_else(|poisoned| poisoned.into_inner()));
        if pending.is_empty() {
            return;
        }
        let lock_wait_ms = lock_wait_started.elapsed().as_millis();
        let write_started = Instant::now();
        let mut states = read_user_states(&state.user_state_path).await;
        for (user_id, activity, updated) in &pending {
            playback_progress::record(states.users.entry(*user_id).or_default(), activity, *updated);
        }
        let status = write_user_states(&state.user_state_path, &states).await;
        let write_ms = write_started.elapsed().as_millis();
        if status != StatusCode::NO_CONTENT {
            tracing::error!(reports = pending.len(), %status, "Could not persist playback activity");
        } else if lock_wait_ms >= 1000 || write_ms >= 1000 {
            tracing::warn!(reports = pending.len(), lock_wait_ms, write_ms, "Slow playback activity persistence");
        }
    });
}

pub(crate) async fn access_activity(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(activity): Json<AccessActivity>,
) -> StatusCode {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return StatusCode::UNAUTHORIZED;
    };
    let path = activity.path.trim().replace('\\', "/");
    if path.is_empty() || safe_library_path(&state.library_root, &path).is_err() {
        return StatusCode::BAD_REQUEST;
    }
    let _guard = state.persistence_lock.lock().await;
    let mut states = read_user_states(&state.user_state_path).await;
    touch_last_accessed(&mut states, user.id, &path);
    if write_user_states(&state.user_state_path, &states).await != StatusCode::NO_CONTENT {
        return StatusCode::INTERNAL_SERVER_ERROR;
    }
    StatusCode::NO_CONTENT
}

pub(crate) async fn file_download_activity(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(activity): Json<FileDownloadActivity>,
) -> StatusCode {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return StatusCode::UNAUTHORIZED;
    };
    let path = activity.path.trim().replace('\\', "/");
    if activity.media_name.trim().is_empty()
        || safe_library_path(&state.library_root, &path).is_err()
    {
        return StatusCode::BAD_REQUEST;
    }
    let _guard = state.persistence_lock.lock().await;
    let mut states = read_user_states(&state.user_state_path).await;
    touch_last_accessed(&mut states, user.id, &path);
    if write_user_states(&state.user_state_path, &states).await != StatusCode::NO_CONTENT {
        return StatusCode::INTERNAL_SERVER_ERROR;
    }
    tracing::info!(event = "file_downloaded", user = %user.name, media = %activity.media_name, path = %path, "File download started");
    StatusCode::NO_CONTENT
}
