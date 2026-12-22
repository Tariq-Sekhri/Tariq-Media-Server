//! Log viewer, log pruning and endpoint timings for the admin panel.
use super::*;

pub(crate) fn admin_log_query_unfiltered(query: &AdminLogsQuery) -> bool {
    query
        .level
        .as_deref()
        .is_none_or(|value| value == "all")
        && query
            .emitter
            .as_deref()
            .is_none_or(|value| value == "all")
        && query
            .actor
            .as_deref()
            .is_none_or(|value| value == "all")
        && query
            .kind
            .as_deref()
            .is_none_or(|value| value == "all")
        && query
            .search
            .as_deref()
            .map(str::trim)
            .is_none_or(|value| value.is_empty())
}

pub(crate) fn count_log_lines(bytes: &[u8]) -> usize {
    if bytes.is_empty() {
        return 0;
    }
    let newlines = bytes.iter().filter(|&&byte| byte == b'\n').count();
    if bytes.last() == Some(&b'\n') {
        newlines
    } else {
        newlines + 1
    }
}

pub(crate) async fn list_admin_log_files(logs_dir: &Path) -> (Vec<String>, Vec<u64>, u64) {
    let mut files = Vec::new();
    let mut sizes = Vec::new();
    let mut total_bytes = 0_u64;
    if let Ok(mut directory) = tokio::fs::read_dir(logs_dir).await {
        while let Ok(Some(entry)) = directory.next_entry().await {
            if entry
                .file_type()
                .await
                .ok()
                .is_some_and(|file_type| file_type.is_file())
            {
                let name = entry.file_name().to_string_lossy().into_owned();
                let len = entry.metadata().await.map(|metadata| metadata.len()).unwrap_or(0);
                total_bytes = total_bytes.saturating_add(len);
                files.push(name);
                sizes.push(len);
            }
        }
    }
    let mut order = (0..files.len()).collect::<Vec<_>>();
    order.sort_by_key(|index| files[*index].clone());
    let files = order.iter().map(|index| files[*index].clone()).collect();
    let sizes = order.iter().map(|index| sizes[*index]).collect();
    (files, sizes, total_bytes)
}

pub(crate) async fn cached_log_line_count(
    cache: &tokio::sync::Mutex<HashMap<String, (u64, usize)>>,
    name: &str,
    path: &Path,
    size: u64,
) -> usize {
    {
        let guard = cache.lock().await;
        if let Some((cached_size, count)) = guard.get(name) {
            if *cached_size == size {
                return *count;
            }
        }
    }
    let count = tokio::fs::read(path)
        .await
        .map(|bytes| count_log_lines(&bytes))
        .unwrap_or(0);
    let mut guard = cache.lock().await;
    guard.insert(name.to_owned(), (size, count));
    count
}

pub(crate) async fn load_admin_logs_by_timestamp(
    state: &AppState,
    files: &[String],
    sizes: &[u64],
    query: &AdminLogsQuery,
    offset: usize,
    page_size: usize,
    descending: bool,
) -> (Vec<String>, usize, usize) {
    let unfiltered = admin_log_query_unfiltered(query);
    let mut stored_events = 0_usize;
    let mut total_events = 0_usize;
    let mut page = Vec::with_capacity(page_size.min(1_024));
    let mut to_skip = offset;
    let order: Vec<usize> = if descending {
        (0..files.len()).rev().collect()
    } else {
        (0..files.len()).collect()
    };
    for index in order {
        let name = &files[index];
        let size = sizes[index];
        let path = state.logs_dir.join(name);
        let page_complete = page.len() >= page_size && to_skip == 0;
        if page_complete {
            if unfiltered {
                stored_events = stored_events
                    .saturating_add(cached_log_line_count(&state.log_line_cache, name, &path, size).await);
                continue;
            }
            break;
        }
        if unfiltered && to_skip > 0 {
            let file_matches =
                cached_log_line_count(&state.log_line_cache, name, &path, size).await;
            stored_events = stored_events.saturating_add(file_matches);
            if to_skip >= file_matches {
                to_skip -= file_matches;
                continue;
            }
        }
        let Ok(content) = tokio::fs::read_to_string(&path).await else {
            continue;
        };
        let mut file_lines = content.lines().collect::<Vec<_>>();
        {
            let mut guard = state.log_line_cache.lock().await;
            guard.insert(name.clone(), (size, file_lines.len()));
        }
        if !(unfiltered && to_skip > 0) {
            stored_events = stored_events.saturating_add(file_lines.len());
        }
        if descending {
            file_lines.reverse();
        }
        if unfiltered {
            let start = to_skip;
            to_skip = 0;
            let end = start.saturating_add(page_size.saturating_sub(page.len()));
            page.extend(
                file_lines[start..end.min(file_lines.len())]
                    .iter()
                    .map(|line| (*line).to_owned()),
            );
            continue;
        }
        for line in file_lines {
            if !admin_log_matches(line, query) {
                continue;
            }
            total_events = total_events.saturating_add(1);
            if to_skip > 0 {
                to_skip -= 1;
                continue;
            }
            if page.len() < page_size {
                page.push(line.to_owned());
            }
            if page.len() >= page_size && to_skip == 0 {
                break;
            }
        }
    }
    if unfiltered {
        total_events = stored_events;
    }
    (page, stored_events, total_events)
}

pub(crate) async fn load_admin_logs_sorted(
    state: &AppState,
    files: &[String],
    sizes: &[u64],
    query: &AdminLogsQuery,
    offset: usize,
    page_size: usize,
    sort: &str,
    descending: bool,
) -> (Vec<String>, usize, usize) {
    let mut stored_events = 0_usize;
    let mut lines = Vec::new();
    for (index, file) in files.iter().enumerate() {
        let path = state.logs_dir.join(file);
        let Ok(content) = tokio::fs::read_to_string(&path).await else {
            continue;
        };
        let line_count = content.lines().count();
        stored_events = stored_events.saturating_add(line_count);
        {
            let mut guard = state.log_line_cache.lock().await;
            guard.insert(file.clone(), (sizes[index], line_count));
        }
        lines.extend(
            content
                .lines()
                .filter(|line| admin_log_matches(line, query))
                .map(str::to_owned),
        );
    }
    let total_events = lines.len();
    lines.sort_by(|left, right| {
        let left_key = admin_log_sort_value(left, sort);
        let right_key = admin_log_sort_value(right, sort);
        let order = left_key.cmp(&right_key);
        if descending {
            order.reverse()
        } else {
            order
        }
    });
    let offset = offset.min(total_events);
    let end = offset.saturating_add(page_size).min(total_events);
    (lines[offset..end].to_vec(), stored_events, total_events)
}

pub(crate) async fn admin_logs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AdminLogsQuery>,
) -> Result<Json<AdminLogsResponse>, StatusCode> {
    let started = Instant::now();
    if !authenticated_user(&state, &headers)
        .await
        .is_some_and(|user| has_admin_capability(&user, |permissions| permissions.view_logs))
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let (mut files, sizes, total_bytes) = list_admin_log_files(&state.logs_dir).await;
    let sort = query.sort.as_deref().unwrap_or("timestamp");
    let descending = query.direction.as_deref().unwrap_or("desc") != "asc";
    let offset = query.offset.unwrap_or(0);
    let page_size = query.page_size.unwrap_or(1_000).clamp(1, 5_000);
    let (lines, stored_events, total_events) = if sort == "timestamp" {
        load_admin_logs_by_timestamp(
            &state,
            &files,
            &sizes,
            &query,
            offset,
            page_size,
            descending,
        )
        .await
    } else {
        load_admin_logs_sorted(
            &state,
            &files,
            &sizes,
            &query,
            offset,
            page_size,
            sort,
            descending,
        )
        .await
    };
    files.reverse();
    let mut actors = read_users(&state.users_path)
        .await
        .into_iter()
        .map(|user| user.name)
        .collect::<Vec<_>>();
    actors.sort_by_key(|name| name.to_ascii_lowercase());
    tracing::info!(
        event = "admin_logs_loaded",
        duration_ms = started.elapsed().as_millis() as u64,
        stored_events,
        matching_events = total_events,
        returned_events = lines.len(),
        total_bytes,
        sort,
        descending,
        "Admin log query completed"
    );
    Ok(Json(AdminLogsResponse {
        files,
        lines,
        actors,
        total_events,
        stored_events,
        total_bytes,
    }))
}

// The metrics page needs the latest performance events, not a count of every
// matching line in every retained log. Read from the end of each daily file so
// the request stops as soon as its 5,000-event window is full.
pub(crate) fn is_client_performance_line(line: &str) -> bool {
    line.split_whitespace()
        .any(|part| part == "event=\"client_performance\"")
}

/// Server metric events share one log target so the metrics page can find
/// them without scanning every line, and the metrics wipe can remove them.
pub(crate) const SERVER_METRICS_TARGET: &str = "tms_server::server_metrics";

pub(crate) fn is_server_metric_line(line: &str) -> bool {
    line.contains("tms_server::server_metrics:")
}

pub(crate) fn is_image_load_line(line: &str) -> bool {
    line.split_whitespace().any(|part| part == "phase=image_load")
}

/// One kind of log line to collect, newest first, up to `limit`.
pub(crate) struct MetricLineBucket {
    pub(crate) needle: &'static [u8],
    pub(crate) accept: fn(&str) -> bool,
    pub(crate) limit: usize,
    pub(crate) lines: Vec<String>,
}

impl MetricLineBucket {
    pub(crate) fn new(needle: &'static [u8], accept: fn(&str) -> bool, limit: usize) -> Self {
        Self { needle, accept, limit, lines: Vec::new() }
    }
}

pub(crate) fn collect_metric_lines(logs_dir: &Path, files: &[String], buckets: &mut [MetricLineBucket]) {
    // The backend runs as a debug build, so a byte-by-byte scan of ~1 GB of
    // logs took ~30s and the proxy timed out. memchr is compiled optimized
    // (see Cargo.toml) and finds the sparse metric events quickly. Each file
    // is read once for every kind of line.
    for name in files.iter().rev().filter(|name| name.starts_with("tms.")) {
        if buckets.iter().all(|bucket| bucket.lines.len() >= bucket.limit) {
            break;
        }
        let Ok(bytes) = std::fs::read(logs_dir.join(name)) else {
            continue;
        };
        for bucket in buckets.iter_mut().filter(|bucket| bucket.lines.len() < bucket.limit) {
            let finder = memchr::memmem::Finder::new(bucket.needle);
            let mut file_lines = Vec::new();
            let mut last_start = usize::MAX;
            for position in finder.find_iter(&bytes) {
                let start = memchr::memrchr(b'\n', &bytes[..position]).map_or(0, |index| index + 1);
                if start == last_start {
                    continue;
                }
                last_start = start;
                let end = memchr::memchr(b'\n', &bytes[position..]).map_or(bytes.len(), |index| position + index);
                let line = String::from_utf8_lossy(&bytes[start..end]);
                let line = line.trim_end_matches('\r');
                if (bucket.accept)(line) {
                    file_lines.push(line.to_owned());
                }
            }
            for line in file_lines.into_iter().rev() {
                if bucket.lines.len() >= bucket.limit {
                    break;
                }
                bucket.lines.push(line);
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn latest_performance_lines(logs_dir: &Path, files: &[String], limit: usize) -> Vec<String> {
    let mut buckets = [MetricLineBucket::new(b"event=\"client_performance\"", is_client_performance_line, limit)];
    collect_metric_lines(logs_dir, files, &mut buckets);
    let [bucket] = buckets;
    bucket.lines
}

pub(crate) const ENDPOINT_LATENCY_BUCKETS_MS: [u64; 9] = [50, 100, 250, 500, 1_000, 2_500, 5_000, 10_000, u64::MAX];

#[derive(Default, Serialize)]
pub(crate) struct EndpointWindow {
    pub(crate) route: String,
    pub(crate) count: u64,
    pub(crate) errors: u64,
    pub(crate) total_ms: u64,
    pub(crate) max_ms: u64,
    /// Request counts per latency bucket (see ENDPOINT_LATENCY_BUCKETS_MS).
    pub(crate) buckets: [u64; 9],
}

pub(crate) fn endpoint_stats() -> &'static std::sync::Mutex<BTreeMap<String, EndpointWindow>> {
    static STATS: std::sync::OnceLock<std::sync::Mutex<BTreeMap<String, EndpointWindow>>> = std::sync::OnceLock::new();
    STATS.get_or_init(Default::default)
}

/// Times every routed request. Only per-route totals are kept, and they are
/// logged every few minutes, so request volume does not grow the logs.
pub(crate) async fn record_endpoint_timing(request: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let route = request
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .map(|path| format!("{} {}", request.method(), path.as_str()));
    let started = Instant::now();
    let response = next.run(request).await;
    if let Some(route) = route {
        let elapsed_ms = started.elapsed().as_millis() as u64;
        let mut stats = endpoint_stats().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let window = stats.entry(route.clone()).or_insert_with(|| EndpointWindow { route, ..Default::default() });
        window.count += 1;
        if response.status().is_server_error() {
            window.errors += 1;
        }
        window.total_ms += elapsed_ms;
        window.max_ms = window.max_ms.max(elapsed_ms);
        let bucket = ENDPOINT_LATENCY_BUCKETS_MS
            .iter()
            .position(|limit| elapsed_ms <= *limit)
            .unwrap_or(ENDPOINT_LATENCY_BUCKETS_MS.len() - 1);
        window.buckets[bucket] += 1;
    }
    response
}

pub(crate) fn spawn_endpoint_stats_logger() {
    tokio::spawn(async {
        let mut interval = tokio::time::interval(Duration::from_secs(300));
        interval.tick().await;
        loop {
            interval.tick().await;
            let window = std::mem::take(&mut *endpoint_stats().lock().unwrap_or_else(|poisoned| poisoned.into_inner()));
            if window.is_empty() {
                continue;
            }
            let Ok(details) = serde_json::to_string(&window.into_values().collect::<Vec<_>>()) else {
                continue;
            };
            tracing::info!(
                target: SERVER_METRICS_TARGET,
                event = "endpoint_stats",
                at = unix_now(),
                window_s = 300,
                details = %details,
                "Server endpoint timings"
            );
        }
    });
}

pub(crate) async fn admin_performance(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<AdminPerformanceResponse>, StatusCode> {
    let started = Instant::now();
    if !authenticated_user(&state, &headers)
        .await
        .is_some_and(|user| has_admin_capability(&user, |permissions| permissions.view_logs))
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let (files, _, _) = list_admin_log_files(&state.logs_dir).await;
    let logs_dir = state.logs_dir.clone();
    let buckets = tokio::task::spawn_blocking(move || {
        // Image loads are by far the most frequent event, so they get their
        // own cap and cannot crowd out playback and library events.
        let mut buckets = [
            MetricLineBucket::new(b"event=\"client_performance\"", |line| is_client_performance_line(line) && !is_image_load_line(line), 5_000),
            MetricLineBucket::new(b"event=\"client_performance\"", |line| is_client_performance_line(line) && is_image_load_line(line), 2_000),
            MetricLineBucket::new(b"tms_server::server_metrics:", is_server_metric_line, 5_000),
            MetricLineBucket::new(b"tms_server::client_error:", |_| true, 2_000),
        ];
        collect_metric_lines(&logs_dir, &files, &mut buckets);
        buckets
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let [client, images, server, errors] = buckets;
    let mut lines = client.lines;
    lines.extend(images.lines);
    tracing::info!(
        event = "admin_performance_loaded",
        duration_ms = started.elapsed().as_millis() as u64,
        returned_events = lines.len() + server.lines.len() + errors.lines.len(),
        "Admin performance metrics loaded"
    );
    Ok(Json(AdminPerformanceResponse { lines, server_lines: server.lines, error_lines: errors.lines }))
}

pub(crate) async fn clear_admin_performance(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ClearPerformanceResponse>, StatusCode> {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return Err(StatusCode::UNAUTHORIZED);
    };
    if !user.is_admin {
        return Err(StatusCode::FORBIDDEN);
    }

    let (files, _, _) = list_admin_log_files(&state.logs_dir).await;
    let mut removed = 0;
    for file in files.iter().filter(|file| file.starts_with("tms.")) {
        let path = state.logs_dir.join(file);
        let content = tokio::fs::read_to_string(&path)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let retained = content
            .lines()
            .filter(|line| !is_client_performance_line(line) && !is_server_metric_line(line))
            .collect::<Vec<_>>();
        let removed_from_file = content.lines().count() - retained.len();
        if removed_from_file == 0 {
            continue;
        }
        let mut replacement = retained.join("\n");
        if !replacement.is_empty() {
            replacement.push('\n');
        }
        tokio::fs::write(path, replacement)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        removed += removed_from_file;
    }
    state.log_line_cache.lock().await.clear();
    tracing::warn!(actor = %user.name, removed, "Administrator cleared client performance metrics");
    Ok(Json(ClearPerformanceResponse { removed }))
}

pub(crate) fn admin_log_matches(line: &str, query: &AdminLogsQuery) -> bool {
    let token = |key: &str| {
        line.split_whitespace()
            .find_map(|part| part.strip_prefix(&format!("{key}=")))
            .unwrap_or_default()
    };
    if let Some(level) = query.level.as_deref().filter(|value| *value != "all") {
        let expected = match level {
            "Error" => "ERROR",
            "Warning" => "WARN",
            "Information" => "INFO",
            "Debug" => "DEBUG",
            _ => level,
        };
        let actual = line
            .split_whitespace()
            .find(|part| matches!(*part, "TRACE" | "DEBUG" | "INFO" | "WARN" | "ERROR"))
            .unwrap_or_default();
        if expected != actual && !(expected == "DEBUG" && actual == "TRACE") {
            return false;
        }
    }
    let actor = {
        let actor = token("actor");
        if !actor.is_empty() {
            actor
        } else {
            let user = token("user");
            if !user.is_empty() {
                user
            } else {
                token("user_name")
            }
        }
    };
    if let Some(requested) = query.actor.as_deref().filter(|value| *value != "all") {
        if (requested == "Server" && !actor.is_empty())
            || (requested != "Server" && actor != requested)
        {
            return false;
        }
    }
    if let Some(emitter) = query.emitter.as_deref().filter(|value| *value != "all") {
        let actual = if line.contains("client_error") || line.contains("tms_server::performance") {
            "Client"
        } else if actor.is_empty() {
            "Server"
        } else {
            "User action"
        };
        if actual != emitter {
            return false;
        }
    }
    if let Some(kind) = query.kind.as_deref().filter(|value| *value != "all") {
        let raw_kind = {
            let kind = token("kind");
            if !kind.is_empty() {
                kind
            } else {
                token("event")
            }
        }
        .replace('_', " ")
        .to_ascii_lowercase();
        if raw_kind != kind.to_ascii_lowercase() {
            return false;
        }
    }
    if let Some(search) = query
        .search
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if !line
            .to_ascii_lowercase()
            .contains(&search.to_ascii_lowercase())
        {
            return false;
        }
    }
    true
}

pub(crate) fn admin_log_sort_value(line: &str, field: &str) -> String {
    let token = |key: &str| {
        line.split_whitespace()
            .find_map(|part| part.strip_prefix(&format!("{key}=")))
            .unwrap_or_default()
    };
    match field {
        "level" => line
            .split_whitespace()
            .find(|part| matches!(*part, "TRACE" | "DEBUG" | "INFO" | "WARN" | "ERROR"))
            .unwrap_or_default()
            .to_owned(),
        "emitter" => {
            if token("actor").is_empty()
                && token("user").is_empty()
                && token("user_name").is_empty()
            {
                "Server".to_owned()
            } else {
                "User action".to_owned()
            }
        }
        "actor" => {
            let actor = token("actor");
            if !actor.is_empty() {
                actor.to_owned()
            } else {
                let user = token("user");
                if !user.is_empty() {
                    user.to_owned()
                } else {
                    token("user_name").to_owned()
                }
            }
        }
        "type" => {
            let kind = token("kind");
            if !kind.is_empty() {
                kind.to_owned()
            } else {
                token("event").to_owned()
            }
        }
        "overview" => line.to_owned(),
        _ => line
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_owned(),
    }
}

pub(crate) async fn prune_admin_logs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<AdminLogPruneRequest>,
) -> Result<Json<AdminLogsResponse>, StatusCode> {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return Err(StatusCode::UNAUTHORIZED);
    };
    if !user.is_admin {
        return Err(StatusCode::FORBIDDEN);
    }
    let mut files = Vec::new();
    let mut directory = tokio::fs::read_dir(&state.logs_dir)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    while let Ok(Some(entry)) = directory.next_entry().await {
        if entry
            .file_type()
            .await
            .ok()
            .is_some_and(|kind| kind.is_file())
        {
            files.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    files.sort();
    let mut remaining = request.count;
    for file in &files {
        if remaining == 0 {
            break;
        }
        let path = state.logs_dir.join(file);
        let content = tokio::fs::read_to_string(&path).await.unwrap_or_default();
        let lines = content.lines().collect::<Vec<_>>();
        let remove = remaining.min(lines.len());
        remaining -= remove;
        let replacement = lines[remove..].join("\n");
        tokio::fs::write(path, replacement)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    }
    state.log_line_cache.lock().await.clear();
    tracing::warn!(actor = %user.name, requested = request.count, removed = request.count.saturating_sub(remaining), "Administrator pruned oldest log events");
    admin_logs(
        State(state),
        headers,
        Query(AdminLogsQuery {
            sort: Some("timestamp".to_owned()),
            direction: Some("desc".to_owned()),
            offset: Some(0),
            page_size: Some(1_000),
            level: None,
            emitter: None,
            actor: None,
            kind: None,
            search: None,
        }),
    )
    .await
}
