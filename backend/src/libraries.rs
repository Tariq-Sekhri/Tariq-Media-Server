//! Libraries, their members, external locations and folders.
use super::*;

pub(crate) async fn libraries(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<BTreeMap<String, LibraryConfig>>, StatusCode> {
    let user = authenticated_user(&state, &headers)
        .await
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let mut libraries = read_libraries(&state).await;
    // Older versions could persist the internal data directory as a library.
    // Do not expose it or make it a deletion target.
    libraries.retain(|path, _| is_library_path(path));
    for library in libraries.values_mut() {
        if !matches!(
            library.content_type.as_str(),
            "mixed" | "movies_tv" | "music" | "files"
        ) {
            library.content_type = "mixed".to_owned();
        }
    }
    if let Ok(mut entries) = tokio::fs::read_dir(&state.library_root).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.file_name().to_string_lossy().into_owned();
            if is_library_path(&path)
                && entry
                    .file_type()
                    .await
                    .ok()
                    .is_some_and(|kind| kind.is_dir() && !kind.is_symlink())
            {
                libraries.entry(path).or_insert_with(|| LibraryConfig {
                    content_type: "mixed".to_owned(),
                    members: default_library_members(),
                    title_folders: BTreeSet::new(),
                    trickplay_enabled: false,
                    folder_structure_static: false,
                    source_path: None,
                    folder_mounts: Vec::new(),
                });
            }
        }
    }
    // Absolute server paths are administrative data. The normal library
    // contract only needs the logical top-level name.
    for library in libraries.values_mut() {
        library.source_path = None;
    }
    // Library managers configure every library and its members. Everyone else
    // sees only the libraries they can view, and only their own permissions.
    if !has_admin_capability(&user, |permissions| permissions.manage_libraries) {
        let visible: BTreeSet<String> = libraries
            .keys()
            .filter(|name| can_view_library(&user, &libraries, name))
            .cloned()
            .collect();
        libraries.retain(|name, _| visible.contains(name));
        for library in libraries.values_mut() {
            library
                .members
                .retain(|member| member.name.eq_ignore_ascii_case(&user.name));
        }
    }
    Ok(Json(libraries))
}

/// Whether `user` may see the library named `name`. Admins see every library.
pub(crate) fn can_view_library(
    user: &StoredUser,
    libraries: &BTreeMap<String, LibraryConfig>,
    name: &str,
) -> bool {
    user.is_admin
        || libraries.get(name).is_some_and(|library| {
            library
                .members
                .iter()
                .any(|member| member.can_view && member.name.eq_ignore_ascii_case(&user.name))
        })
}

/// Whether `user` may see a library-relative path. A path belongs to the
/// library named by its first segment; anything outside a library is
/// visible to admins only.
pub(crate) fn can_view_library_path(
    user: &StoredUser,
    libraries: &BTreeMap<String, LibraryConfig>,
    path: &str,
) -> bool {
    let root = path
        .trim_start_matches(['/', '\\'])
        .split(['/', '\\'])
        .next()
        .unwrap_or("");
    user.is_admin || (!root.is_empty() && can_view_library(user, libraries, root))
}

/// Drops every path-keyed record of a library the user can no longer view,
/// so revoked access does not keep surfacing titles through saved state.
pub(crate) fn retain_visible_user_state(
    user: &StoredUser,
    libraries: &BTreeMap<String, LibraryConfig>,
    user_state: &mut UserState,
) {
    if user.is_admin {
        return;
    }
    let visible = |path: &str| can_view_library_path(user, libraries, path);
    user_state.favorites.retain(|path| visible(path));
    user_state.playback.retain(|path, _| visible(path));
    user_state.last_accessed.retain(|path, _| visible(path));
    user_state.tags.retain(|path, _| visible(path));
    user_state.caption_selections.retain(|key, _| {
        let Some(path) = key.strip_prefix("series:").or_else(|| key.strip_prefix("folder:")) else {
            return visible(key);
        };
        // Caption keys include a scope prefix and a lowercased path. Resolve
        // the original library name before applying its viewing permissions.
        let root = path.split(['/', '\\']).next().unwrap_or("");
        libraries.keys().any(|name| {
            name.to_lowercase() == root && can_view_library(user, libraries, name)
        })
    });
    for playlist in user_state.playlists.values_mut() {
        playlist.paths.retain(|path| visible(path));
    }
}

pub(crate) async fn admin_library_locations(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<LibraryLocationsResponse>, StatusCode> {
    if !authenticated_user(&state, &headers)
        .await
        .is_some_and(|user| has_admin_capability(&user, |permissions| permissions.manage_libraries))
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let libraries = read_libraries(&state).await;
    let locations = libraries
        .into_iter()
        .flat_map(|(name, config)| {
            let library_name = name.clone();
            let mount_path = state.library_root.join(&library_name);
            let source = config
                .source_path
                .as_deref()
                .map(PathBuf::from)
                .unwrap_or_else(|| mount_path.clone());
            let mut entries = vec![LibraryLocationEntry {
                name,
                path: display_absolute_path(&source),
                external: config.source_path.is_some(),
                available: source.is_dir() && mount_path.is_dir(),
                parent_library: None,
                folder_path: None,
            }];
            entries.extend(config.folder_mounts.into_iter().map(|mount| {
                let mount_path = state.library_root.join(&library_name).join(&mount.path);
                LibraryLocationEntry {
                    name: mount
                        .path
                        .rsplit('/')
                        .next()
                        .unwrap_or(&mount.path)
                        .to_owned(),
                    path: mount.source_path.clone(),
                    external: true,
                    available: Path::new(&mount.source_path).is_dir() && mount_path.is_dir(),
                    parent_library: Some(library_name.clone()),
                    folder_path: Some(mount.path),
                }
            }));
            entries
        })
        .collect();
    Ok(Json(LibraryLocationsResponse {
        main_root: display_absolute_path(&state.library_root),
        main_root_available: state.library_root.is_dir(),
        locations,
    }))
}

pub(crate) fn browser_is_localhost(headers: &HeaderMap) -> bool {
    let origin = headers
        .get("origin")
        .or_else(|| headers.get("referer"))
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if origin.is_empty() {
        return false;
    }
    let Ok(url) = reqwest::Url::parse(origin) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "[::1]"
}

pub(crate) async fn pick_library_location_folder(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<PickFolderResponse>, (StatusCode, String)> {
    if !authenticated_user(&state, &headers)
        .await
        .is_some_and(|user| has_admin_capability(&user, |permissions| permissions.manage_libraries))
    {
        return Err((
            StatusCode::FORBIDDEN,
            "Library management permission is required.".to_owned(),
        ));
    }
    if !browser_is_localhost(&headers) {
        return Err((
            StatusCode::FORBIDDEN,
            "The native folder picker is only available on this machine.".to_owned(),
        ));
    }
    #[cfg(windows)]
    {
        let picked = tokio::task::spawn_blocking(pick_library_folder_on_windows)
            .await
            .map_err(|_| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "TMS could not open the folder picker.".to_owned(),
                )
            })?;
        let path = picked.map(|selected| {
            let canonical = std::fs::canonicalize(&selected).unwrap_or(selected);
            display_absolute_path(&canonical)
        });
        return Ok(Json(PickFolderResponse { path }));
    }
    #[cfg(not(windows))]
    {
        Err((
            StatusCode::NOT_IMPLEMENTED,
            "The native folder picker is only available on Windows.".to_owned(),
        ))
    }
}

pub(crate) async fn browse_library_locations(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<BrowseLibraryLocationsQuery>,
) -> Result<Json<FolderBrowserResponse>, (StatusCode, String)> {
    if !authenticated_user(&state, &headers)
        .await
        .is_some_and(|user| has_admin_capability(&user, |permissions| permissions.manage_libraries))
    {
        return Err((
            StatusCode::FORBIDDEN,
            "Library management permission is required.".to_owned(),
        ));
    }
    let requested = query
        .path
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if requested.is_none() {
        return Ok(Json(FolderBrowserResponse {
            current_path: None,
            parent_path: None,
            folders: available_filesystem_roots(),
        }));
    }
    let path = PathBuf::from(requested.unwrap());
    if !path.is_absolute() {
        return Err((
            StatusCode::BAD_REQUEST,
            "Choose an absolute server folder path.".to_owned(),
        ));
    }
    if !path.is_dir() {
        return Err((
            StatusCode::NOT_FOUND,
            "That folder or drive is not currently available.".to_owned(),
        ));
    }
    let canonical = std::fs::canonicalize(&path).map_err(|_| {
        (
            StatusCode::FORBIDDEN,
            "TMS cannot access that folder.".to_owned(),
        )
    })?;
    let mut folders = std::fs::read_dir(&canonical)
        .map_err(|_| {
            (
                StatusCode::FORBIDDEN,
                "TMS cannot list that folder.".to_owned(),
            )
        })?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            entry.metadata().ok()?.is_dir().then(|| FolderBrowserEntry {
                name: entry.file_name().to_string_lossy().into_owned(),
                path: display_absolute_path(&entry.path()),
            })
        })
        .collect::<Vec<_>>();
    folders.sort_by(|left, right| left.name.to_lowercase().cmp(&right.name.to_lowercase()));
    Ok(Json(FolderBrowserResponse {
        current_path: Some(display_absolute_path(&canonical)),
        parent_path: canonical.parent().map(display_absolute_path),
        folders,
    }))
}

pub(crate) async fn create_library_location(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CreateLibraryLocationRequest>,
) -> Result<(StatusCode, Json<LibraryLocationEntry>), (StatusCode, String)> {
    const VALID_TYPES: [&str; 4] = ["mixed", "movies_tv", "music", "files"];
    let Some(user) = authenticated_user(&state, &headers).await else {
        return Err((
            StatusCode::UNAUTHORIZED,
            "Sign in to add a library location.".to_owned(),
        ));
    };
    let name = request.name.trim();
    if !has_admin_capability(&user, |permissions| permissions.manage_libraries) {
        return Err((
            StatusCode::FORBIDDEN,
            "Library management permission is required.".to_owned(),
        ));
    }
    let destination_library = request
        .destination_library
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if !is_library_path(name)
        || (destination_library.is_none() && !VALID_TYPES.contains(&request.content_type.as_str()))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "Choose a valid folder name and, when creating a library, a valid type.".to_owned(),
        ));
    }
    let requested_source = PathBuf::from(request.path.trim());
    if !requested_source.is_absolute() || !requested_source.is_dir() {
        return Err((
            StatusCode::NOT_FOUND,
            "The selected folder is not currently available.".to_owned(),
        ));
    }
    let source = std::fs::canonicalize(&requested_source).map_err(|_| {
        (
            StatusCode::FORBIDDEN,
            "TMS cannot access the selected folder.".to_owned(),
        )
    })?;
    if source.parent().is_none() {
        return Err((
            StatusCode::BAD_REQUEST,
            "Choose a folder inside the drive, not the entire drive.".to_owned(),
        ));
    }
    // Opening the directory catches common ACL and disconnected-drive failures
    // before a persistent mount is created.
    std::fs::read_dir(&source).map_err(|_| {
        (
            StatusCode::FORBIDDEN,
            "TMS cannot read the selected folder.".to_owned(),
        )
    })?;
    let main_root =
        std::fs::canonicalize(&state.library_root).unwrap_or_else(|_| state.library_root.clone());
    if paths_overlap(&source, &main_root) {
        return Err((
            StatusCode::CONFLICT,
            "Choose a folder outside the main TMS folder.".to_owned(),
        ));
    }

    let _guard = state.persistence_lock.lock().await;
    let mut libraries = read_libraries(&state).await;
    if let Some(destination_library) = destination_library {
        let Some(destination_config) = libraries.get(destination_library) else {
            return Err((
                StatusCode::NOT_FOUND,
                "Choose an existing destination library.".to_owned(),
            ));
        };
        let destination_folder = request
            .destination_folder
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .replace('\\', "/")
            .trim_matches('/')
            .to_owned();
        if !destination_folder.is_empty() && !safe_relative_path(&destination_folder) {
            return Err((
                StatusCode::BAD_REQUEST,
                "Choose a folder inside the selected library.".to_owned(),
            ));
        }
        let mount_relative = if destination_folder.is_empty() {
            name.to_owned()
        } else {
            format!("{destination_folder}/{name}")
        };
        let destination_root = state.library_root.join(destination_library);
        let mount_path = destination_root.join(&mount_relative);
        if !destination_root.is_dir() {
            return Err((
                StatusCode::NOT_FOUND,
                "The selected destination library is not currently available.".to_owned(),
            ));
        }
        if !mount_path.parent().is_some_and(Path::is_dir) {
            return Err((
                StatusCode::NOT_FOUND,
                "Choose an existing folder inside the selected library.".to_owned(),
            ));
        }
        if mount_path.exists()
            || destination_config
                .folder_mounts
                .iter()
                .any(|mount| mount.path.eq_ignore_ascii_case(&mount_relative))
        {
            return Err((
                StatusCode::CONFLICT,
                "A folder or shortcut already exists at that location.".to_owned(),
            ));
        }
        for (existing_name, config) in &libraries {
            let sources = config
                .source_path
                .iter()
                .chain(config.folder_mounts.iter().map(|mount| &mount.source_path));
            for existing_source in sources {
                let comparable = std::fs::canonicalize(existing_source)
                    .unwrap_or_else(|_| PathBuf::from(existing_source));
                if paths_overlap(&source, &comparable) {
                    return Err((
                        StatusCode::CONFLICT,
                        format!(
                            "That folder overlaps the existing {existing_name} library location."
                        ),
                    ));
                }
            }
        }
        create_directory_mount(&source, &mount_path).map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("TMS could not attach that folder: {error}"),
            )
        })?;
        let source_path = display_absolute_path(&source);
        let config = libraries
            .get_mut(destination_library)
            .expect("destination library was checked above");
        config.folder_mounts.push(LibraryFolderMount {
            path: mount_relative.clone(),
            source_path: source_path.clone(),
        });
        let status = write_libraries(&state.libraries_path, &libraries).await;
        if status != StatusCode::NO_CONTENT {
            let _ = remove_directory_mount(&mount_path);
            return Err((status, "TMS could not save the folder shortcut.".to_owned()));
        }
        tracing::info!(user = %user.name, library = %destination_library, folder = %mount_relative, source = %source_path, "External folder shortcut attached inside library");
        // Library listings are cached; show this change on the next load.
        invalidate_library_cache(&state).await;
        return Ok((
            StatusCode::CREATED,
            Json(LibraryLocationEntry {
                name: name.to_owned(),
                path: source_path,
                external: true,
                available: true,
                parent_library: Some(destination_library.to_owned()),
                folder_path: Some(mount_relative),
            }),
        ));
    }
    if libraries
        .keys()
        .any(|existing| existing.eq_ignore_ascii_case(name))
        || state.library_root.join(name).exists()
    {
        return Err((
            StatusCode::CONFLICT,
            "A library with that name already exists.".to_owned(),
        ));
    }
    for (existing_name, config) in &libraries {
        let sources = config
            .source_path
            .iter()
            .chain(config.folder_mounts.iter().map(|mount| &mount.source_path));
        for existing_source in sources {
            let comparable = std::fs::canonicalize(existing_source)
                .unwrap_or_else(|_| PathBuf::from(existing_source));
            if paths_overlap(&source, &comparable) {
                return Err((
                    StatusCode::CONFLICT,
                    format!(
                        "That folder overlaps the existing {existing_name} library. Parent and child folders cannot both be attached."
                    ),
                ));
            }
        }
    }

    let mount_path = state.library_root.join(name);
    create_directory_mount(&source, &mount_path).map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("TMS could not attach that folder: {error}"),
        )
    })?;
    let source_path = display_absolute_path(&source);
    libraries.insert(
        name.to_owned(),
        LibraryConfig {
            content_type: request.content_type,
            members: vec![LibraryMember {
                name: user.name.clone(),
                can_view: true,
                can_delete: true,
                can_move: true,
                can_create_folders: true,
                can_upload: true,
                can_download: true,
                can_rename: true,
            }],
            title_folders: BTreeSet::new(),
            trickplay_enabled: false,
            folder_structure_static: false,
            source_path: Some(source_path.clone()),
            folder_mounts: Vec::new(),
        },
    );
    let status = write_libraries(&state.libraries_path, &libraries).await;
    if status != StatusCode::NO_CONTENT {
        let _ = remove_directory_mount(&mount_path);
        return Err((
            status,
            "TMS could not save the new library location.".to_owned(),
        ));
    }
    tracing::info!(user = %user.name, library = name, source = %source_path, "External library location attached");
    // Library listings are cached; show this change on the next load.
    invalidate_library_cache(&state).await;
    Ok((
        StatusCode::CREATED,
        Json(LibraryLocationEntry {
            name: name.to_owned(),
            path: source_path,
            external: true,
            available: true,
            parent_library: None,
            folder_path: None,
        }),
    ))
}

pub(crate) async fn remove_library_folder_mount(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<RemoveLibraryFolderMountRequest>,
) -> Result<StatusCode, (StatusCode, String)> {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return Err((
            StatusCode::UNAUTHORIZED,
            "Sign in to remove a folder shortcut.".to_owned(),
        ));
    };
    if !has_admin_capability(&user, |permissions| permissions.manage_libraries) {
        return Err((
            StatusCode::FORBIDDEN,
            "Library management permission is required.".to_owned(),
        ));
    }
    let library = request.library.trim();
    let folder_path = request.folder_path.trim().replace('\\', "/");
    if !is_library_path(library) || !safe_relative_path(&folder_path) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Choose a valid library folder shortcut.".to_owned(),
        ));
    }
    let _guard = state.persistence_lock.lock().await;
    let mut libraries = read_libraries(&state).await;
    let Some(config) = libraries.get_mut(library) else {
        return Err((
            StatusCode::NOT_FOUND,
            "The destination library no longer exists.".to_owned(),
        ));
    };
    let Some(index) = config
        .folder_mounts
        .iter()
        .position(|mount| mount.path.eq_ignore_ascii_case(&folder_path))
    else {
        return Err((
            StatusCode::NOT_FOUND,
            "That folder shortcut no longer exists.".to_owned(),
        ));
    };
    let mount_path = state.library_root.join(library).join(&folder_path);
    if let Err(error) = remove_directory_mount(&mount_path) {
        return Err((
            StatusCode::CONFLICT,
            format!("TMS could not remove that folder shortcut: {error}"),
        ));
    }
    let mount = config.folder_mounts.remove(index);
    let status = write_libraries(&state.libraries_path, &libraries).await;
    if status != StatusCode::NO_CONTENT {
        if let Err(error) = create_directory_mount(Path::new(&mount.source_path), &mount_path) {
            tracing::error!(library, folder = %folder_path, %error, "Could not restore folder shortcut after saving failed");
        }
        return Err((
            status,
            "TMS could not save the removed folder shortcut.".to_owned(),
        ));
    }
    tracing::info!(user = %user.name, library, folder = %folder_path, "External folder shortcut removed; source folder was preserved");
    // Library listings are cached; show this change on the next load.
    invalidate_library_cache(&state).await;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn update_library(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(update): Json<LibraryUpdate>,
) -> impl IntoResponse {
    if !authenticated_user(&state, &headers)
        .await
        .is_some_and(|user| has_admin_capability(&user, |permissions| permissions.manage_libraries))
    {
        return StatusCode::FORBIDDEN;
    }
    const VALID_TYPES: [&str; 4] = ["mixed", "movies_tv", "music", "files"];
    if !is_library_path(&update.path)
        || !VALID_TYPES.contains(&update.content_type.as_str())
        || update.members.iter().any(|member| {
            member.name.trim().is_empty()
                || (!member.can_view
                    && (member.can_delete
                        || member.can_move
                        || member.can_create_folders
                        || member.can_upload
                        || member.can_download
                        || member.can_rename))
        })
    {
        return StatusCode::BAD_REQUEST;
    }
    let _guard = state.persistence_lock.lock().await;
    let mut libraries = read_libraries(&state).await;
    let library_path = update.path.clone();
    let title_folders = libraries
        .get(&update.path)
        .map(|library| library.title_folders.clone())
        .unwrap_or_default();
    let source_path = libraries
        .get(&update.path)
        .and_then(|library| library.source_path.clone());
    let folder_mounts = libraries
        .get(&update.path)
        .map(|library| library.folder_mounts.clone())
        .unwrap_or_default();
    libraries.insert(
        update.path,
        LibraryConfig {
            content_type: update.content_type,
            members: update.members,
            title_folders,
            trickplay_enabled: update.trickplay_enabled,
            folder_structure_static: update.folder_structure_static,
            source_path,
            folder_mounts,
        },
    );
    let status = write_libraries(&state.libraries_path, &libraries).await;
    drop(_guard);
    if status == StatusCode::NO_CONTENT {
        // Membership and content type shape the cached library listing.
        invalidate_library_cache(&state).await;
    }
    if status == StatusCode::NO_CONTENT && update.trickplay_enabled {
        schedule_library_preload(state, library_path, TrickplayRun::Automatic, None);
    }
    status
}

pub(crate) async fn run_trickplay_library(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(library): AxumPath<String>,
) -> StatusCode {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return StatusCode::FORBIDDEN;
    };
    if !has_admin_capability(&user, |permissions| permissions.manage_libraries) {
        return StatusCode::FORBIDDEN;
    }
    if !is_library_path(&library)
        || !read_libraries(&state)
            .await
            .get(&library)
            .is_some_and(|config| config.trickplay_enabled)
    {
        return StatusCode::BAD_REQUEST;
    }
    schedule_library_preload(state, library, TrickplayRun::Manual, Some(user.name));
    StatusCode::ACCEPTED
}

pub(crate) async fn create_library(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CreateLibraryRequest>,
) -> StatusCode {
    const VALID_TYPES: [&str; 4] = ["mixed", "movies_tv", "music", "files"];
    let Some(user) = authenticated_user(&state, &headers).await else {
        return StatusCode::UNAUTHORIZED;
    };
    let name = request.name.trim();
    if !has_admin_capability(&user, |permissions| permissions.manage_libraries)
        || !is_library_path(name)
        || !VALID_TYPES.contains(&request.content_type.as_str())
    {
        return StatusCode::FORBIDDEN;
    }
    let _guard = state.persistence_lock.lock().await;
    let library_path = state.library_root.join(name);
    if library_path.exists() {
        return StatusCode::CONFLICT;
    }
    if tokio::fs::create_dir(&library_path).await.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR;
    }
    let mut libraries = read_libraries(&state).await;
    libraries.insert(
        name.to_owned(),
        LibraryConfig {
            content_type: request.content_type,
            members: vec![LibraryMember {
                name: user.name.clone(),
                can_view: true,
                can_delete: true,
                can_move: true,
                can_create_folders: true,
                can_upload: true,
                can_download: true,
                can_rename: true,
            }],
            trickplay_enabled: false,
            title_folders: BTreeSet::new(),
            folder_structure_static: false,
            source_path: None,
            folder_mounts: Vec::new(),
        },
    );
    let status = write_libraries(&state.libraries_path, &libraries).await;
    if status != StatusCode::NO_CONTENT {
        let _ = tokio::fs::remove_dir(&library_path).await;
        return status;
    }
    tracing::info!(user = %user.name, library = name, "Library created");
    // Library listings are cached; show this change on the next load.
    invalidate_library_cache(&state).await;
    drop(_guard);
    schedule_browser_media_library(state, name.to_owned());
    StatusCode::CREATED
}

pub(crate) async fn delete_library(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(name): AxumPath<String>,
) -> StatusCode {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return StatusCode::UNAUTHORIZED;
    };
    if !has_admin_capability(&user, |permissions| permissions.manage_libraries)
        || !is_library_path(&name)
    {
        return StatusCode::FORBIDDEN;
    }
    let _guard = state.persistence_lock.lock().await;
    let target = state.library_root.join(&name);
    if target.parent() != Some(state.library_root.as_path()) {
        return StatusCode::NOT_FOUND;
    }
    let mut libraries = read_libraries(&state).await;
    let Some(config) = libraries.get(&name).cloned() else {
        return StatusCode::NOT_FOUND;
    };
    if config.source_path.is_some() {
        libraries.remove(&name);
        let status = write_libraries(&state.libraries_path, &libraries).await;
        if status != StatusCode::NO_CONTENT {
            return status;
        }
        if let Err(error) = remove_directory_mount(&target) {
            libraries.insert(name.clone(), config);
            let _ = write_libraries(&state.libraries_path, &libraries).await;
            tracing::error!(user = %user.name, library = %name, %error, "Could not detach external library location");
            return StatusCode::INTERNAL_SERVER_ERROR;
        }
        clear_delete_requests_for_path(&state, &name).await;
        tracing::info!(user = %user.name, library = %name, "External library location detached; source folder was preserved");
        // Library listings are cached; show this change on the next load.
        invalidate_library_cache(&state).await;
        return StatusCode::NO_CONTENT;
    }
    if !target.is_dir() {
        return StatusCode::NOT_FOUND;
    }
    if config.folder_structure_static {
        tracing::warn!(user = %user.name, library = %name, "Library deletion rejected: folder structure is static");
        return StatusCode::FORBIDDEN;
    }
    let Some(entry) = move_to_trash(&state, &target, &name, "folder", user.id, Some(config)).await
    else {
        return StatusCode::INTERNAL_SERVER_ERROR;
    };
    libraries.remove(&name);
    let status = write_libraries(&state.libraries_path, &libraries).await;
    if status != StatusCode::NO_CONTENT {
        let _ = rename_with_retry(trash_storage_path(&state, &entry).as_path(), &target).await;
        return status;
    }
    let mut ledger = read_storage_ledger(&state.storage_path).await;
    mark_storage_trashed(&mut ledger, &name, &entry.id);
    if write_storage_ledger(&state.storage_path, &ledger)
        .await
        .is_err()
    {
        return StatusCode::INTERNAL_SERVER_ERROR;
    }
    clear_delete_requests_for_path(&state, &name).await;
    tracing::info!(user = %user.name, library = %name, "Library moved to trash with all contents");
    // Library listings are cached; show this change on the next load.
    invalidate_library_cache(&state).await;
    StatusCode::NO_CONTENT
}

pub(crate) async fn update_title_folder(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(update): Json<TitleFolderUpdate>,
) -> impl IntoResponse {
    if !authenticated_user(&state, &headers)
        .await
        .is_some_and(|user| has_admin_capability(&user, |permissions| permissions.manage_libraries))
    {
        return StatusCode::FORBIDDEN;
    }
    let Some((library_path, relative_folder)) = update.path.split_once('/') else {
        return StatusCode::BAD_REQUEST;
    };
    if !is_library_path(library_path) || relative_folder.trim().is_empty() {
        return StatusCode::BAD_REQUEST;
    }
    let _guard = state.persistence_lock.lock().await;
    let mut libraries = read_libraries(&state).await;
    let Some(library) = libraries.get_mut(library_path) else {
        return StatusCode::NOT_FOUND;
    };
    if library.content_type != "movies_tv" {
        return StatusCode::BAD_REQUEST;
    }
    if update.title_folder {
        library.title_folders.insert(relative_folder.to_owned());
    } else {
        library.title_folders.remove(relative_folder);
    }
    write_libraries(&state.libraries_path, &libraries).await
}

pub(crate) async fn invalidate_library_cache(state: &AppState) {
    let mut cache = state.library_cache.write().await;
    state
        .library_cache_generation
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    cache.clear();
    drop(cache);
    state.preview_discovery.changed();
}

pub(crate) async fn create_folder(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CreateFolderRequest>,
) -> StatusCode {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return StatusCode::UNAUTHORIZED;
    };
    let parent = request.parent_path.trim().replace('\\', "/");
    let name = request.name.trim();
    let Some(library_path) = parent.split('/').next().filter(|path| !path.is_empty()) else {
        return StatusCode::BAD_REQUEST;
    };
    if !is_library_path(library_path)
        || !safe_relative_path(&parent)
        || name.is_empty()
        || name.contains(['/', '\\'])
        || matches!(name, "." | "..")
    {
        return StatusCode::BAD_REQUEST;
    }
    let libraries = read_libraries(&state).await;
    let allowed = user.is_admin
        || libraries.get(library_path).is_some_and(|library| {
            library.members.iter().any(|member| {
                member.name.eq_ignore_ascii_case(&user.name) && member.can_create_folders
            })
        });
    if !allowed
        || libraries
            .get(library_path)
            .is_some_and(|library| library.folder_structure_static)
    {
        return StatusCode::FORBIDDEN;
    }
    let folder_path = state.library_root.join(&parent).join(name);
    match tokio::fs::create_dir(folder_path).await {
        Ok(()) => {
            invalidate_library_cache(&state).await;
            tracing::info!(event = "folder_created", user = %user.name, parent_path = %parent, folder_name = %name, "Folder created");
            StatusCode::CREATED
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => StatusCode::CONFLICT,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

pub(crate) async fn read_libraries(state: &AppState) -> BTreeMap<String, LibraryConfig> {
    let mut libraries = if let Some(libraries) =
        read_persisted_json::<BTreeMap<String, LibraryConfig>>(&state.libraries_path).await
    {
        libraries
    } else {
        tokio::fs::read(&state.legacy_folder_types_path)
            .await
            .ok()
            .and_then(|bytes| serde_json::from_slice::<BTreeMap<String, String>>(&bytes).ok())
            .unwrap_or_default()
            .into_iter()
            .filter(|(path, content_type)| is_library_path(path) && content_type == "movies_tv")
            .map(|(path, content_type)| (path, default_library_config(content_type)))
            .collect()
    };
    libraries.retain(|name, _| is_library_path(name));
    if let Ok(mut entries) = tokio::fs::read_dir(&state.library_root).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_library_path(&name)
                && entry
                    .file_type()
                    .await
                    .is_ok_and(|file_type| file_type.is_dir() && !file_type.is_symlink())
            {
                libraries
                    .entry(name)
                    .or_insert_with(|| default_library_config("mixed".to_owned()));
            }
        }
    }
    libraries
}

pub(crate) async fn ensure_external_library_mounts(state: &AppState) {
    for (name, config) in read_libraries(state).await {
        if let Some(source_path) = config.source_path {
            let source = PathBuf::from(&source_path);
            let mount_path = state.library_root.join(&name);
            if std::fs::symlink_metadata(&mount_path).is_err() {
                if !source.is_dir() {
                    tracing::warn!(library = %name, source = %source_path, "External library source is offline; its mount will be restored when it is added again or TMS restarts with the source available");
                } else if let Err(error) = create_directory_mount(&source, &mount_path) {
                    tracing::error!(library = %name, source = %source_path, %error, "Could not restore external library mount");
                } else {
                    tracing::info!(library = %name, source = %source_path, "External library mount restored");
                }
            }
        }
        for mount in config.folder_mounts {
            let source = PathBuf::from(&mount.source_path);
            let mount_path = state.library_root.join(&name).join(&mount.path);
            if std::fs::symlink_metadata(&mount_path).is_ok() {
                continue;
            }
            if !source.is_dir() || !mount_path.parent().is_some_and(Path::is_dir) {
                tracing::warn!(library = %name, folder = %mount.path, source = %mount.source_path, "External folder shortcut is unavailable and could not be restored");
            } else if let Err(error) = create_directory_mount(&source, &mount_path) {
                tracing::error!(library = %name, folder = %mount.path, source = %mount.source_path, %error, "Could not restore external folder shortcut");
            } else {
                tracing::info!(library = %name, folder = %mount.path, source = %mount.source_path, "External folder shortcut restored");
            }
        }
    }
}

pub(crate) fn default_library_config(content_type: String) -> LibraryConfig {
    LibraryConfig {
        content_type,
        members: default_library_members(),
        title_folders: BTreeSet::new(),
        trickplay_enabled: false,
        folder_structure_static: false,
        source_path: None,
        folder_mounts: Vec::new(),
    }
}

pub(crate) fn default_library_members() -> Vec<LibraryMember> {
    vec![LibraryMember {
        name: "Tariq".to_owned(),
        can_view: true,
        can_delete: true,
        can_move: true,
        can_create_folders: true,
        can_upload: true,
        can_download: true,
        can_rename: true,
    }]
}

pub(crate) async fn write_libraries(path: &Path, libraries: &BTreeMap<String, LibraryConfig>) -> StatusCode {
    match write_persisted_json(path, libraries).await {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(status) => status,
    }
}
