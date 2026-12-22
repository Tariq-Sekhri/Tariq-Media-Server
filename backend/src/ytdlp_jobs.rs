//! yt-dlp downloads: inspection, queue, progress and publishing.
use super::*;

pub(crate) async fn read_ytdlp_jobs(path: &Path) -> YtDlpJobs {
    read_persisted_json(path).await.unwrap_or_default()
}

pub(crate) async fn write_ytdlp_jobs(path: &Path, jobs: &YtDlpJobs) -> Result<(), StatusCode> {
    let previous = read_ytdlp_jobs(path).await;
    let now = unix_now();
    for job in jobs.jobs.iter().filter(|job| is_finished_download_status(&job.status)) {
        if previous.jobs.iter().any(|old| old.id == job.id && old.status == job.status) {
            continue;
        }
        tracing::info!(
            target: SERVER_METRICS_TARGET,
            event = "download_finished",
            source = "ytdlp",
            id = %job.id,
            outcome = %job.status,
            at = now,
            duration_s = now.saturating_sub(job.created_at),
            bytes = job.downloaded_bytes,
            extractor = %job.extractor.replace(char::is_whitespace, "_"),
            "Download finished"
        );
    }
    write_persisted_json(path, jobs).await
}

pub(crate) fn is_finished_download_status(status: &str) -> bool {
    matches!(status, "completed" | "failed" | "cancelled" | "interrupted")
}

pub(crate) fn address_is_private(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => {
            address.is_private()
                || address.is_loopback()
                || address.is_link_local()
                || address.is_unspecified()
                || address.octets()[0] == 0
        }
        IpAddr::V6(address) => {
            address.is_loopback()
                || address.is_unspecified()
                || (address.segments()[0] & 0xfe00) == 0xfc00
                || (address.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

/// Sanitizes a URL for safe structured log output by normalizing control
/// characters, redacting embedded credentials, and bounding total length.
pub(crate) fn sanitize_url_for_log(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|character| if character.is_control() { ' ' } else { character })
        .collect();
    let trimmed = cleaned.trim();
    let redacted = match reqwest::Url::parse(trimmed) {
        Ok(mut parsed) if !parsed.username().is_empty() || parsed.password().is_some() => {
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            parsed.to_string()
        }
        _ => trimmed.to_owned(),
    };
    redacted.chars().take(512).collect()
}

pub(crate) async fn validate_public_download_url(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() || value.len() > 8192 || value.starts_with('-') {
        return Err("Enter a valid public HTTP or HTTPS URL.".to_owned());
    }
    let url = reqwest::Url::parse(value)
        .map_err(|_| "Enter a valid public HTTP or HTTPS URL.".to_owned())?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("Only public HTTP and HTTPS URLs are allowed.".to_owned());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "The URL must include a public hostname.".to_owned())?
        .to_owned();
    if host.eq_ignore_ascii_case("localhost") || host.ends_with(".local") {
        return Err("Local and private-network URLs are not allowed.".to_owned());
    }
    let port = url.port_or_known_default().unwrap_or(443);
    let addresses = tokio::task::spawn_blocking(move || {
        (host.as_str(), port)
            .to_socket_addrs()
            .map(|addresses| addresses.collect::<Vec<_>>())
    })
    .await
    .map_err(|_| "Could not verify the URL hostname.".to_owned())?
    .map_err(|_| "The URL hostname could not be resolved.".to_owned())?;
    if addresses.is_empty()
        || addresses
            .iter()
            .any(|address| address_is_private(address.ip()))
    {
        return Err("Local and private-network URLs are not allowed.".to_owned());
    }
    Ok(url.to_string())
}

pub(crate) async fn validate_ytdlp_destination(
    state: &AppState,
    user: &StoredUser,
    raw_path: &str,
    mode: &str,
) -> Result<(String, LibraryConfig), (StatusCode, String)> {
    if !matches!(mode, "video" | "audio") {
        return Err((
            StatusCode::BAD_REQUEST,
            "Choose video or audio-only.".to_owned(),
        ));
    }
    let path = raw_path.trim().replace('\\', "/");
    if !safe_relative_path(&path) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Choose a valid library destination.".to_owned(),
        ));
    }
    let library_name = path
        .split('/')
        .next()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "Choose a valid library destination.".to_owned(),
            )
        })?;
    let libraries = read_libraries(state).await;
    let library = libraries.get(library_name).cloned().ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            "The selected library no longer exists.".to_owned(),
        )
    })?;
    if library.content_type == "movies_tv" {
        return Err((
            StatusCode::BAD_REQUEST,
            "yt-dlp downloads are not available inside Movies & TV libraries.".to_owned(),
        ));
    }
    if library.folder_structure_static {
        return Err((
            StatusCode::FORBIDDEN,
            "Static libraries accept direct file uploads only.".to_owned(),
        ));
    }
    let allowed = user.is_admin
        || library
            .members
            .iter()
            .any(|member| member.can_download && member.name.eq_ignore_ascii_case(&user.name));
    if !allowed {
        return Err((
            StatusCode::FORBIDDEN,
            "You do not have permission to download into this library.".to_owned(),
        ));
    }
    if !state.library_root.join(&path).is_dir() {
        return Err((
            StatusCode::NOT_FOUND,
            "The selected destination folder no longer exists.".to_owned(),
        ));
    }
    Ok((path, library))
}

pub(crate) fn json_u64(value: &Value, key: &str) -> Option<u64> {
    value.get(key).and_then(|value| {
        value
            .as_u64()
            .or_else(|| value.as_f64().map(|value| value as u64))
    })
}

pub(crate) fn ytdlp_bytes_per_second(mode: &str) -> u64 {
    if mode == "audio" { 16_000 } else { 350_000 }
}

pub(crate) fn clean_ytdlp_download_stem(stem: &str) -> String {
    let mut cleaned = stem.trim().to_owned();
    if let Some(dash_pos) = cleaned.find(" - ") {
        let prefix = &cleaned[..dash_pos];
        if !prefix.is_empty() && prefix.chars().all(|c| c.is_ascii_digit()) {
            cleaned = cleaned[dash_pos + 3..].to_owned();
        }
    }
    while cleaned.ends_with(" []") {
        cleaned = cleaned[..cleaned.len() - 3].trim_end().to_owned();
    }
    if let Some(bracket_start) = cleaned.rfind(" [") {
        if cleaned.ends_with(']') {
            let inner = &cleaned[bracket_start + 2..cleaned.len() - 1];
            if inner.is_empty()
                || (inner.len() == 11
                    && inner
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'))
            {
                cleaned = cleaned[..bracket_start].trim_end().to_owned();
            }
        }
    }
    cleaned
}

pub(crate) fn cleaned_ytdlp_file_name(file_name: &str) -> Option<String> {
    let path = Path::new(file_name);
    let stem = path.file_stem()?.to_str()?;
    let cleaned_stem = clean_ytdlp_download_stem(stem);
    if cleaned_stem == stem || cleaned_stem.is_empty() {
        return None;
    }
    let extension = path.extension().and_then(|value| value.to_str());
    Some(match extension {
        Some(extension) => format!("{cleaned_stem}.{extension}"),
        None => cleaned_stem,
    })
}

pub(crate) fn clean_ytdlp_relative_path(relative: PathBuf) -> PathBuf {
    let file_name = match relative.file_name().and_then(|name| name.to_str()) {
        Some(name) => name,
        None => return relative,
    };
    let Some(cleaned_name) = cleaned_ytdlp_file_name(file_name) else {
        return relative;
    };
    match relative.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(cleaned_name),
        _ => PathBuf::from(cleaned_name),
    }
}

pub(crate) fn ytdlp_entry_duration_seconds(entry: &Value) -> Option<u64> {
    json_u64(entry, "duration")
}

pub(crate) fn ytdlp_entry_title(entry: &Value) -> String {
    if let Some(title) = entry
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|title| !title.is_empty())
    {
        return title.chars().take(240).collect();
    }
    let id = entry.get("id").and_then(Value::as_str);
    if ytdlp_entry_duration_seconds(entry).is_none() {
        return "Private or unavailable".to_owned();
    }
    id.unwrap_or("Untitled").chars().take(240).collect()
}

pub(crate) fn parse_ytdlp_preview_line(line: &str) -> Option<YtDlpPreviewItem> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let mut parts = line.splitn(3, '|');
    let title_raw = parts.next()?.trim();
    let id = parts.next().unwrap_or("").trim();
    let duration_raw = parts.next().unwrap_or("").trim();
    let title = if title_raw.is_empty() || title_raw.eq_ignore_ascii_case("na") {
        if duration_raw.is_empty() || duration_raw.eq_ignore_ascii_case("na") {
            "Private or unavailable".to_owned()
        } else if id.is_empty() || id.eq_ignore_ascii_case("na") {
            "Untitled".to_owned()
        } else {
            id.chars().take(240).collect()
        }
    } else {
        title_raw.chars().take(240).collect()
    };
    let duration_seconds = if duration_raw.is_empty() || duration_raw.eq_ignore_ascii_case("na") {
        None
    } else {
        duration_raw.parse().ok()
    };
    Some(YtDlpPreviewItem {
        title,
        duration_seconds,
    })
}

pub(crate) fn ytdlp_preview_items(metadata: &Value) -> Vec<YtDlpPreviewItem> {
    metadata
        .get("entries")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter(|entry| !entry.is_null())
                .map(|entry| YtDlpPreviewItem {
                    title: ytdlp_entry_title(entry),
                    duration_seconds: ytdlp_entry_duration_seconds(entry),
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn preview_item_from_json(value: &Value) -> YtDlpPreviewItem {
    YtDlpPreviewItem {
        title: ytdlp_entry_title(value),
        duration_seconds: ytdlp_entry_duration_seconds(value),
    }
}

pub(crate) fn parse_ytdlp_preview_output(stdout: &str, json_lines: bool) -> Vec<YtDlpPreviewItem> {
    if json_lines {
        stdout
            .lines()
            .filter_map(|line| {
                let line = line.trim();
                if line.is_empty() || !line.starts_with('{') {
                    return None;
                }
                serde_json::from_str::<Value>(line)
                    .ok()
                    .map(|value| preview_item_from_json(&value))
            })
            .collect()
    } else {
        stdout
            .lines()
            .filter_map(parse_ytdlp_preview_line)
            .collect()
    }
}

pub(crate) async fn run_ytdlp_preview_command(
    state: &AppState,
    url: &str,
    throttle: &YtDlpThrottleSettings,
    args: &[&str],
    json_lines: bool,
) -> Result<Vec<YtDlpPreviewItem>, String> {
    let mut command = hidden_async_command(&state.ytdlp_path);
    command.args(args);
    let cookies_txt = ytdlp_cookies_path(&state);
    if cookies_txt.is_file() {
        command.arg("--cookies").arg(cookies_txt);
    }
    append_ytdlp_runtime_args(&mut command);
    append_ytdlp_throttle_args(&mut command, throttle);
    command
        .arg("--")
        .arg(url)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags_windows_hidden()
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(120), command.output())
        .await
        .map_err(|_| "URL inspection timed out.".to_owned())?
        .map_err(|error| format!("Could not start yt-dlp: {error}"))?;
    let items = parse_ytdlp_preview_output(&String::from_utf8_lossy(&output.stdout), json_lines);
    if items.is_empty() {
        if !output.status.success() {
            return Err(sanitize_ytdlp_error(&String::from_utf8_lossy(
                &output.stderr,
            )));
        }
        return Ok(Vec::new());
    }
    Ok(items)
}

pub(crate) async fn fetch_ytdlp_preview_items(
    state: &AppState,
    url: &str,
    throttle: &YtDlpThrottleSettings,
) -> Vec<YtDlpPreviewItem> {
    if let Ok(items) = run_ytdlp_preview_command(
        state,
        url,
        throttle,
        &[
            "--flat-playlist",
            "--dump-json",
            "--no-warnings",
            "--ignore-errors",
        ],
        true,
    )
    .await
    {
        if !items.is_empty() {
            return items;
        }
    }
    if let Ok(items) = run_ytdlp_preview_command(
        state,
        url,
        throttle,
        &[
            "--flat-playlist",
            "--no-warnings",
            "--ignore-errors",
            "--print",
            "%(title)s|%(id)s|%(duration)s",
        ],
        false,
    )
    .await
    {
        if !items.is_empty() {
            return items;
        }
    }
    if let Ok(items) = run_ytdlp_preview_full_metadata(state, url, throttle).await {
        if !items.is_empty() {
            return items;
        }
    }
    Vec::new()
}

pub(crate) fn merge_ytdlp_preview_items(
    primary: Vec<YtDlpPreviewItem>,
    fallback: Vec<YtDlpPreviewItem>,
) -> Vec<YtDlpPreviewItem> {
    if primary.is_empty() {
        return fallback;
    }
    if fallback.is_empty() {
        return primary;
    }
    let count = primary.len().max(fallback.len());
    (0..count)
        .map(|index| {
            let left = primary.get(index);
            let right = fallback.get(index);
            match (left, right) {
                (Some(left), Some(right)) => {
                    let prefer_right_title = left.title == "Private or unavailable"
                        || left.title == "Untitled"
                        || (left.duration_seconds.is_none() && right.duration_seconds.is_some());
                    YtDlpPreviewItem {
                        title: if prefer_right_title && right.title != "Private or unavailable" {
                            right.title.clone()
                        } else {
                            left.title.clone()
                        },
                        duration_seconds: left.duration_seconds.or(right.duration_seconds),
                    }
                }
                (Some(left), None) => left.clone(),
                (None, Some(right)) => right.clone(),
                (None, None) => YtDlpPreviewItem {
                    title: "Untitled".to_owned(),
                    duration_seconds: None,
                },
            }
        })
        .collect()
}

pub(crate) async fn run_ytdlp_preview_full_metadata(
    state: &AppState,
    url: &str,
    throttle: &YtDlpThrottleSettings,
) -> Result<Vec<YtDlpPreviewItem>, String> {
    let mut command = hidden_async_command(&state.ytdlp_path);
    command.args([
        "--dump-single-json",
        "--no-warnings",
        "--ignore-errors",
        "--playlist-end",
        "200",
    ]);
    let cookies_txt = ytdlp_cookies_path(&state);
    if cookies_txt.is_file() {
        command.arg("--cookies").arg(cookies_txt);
    }
    append_ytdlp_runtime_args(&mut command);
    append_ytdlp_throttle_args(&mut command, throttle);
    command
        .arg("--")
        .arg(url)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags_windows_hidden()
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(120), command.output())
        .await
        .map_err(|_| "URL inspection timed out.".to_owned())?
        .map_err(|error| format!("Could not start yt-dlp: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let metadata: Value = serde_json::from_str(stdout.trim()).map_err(|_| {
        if output.status.success() {
            "yt-dlp returned invalid metadata for this URL.".to_owned()
        } else {
            sanitize_ytdlp_error(&String::from_utf8_lossy(&output.stderr))
        }
    })?;
    let items = ytdlp_preview_items(&metadata);
    if items.is_empty() && !output.status.success() {
        return Err(sanitize_ytdlp_error(&String::from_utf8_lossy(
            &output.stderr,
        )));
    }
    Ok(items)
}

pub(crate) fn ytdlp_default_duration_seconds(mode: &str) -> u64 {
    if mode == "audio" { 240 } else { 600 }
}

pub(crate) fn ytdlp_estimated_bytes(metadata: &Value, mode: &str) -> (Option<u64>, bool) {
    if let Some(size) =
        json_u64(metadata, "filesize").or_else(|| json_u64(metadata, "filesize_approx"))
    {
        if size > 0 {
            return (Some(size), false);
        }
    }
    if let Some(entries) = metadata.get("entries").and_then(Value::as_array) {
        if !entries.is_empty() {
            let item_count = json_u64(metadata, "playlist_count")
                .unwrap_or(entries.len() as u64)
                .max(1);
            let mut total = 0_u64;
            let mut measured = 0_u64;
            let mut duration_sum = 0_u64;
            let mut approx = false;
            for entry in entries {
                if let Some(size) =
                    json_u64(entry, "filesize").or_else(|| json_u64(entry, "filesize_approx"))
                {
                    if size > 0 {
                        total = total.saturating_add(size);
                        measured += 1;
                        continue;
                    }
                }
                if let Some(duration) = ytdlp_entry_duration_seconds(entry) {
                    total =
                        total.saturating_add(duration.saturating_mul(ytdlp_bytes_per_second(mode)));
                    duration_sum = duration_sum.saturating_add(duration);
                    measured += 1;
                    approx = true;
                }
            }
            if measured > 0 {
                if measured < entries.len() as u64 {
                    let average_duration = duration_sum / measured.max(1);
                    let missing = entries.len() as u64 - measured;
                    total = total.saturating_add(
                        missing
                            .saturating_mul(
                                average_duration.max(ytdlp_default_duration_seconds(mode)),
                            )
                            .saturating_mul(ytdlp_bytes_per_second(mode)),
                    );
                    approx = true;
                }
                if item_count > entries.len() as u64 {
                    let average_item = total / entries.len().max(1) as u64;
                    total = average_item.saturating_mul(item_count);
                    approx = true;
                }
                return (Some(total), approx);
            }
            let default_duration = ytdlp_default_duration_seconds(mode);
            return (
                Some(
                    item_count
                        .saturating_mul(default_duration)
                        .saturating_mul(ytdlp_bytes_per_second(mode)),
                ),
                true,
            );
        }
    }
    if let Some(count) = json_u64(metadata, "playlist_count") {
        if count > 0 {
            let default_duration = ytdlp_default_duration_seconds(mode);
            return (
                Some(
                    count
                        .saturating_mul(default_duration)
                        .saturating_mul(ytdlp_bytes_per_second(mode)),
                ),
                true,
            );
        }
    }
    if let Some(duration) = json_u64(metadata, "duration") {
        return (
            Some(duration.saturating_mul(ytdlp_bytes_per_second(mode))),
            true,
        );
    }
    (None, false)
}

pub(crate) fn extract_ytdlp_youtube_ids(text: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for line in text.lines() {
        let Some(start) = line.find("[youtube] ") else {
            continue;
        };
        let rest = &line[start + "[youtube] ".len()..];
        let id = rest
            .split(|c: char| c == ':' || c.is_whitespace())
            .next()
            .unwrap_or("")
            .trim();
        if id.len() < 6
            || id.len() > 20
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            continue;
        }
        if !ids.iter().any(|existing| existing == id) {
            ids.push(id.to_owned());
        }
    }
    ids
}

pub(crate) fn ytdlp_line_is_noise(line: &str) -> bool {
    let lower = line.trim().to_ascii_lowercase();
    lower.is_empty()
        || lower.starts_with("warning:")
        || lower.starts_with("info:")
        || lower.contains("po token")
        || lower.contains("may yield http error 403")
}

pub(crate) fn sanitize_ytdlp_error(value: &str) -> String {
    let line = value
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !ytdlp_line_is_noise(line))
        .or_else(|| {
            value
                .lines()
                .rev()
                .map(str::trim)
                .find(|line| !line.is_empty())
        })
        .unwrap_or("yt-dlp could not process this URL.");
    let mut cleaned = line.replace(['\r', '\n'], " ");
    cleaned.truncate(cleaned.floor_char_boundary(500));
    cleaned
}

pub(crate) fn is_ytdlp_auth_or_cookie_error(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    if lower.contains("po token") || lower.contains("may yield http error 403") {
        return false;
    }
    lower.contains("private video")
        || lower.contains("sign in if you've been granted access")
        || lower.contains("cookies-from-browser")
        || lower.contains("cookies for the auth")
        || lower.contains("cookies are no longer valid")
        || lower.contains("rotated in the browser")
        || lower.contains("sign in to confirm")
        || lower.contains("bot verification")
        || lower.contains("members-only")
        || lower.contains("join this channel")
        || lower.contains("login required")
        || lower.contains("requires authentication")
        || lower.contains("rate-limited by youtube")
        || lower.contains("rate limit")
        || lower.contains("this content isn't available, try again later")
        || lower.contains("http error 403")
        || lower.contains("403: forbidden")
        || lower.contains("403 forbidden")
}

pub(crate) fn ytdlp_failure_message(detail: &str) -> String {
    let lower = detail.to_ascii_lowercase();
    let video_hint = extract_ytdlp_youtube_ids(detail)
        .into_iter()
        .next()
        .map(|id| format!(" [video {id}]"))
        .unwrap_or_default();
    if lower.contains("po token") || lower.contains("may yield http error 403") {
        format!(
            "Download failed:{video_hint} {detail} YouTube skipped some formats that need a PO token; this is usually not a cookies problem. Retry the download, or update yt-dlp if it keeps failing."
        )
    } else if is_ytdlp_auth_or_cookie_error(detail) {
        format!(
            "Download failed:{video_hint} {detail} YouTube requires account authentication. Please refresh or update YouTube cookies in Admin settings."
        )
    } else {
        let likely_rate_limit = lower.contains("rate limit")
            || lower.contains("too many requests")
            || lower.contains("http error 429")
            || lower.contains("http error 403")
            || lower.contains("unable to download");
        if likely_rate_limit {
            format!(
                "Download failed:{video_hint} {detail} Stop retrying for now and wait at least an hour before trying again — immediate retries often trigger stronger site limits."
            )
        } else {
            format!(
                "Download failed:{video_hint} {detail} Wait a while before retrying this download."
            )
        }
    }
}

pub(crate) fn is_ytdlp_403_or_forbidden(stderr: &str) -> bool {
    stderr.lines().any(|line| {
        if ytdlp_line_is_noise(line) {
            return false;
        }
        let lower = line.trim().to_ascii_lowercase();
        lower.contains("http error 403")
            || lower.contains("403: forbidden")
            || lower.contains("403 forbidden")
    })
}

pub(crate) async fn inspect_ytdlp_metadata(
    state: &AppState,
    user: &StoredUser,
    url: &str,
    destination_path: &str,
    mode: &str,
) -> Result<YtDlpInspection, (StatusCode, String)> {
    let log_url = sanitize_url_for_log(url);
    let result = inspect_ytdlp_metadata_inner(state, user, url, destination_path, mode).await;
    match &result {
        Ok(inspection) => {
            tracing::info!(
                event = "ytdlp_inspect_succeeded",
                user = %user.name,
                url = %log_url,
                destination = %inspection.destination_path,
                mode = %inspection.mode,
                extractor = %inspection.extractor,
                title = %inspection.title,
                item_count = ?inspection.item_count,
                "yt-dlp URL inspection succeeded"
            );
        }
        Err((status, message)) => {
            tracing::warn!(
                event = "ytdlp_inspect_failed",
                user = %user.name,
                url = %log_url,
                destination = %destination_path,
                mode = %mode,
                status = status.as_u16(),
                error = %message,
                "yt-dlp URL inspection failed"
            );
        }
    }
    result
}

pub(crate) async fn inspect_ytdlp_metadata_inner(
    state: &AppState,
    user: &StoredUser,
    url: &str,
    destination_path: &str,
    mode: &str,
) -> Result<YtDlpInspection, (StatusCode, String)> {
    let url = validate_public_download_url(url)
        .await
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
    let (destination_path, _) =
        validate_ytdlp_destination(state, user, destination_path, mode).await?;
    let status = state.ytdlp_tool.lock().await.clone();
    if !status.ready || !state.ytdlp_path.is_file() {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            status.error.unwrap_or_else(|| {
                "yt-dlp is still being installed. Try again shortly.".to_owned()
            }),
        ));
    }
    let throttle = read_ytdlp_settings(&state.ytdlp_settings_path).await;
    let initial_output = run_ytdlp_inspect(&state, &url, &throttle, true)
        .await
        .map_err(|message| {
            if message.contains("timed out") {
                (StatusCode::GATEWAY_TIMEOUT, message)
            } else {
                (StatusCode::BAD_GATEWAY, message)
            }
        })?;

    let inspected = match parse_ytdlp_inspect_metadata(&initial_output) {
        Ok(meta) => Ok(meta),
        Err((status, message)) => {
            let stderr_str = String::from_utf8_lossy(&initial_output.stderr).to_string();
            let mut resolved = None;
            // Fallback 1: Try without cookies (in case current cookies are rate-limited or expired for public videos)
            if let Ok(no_cookie_output) = run_ytdlp_inspect(&state, &url, &throttle, false).await {
                if let Ok(no_cookie_meta) = parse_ytdlp_inspect_metadata(&no_cookie_output) {
                    resolved = Some(Ok(no_cookie_meta));
                }
            }
            // Fallback 2: If still failing and it's an auth/cookie issue, auto-refresh cookies and retry
            if resolved.is_none()
                && (is_ytdlp_auth_or_cookie_error(&message)
                    || is_ytdlp_auth_or_cookie_error(&stderr_str))
            {
                let log_url = sanitize_url_for_log(&url);
                tracing::info!(url = %log_url, "yt-dlp inspection failed with auth/cookie error; attempting automatic cookie refresh from browser");
                if let Ok((browser, _)) = perform_ytdlp_cookie_extraction(state, None).await {
                    tracing::info!(url = %log_url, browser = %browser, "Auto-refreshed cookies from browser; retrying URL inspection");
                    if let Ok(retry_output) = run_ytdlp_inspect(&state, &url, &throttle, true).await
                    {
                        resolved = Some(parse_ytdlp_inspect_metadata(&retry_output));
                    }
                }
            }
            resolved.unwrap_or(Err((status, message)))
        }
    };

    let metadata = inspected.map_err(|(status, message)| {
        if status == StatusCode::UNPROCESSABLE_ENTITY {
            (
                status,
                ytdlp_inspect_error_message(&message, &url, user.is_admin),
            )
        } else {
            (status, message)
        }
    })?;
    let already_downloaded = state
        .ytdlp_archive
        .lock()
        .await
        .contains_video(&state.ytdlp_dir.join("archive.txt"), &metadata)
        .await
        .map_err(|error| {
            tracing::warn!(%error, "Could not read yt-dlp download archive");
            (StatusCode::SERVICE_UNAVAILABLE, "Could not check download history. Try again shortly.".to_owned())
        })?;
    if already_downloaded {
        return Err((StatusCode::CONFLICT, "This video has already been downloaded.".to_owned()));
    }
    let title = metadata
        .get("title")
        .or_else(|| metadata.get("playlist_title"))
        .and_then(Value::as_str)
        .unwrap_or("Server download")
        .chars()
        .take(240)
        .collect();
    let extractor = metadata
        .get("extractor_key")
        .or_else(|| metadata.get("extractor"))
        .and_then(Value::as_str)
        .unwrap_or("Generic")
        .chars()
        .take(80)
        .collect();
    let item_count = json_u64(&metadata, "playlist_count")
        .or_else(|| {
            metadata
                .get("entries")
                .and_then(Value::as_array)
                .map(|entries| entries.len() as u64)
        })
        .or(Some(1));
    let (estimated_bytes, estimated_bytes_is_approx) = ytdlp_estimated_bytes(&metadata, mode);
    let mut preview_items = ytdlp_preview_items(&metadata);
    if item_count.unwrap_or(0) > 1 {
        let fetched = fetch_ytdlp_preview_items(state, &url, &throttle).await;
        preview_items = merge_ytdlp_preview_items(preview_items, fetched);
    }
    let _guard = state.persistence_lock.lock().await;
    let mut ledger = read_storage_ledger(&state.storage_path).await;
    reconcile_storage_ledger(state, &mut ledger).await;
    let quota = storage_quota_response(user, &ledger);
    Ok(YtDlpInspection {
        title,
        extractor,
        item_count,
        estimated_bytes,
        estimated_bytes_is_approx,
        preview_items,
        mode: mode.to_owned(),
        destination_path,
        quota,
    })
}

pub(crate) async fn inspect_ytdlp_download(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<YtDlpInspectRequest>,
) -> Result<Json<YtDlpInspection>, (StatusCode, Json<Value>)> {
    let user = authenticated_user(&state, &headers).await.ok_or_else(|| {
        (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "message": "Sign in to inspect a URL." })),
        )
    })?;
    inspect_ytdlp_metadata(
        &state,
        &user,
        &request.url,
        &request.destination_path,
        &request.mode,
    )
    .await
    .map(Json)
    .map_err(|(status, message)| (status, Json(serde_json::json!({ "message": message }))))
}

pub(crate) async fn queue_ytdlp_download(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<YtDlpQueueRequest>,
) -> Result<(StatusCode, Json<YtDlpJob>), (StatusCode, Json<Value>)> {
    let user = authenticated_user(&state, &headers).await.ok_or_else(|| {
        (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "message": "Sign in to queue a download." })),
        )
    })?;
    let url = validate_public_download_url(&request.url)
        .await
        .map_err(|message| {
            tracing::warn!(
                event = "ytdlp_download_rejected",
                user = %user.name,
                url = %sanitize_url_for_log(&request.url),
                error = %message,
                "yt-dlp download rejected"
            );
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "message": message })),
            )
        })?;
    let inspection = inspect_ytdlp_metadata(
        &state,
        &user,
        &url,
        &request.destination_path,
        &request.mode,
    )
    .await
    .map_err(|(status, message)| (status, Json(serde_json::json!({ "message": message }))))?;
    if request.playlist_id.is_some() && request.new_playlist_name.is_some() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(
                serde_json::json!({ "message": "Choose either an existing playlist or a new playlist name, not both." }),
            ),
        ));
    }
    if request.folder_path.is_some() && request.new_folder_name.is_some() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(
                serde_json::json!({ "message": "Choose either an existing folder or a new folder name, not both." }),
            ),
        ));
    }
    let tags = if request.tags.is_empty() {
        Vec::new()
    } else {
        normalize_tags(request.tags.clone())
            .ok_or_else(|| {
                (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "message": "One or more tags are invalid." })),
                )
            })?
            .into_iter()
            .collect()
    };
    let playlist_id = request
        .playlist_id
        .as_ref()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let new_playlist_name = request
        .new_playlist_name
        .as_ref()
        .and_then(|value| clean_playlist_name(value));
    let folder_path = request
        .folder_path
        .as_ref()
        .map(|value| value.trim().replace('\\', "/"))
        .filter(|value| !value.is_empty());
    let new_folder_name = request
        .new_folder_name
        .as_ref()
        .and_then(|value| clean_folder_name(value));
    if request.playlist_id.is_some() && playlist_id.is_none() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "message": "Choose a playlist to add downloads to." })),
        ));
    }
    if request.new_playlist_name.is_some() && new_playlist_name.is_none() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "message": "Enter a valid playlist name." })),
        ));
    }
    if request.folder_path.is_some() && folder_path.is_none() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "message": "Choose a folder to download into." })),
        ));
    }
    if request.new_folder_name.is_some() && new_folder_name.is_none() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "message": "Enter a valid folder name." })),
        ));
    }
    if let Some(path) = folder_path.as_ref() {
        if !safe_relative_path(path) {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "message": "The selected folder path is invalid." })),
            ));
        }
        let destination = inspection.destination_path.trim().replace('\\', "/");
        if path.as_str() != destination && !path.starts_with(&format!("{destination}/")) {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(
                    serde_json::json!({ "message": "The selected folder must be inside the destination library." }),
                ),
            ));
        }
        let folder = state.library_root.join(path);
        if !folder.is_dir() {
            return Err((
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "message": "The selected folder no longer exists." })),
            ));
        }
    }
    if playlist_id.is_some() || new_playlist_name.is_some() {
        let _guard = state.persistence_lock.lock().await;
        let states = read_user_states_shared(&state.user_state_path).await;
        let user_state = states.users.get(&user.id);
        if let Some(id) = playlist_id.as_ref() {
            let exists = user_state.is_some_and(|state| state.playlists.contains_key(id));
            drop(_guard);
            if !exists {
                return Err((
                    StatusCode::NOT_FOUND,
                    Json(
                        serde_json::json!({ "message": "The selected playlist no longer exists." }),
                    ),
                ));
            }
        } else {
            drop(_guard);
        }
    }
    let id = uuid::Uuid::new_v4().to_string();
    let now = unix_now();
    let mut job = YtDlpJob {
        id: id.clone(),
        user_id: user.id,
        user_name: user.name.clone(),
        url,
        destination_path: inspection.destination_path,
        mode: inspection.mode,
        title: inspection.title,
        extractor: inspection.extractor,
        item_count: inspection.item_count,
        estimated_bytes: inspection.estimated_bytes,
        reserved_bytes: 0,
        downloaded_bytes: 0,
        progress: 0.0,
        speed: None,
        eta: None,
        current_item: None,
        status: "queued".to_owned(),
        error: None,
        created_at: now,
        updated_at: now,
        process_pid: None,
        cancel_requested: false,
        tags,
        favorite: request.favorite,
        playlist_id,
        new_playlist_name,
        folder_path,
        new_folder_name,
        cookie_refresh_attempted: false,
    };
    {
        let _guard = state.persistence_lock.lock().await;
        let mut ledger = read_storage_ledger(&state.storage_path).await;
        reconcile_storage_ledger(&state, &mut ledger).await;
        let original_ledger = ledger.clone();
        let quota = storage_quota_response(&user, &ledger);
        let reserve = inspection
            .estimated_bytes
            .unwrap_or_else(|| quota.available_bytes.unwrap_or(0));
        if storage_quota_limit(&user).is_some() && reserve == 0 {
            return Err((
                StatusCode::INSUFFICIENT_STORAGE,
                Json(serde_json::json!({ "message": "Your server storage quota is full." })),
            ));
        }
        if !reserve_storage(&mut ledger, &user, &id, "yt-dlp", reserve) {
            return Err((
                StatusCode::INSUFFICIENT_STORAGE,
                Json(
                    serde_json::json!({ "message": "This download would exceed your server storage quota." }),
                ),
            ));
        }
        job.reserved_bytes = reserve;
        let mut jobs = read_ytdlp_jobs(&state.download_jobs_path).await;
        jobs.jobs.push(job.clone());
        write_reserved_ytdlp_jobs(&state.storage_path, &state.download_jobs_path, &original_ledger, &ledger, &jobs)
            .await.map_err(|status| (status, Json(serde_json::json!({ "message": "Could not save the download job and its storage reservation." }))))?;
    }
    state.ytdlp_notify.notify_one();
    tracing::info!(event = "ytdlp_download_queued", user = %user.name, job_id = %job.id, url = %sanitize_url_for_log(&job.url), title = %job.title, destination = %job.destination_path, mode = %job.mode, extractor = %job.extractor, "yt-dlp job queued");
    Ok((StatusCode::ACCEPTED, Json(job)))
}

pub(crate) async fn write_reserved_ytdlp_jobs(
    storage_path: &Path,
    jobs_path: &Path,
    previous: &StorageLedger,
    reserved: &StorageLedger,
    jobs: &YtDlpJobs,
) -> Result<(), StatusCode> {
    write_storage_ledger(storage_path, reserved).await?;
    if let Err(problem) = write_ytdlp_jobs(jobs_path, jobs).await {
        write_storage_ledger(storage_path, previous).await?;
        return Err(problem);
    }
    Ok(())
}

pub(crate) async fn clean_orphaned_ytdlp_staging(state: &AppState, active_job_ids: &[String]) {
    if let Ok(mut entries) = tokio::fs::read_dir(&state.ytdlp_staging_dir).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            let file_name = entry.file_name();
            let name = file_name.to_string_lossy();
            if !active_job_ids.iter().any(|id| id == &*name) {
                let path = entry.path();
                if let Ok(file_type) = entry.file_type().await {
                    if file_type.is_dir() {
                        let _ = tokio::fs::remove_dir_all(&path).await;
                    } else {
                        let _ = tokio::fs::remove_file(&path).await;
                    }
                }
            }
        }
    }
}

pub(crate) async fn reconcile_ytdlp_jobs(state: &AppState) -> YtDlpJobs {
    let mut jobs = read_ytdlp_jobs(&state.download_jobs_path).await;
    let original_count = jobs.jobs.len();
    jobs.jobs
        .retain(|job| job.status != "complete" && job.status != "completed");
    if jobs.jobs.len() != original_count {
        let _ = write_ytdlp_jobs(&state.download_jobs_path, &jobs).await;
    }
    let mut dead_jobs = Vec::new();
    let mut modified = false;

    for job in &mut jobs.jobs {
        if job.status == "running" {
            let is_alive = job.process_pid.is_some_and(is_pid_alive);
            if !is_alive {
                dead_jobs.push((job.id.clone(), job.process_pid));
            } else {
                let staging = state.ytdlp_staging_dir.join(&job.id);
                if read_ytdlp_log_progress(&staging, job).await {
                    modified = true;
                }
                if let Some(eta) = estimate_playlist_eta(&staging, job) {
                    if job.eta.as_ref() != Some(&eta) {
                        job.eta = Some(eta);
                        modified = true;
                    }
                }
            }
        }
    }

    if modified {
        let _ = write_ytdlp_jobs(&state.download_jobs_path, &jobs).await;
    }

    for (job_id, pid) in dead_jobs {
        finalize_ytdlp_job(state, &job_id, pid).await;
    }

    let current_jobs = read_ytdlp_jobs(&state.download_jobs_path).await;
    let active_ids: Vec<String> = current_jobs.jobs.iter().map(|j| j.id.clone()).collect();
    clean_orphaned_ytdlp_staging(state, &active_ids).await;

    current_jobs
}

pub(crate) async fn ytdlp_jobs(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<YtDlpJob>>, StatusCode> {
    let user = authenticated_user(&state, &headers)
        .await
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let mut jobs = read_ytdlp_jobs(&state.download_jobs_path).await.jobs;
    jobs.retain(|job| job.status != "complete" && job.status != "completed");
    if !user.is_admin {
        jobs.retain(|job| job.user_id == user.id);
    }
    jobs.sort_by(|left, right| right.created_at.cmp(&left.created_at));
    Ok(Json(jobs))
}

pub(crate) async fn refresh_ytdlp_jobs(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<YtDlpJob>>, StatusCode> {
    let user = authenticated_user(&state, &headers)
        .await
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let mut jobs = reconcile_ytdlp_jobs(&state).await.jobs;
    jobs.retain(|job| job.status != "complete" && job.status != "completed");
    if !user.is_admin {
        jobs.retain(|job| job.user_id == user.id);
    }
    jobs.sort_by(|left, right| right.created_at.cmp(&left.created_at));
    Ok(Json(jobs))
}

pub(crate) async fn control_ytdlp_download(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Json(request): Json<YtDlpControlRequest>,
) -> Result<Json<YtDlpJob>, (StatusCode, Json<Value>)> {
    let user = authenticated_user(&state, &headers).await.ok_or_else(|| {
        (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "message": "Sign in to control downloads." })),
        )
    })?;
    let _guard = state.persistence_lock.lock().await;
    let mut jobs = read_ytdlp_jobs(&state.download_jobs_path).await;
    let job = jobs
        .jobs
        .iter_mut()
        .find(|job| job.id == id)
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "message": "Download job not found." })),
            )
        })?;
    if !user.is_admin && job.user_id != user.id {
        return Err((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "message": "You cannot control this download." })),
        ));
    }
    match request.action.as_str() {
        "cancel" => {
            job.cancel_requested = true;
            if let Some(pid) = job.process_pid {
                kill_pid_tree(pid).await;
            }
            let mut ledger = read_storage_ledger(&state.storage_path).await;
            release_storage_reservation(&mut ledger, &job.id);
            let _ = write_storage_ledger(&state.storage_path, &ledger).await;
            let _ = tokio::fs::remove_dir_all(state.ytdlp_staging_dir.join(&job.id)).await;
            if job.status != "running" {
                let response = job.clone();
                jobs.jobs.retain(|j| j.id != id);
                write_ytdlp_jobs(&state.download_jobs_path, &jobs)
                    .await
                    .map_err(|status| {
                        (
                            status,
                            Json(serde_json::json!({ "message": "Could not update the job." })),
                        )
                    })?;
                state.ytdlp_notify.notify_one();
                return Ok(Json(response));
            }
        }
        "interrupt"
            if !matches!(
                job.status.as_str(),
                "complete" | "cancelled" | "interrupted"
            ) =>
        {
            job.status = "interrupted".to_owned();
            job.cancel_requested = false;
            if job.error.is_none() {
                job.error = Some("Download was interrupted.".to_owned());
            }
            if let Some(pid) = job.process_pid {
                kill_pid_tree(pid).await;
            }
            if job.process_pid.is_none() {
                let mut ledger = read_storage_ledger(&state.storage_path).await;
                release_storage_reservation(&mut ledger, &job.id);
                let _ = write_storage_ledger(&state.storage_path, &ledger).await;
                job.reserved_bytes = 0;
            }
        }
        "refresh_cookies_and_retry" | "retry"
            if matches!(job.status.as_str(), "failed" | "interrupted" | "complete") =>
        {
            if request.action == "refresh_cookies_and_retry"
                || is_ytdlp_auth_or_cookie_error(job.error.as_deref().unwrap_or(""))
            {
                let state_clone = state.clone();
                tokio::spawn(async move {
                    let _ = perform_ytdlp_cookie_extraction(&state_clone, None).await;
                });
            }
            let mut ledger = read_storage_ledger(&state.storage_path).await;
            if !ledger
                .reservations
                .iter()
                .any(|reservation| reservation.id == job.id)
            {
                let owner = read_users(&state.users_path)
                    .await
                    .into_iter()
                    .find(|owner| owner.id == job.user_id)
                    .ok_or_else(|| {
                        (
                            StatusCode::CONFLICT,
                            Json(
                                serde_json::json!({ "message": "The job owner no longer exists." }),
                            ),
                        )
                    })?;
                reconcile_storage_ledger(&state, &mut ledger).await;
                let quota = storage_quota_response(&owner, &ledger);
                let bytes = job
                    .estimated_bytes
                    .unwrap_or_else(|| quota.available_bytes.unwrap_or(0));
                if storage_quota_limit(&owner).is_some() && bytes == 0
                    || !reserve_storage(&mut ledger, &owner, &job.id, "yt-dlp", bytes)
                {
                    return Err((
                        StatusCode::INSUFFICIENT_STORAGE,
                        Json(
                            serde_json::json!({ "message": "There is not enough quota to retry this download." }),
                        ),
                    ));
                }
                write_storage_ledger(&state.storage_path, &ledger)
                    .await
                    .map_err(|status| (status, Json(serde_json::json!({ "message": "Could not reserve storage for the retry." }))))?;
                job.reserved_bytes = bytes;
            }
            job.status = "queued".to_owned();
            job.cancel_requested = false;
            job.error = None;
            job.cookie_refresh_attempted = false;
        }
        "refresh" => {
            if job.status == "running" {
                let is_alive = job.process_pid.is_some_and(is_pid_alive);
                if !is_alive {
                    let pid = job.process_pid;
                    let job_id = job.id.clone();
                    drop(_guard);
                    finalize_ytdlp_job(&state, &job_id, pid).await;
                    let refreshed_jobs = read_ytdlp_jobs(&state.download_jobs_path).await;
                    if let Some(refreshed) = refreshed_jobs.jobs.into_iter().find(|j| j.id == id) {
                        return Ok(Json(refreshed));
                    }
                    return Err((
                        StatusCode::NOT_FOUND,
                        Json(serde_json::json!({ "message": "Job not found after refresh." })),
                    ));
                } else {
                    let staging = state.ytdlp_staging_dir.join(&id);
                    read_ytdlp_log_progress(&staging, job).await;
                    if let Some(eta) = estimate_playlist_eta(&staging, job) {
                        job.eta = Some(eta);
                    }
                }
            }
        }
        _ => {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "message": "This action is not available for the job." })),
            ));
        }
    }
    job.updated_at = unix_now();
    let response = job.clone();
    write_ytdlp_jobs(&state.download_jobs_path, &jobs)
        .await
        .map_err(|status| {
            (
                status,
                Json(serde_json::json!({ "message": "Could not update the job." })),
            )
        })?;
    state.ytdlp_notify.notify_one();
    tracing::info!(event = "ytdlp_download_control", user = %user.name, job_id = %response.id, url = %sanitize_url_for_log(&response.url), action = %request.action, status = %response.status, "yt-dlp download controlled");
    Ok(Json(response))
}

pub(crate) async fn update_ytdlp_job(
    state: &AppState,
    id: &str,
    update: impl FnOnce(&mut YtDlpJob),
) -> Result<YtDlpJob, StatusCode> {
    let _guard = state.persistence_lock.lock().await;
    let mut jobs = read_ytdlp_jobs(&state.download_jobs_path).await;
    let job = jobs
        .jobs
        .iter_mut()
        .find(|job| job.id == id)
        .ok_or(StatusCode::NOT_FOUND)?;
    update(job);
    job.updated_at = unix_now();
    let response = job.clone();
    write_ytdlp_jobs(&state.download_jobs_path, &jobs).await?;
    Ok(response)
}

pub(crate) async fn remove_ytdlp_job(state: &AppState, id: &str) -> Result<(), StatusCode> {
    let _guard = state.persistence_lock.lock().await;
    let mut jobs = read_ytdlp_jobs(&state.download_jobs_path).await;
    jobs.jobs.retain(|job| job.id != id);
    write_ytdlp_jobs(&state.download_jobs_path, &jobs).await
}

pub(crate) fn staging_directory_size(path: &Path) -> u64 {
    WalkDir::new(path)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file())
        .filter_map(|entry| entry.metadata().ok())
        .fold(0_u64, |total, metadata| {
            total.saturating_add(metadata.len())
        })
}

pub(crate) async fn ensure_ytdlp_reservation(
    state: &AppState,
    job: &YtDlpJob,
    bytes: u64,
) -> Result<(), String> {
    if bytes <= job.reserved_bytes {
        return Ok(());
    }
    let _guard = state.persistence_lock.lock().await;
    let users = read_users(&state.users_path).await;
    let user = users
        .iter()
        .find(|user| user.id == job.user_id)
        .ok_or_else(|| "The job owner no longer exists.".to_owned())?;
    if job.reserved_bytes == 0 && storage_quota_limit(user).is_none() {
        return Ok(());
    }
    let mut ledger = read_storage_ledger(&state.storage_path).await;
    if !ledger.reservations.iter().any(|reservation| reservation.id == job.id) {
        return Err("The job storage reservation is missing.".to_owned());
    }
    if !reserve_storage(&mut ledger, user, &job.id, "yt-dlp", bytes) {
        return Err("This download reached your server storage quota.".to_owned());
    }
    write_storage_ledger(&state.storage_path, &ledger)
        .await
        .map_err(|_| "Could not expand the storage reservation.".to_owned())
}

pub(crate) async fn read_ytdlp_log_progress(staging: &Path, job: &mut YtDlpJob) -> bool {
    let stdout_path = staging.join("stdout.log");
    let Ok(bytes) = tokio::fs::read(&stdout_path).await else {
        return false;
    };
    let content = String::from_utf8_lossy(&bytes);
    for line in content.lines().rev() {
        let line = line.trim();
        if let Some(progress) = line.strip_prefix("TMS_PROGRESS|") {
            let fields = progress.splitn(6, '|').collect::<Vec<_>>();
            let downloaded = fields
                .first()
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(job.downloaded_bytes);
            let total = fields.get(1).and_then(|value| value.parse::<u64>().ok());
            let speed = fields
                .get(2)
                .filter(|value| **value != "NA")
                .map(|value| (*value).to_owned());
            let eta = fields
                .get(3)
                .filter(|value| **value != "NA")
                .map(|value| (*value).to_owned());
            let playlist_index = fields.get(4).and_then(|value| value.parse::<u32>().ok());
            let title = fields
                .get(5)
                .filter(|value| **value != "NA")
                .map(|value| (*value).chars().take(240).collect::<String>());
            let file_progress = total
                .filter(|total| *total > 0)
                .map(|total| downloaded as f64 / total as f64)
                .unwrap_or(0.0)
                .clamp(0.0, 1.0);
            if let (Some(index), Some(item_count)) = (playlist_index, job.item_count) {
                if item_count > 0 {
                    job.progress = ((index.saturating_sub(1) as f64 + file_progress)
                        / item_count as f64)
                        .clamp(0.0, 0.999);
                } else {
                    job.progress = file_progress.clamp(0.0, 0.999);
                }
            } else {
                job.progress = file_progress.clamp(0.0, 0.999);
            }
            job.downloaded_bytes = downloaded;
            job.speed = speed;
            job.eta = eta;
            job.current_item = title;
            return true;
        }

        // Fallback for playlist scanning when items are skipped via download archive
        if let Some(archive_match) = line.strip_prefix("[download] ") {
            if let Some((_, title_and_suffix)) = archive_match.split_once(": ") {
                if let Some(title) =
                    title_and_suffix.strip_suffix(" has already been recorded in the archive")
                {
                    job.current_item = Some(title.chars().take(240).collect());
                    return true;
                }
            } else if let Some(item_info) = archive_match.strip_prefix("Downloading item ") {
                if let Some((current_str, total_str)) = item_info.split_once(" of ") {
                    if let (Ok(cur), Ok(tot)) = (
                        current_str.trim().parse::<u64>(),
                        total_str.trim().parse::<u64>(),
                    ) {
                        if tot > 0 {
                            job.progress =
                                (cur.saturating_sub(1) as f64 / tot as f64).clamp(0.0, 0.999);
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

#[derive(Clone, Debug)]
pub(crate) struct PlaylistStats {
    pub(crate) eta: String,
    pub(crate) eta_seconds: u64,
    pub(crate) avg_item_seconds: u64,
}

pub(crate) fn estimate_playlist_stats(staging: &Path, job: &YtDlpJob) -> Option<PlaylistStats> {
    let item_count = job.item_count?;
    if item_count <= 1 {
        return None;
    }
    let mut files = Vec::new();
    for entry in WalkDir::new(staging)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
    {
        if entry.file_type().is_file() {
            let name = entry.file_name().to_string_lossy();
            if name == "stdout.log"
                || name == "stderr.log"
                || name == ".archive.txt"
                || name.ends_with(".part")
                || name.ends_with(".ytdl")
            {
                continue;
            }
            if let Ok(metadata) = entry.metadata() {
                if let Ok(modified) = metadata.modified() {
                    files.push(modified);
                }
            }
        }
    }
    if files.len() < 2 {
        return None;
    }
    files.sort();
    let first = *files.first()?;
    let last = *files.last()?;
    let duration = last.duration_since(first).ok()?;
    let count = files.len() as f64;
    let avg_seconds = duration.as_secs_f64() / (count - 1.0);
    if avg_seconds <= 0.0 {
        return None;
    }
    let completed_items = count;
    let remaining_items = (item_count as f64 - completed_items).max(0.0);
    let remaining_seconds = (remaining_items * avg_seconds) as u64;

    let days = remaining_seconds / 86400;
    let hours = (remaining_seconds % 86400) / 3600;
    let minutes = (remaining_seconds % 3600) / 60;
    let seconds = remaining_seconds % 60;

    let mut formatted = String::new();
    if days > 0 {
        formatted.push_str(&format!("{days}d "));
    }
    if hours > 0 {
        formatted.push_str(&format!("{hours}h "));
    }
    if minutes > 0 || hours > 0 {
        formatted.push_str(&format!("{minutes}m "));
    }
    formatted.push_str(&format!("{seconds}s"));
    Some(PlaylistStats {
        eta: formatted,
        eta_seconds: remaining_seconds,
        avg_item_seconds: avg_seconds.round() as u64,
    })
}

pub(crate) fn estimate_playlist_eta(staging: &Path, job: &YtDlpJob) -> Option<String> {
    estimate_playlist_stats(staging, job).map(|stats| stats.eta)
}

pub(crate) async fn read_ytdlp_recent_stderr(staging: &Path) -> String {
    let stderr_path = staging.join("stderr.log");
    if let Ok(bytes) = tokio::fs::read(&stderr_path).await {
        let content = String::from_utf8_lossy(&bytes);
        let lines = content
            .lines()
            .filter(|line| !line.trim().is_empty())
            .collect::<Vec<_>>();
        let start = lines.len().saturating_sub(20);
        lines[start..].join("\n")
    } else {
        String::new()
    }
}

pub(crate) async fn spawn_detached_ytdlp_process(
    state: &AppState,
    job: &YtDlpJob,
    staging: &Path,
) -> Result<u32, String> {
    tokio::fs::create_dir_all(staging)
        .await
        .map_err(|e| format!("Could not create download staging directory: {e}"))?;

    let stdout_path = staging.join("stdout.log");
    let stderr_path = staging.join("stderr.log");

    let stdout_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&stdout_path)
        .map_err(|e| format!("Could not open stdout log: {e}"))?;
    let stderr_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&stderr_path)
        .map_err(|e| format!("Could not open stderr log: {e}"))?;

    let throttle = read_ytdlp_settings(&state.ytdlp_settings_path).await;
    let output_template = "%(playlist_title|Single downloads).100B/%(title).160B.%(ext)s";
    let progress_template = "download:TMS_PROGRESS|%(progress.downloaded_bytes)s|%(progress.total_bytes,progress.total_bytes_estimate)s|%(progress.speed)s|%(progress.eta)s|%(info.playlist_index)s|%(info.title)s";

    let mut command = hidden_async_command(&state.ytdlp_path);
    command
        .arg("--paths")
        .arg(staging)
        .arg("--output")
        .arg(output_template)
        .arg("--download-archive")
        .arg(state.ytdlp_dir.join("archive.txt"))
        .args([
            "--continue",
            "--no-overwrites",
            "--windows-filenames",
            "--trim-filenames",
            "180",
            "--newline",
            "--progress-template",
            progress_template,
            "--embed-metadata",
            "--retries",
            "3",
            "--fragment-retries",
            "3",
            "--extractor-retries",
            "2",
        ]);
    if job.item_count.unwrap_or(1) > 1 {
        command.arg("--no-abort-on-error");
    } else {
        command.arg("--abort-on-error");
    }
    if state.ffmpeg_path.is_file() {
        command.arg("--ffmpeg-location").arg(&state.ffmpeg_path);
    }
    let cookies_txt = ytdlp_cookies_path(&state);
    if cookies_txt.is_file() {
        command.arg("--cookies").arg(cookies_txt);
    }
    if job.mode == "audio" {
        command.args(["--extract-audio", "--format", "bestaudio/best"]);
    }
    append_ytdlp_runtime_args(&mut command);
    append_ytdlp_throttle_args(&mut command, &throttle);
    command
        .arg("--")
        .arg(&job.url)
        .stdin(std::process::Stdio::null())
        .stdout(stdout_file)
        .stderr(stderr_file);

    #[cfg(windows)]
    {
        command.creation_flags(0x08000000 | 0x00000200);
    }

    let child = command
        .spawn()
        .map_err(|e| format!("Could not start yt-dlp: {e}"))?;
    let pid = child
        .id()
        .ok_or_else(|| "Could not obtain process ID for yt-dlp".to_owned())?;
    Ok(pid)
}

pub(crate) async fn finalize_ytdlp_job(state: &AppState, job_id: &str, pid: Option<u32>) {
    let staging = state.ytdlp_staging_dir.join(job_id);
    let job_opt = {
        let jobs = read_ytdlp_jobs(&state.download_jobs_path).await;
        jobs.jobs.into_iter().find(|j| j.id == job_id)
    };
    let Some(job) = job_opt else {
        return;
    };

    let stderr = read_ytdlp_recent_stderr(&staging).await;
    let sanitized_err = sanitize_ytdlp_error(&stderr);
    let run_error =
        if !sanitized_err.is_empty() && sanitized_err != "yt-dlp could not process this URL." {
            Some(ytdlp_failure_message(&sanitized_err))
        } else {
            None
        };

    match publish_ytdlp_job(state, &job, &staging).await {
        Ok(files) => {
            let _guard = state.persistence_lock.lock().await;
            let mut ledger = read_storage_ledger(&state.storage_path).await;
            finalize_storage_reservation(
                &mut ledger,
                &job.id,
                job.user_id,
                "yt-dlp",
                Some(&job.id),
                &files,
            );
            if write_storage_ledger(&state.storage_path, &ledger)
                .await
                .is_err()
            {
                drop(_guard);
                for (path, _) in &files {
                    let _ = tokio::fs::remove_file(state.library_root.join(path)).await;
                }
                release_persisted_reservation(state, &job.id).await;
                let _ = update_ytdlp_job(state, &job.id, |saved| {
                    saved.status = "failed".to_owned();
                    saved.error = Some(
                        "Media downloaded, but storage accounting could not be saved.".to_owned(),
                    );
                    saved.reserved_bytes = 0;
                    saved.process_pid = None;
                })
                .await;
                tracing::error!(
                    job_id = %job.id,
                    user = %job.user_name,
                    url = %sanitize_url_for_log(&job.url),
                    pid = ?pid,
                    reason = "storage_accounting",
                    "yt-dlp download failed after media was retrieved"
                );
                return;
            }
            drop(_guard);
            let _ = tokio::fs::remove_dir_all(&staging).await;
            let total = files
                .iter()
                .fold(0_u64, |sum, (_, bytes)| sum.saturating_add(*bytes));
            let published_paths = files
                .iter()
                .map(|(path, _)| path.clone())
                .collect::<Vec<_>>();
            if let Err(message) = apply_ytdlp_organization(
                state,
                job.user_id,
                &published_paths,
                job.tags.clone(),
                job.playlist_id.clone(),
                job.new_playlist_name.clone(),
                job.favorite,
            )
            .await
            {
                for path in &published_paths {
                    let _ = tokio::fs::remove_file(state.library_root.join(path)).await;
                }
                // The reservation already became an allocation above; without
                // this the deleted files would keep using the owner's quota.
                release_job_storage(state, &job.id).await;
                let _ = update_ytdlp_job(state, &job.id, |saved| {
                    saved.status = "failed".to_owned();
                    saved.error = Some(message);
                    saved.reserved_bytes = 0;
                    saved.process_pid = None;
                })
                .await;
                tracing::error!(
                    job_id = %job.id,
                    user = %job.user_name,
                    url = %sanitize_url_for_log(&job.url),
                    pid = ?pid,
                    reason = "post_download_organization",
                    "yt-dlp download failed while organizing output"
                );
                return;
            }
            let was_interrupted = job.status == "interrupted";
            let is_incomplete = job
                .item_count
                .is_some_and(|count| count > 1 && (files.len() as u64) < count);
            let partial_notice = if (was_interrupted || is_incomplete) && run_error.is_none() {
                if let Some(count) = job.item_count {
                    Some(format!(
                        "Saved {} of {} item(s). Download interrupted.",
                        files.len(),
                        count
                    ))
                } else {
                    Some(format!(
                        "Saved {} item(s). Download interrupted.",
                        files.len()
                    ))
                }
            } else {
                run_error.as_ref().map(|error| {
                    format!(
                        "Saved {} item(s). Some items were skipped: {error}",
                        files.len()
                    )
                })
            };
            if let Some(notice) = partial_notice.as_ref() {
                tracing::warn!(
                    job_id = %job.id,
                    url = %sanitize_url_for_log(&job.url),
                    files = files.len(),
                    detail = %notice,
                    "yt-dlp job completed with skipped items"
                );
            }
            let is_partial = partial_notice.is_some();
            if is_partial || was_interrupted || is_incomplete {
                let _ = update_ytdlp_job(state, &job.id, |saved| {
                    saved.status = "interrupted".to_owned();
                    saved.progress = (files.len() as f64
                        / job.item_count.unwrap_or(files.len() as u64) as f64)
                        .clamp(0.0, 0.999);
                    saved.downloaded_bytes = total;
                    saved.reserved_bytes = 0;
                    saved.speed = None;
                    saved.eta = None;
                    saved.error = partial_notice.clone().or_else(|| saved.error.clone());
                    saved.process_pid = None;
                })
                .await;
            } else {
                let _ = remove_ytdlp_job(state, &job.id).await;
            }
            let _ = tokio::fs::remove_dir_all(&staging).await;
            tracing::info!(
                event = "ytdlp_download_completed",
                user = %job.user_name,
                job_id = %job.id,
                url = %sanitize_url_for_log(&job.url),
                pid = ?pid,
                files = files.len(),
                bytes = total,
                "Independent yt-dlp job completed"
            );
        }
        Err(message) => {
            let was_interrupted = job.status == "interrupted";
            let final_err = if was_interrupted {
                job.error
                    .clone()
                    .unwrap_or_else(|| "Download was interrupted.".to_owned())
            } else {
                run_error.clone().unwrap_or(message.clone())
            };

            // Empty output alone does not prove success: require an actual archive skip.
            let stdout = tokio::fs::read_to_string(staging.join("stdout.log"))
                .await
                .unwrap_or_default();
            if message == "yt-dlp finished without producing supported media files."
                && ytdlp_archive::has_archive_skip(&stdout)
                && run_error.is_none()
                && !was_interrupted
                && !is_ytdlp_auth_or_cookie_error(&stderr)
            {
                let _ = tokio::fs::remove_dir_all(&staging).await;
                release_persisted_reservation(state, &job.id).await;
                let _ = remove_ytdlp_job(state, &job.id).await;
                tracing::info!(
                    event = "ytdlp_download_completed",
                    user = %job.user_name,
                    job_id = %job.id,
                    url = %sanitize_url_for_log(&job.url),
                    pid = ?pid,
                    "yt-dlp playlist sync completed (all available tracks downloaded)"
                );
                return;
            }

            // Auto-refresh cookies if auth/cookie error and not already attempted
            if !was_interrupted
                && !job.cookie_refresh_attempted
                && (is_ytdlp_auth_or_cookie_error(&final_err)
                    || is_ytdlp_auth_or_cookie_error(&stderr))
            {
                let log_url = sanitize_url_for_log(&job.url);
                tracing::info!(job_id = %job.id, url = %log_url, "yt-dlp job failed with auth/cookie error; attempting automatic cookie refresh");
                if let Ok((browser, _)) = perform_ytdlp_cookie_extraction(state, None).await {
                    tracing::info!(job_id = %job.id, url = %log_url, browser = %browser, "Auto-refreshed cookies from browser; requeuing download job");
                    let _ = tokio::fs::remove_dir_all(&staging).await;
                    let _ = update_ytdlp_job(state, &job.id, |saved| {
                        saved.status = "queued".to_owned();
                        saved.error = None;
                        saved.process_pid = None;
                        saved.cookie_refresh_attempted = true;
                    })
                    .await;
                    state.ytdlp_notify.notify_one();
                    return;
                }
            }

            let video_ids = extract_ytdlp_youtube_ids(&stderr);
            let _ = tokio::fs::remove_dir_all(&staging).await;
            release_persisted_reservation(state, &job.id).await;
            let _ = update_ytdlp_job(state, &job.id, |saved| {
                saved.status = if was_interrupted {
                    "interrupted".to_owned()
                } else {
                    "failed".to_owned()
                };
                saved.error = Some(final_err.clone());
                if saved.current_item.is_none() {
                    if let Some(id) = video_ids.last() {
                        saved.current_item = Some(format!("youtube:{id}"));
                    }
                }
                saved.reserved_bytes = 0;
                saved.process_pid = None;
            })
            .await;
            tracing::warn!(
                job_id = %job.id,
                user = %job.user_name,
                url = %sanitize_url_for_log(&job.url),
                pid = ?pid,
                title = %job.title,
                current_item = ?job.current_item,
                failing_video_id = ?video_ids.last(),
                youtube_ids = ?video_ids,
                error = %final_err,
                reason = "no_usable_output",
                "yt-dlp download produced no usable media"
            );
        }
    }
}

pub(crate) async fn monitor_and_finalize_ytdlp_job(state: &AppState, job_id: &str, pid: u32) {
    let staging = state.ytdlp_staging_dir.join(job_id);
    let mut interval = tokio::time::interval(Duration::from_millis(750));

    loop {
        interval.tick().await;

        let job_opt = {
            let jobs = read_ytdlp_jobs(&state.download_jobs_path).await;
            jobs.jobs.into_iter().find(|j| j.id == job_id)
        };
        let Some(mut job) = job_opt else {
            return;
        };

        if job.cancel_requested {
            kill_pid_tree(pid).await;
            tracing::info!(
                job_id = %job.id,
                user = %job.user_name,
                url = %sanitize_url_for_log(&job.url),
                pid = %pid,
                reason = "user_cancelled",
                "Stopped independent yt-dlp download"
            );
            let _ = tokio::fs::remove_dir_all(&staging).await;
            release_persisted_reservation(state, &job.id).await;
            let _ = remove_ytdlp_job(state, &job.id).await;
            return;
        }

        if job.status == "interrupted" {
            kill_pid_tree(pid).await;
            tracing::info!(
                job_id = %job.id,
                user = %job.user_name,
                url = %sanitize_url_for_log(&job.url),
                pid = %pid,
                reason = "user_interrupted",
                "Interrupted independent yt-dlp download"
            );
            break;
        }

        let staging_copy = staging.clone();
        let bytes = tokio::task::spawn_blocking(move || staging_directory_size(&staging_copy))
            .await
            .unwrap_or(0);
        if let Err(message) = ensure_ytdlp_reservation(state, &job, bytes).await {
            kill_pid_tree(pid).await;
            tracing::warn!(
                job_id = %job.id,
                user = %job.user_name,
                url = %sanitize_url_for_log(&job.url),
                pid = %pid,
                reason = "storage_reservation",
                detail = %message,
                "Stopped independent yt-dlp download"
            );
            let _ = tokio::fs::remove_dir_all(&staging).await;
            release_persisted_reservation(state, &job.id).await;
            let _ = update_ytdlp_job(state, &job.id, |saved| {
                saved.status = "failed".to_owned();
                saved.error = Some(message);
                saved.reserved_bytes = 0;
                saved.process_pid = None;
            })
            .await;
            return;
        }

        let mut job_changed = false;
        if bytes > job.reserved_bytes {
            job.reserved_bytes = bytes;
            job_changed = true;
        }

        if read_ytdlp_log_progress(&staging, &mut job).await {
            job_changed = true;
        }

        if let Some(playlist_eta) = estimate_playlist_eta(&staging, &job) {
            job.eta = Some(playlist_eta);
            job_changed = true;
        }

        if job_changed {
            let snapshot = job.clone();
            let _ = update_ytdlp_job(state, &job.id, |saved| {
                saved.downloaded_bytes = snapshot.downloaded_bytes;
                saved.reserved_bytes = snapshot.reserved_bytes;
                saved.progress = snapshot.progress;
                saved.speed = snapshot.speed;
                saved.eta = snapshot.eta;
                saved.current_item = snapshot.current_item;
            })
            .await;
        }

        let stderr = read_ytdlp_recent_stderr(&staging).await;
        if is_ytdlp_403_or_forbidden(&stderr) {
            kill_pid_tree(pid).await;
            let video_ids = extract_ytdlp_youtube_ids(&stderr);
            let failing_video = video_ids.last().cloned();
            let sanitized = sanitize_ytdlp_error(&stderr);
            let error_message = ytdlp_failure_message(&sanitized);
            tracing::warn!(
                job_id = %job.id,
                user = %job.user_name,
                url = %sanitize_url_for_log(&job.url),
                pid = %pid,
                title = %job.title,
                current_item = ?job.current_item,
                failing_video_id = ?failing_video,
                youtube_ids = ?video_ids,
                stderr_excerpt = %sanitized,
                reason = "http_403_forbidden",
                "YouTube returned HTTP 403 Forbidden - stopping download immediately to prevent further rate limits"
            );
            let _ = update_ytdlp_job(state, &job.id, |saved| {
                saved.status = "interrupted".to_owned();
                saved.error = Some(error_message);
                if saved.current_item.is_none() {
                    if let Some(id) = failing_video.as_ref() {
                        saved.current_item = Some(format!("youtube:{id}"));
                    }
                }
                saved.process_pid = None;
            })
            .await;
            break;
        }

        if !is_pid_alive(pid) {
            tracing::info!(job_id = %job.id, url = %sanitize_url_for_log(&job.url), pid = %pid, "Independent yt-dlp process exited");
            break;
        }
    }

    finalize_ytdlp_job(state, job_id, Some(pid)).await;
}

pub(crate) fn spawn_ytdlp_worker(state: AppState) {
    supervise("ytdlp-worker", move || {
        let state = state.clone();
        async move {
            {
                let _guard = state.persistence_lock.lock().await;
                let mut jobs = read_ytdlp_jobs(&state.download_jobs_path).await;
                let original_count = jobs.jobs.len();
                jobs.jobs
                    .retain(|j| j.status != "complete" && j.status != "completed");
                if jobs.jobs.len() != original_count {
                    let _ = write_ytdlp_jobs(&state.download_jobs_path, &jobs).await;
                }
                let active_ids: Vec<String> = jobs.jobs.iter().map(|j| j.id.clone()).collect();
                clean_orphaned_ytdlp_staging(&state, &active_ids).await;
                for job in jobs.jobs {
                    if job.status == "running" {
                        if let Some(pid) = job.process_pid {
                            if is_pid_alive(pid) {
                                tracing::info!(
                                    job_id = %job.id,
                                    pid = %pid,
                                    "Resuming monitoring of active independent yt-dlp process across restart"
                                );
                                let worker_state = state.clone();
                                let job_id = job.id.clone();
                                tokio::spawn(async move {
                                    monitor_and_finalize_ytdlp_job(&worker_state, &job_id, pid)
                                        .await;
                                });
                                continue;
                            }
                        }
                        tracing::info!(
                            job_id = %job.id,
                            "yt-dlp process ended during server restart, finalizing"
                        );
                        let worker_state = state.clone();
                        let job_id = job.id.clone();
                        tokio::spawn(async move {
                            finalize_ytdlp_job(&worker_state, &job_id, job.process_pid).await;
                        });
                    }
                }
            }

            loop {
                let ready = state.ytdlp_tool.lock().await.ready;
                let (running_count, dead_running_jobs) = {
                    let jobs = read_ytdlp_jobs(&state.download_jobs_path).await;
                    let mut running = 0;
                    let mut dead = Vec::new();
                    for job in jobs.jobs {
                        if job.status == "running" {
                            if job.process_pid.is_some_and(is_pid_alive) {
                                running += 1;
                            } else {
                                dead.push((job.id, job.process_pid));
                            }
                        }
                    }
                    (running, dead)
                };

                for (job_id, pid) in dead_running_jobs {
                    tracing::warn!(job_id = %job_id, "Found running yt-dlp job whose process is no longer active, finalizing as interrupted");
                    let worker_state = state.clone();
                    tokio::spawn(async move {
                        finalize_ytdlp_job(&worker_state, &job_id, pid).await;
                    });
                }

                let next = if ready && running_count == 0 {
                    read_ytdlp_jobs(&state.download_jobs_path)
                        .await
                        .jobs
                        .into_iter()
                        .find(|job| job.status == "queued")
                } else {
                    None
                };

                if let Some(job) = next {
                    let staging = state.ytdlp_staging_dir.join(&job.id);
                    match spawn_detached_ytdlp_process(&state, &job, &staging).await {
                        Ok(pid) => {
                            let _ = update_ytdlp_job(&state, &job.id, |saved| {
                                saved.status = "running".to_owned();
                                saved.process_pid = Some(pid);
                                saved.error = None;
                                saved.cancel_requested = false;
                            })
                            .await;
                            tracing::info!(
                                job_id = %job.id,
                                user = %job.user_name,
                                url = %sanitize_url_for_log(&job.url),
                                pid = %pid,
                                "Launched detached independent yt-dlp process"
                            );
                            let worker_state = state.clone();
                            let job_id = job.id.clone();
                            tokio::spawn(async move {
                                monitor_and_finalize_ytdlp_job(&worker_state, &job_id, pid).await;
                            });
                        }
                        Err(error) => {
                            tracing::warn!(
                                job_id = %job.id,
                                user = %job.user_name,
                                url = %sanitize_url_for_log(&job.url),
                                error = %error,
                                "Could not launch detached yt-dlp process"
                            );
                            release_persisted_reservation(&state, &job.id).await;
                            let _ = update_ytdlp_job(&state, &job.id, |saved| {
                                saved.status = "failed".to_owned();
                                saved.error = Some(format!("Could not start yt-dlp: {error}"));
                                saved.reserved_bytes = 0;
                                saved.process_pid = None;
                            })
                            .await;
                        }
                    }
                    continue;
                }

                tokio::select! {
                    _ = state.ytdlp_notify.notified() => {}
                    _ = tokio::time::sleep(Duration::from_secs(3)) => {}
                }
            }
        }
    });
}

pub(crate) async fn publish_ytdlp_job(
    state: &AppState,
    job: &YtDlpJob,
    staging: &Path,
) -> Result<Vec<(String, u64)>, String> {
    let libraries = read_libraries(state).await;
    let library_name = job.destination_path.split('/').next().unwrap_or_default();
    let library = libraries
        .get(library_name)
        .ok_or_else(|| "The destination library no longer exists.".to_owned())?;
    let files = WalkDir::new(staging)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file())
        .filter(|entry| {
            entry
                .path()
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| {
                    valid_upload_extension(&library.content_type, &extension.to_ascii_lowercase())
                })
        })
        .map(|entry| entry.into_path())
        .collect::<Vec<_>>();
    if files.is_empty() {
        return Err("yt-dlp finished without producing supported media files.".to_owned());
    }
    let flatten_single = files.len() == 1;
    let use_custom_folder = job.folder_path.is_some() || job.new_folder_name.is_some();
    let destination_root = if let Some(folder_path) = job.folder_path.as_ref() {
        state.library_root.join(folder_path)
    } else if let Some(folder_name) = job.new_folder_name.as_ref() {
        state
            .library_root
            .join(&job.destination_path)
            .join(folder_name)
    } else {
        state.library_root.join(&job.destination_path)
    };
    let total_files = files.len();
    let mut published = Vec::new();
    let mut last_failure = None;
    // One unpublishable file must not strand the rest of a playlist, so each
    // file is handled independently and only a total failure aborts the job.
    for source in files {
        let Ok(relative) = source.strip_prefix(staging) else {
            last_failure = Some("yt-dlp produced a file outside its staging directory.".to_owned());
            continue;
        };
        let relative = if flatten_single {
            match source.file_name() {
                Some(name) => PathBuf::from(name),
                None => {
                    last_failure = Some("Downloaded media has no filename.".to_owned());
                    continue;
                }
            }
        } else if use_custom_folder {
            let components = relative.components().collect::<Vec<_>>();
            if components.len() > 1 {
                PathBuf::from_iter(components.into_iter().skip(1))
            } else {
                relative.to_owned()
            }
        } else {
            relative.to_owned()
        };
        let relative = clean_ytdlp_relative_path(relative);
        let destination = unique_destination_path(&destination_root.join(&relative));
        if let Some(parent) = destination.parent()
            && let Err(error) = tokio::fs::create_dir_all(parent).await
        {
            last_failure = Some(format!("Could not create the media folder: {error}"));
            continue;
        }
        if let Err(error) = tokio::fs::rename(&source, &destination).await {
            last_failure = Some(format!("Could not publish downloaded media: {error}"));
            continue;
        }
        let mut final_path = destination.clone();
        if library.content_type == "movies_tv" && is_video_file(&destination) {
            if let Ok(result) =
                organize_movie_tv_media(state, &destination, &destination_root, &job.title, None)
                    .await
                && let Some((_, organized)) = result.moves.first()
            {
                final_path = organized.clone();
            }
        }
        let Ok(metadata) = tokio::fs::metadata(&final_path).await else {
            last_failure = Some("Could not measure downloaded media.".to_owned());
            continue;
        };
        let Ok(logical) = final_path.strip_prefix(&state.library_root) else {
            last_failure = Some("Downloaded media was published outside the library.".to_owned());
            continue;
        };
        published.push((logical.to_string_lossy().replace('\\', "/"), metadata.len()));
    }
    if published.is_empty() {
        return Err(last_failure.unwrap_or_else(|| {
            "yt-dlp finished without producing supported media files.".to_owned()
        }));
    }
    if published.len() < total_files {
        tracing::warn!(
            job_id = %job.id,
            published = published.len(),
            downloaded = total_files,
            detail = last_failure.unwrap_or_default(),
            "Some downloaded files could not be published"
        );
    }
    state.preview_discovery.changed();
    Ok(published)
}

/// Publishing must never fail just because a name is taken, so a duplicate is
/// numbered instead of aborting the job and stranding the files already moved.
pub(crate) fn unique_destination_path(destination: &Path) -> PathBuf {
    if !destination.exists() {
        return destination.to_path_buf();
    }
    let parent = destination.parent().unwrap_or(Path::new(""));
    let stem = destination
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("download");
    let extension = destination.extension().and_then(|value| value.to_str());
    for index in 2..=9_999_u32 {
        let candidate = parent.join(match extension {
            Some(extension) => format!("{stem} ({index}).{extension}"),
            None => format!("{stem} ({index})"),
        });
        if !candidate.exists() {
            return candidate;
        }
    }
    destination.to_path_buf()
}
