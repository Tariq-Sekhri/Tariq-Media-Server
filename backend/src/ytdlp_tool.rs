//! The yt-dlp program: updates, settings and cookies.
use super::*;

pub(crate) fn spawn_ytdlp_tool_updater(state: AppState) {
    supervise("ytdlp-tool-updater", move || {
        let state = state.clone();
        async move {
            let _ = refresh_ytdlp_tool(&state).await;
        }
    });
}

pub(crate) async fn refresh_ytdlp_tool(state: &AppState) -> Result<YtDlpToolStatus, String> {
    {
        let mut status = state.ytdlp_tool.lock().await;
        if status.checking {
            return Ok(status.clone());
        }
        status.checking = true;
        status.error = None;
    }
    // The `checking` flag blocks every later refresh, so the inner check runs on
    // its own task. A panic there then clears the flag instead of wedging yt-dlp
    // in a permanent "checking" state that no download could ever escape.
    let checker_state = state.clone();
    let result =
        match tokio::spawn(async move { refresh_ytdlp_tool_inner(&checker_state).await }).await {
            Ok(result) => result,
            Err(error) if error.is_panic() => Err(format!(
                "The yt-dlp check stopped unexpectedly: {}",
                panic_summary(error.into_panic().as_ref())
            )),
            Err(_) => Err("The yt-dlp check was cancelled.".to_owned()),
        };
    let mut status = state.ytdlp_tool.lock().await;
    status.checking = false;
    status.updated_at = Some(unix_now());
    match result {
        Ok(version) => {
            status.ready = true;
            status.version = Some(version);
            status.error = None;
        }
        Err(error) => {
            let fallback = ytdlp_version(&state.ytdlp_path).await.ok();
            status.ready = fallback.is_some();
            status.version = fallback;
            status.error = Some(error.clone());
        }
    }
    state.ytdlp_notify.notify_waiters();
    if status.ready {
        Ok(status.clone())
    } else {
        Err(status
            .error
            .clone()
            .unwrap_or_else(|| "yt-dlp is unavailable.".to_owned()))
    }
}

pub(crate) async fn refresh_ytdlp_tool_inner(state: &AppState) -> Result<String, String> {
    tokio::fs::create_dir_all(&state.ytdlp_dir)
        .await
        .map_err(|error| format!("Could not create the yt-dlp data directory: {error}"))?;
    let release = state
        .http
        .get("https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest")
        .header(reqwest::header::USER_AGENT, "TMS/0.1 yt-dlp updater")
        .send()
        .await
        .map_err(|error| format!("Could not check the latest yt-dlp release: {error}"))?;
    if !release.status().is_success() {
        return Err(format!(
            "GitHub returned {} while checking yt-dlp.",
            release.status()
        ));
    }
    let release: Value = release
        .json()
        .await
        .map_err(|_| "GitHub returned invalid yt-dlp release metadata.".to_owned())?;
    let version = release
        .get("tag_name")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();
    if ytdlp_version(&state.ytdlp_path)
        .await
        .is_ok_and(|current| current == version)
    {
        return Ok(version);
    }
    let asset = release
        .get("assets")
        .and_then(Value::as_array)
        .and_then(|assets| {
            assets
                .iter()
                .find(|asset| asset.get("name").and_then(Value::as_str) == Some("yt-dlp.exe"))
        })
        .ok_or_else(|| "The latest yt-dlp release has no Windows executable.".to_owned())?;
    let url = asset
        .get("browser_download_url")
        .and_then(Value::as_str)
        .ok_or_else(|| "The yt-dlp release download URL is missing.".to_owned())?;
    let expected_digest = asset
        .get("digest")
        .and_then(Value::as_str)
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| "The yt-dlp release has no SHA-256 digest.".to_owned())?;
    let bytes = state
        .http
        .get(url)
        .header(reqwest::header::USER_AGENT, "TMS/0.1 yt-dlp updater")
        .send()
        .await
        .map_err(|error| format!("Could not download yt-dlp: {error}"))?
        .error_for_status()
        .map_err(|error| format!("Could not download yt-dlp: {error}"))?
        .bytes()
        .await
        .map_err(|error| format!("Could not read the yt-dlp download: {error}"))?;
    let actual_digest = format!("{:x}", Sha256::digest(&bytes));
    if actual_digest != expected_digest {
        return Err("The yt-dlp SHA-256 digest did not match GitHub.".to_owned());
    }
    let temporary = state.ytdlp_dir.join("yt-dlp-download.exe");
    tokio::fs::write(&temporary, &bytes)
        .await
        .map_err(|error| format!("Could not stage yt-dlp: {error}"))?;
    let staged_version = ytdlp_version(&temporary)
        .await
        .map_err(|error| format!("The downloaded yt-dlp executable did not run: {error}"))?;
    replace_private_file(&temporary, &state.ytdlp_path)
        .map_err(|error| format!("Could not publish yt-dlp: {error}"))?;
    Ok(staged_version)
}

pub(crate) async fn ytdlp_version(path: &Path) -> Result<String, String> {
    if !path.is_file() {
        return Err("yt-dlp is not installed.".to_owned());
    }
    let output = hidden_async_command(path)
        .arg("--version")
        .creation_flags_windows_hidden()
        .output()
        .await
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err("yt-dlp did not start successfully.".to_owned());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

pub(crate) async fn admin_download_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<AdminDownloadStatus>, StatusCode> {
    if !authenticated_user(&state, &headers)
        .await
        .is_some_and(|user| has_admin_capability(&user, |permissions| permissions.manage_downloads))
    {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(Json(build_admin_download_status(&state).await))
}

pub(crate) fn append_ytdlp_throttle_args(
    command: &mut tokio::process::Command,
    settings: &YtDlpThrottleSettings,
) {
    if settings.sleep_interval_seconds > 0 {
        command
            .arg("--sleep-interval")
            .arg(settings.sleep_interval_seconds.to_string());
        if settings.max_sleep_interval_seconds > settings.sleep_interval_seconds {
            command
                .arg("--max-sleep-interval")
                .arg(settings.max_sleep_interval_seconds.to_string());
        }
    }
    let rate = settings.limit_rate.trim();
    if !rate.is_empty() {
        command.arg("--limit-rate").arg(rate);
    }
}

pub(crate) fn append_ytdlp_runtime_args(command: &mut tokio::process::Command) {
    // Keep yt-dlp's built-in YouTube player client defaults; forcing legacy
    // clients breaks extraction when YouTube enables SABR-only streaming.
    command.args(["--js-runtimes", "node"]);
}

pub(crate) fn is_youtube_playlist_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("youtube.com") && lower.contains("list=")
}

pub(crate) fn ytdlp_inspect_error_message(detail: &str, url: &str, user_is_admin: bool) -> String {
    let lower = detail.to_ascii_lowercase();
    if is_youtube_playlist_url(url) && lower.contains("403") {
        if user_is_admin {
            return format!(
                "{detail} This playlist may be private. Try making it unlisted or public, then inspect again."
            );
        }
        return format!(
            "{detail} This playlist may be private. Try making it unlisted or public, or download it locally and upload the files."
        );
    }
    if user_is_admin {
        detail.to_owned()
    } else {
        format!("{detail} If this site requires login, download it locally and upload the file.")
    }
}

pub(crate) async fn run_ytdlp_inspect(
    state: &AppState,
    url: &str,
    throttle: &YtDlpThrottleSettings,
    use_cookies: bool,
) -> Result<std::process::Output, String> {
    let mut command = hidden_async_command(&state.ytdlp_path);
    command.args([
        "--dump-single-json",
        "--flat-playlist",
        "--no-warnings",
        "--ignore-errors",
    ]);
    if use_cookies {
        let cookies_txt = ytdlp_cookies_path(&state);
        if cookies_txt.is_file() {
            command.arg("--cookies").arg(cookies_txt);
        }
    }
    append_ytdlp_runtime_args(&mut command);
    append_ytdlp_throttle_args(&mut command, throttle);
    command
        .arg("--")
        .arg(url)
        .creation_flags_windows_hidden()
        .kill_on_drop(true);
    tokio::time::timeout(Duration::from_secs(120), command.output())
        .await
        .map_err(|_| "URL inspection timed out.".to_owned())?
        .map_err(|error| format!("Could not start yt-dlp: {error}"))
}

pub(crate) fn parse_ytdlp_inspect_metadata(
    output: &std::process::Output,
) -> Result<Value, (StatusCode, String)> {
    let metadata = serde_json::from_slice::<Value>(&output.stdout).map_err(|_| {
        if output.status.success() {
            (
                StatusCode::BAD_GATEWAY,
                "yt-dlp returned invalid metadata for this URL.".to_owned(),
            )
        } else {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                sanitize_ytdlp_error(&String::from_utf8_lossy(&output.stderr)),
            )
        }
    })?;
    if !output.status.success()
        && metadata.get("id").is_none()
        && metadata
            .get("title")
            .and_then(Value::as_str)
            .is_none_or(|title| title.trim().is_empty())
    {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            sanitize_ytdlp_error(&String::from_utf8_lossy(&output.stderr)),
        ));
    }
    Ok(metadata)
}

pub(crate) fn normalize_ytdlp_throttle_settings(
    settings: YtDlpThrottleSettings,
) -> Result<YtDlpThrottleSettings, String> {
    if settings.sleep_interval_seconds > 3600 || settings.max_sleep_interval_seconds > 3600 {
        return Err("Sleep intervals cannot exceed 3600 seconds.".to_owned());
    }
    if settings.max_sleep_interval_seconds > 0
        && settings.sleep_interval_seconds > 0
        && settings.max_sleep_interval_seconds < settings.sleep_interval_seconds
    {
        return Err("Max sleep must be greater than or equal to sleep interval.".to_owned());
    }
    let rate = settings.limit_rate.trim().to_owned();
    if !rate.is_empty()
        && !rate.chars().all(|character| {
            character.is_ascii_digit()
                || character == '.'
                || character == 'K'
                || character == 'M'
                || character == 'G'
                || character == 'k'
                || character == 'm'
                || character == 'g'
        })
    {
        return Err("Rate limit must look like 500K, 2M, or 1500000.".to_owned());
    }
    Ok(YtDlpThrottleSettings {
        sleep_interval_seconds: settings.sleep_interval_seconds,
        max_sleep_interval_seconds: settings.max_sleep_interval_seconds,
        limit_rate: rate,
    })
}

pub(crate) async fn read_ytdlp_settings(path: &Path) -> YtDlpThrottleSettings {
    read_persisted_json(path).await.unwrap_or_default()
}

pub(crate) async fn write_ytdlp_settings(
    path: &Path,
    settings: &YtDlpThrottleSettings,
) -> Result<(), StatusCode> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    }
    let bytes =
        serde_json::to_vec_pretty(settings).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let temporary = path.with_extension("json.tmp");
    tokio::fs::write(&temporary, bytes)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    replace_private_file(&temporary, path).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

pub(crate) async fn read_ytdlp_cookies_status(state: &AppState) -> YtDlpCookiesStatus {
    let cookies_txt = ytdlp_cookies_path(&state);
    let Ok(metadata) = tokio::fs::metadata(&cookies_txt).await else {
        return YtDlpCookiesStatus {
            exists: false,
            size_bytes: 0,
            updated_at: None,
            line_count: 0,
            sample_domains: Vec::new(),
            has_youtube_auth: false,
        };
    };
    let updated_at = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|dur| dur.as_secs());
    let size_bytes = metadata.len();
    let Ok(bytes) = tokio::fs::read(&cookies_txt).await else {
        return YtDlpCookiesStatus {
            exists: true,
            size_bytes,
            updated_at,
            line_count: 0,
            sample_domains: Vec::new(),
            has_youtube_auth: false,
        };
    };
    let content = String::from_utf8_lossy(&bytes);
    let mut domains = std::collections::BTreeSet::new();
    let mut has_youtube_auth = false;
    let mut line_count = 0;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        line_count += 1;
        let parts: Vec<&str> = trimmed.split('\t').collect();
        if parts.len() >= 7 {
            let domain = parts[0].trim_start_matches('.');
            if !domain.is_empty() {
                domains.insert(domain.to_ascii_lowercase());
            }
            let name = parts[5];
            if matches!(
                name,
                "SID" | "HSID" | "SSID" | "LOGIN_INFO" | "__Secure-3PSID" | "SAPISID" | "APISID"
            ) {
                has_youtube_auth = true;
            }
        }
    }

    YtDlpCookiesStatus {
        exists: true,
        size_bytes,
        updated_at,
        line_count,
        sample_domains: domains.into_iter().take(10).collect(),
        has_youtube_auth,
    }
}

pub(crate) async fn build_admin_download_status(state: &AppState) -> AdminDownloadStatus {
    let throttle = read_ytdlp_settings(&state.ytdlp_settings_path).await;
    let cookies = read_ytdlp_cookies_status(state).await;
    AdminDownloadStatus {
        tool: state.ytdlp_tool.lock().await.clone(),
        throttle,
        cookies,
    }
}

#[derive(Deserialize)]
pub(crate) struct YtDlpCookiesUpdateRequest {
    pub(crate) content: String,
}

#[derive(Deserialize)]
pub(crate) struct YtDlpCookiesExtractRequest {
    pub(crate) browser: String,
}

#[derive(Serialize)]
pub(crate) struct YtDlpCookiesExtractResponse {
    pub(crate) success: bool,
    pub(crate) message: String,
    pub(crate) status: YtDlpCookiesStatus,
}

#[derive(Serialize)]
pub(crate) struct YtDlpCookiesTestResponse {
    pub(crate) valid: bool,
    pub(crate) message: String,
}

pub(crate) async fn admin_get_ytdlp_cookies(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<YtDlpCookiesStatus>, (StatusCode, Json<Value>)> {
    if !authenticated_user(&state, &headers)
        .await
        .is_some_and(|user| has_admin_capability(&user, |permissions| permissions.manage_downloads))
    {
        return Err((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "message": "Administrator access is required." })),
        ));
    }
    Ok(Json(read_ytdlp_cookies_status(&state).await))
}

pub(crate) async fn admin_update_ytdlp_cookies(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<YtDlpCookiesUpdateRequest>,
) -> Result<Json<YtDlpCookiesStatus>, (StatusCode, Json<Value>)> {
    if !authenticated_user(&state, &headers)
        .await
        .is_some_and(|user| has_admin_capability(&user, |permissions| permissions.manage_downloads))
    {
        return Err((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "message": "Administrator access is required." })),
        ));
    }
    let content = request.content.trim();
    if content.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "message": "Cookie content cannot be empty." })),
        ));
    }
    let cookies_txt = ytdlp_cookies_path(&state);
    if let Some(parent) = cookies_txt.parent() {
        let _ = tokio::fs::create_dir_all(parent).await;
    }
    tokio::fs::write(&cookies_txt, content.as_bytes())
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "message": "Failed to save cookies.txt" })),
            )
        })?;
    Ok(Json(read_ytdlp_cookies_status(&state).await))
}

pub(crate) async fn admin_delete_ytdlp_cookies(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<YtDlpCookiesStatus>, (StatusCode, Json<Value>)> {
    if !authenticated_user(&state, &headers)
        .await
        .is_some_and(|user| has_admin_capability(&user, |permissions| permissions.manage_downloads))
    {
        return Err((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "message": "Administrator access is required." })),
        ));
    }
    let cookies_txt = ytdlp_cookies_path(&state);
    let _ = tokio::fs::remove_file(&cookies_txt).await;
    Ok(Json(read_ytdlp_cookies_status(&state).await))
}

pub(crate) fn ytdlp_cookies_path(state: &AppState) -> PathBuf {
    state.ytdlp_path.with_file_name("cookies.txt")
}

pub(crate) const COOKIE_BROWSERS: [&str; 7] = ["edge", "chrome", "firefox", "brave", "opera", "vivaldi", "chromium"];

pub(crate) async fn perform_ytdlp_cookie_extraction(
    state: &AppState,
    browser: Option<&str>,
) -> Result<(String, YtDlpCookiesStatus), String> {
    let candidate_browsers: Vec<String> = match browser {
        Some(b) if !b.trim().is_empty() && !b.trim().eq_ignore_ascii_case("auto") => {
            // yt-dlp also accepts `browser:profile-path`, which must not be
            // open to anyone who may refresh cookies.
            let browser = b.trim().to_ascii_lowercase();
            if !COOKIE_BROWSERS.contains(&browser.as_str()) {
                return Err("That browser is not supported.".to_owned());
            }
            vec![browser]
        }
        _ => COOKIE_BROWSERS.iter().map(|browser| (*browser).to_owned()).collect(),
    };
    // Each attempt starts yt-dlp and rewrites the same cookie file.
    static EXTRACTION: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _extraction = EXTRACTION.lock().await;

    let cookies_txt = ytdlp_cookies_path(&state);
    if let Some(parent) = cookies_txt.parent() {
        let _ = tokio::fs::create_dir_all(parent).await;
    }

    let mut last_error = String::new();
    let mut last_used_browser = String::new();

    for b in candidate_browsers {
        let mut command = hidden_async_command(&state.ytdlp_path);
        command
            .arg("--cookies-from-browser")
            .arg(&b)
            .arg("--cookies")
            .arg(&cookies_txt)
            .args(["--skip-download", "https://www.youtube.com"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags_windows_hidden()
            .kill_on_drop(true);

        if let Ok(Ok(output)) =
            tokio::time::timeout(Duration::from_secs(30), command.output()).await
        {
            let status = read_ytdlp_cookies_status(state).await;
            if output.status.success() && status.exists && status.size_bytes > 0 {
                tracing::info!(browser = %b, "Successfully extracted cookies from browser");
                return Ok((b, status));
            } else {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let clean = sanitize_ytdlp_error(&stderr);
                if !clean.is_empty() {
                    last_error = format!("{b}: {clean}");
                }
                last_used_browser = b;
            }
        }
    }

    let status = read_ytdlp_cookies_status(state).await;
    if status.exists && status.size_bytes > 0 && status.has_youtube_auth {
        return Ok((last_used_browser, status));
    }

    if last_error.is_empty() {
        Err("Could not extract cookies from any detected browser. Please export cookies manually in Admin settings.".to_owned())
    } else {
        Err(last_error)
    }
}

pub(crate) async fn admin_extract_ytdlp_cookies(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<YtDlpCookiesExtractRequest>,
) -> Result<Json<YtDlpCookiesExtractResponse>, (StatusCode, Json<Value>)> {
    if !authenticated_user(&state, &headers)
        .await
        .is_some_and(|user| has_admin_capability(&user, |permissions| permissions.manage_downloads))
    {
        return Err((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "message": "Administrator access is required." })),
        ));
    }
    let browser = request.browser.trim();
    let browser_arg = if browser.is_empty() || browser.eq_ignore_ascii_case("auto") {
        None
    } else {
        Some(browser)
    };
    match perform_ytdlp_cookie_extraction(&state, browser_arg).await {
        Ok((extracted_from, status)) => Ok(Json(YtDlpCookiesExtractResponse {
            success: true,
            message: format!("Successfully extracted and saved cookies from {extracted_from}."),
            status,
        })),
        Err(err) => {
            let status = read_ytdlp_cookies_status(&state).await;
            let msg = if err.contains("DPAPI")
                || err.contains("decrypt")
                || err.contains("database is locked")
                || err.contains("Could not copy Chrome cookie database")
            {
                format!(
                    "Vivaldi is currently running and locking its cookies file. Please completely CLOSE Vivaldi, wait a few seconds, and click Extract again. (If it still fails, modern Chromium browsers block automated extraction entirely, so you must use the browser extension)."
                )
            } else {
                err
            };
            Ok(Json(YtDlpCookiesExtractResponse {
                success: false,
                message: msg,
                status,
            }))
        }
    }
}

pub(crate) async fn refresh_ytdlp_cookies(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<YtDlpCookiesExtractRequest>,
) -> Result<Json<YtDlpCookiesExtractResponse>, (StatusCode, Json<Value>)> {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "message": "Sign in to refresh cookies." })),
        ));
    };
    // Anyone may refresh, but only download managers see what the cookie file holds.
    let manager = has_admin_capability(&user, |permissions| permissions.manage_downloads);
    let redact = |mut status: YtDlpCookiesStatus| {
        if !manager {
            status.size_bytes = 0;
            status.line_count = 0;
            status.sample_domains.clear();
        }
        status
    };
    let browser = request.browser.trim();
    let browser_arg = if browser.is_empty() || browser.eq_ignore_ascii_case("auto") {
        None
    } else {
        Some(browser)
    };
    match perform_ytdlp_cookie_extraction(&state, browser_arg).await {
        Ok((extracted_from, status)) => Ok(Json(YtDlpCookiesExtractResponse {
            success: true,
            message: format!("Successfully refreshed cookies from {extracted_from}."),
            status: redact(status),
        })),
        Err(err) => {
            let status = read_ytdlp_cookies_status(&state).await;
            if !manager {
                tracing::warn!(user = %user.name, error = %err, "Cookie refresh failed");
            }
            Ok(Json(YtDlpCookiesExtractResponse {
                success: false,
                message: if manager { err } else { "Could not refresh cookies.".to_owned() },
                status: redact(status),
            }))
        }
    }
}

pub(crate) async fn admin_test_ytdlp_cookies(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<YtDlpCookiesTestResponse>, (StatusCode, Json<Value>)> {
    if !authenticated_user(&state, &headers)
        .await
        .is_some_and(|user| has_admin_capability(&user, |permissions| permissions.manage_downloads))
    {
        return Err((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "message": "Administrator access is required." })),
        ));
    }
    let cookies_txt = ytdlp_cookies_path(&state);
    if !cookies_txt.is_file() {
        return Ok(Json(YtDlpCookiesTestResponse {
            valid: false,
            message: "No cookies.txt file is currently installed on the server.".to_owned(),
        }));
    }
    let mut command = hidden_async_command(&state.ytdlp_path);
    command.arg("--cookies").arg(&cookies_txt).args([
        "--skip-download",
        "--dump-single-json",
        "--no-warnings",
        "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
    ]);
    append_ytdlp_runtime_args(&mut command);
    command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags_windows_hidden()
        .kill_on_drop(true);

    let output = tokio::time::timeout(Duration::from_secs(20), command.output())
        .await
        .map_err(|_| {
            (
                StatusCode::GATEWAY_TIMEOUT,
                Json(serde_json::json!({ "message": "Cookie test timed out." })),
            )
        })?
        .map_err(|err| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "message": format!("Could not launch yt-dlp: {err}") })),
            )
        })?;

    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.contains("The provided YouTube account cookies are no longer valid")
        || stderr.contains("rotated in the browser")
        || stderr.contains("403")
    {
        Ok(Json(YtDlpCookiesTestResponse {
            valid: false,
            message: "YouTube reported that your cookies are expired or no longer valid. Please export fresh cookies and paste them here.".to_owned(),
        }))
    } else if output.status.success() {
        Ok(Json(YtDlpCookiesTestResponse {
            valid: true,
            message: "Cookies are valid and active! YouTube authenticated successfully.".to_owned(),
        }))
    } else {
        let err = sanitize_ytdlp_error(&stderr);
        Ok(Json(YtDlpCookiesTestResponse {
            valid: false,
            message: if err.is_empty() {
                "Test failed to verify cookies.".to_owned()
            } else {
                err
            },
        }))
    }
}

pub(crate) async fn update_ytdlp_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<YtDlpThrottleSettings>,
) -> Result<Json<AdminDownloadStatus>, (StatusCode, Json<Value>)> {
    if !authenticated_user(&state, &headers)
        .await
        .is_some_and(|user| has_admin_capability(&user, |permissions| permissions.manage_downloads))
    {
        return Err((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "message": "Administrator access is required." })),
        ));
    }
    let settings = normalize_ytdlp_throttle_settings(request).map_err(|message| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "message": message })),
        )
    })?;
    write_ytdlp_settings(&state.ytdlp_settings_path, &settings)
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "message": "Could not save yt-dlp settings." })),
            )
        })?;
    Ok(Json(build_admin_download_status(&state).await))
}

pub(crate) async fn update_ytdlp_tool(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<AdminDownloadStatus>, (StatusCode, Json<Value>)> {
    if !authenticated_user(&state, &headers)
        .await
        .is_some_and(|user| has_admin_capability(&user, |permissions| permissions.manage_downloads))
    {
        return Err((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "message": "Administrator access is required." })),
        ));
    }
    refresh_ytdlp_tool(&state).await.map_err(|message| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "message": message })),
        )
    })?;
    Ok(Json(build_admin_download_status(&state).await))
}
