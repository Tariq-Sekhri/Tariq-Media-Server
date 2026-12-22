//! Scans, sorts and pages library listings.
use super::*;

pub(crate) const LIBRARY_BATCH_LIMIT: usize = 100;

pub(crate) const LIBRARY_VISUAL_BATCH_LIMIT: usize = 15;

pub(crate) fn is_library_visual_entry(entry: &LibraryEntry) -> bool {
    entry.kind != "folder" && matches!(library_media_type(entry), "image" | "video")
}

pub(crate) fn paginate_library_folder_page(
    entries: &[LibraryEntry],
    offset: usize,
    load_all: bool,
) -> (Vec<LibraryEntry>, usize, bool) {
    if load_all {
        let consumed = entries.len().saturating_sub(offset);
        return (
            entries.get(offset..).unwrap_or(&[]).to_vec(),
            consumed,
            false,
        );
    }

    let mut page = Vec::new();
    let mut visuals = 0usize;
    let mut index = offset;

    while index < entries.len() {
        if page.len() >= LIBRARY_BATCH_LIMIT {
            break;
        }
        let entry = &entries[index];
        let is_visual = is_library_visual_entry(entry);

        if is_visual {
            visuals += 1;
        }

        page.push(entry.clone());
        index += 1;
        if visuals >= LIBRARY_VISUAL_BATCH_LIMIT {
            break;
        }
    }

    let consumed = index.saturating_sub(offset);
    let has_more = index < entries.len();
    (page, consumed, has_more)
}

pub(crate) async fn populate_library_thumbnail_metadata(state: &AppState, entries: &mut [LibraryEntry]) {
    for entry in entries
        .iter_mut()
        .filter(|entry| is_library_visual_entry(entry))
    {
        let Ok(input) = safe_library_path(&state.library_root, &entry.path) else {
            continue;
        };
        let Ok(metadata) = tokio::fs::metadata(&input).await else {
            continue;
        };
        let key = grid_thumb_key(&entry.path, &metadata);
        let thumbnail_path = state.grid_thumbs_dir.join(format!("{key}.jpg"));
        if !thumbnail_path.is_file() {
            continue;
        }
        entry.thumbnail_aspect_ratio = tokio::task::spawn_blocking(move || {
            let (width, height) = image::image_dimensions(thumbnail_path).ok()?;
            (height > 0).then(|| width as f64 / height as f64)
        })
        .await
        .ok()
        .flatten();
    }
}

pub(crate) async fn cached_library_scan(
    state: &AppState,
    key: Option<String>,
    libraries: BTreeMap<String, LibraryConfig>,
) -> Result<Vec<LibraryEntry>, StatusCode> {
    if let Some(entries) = state.library_cache.read().await.get(&key).cloned() {
        return Ok(entries);
    }
    let scan_lock = {
        let mut locks = state.library_scan_locks.lock().await;
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(&key).and_then(std::sync::Weak::upgrade) {
            lock
        } else {
            let lock = Arc::new(tokio::sync::Mutex::new(()));
            locks.insert(key.clone(), Arc::downgrade(&lock));
            lock
        }
    };
    let _scan = scan_lock.lock().await;
    if let Some(entries) = state.library_cache.read().await.get(&key).cloned() {
        return Ok(entries);
    }
    let generation = state
        .library_cache_generation
        .load(std::sync::atomic::Ordering::SeqCst);
    let root = state.library_root.clone();
    let folder = key.clone();
    let entries = tokio::task::spawn_blocking(move || {
        if let Some(folder) = folder {
            let path = safe_library_path(&root, &folder)?;
            if !path.is_dir() {
                return Err(StatusCode::NOT_FOUND);
            }
            Ok(scan_folder(&root, &path, &libraries))
        } else {
            Ok(scan_library(&root, &libraries))
        }
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)??;
    let mut cache = state.library_cache.write().await;
    if generation
        == state
            .library_cache_generation
            .load(std::sync::atomic::Ordering::SeqCst)
    {
        cache.insert(key, entries.clone());
    }
    Ok(entries)
}

pub(crate) const LIBRARY_SUBTREE_MAX_DEPTH: usize = 32;

/// Placeholder folder rows for `under` and its ancestors. Catalog annotation
/// needs the enclosing title folder to classify episodes; the response drops
/// these rows again.
pub(crate) fn library_subtree_ancestors(under: &str) -> Vec<LibraryEntry> {
    let parts = under.split('/').collect::<Vec<_>>();
    (1..=parts.len())
        .map(|depth| LibraryEntry {
            path: parts[..depth].join("/"),
            device_path: None,
            name: parts[depth - 1].to_owned(),
            kind: "folder",
            preview_path: None,
            preview_kind: None,
            item_count: None,
            catalog_kind: None,
            catalog_title_path: None,
            size: 0,
            created_at: 0,
            duration: None,
            thumbnail_aspect_ratio: None,
            modified_at: 0,
        })
        .collect()
}

/// Every entry below `under`, read folder by folder exactly like a folder
/// listing (so mounted folders behave the same), but in one request.
pub(crate) fn scan_library_subtree(
    root: &Path,
    under: &str,
    libraries: &BTreeMap<String, LibraryConfig>,
) -> Result<Vec<LibraryEntry>, StatusCode> {
    let start = safe_library_path(root, under)?;
    if !start.is_dir() {
        return Err(StatusCode::NOT_FOUND);
    }
    let mut entries = library_subtree_ancestors(under);
    let mut folders = vec![(start, 0usize)];
    while let Some((folder, depth)) = folders.pop() {
        let children = scan_folder(root, &folder, libraries);
        if depth < LIBRARY_SUBTREE_MAX_DEPTH {
            folders.extend(
                children
                    .iter()
                    .filter(|entry| entry.kind == "folder")
                    .map(|entry| (root.join(&entry.path), depth + 1)),
            );
        }
        entries.extend(children);
    }
    Ok(entries)
}

pub(crate) async fn library(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<LibraryQuery>,
) -> Response {
    if !state.library_root.is_dir() {
        tracing::error!(library_root = %state.library_root.display(), "Library scan failed: library root is unavailable");
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(Vec::<LibraryEntry>::new()),
        )
            .into_response();
    }

    let Some(user) = authenticated_user(&state, &headers).await else {
        return (StatusCode::UNAUTHORIZED, Json(Vec::<LibraryEntry>::new())).into_response();
    };
    let scan_started_at = Instant::now();
    let requested_folder = query
        .folder
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty());
    let libraries = read_libraries(&state).await;
    if requested_folder.is_some_and(|folder| !can_view_library_path(&user, &libraries, folder)) {
        return (StatusCode::NOT_FOUND, Json(Vec::<LibraryEntry>::new())).into_response();
    }
    // `under` returns one recursive subtree (for example a show's seasons)
    // without serializing and annotating the entire library.
    let requested_subtree = query
        .under
        .as_deref()
        .map(|path| path.trim().trim_matches('/'))
        .filter(|path| !path.is_empty())
        .filter(|_| requested_folder.is_none());
    if requested_subtree.is_some_and(|under| !can_view_library_path(&user, &libraries, under)) {
        return (StatusCode::NOT_FOUND, Json(Vec::<LibraryEntry>::new())).into_response();
    }
    let scanned = match requested_subtree {
        Some(under) => {
            let root = state.library_root.clone();
            let under = under.to_owned();
            let libraries = libraries.clone();
            tokio::task::spawn_blocking(move || scan_library_subtree(&root, &under, &libraries))
                .await
                .unwrap_or(Err(StatusCode::INTERNAL_SERVER_ERROR))
        }
        None => {
            cached_library_scan(&state, requested_folder.map(str::to_owned), libraries.clone())
                .await
        }
    };
    let mut entries = match scanned {
        Ok(entries) => entries,
        Err(status) => return (status, Json(Vec::<LibraryEntry>::new())).into_response(),
    };
    entries.retain(|entry| can_view_library_path(&user, &libraries, &entry.path));
    annotate_catalog_entries(&mut entries, &libraries);
    if let Some(under) = requested_subtree {
        // Ancestors were only included so catalog annotation could see the
        // enclosing title folder.
        let prefix = format!("{under}/");
        entries.retain(|entry| entry.path.starts_with(&prefix));
    }
    let sort = query.sort.as_deref().unwrap_or("opened");
    apply_cached_library_durations(&state, &mut entries).await;
    if sort == "length" {
        populate_library_durations(&state, &mut entries).await;
    }
    let user_states = read_user_states_shared(&state.user_state_path).await;
    sort_library_entries(
        &mut entries,
        sort,
        query.direction.as_deref().unwrap_or("desc"),
        user_states.users.get(&user.id),
    );
    let scan_elapsed = scan_started_at.elapsed();
    if scan_elapsed >= Duration::from_millis(250) {
        tracing::info!(
            library_root = %state.library_root.display(),
            entries = entries.len(),
            scan_duration_ms = scan_elapsed.as_millis() as u64,
            "Library scan completed"
        );
    } else {
        tracing::debug!(
            entries = entries.len(),
            scan_duration_ms = scan_elapsed.as_millis() as u64,
            "Library scan completed"
        );
    }
    if requested_folder.is_some() {
        let total = entries.len();
        let offset = query.offset.unwrap_or(0).min(total);
        let load_all = user_states
            .users
            .get(&user.id)
            .is_some_and(|u| u.playback_preferences.load_all_items)
            || query.limit.is_some_and(|limit| limit >= 100_000);
        let (mut page, consumed, has_more) =
            paginate_library_folder_page(&entries, offset, load_all);
        // Disk-cached thumbnails are ready to read immediately, so include
        // their true ratios without ever making a library request wait for
        // FFmpeg to generate a cache miss.
        if query.metadata != Some(false) {
            populate_library_thumbnail_metadata(&state, &mut page).await;
        }
        // Audio cards should arrive with their length already known. Doing the
        // bounded, cache-backed work here avoids hundreds of browser metadata
        // requests gradually filling the list from top to bottom.
        if sort != "length" && query.metadata != Some(false) {
            populate_library_durations(&state, &mut page).await;
        }
        return (
            StatusCode::OK,
            [
                ("x-tms-total", total.to_string()),
                ("x-tms-has-more", has_more.to_string()),
                ("x-tms-consumed", consumed.to_string()),
            ],
            Json(page),
        )
            .into_response();
    }
    (StatusCode::OK, Json(entries)).into_response()
}

pub(crate) fn is_managed_folder_mount(relative: &Path, libraries: &BTreeMap<String, LibraryConfig>) -> bool {
    let relative = relative.to_string_lossy().replace('\\', "/");
    let Some((library, folder)) = relative.split_once('/') else {
        return false;
    };
    libraries.get(library).is_some_and(|config| {
        config
            .folder_mounts
            .iter()
            .any(|mount| mount.path.eq_ignore_ascii_case(folder))
    })
}

pub(crate) fn scan_folder(
    root: &Path,
    folder: &Path,
    libraries: &BTreeMap<String, LibraryConfig>,
) -> Vec<LibraryEntry> {
    std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let metadata = entry.metadata().ok()?;
            let relative = path.strip_prefix(root).ok()?;
            let is_managed_mount = is_managed_folder_mount(relative, libraries) && path.is_dir();
            let is_directory = metadata.is_dir() || is_managed_mount;
            let preview = is_directory.then(|| folder_preview_info(root, &path));
            Some(LibraryEntry {
                path: relative.to_string_lossy().replace('\\', "/"),
                device_path: Some(path.to_string_lossy().into_owned()),
                name: entry.file_name().to_string_lossy().into_owned(),
                kind: if is_directory { "folder" } else { "file" },
                preview_path: preview.as_ref().and_then(|info| info.path.clone()),
                preview_kind: preview.as_ref().and_then(|info| info.kind),
                // A folder can contain only documents or other generic files.
                // Its count must not depend on there being a visual preview.
                item_count: preview.map(|info| info.item_count),
                catalog_kind: None,
                catalog_title_path: None,
                size: if metadata.is_file() && !is_managed_mount {
                    metadata.len()
                } else {
                    0
                },
                created_at: metadata
                    .created()
                    .or_else(|_| metadata.modified())
                    .ok()
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .map(|duration| duration.as_secs())
                    .unwrap_or(0),
                duration: None,
                thumbnail_aspect_ratio: None,
                modified_at: metadata
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .map(|duration| duration.as_secs())
                    .unwrap_or(0),
            })
        })
        .collect()
}

pub(crate) fn scan_library(root: &Path, libraries: &BTreeMap<String, LibraryConfig>) -> Vec<LibraryEntry> {
    WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        // Skip the data folder before descending: it holds far more files
        // (previews, stream segments) than most libraries.
        .filter_entry(|entry| {
            entry.depth() != 1
                || !entry.file_name().to_str().is_some_and(is_private_data_segment)
        })
        .filter_map(Result::ok)
        .filter(|entry| entry.path() != root)
        .filter_map(|entry| {
            let metadata = entry.metadata().ok()?;
            let relative = entry.path().strip_prefix(root).ok()?;
            // `WalkDir` deliberately does not follow links. That protects a
            // user-created link from exposing a different part of the disk,
            // but a configured external library is a TMS-owned Windows
            // junction. Its entry metadata describes the junction itself as
            // a file even though opening it is a normal directory operation.
            // Present that one managed root exactly like every other library.
            let is_external_library_root = relative.components().count() == 1
                && relative
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| libraries.get(name))
                    .is_some_and(|library| library.source_path.is_some())
                && entry.path().is_dir();
            let is_managed_mount =
                is_managed_folder_mount(relative, libraries) && entry.path().is_dir();
            let is_directory = metadata.is_dir() || is_external_library_root || is_managed_mount;
            // The root scan normally skips folder previews for speed. An
            // external library's junction cannot be walked from that root,
            // though, so supply its real folder data here instead of leaving
            // the card looking empty.
            let preview = (is_external_library_root || is_managed_mount)
                .then(|| folder_preview_info(root, entry.path()));
            Some(LibraryEntry {
                path: relative.to_string_lossy().replace('\\', "/"),
                device_path: Some(entry.path().to_string_lossy().into_owned()),
                name: entry.file_name().to_string_lossy().into_owned(),
                kind: if is_directory { "folder" } else { "file" },
                preview_path: preview.as_ref().and_then(|info| info.path.clone()),
                preview_kind: preview.as_ref().and_then(|info| info.kind),
                item_count: preview.map(|info| info.item_count),
                catalog_kind: None,
                catalog_title_path: None,
                size: if metadata.is_file() && !is_external_library_root && !is_managed_mount {
                    metadata.len()
                } else {
                    0
                },
                created_at: metadata
                    .created()
                    .or_else(|_| metadata.modified())
                    .ok()
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .map(|duration| duration.as_secs())
                    .unwrap_or(0),
                duration: None,
                thumbnail_aspect_ratio: None,
                modified_at: metadata
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .map(|duration| duration.as_secs())
                    .unwrap_or(0),
            })
        })
        .collect()
}

/// Make Movies & TV identity part of the library contract.  The web used to
/// derive this after every response; doing it here gives Android and web the
/// same fast answer and keeps pagination clients from needing descendants.
pub(crate) fn annotate_catalog_entries(
    entries: &mut [LibraryEntry],
    libraries: &BTreeMap<String, LibraryConfig>,
) {
    let title_folders = entries
        .iter()
        .filter(|entry| entry.kind == "folder")
        .filter_map(|entry| {
            let mut parts = entry.path.split('/');
            let library_name = parts.next()?;
            let relative = parts.collect::<Vec<_>>().join("/");
            let config = libraries.get(library_name)?;
            (config.content_type == "movies_tv"
                && !relative.is_empty()
                && (relative.split('/').count() == 1 || config.title_folders.contains(&relative)))
            .then(|| entry.path.clone())
        })
        .collect::<Vec<_>>();

    let mut series_titles = BTreeSet::new();
    for title_path in &title_folders {
        let is_series = entries.iter().any(|entry| {
            // A paged Movies & TV root only contains the title folder. Its own
            // preview still points at an episode and must count as series
            // evidence, just like previews on descendant season folders.
            (entry.path == title_path.as_str()
                && entry.kind == "folder"
                && entry.preview_kind == Some("video")
                && entry.preview_path.as_deref().is_some_and(is_episode_path))
                || (entry.path.starts_with(&format!("{title_path}/"))
                    && ((entry.kind == "file" && is_episode_path(&entry.path))
                        || (entry.kind == "folder"
                            && entry.preview_kind == Some("video")
                            && entry.preview_path.as_deref().is_some_and(is_episode_path))))
        });
        if is_series {
            series_titles.insert(title_path.clone());
        }
    }

    for entry in entries {
        if title_folders.iter().any(|path| path == &entry.path) {
            entry.catalog_title_path = Some(entry.path.clone());
            entry.catalog_kind = Some(if series_titles.contains(&entry.path) {
                "series"
            } else {
                "movie"
            });
            continue;
        }
        let title_path = title_folders
            .iter()
            .filter(|title| entry.path.starts_with(&format!("{title}/")))
            .max_by_key(|title| title.len());
        if let Some(title_path) = title_path {
            entry.catalog_title_path = Some(title_path.clone());
            entry.catalog_kind = Some(if series_titles.contains(title_path) {
                "episode"
            } else {
                "movie"
            });
            continue;
        }
        let parts = entry.path.split('/').collect::<Vec<_>>();
        if entry.kind == "file"
            && parts.len() == 2
            && libraries
                .get(parts[0])
                .is_some_and(|config| config.content_type == "movies_tv")
            && !is_episode_path(&entry.path)
        {
            entry.catalog_title_path = Some(entry.path.clone());
            entry.catalog_kind = Some("movie");
        }
    }
}

pub(crate) fn is_episode_path(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    for index in 0..bytes.len() {
        let marker = bytes[index];
        if marker != b's' && !bytes[index].is_ascii_digit() {
            continue;
        }
        let (season_start, mut cursor) = if marker == b's' {
            (index + 1, index + 1)
        } else {
            (index, index)
        };
        while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
            cursor += 1;
        }
        if cursor == season_start || cursor - season_start > 3 {
            continue;
        }
        while cursor < bytes.len() && matches!(bytes[cursor], b' ' | b'.' | b'_' | b'-') {
            cursor += 1;
        }
        if cursor >= bytes.len() || (bytes[cursor] != b'e' && bytes[cursor] != b'x') {
            continue;
        }
        cursor += 1;
        let episode_start = cursor;
        while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
            cursor += 1;
        }
        if cursor > episode_start && cursor - episode_start <= 4 {
            if marker != b's' {
                if let Ok(episode_str) = std::str::from_utf8(&bytes[episode_start..cursor]) {
                    if let Ok(episode_num) = episode_str.parse::<u32>() {
                        if matches!(episode_num, 264 | 265 | 266 | 267) {
                            continue;
                        }
                    }
                }
            }
            return true;
        }
    }
    anime_episode_from_release(value).is_some()
}

pub(crate) fn library_media_type(entry: &LibraryEntry) -> &'static str {
    if entry.kind == "folder" {
        return "folder";
    }
    let extension = Path::new(&entry.name)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match extension.as_str() {
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" | "mpeg" | "mpg" | "wmv" | "3gp" | "ts"
        | "m2ts" => "video",
        "mp3" | "m4a" | "aac" | "wav" | "flac" | "ogg" | "oga" | "opus" | "wma" | "aiff"
        | "alac" => "audio",
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "tif" | "tiff" | "avif" | "heic"
        | "heif" => "image",
        _ => "file",
    }
}

pub(crate) fn sort_library_entries(
    entries: &mut [LibraryEntry],
    sort: &str,
    direction: &str,
    user_state: Option<&UserState>,
) {
    let ascending = direction.eq_ignore_ascii_case("asc");
    entries.sort_by(|left, right| {
        let folder_order = (right.kind == "folder").cmp(&(left.kind == "folder"));
        if !folder_order.is_eq() {
            return folder_order;
        }
        let order = match sort {
            "name" => explorer_name_cmp(&left.name, &right.name),
            "size" => left.size.cmp(&right.size),
            "length" => left
                .duration
                .unwrap_or(0.0)
                .total_cmp(&right.duration.unwrap_or(0.0)),
            "type" => library_media_type(left)
                .cmp(library_media_type(right))
                .then_with(|| explorer_name_cmp(&left.name, &right.name)),
            "opened" => user_state
                .map(|state| {
                    opened_timestamp_for_library_entry(state, left)
                        .max(left.created_at)
                        .cmp(&opened_timestamp_for_library_entry(state, right).max(right.created_at))
                })
                .unwrap_or_else(|| left.created_at.cmp(&right.created_at)),
            _ => left.created_at.cmp(&right.created_at),
        };
        let directed = if ascending { order } else { order.reverse() };
        directed.then_with(|| left.path.cmp(&right.path))
    });
}

pub(crate) struct FolderPreviewInfo {
    pub(crate) path: Option<String>,
    pub(crate) kind: Option<&'static str>,
    pub(crate) item_count: u64,
}

/// Pick a stable preview, preferring episodes over bonus clips and artwork.
/// The server supplies this with the folder card, so paged folder views do not
/// need to load every descendant solely to find a cover. The item count is
/// returned separately because document-only folders have no visual preview.
pub(crate) fn folder_preview_info(root: &Path, folder: &Path) -> FolderPreviewInfo {
    let mut chosen: Option<((bool, u64), String, &'static str)> = None;
    let mut item_count = 0_u64;
    // Begin with the folder's direct children. This enters a managed Windows
    // junction once, while `WalkDir` still refuses to follow any links below
    // it (or below a normal library folder).
    let Ok(children) = std::fs::read_dir(folder) else {
        return FolderPreviewInfo {
            path: None,
            kind: None,
            item_count,
        };
    };
    for child in children.filter_map(Result::ok) {
        for entry in WalkDir::new(child.path())
            .follow_links(false)
            .into_iter()
            .filter_map(Result::ok)
        {
            if !entry.file_type().is_file() {
                continue;
            }
            item_count = item_count.saturating_add(1);
            let name = entry.file_name().to_string_lossy();
            let extension = Path::new(name.as_ref())
                .extension()
                .and_then(|value| value.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let kind = match extension.as_str() {
                "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" | "mpeg" | "mpg" | "wmv" | "3gp"
                | "ts" | "m2ts" => "video",
                "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "tif" | "tiff" | "avif"
                | "heic" | "heif" => "image",
                _ => continue,
            };
            let Ok(relative) = entry.path().strip_prefix(root) else {
                continue;
            };
            let path = relative.to_string_lossy().replace('\\', "/");
            let mut hasher = DefaultHasher::new();
            folder.hash(&mut hasher);
            path.hash(&mut hasher);
            // A bonus clip must not make a paged series look like a movie.
            let score = (!(kind == "video" && is_episode_path(&path)), hasher.finish());
            if chosen
                .as_ref()
                .is_none_or(|(current, _, _)| score < *current)
            {
                chosen = Some((score, path, kind));
            }
        }
    }
    let (path, kind) = chosen
        .map(|(_, path, kind)| (Some(path), Some(kind)))
        .unwrap_or((None, None));
    FolderPreviewInfo {
        path,
        kind,
        item_count,
    }
}

/// Windows File Explorer uses StrCmpLogicalW for name sorting. Keeping that
/// comparison on the server makes page boundaries stable for natural names
/// such as `clip-2` and `clip-10` in either direction.
#[cfg(windows)]
pub(crate) fn explorer_name_cmp(left: &str, right: &str) -> std::cmp::Ordering {
    let left_wide = OsStr::new(left)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let right_wide = OsStr::new(right)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    unsafe { StrCmpLogicalW(left_wide.as_ptr(), right_wide.as_ptr()) }.cmp(&0)
}

#[cfg(not(windows))]
pub(crate) fn explorer_name_cmp(left: &str, right: &str) -> std::cmp::Ordering {
    left.to_lowercase().cmp(&right.to_lowercase())
}

pub(crate) async fn apply_cached_library_durations(state: &AppState, entries: &mut [LibraryEntry]) {
    let cache = state.library_duration_cache.lock().await;
    for entry in entries.iter_mut() {
        if !matches!(library_media_type(entry), "video" | "audio") {
            continue;
        }
        if let Some(cached) = cache
            .get(&entry.path)
            .filter(|cached| cached.size == entry.size && cached.modified_at == entry.modified_at)
        {
            entry.duration = cached.duration;
        }
    }
}

pub(crate) async fn populate_library_durations(state: &AppState, entries: &mut [LibraryEntry]) {
    let mut pending = Vec::new();
    {
        let cache = state.library_duration_cache.lock().await;
        for (index, entry) in entries.iter_mut().enumerate() {
            if !matches!(library_media_type(entry), "video" | "audio") {
                continue;
            }
            if let Some(cached) = cache.get(&entry.path).filter(|cached| {
                cached.size == entry.size && cached.modified_at == entry.modified_at
            }) {
                entry.duration = cached.duration;
            } else {
                pending.push((
                    index,
                    entry.path.clone(),
                    entry.size,
                    entry.modified_at,
                    state.library_root.join(&entry.path),
                ));
            }
        }
    }
    if pending.is_empty() {
        return;
    }

    static DURATION_PROBES: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();
    let semaphore = DURATION_PROBES.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(2))).clone();
    let mut probes = tokio::task::JoinSet::new();
    for (index, path, size, modified_at, device_path) in pending {
        let ffprobe_path = state.ffprobe_path.clone();
        let semaphore = semaphore.clone();
        probes.spawn(async move {
            let Ok(_permit) = semaphore.acquire_owned().await else {
                return (index, path, size, modified_at, None);
            };
            let extension = device_path
                .extension()
                .and_then(|value| value.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let duration = if matches!(extension.as_str(), "mp4" | "mov" | "m4a" | "m4v") {
                tokio::task::spawn_blocking(move || mp4_duration(&device_path))
                    .await
                    .ok()
                    .flatten()
            } else if extension == "opus" {
                tokio::task::spawn_blocking(move || opus_duration(&device_path))
                    .await
                    .ok()
                    .flatten()
            } else {
                hidden_async_command(ffprobe_path)
                    .kill_on_drop(true)
                    .args([
                        "-v",
                        "error",
                        "-show_entries",
                        "format=duration",
                        "-of",
                        "default=noprint_wrappers=1:nokey=1",
                    ])
                    .arg(device_path)
                    .creation_flags_windows_hidden()
                    .output()
                    .await
                    .ok()
                    .filter(|output| output.status.success())
                    .and_then(|output| String::from_utf8(output.stdout).ok())
                    .and_then(|value| value.trim().parse::<f64>().ok())
                    .filter(|duration| duration.is_finite() && *duration > 0.0)
            };
            (index, path, size, modified_at, duration)
        });
    }

    let mut cache = state.library_duration_cache.lock().await;
    while let Some(result) = probes.join_next().await {
        let Ok((index, path, size, modified_at, duration)) = result else {
            continue;
        };
        if let Some(entry) = entries.get_mut(index) {
            entry.duration = duration;
        }
        cache.insert(
            path,
            CachedLibraryDuration {
                size,
                modified_at,
                duration,
            },
        );
    }
    let serialized = serde_json::to_vec(&*cache).ok();
    drop(cache);
    if let Some(serialized) = serialized {
        if let Err(error) = tokio::fs::write(&state.library_duration_cache_path, serialized).await {
            tracing::warn!(%error, "Could not persist the library duration cache");
        }
    }
}

pub(crate) fn read_mp4_u32(file: &mut std::fs::File) -> Option<u32> {
    let mut bytes = [0; 4];
    file.read_exact(&mut bytes).ok()?;
    Some(u32::from_be_bytes(bytes))
}

pub(crate) fn read_mp4_u64(file: &mut std::fs::File) -> Option<u64> {
    let mut bytes = [0; 8];
    file.read_exact(&mut bytes).ok()?;
    Some(u64::from_be_bytes(bytes))
}

pub(crate) fn find_mp4_mvhd(file: &mut std::fs::File, start: u64, end: u64) -> Option<f64> {
    file.seek(SeekFrom::Start(start)).ok()?;
    while file.stream_position().ok()?.saturating_add(8) <= end {
        let box_start = file.stream_position().ok()?;
        let size32 = read_mp4_u32(file)? as u64;
        let mut kind = [0; 4];
        file.read_exact(&mut kind).ok()?;
        let header_size = if size32 == 1 { 16 } else { 8 };
        let box_size = if size32 == 1 {
            read_mp4_u64(file)?
        } else if size32 == 0 {
            end.saturating_sub(box_start)
        } else {
            size32
        };
        let content_start = box_start.saturating_add(header_size);
        let box_end = box_start.saturating_add(box_size).min(end);
        if box_size < header_size || content_start > box_end {
            return None;
        }
        if &kind == b"mvhd" {
            file.seek(SeekFrom::Start(content_start)).ok()?;
            let mut version = [0; 1];
            file.read_exact(&mut version).ok()?;
            file.seek(SeekFrom::Current(3)).ok()?;
            let (timescale, duration) = if version[0] == 1 {
                file.seek(SeekFrom::Current(16)).ok()?;
                (read_mp4_u32(file)? as u64, read_mp4_u64(file)?)
            } else {
                file.seek(SeekFrom::Current(8)).ok()?;
                (read_mp4_u32(file)? as u64, read_mp4_u32(file)? as u64)
            };
            return (timescale > 0)
                .then_some(duration as f64 / timescale as f64)
                .filter(|duration| duration.is_finite() && *duration > 0.0);
        }
        if &kind == b"moov" {
            if let Some(duration) = find_mp4_mvhd(file, content_start, box_end) {
                return Some(duration);
            }
        }
        file.seek(SeekFrom::Start(box_end)).ok()?;
    }
    None
}

// Opus is stored in an Ogg container. Its final page records the cumulative
// sample count at a fixed 48 kHz, so duration can be read from the tail of the
// file without spawning ffprobe for every song.
pub(crate) fn opus_duration(path: &Path) -> Option<f64> {
    const TAIL_BYTES: u64 = 128 * 1024;
    const OPUS_SAMPLE_RATE: f64 = 48_000.0;
    let mut file = std::fs::File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    let start = length.saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut tail = Vec::with_capacity((length - start) as usize);
    file.read_to_end(&mut tail).ok()?;
    let page_offset = tail.windows(4).rposition(|window| window == b"OggS")?;
    let granule_end = page_offset.checked_add(14)?;
    let granule_position =
        u64::from_le_bytes(tail.get(page_offset + 6..granule_end)?.try_into().ok()?);
    let duration = granule_position as f64 / OPUS_SAMPLE_RATE;
    (duration.is_finite() && duration > 0.0).then_some(duration)
}

pub(crate) fn mp4_duration(path: &Path) -> Option<f64> {
    let mut file = std::fs::File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    find_mp4_mvhd(&mut file, 0, length)
}

pub(crate) fn spawn_background_indexer(state: AppState) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(120)).await;
        loop {
            // The periodic re-walk is only a freshness refresh; skip it while
            // media plays under the "pause" policy so disk reads go to playback.
            wait_for_playback_throttle(&state).await;
            let start = Instant::now();
            let libraries = read_libraries(&state).await;
            let generation = state
                .library_cache_generation
                .load(std::sync::atomic::Ordering::SeqCst);
            let root = state.library_root.clone();
            let scanned = tokio::task::spawn_blocking(move || {
                let mut new_cache = HashMap::new();
                if root.is_dir() {
                    let root_entries = scan_library(&root, &libraries);

                    let mut folders_to_scan = BTreeSet::new();
                    for entry in &root_entries {
                        if entry.kind == "folder" {
                            folders_to_scan.insert(entry.path.clone());
                        }
                        let path = Path::new(&entry.path);
                        let mut current = path.parent();
                        while let Some(parent) = current {
                            if !parent.as_os_str().is_empty() {
                                folders_to_scan.insert(parent.to_string_lossy().replace('\\', "/"));
                            }
                            current = parent.parent();
                        }
                    }

                    new_cache.insert(None, root_entries);

                    for folder_rel_path in folders_to_scan {
                        if let Ok(folder_path) = safe_library_path(&root, &folder_rel_path) {
                            if folder_path.is_dir() {
                                let folder_entries = scan_folder(&root, &folder_path, &libraries);
                                new_cache.insert(Some(folder_rel_path), folder_entries);
                            }
                        }
                    }
                }

                new_cache
            })
            .await;
            if let Ok(new_cache) = scanned {
                let mut cache = state.library_cache.write().await;
                if generation
                    == state
                        .library_cache_generation
                        .load(std::sync::atomic::Ordering::SeqCst)
                {
                    *cache = new_cache;
                }
            }

            let elapsed = start.elapsed();
            tracing::debug!("Background indexer completed in {}ms", elapsed.as_millis());
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });
}
