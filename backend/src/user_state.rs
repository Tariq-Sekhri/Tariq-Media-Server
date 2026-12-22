//! Favorites, tags, playlists, preferences and playback positions.
use super::*;

#[derive(Default, Deserialize)]
pub(crate) struct UserStateQuery {
    pub(crate) view: Option<String>,
}

pub(crate) async fn user_state(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<UserStateQuery>,
) -> Result<Json<UserState>, StatusCode> {
    let user = authenticated_user(&state, &headers)
        .await
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let mut user_state = read_user_states_shared(&state.user_state_path)
        .await
        .users
        .get(&user.id)
        .cloned()
        .unwrap_or_default();
    if query.view.as_deref() == Some("playback") {
        // Playback only needs progress, favorites, recency and preferences.
        // Tags dominate the full state and would make every Play wait on them.
        user_state.tags.clear();
        user_state.tag_catalog.clear();
        user_state.playlists.clear();
    } else {
        merge_archive_tags(&state.user_state_path, &mut user_state).await;
    }
    retain_visible_user_state(&user, &read_libraries(&state).await, &mut user_state);
    Ok(Json(user_state))
}

pub(crate) fn valid_playback_preferences(preferences: &PlaybackPreferences) -> bool {
    preferences.intro_seconds <= 600
        && preferences.ending_seconds <= 600
        && preferences.image_seconds >= 1
        && preferences.image_seconds <= 300
        && valid_playback_buffer_gb(preferences.buffer_gb)
        && preferences.caption_preferences.font_size >= 50
        && preferences.caption_preferences.font_size <= 200
        && is_caption_color(&preferences.caption_preferences.text_color)
        && is_caption_color(&preferences.caption_preferences.background_color)
        && (0.0..=1.0).contains(&preferences.caption_preferences.background_opacity)
        && matches!(
            preferences.caption_preferences.font_family.as_str(),
            "system" | "serif" | "monospace"
        )
        && matches!(
            preferences.caption_preferences.text_edge.as_str(),
            "outline" | "shadow" | "none"
        )
        && (5.0..=95.0).contains(&preferences.caption_preferences.position_x)
        && (5.0..=95.0).contains(&preferences.caption_preferences.position_y)
        && preferences.auto_skip_by_show.len() <= 1_000
        && preferences.auto_skip_by_show.keys().all(|key| !key.trim().is_empty() && key.len() <= 500)
}

pub(crate) fn is_caption_color(value: &str) -> bool {
    value.len() == 7
        && value.starts_with('#')
        && value
            .chars()
            .skip(1)
            .all(|character| character.is_ascii_hexdigit())
}

pub(crate) async fn update_playback_preferences(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(preferences): Json<PlaybackPreferences>,
) -> Result<Json<PlaybackPreferences>, StatusCode> {
    let user = authenticated_user(&state, &headers)
        .await
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if !valid_playback_preferences(&preferences) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let _guard = state.persistence_lock.lock().await;
    let mut states = read_user_states(&state.user_state_path).await;
    states
        .users
        .entry(user.id)
        .or_default()
        .playback_preferences = preferences.clone();
    if write_user_states(&state.user_state_path, &states).await != StatusCode::NO_CONTENT {
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    tracing::info!(
        target: "tms_server::playback",
        user = %user.name,
        auto_skip = preferences.auto_skip_enabled,
        auto_next = preferences.auto_next_enabled,
        intro_seconds = preferences.intro_seconds,
        ending_seconds = preferences.ending_seconds,
        image_seconds = preferences.image_seconds,
        buffer_gb = preferences.buffer_gb,
        "Playback preferences updated"
    );
    Ok(Json(preferences))
}

pub(crate) async fn update_caption_selection(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(selection): Json<CaptionSelectionUpdate>,
) -> Result<StatusCode, StatusCode> {
    let user = authenticated_user(&state, &headers)
        .await
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let key = selection.key.trim();
    if key.is_empty()
        || key.len() > 500
        || !matches!(selection.source.as_str(), "off" | "local" | "local_pgs" | "remote")
        || selection.track_label.as_ref().is_some_and(|label| label.len() > 500)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let _guard = state.persistence_lock.lock().await;
    let mut states = read_user_states(&state.user_state_path).await;
    states.users.entry(user.id).or_default().caption_selections.insert(
        key.to_owned(),
        CaptionSelection {
            source: selection.source,
            track_label: selection.track_label,
        },
    );
    if write_user_states(&state.user_state_path, &states).await != StatusCode::NO_CONTENT {
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn favorites(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<BTreeSet<String>>, StatusCode> {
    let user = authenticated_user(&state, &headers)
        .await
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let libraries = read_libraries(&state).await;
    let mut favorites = read_user_states_shared(&state.user_state_path)
        .await
        .users
        .get(&user.id)
        .map(|user_state| user_state.favorites.clone())
        .unwrap_or_default();
    favorites.retain(|path| can_view_library_path(&user, &libraries, path));
    Ok(Json(favorites))
}

pub(crate) async fn update_favorite(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(update): Json<FavoriteUpdate>,
) -> impl IntoResponse {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return StatusCode::UNAUTHORIZED;
    };
    if update.path.trim().is_empty()
        || safe_library_path(&state.library_root, &update.path).is_err()
    {
        return StatusCode::BAD_REQUEST;
    }
    let _guard = state.persistence_lock.lock().await;
    let mut states = read_user_states(&state.user_state_path).await;
    let favorites = &mut states.users.entry(user.id).or_default().favorites;
    if update.favorite {
        favorites.insert(update.path);
    } else {
        favorites.remove(&update.path);
    }
    write_user_states(&state.user_state_path, &states).await
}

pub(crate) fn clean_playlist_name(value: &str) -> Option<String> {
    clean_folder_name(value)
}

pub(crate) fn clean_folder_name(value: &str) -> Option<String> {
    let name = value.trim();
    (!name.is_empty()
        && name.chars().count() <= 80
        && !name.contains(['/', '\\'])
        && !matches!(name, "." | "..")
        && !name.chars().any(char::is_control))
    .then(|| name.to_owned())
}

pub(crate) fn normalize_tags(values: Vec<String>) -> Option<BTreeSet<String>> {
    if values.len() > 20 {
        return None;
    }
    let mut tags = BTreeSet::new();
    let mut lowercase = BTreeSet::new();
    for value in values {
        let tag = value.trim().trim_start_matches('#').trim();
        if tag.is_empty() {
            continue;
        }
        if tag.chars().count() > 32 || tag.chars().any(char::is_control) {
            return None;
        }
        if lowercase.insert(tag.to_lowercase()) {
            tags.insert(tag.to_owned());
        }
    }
    Some(tags)
}

pub(crate) async fn organize_item(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<OrganizeItemRequest>,
) -> StatusCode {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return StatusCode::UNAUTHORIZED;
    };
    let path = request
        .path
        .trim()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_owned();
    let Some(library_path) = path.split('/').next().filter(|part| !part.is_empty()) else {
        return StatusCode::BAD_REQUEST;
    };
    let Some(tags) = normalize_tags(request.tags) else {
        return StatusCode::BAD_REQUEST;
    };
    if !safe_relative_path(&path) {
        return StatusCode::NOT_FOUND;
    }
    let target = state.library_root.join(&path);
    let is_folder = target.is_dir();
    if !is_folder && !target.is_file() {
        return StatusCode::NOT_FOUND;
    }
    if is_folder && !request.playlist_ids.is_empty() {
        return StatusCode::BAD_REQUEST;
    }
    let libraries = read_libraries(&state).await;
    let allowed = user.is_admin
        || libraries.get(library_path).is_some_and(|library| {
            library
                .members
                .iter()
                .any(|member| member.can_view && member.name.eq_ignore_ascii_case(&user.name))
        });
    if !allowed {
        return StatusCode::FORBIDDEN;
    }
    let _guard = state.persistence_lock.lock().await;
    let mut states = read_user_states(&state.user_state_path).await;
    let user_state = states.users.entry(user.id).or_default();
    if !request
        .playlist_ids
        .iter()
        .all(|id| user_state.playlists.contains_key(id))
    {
        return StatusCode::NOT_FOUND;
    }
    let updated_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    if tags.is_empty() {
        user_state.tags.remove(&path);
    } else {
        for tag in &tags {
            user_state
                .tag_catalog
                .entry(tag.clone())
                .or_insert_with(|| TagDefinition {
                    name: tag.clone(),
                    created_at: updated_at,
                    updated_at,
                })
                .updated_at = updated_at;
        }
        user_state.tags.insert(path.clone(), tags);
    }
    for playlist in user_state.playlists.values_mut() {
        if request.playlist_ids.contains(&playlist.id) {
            if playlist.paths.insert(path.clone()) {
                playlist.updated_at = updated_at;
            }
        } else {
            if playlist.paths.remove(&path) {
                playlist.updated_at = updated_at;
            }
        }
    }
    let status = write_user_states(&state.user_state_path, &states).await;
    if status == StatusCode::NO_CONTENT {
        tracing::info!(user = %user.name, path, "Media organization updated");
    }
    status
}

/// Applies post-download tags, playlist membership, and favorite status to
/// a user's state for every published path.
pub(crate) fn apply_ytdlp_organization_to_user_state(
    user_state: &mut UserState,
    paths: &[String],
    normalized_tags: &BTreeSet<String>,
    playlist_id: Option<String>,
    new_playlist_name: Option<String>,
    favorite: bool,
    updated_at: u64,
) -> Result<(), String> {
    let target_playlist_id = if let Some(name) = new_playlist_name {
        if let Some(existing) = user_state
            .playlists
            .values()
            .find(|playlist| playlist.name.eq_ignore_ascii_case(&name))
        {
            Some(existing.id.clone())
        } else {
            let playlist = Playlist {
                id: uuid::Uuid::new_v4().to_string(),
                name,
                paths: BTreeSet::new(),
                created_at: updated_at,
                updated_at,
            };
            let id = playlist.id.clone();
            user_state.playlists.insert(id.clone(), playlist);
            Some(id)
        }
    } else {
        playlist_id
    };
    if let Some(id) = target_playlist_id.as_ref()
        && !user_state.playlists.contains_key(id)
    {
        return Err("The selected playlist no longer exists.".to_owned());
    }
    for path in paths {
        if favorite {
            user_state.favorites.insert(path.clone());
        }
        if !normalized_tags.is_empty() {
            for tag in normalized_tags {
                user_state
                    .tag_catalog
                    .entry(tag.clone())
                    .or_insert_with(|| TagDefinition {
                        name: tag.clone(),
                        created_at: updated_at,
                        updated_at,
                    })
                    .updated_at = updated_at;
            }
            user_state
                .tags
                .insert(path.clone(), normalized_tags.iter().cloned().collect());
        }
        if let Some(id) = target_playlist_id.as_ref()
            && let Some(playlist) = user_state.playlists.get_mut(id)
            && playlist.paths.insert(path.clone())
        {
            playlist.updated_at = updated_at;
        }
    }
    Ok(())
}

pub(crate) async fn apply_ytdlp_organization(
    state: &AppState,
    user_id: u64,
    paths: &[String],
    tags: Vec<String>,
    playlist_id: Option<String>,
    new_playlist_name: Option<String>,
    favorite: bool,
) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    let has_tags = !tags.is_empty();
    let has_playlist = playlist_id.is_some() || new_playlist_name.is_some();
    if !has_tags && !has_playlist && !favorite {
        return Ok(());
    }
    let normalized_tags = if has_tags {
        normalize_tags(tags).ok_or_else(|| "One or more tags are invalid.".to_owned())?
    } else {
        BTreeSet::new()
    };
    let _guard = state.persistence_lock.lock().await;
    let mut states = read_user_states(&state.user_state_path).await;
    let user_state = states.users.entry(user_id).or_default();
    let updated_at = unix_now();
    apply_ytdlp_organization_to_user_state(
        user_state,
        paths,
        &normalized_tags,
        playlist_id,
        new_playlist_name,
        favorite,
        updated_at,
    )?;
    if write_user_states(&state.user_state_path, &states).await != StatusCode::NO_CONTENT {
        return Err("Downloaded media could not be organized.".to_owned());
    }
    Ok(())
}

pub(crate) async fn create_tag(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CreateTagRequest>,
) -> Result<(StatusCode, Json<TagDefinition>), StatusCode> {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return Err(StatusCode::UNAUTHORIZED);
    };
    let Some(name) = normalize_tags(vec![request.name]).and_then(|mut tags| tags.pop_first())
    else {
        return Err(StatusCode::BAD_REQUEST);
    };
    let _guard = state.persistence_lock.lock().await;
    let mut states = read_user_states(&state.user_state_path).await;
    let user_state = states.users.entry(user.id).or_default();
    if user_state
        .tag_catalog
        .keys()
        .chain(user_state.tags.values().flatten())
        .any(|tag| tag.eq_ignore_ascii_case(&name))
    {
        return Err(StatusCode::CONFLICT);
    }
    let created_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let tag = TagDefinition {
        name: name.clone(),
        created_at,
        updated_at: created_at,
    };
    user_state.tag_catalog.insert(name, tag.clone());
    if write_user_states(&state.user_state_path, &states).await != StatusCode::NO_CONTENT {
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    tracing::info!(user = %user.name, tag = %tag.name, "Tag created");
    Ok((StatusCode::CREATED, Json(tag)))
}

pub(crate) async fn delete_tag(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(name): AxumPath<String>,
) -> StatusCode {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return StatusCode::UNAUTHORIZED;
    };
    let Some(name) = normalize_tags(vec![name]).and_then(|mut tags| tags.pop_first()) else {
        return StatusCode::BAD_REQUEST;
    };
    let _guard = state.persistence_lock.lock().await;
    let mut states = read_user_states(&state.user_state_path).await;
    let user_state = states.users.entry(user.id).or_default();
    let catalog_name = user_state
        .tag_catalog
        .keys()
        .find(|tag| tag.eq_ignore_ascii_case(&name))
        .cloned();
    let was_assigned = user_state
        .tags
        .values()
        .any(|tags| tags.iter().any(|tag| tag.eq_ignore_ascii_case(&name)));
    if catalog_name.is_none() && !was_assigned {
        return StatusCode::NOT_FOUND;
    }
    if let Some(catalog_name) = catalog_name {
        user_state.tag_catalog.remove(&catalog_name);
    }
    for tags in user_state.tags.values_mut() {
        tags.retain(|tag| !tag.eq_ignore_ascii_case(&name));
    }
    user_state.tags.retain(|_, tags| !tags.is_empty());
    match write_user_states(&state.user_state_path, &states).await {
        StatusCode::NO_CONTENT => {
            tracing::info!(user = %user.name, tag = %name, "Tag deleted");
            StatusCode::NO_CONTENT
        }
        status => status,
    }
}

pub(crate) async fn create_playlist(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CreatePlaylistRequest>,
) -> Result<(StatusCode, Json<Playlist>), StatusCode> {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return Err(StatusCode::UNAUTHORIZED);
    };
    let Some(name) = clean_playlist_name(&request.name) else {
        return Err(StatusCode::BAD_REQUEST);
    };
    let _guard = state.persistence_lock.lock().await;
    let mut states = read_user_states(&state.user_state_path).await;
    let user_state = states.users.entry(user.id).or_default();
    if user_state
        .playlists
        .values()
        .any(|playlist| playlist.name.eq_ignore_ascii_case(&name))
    {
        return Err(StatusCode::CONFLICT);
    }
    let created_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let playlist = Playlist {
        id: uuid::Uuid::new_v4().to_string(),
        name,
        paths: BTreeSet::new(),
        created_at,
        updated_at: created_at,
    };
    user_state
        .playlists
        .insert(playlist.id.clone(), playlist.clone());
    if write_user_states(&state.user_state_path, &states).await != StatusCode::NO_CONTENT {
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    tracing::info!(user = %user.name, playlist = %playlist.name, "Playlist created");
    Ok((StatusCode::CREATED, Json(playlist)))
}

pub(crate) async fn update_playlist(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Json(request): Json<UpdatePlaylistRequest>,
) -> StatusCode {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return StatusCode::UNAUTHORIZED;
    };
    let Some(name) = clean_playlist_name(&request.name) else {
        return StatusCode::BAD_REQUEST;
    };
    let _guard = state.persistence_lock.lock().await;
    let mut states = read_user_states(&state.user_state_path).await;
    let user_state = states.users.entry(user.id).or_default();
    if user_state.playlists.iter().any(|(playlist_id, playlist)| {
        playlist_id != &id && playlist.name.eq_ignore_ascii_case(&name)
    }) {
        return StatusCode::CONFLICT;
    }
    let Some(playlist) = user_state.playlists.get_mut(&id) else {
        return StatusCode::NOT_FOUND;
    };
    playlist.name = name;
    write_user_states(&state.user_state_path, &states).await
}

pub(crate) async fn delete_playlist(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> StatusCode {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return StatusCode::UNAUTHORIZED;
    };
    let _guard = state.persistence_lock.lock().await;
    let mut states = read_user_states(&state.user_state_path).await;
    let user_state = states.users.entry(user.id).or_default();
    if user_state.playlists.remove(&id).is_none() {
        return StatusCode::NOT_FOUND;
    }
    write_user_states(&state.user_state_path, &states).await
}

pub(crate) async fn clean_playlist_filenames(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<(StatusCode, Json<serde_json::Value>), StatusCode> {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return Err(StatusCode::UNAUTHORIZED);
    };
    let _guard = state.persistence_lock.lock().await;
    let libraries = read_libraries(&state).await;
    let mut states = read_user_states(&state.user_state_path).await;
    let playlist_paths = states
        .users
        .get(&user.id)
        .and_then(|user_state| user_state.playlists.get(&id))
        .map(|playlist| playlist.paths.clone())
        .ok_or(StatusCode::NOT_FOUND)?;
    let mut renamed = Vec::new();
    for path in playlist_paths {
        let file_name = Path::new(&path)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        let Some(cleaned_name) = cleaned_ytdlp_file_name(file_name) else {
            continue;
        };
        let Some(library_path) = path.split('/').next() else {
            continue;
        };
        let allowed = user.is_admin
            || libraries.get(library_path).is_some_and(|config| {
                config
                    .members
                    .iter()
                    .any(|member| member.name.eq_ignore_ascii_case(&user.name) && member.can_rename)
            });
        if !allowed {
            continue;
        }
        let destination_path = match Path::new(&path).parent().and_then(|parent| parent.to_str()) {
            Some(parent) => format!("{}/{}", parent.replace('\\', "/"), cleaned_name),
            None => cleaned_name.clone(),
        };
        if destination_path == path {
            continue;
        }
        let source = state.library_root.join(&path);
        let destination = unique_destination_path(&state.library_root.join(&destination_path));
        if !source.is_file() {
            continue;
        }
        if let Some(parent) = destination.parent()
            && tokio::fs::create_dir_all(parent).await.is_err()
        {
            continue;
        }
        if tokio::fs::rename(&source, &destination).await.is_err() {
            continue;
        }
        let final_path = destination
            .strip_prefix(&state.library_root)
            .map(|value| value.to_string_lossy().replace('\\', "/"))
            .unwrap_or(destination_path);
        rewrite_all_media_paths(&mut states, &path, &final_path);
        renamed.push(serde_json::json!({ "from": path, "to": final_path }));
    }
    if renamed.is_empty() {
        return Ok((
            StatusCode::OK,
            Json(serde_json::json!({ "renamed": 0, "items": [] })),
        ));
    }
    let mut ledger = read_storage_ledger(&state.storage_path).await;
    for item in &renamed {
        if let (Some(from), Some(to)) = (
            item.get("from").and_then(Value::as_str),
            item.get("to").and_then(Value::as_str),
        ) {
            rewrite_storage_paths(&mut ledger, from, to);
        }
    }
    let states_status = write_user_states(&state.user_state_path, &states).await;
    let storage_status = write_storage_ledger(&state.storage_path, &ledger).await;
    if states_status != StatusCode::NO_CONTENT || storage_status.is_err() {
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    Ok((
        StatusCode::OK,
        Json(serde_json::json!({
            "renamed": renamed.len(),
            "items": renamed,
        })),
    ))
}

pub(crate) fn rewrite_all_media_paths(states: &mut UserStates, source: &str, destination: &str) {
    for user_state in states.users.values_mut() {
        user_state.favorites = user_state
            .favorites
            .iter()
            .map(|path| rewrite_path_prefix(path, source, destination))
            .collect();
        user_state.playback = user_state
            .playback
            .iter()
            .map(|(path, playback)| {
                (
                    rewrite_path_prefix(path, source, destination),
                    playback.clone(),
                )
            })
            .collect();
        user_state.last_accessed = user_state
            .last_accessed
            .iter()
            .map(|(path, timestamp)| (rewrite_path_prefix(path, source, destination), *timestamp))
            .collect();
        user_state.tags = user_state
            .tags
            .iter()
            .map(|(path, tags)| (rewrite_path_prefix(path, source, destination), tags.clone()))
            .collect();
        for playlist in user_state.playlists.values_mut() {
            playlist.paths = playlist
                .paths
                .iter()
                .map(|path| rewrite_path_prefix(path, source, destination))
                .collect();
        }
    }
}

#[derive(Default, Deserialize)]
pub(crate) struct ArchiveMetadata {
    #[serde(default)]
    pub(crate) tags: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub(crate) aliases: BTreeMap<String, String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct ArchiveRoots {
    pub(crate) source_root: String,
    pub(crate) destination_root: String,
}

impl ArchiveRoots {
    pub(crate) fn valid(&self) -> Option<(&str, &str)> {
        if !is_library_path(&self.source_root) || !safe_relative_path(&self.destination_root)
            || path_is_within(&self.source_root, &self.destination_root)
            || path_is_within(&self.destination_root, &self.source_root) {
            return None;
        }
        Some((&self.source_root, &self.destination_root))
    }
}

#[derive(Clone, Default)]
pub(crate) struct UserStateSources {
    pub(crate) states: Option<Arc<UserStates>>,
    pub(crate) archive: Option<Arc<ArchiveMetadata>>,
    pub(crate) roots: Option<Arc<ArchiveRoots>>,
}

impl UserStateSources {
    pub(crate) fn same_as(&self, other: &Self) -> bool {
        fn same<T>(left: &Option<Arc<T>>, right: &Option<Arc<T>>) -> bool {
            match (left, right) {
                (Some(left), Some(right)) => Arc::ptr_eq(left, right),
                (None, None) => true,
                _ => false,
            }
        }
        same(&self.states, &other.states) && same(&self.archive, &other.archive) && same(&self.roots, &other.roots)
    }
}

pub(crate) async fn read_archive(path: &Path) -> (Option<Arc<ArchiveMetadata>>, Option<Arc<ArchiveRoots>>) {
    let Some(parent) = path.parent() else { return (None, None) };
    // Separate private configuration survives refreshes of the generated archive.
    (
        persistence::read_shared_or_last(&parent.join("instagram-archive.json")).await,
        persistence::read_shared_or_last(&parent.join("instagram-archive-config.json")).await,
    )
}

// Source tags are merged only into the response, preserving users' own tags on disk.
pub(crate) async fn merge_archive_tags(path: &Path, user: &mut UserState) {
    let (Some(archive), Some(roots)) = read_archive(path).await else { return };
    let Some((_, destination_root)) = roots.valid() else { return };
    let prefix = format!("{destination_root}/");
    for (path, values) in &archive.tags {
        if path.starts_with(&prefix) && safe_relative_path(path) {
            if let Some(tags) = normalize_tags(values.clone()) {
                user.tags.entry(path.clone()).or_default().extend(tags);
            }
        }
    }
}

/// Every user's state with moved archive paths applied. The result is reused
/// until one of the files behind it changes.
pub(crate) async fn read_user_states_shared(path: &Path) -> Arc<UserStates> {
    static RESOLVED: std::sync::Mutex<Option<(UserStateSources, Arc<UserStates>)>> = std::sync::Mutex::new(None);
    let states = persistence::read_shared_or_last(path).await;
    let (archive, roots) = read_archive(path).await;
    let sources = UserStateSources { states, archive, roots };
    if let Some((previous, resolved)) = RESOLVED.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).as_ref()
        && previous.same_as(&sources)
    {
        return resolved.clone();
    }
    let resolved = resolve_archive_aliases(&sources);
    *RESOLVED.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((sources, resolved.clone()));
    resolved
}

/// Keeps favorites, playback, playlists and custom tags attached to archived
/// files after their folders were flattened.
pub(crate) fn resolve_archive_aliases(sources: &UserStateSources) -> Arc<UserStates> {
    let states = sources.states.clone().unwrap_or_default();
    let (Some(archive), Some(roots)) = (&sources.archive, &sources.roots) else { return states };
    let Some((source_root, destination_root)) = roots.valid() else { return states };
    // Rewrite only aliases actually referenced, avoiding repeated full-state copies.
    let mut referenced = BTreeSet::new();
    for user in states.users.values() {
        referenced.extend(user.favorites.iter());
        referenced.extend(user.playback.keys());
        referenced.extend(user.last_accessed.keys());
        referenced.extend(user.tags.keys());
        for playlist in user.playlists.values() {
            referenced.extend(playlist.paths.iter());
        }
    }
    let aliases = archive.aliases.iter().rev().filter(|(source, destination)| {
        referenced.contains(source)
            && path_is_within(source, source_root)
            && path_is_within(destination, destination_root)
            && safe_relative_path(source) && safe_relative_path(destination)
    }).collect::<Vec<_>>();
    if aliases.is_empty() {
        return states;
    }
    let mut rewritten = (*states).clone();
    for (source, destination) in aliases {
        rewrite_all_media_paths(&mut rewritten, source, destination);
    }
    Arc::new(rewritten)
}

/// An owned copy to edit and write back; readers use `read_user_states_shared`.
pub(crate) async fn read_user_states(path: &Path) -> UserStates {
    Arc::unwrap_or_clone(read_user_states_shared(path).await)
}

pub(crate) async fn write_user_states(path: &Path, states: &UserStates) -> StatusCode {
    match write_persisted_json(path, states).await {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(status) => status,
    }
}
