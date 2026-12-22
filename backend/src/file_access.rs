//! Decides who may read media, streams and other served files.
use super::*;

pub(crate) fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("authorization")?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

/// Media elements cannot send an Authorization header, so the web app mirrors
/// its session token into this same-site cookie for file requests only.
pub(crate) const SESSION_COOKIE: &str = "tms_session";

pub(crate) const FILE_ACCESS_TTL: Duration = Duration::from_secs(5);

pub(crate) fn session_cookie(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(axum::http::header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .find_map(|pair| pair.trim().strip_prefix(SESSION_COOKIE)?.strip_prefix('='))
        .filter(|token| !token.is_empty())
}

pub(crate) struct FileAccess {
    pub(crate) user: StoredUser,
    pub(crate) libraries: BTreeMap<String, LibraryConfig>,
}

pub(crate) type FileAccessCache = std::sync::Mutex<HashMap<String, (Instant, Option<Arc<FileAccess>>)>>;

pub(crate) fn file_access_cache() -> &'static FileAccessCache {
    static CACHE: std::sync::OnceLock<FileAccessCache> = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// Thumbnails and stream segments arrive in bursts, so a short-lived cache
/// avoids rereading sessions, users and libraries for every one of them.
pub(crate) async fn file_access(state: &AppState, headers: &HeaderMap) -> Option<Arc<FileAccess>> {
    let token = bearer_token(headers).or_else(|| session_cookie(headers))?.to_owned();
    if let Some((checked_at, access)) = file_access_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&token)
        .cloned()
        && checked_at.elapsed() < FILE_ACCESS_TTL
    {
        return access;
    }
    let access = match user_for_token(state, &token).await {
        Some(user) => {
            let libraries = if user.is_admin { BTreeMap::new() } else { read_libraries(state).await };
            Some(Arc::new(FileAccess { user, libraries }))
        }
        None => None,
    };
    let mut cache = file_access_cache().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if cache.len() >= 512 {
        cache.retain(|_, (checked_at, _)| checked_at.elapsed() < FILE_ACCESS_TTL);
        if cache.len() >= 512 {
            cache.clear();
        }
    }
    cache.insert(token, (Instant::now(), access.clone()));
    access
}

#[derive(Debug, PartialEq)]
pub(crate) enum FileRule {
    Open,
    Deny,
    SignedIn,
    Admin,
    LibraryPath(String),
    Transcode(String),
    FolderCover(String),
}

pub(crate) fn nested_rest<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = path.strip_prefix(prefix)?;
    (rest.is_empty() || rest.starts_with('/')).then(|| rest.trim_start_matches('/'))
}

pub(crate) fn query_parameter(query: Option<&str>, name: &str) -> Option<String> {
    query?.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if key != name {
            return None;
        }
        urlencoding::decode(&value.replace('+', " ")).ok().map(|value| value.into_owned())
    })
}

pub(crate) fn library_path_rule(path: String) -> FileRule {
    if escapes_root(&path) { FileRule::Deny } else { FileRule::LibraryPath(path) }
}

/// Decide what a request needs from its path and query alone.
pub(crate) fn file_rule(path: &str, query: Option<&str>) -> FileRule {
    if let Some(rest) = nested_rest(path, "/media") {
        return match urlencoding::decode(rest) {
            Ok(decoded) => library_path_rule(decoded.into_owned()),
            Err(_) => FileRule::Deny,
        };
    }
    if let Some(rest) = nested_rest(path, "/transcodes") {
        let key = rest.split('/').next().unwrap_or("");
        let valid = !key.is_empty()
            && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        return if valid { FileRule::Transcode(key.to_owned()) } else { FileRule::Deny };
    }
    if let Some(rest) = nested_rest(path, "/folder-covers") {
        return match urlencoding::decode(rest) {
            Ok(name) if !name.is_empty() && !name.contains(['/', '\\', ':']) => {
                FileRule::FolderCover(name.into_owned())
            }
            _ => FileRule::Deny,
        };
    }
    if nested_rest(path, "/trash-files").is_some() {
        return FileRule::Admin;
    }
    if ["/browser-media", "/folder-downloads", "/profile-avatars"]
        .iter()
        .any(|prefix| nested_rest(path, prefix).is_some())
    {
        return FileRule::SignedIn;
    }
    let parameter = match path {
        "/api/grid-thumb" | "/api/subtitle" => "path",
        "/api/preview-frame" | "/api/subtitles" | "/api/embedded-subtitle" | "/api/subtitle-text-status" | "/api/qualities"
        | "/api/transcode" | "/api/transcode/variant" | "/api/skip-segments" => "video_path",
        "/api/remote-subtitle" | "/api/title-metadata" => return FileRule::SignedIn,
        _ => return FileRule::Open,
    };
    match query_parameter(query, parameter) {
        Some(value) => library_path_rule(value),
        None => FileRule::SignedIn,
    }
}

pub(crate) fn transcode_source_cache() -> &'static std::sync::Mutex<HashMap<String, String>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<HashMap<String, String>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

pub(crate) async fn transcode_key_source(state: &AppState, key: String) -> Option<String> {
    let cached = transcode_source_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&key)
        .cloned();
    if cached.is_some() {
        return cached;
    }
    let directory = state.transcodes_dir.join(&key);
    let library_root = state.library_root.clone();
    let source = tokio::task::spawn_blocking(move || transcode_cache_source(&directory, &library_root))
        .await
        .ok()
        .flatten()?;
    let mut cache = transcode_source_cache().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if cache.len() >= 4096 {
        cache.clear();
    }
    cache.insert(key, source.clone());
    Some(source)
}

pub(crate) async fn file_rule_allows(state: &AppState, access: &FileAccess, rule: FileRule) -> bool {
    let user = &access.user;
    match rule {
        FileRule::Open | FileRule::SignedIn => true,
        FileRule::Deny => false,
        FileRule::Admin => user.is_admin,
        _ if user.is_admin => true,
        FileRule::LibraryPath(path) => can_view_library_path(user, &access.libraries, &path),
        FileRule::Transcode(key) => transcode_key_source(state, key)
            .await
            .is_some_and(|source| can_view_library_path(user, &access.libraries, &source)),
        FileRule::FolderCover(filename) => {
            let mut covers = read_folder_covers(&state.automatic_folder_covers_path).await;
            covers.extend(read_folder_covers(&state.folder_covers_path).await);
            covers.iter().any(|(folder, cover)| {
                cover.as_str() == Some(filename.as_str())
                    && can_view_library_path(user, &access.libraries, folder)
            })
        }
    }
}

pub(crate) async fn file_access_guard(
    State(state): State<AppState>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let rule = file_rule(request.uri().path(), request.uri().query());
    if rule == FileRule::Open {
        return next.run(request).await;
    }
    if rule == FileRule::Deny {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(access) = file_access(&state, request.headers()).await else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let cache_key = match &rule {
        FileRule::Transcode(key) => Some(key.clone()),
        _ => None,
    };
    if !file_rule_allows(&state, &access, rule).await {
        return StatusCode::NOT_FOUND.into_response();
    }
    if let Some(key) = cache_key {
        transcode_retention::note_access(&key);
    }
    next.run(request).await
}
