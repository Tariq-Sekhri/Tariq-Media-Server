//! Sign-in, sessions and profiles.
use super::*;

pub(crate) fn device_name(user_agent: &str) -> String {
    let agent = user_agent.to_ascii_lowercase();
    if agent.contains("iphone") || agent.contains("ipad") {
        "Apple mobile device".to_owned()
    } else if agent.contains("android") {
        "Android device".to_owned()
    } else if agent.contains("windows") {
        "Windows device".to_owned()
    } else if agent.contains("macintosh") || agent.contains("mac os") {
        "Mac".to_owned()
    } else if agent.contains("linux") {
        "Linux device".to_owned()
    } else {
        "Browser device".to_owned()
    }
}

pub(crate) fn session_client_details(headers: &HeaderMap) -> (String, String) {
    let user_agent = headers
        .get("user-agent")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .chars()
        .take(1_000)
        .collect();
    let ip_address = headers
        .get("x-forwarded-for")
        .or_else(|| headers.get("x-real-ip"))
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .split(',')
        .next()
        .unwrap_or_default()
        .trim()
        .chars()
        .take(128)
        .collect();
    (user_agent, ip_address)
}

/// Only full admins may edit or delete accounts that hold any admin rights, so a
/// partial admin cannot take over an account with more rights than their own.
pub(crate) fn can_administer_user(actor: &StoredUser, target: &StoredUser) -> bool {
    actor.is_admin
        || actor.id == target.id
        || (!target.is_admin && target.admin_permissions == AdminPermissions::default())
}

pub(crate) fn can_manage_user_sessions(actor: &StoredUser, target: &StoredUser) -> bool {
    has_admin_capability(actor, |permissions| {
        if target.is_admin {
            permissions.logout_admins
        } else {
            permissions.logout_other_users || permissions.logout_admins
        }
    })
}

pub(crate) fn effective_session_expiry(session: &StoredSession) -> u64 {
    let _ = session;
    u64::MAX
}

pub(crate) fn session_public_id(session: &StoredSession) -> String {
    let digest = Sha256::digest(session.token.as_bytes());
    format!("{digest:x}")[..32].to_owned()
}

pub(crate) fn session_has_access_token(session: &StoredSession, token: &str) -> bool {
    session.token == token || (!session.access_token.is_empty() && session.access_token == token)
}

pub(crate) fn session_accepts_access_token(session: &StoredSession, token: &str) -> bool {
    session.token == token || (session.access_token == token
        && !session.access_token.is_empty()
        && session.expires_at > current_unix_timestamp())
}

pub(crate) fn session_user(user: &StoredUser) -> SessionUser {
    SessionUser {
        id: user.id,
        name: user.name.clone(),
        is_admin: user.is_admin,
        admin_permissions: effective_admin_permissions(user),
        password_set: user.password_hash.is_some(),
    }
}

pub(crate) fn auth_session_response(session: &StoredSession, user: &StoredUser) -> AuthSessionResponse {
    AuthSessionResponse {
        token: session.token.clone(),
        refresh_token: session.token.clone(),
        expires_at: effective_session_expiry(session),
        user: session_user(user),
    }
}

pub(crate) async fn authenticated_user(state: &AppState, headers: &HeaderMap) -> Option<StoredUser> {
    user_for_token(state, bearer_token(headers)?).await
}

pub(crate) async fn user_for_token(state: &AppState, token: &str) -> Option<StoredUser> {
    let started = Instant::now();
    let sessions_started = Instant::now();
    let sessions = read_auth_records::<StoredSession>(&state.sessions_path).await;
    let sessions_ms = sessions_started.elapsed().as_millis() as u64;
    let session = sessions
        .iter()
        .find(|session| session_accepts_access_token(session, token))?;
    let users_started = Instant::now();
    let user = read_auth_records::<StoredUser>(&state.users_path)
        .await
        .iter()
        .find(|user| {
            user.id == session.user_id && user.password_version == session.password_version
        })
        .cloned();
    let users_ms = users_started.elapsed().as_millis() as u64;
    let total_ms = started.elapsed().as_millis() as u64;
    if total_ms >= 100 {
        tracing::info!(
            target: "tms_server::performance",
            event = "slow_authentication",
            total_ms,
            sessions_ms,
            users_ms,
            session_count = sessions.len(),
            "Authentication storage lookup was slow"
        );
    }
    user
}

pub(crate) async fn record_session_activity(State(state): State<AppState>, headers: HeaderMap) -> StatusCode {
    let Some(token) = bearer_token(&headers) else {
        return StatusCode::UNAUTHORIZED;
    };
    let _guard = state.persistence_lock.lock().await;
    let mut sessions = read_sessions(&state.sessions_path).await;
    let Some(session) = sessions
        .iter_mut()
        .find(|session| session_accepts_access_token(session, token))
    else {
        return StatusCode::UNAUTHORIZED;
    };
    let now = current_unix_timestamp();
    // A heartbeat is sent after normal user requests. Persisting it at most
    // once per 30 seconds keeps "Last active" useful without turning browsing
    // and playback polling into constant session-file writes.
    if session.last_active_at >= now.saturating_sub(30) {
        return StatusCode::NO_CONTENT;
    }
    session.last_active_at = now;
    match write_sessions(&state.sessions_path, &sessions).await {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(status) => status,
    }
}

pub(crate) const LOGIN_FREE_ATTEMPTS: u32 = 5;

pub(crate) const LOGIN_MAX_LOCKOUT: Duration = Duration::from_secs(15 * 60);

/// Failed sign-in attempts per account name: (failures, next attempt allowed at).
pub(crate) fn login_attempts() -> &'static std::sync::Mutex<HashMap<String, (u32, Instant)>> {
    static ATTEMPTS: std::sync::OnceLock<std::sync::Mutex<HashMap<String, (u32, Instant)>>> =
        std::sync::OnceLock::new();
    ATTEMPTS.get_or_init(Default::default)
}

pub(crate) fn login_lockout(failures: u32) -> Duration {
    if failures < LOGIN_FREE_ATTEMPTS {
        return Duration::ZERO;
    }
    let doublings = (failures - LOGIN_FREE_ATTEMPTS).min(10);
    (Duration::from_secs(15) * 2u32.pow(doublings)).min(LOGIN_MAX_LOCKOUT)
}

/// Count an attempt before checking it, so parallel guesses cannot slip past the limit.
pub(crate) fn begin_login_attempt(key: &str) -> Result<(), StatusCode> {
    let now = Instant::now();
    let mut attempts = login_attempts().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if attempts.len() > 10_000 {
        attempts.retain(|_, (_, allowed_at)| *allowed_at + LOGIN_MAX_LOCKOUT > now);
    }
    let entry = attempts.entry(key.to_owned()).or_insert((0, now));
    if entry.1 > now {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    entry.0 = entry.0.saturating_add(1);
    entry.1 = now + login_lockout(entry.0);
    Ok(())
}

pub(crate) fn finish_login_attempt(key: &str) {
    login_attempts()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(key);
}

pub(crate) async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<LoginRequest>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let started = Instant::now();
    let name = request.name.trim();
    let attempt_key = name.to_ascii_lowercase();
    if let Err(status) = begin_login_attempt(&attempt_key) {
        tracing::warn!(event = "login_throttled", user_name = %name, "Login rejected: too many failed attempts");
        return Err(status);
    }
    let requested_device_id = truncate_log_value(request.device_id.trim(), 128);
    let requested_device_name = truncate_log_value(request.device_name.trim(), 160);
    let user = read_users(&state.users_path)
        .await
        .into_iter()
        .find(|user| user.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| {
            tracing::warn!(event = "login_failed", user_name = %name, "Login rejected: unknown account");
            StatusCode::UNAUTHORIZED
        })?;
    let password_ok = match user.password_hash.clone() {
        Some(hash) => tokio::task::spawn_blocking(move || bcrypt::verify(request.password, &hash))
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or(false),
        None => request.password.is_empty(),
    };
    if !password_ok {
        tracing::warn!(event = "login_failed", user_id = user.id, user_name = %user.name, "Login rejected: invalid password");
        return Err(StatusCode::UNAUTHORIZED);
    }
    finish_login_attempt(&attempt_key);
    let (user_agent, ip_address) = session_client_details(&headers);
    let now = current_unix_timestamp();
    let session = StoredSession {
        token: uuid::Uuid::new_v4().to_string(),
        access_token: String::new(),
        expires_at: 0,
        user_id: user.id,
        password_version: user.password_version,
        created_at: now,
        last_active_at: now,
        device_id: requested_device_id,
        device_name: requested_device_name,
        user_agent,
        ip_address,
    };
    let _guard = state.persistence_lock.lock().await;
    let mut sessions = read_sessions(&state.sessions_path).await;
    if !session.device_id.is_empty() {
        sessions.retain(|existing| {
            !(existing.user_id == user.id && existing.device_id == session.device_id)
        });
    }
    sessions.push(session.clone());
    write_sessions(&state.sessions_path, &sessions).await?;
    tracing::info!(event = "login", user_id = user.id, user_name = %user.name, device = %if session.device_name.is_empty() { device_name(&session.user_agent) } else { session.device_name.clone() }, ip_address = %session.ip_address, duration_ms = started.elapsed().as_millis() as u64, "User logged in and received a device session");
    Ok(Json(
        serde_json::to_value(auth_session_response(&session, &user))
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
    ))
}

pub(crate) async fn setup_status(State(state): State<AppState>) -> Json<SetupStatus> {
    Json(SetupStatus {
        required: read_users(&state.users_path).await.is_empty(),
    })
}

pub(crate) async fn setup_admin(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<SetupAdminRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), StatusCode> {
    let name = request.name.trim().to_owned();
    let requested_device_id = truncate_log_value(request.device_id.trim(), 128);
    let requested_device_name = truncate_log_value(request.device_name.trim(), 160);
    if name.is_empty() || name.chars().count() > 80 || request.password.chars().count() > 256 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let password_hash = if request.password.is_empty() {
        None
    } else {
        Some(
            tokio::task::spawn_blocking(move || {
                bcrypt::hash(request.password, bcrypt::DEFAULT_COST)
            })
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
        )
    };
    let _guard = state.persistence_lock.lock().await;
    let mut users = read_users(&state.users_path).await;
    if !users.is_empty()
        || users
            .iter()
            .any(|user| user.name.eq_ignore_ascii_case(&name))
    {
        return Err(StatusCode::CONFLICT);
    }
    let user = StoredUser {
        id: 1,
        name,
        password_hash,
        created_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
        is_admin: true,
        admin_permissions: AdminPermissions::default(),
        password_version: 0,
        avatar: None,
        storage_quota_bytes: None,
    };
    users.push(user.clone());
    write_users(&state.users_path, &users).await?;
    let (user_agent, ip_address) = session_client_details(&headers);
    let now = current_unix_timestamp();
    let session = StoredSession {
        token: uuid::Uuid::new_v4().to_string(),
        access_token: String::new(),
        expires_at: 0,
        user_id: user.id,
        password_version: user.password_version,
        created_at: now,
        last_active_at: now,
        device_id: requested_device_id,
        device_name: requested_device_name,
        user_agent,
        ip_address,
    };
    write_sessions(&state.sessions_path, &[session.clone()]).await?;
    tracing::info!(event = "setup_admin", user_id = user.id, user_name = %user.name, "Initial administrator created and signed in");
    Ok((
        StatusCode::CREATED,
        Json(
            serde_json::to_value(auth_session_response(&session, &user))
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
        ),
    ))
}

pub(crate) async fn current_session(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<AuthSessionResponse>, StatusCode> {
    let token = bearer_token(&headers).ok_or(StatusCode::UNAUTHORIZED)?;
    let _guard = state.persistence_lock.lock().await;
    let mut sessions = read_sessions(&state.sessions_path).await;
    let session = sessions
        .iter_mut()
        .find(|session| session_accepts_access_token(session, token))
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let users = read_users(&state.users_path).await;
    let user = users
        .iter()
        .find(|user| {
            user.id == session.user_id && user.password_version == session.password_version
        })
        .ok_or(StatusCode::UNAUTHORIZED)?;
    session.last_active_at = current_unix_timestamp();
    let session_snapshot = session.clone();
    write_sessions(&state.sessions_path, &sessions).await?;
    Ok(Json(auth_session_response(&session_snapshot, user)))
}

pub(crate) async fn refresh_session(
    State(state): State<AppState>,
    Json(request): Json<RefreshSessionRequest>,
) -> Result<Json<AuthSessionResponse>, StatusCode> {
    let refresh_token = request.refresh_token.trim();
    if refresh_token.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let _guard = state.persistence_lock.lock().await;
    let mut sessions = read_sessions(&state.sessions_path).await;
    let session = sessions
        .iter_mut()
        .find(|session| session.token == refresh_token)
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if !session.device_id.is_empty() && session.device_id != request.device_id {
        tracing::warn!(
            event = "session_refresh_rejected",
            user_id = session.user_id,
            "Device identity did not match the remembered session"
        );
        return Err(StatusCode::UNAUTHORIZED);
    }
    let users = read_users(&state.users_path).await;
    let user = users
        .iter()
        .find(|user| {
            user.id == session.user_id && user.password_version == session.password_version
        })
        .ok_or(StatusCode::UNAUTHORIZED)?;
    session.last_active_at = current_unix_timestamp();
    let session_snapshot = session.clone();
    let response = auth_session_response(&session_snapshot, user);
    write_sessions(&state.sessions_path, &sessions).await?;
    tracing::info!(event = "session_restored", user_id = user.id, user_name = %user.name, "Device login restored");
    Ok(Json(response))
}

pub(crate) async fn logout(State(state): State<AppState>, headers: HeaderMap) -> StatusCode {
    let Some(token) = bearer_token(&headers).map(str::to_owned) else {
        return StatusCode::NO_CONTENT;
    };
    let _guard = state.persistence_lock.lock().await;
    let mut sessions = read_sessions(&state.sessions_path).await;
    let user_id = sessions
        .iter()
        .find(|session| session_has_access_token(session, &token))
        .map(|session| session.user_id);
    let user = match user_id {
        Some(user_id) => read_users(&state.users_path)
            .await
            .into_iter()
            .find(|user| user.id == user_id),
        None => None,
    };
    sessions.retain(|session| !session_has_access_token(session, &token));
    if write_sessions(&state.sessions_path, &sessions)
        .await
        .is_ok()
    {
        if let Some(user) = user {
            tracing::info!(event = "logout", user_id = user.id, user_name = %user.name, "User logged out");
        }
        StatusCode::NO_CONTENT
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

pub(crate) async fn profile_sessions(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<SessionDevice>>, StatusCode> {
    let user = authenticated_user(&state, &headers)
        .await
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let mut sessions = read_sessions(&state.sessions_path).await;
    sessions.retain(|session| {
        session.user_id == user.id && session.password_version == user.password_version
    });
    sessions.sort_by(|left, right| right.created_at.cmp(&left.created_at));
    let current_access_token = bearer_token(&headers);
    Ok(Json(
        sessions
            .iter()
            .map(|session| SessionDevice::from_session(session, current_access_token))
            .collect(),
    ))
}

pub(crate) async fn revoke_profile_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(token): AxumPath<String>,
) -> StatusCode {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return StatusCode::UNAUTHORIZED;
    };
    let _guard = state.persistence_lock.lock().await;
    let mut sessions = read_sessions(&state.sessions_path).await;
    let before = sessions.len();
    sessions.retain(|session| !(session.user_id == user.id && session_public_id(session) == token));
    if sessions.len() == before {
        return StatusCode::NOT_FOUND;
    }
    match write_sessions(&state.sessions_path, &sessions).await {
        Ok(()) => {
            tracing::info!(event = "session_revoked", user_id = user.id, user_name = %user.name, "User revoked a remembered device");
            StatusCode::NO_CONTENT
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

pub(crate) async fn admin_user_sessions(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(user_id): AxumPath<u64>,
) -> Result<Json<Vec<SessionDevice>>, StatusCode> {
    let actor = authenticated_user(&state, &headers)
        .await
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let users = read_users(&state.users_path).await;
    let target = users
        .iter()
        .find(|user| user.id == user_id)
        .ok_or(StatusCode::NOT_FOUND)?;
    if !can_manage_user_sessions(&actor, target) {
        return Err(StatusCode::FORBIDDEN);
    }
    let mut sessions = read_sessions(&state.sessions_path).await;
    sessions.retain(|session| {
        session.user_id == target.id && session.password_version == target.password_version
    });
    sessions.sort_by(|left, right| right.created_at.cmp(&left.created_at));
    Ok(Json(
        sessions
            .iter()
            .map(|session| SessionDevice::from_session(session, None))
            .collect(),
    ))
}

pub(crate) async fn revoke_admin_user_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath((user_id, token)): AxumPath<(u64, String)>,
) -> StatusCode {
    let Some(actor) = authenticated_user(&state, &headers).await else {
        return StatusCode::UNAUTHORIZED;
    };
    let _guard = state.persistence_lock.lock().await;
    let users = read_users(&state.users_path).await;
    let Some(target) = users.iter().find(|user| user.id == user_id) else {
        return StatusCode::NOT_FOUND;
    };
    if !can_manage_user_sessions(&actor, target) {
        return StatusCode::FORBIDDEN;
    }
    let mut sessions = read_sessions(&state.sessions_path).await;
    let before = sessions.len();
    sessions
        .retain(|session| !(session.user_id == target.id && session_public_id(session) == token));
    if sessions.len() == before {
        return StatusCode::NOT_FOUND;
    }
    match write_sessions(&state.sessions_path, &sessions).await {
        Ok(()) => {
            tracing::info!(event = "session_revoked", actor = %actor.name, user_id = target.id, user_name = %target.name, "Administrator revoked remembered device");
            StatusCode::NO_CONTENT
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

pub(crate) async fn profile(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ProfileResponse>, StatusCode> {
    let user = authenticated_user(&state, &headers)
        .await
        .ok_or(StatusCode::UNAUTHORIZED)?;
    Ok(Json(ProfileResponse {
        avatar: user.avatar,
    }))
}

pub(crate) async fn change_profile_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<ProfilePasswordRequest>,
) -> Result<StatusCode, StatusCode> {
    let user = authenticated_user(&state, &headers)
        .await
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if request.new_password.chars().count() > 256 || request.new_password.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    if let Some(hash) = user.password_hash.clone() {
        let current = request.current_password;
        let valid = tokio::task::spawn_blocking(move || bcrypt::verify(current, &hash))
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or(false);
        if !valid {
            return Err(StatusCode::UNAUTHORIZED);
        }
    }
    let next_password = request.new_password;
    let hash =
        tokio::task::spawn_blocking(move || bcrypt::hash(next_password, bcrypt::DEFAULT_COST))
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let _guard = state.persistence_lock.lock().await;
    let mut users = read_users(&state.users_path).await;
    let profile = users
        .iter_mut()
        .find(|candidate| candidate.id == user.id)
        .ok_or(StatusCode::NOT_FOUND)?;
    profile.password_hash = Some(hash);
    profile.password_version = profile.password_version.saturating_add(1);
    write_users(&state.users_path, &users).await?;
    let mut sessions = read_sessions(&state.sessions_path).await;
    sessions.retain(|session| session.user_id != user.id);
    write_sessions(&state.sessions_path, &sessions).await?;
    tracing::info!(event = "password_changed", user_id = user.id, user_name = %user.name, "User changed own password and ended remembered sessions");
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn upload_profile_avatar(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Json<ProfileResponse>, StatusCode> {
    let user = authenticated_user(&state, &headers)
        .await
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let Some(field) = multipart
        .next_field()
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?
    else {
        return Err(StatusCode::BAD_REQUEST);
    };
    if field.name() != Some("avatar") {
        return Err(StatusCode::BAD_REQUEST);
    }
    let filename = field
        .file_name()
        .and_then(|name| Path::new(name).file_name())
        .and_then(|name| name.to_str())
        .ok_or(StatusCode::BAD_REQUEST)?;
    let extension = filename
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    if !["jpg", "jpeg", "png", "webp", "gif", "avif"].contains(&extension.as_str()) {
        return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    let bytes = field.bytes().await.map_err(|_| StatusCode::BAD_REQUEST)?;
    if bytes.is_empty() || bytes.len() > 10 * 1024 * 1024 {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let saved_name = format!("user-{}-{}.{}", user.id, uuid::Uuid::new_v4(), extension);
    tokio::fs::create_dir_all(&state.profile_avatars_dir)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    tokio::fs::write(state.profile_avatars_dir.join(&saved_name), bytes)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let _guard = state.persistence_lock.lock().await;
    let mut users = read_users(&state.users_path).await;
    let profile = users
        .iter_mut()
        .find(|candidate| candidate.id == user.id)
        .ok_or(StatusCode::NOT_FOUND)?;
    let previous = profile.avatar.replace(saved_name.clone());
    write_users(&state.users_path, &users).await?;
    if let Some(previous) = previous {
        let _ = tokio::fs::remove_file(state.profile_avatars_dir.join(previous)).await;
    }
    tracing::info!(user_id = user.id, user_name = %user.name, "User updated profile avatar");
    Ok(Json(ProfileResponse {
        avatar: Some(saved_name),
    }))
}

// Windows can briefly deny opens of a file being atomically replaced, even
// when readers allow delete sharing. Keep auth readers out of that window;
// an I/O error here must not be mistaken for a revoked login.
pub(crate) static AUTH_RECORDS_LOCK: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

/// Writes drop the cached copy, so this only bounds how long an edit made by
/// another program can go unnoticed.
pub(crate) const AUTH_RECORDS_RECHECK: Duration = Duration::from_secs(2);

/// Signing in is checked on nearly every request. Confirmed records are reused
/// without waiting for a disk that may be busy, or for a write in progress.
pub(crate) async fn read_auth_records<T: serde::de::DeserializeOwned + Send + Sync + 'static>(path: &Path) -> Arc<Vec<T>> {
    if let Some(records) = persistence::recently_checked(path, AUTH_RECORDS_RECHECK) {
        return records;
    }
    let _guard = AUTH_RECORDS_LOCK.read().await;
    persistence::read_shared_or_last(path).await.unwrap_or_default()
}

pub(crate) async fn read_sessions(path: &Path) -> Vec<StoredSession> {
    Arc::unwrap_or_clone(read_auth_records(path).await)
}

pub(crate) async fn write_sessions(path: &Path, sessions: &[StoredSession]) -> Result<(), StatusCode> {
    let _guard = AUTH_RECORDS_LOCK.write().await;
    // Authentication reads without the persistence lock. Heartbeats must never
    // expose a truncated file: a transient empty read becomes a permanent logout.
    write_persisted_json(path, &sessions.to_vec()).await
}
