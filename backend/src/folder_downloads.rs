//! Zipped folder downloads.
use super::*;

pub(crate) fn create_folder_archive(source: &Path, archive: &Path) -> Result<usize, String> {
    let output = std::fs::File::create(archive).map_err(|error| error.to_string())?;
    let mut zip = zip::ZipWriter::new(output);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    let mut item_count = 0usize;
    for entry in WalkDir::new(source)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let relative = entry
            .path()
            .strip_prefix(source)
            .map_err(|error| error.to_string())?;
        let name = relative.to_string_lossy().replace('\\', "/");
        if name.is_empty() {
            continue;
        }
        zip.start_file(name, options)
            .map_err(|error| error.to_string())?;
        let mut input = std::fs::File::open(entry.path()).map_err(|error| error.to_string())?;
        std::io::copy(&mut input, &mut zip).map_err(|error| error.to_string())?;
        item_count += 1;
    }
    zip.finish().map_err(|error| error.to_string())?;
    Ok(item_count)
}

pub(crate) async fn download_folder(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<FolderDownloadQuery>,
) -> Result<Json<FolderDownloadResponse>, (StatusCode, Json<Value>)> {
    let user = authenticated_user(&state, &headers).await.ok_or_else(|| {
        (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "message": "Sign in to download folders." })),
        )
    })?;
    let path = query.path.trim().replace('\\', "/");
    if !safe_relative_path(&path) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "message": "Choose a valid folder." })),
        ));
    }
    let library_name = path
        .split('/')
        .next()
        .filter(|name| is_library_path(name))
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "message": "Choose a valid library folder." })),
            )
        })?;
    let libraries = read_libraries(&state).await;
    let allowed = libraries.get(library_name).is_some_and(|library| {
        user.is_admin
            || library
                .members
                .iter()
                .any(|member| member.can_view && member.name.eq_ignore_ascii_case(&user.name))
    });
    if !allowed {
        return Err((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "message": "You do not have access to this folder." })),
        ));
    }
    let source = safe_library_path(&state.library_root, &path).map_err(|status| {
        (
            status,
            Json(serde_json::json!({ "message": "Choose a valid folder." })),
        )
    })?;
    if !source.is_dir() {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "message": "The selected folder no longer exists." })),
        ));
    }
    tokio::fs::create_dir_all(&state.folder_downloads_dir)
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(
                    serde_json::json!({ "message": "TMS could not prepare the folder download." }),
                ),
            )
        })?;
    let archive_name = format!("{}.zip", uuid::Uuid::new_v4());
    let archive = state.folder_downloads_dir.join(&archive_name);
    let source_for_archive = source.clone();
    let archive_for_task = archive.clone();
    let item_count = tokio::task::spawn_blocking(move || create_folder_archive(&source_for_archive, &archive_for_task))
        .await
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "message": "TMS could not create the folder archive." }))))?
        .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "message": format!("TMS could not create the folder archive: {error}") }))))?;
    let display_name = format!(
        "{}.zip",
        source
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("folder")
    );
    let cleanup = archive.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(60 * 60)).await;
        let _ = tokio::fs::remove_file(cleanup).await;
    });
    tracing::info!(event = "folder_downloaded", user = %user.name, path = %path, files = item_count, "Folder archive prepared");
    Ok(Json(FolderDownloadResponse {
        url: format!("/folder-downloads/{archive_name}"),
        filename: display_name,
        item_count,
    }))
}
