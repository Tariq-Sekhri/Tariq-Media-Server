//! Errors, timings and playback diagnostics reported by clients.
use super::*;

pub(crate) async fn report_client_error(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(report): Json<ClientErrorReport>,
) -> StatusCode {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return StatusCode::UNAUTHORIZED;
    };
    let message = truncate_log_value(&report.message, 4_000);
    if message.is_empty() {
        return StatusCode::BAD_REQUEST;
    }
    tracing::error!(
        target: "tms_server::client_error",
        user = %user.name,
        user_id = user.id,
        kind = %truncate_log_value(&report.kind, 120),
        route = %truncate_log_value(&report.route, 1_000),
        source = %truncate_log_value(&report.source, 1_000),
        line = report.line,
        column = report.column,
        user_agent = %truncate_log_value(&report.user_agent, 1_000),
        stack = %truncate_log_value(&report.stack, 8_000),
        "Client error: {message}"
    );
    StatusCode::NO_CONTENT
}

pub(crate) async fn report_client_performance(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(report): Json<ClientPerformanceReport>,
) -> StatusCode {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return StatusCode::UNAUTHORIZED;
    };
    let event = truncate_log_value(report.event.trim(), 120);
    if event.is_empty() {
        return StatusCode::BAD_REQUEST;
    }
    tracing::info!(
        target: "tms_server::performance",
        event = "client_performance",
        phase = %event,
        duration_ms = report.duration_ms,
        route = %truncate_log_value(&report.route, 1_000),
        user = %user.name,
        user_id = user.id,
        details = %truncate_log_value(&report.details.to_string(), 4_000),
        "Browser performance measurement"
    );
    StatusCode::NO_CONTENT
}

/// Client connection samples from the player (about every 12 s while
/// playing). See `playback_diagnostics` for the log format and grep recipes.
pub(crate) async fn report_playback_diagnostics(
    State(state): State<AppState>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(report): Json<playback_diagnostics::PlaybackDiagnosticsReport>,
) -> StatusCode {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return StatusCode::UNAUTHORIZED;
    };
    if report.session.trim().is_empty() || report.downloads.len() > 2_000 || report.stalls.len() > 200 {
        return StatusCode::BAD_REQUEST;
    }
    if report.playing || report.stalled_now {
        playback_diagnostics::signal().mark();
    }
    let network = playback_diagnostics::client_network(Some(peer.ip()), &headers);
    let source_mbps = match safe_library_path(&state.library_root, &report.path) {
        Ok(path) if !report.path.trim().is_empty() => playback_diagnostics::source_mbps(&path, report.duration).await,
        _ => None,
    };
    playback_diagnostics::log_report(&report, user.id, network, source_mbps);
    StatusCode::NO_CONTENT
}

/// Counts bytes and time to first byte for HLS segments and direct media
/// ranges, and marks playback as active for the background-work throttle.
pub(crate) async fn track_playback_transfer(
    State(state): State<AppState>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let Some((kind, stream)) = playback_diagnostics::transfer_stream(request.uri().path()) else {
        return next.run(request).await;
    };
    let started = Instant::now();
    let peer = request
        .extensions()
        .get::<axum::extract::ConnectInfo<SocketAddr>>()
        .map(|info| info.0.ip());
    let network = playback_diagnostics::client_network(peer, request.headers());
    let user_id = file_access(&state, request.headers())
        .await
        .map(|access| access.user.id)
        .unwrap_or(0);
    let response = next.run(request).await;
    if !response.status().is_success() {
        return response;
    }
    let (parts, body) = response.into_parts();
    Response::from_parts(
        parts,
        playback_diagnostics::track_transfer(kind, stream, user_id, network, started, body),
    )
}

pub(crate) async fn admin_playback_throttle(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let user = authenticated_user(&state, &headers)
        .await
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if !has_admin_capability(&user, |permissions| permissions.view_processes) {
        return Err(StatusCode::FORBIDDEN);
    }
    let signal = playback_diagnostics::signal();
    Ok(Json(serde_json::json!({
        "settings": signal.settings(),
        "playback_active": signal.active(),
    })))
}

pub(crate) async fn update_admin_playback_throttle(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(settings): Json<playback_diagnostics::ThrottleSettings>,
) -> Result<Json<playback_diagnostics::ThrottleSettings>, StatusCode> {
    let user = authenticated_user(&state, &headers)
        .await
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if !user.is_admin {
        return Err(StatusCode::FORBIDDEN);
    }
    if !settings.valid() {
        return Err(StatusCode::BAD_REQUEST);
    }
    playback_diagnostics::signal()
        .save_settings(settings)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    state.trickplay_control_notify.notify_waiters();
    state.thumbnail_control_notify.notify_waiters();
    state.browser_media_control_notify.notify_waiters();
    state.subtitle_ocr.notify.notify_waiters();
    tracing::info!(
        target: "tms_server::playback",
        actor = %user.name,
        mode = ?settings.mode,
        limit_read_mb_per_sec = settings.limit_read_mb_per_sec,
        "Background work during playback setting updated"
    );
    Ok(Json(settings))
}

#[derive(Deserialize, Serialize)]
pub(crate) struct PlaybackBufferSetting {
    /// Forward buffer in GB; 0 means the browser's maximum.
    pub(crate) buffer_gb: u16,
}

pub(crate) async fn admin_user_playback_buffer(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(user_id): AxumPath<u64>,
) -> Result<Json<PlaybackBufferSetting>, StatusCode> {
    let actor = authenticated_user(&state, &headers)
        .await
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if !has_admin_capability(&actor, |permissions| permissions.view_users || permissions.edit_users) {
        return Err(StatusCode::FORBIDDEN);
    }
    let states = read_user_states_shared(&state.user_state_path).await;
    let buffer_gb = states
        .users
        .get(&user_id)
        .map(|user| user.playback_preferences.buffer_gb)
        .unwrap_or_else(default_playback_buffer_gb);
    Ok(Json(PlaybackBufferSetting { buffer_gb }))
}

pub(crate) async fn update_admin_user_playback_buffer(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(user_id): AxumPath<u64>,
    Json(setting): Json<PlaybackBufferSetting>,
) -> Result<Json<PlaybackBufferSetting>, StatusCode> {
    let actor = authenticated_user(&state, &headers)
        .await
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if !has_admin_capability(&actor, |permissions| permissions.edit_users) {
        return Err(StatusCode::FORBIDDEN);
    }
    if !valid_playback_buffer_gb(setting.buffer_gb) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let _guard = state.persistence_lock.lock().await;
    let users = read_users(&state.users_path).await;
    let target = users
        .iter()
        .find(|user| user.id == user_id)
        .ok_or(StatusCode::NOT_FOUND)?;
    if actor.id != user_id && !can_administer_user(&actor, target) {
        return Err(StatusCode::FORBIDDEN);
    }
    let mut states = read_user_states(&state.user_state_path).await;
    states
        .users
        .entry(user_id)
        .or_default()
        .playback_preferences
        .buffer_gb = setting.buffer_gb;
    if write_user_states(&state.user_state_path, &states).await != StatusCode::NO_CONTENT {
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    tracing::info!(
        target: "tms_server::playback",
        actor = %actor.name,
        user_id,
        buffer_gb = setting.buffer_gb,
        "Administrator set playback buffer"
    );
    Ok(Json(setting))
}

pub(crate) fn truncate_log_value(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}
