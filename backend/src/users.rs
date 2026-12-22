//! Accounts and their administration.
use super::*;

pub(crate) async fn admin_users(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<
    (
        [(axum::http::header::HeaderName, HeaderValue); 1],
        Json<Vec<AdminUser>>,
    ),
    StatusCode,
> {
    if !authenticated_user(&state, &headers)
        .await
        .is_some_and(|user| {
            has_admin_capability(&user, |permissions| {
                permissions.view_users
                    || permissions.create_users
                    || permissions.edit_users
                    || permissions.delete_users
                    || permissions.manage_libraries
                    || permissions.manage_downloads
            })
        })
    {
        return Err(StatusCode::FORBIDDEN);
    }
    // Storage reconciliation stats every allocated media file and can take
    // seconds on an external/NAS library. It already runs during maintenance
    // and storage-changing operations; listing accounts should only read the
    // latest persisted ledger snapshot.
    let ledger = read_storage_ledger(&state.storage_path).await;
    let sessions = read_sessions(&state.sessions_path).await;
    Ok((
        [(
            CACHE_CONTROL,
            HeaderValue::from_static("private, max-age=60"),
        )],
        Json(
            read_users(&state.users_path)
                .await
                .iter()
                .map(|user| {
                    AdminUser::from_user(
                        user,
                        &ledger,
                        sessions
                            .iter()
                            .filter(|session| session.user_id == user.id)
                            .map(|session| session.last_active_at.max(session.created_at))
                            .max(),
                    )
                })
                .collect(),
        ),
    ))
}

pub(crate) async fn create_admin_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CreateUserRequest>,
) -> Result<(StatusCode, Json<AdminUser>), StatusCode> {
    let Some(actor) = authenticated_user(&state, &headers).await else {
        return Err(StatusCode::UNAUTHORIZED);
    };
    if !has_admin_capability(&actor, |permissions| permissions.create_users) {
        return Err(StatusCode::FORBIDDEN);
    }
    if !actor.is_admin
        && (request.is_admin || request.admin_permissions != AdminPermissions::default())
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let name = request.name.trim().to_owned();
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
    if users
        .iter()
        .any(|user| user.name.eq_ignore_ascii_case(&name))
    {
        return Err(StatusCode::CONFLICT);
    }
    let id = users
        .iter()
        .map(|user| user.id)
        .max()
        .unwrap_or(0)
        .checked_add(1)
        .ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
    let user = StoredUser {
        id,
        name,
        password_hash,
        created_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
        is_admin: request.is_admin,
        admin_permissions: if request.is_admin {
            AdminPermissions::default()
        } else {
            request.admin_permissions
        },
        password_version: 0,
        avatar: None,
        storage_quota_bytes: if request.is_admin {
            None
        } else {
            request.storage_quota_bytes
        },
    };
    users.push(user.clone());
    write_users(&state.users_path, &users).await?;
    tracing::info!(event = "user_created", actor = %actor.name, user_id = user.id, user_name = %user.name, "User created");
    let ledger = read_storage_ledger(&state.storage_path).await;
    Ok((
        StatusCode::CREATED,
        Json(AdminUser::from_user(&user, &ledger, None)),
    ))
}

pub(crate) async fn update_admin_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(user_id): AxumPath<u64>,
    Json(request): Json<UpdateUserRequest>,
) -> Result<Json<AdminUser>, StatusCode> {
    let Some(actor) = authenticated_user(&state, &headers).await else {
        return Err(StatusCode::UNAUTHORIZED);
    };
    if !has_admin_capability(&actor, |permissions| permissions.edit_users) {
        return Err(StatusCode::FORBIDDEN);
    }
    if !actor.is_admin && (request.is_admin.is_some() || request.admin_permissions.is_some()) {
        return Err(StatusCode::FORBIDDEN);
    }
    if request
        .password
        .as_ref()
        .is_some_and(|password| password.chars().count() > 256)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let next_password_hash = if let Some(password) = request.password {
        Some(if password.is_empty() {
            None
        } else {
            Some(
                tokio::task::spawn_blocking(move || bcrypt::hash(password, bcrypt::DEFAULT_COST))
                    .await
                    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
                    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
            )
        })
    } else {
        None
    };
    let _guard = state.persistence_lock.lock().await;
    let mut users = read_users(&state.users_path).await;
    let index = users
        .iter()
        .position(|user| user.id == user_id)
        .ok_or(StatusCode::NOT_FOUND)?;
    if !can_administer_user(&actor, &users[index]) {
        return Err(StatusCode::FORBIDDEN);
    }
    if !actor.is_admin && actor.id == user_id && request.storage_quota_bytes.is_some() {
        return Err(StatusCode::FORBIDDEN);
    }
    if let Some(is_admin) = request.is_admin {
        users[index].is_admin = is_admin;
    }
    if let Some(admin_permissions) = request.admin_permissions {
        users[index].admin_permissions = admin_permissions;
    }
    if let Some(storage_quota_bytes) = request.storage_quota_bytes {
        users[index].storage_quota_bytes = storage_quota_bytes;
    }
    if users[index].is_admin {
        users[index].storage_quota_bytes = None;
    }
    let password_changed = next_password_hash.is_some();
    if let Some(password_hash) = next_password_hash {
        users[index].password_hash = password_hash;
        users[index].password_version = users[index].password_version.saturating_add(1);
        let mut sessions = read_sessions(&state.sessions_path).await;
        sessions.retain(|session| session.user_id != user_id);
        write_sessions(&state.sessions_path, &sessions).await?;
    }
    if !users.iter().any(|user| user.is_admin) {
        return Err(StatusCode::BAD_REQUEST);
    }
    write_users(&state.users_path, &users).await?;
    let ledger = read_storage_ledger(&state.storage_path).await;
    let last_active_at = read_sessions(&state.sessions_path)
        .await
        .iter()
        .filter(|session| session.user_id == user_id)
        .map(|session| session.last_active_at.max(session.created_at))
        .max();
    let response = AdminUser::from_user(&users[index], &ledger, last_active_at);
    tracing::info!(event = if password_changed { "password_changed_by_admin" } else { "user_updated" }, actor = %actor.name, user_id, user_name = %users[index].name, "User updated");
    Ok(Json(response))
}

pub(crate) async fn delete_admin_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(user_id): AxumPath<u64>,
) -> StatusCode {
    let Some(actor) = authenticated_user(&state, &headers).await else {
        return StatusCode::UNAUTHORIZED;
    };
    if !has_admin_capability(&actor, |permissions| permissions.delete_users) {
        return StatusCode::FORBIDDEN;
    }
    if actor.id == user_id {
        return StatusCode::BAD_REQUEST;
    }

    let _guard = state.persistence_lock.lock().await;
    let mut users = read_users(&state.users_path).await;
    let Some(index) = users.iter().position(|user| user.id == user_id) else {
        return StatusCode::NOT_FOUND;
    };
    if !can_administer_user(&actor, &users[index]) {
        return StatusCode::FORBIDDEN;
    }
    if users[index].is_admin && users.iter().filter(|user| user.is_admin).count() == 1 {
        return StatusCode::BAD_REQUEST;
    }
    let deleted = users.remove(index);

    let mut sessions = read_sessions(&state.sessions_path).await;
    sessions.retain(|session| session.user_id != user_id);
    let mut libraries = read_libraries(&state).await;
    for library in libraries.values_mut() {
        library
            .members
            .retain(|member| !member.name.eq_ignore_ascii_case(&deleted.name));
    }

    if write_sessions(&state.sessions_path, &sessions)
        .await
        .is_err()
        || write_libraries(&state.libraries_path, &libraries).await != StatusCode::NO_CONTENT
        || write_users(&state.users_path, &users).await.is_err()
    {
        return StatusCode::INTERNAL_SERVER_ERROR;
    }
    tracing::info!(
        actor = %actor.name,
        user_id = deleted.id,
        user_name = %deleted.name,
        "User deleted and sessions revoked"
    );
    StatusCode::NO_CONTENT
}

pub(crate) async fn read_users(path: &Path) -> Vec<StoredUser> {
    Arc::unwrap_or_clone(read_auth_records(path).await)
}

pub(crate) async fn write_users(path: &Path, users: &[StoredUser]) -> Result<(), StatusCode> {
    let _guard = AUTH_RECORDS_LOCK.write().await;
    // Account updates must preserve the same uninterrupted authentication reads.
    write_persisted_json(path, &users.to_vec()).await
}
