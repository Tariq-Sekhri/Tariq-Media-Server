//! Finds intros, recaps and credits from online and local evidence.
use super::*;

pub(crate) const SKIP_SEGMENTS_CACHE_SECONDS: u64 = 7 * 24 * 60 * 60;

pub(crate) async fn skip_segments(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<SkipSegmentsQuery>,
) -> Result<Json<SkipSegmentsResponse>, StatusCode> {
    authenticated_user(&state, &headers)
        .await
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if (!query.imdb_id.is_empty() && !valid_imdb_id(&query.imdb_id))
        || !query.duration.is_finite()
        || !(5.0..=21_600.0).contains(&query.duration)
        || query.season.is_some() != query.episode.is_some()
        || query.season == Some(0)
        || query.episode == Some(0)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let input = safe_library_path(&state.library_root, &query.video_path)?;
    let metadata = tokio::fs::metadata(&input)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;
    if !metadata.is_file() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let modified_at = metadata
        .modified()
        .ok()
        .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |value| value.as_secs());
    let identity = SkipSegmentIdentity {
        video_path: query.video_path.clone(),
        imdb_id: query.imdb_id.clone(),
        season: query.season,
        episode: query.episode,
        duration: (query.duration * 1000.0).round() / 1000.0,
        file_size: metadata.len(),
        modified_at,
    };
    let cache_key = skip_cache_key(&identity);
    if !query.refresh {
        if let Some(mut cached) = persistence::read_shared_or_last::<SkipSegmentsCache>(&state.skip_segments_path)
            .await
            .and_then(|cache| cache.entries.get(&cache_key).cloned())
            .filter(|entry| {
                unix_now().saturating_sub(entry.fetched_at) < SKIP_SEGMENTS_CACHE_SECONDS
            })
        {
            cached.cache_status = "hit".to_owned();
            tracing::info!(
                target: "tms_server::playback",
                video_path = %query.video_path,
                imdb_id = %query.imdb_id,
                provider_count = cached.providers.len(),
                decisions = cached.segments.len(),
                "Skip-segment lookup served from cache"
            );
            return Ok(Json(cached));
        }
    }

    tracing::info!(
        target: "tms_server::playback",
        video_path = %query.video_path,
        imdb_id = %query.imdb_id,
        season = ?query.season,
        episode = ?query.episode,
        refresh = query.refresh,
        "Skip-segment lookup started"
    );

    let (the_intro_db, intro_db, aniskip, local_chapters, local_fingerprint) = tokio::join!(
        fetch_the_intro_db(&state.http, &identity),
        fetch_intro_db_app(&state.http, &identity),
        fetch_aniskip(&state.http, &identity),
        inspect_skip_chapters(&state, &input, identity.duration),
        inspect_local_fingerprint(&state, &input, &identity),
    );
    let providers = vec![
        the_intro_db,
        intro_db,
        aniskip,
        local_chapters,
        local_fingerprint,
    ];
    let segments = decide_skip_segments(&providers, identity.duration);
    let provider_summary = providers
        .iter()
        .map(|provider| {
            format!(
                "{}:{}:{}",
                provider.provider,
                provider.status,
                provider.segments.len()
            )
        })
        .collect::<Vec<_>>();
    let response = SkipSegmentsResponse {
        identity,
        providers,
        segments,
        fetched_at: unix_now(),
        cache_status: if query.refresh { "refreshed" } else { "miss" }.to_owned(),
    };
    {
        let _guard = state.persistence_lock.lock().await;
        let mut cache = read_skip_segments_cache(&state.skip_segments_path).await;
        cache.entries.insert(cache_key, response.clone());
        if cache.entries.len() > 5_000 {
            let mut oldest = cache
                .entries
                .iter()
                .map(|(key, value)| (key.clone(), value.fetched_at))
                .collect::<Vec<_>>();
            oldest.sort_by_key(|(_, fetched_at)| *fetched_at);
            for (key, _) in oldest.into_iter().take(cache.entries.len() - 5_000) {
                cache.entries.remove(&key);
            }
        }
        if let Ok(bytes) = serde_json::to_vec_pretty(&cache) {
            if let Err(error) = tokio::fs::write(&state.skip_segments_path, bytes).await {
                tracing::warn!(%error, "Could not persist skip-segment evidence");
            }
        }
    }
    tracing::info!(
        target: "tms_server::playback",
        video_path = %query.video_path,
        imdb_id = %query.imdb_id,
        providers = ?provider_summary,
        decisions = response.segments.len(),
        "Skip-segment evidence collected"
    );
    Ok(Json(response))
}

pub(crate) fn valid_imdb_id(value: &str) -> bool {
    matches!(value.len(), 9 | 10)
        && value.starts_with("tt")
        && value[2..].bytes().all(|byte| byte.is_ascii_digit())
}

pub(crate) fn anizip_season_number(entry: &Value) -> Option<u32> {
    entry
        .get("seasonNumber")
        .and_then(Value::as_u64)
        .or_else(|| entry.get("season").and_then(Value::as_u64))
        .and_then(|value| u32::try_from(value).ok())
}

pub(crate) fn anizip_episode_number(entry: &Value) -> Option<u32> {
    entry
        .get("episodeNumber")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .or_else(|| {
            entry
                .get("episode")
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
        })
        .or_else(|| {
            entry
                .get("episode")
                .and_then(Value::as_str)
                .and_then(|value| value.parse::<u32>().ok())
        })
}

pub(crate) fn anizip_absolute_episode(entry: &Value) -> Option<u64> {
    entry
        .get("absoluteEpisodeNumber")
        .and_then(Value::as_u64)
        .or_else(|| {
            entry
                .get("episode")
                .and_then(Value::as_str)
                .filter(|value| value.bytes().all(|byte| byte.is_ascii_digit()))
                .and_then(|value| value.parse::<u64>().ok())
        })
        .or_else(|| entry.get("episode").and_then(Value::as_u64))
}

pub(crate) fn absolute_episode_from_anizip(mapping: &Value, season: u32, episode: u32) -> Option<u64> {
    let episodes = mapping.get("episodes")?.as_object()?;
    for entry in episodes.values() {
        if anizip_season_number(entry) == Some(season)
            && anizip_episode_number(entry) == Some(episode)
        {
            return anizip_absolute_episode(entry);
        }
    }
    if season <= 1 {
        if let Some(entry) = episodes.get(&episode.to_string()) {
            return anizip_absolute_episode(entry).or(Some(u64::from(episode)));
        }
        return Some(u64::from(episode));
    }
    let prior = episodes
        .values()
        .filter(|entry| {
            anizip_season_number(entry).is_some_and(|value| value > 0 && value < season)
                && anizip_episode_number(entry).is_some()
        })
        .count() as u64;
    (prior > 0).then_some(prior + u64::from(episode))
}

pub(crate) fn skip_cache_key(identity: &SkipSegmentIdentity) -> String {
    let mut digest = Sha256::new();
    digest.update(identity.video_path.as_bytes());
    digest.update(identity.imdb_id.as_bytes());
    digest.update(identity.season.unwrap_or_default().to_le_bytes());
    digest.update(identity.episode.unwrap_or_default().to_le_bytes());
    digest.update(identity.duration.to_bits().to_le_bytes());
    digest.update(identity.file_size.to_le_bytes());
    digest.update(identity.modified_at.to_le_bytes());
    format!("{:x}", digest.finalize())
}

pub(crate) async fn read_skip_segments_cache(path: &Path) -> SkipSegmentsCache {
    read_persisted_json(path).await.unwrap_or_default()
}

pub(crate) async fn fetch_the_intro_db(
    http: &reqwest::Client,
    identity: &SkipSegmentIdentity,
) -> SkipProviderEvidence {
    let started = Instant::now();
    if !valid_imdb_id(&identity.imdb_id) {
        return SkipProviderEvidence {
            provider: "theintrodb.org".to_owned(),
            status: "not_applicable".to_owned(),
            latency_ms: 0,
            segments: Vec::new(),
            error: None,
            raw: None,
        };
    }
    let mut url = match reqwest::Url::parse("https://api.theintrodb.org/v3/media") {
        Ok(url) => url,
        Err(error) => return provider_error("theintrodb.org", started, error.to_string()),
    };
    {
        let mut pairs = url.query_pairs_mut();
        pairs
            .append_pair("imdb_id", &identity.imdb_id)
            .append_pair("duration_ms", &format!("{:.0}", identity.duration * 1000.0));
        if let (Some(season), Some(episode)) = (identity.season, identity.episode) {
            pairs
                .append_pair("season", &season.to_string())
                .append_pair("episode", &episode.to_string());
        }
    }
    let response = match http.get(url).send().await {
        Ok(response) => response,
        Err(error) => return provider_error("theintrodb.org", started, error.to_string()),
    };
    if response.status() == StatusCode::NOT_FOUND {
        return provider_miss("theintrodb.org", started);
    }
    if !response.status().is_success() {
        return provider_error(
            "theintrodb.org",
            started,
            format!("HTTP {}", response.status()),
        );
    }
    let raw: Value = match response.json().await {
        Ok(raw) => raw,
        Err(error) => return provider_error("theintrodb.org", started, error.to_string()),
    };
    let mut segments = Vec::new();
    for (source_key, kind) in [
        ("intro", "intro"),
        ("recap", "recap"),
        ("credits", "credits"),
        ("preview", "preview"),
    ] {
        for item in raw
            .get(source_key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let start = item
                .get("start_ms")
                .and_then(Value::as_f64)
                .map(|value| value / 1000.0)
                .unwrap_or(0.0);
            let end = item
                .get("end_ms")
                .and_then(Value::as_f64)
                .map(|value| value / 1000.0)
                .unwrap_or(identity.duration);
            if let Some(segment) = normalized_skip_evidence(kind, start, end, identity.duration) {
                segments.push(segment);
            }
        }
    }
    provider_success("theintrodb.org", started, segments, raw)
}

pub(crate) async fn fetch_intro_db_app(
    http: &reqwest::Client,
    identity: &SkipSegmentIdentity,
) -> SkipProviderEvidence {
    let started = Instant::now();
    if !valid_imdb_id(&identity.imdb_id) {
        return SkipProviderEvidence {
            provider: "introdb.app".to_owned(),
            status: "not_applicable".to_owned(),
            latency_ms: 0,
            segments: Vec::new(),
            error: None,
            raw: None,
        };
    }
    let (Some(season), Some(episode)) = (identity.season, identity.episode) else {
        return SkipProviderEvidence {
            provider: "introdb.app".to_owned(),
            status: "not_applicable".to_owned(),
            latency_ms: 0,
            segments: Vec::new(),
            error: None,
            raw: None,
        };
    };
    let mut url = match reqwest::Url::parse("https://api.introdb.app/segments") {
        Ok(url) => url,
        Err(error) => return provider_error("introdb.app", started, error.to_string()),
    };
    url.query_pairs_mut()
        .append_pair("imdb_id", &identity.imdb_id)
        .append_pair("season", &season.to_string())
        .append_pair("episode", &episode.to_string());
    let response = match http.get(url).send().await {
        Ok(response) => response,
        Err(error) => return provider_error("introdb.app", started, error.to_string()),
    };
    if response.status() == StatusCode::NOT_FOUND {
        return provider_miss("introdb.app", started);
    }
    if !response.status().is_success() {
        return provider_error(
            "introdb.app",
            started,
            format!("HTTP {}", response.status()),
        );
    }
    let raw: Value = match response.json().await {
        Ok(raw) => raw,
        Err(error) => return provider_error("introdb.app", started, error.to_string()),
    };
    let mut segments = Vec::new();
    for (source_key, kind) in [("intro", "intro"), ("recap", "recap"), ("outro", "credits")] {
        let Some(item) = raw.get(source_key).filter(|item| !item.is_null()) else {
            continue;
        };
        let start = item
            .get("start_sec")
            .and_then(Value::as_f64)
            .or_else(|| {
                item.get("start_ms")
                    .and_then(Value::as_f64)
                    .map(|value| value / 1000.0)
            })
            .unwrap_or(0.0);
        let end = item
            .get("end_sec")
            .and_then(Value::as_f64)
            .or_else(|| {
                item.get("end_ms")
                    .and_then(Value::as_f64)
                    .map(|value| value / 1000.0)
            })
            .unwrap_or(identity.duration);
        if let Some(mut segment) = normalized_skip_evidence(kind, start, end, identity.duration) {
            segment.provider_confidence = item.get("confidence").and_then(Value::as_f64);
            segment.submission_count = item.get("submission_count").and_then(Value::as_u64);
            segments.push(segment);
        }
    }
    provider_success("introdb.app", started, segments, raw)
}

pub(crate) async fn fetch_aniskip(
    http: &reqwest::Client,
    identity: &SkipSegmentIdentity,
) -> SkipProviderEvidence {
    let started = Instant::now();
    let (Some(season), Some(episode)) = (identity.season, identity.episode) else {
        return SkipProviderEvidence {
            provider: "aniskip.com".to_owned(),
            status: "not_applicable".to_owned(),
            latency_ms: 0,
            segments: Vec::new(),
            error: None,
            raw: None,
        };
    };
    if !valid_imdb_id(&identity.imdb_id) {
        return SkipProviderEvidence {
            provider: "aniskip.com".to_owned(),
            status: "not_applicable".to_owned(),
            latency_ms: 0,
            segments: Vec::new(),
            error: None,
            raw: None,
        };
    }
    let mapping_url = format!(
        "https://api.ani.zip/mappings?imdb_id={}",
        urlencoding::encode(&identity.imdb_id)
    );
    let mapping: Value = match http.get(mapping_url).send().await {
        Ok(response) if response.status() == StatusCode::NOT_FOUND => {
            return provider_miss("aniskip.com", started);
        }
        Ok(response) if response.status().is_success() => match response.json().await {
            Ok(raw) => raw,
            Err(error) => return provider_error("aniskip.com", started, error.to_string()),
        },
        Ok(response) => {
            return provider_error(
                "aniskip.com",
                started,
                format!("ani.zip HTTP {}", response.status()),
            );
        }
        Err(error) => return provider_error("aniskip.com", started, error.to_string()),
    };
    let Some(mal_id) = mapping
        .pointer("/mappings/mal_id")
        .and_then(Value::as_u64)
        .or_else(|| mapping.get("mal_id").and_then(Value::as_u64))
    else {
        return provider_miss("aniskip.com", started);
    };
    let Some(absolute_episode) = absolute_episode_from_anizip(&mapping, season, episode) else {
        return provider_success(
            "aniskip.com",
            started,
            Vec::new(),
            serde_json::json!({
                "mal_id": mal_id,
                "reason": "Could not map season/episode to an absolute AniSkip episode number",
                "season": season,
                "episode": episode,
                "mapping": mapping,
            }),
        );
    };
    let mut url = match reqwest::Url::parse(&format!(
        "https://api.aniskip.com/v2/skip-times/{mal_id}/{absolute_episode}"
    )) {
        Ok(url) => url,
        Err(error) => return provider_error("aniskip.com", started, error.to_string()),
    };
    {
        let mut pairs = url.query_pairs_mut();
        for skip_type in ["op", "ed", "mixed-op", "mixed-ed", "recap"] {
            pairs.append_pair("types", skip_type);
        }
        pairs.append_pair("episodeLength", &format!("{:.0}", identity.duration));
    }
    let response = match http.get(url).send().await {
        Ok(response) => response,
        Err(error) => return provider_error("aniskip.com", started, error.to_string()),
    };
    if response.status() == StatusCode::NOT_FOUND {
        return provider_success(
            "aniskip.com",
            started,
            Vec::new(),
            serde_json::json!({
                "mal_id": mal_id,
                "absolute_episode": absolute_episode,
                "found": false,
            }),
        );
    }
    if !response.status().is_success() {
        return provider_error(
            "aniskip.com",
            started,
            format!("HTTP {}", response.status()),
        );
    }
    let raw: Value = match response.json().await {
        Ok(raw) => raw,
        Err(error) => return provider_error("aniskip.com", started, error.to_string()),
    };
    let mut segments = Vec::new();
    for item in raw
        .get("results")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let skip_type = item.get("skipType").and_then(Value::as_str).unwrap_or("");
        let kind = match skip_type {
            "op" | "mixed-op" => "intro",
            "ed" | "mixed-ed" => "credits",
            "recap" => "recap",
            _ => continue,
        };
        let start = item
            .pointer("/interval/startTime")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let end = item
            .pointer("/interval/endTime")
            .and_then(Value::as_f64)
            .unwrap_or(identity.duration);
        if let Some(mut segment) = normalized_skip_evidence(kind, start, end, identity.duration) {
            segment.label = Some(format!("AniSkip {skip_type}"));
            segments.push(segment);
        }
    }
    provider_success(
        "aniskip.com",
        started,
        segments,
        serde_json::json!({
            "mal_id": mal_id,
            "absolute_episode": absolute_episode,
            "aniskip": raw,
        }),
    )
}

pub(crate) async fn inspect_skip_chapters(
    state: &AppState,
    input: &Path,
    duration: f64,
) -> SkipProviderEvidence {
    let started = Instant::now();
    let output = match hidden_async_command(&state.ffprobe_path)
        .args([
            "-v",
            "error",
            "-show_chapters",
            "-show_entries",
            "chapter=start_time,end_time:chapter_tags=title",
            "-of",
            "json",
        ])
        .arg(input)
        .output()
        .await
    {
        Ok(output) if output.status.success() => output,
        Ok(output) => {
            return provider_error(
                "local_chapters",
                started,
                format!("ffprobe exited with {:?}", output.status.code()),
            );
        }
        Err(error) => return provider_error("local_chapters", started, error.to_string()),
    };
    let raw: Value = match serde_json::from_slice(&output.stdout) {
        Ok(raw) => raw,
        Err(error) => return provider_error("local_chapters", started, error.to_string()),
    };
    let mut segments = Vec::new();
    for chapter in raw
        .get("chapters")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(label) = chapter
            .get("tags")
            .and_then(|tags| tags.get("title"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|label| !label.is_empty())
        else {
            continue;
        };
        let Some(kind) = chapter_segment_kind(label) else {
            continue;
        };
        let start = chapter
            .get("start_time")
            .and_then(Value::as_str)
            .and_then(|value| value.parse::<f64>().ok())
            .unwrap_or(0.0);
        let end = chapter
            .get("end_time")
            .and_then(Value::as_str)
            .and_then(|value| value.parse::<f64>().ok())
            .unwrap_or(duration);
        if let Some(mut segment) = normalized_skip_evidence(kind, start, end, duration) {
            segment.label = Some(label.to_owned());
            segments.push(segment);
        }
    }
    if segments.is_empty() {
        SkipProviderEvidence {
            provider: "local_chapters".to_owned(),
            status: "miss".to_owned(),
            latency_ms: started.elapsed().as_millis() as u64,
            segments,
            error: None,
            raw: Some(raw),
        }
    } else {
        provider_success("local_chapters", started, segments, raw)
    }
}

pub(crate) fn chapter_segment_kind(label: &str) -> Option<&'static str> {
    let label = label.to_ascii_lowercase();
    if label.contains("opening credits")
        || label.contains("intro")
        || label == "op"
        || label.starts_with("opening")
    {
        Some("intro")
    } else if label.contains("recap") || label.contains("previously") {
        Some("recap")
    } else if label.contains("preview") || label.contains("next time") {
        Some("preview")
    } else if label.contains("credit")
        || label.contains("outro")
        || label == "ed"
        || label.starts_with("ending")
    {
        Some("credits")
    } else {
        None
    }
}

pub(crate) const CHROMAPRINT_SAMPLE_DURATION: f64 = 4096.0 / 11_025.0 / 3.0;

pub(crate) const LOCAL_INTRO_ANALYSIS_LIMIT_SECONDS: f64 = 600.0;

pub(crate) const LOCAL_INTRO_MINIMUM_ANCHOR_SECONDS: f64 = 6.0;

pub(crate) const LOCAL_INTRO_MAXIMUM_POINT_GAP_SECONDS: f64 = 3.5;

pub(crate) async fn inspect_local_fingerprint(
    state: &AppState,
    input: &Path,
    identity: &SkipSegmentIdentity,
) -> SkipProviderEvidence {
    let started = Instant::now();
    if identity.season.is_none() || identity.episode.is_none() {
        return SkipProviderEvidence {
            provider: "local_fingerprint".to_owned(),
            status: "not_applicable".to_owned(),
            latency_ms: 0,
            segments: Vec::new(),
            error: None,
            raw: None,
        };
    }
    if !state.ffmpeg_path.is_file() {
        return provider_error(
            "local_fingerprint",
            started,
            format!("FFmpeg was not found at {}", state.ffmpeg_path.display()),
        );
    }
    let analysis_seconds = (identity.duration * 0.25)
        .min(LOCAL_INTRO_ANALYSIS_LIMIT_SECONDS)
        .max(30.0);
    let peers = match sibling_episode_paths(input).await {
        Ok(peers) => peers,
        Err(error) => return provider_error("local_fingerprint", started, error),
    };
    if peers.is_empty() {
        return provider_success(
            "local_fingerprint",
            started,
            Vec::new(),
            serde_json::json!({
                "algorithm": "chromaprint_with_black_frame_boundaries",
                "analysis_seconds": analysis_seconds,
                "reason": "At least two episodes in the same season folder are required",
            }),
        );
    }

    let (target_points, target_cache_hit) =
        match local_fingerprint_points(state, input, analysis_seconds).await {
            Ok(points) => points,
            Err(error) => return provider_error("local_fingerprint", started, error),
        };
    let mut matches = Vec::new();
    let mut peer_names = Vec::new();
    let mut cache_hits = usize::from(target_cache_hit);
    let mut peer_errors = Vec::new();
    let concurrency = Arc::new(tokio::sync::Semaphore::new(3));
    let mut tasks = tokio::task::JoinSet::new();
    let selected_peers = select_fingerprint_peers(&peers, 24);
    for (index, peer) in selected_peers.into_iter().enumerate() {
        let task_state = state.clone();
        let permit = concurrency.clone();
        tasks.spawn(async move {
            let _permit = permit.acquire_owned().await;
            let result = local_fingerprint_points(&task_state, &peer, analysis_seconds).await;
            (index, peer, result)
        });
    }
    let mut peer_results = Vec::new();
    while let Some(result) = tasks.join_next().await {
        match result {
            Ok(result) => peer_results.push(result),
            Err(error) => peer_errors.push(serde_json::json!({
                "error": format!("Fingerprint worker failed: {error}"),
            })),
        }
    }
    peer_results.sort_by_key(|(index, _, _)| *index);
    for (_, peer, result) in peer_results {
        match result {
            Ok((peer_points, cache_hit)) => {
                cache_hits += usize::from(cache_hit);
                if let Some(range) = compare_local_fingerprints(&target_points, &peer_points) {
                    matches.push(range);
                    peer_names.push(
                        peer.file_name()
                            .and_then(|value| value.to_str())
                            .unwrap_or("episode")
                            .to_owned(),
                    );
                }
            }
            Err(error) => peer_errors.push(serde_json::json!({
                "file": peer.file_name().and_then(|value| value.to_str()),
                "error": error,
            })),
        }
    }

    let match_raw = matches
        .iter()
        .enumerate()
        .map(|(index, range)| {
            serde_json::json!({
                "peer": peer_names.get(index),
                "target_start": range.target_start,
                "target_end": range.target_end,
                "peer_start": range.peer_start,
                "peer_end": range.peer_end,
            })
        })
        .collect::<Vec<_>>();
    let Some((anchor, agreeing_indexes)) = best_fingerprint_cluster(&matches) else {
        return provider_success(
            "local_fingerprint",
            started,
            Vec::new(),
            serde_json::json!({
                "algorithm": "chromaprint_with_black_frame_boundaries",
                "analysis_seconds": analysis_seconds,
                "fingerprint_cache_hits": cache_hits,
                "matches": match_raw,
                "peer_errors": peer_errors,
                "reason": "No recurring audio anchor of at least six seconds was found",
            }),
        );
    };

    let boundary_search_start = (anchor.target_start - 20.0).max(0.0);
    let boundary_search_end = (anchor.target_end + 90.0).min(analysis_seconds);
    let black_intervals = match detect_black_intervals(
        state,
        input,
        boundary_search_start,
        boundary_search_end,
    )
    .await
    {
        Ok(intervals) => intervals,
        Err(error) => {
            return provider_error(
                "local_fingerprint",
                started,
                format!("Audio anchor found, but boundary detection failed: {error}"),
            );
        }
    };
    let black_boundary =
        refine_intro_from_black_intervals(anchor, &black_intervals, identity.duration);
    let boundary =
        black_boundary.or_else(|| fallback_intro_from_audio_anchor(anchor, identity.duration));
    let black_raw = black_intervals
        .iter()
        .map(|interval| {
            serde_json::json!({
                "start": interval.start,
                "end": interval.end,
                "duration": interval.end - interval.start,
            })
        })
        .collect::<Vec<_>>();
    let agreeing_peers = agreeing_indexes
        .iter()
        .filter_map(|index| peer_names.get(*index))
        .cloned()
        .collect::<Vec<_>>();
    let mut segments = Vec::new();
    if let Some((start, end)) = boundary {
        if let Some(mut segment) = normalized_skip_evidence("intro", start, end, identity.duration)
        {
            let corroboration = agreeing_indexes.len() as u64;
            segment.provider_confidence =
                Some((0.78 + corroboration.min(4) as f64 * 0.04).min(0.94));
            segment.label = Some(if black_boundary.is_some() {
                format!("Chromaprint + black-frame boundaries ({corroboration} episode matches)")
            } else {
                format!("Chromaprint audio anchor ({corroboration} episode matches)")
            });
            segments.push(segment);
        }
    }
    provider_success(
        "local_fingerprint",
        started,
        segments,
        serde_json::json!({
            "algorithm": "chromaprint_with_black_frame_boundaries",
            "analysis_seconds": analysis_seconds,
            "fingerprint_sample_seconds": CHROMAPRINT_SAMPLE_DURATION,
            "fingerprint_cache_hits": cache_hits,
            "audio_anchor": {
                "start": anchor.target_start,
                "end": anchor.target_end,
            },
            "agreeing_peers": agreeing_peers,
            "matches": match_raw,
            "black_intervals": black_raw,
            "boundary": boundary.map(|(start, end)| serde_json::json!({
                "start": start,
                "end": end,
            })),
            "peer_errors": peer_errors,
            "safety": "Local analysis remains one provider; peer matches do not count as independent providers",
        }),
    )
}

pub(crate) async fn sibling_episode_paths(input: &Path) -> Result<Vec<PathBuf>, String> {
    let parent = input
        .parent()
        .ok_or_else(|| "Episode has no season folder".to_owned())?;
    let mut entries = tokio::fs::read_dir(parent)
        .await
        .map_err(|error| format!("Could not read season folder: {error}"))?;
    let mut peers = Vec::new();
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|error| format!("Could not inspect season folder: {error}"))?
    {
        let path = entry.path();
        if path != input
            && entry.file_type().await.is_ok_and(|kind| kind.is_file())
            && is_video_file(&path)
        {
            peers.push(path);
        }
    }
    peers.sort();
    Ok(peers)
}

pub(crate) fn select_fingerprint_peers(peers: &[PathBuf], limit: usize) -> Vec<PathBuf> {
    if peers.len() <= limit {
        return peers.to_vec();
    }
    if limit <= 1 {
        return peers.first().cloned().into_iter().collect();
    }
    (0..limit)
        .map(|index| {
            let position = index * (peers.len() - 1) / (limit - 1);
            peers[position].clone()
        })
        .collect()
}

pub(crate) async fn local_fingerprint_points(
    state: &AppState,
    input: &Path,
    analysis_seconds: f64,
) -> Result<(Vec<u32>, bool), String> {
    let metadata = tokio::fs::metadata(input)
        .await
        .map_err(|error| format!("Could not inspect {}: {error}", input.display()))?;
    let modified_at = metadata
        .modified()
        .ok()
        .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |value| value.as_secs());
    let mut digest = Sha256::new();
    digest.update(b"tms-local-chromaprint-v1");
    digest.update(input.as_os_str().to_string_lossy().as_bytes());
    digest.update(metadata.len().to_le_bytes());
    digest.update(modified_at.to_le_bytes());
    digest.update(analysis_seconds.round().to_bits().to_le_bytes());
    let cache_path = state
        .skip_fingerprints_dir
        .join(format!("{:x}.fp", digest.finalize()));
    if let Ok(bytes) = tokio::fs::read(&cache_path).await {
        if let Some(points) = decode_fingerprint_points(&bytes) {
            return Ok((points, true));
        }
    }

    let mut command = hidden_async_command(&state.ffmpeg_path);
    command.args(["-v", "error", "-i"]).arg(input).args([
        "-t",
        &format!("{analysis_seconds:.3}"),
        "-map",
        "0:a:0",
        "-vn",
        "-ac",
        "1",
        "-ar",
        "11025",
        "-f",
        "chromaprint",
        "-fp_format",
        "raw",
        "pipe:1",
    ]);
    let output = tokio::time::timeout(Duration::from_secs(45), command.output())
        .await
        .map_err(|_| format!("Chromaprint timed out for {}", input.display()))?
        .map_err(|error| format!("Could not start FFmpeg for {}: {error}", input.display()))?;
    if !output.status.success() {
        return Err(format!(
            "Chromaprint failed for {}: {}",
            input.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let points = decode_fingerprint_points(&output.stdout).ok_or_else(|| {
        format!(
            "Chromaprint returned malformed data for {}",
            input.display()
        )
    })?;
    tokio::fs::create_dir_all(&state.skip_fingerprints_dir)
        .await
        .map_err(|error| format!("Could not create fingerprint cache: {error}"))?;
    if let Err(error) = tokio::fs::write(&cache_path, &output.stdout).await {
        tracing::warn!(%error, path = %cache_path.display(), "Could not cache local fingerprint");
    }
    Ok((points, false))
}

pub(crate) fn decode_fingerprint_points(bytes: &[u8]) -> Option<Vec<u32>> {
    if bytes.len() < 4 || bytes.len() % 4 != 0 {
        return None;
    }
    Some(
        bytes
            .chunks_exact(4)
            .map(|chunk| u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
            .collect(),
    )
}

pub(crate) fn compare_local_fingerprints(target: &[u32], peer: &[u32]) -> Option<FingerprintRange> {
    if target.is_empty() || peer.is_empty() {
        return None;
    }
    let mut target_index = HashMap::new();
    let mut peer_index = HashMap::new();
    for (index, point) in target.iter().copied().enumerate() {
        target_index.insert(point, index);
    }
    for (index, point) in peer.iter().copied().enumerate() {
        peer_index.insert(point, index);
    }
    let mut shifts = BTreeSet::new();
    for (point, target_position) in &target_index {
        for delta in -2_i32..=2 {
            let modified = if delta < 0 {
                point.wrapping_sub(delta.unsigned_abs())
            } else {
                point.wrapping_add(delta as u32)
            };
            if let Some(peer_position) = peer_index.get(&modified) {
                shifts.insert(*peer_position as isize - *target_position as isize);
            }
        }
    }

    let maximum_gap_points =
        (LOCAL_INTRO_MAXIMUM_POINT_GAP_SECONDS / CHROMAPRINT_SAMPLE_DURATION).ceil() as usize;
    let mut best = None;
    for shift in shifts {
        let target_offset = if shift < 0 { (-shift) as usize } else { 0 };
        let peer_offset = if shift > 0 { shift as usize } else { 0 };
        let upper_limit = target
            .len()
            .saturating_sub(target_offset)
            .min(peer.len().saturating_sub(peer_offset));
        let mut current_start = None;
        let mut previous = 0_usize;
        for position in 0..upper_limit {
            let target_position = position + target_offset;
            let peer_position = position + peer_offset;
            if (target[target_position] ^ peer[peer_position]).count_ones() > 6 {
                continue;
            }
            if current_start.is_some()
                && target_position.saturating_sub(previous) > maximum_gap_points
            {
                update_best_fingerprint_range(
                    &mut best,
                    current_start.take().unwrap_or(previous),
                    previous,
                    shift,
                );
            }
            current_start.get_or_insert(target_position);
            previous = target_position;
        }
        if let Some(start) = current_start {
            update_best_fingerprint_range(&mut best, start, previous, shift);
        }
    }
    best.filter(|range: &FingerprintRange| {
        range.target_end - range.target_start >= LOCAL_INTRO_MINIMUM_ANCHOR_SECONDS
    })
}

pub(crate) fn update_best_fingerprint_range(
    best: &mut Option<FingerprintRange>,
    target_start: usize,
    target_end: usize,
    shift: isize,
) {
    let peer_start = (target_start as isize + shift).max(0) as usize;
    let peer_end = (target_end as isize + shift).max(0) as usize;
    let candidate = FingerprintRange {
        target_start: target_start as f64 * CHROMAPRINT_SAMPLE_DURATION,
        target_end: target_end as f64 * CHROMAPRINT_SAMPLE_DURATION,
        peer_start: peer_start as f64 * CHROMAPRINT_SAMPLE_DURATION,
        peer_end: peer_end as f64 * CHROMAPRINT_SAMPLE_DURATION,
    };
    if best.is_none_or(|saved| {
        candidate.target_end - candidate.target_start > saved.target_end - saved.target_start
    }) {
        *best = Some(candidate);
    }
}

pub(crate) fn best_fingerprint_cluster(
    matches: &[FingerprintRange],
) -> Option<(FingerprintRange, Vec<usize>)> {
    let mut best_indexes: Vec<usize> = Vec::new();
    for (seed_index, seed) in matches.iter().enumerate() {
        let indexes = matches
            .iter()
            .enumerate()
            .filter(|(_, candidate)| {
                (candidate.target_start - seed.target_start).abs() <= 4.0
                    && (candidate.target_end - seed.target_end).abs() <= 4.0
            })
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        let duration = seed.target_end - seed.target_start;
        let best_duration = best_indexes
            .first()
            .map(|index| {
                let saved = matches[*index];
                saved.target_end - saved.target_start
            })
            .unwrap_or(0.0);
        if indexes.len() > best_indexes.len()
            || (indexes.len() == best_indexes.len() && duration > best_duration)
        {
            best_indexes = indexes;
        } else if seed_index == 0 && best_indexes.is_empty() {
            best_indexes.push(0);
        }
    }
    if best_indexes.is_empty() {
        return None;
    }
    let count = best_indexes.len() as f64;
    let target_start = best_indexes
        .iter()
        .map(|index| matches[*index].target_start)
        .sum::<f64>()
        / count;
    let target_end = best_indexes
        .iter()
        .map(|index| matches[*index].target_end)
        .sum::<f64>()
        / count;
    Some((
        FingerprintRange {
            target_start,
            target_end,
            peer_start: 0.0,
            peer_end: 0.0,
        },
        best_indexes,
    ))
}

pub(crate) async fn detect_black_intervals(
    state: &AppState,
    input: &Path,
    search_start: f64,
    search_end: f64,
) -> Result<Vec<BlackInterval>, String> {
    let search_duration = (search_end - search_start).max(1.0);
    let mut command = hidden_async_command(&state.ffmpeg_path);
    command
        .args(["-hide_banner", "-ss", &format!("{search_start:.3}"), "-i"])
        .arg(input)
        .args([
            "-t",
            &format!("{search_duration:.3}"),
            "-an",
            "-vf",
            "blackdetect=d=0.15:pix_th=0.10",
            "-f",
            "null",
            "NUL",
        ]);
    let output = tokio::time::timeout(Duration::from_secs(45), command.output())
        .await
        .map_err(|_| format!("Black-frame detection timed out for {}", input.display()))?
        .map_err(|error| format!("Could not start black-frame detection: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "FFmpeg exited with {:?}: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(
        parse_black_intervals(&String::from_utf8_lossy(&output.stderr))
            .into_iter()
            .map(|interval| BlackInterval {
                start: interval.start + search_start,
                end: interval.end + search_start,
            })
            .collect(),
    )
}

pub(crate) fn parse_black_intervals(output: &str) -> Vec<BlackInterval> {
    output
        .lines()
        .filter_map(|line| {
            let mut start = None;
            let mut end = None;
            for item in line.split_ascii_whitespace() {
                if let Some(value) = item.strip_prefix("black_start:") {
                    start = value.parse::<f64>().ok();
                } else if let Some(value) = item.strip_prefix("black_end:") {
                    end = value.parse::<f64>().ok();
                }
            }
            let (Some(start), Some(end)) = (start, end) else {
                return None;
            };
            (end > start).then_some(BlackInterval { start, end })
        })
        .collect()
}

pub(crate) fn refine_intro_from_black_intervals(
    anchor: FingerprintRange,
    intervals: &[BlackInterval],
    duration: f64,
) -> Option<(f64, f64)> {
    const MIN_BLACK_SECONDS: f64 = 0.3;
    let start_boundary = intervals
        .iter()
        .filter(|interval| {
            interval.end - interval.start >= MIN_BLACK_SECONDS
                && interval.start <= anchor.target_start
                && interval.end >= anchor.target_start - 20.0
        })
        .max_by(|left, right| left.start.total_cmp(&right.start))
        .map(|interval| interval.start)
        .or_else(|| (anchor.target_start <= 2.0).then_some(0.0))?;
    let end_boundary = intervals
        .iter()
        .filter(|interval| {
            interval.end - interval.start >= MIN_BLACK_SECONDS
                && interval.start >= anchor.target_end - 1.5
                && interval.start <= anchor.target_end + 90.0
        })
        .min_by(|left, right| left.start.total_cmp(&right.start))
        .map(|interval| interval.end)?;
    let start = start_boundary.clamp(0.0, duration);
    let end = end_boundary.clamp(start, duration);
    ((8.0..=150.0).contains(&(end - start))).then_some((start, end))
}

pub(crate) fn fallback_intro_from_audio_anchor(anchor: FingerprintRange, duration: f64) -> Option<(f64, f64)> {
    let start = if anchor.target_start <= 2.0 {
        0.0
    } else {
        anchor.target_start
    }
    .clamp(0.0, duration);
    let end = anchor.target_end.clamp(start, duration);
    ((8.0..=150.0).contains(&(end - start))).then_some((start, end))
}

pub(crate) fn normalized_skip_evidence(
    kind: &str,
    start: f64,
    end: f64,
    duration: f64,
) -> Option<SkipSegmentEvidence> {
    if !start.is_finite() || !end.is_finite() {
        return None;
    }
    let start = start.clamp(0.0, duration);
    let end = end.clamp(0.0, duration);
    let segment_duration = end - start;
    let maximum = match kind {
        "intro" => 240.0,
        "recap" => 1_200.0,
        "credits" | "preview" => 1_800.0,
        _ => return None,
    };
    if segment_duration < 1.0 || segment_duration > maximum {
        return None;
    }
    Some(SkipSegmentEvidence {
        kind: kind.to_owned(),
        start,
        end,
        provider_confidence: None,
        submission_count: None,
        label: None,
    })
}

pub(crate) fn provider_success(
    provider: &str,
    started: Instant,
    segments: Vec<SkipSegmentEvidence>,
    raw: Value,
) -> SkipProviderEvidence {
    SkipProviderEvidence {
        provider: provider.to_owned(),
        status: if segments.is_empty() {
            "miss"
        } else {
            "success"
        }
        .to_owned(),
        latency_ms: started.elapsed().as_millis() as u64,
        segments,
        error: None,
        raw: Some(raw),
    }
}

pub(crate) fn provider_miss(provider: &str, started: Instant) -> SkipProviderEvidence {
    SkipProviderEvidence {
        provider: provider.to_owned(),
        status: "miss".to_owned(),
        latency_ms: started.elapsed().as_millis() as u64,
        segments: Vec::new(),
        error: None,
        raw: None,
    }
}

pub(crate) fn provider_error(provider: &str, started: Instant, error: String) -> SkipProviderEvidence {
    SkipProviderEvidence {
        provider: provider.to_owned(),
        status: "error".to_owned(),
        latency_ms: started.elapsed().as_millis() as u64,
        segments: Vec::new(),
        error: Some(error),
        raw: None,
    }
}

pub(crate) fn decide_skip_segments(
    providers: &[SkipProviderEvidence],
    duration: f64,
) -> Vec<SkipSegmentDecision> {
    let mut candidates = providers
        .iter()
        .flat_map(|provider| {
            provider
                .segments
                .iter()
                .cloned()
                .map(|segment| (provider.provider.clone(), segment))
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|left, right| {
        left.1
            .kind
            .cmp(&right.1.kind)
            .then_with(|| left.1.start.total_cmp(&right.1.start))
    });
    let mut used = vec![false; candidates.len()];
    let mut decisions = Vec::new();
    for index in 0..candidates.len() {
        if used[index] {
            continue;
        }
        used[index] = true;
        let (_, seed) = &candidates[index];
        let tolerance = if seed.kind == "credits" { 15.0 } else { 8.0 };
        let mut cluster = vec![index];
        for other in index + 1..candidates.len() {
            if used[other]
                || candidates[other].1.kind != seed.kind
                || (candidates[other].1.start - seed.start).abs() > tolerance
                || (candidates[other].1.end - seed.end).abs() > tolerance
            {
                continue;
            }
            used[other] = true;
            cluster.push(other);
        }
        let mut unique_providers = BTreeSet::new();
        let mut weighted_start = 0.0;
        let mut weighted_end = 0.0;
        let mut total_weight = 0.0;
        for candidate in &cluster {
            let (provider, evidence) = &candidates[*candidate];
            unique_providers.insert(provider.clone());
            let weight = match provider.as_str() {
                "local_chapters" => 1.15,
                "local_fingerprint" => 1.1,
                "theintrodb.org" => 1.0,
                "aniskip.com" => 0.95,
                "introdb.app" => 0.9,
                _ => 0.75,
            };
            weighted_start += evidence.start * weight;
            weighted_end += evidence.end * weight;
            total_weight += weight;
        }
        let agreement = unique_providers.len();
        let best_evidence_confidence = cluster
            .iter()
            .filter_map(|candidate| candidates[*candidate].1.provider_confidence)
            .fold(0.0_f64, f64::max);
        let best_submission_count = cluster
            .iter()
            .filter_map(|candidate| candidates[*candidate].1.submission_count)
            .max()
            .unwrap_or(0);
        let confidence = if agreement >= 2 {
            (0.92 + (agreement.saturating_sub(2) as f64 * 0.035)).min(0.99)
        } else {
            let source = unique_providers
                .iter()
                .next()
                .map(String::as_str)
                .unwrap_or("");
            let base: f64 = match source {
                "local_chapters" => 0.88,
                "local_fingerprint" => 0.82,
                "theintrodb.org" => 0.78,
                "aniskip.com" => 0.76,
                "introdb.app" => 0.68,
                _ => 0.55,
            };
            let corroboration = if best_submission_count >= 3 {
                0.08
            } else if best_submission_count >= 2 {
                0.04
            } else {
                0.0
            };
            base.max(best_evidence_confidence * 0.8).min(0.9) + corroboration
        }
        .min(0.99);
        let start = (weighted_start / total_weight).clamp(0.0, duration);
        let end = (weighted_end / total_weight).clamp(start, duration);
        let auto_skip_safe = agreement >= 2 && confidence >= 0.9;
        decisions.push(SkipSegmentDecision {
            kind: seed.kind.clone(),
            start,
            end,
            confidence,
            agreement,
            providers: unique_providers.into_iter().collect(),
            reason: if agreement >= 2 {
                format!("{agreement} independent sources agree within {tolerance:.0} seconds")
            } else {
                "Single-source result; available for manual skipping only".to_owned()
            },
            auto_skip_safe,
        });
    }
    decisions.sort_by(|left, right| left.start.total_cmp(&right.start));
    decisions
}
