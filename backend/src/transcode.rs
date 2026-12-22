//! HLS streams and direct-play quality choices.
use super::*;

// Small, independently decodable chunks let a fresh transcode begin in a few
// seconds. The playlist is served no-store and continues to grow while the
// player fills its normal forward buffer, rather than blocking startup on it.
pub(crate) const HLS_SEGMENT_SECONDS: u64 = 2;

pub(crate) const HLS_STARTUP_SEGMENTS: usize = 3;

pub(crate) async fn qualities(
    State(state): State<AppState>,
    Query(query): Query<VideoPathQuery>,
) -> Result<Json<QualityResponse>, StatusCode> {
    let input = safe_library_path(&state.library_root, &query.video_path)?;
    let modified = tokio::fs::metadata(&input)
        .await
        .ok()
        .and_then(|meta| meta.modified().ok())
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .unwrap_or(0);

    if modified > 0 {
        let cache = state.quality_cache.lock().await;
        if let Some((cached_modified, resp)) = cache.get(&query.video_path) {
            if *cached_modified == modified {
                let mut response = resp.clone();
                drop(cache);
                // A background remux can finish after the first quality probe.
                // Do not keep returning its old missing URL until server restart.
                if !response.audio_compatible {
                    response.browser_media_url =
                        browser_media_ready_url(&state, &input, &query.video_path).await;
                }
                return Ok(Json(response));
            }
        }
    }

    // Read video, audio languages and duration in one file probe.
    let output = hidden_async_command(&state.ffprobe_path)
        .args(["-v", "error", "-show_entries", "stream=index,codec_type,codec_name,profile,height,pix_fmt:stream_tags=language,title:stream_disposition=default:format=duration,start_time", "-of", "json"])
        .arg(&input).output().await.map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    if !output.status.success() { return Err(StatusCode::UNPROCESSABLE_ENTITY); }
    let probe: serde_json::Value = serde_json::from_slice(&output.stdout).map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
    let streams = probe.get("streams").and_then(serde_json::Value::as_array).ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
    let source_height = streams.iter().find(|stream| stream["codec_type"] == "video")
        .and_then(|stream| stream["height"].as_u64()).and_then(|height| u32::try_from(height).ok()).ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
    let audio_tracks = streams.iter().filter(|stream| stream["codec_type"] == "audio").filter_map(|stream| {
        let stream_index = u32::try_from(stream["index"].as_u64()?).ok()?;
        let language = stream["tags"]["language"].as_str().unwrap_or("und").to_owned();
        let language_label = match language.trim().to_ascii_lowercase().as_str() {
            "en" | "eng" | "english" => "English", "ja" | "jpn" | "japanese" => "Japanese", "und" => "Unknown", _ => &language,
        };
        let label = stream["tags"]["title"].as_str().filter(|title| !title.trim().is_empty())
            .map(|title| format!("{language_label} — {title}")).unwrap_or_else(|| language_label.to_owned());
        Some(AudioTrack { stream_index, label, language, is_default: stream["disposition"]["default"].as_i64() == Some(1) })
    }).collect::<Vec<_>>();
    let preferred_audio = default_audio_stream(&audio_tracks);
    let audio_codec = streams.iter().find(|stream| stream["index"].as_u64() == preferred_audio.map(u64::from))
        .and_then(|stream| stream["codec_name"].as_str()).map(str::to_ascii_lowercase);
    let duration = probe["format"]["duration"].as_str().and_then(|value| value.parse::<f64>().ok()).filter(|value| value.is_finite() && *value > 0.0);
    let audio_compatible = audio_codec
        .as_deref()
        .is_none_or(|codec| matches!(codec, "aac" | "mp3" | "opus" | "vorbis" | "flac"));
    if !audio_compatible {
        tracing::info!(audio_codec = ?audio_codec, video_path = %query.video_path, "Original media needs AAC transcoding for browser audio");
        if browser_media_ready_url(&state, &input, &query.video_path)
            .await
            .is_none()
        {
            if let Some(library) = query.video_path.split('/').next() {
                if is_library_path(library) {
                    schedule_browser_media_library(state.clone(), library.to_owned());
                }
            }
        }
    }
    let mut levels = [1080, 720, 480, 360]
        .into_iter()
        .filter(|height| *height <= source_height)
        .collect::<Vec<_>>();
    // A source can have a non-standard display height (for example, 1036p
    // Blu-ray video). Original + AAC still needs an HLS transcode when its
    // audio is unsupported by browsers, so its exact height must be valid.
    if !levels.contains(&source_height) {
        levels.insert(0, source_height);
    }
    let video_stream = streams.iter().find(|stream| stream["codec_type"] == "video");
    let response = QualityResponse {
        source_height,
        video_codec: video_stream.and_then(|stream| stream["codec_name"].as_str()).map(str::to_owned),
        video_profile: video_stream.and_then(|stream| stream["profile"].as_str()).map(str::to_owned),
        video_pix_fmt: video_stream.and_then(|stream| stream["pix_fmt"].as_str()).map(str::to_owned),
        start_time: probe["format"]["start_time"].as_str().and_then(|value| value.parse::<f64>().ok()).filter(|value| value.is_finite()).unwrap_or(0.0),
        levels,
        audio_codec: audio_codec.clone(),
        audio_compatible,
        audio_tracks,
        duration,
        browser_media_url: if audio_compatible {
            None
        } else {
            browser_media_ready_url(&state, &input, &query.video_path).await
        },
    };
    if modified > 0 {
        let mut cache = state.quality_cache.lock().await;
        cache.insert(query.video_path, (modified, response.clone()));
    }
    Ok(Json(response))
}

pub(crate) fn default_audio_stream(tracks: &[AudioTrack]) -> Option<u32> {
    tracks.iter().find(|track| matches!(track.language.trim().to_ascii_lowercase().as_str(), "en" | "eng" | "english"))
        .or_else(|| tracks.iter().find(|track| track.is_default)).or_else(|| tracks.first()).map(|track| track.stream_index)
}

pub(crate) async fn transcode(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<TranscodeQuery>,
) -> Result<Json<TranscodeResponse>, StatusCode> {
    let received = Instant::now();
    let input = safe_library_path(&state.library_root, &query.video_path)?;
    let start = query.start.unwrap_or(0.0).max(0.0).floor() as u64;
    let buffer_gb = query.buffer_gb.unwrap_or_else(default_playback_buffer_gb);
    if !valid_playback_buffer_gb(buffer_gb) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let session = query
        .session
        .filter(|value| !value.trim().is_empty() && value.len() <= 128)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let initiated_by = authenticated_user(&state, &headers)
        .await
        .map(|user| user.name);
    tracing::info!(
        reason = "playback_hls_request",
        video_path = %query.video_path,
        quality = %query.quality,
        start_seconds = start,
        buffer_gb,
        preload = query.preload,
        audio_stream = ?query.audio_stream,
        session = %session,
        attempt_id = ?query.attempt_id,
        "Received request that may launch FFmpeg"
    );
    if !state.ffmpeg_path.is_file() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let source = qualities(
        State(state.clone()),
        Query(VideoPathQuery {
            video_path: query.video_path.clone(),
        }),
    )
    .await?
    .0;
    let audio_stream = query.audio_stream.or_else(|| default_audio_stream(&source.audio_tracks));
    if let Some(stream) = audio_stream {
        if !source
            .audio_tracks
            .iter()
            .any(|track| track.stream_index == stream)
        {
            return Err(StatusCode::BAD_REQUEST);
        }
    }
    let subtitle_stream = if let Some(stream) = query.subtitle_stream {
        let embedded = embedded_subtitle_streams(&state, &input).await;
        if !embedded.iter().any(|track| track.index == stream && track.image) {
            return Err(StatusCode::BAD_REQUEST);
        }
        Some(stream)
    } else {
        None
    };
    if query.preload && query.quality == "auto" { return Err(StatusCode::BAD_REQUEST); }
    if query.quality == "auto" {
        if source.levels.is_empty() {
            return Err(StatusCode::UNPROCESSABLE_ENTITY);
        }
        let mut master = "#EXTM3U\n#EXT-X-VERSION:3\n".to_owned();
        let encoded_video_path = urlencoding::encode(&query.video_path);
        let encoded_session = urlencoding::encode(&session);
        let encoded_attempt = query
            .attempt_id
            .as_deref()
            .map(|id| format!("&attempt_id={}", urlencoding::encode(id)))
            .unwrap_or_default();
        let audio_param = audio_stream.map(|stream| format!("&audio_stream={stream}")).unwrap_or_default();
        let subtitle_param = subtitle_stream.map(|stream| format!("&subtitle_stream={stream}")).unwrap_or_default();
        for height in &source.levels {
            let bandwidth = bitrate_for_height(*height) * 1000;
            master.push_str(&format!(
                "#EXT-X-STREAM-INF:BANDWIDTH={bandwidth},RESOLUTION={}x{height}\n/api/transcode/variant?video_path={encoded_video_path}&height={height}&start={start}&session={encoded_session}{encoded_attempt}{audio_param}{subtitle_param}\n",
                height * 16 / 9,
            ));
        }
        let mut hasher = DefaultHasher::new();
        query.video_path.hash(&mut hasher);
        "auto".hash(&mut hasher);
        start.hash(&mut hasher);
        session.hash(&mut hasher);
        audio_stream.hash(&mut hasher);
        subtitle_stream.hash(&mut hasher);
        let key = format!("{:016x}", hasher.finish());
        let _guard = state.transcode_start_lock.lock().await;
        if !input.is_file() { return Err(StatusCode::NOT_FOUND); }
        let directory = state.transcodes_dir.join(&key);
        tokio::fs::create_dir_all(&directory)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        tokio::fs::write(directory.join("source-path.txt"), &query.video_path)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        tokio::fs::write(directory.join("master.m3u8"), master)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        return Ok(Json(TranscodeResponse {
            url: format!("/transcodes/{key}/master.m3u8"),
            offset: start as f64,
            session,
        }));
    }
    let height = query
        .quality
        .parse::<u32>()
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    if !source.levels.contains(&height) {
        return Err(StatusCode::BAD_REQUEST);
    }
    // Copying the video avoids encoding before the first segment exists, so
    // playback starts in a fraction of a second instead of after several.
    let probe_started = Instant::now();
    let copy_seek = if query.copy_video && height == source.source_height && subtitle_stream.is_none() {
        copy_video_seek(&state, &input, &source, start, audio_stream).await
    } else {
        None
    };
    tracing::info!(
        reason = "playback_hls_copy_decision",
        attempt_id = ?query.attempt_id,
        copy_seek = ?copy_seek,
        prepare_ms = received.elapsed().as_millis() as u64,
        keyframe_probe_ms = probe_started.elapsed().as_millis() as u64,
        "Chose HLS video mode"
    );
    let copy_video = copy_seek.is_some();
    let (key, url) = transcode_key_and_url(&query.video_path, height, start, audio_stream, subtitle_stream, copy_video);
    ensure_transcode(
        &state,
        &input,
        height,
        source.source_height,
        start,
        &key,
        &session,
        initiated_by,
        query.attempt_id.as_deref(),
        audio_stream,
        subtitle_stream,
        query.preload,
        copy_video,
    )
    .await?;
    Ok(Json(TranscodeResponse {
        url,
        offset: copy_seek.unwrap_or(start as f64),
        session,
    }))
}

/// A stream-copied preload is never truncated: cutting a copy at an arbitrary
/// time ends mid-GOP, and appending the rest later splices a keyframe-less
/// start onto it. Copy preloads instead run the normal copy remux (which cuts
/// only on keyframes) and the real start joins that same job, so only
/// re-encoded preloads are time-bounded and appended to.
pub(crate) fn is_bounded_preload(preload: bool, copy_video: bool) -> bool {
    preload && !copy_video
}

pub(crate) fn copy_video_seek_probe_args(
    input: &Path,
    start: u64,
    audio_stream: Option<u32>,
) -> Vec<std::ffi::OsString> {
    let audio_map = audio_stream
        .map(|stream| format!("0:{stream}"))
        .unwrap_or_else(|| "0:a:0?".to_owned());
    let mut args = vec![
        std::ffi::OsString::from("-v"),
        std::ffi::OsString::from("error"),
        std::ffi::OsString::from("-noaccurate_seek"),
        std::ffi::OsString::from("-ss"),
        std::ffi::OsString::from(start.to_string()),
        std::ffi::OsString::from("-i"),
        input.as_os_str().to_owned(),
    ];
    for arg in ["-map", "0:v:0", "-map", &audio_map, "-c", "copy", "-t", "1", "-f", "framecrc", "-"] {
        args.push(std::ffi::OsString::from(arg));
    }
    args
}

/// When the source video is browser-safe H.264, probes the exact landing
/// timestamp produced by `-noaccurate_seek -ss <start>` and verifies that
/// mapped audio starts alongside video before enabling video stream-copy.
pub(crate) async fn copy_video_seek(
    state: &AppState,
    input: &Path,
    source: &QualityResponse,
    start: u64,
    audio_stream: Option<u32>,
) -> Option<f64> {
    if !video_codec_is_remux_safe(source.video_codec.as_deref()?) { return None; }
    if !matches!(source.video_pix_fmt.as_deref()?, "yuv420p" | "yuvj420p") { return None; }
    if start == 0 { return Some(0.0); }
    let output = hidden_async_command(&state.ffmpeg_path)
        .args(copy_video_seek_probe_args(input, start, audio_stream))
        .output()
        .await
        .ok()
        .filter(|output| output.status.success())?;
    parse_copy_video_seek_probe(&String::from_utf8_lossy(&output.stdout), start)
}

pub(crate) fn parse_framecrc_timebase(line: &str) -> Option<(usize, f64)> {
    let rest = line.trim().strip_prefix("#tb ")?;
    let (stream, frac) = rest.split_once(':')?;
    let stream = stream.trim().parse::<usize>().ok()?;
    let (num, den) = frac.trim().split_once('/')?;
    let num = num.trim().parse::<f64>().ok()?;
    let den = den.trim().parse::<f64>().ok()?;
    if !num.is_finite() || !den.is_finite() || num <= 0.0 || den <= 0.0 {
        return None;
    }
    Some((stream, num / den))
}

pub(crate) fn parse_framecrc_packet_seconds(line: &str, stream_index: usize, timebase: f64) -> Option<f64> {
    let mut fields = line.split(',').map(str::trim);
    let stream = fields.next()?.parse::<usize>().ok()?;
    if stream != stream_index {
        return None;
    }
    let dts = fields.next()?;
    let pts = fields.next()?;
    let raw_ticks = pts
        .parse::<i64>()
        .ok()
        .or_else(|| dts.parse::<i64>().ok())?;
    let seconds = raw_ticks as f64 * timebase;
    seconds.is_finite().then_some(seconds)
}

pub(crate) fn parse_copy_video_seek_probe(output: &str, start: u64) -> Option<f64> {
    let mut tb0: Option<f64> = None;
    let mut tb1: Option<f64> = None;
    let mut v0_rel: Option<f64> = None;
    let mut a0_rel: Option<f64> = None;
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with("#tb ") {
            if let Some((stream, tb)) = parse_framecrc_timebase(trimmed) {
                match stream {
                    0 => tb0 = Some(tb),
                    1 => tb1 = Some(tb),
                    _ => {}
                }
            }
            continue;
        }
        if trimmed.starts_with('#') {
            continue;
        }
        if v0_rel.is_none() {
            if let Some(tb) = tb0 {
                if let Some(sec) = parse_framecrc_packet_seconds(trimmed, 0, tb) {
                    v0_rel = Some(sec);
                    continue;
                }
            }
        }
        if a0_rel.is_none() {
            if let Some(tb) = tb1 {
                if let Some(sec) = parse_framecrc_packet_seconds(trimmed, 1, tb) {
                    a0_rel = Some(sec);
                }
            }
        }
    }
    let v0_rel = v0_rel?;
    if !(-15.0..=1.0).contains(&v0_rel) {
        return None;
    }
    if tb1.is_some() {
        let a0_rel = a0_rel?;
        if (a0_rel - v0_rel).abs() > 0.5 {
            return None;
        }
    }
    Some((start as f64 + v0_rel).max(0.0))
}

pub(crate) async fn auto_transcode_variant(
    State(state): State<AppState>,
    Query(query): Query<AutoTranscodeVariantQuery>,
) -> Result<Redirect, StatusCode> {
    if query.session.trim().is_empty() || query.session.len() > 128 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let input = safe_library_path(&state.library_root, &query.video_path)?;
    let source = qualities(
        State(state.clone()),
        Query(VideoPathQuery {
            video_path: query.video_path.clone(),
        }),
    )
    .await?
    .0;
    if !source.levels.contains(&query.height) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let audio_stream = query.audio_stream.or_else(|| default_audio_stream(&source.audio_tracks));
    if let Some(stream) = audio_stream {
        if !source
            .audio_tracks
            .iter()
            .any(|track| track.stream_index == stream)
        {
            return Err(StatusCode::BAD_REQUEST);
        }
    }
    let subtitle_stream = if let Some(stream) = query.subtitle_stream {
        let embedded = embedded_subtitle_streams(&state, &input).await;
        if !embedded.iter().any(|track| track.index == stream && track.image) {
            return Err(StatusCode::BAD_REQUEST);
        }
        Some(stream)
    } else {
        None
    };
    let (key, url) =
        transcode_key_and_url(&query.video_path, query.height, query.start, audio_stream, subtitle_stream, false);
    // Auto plays one rendition at a time: switching height retires the
    // session's previous variant instead of encoding every level in parallel.
    release_session_transcodes(&state, &query.session, Some(&key), "auto_variant_switched").await;
    ensure_transcode(
        &state,
        &input,
        query.height,
        source.source_height,
        query.start,
        &key,
        &query.session,
        None,
        query.attempt_id.as_deref(),
        audio_stream,
        subtitle_stream,
        false,
        false,
    )
    .await?;
    Ok(Redirect::temporary(&url))
}

pub(crate) async fn cancel_transcode(
    State(state): State<AppState>,
    Query(query): Query<CancelTranscodeQuery>,
) -> StatusCode {
    release_session_transcodes(&state, &query.session, None, "last_viewer_left").await;
    StatusCode::NO_CONTENT
}

/// Detach `session` from every transcode except `keep_key` and stop the jobs
/// it leaves without viewers.
pub(crate) async fn release_session_transcodes(
    state: &AppState,
    session: &str,
    keep_key: Option<&str>,
    reason: &'static str,
) {
    // Serialize cancellation with startup directory ownership. A following
    // session can then join the same child instead of observing a transient
    // marker with no registered process.
    let _start_guard = state.transcode_start_lock.lock().await;
    let mut stopped = Vec::new();
    {
        let mut active = state.active_transcodes.lock().await;
        let keys = active
            .iter_mut()
            .filter(|(key, _)| keep_key != Some(key.as_str()))
            .filter_map(|(key, transcode)| {
                let removed = transcode.sessions.remove(session);
                // A variant switch only touches this session's own jobs; a
                // full cancel keeps its old sweep of viewerless jobs.
                if keep_key.is_some() && !removed {
                    return None;
                }
                transcode.sessions.is_empty().then(|| key.clone())
            })
            .collect::<Vec<_>>();
        for key in keys {
            if let Some(transcode) = active.remove(&key) {
                stopped.push((key, transcode));
            }
        }
    }

    for (key, mut transcode) in stopped {
        let still_running = transcode.child.try_wait().ok().flatten().is_none();
        if still_running {
            let _ = transcode.child.start_kill();
            let _ = transcode.child.wait().await;
            let mut removed = false;
            for attempt in 0..5 {
                match tokio::fs::remove_dir_all(&transcode.directory).await {
                    Ok(()) => {
                        removed = true;
                        break;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        removed = true;
                        break;
                    }
                    Err(_) if attempt < 4 => {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                    Err(error) => {
                        tracing::warn!(
                            transcode_key = %key,
                            directory = %transcode.directory.display(),
                            error = %error,
                            "Could not remove cancelled partial HLS cache"
                        );
                    }
                }
            }
            if !removed {
                let _ = tokio::fs::remove_file(transcode.directory.join("started")).await;
            }
            tracing::info!(transcode_key = %key, session = %session, pid = ?transcode.child.id(), video_path = %transcode.video_path, initiated_by = ?transcode.initiated_by, reason, "Stopped unused FFmpeg transcode");
        }
    }
}

pub(crate) async fn stop_transcodes_for_path(state: &AppState, path: &str) {
    let path = path.trim_end_matches('/');
    let prefix = format!("{path}/");
    let mut stopped = Vec::new();
    {
        let mut active = state.active_transcodes.lock().await;
        let keys = active
            .iter()
            .filter_map(|(key, transcode)| {
                (transcode.video_path == path || transcode.video_path.starts_with(&prefix))
                    .then(|| key.clone())
            })
            .collect::<Vec<_>>();
        for key in keys {
            if let Some(transcode) = active.remove(&key) {
                stopped.push((key, transcode));
            }
        }
    }
    for (key, mut transcode) in stopped {
        if transcode.child.try_wait().ok().flatten().is_none() {
            let _ = transcode.child.start_kill();
            let _ = transcode.child.wait().await;
        }
        if let Err(error) = tokio::fs::remove_dir_all(&transcode.directory).await {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(
                    transcode_key = %key,
                    directory = %transcode.directory.display(),
                    %error,
                    "Could not remove transcode cache before trashing media"
                );
            }
        }
        tracing::info!(transcode_key = %key, path, pid = ?transcode.child.id(), initiated_by = ?transcode.initiated_by, reason = "media_trashed", "Stopped active FFmpeg transcode before trashing media");
    }
}

// Legacy logs can refer to the previous location of the media root.
pub(crate) fn logical_transcode_source(source: &str, library_root: &Path) -> Option<String> {
    let source = source.replace('\\', "/");
    let root = library_root.to_string_lossy().replace('\\', "/");
    let relative = if let Some(relative) = source.strip_prefix(&format!("{root}/")) {
        relative
    } else if let Some((_, relative)) = source.split_once("/TariqsMediaServer/") {
        relative
    } else if let Some((_, relative)) = source.split_once("/TariqsMeidaServer/") {
        relative
    } else if !Path::new(&source).is_absolute() && !source.contains(':') {
        source.as_str()
    } else {
        return None;
    };
    if !safe_relative_path(relative) { return None; }
    Some(relative.to_owned())
}

pub(crate) fn transcode_cache_source(directory: &Path, library_root: &Path) -> Option<String> {
    if let Ok(source) = std::fs::read_to_string(directory.join("source-path.txt")) {
        return logical_transcode_source(source.trim(), library_root);
    }
    // Old automatic-quality master playlists include the source in each URL.
    if let Ok(master) = std::fs::read_to_string(directory.join("master.m3u8")) {
        for line in master.lines() {
            if let Some((_, query)) = line.split_once('?') {
                for parameter in query.split('&') {
                    if let Some(encoded) = parameter.strip_prefix("video_path=") {
                        let source = urlencoding::decode(encoded).ok()?;
                        return logical_transcode_source(&source, library_root);
                    }
                }
            }
        }
    }
    // Read only through the input header, even for large FFmpeg logs.
    use std::io::BufRead;
    let log = std::fs::File::open(directory.join("ffmpeg.log")).ok()?;
    for line in std::io::BufReader::new(log).lines().take(256) {
        let line = line.ok()?;
        if line.starts_with("Input #0,") {
            let (_, source) = line.split_once(", from '")?;
            return logical_transcode_source(source.strip_suffix("':")?, library_root);
        }
    }
    None
}

pub(crate) async fn write_transcode_source(state: &AppState, input: &Path, directory: &Path) -> Result<(), StatusCode> {
    let source = input.strip_prefix(&state.library_root)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .to_string_lossy().replace('\\', "/");
    tokio::fs::write(directory.join("source-path.txt"), source).await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

pub(crate) fn remove_transcode_caches(root: &Path, library_root: &Path, original_path: &str) -> std::io::Result<usize> {
    let directories = match std::fs::read_dir(&root) {
        Ok(directories) => directories,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    let mut removed = 0;
    for directory in directories {
        let directory = directory?;
        // Never follow a cache-directory symlink outside this cache root.
        if !directory.file_type()?.is_dir() { continue; }
        if transcode_cache_source(&directory.path(), &library_root)
            .is_some_and(|source| path_is_within(&source, &original_path)) {
            match std::fs::remove_dir_all(directory.path()) {
                Ok(()) => removed += 1,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
                Err(error) => return Err(error),
            }
        }
    }
    Ok(removed)
}

pub(crate) async fn remove_transcodes_for_trash_entry(state: &AppState, entry: &TrashEntry) -> std::io::Result<()> {
    // Serialize cache creation and removal; stop any remaining child first.
    let _guard = state.transcode_start_lock.lock().await;
    stop_transcodes_for_path(state, &entry.original_path).await;
    let root = state.transcodes_dir.clone();
    let library_root = state.library_root.clone();
    let original_path = entry.original_path.replace('\\', "/");
    let removed = tokio::task::spawn_blocking(move || -> std::io::Result<usize> {
        remove_transcode_caches(&root, &library_root, &original_path)
    }).await.map_err(std::io::Error::other)?;
    let removed = removed.map_err(|error| {
        tracing::error!(path = %entry.original_path, %error, "Could not discard HLS transcodes for permanently deleted media");
        error
    })?;
    tracing::info!(path = %entry.original_path, removed, "Discarded HLS transcodes for permanently deleted media");
    Ok(())
}

pub(crate) fn transcode_key_and_url(
    video_path: &str,
    height: u32,
    start: u64,
    audio_stream: Option<u32>,
    subtitle_stream: Option<u32>,
    copy_video: bool,
) -> (String, String) {
    let mut hasher = DefaultHasher::new();
    // Keep this version in the cache key so streams produced with an older,
    // browser-incompatible pixel format are never reused.
    "v16-accurate-seek-av-timing"
        .hash(&mut hasher);
    if copy_video { "copy-video-noaccurate-v2".hash(&mut hasher); }
    video_path.hash(&mut hasher);
    height.hash(&mut hasher);
    start.hash(&mut hasher);
    audio_stream.hash(&mut hasher);
    subtitle_stream.hash(&mut hasher);
    let key = format!("{:016x}", hasher.finish());
    let url = format!("/transcodes/{key}/stream.m3u8");
    (key, url)
}

pub(crate) fn bitrate_for_height(height: u32) -> u32 {
    match height {
        721.. => 6000,
        720 => 3500,
        480 => 1800,
        _ => 900,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreloadedHlsAction {
    ReuseComplete,
    AppendPrefix,
    ReplaceClean,
    StartFresh,
}

pub(crate) fn resolve_preloaded_hls_action(
    is_preloaded: bool,
    preload: bool,
    copy_video: bool,
    playlist_complete: bool,
) -> PreloadedHlsAction {
    if playlist_complete && (!is_preloaded || (preload && !copy_video)) {
        PreloadedHlsAction::ReuseComplete
    } else if is_preloaded && !preload && !copy_video && playlist_complete {
        PreloadedHlsAction::AppendPrefix
    } else if is_preloaded && copy_video {
        PreloadedHlsAction::ReplaceClean
    } else {
        PreloadedHlsAction::StartFresh
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_hls_ffmpeg_args(
    input: &Path,
    height: u32,
    start: u64,
    prefix_seconds: f64,
    audio_stream: Option<u32>,
    subtitle_stream: Option<u32>,
    preload: bool,
    copy_video: bool,
    software_video: bool,
    segment_pattern: &Path,
    playlist: &Path,
) -> Vec<std::ffi::OsString> {
    let hls_segment_seconds = HLS_SEGMENT_SECONDS.to_string();
    let force_key_frames_expr = format!("expr:gte(t,n_forced*{hls_segment_seconds})");
    let mut args = vec![std::ffi::OsString::from("-y")];
    let push_args = |target: &mut Vec<std::ffi::OsString>, items: &[&str]| {
        target.extend(items.iter().map(std::ffi::OsString::from));
    };
    // Bitmap PGS captions cannot be delivered as browser WebVTT. When the
    // user selects one, decode and overlay it in FFmpeg instead. This is a
    // separate CPU path because the subtitle decoder produces software frames.
    if subtitle_stream.is_none() && !software_video && !copy_video {
        push_args(&mut args, &[
            "-init_hw_device",
            "d3d11va=d3d",
            "-init_hw_device",
            "opencl=ocl@d3d",
            "-filter_hw_device",
            "ocl",
            "-hwaccel",
            "d3d11va",
            "-hwaccel_device",
            "d3d",
            "-hwaccel_output_format",
            "d3d11",
            "-extra_hw_frames",
            "64",
        ]);
    }
    push_args(&mut args, &["-readrate", "16"]);
    let input_start = if copy_video { start as f64 } else { start as f64 + prefix_seconds };
    if input_start > 0.0 {
        if copy_video {
            push_args(&mut args, &["-noaccurate_seek", "-ss", &start.to_string()]);
        } else {
            push_args(&mut args, &["-ss", &input_start.to_string()]);
            if subtitle_stream.is_some() {
                // Input seeking normally resets PGS timestamps while the subtitle
                // decoder keeps their original timing. Preserve and rebase both
                // streams so a resumed local-caption playback is never black.
                push_args(&mut args, &["-copyts", "-start_at_zero"]);
            }
        }
    }
    args.push(std::ffi::OsString::from("-i"));
    args.push(input.as_os_str().to_owned());
    if is_bounded_preload(preload, copy_video) {
        // Cache about ten seconds, then exit. Never encode an unseen episode.
        push_args(&mut args, &["-t", "12"]);
    }
    if let Some(subtitle_stream) = subtitle_stream {
        let filter = format!("[0:v:0][0:{subtitle_stream}]overlay,scale=-2:{height},format=yuv420p[video]");
        push_args(&mut args, &["-filter_complex", &filter, "-map", "[video]"]);
    } else {
        push_args(&mut args, &["-map", "0:v:0"]);
    }
    if let Some(audio_stream) = audio_stream {
        let map = format!("0:{audio_stream}");
        push_args(&mut args, &["-map", &map]);
    } else {
        push_args(&mut args, &["-map", "0:a:0?"]);
    }
    if copy_video {
        push_args(&mut args, &["-c:v", "copy"]);
    } else if subtitle_stream.is_none() && !software_video {
        // AMF H.264 accepts 8-bit NV12 only. Keep this conversion even when
        // source height matches: Main 10 sources otherwise reach AMF as P010.
        let vf = format!("hwmap=derive_device=opencl,scale_opencl=w=-2:h={height}:format=nv12,hwdownload,format=nv12");
        let bitrate = format!("{}k", bitrate_for_height(height));
        let bufsize = format!("{}k", bitrate_for_height(height) * 2);
        push_args(&mut args, &[
            "-vf",
            &vf,
            "-c:v",
            "h264_amf",
            "-usage",
            "transcoding",
            "-quality",
            "balanced",
            "-rc",
            "cbr",
            "-profile:v",
            "high",
            "-b:v",
            &bitrate,
            "-maxrate",
            &bitrate,
            "-bufsize",
            &bufsize,
        ]);
    } else {
        push_args(&mut args, &[
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "20",
            "-pix_fmt",
            "yuv420p",
            "-profile:v",
            "high",
            "-threads",
            "4",
        ]);
    }
    if !copy_video {
        push_args(&mut args, &["-force_key_frames", &force_key_frames_expr, "-g", "48", "-keyint_min", "48"]);
    }
    let hls_flags = if prefix_seconds > 0.0 {
        "independent_segments+append_list"
    } else {
        "independent_segments"
    };
    if copy_video && start > 0 {
        push_args(&mut args, &["-avoid_negative_ts", "make_zero"]);
    }
    push_args(&mut args, &[
        "-c:a",
        "aac",
        "-ac",
        "2",
        "-ar",
        "48000",
        "-b:a",
        "256k",
        "-f",
        "hls",
        "-hls_time",
        &hls_segment_seconds,
        "-hls_list_size",
        "0",
        "-hls_playlist_type",
        "event",
        "-hls_flags",
        hls_flags,
        "-hls_segment_filename",
    ]);
    args.push(segment_pattern.as_os_str().to_owned());
    args.push(playlist.as_os_str().to_owned());
    args
}

pub(crate) async fn ensure_transcode(
    state: &AppState,
    input: &Path,
    height: u32,
    source_height: u32,
    start: u64,
    key: &str,
    session: &str,
    initiated_by: Option<String>,
    attempt_id: Option<&str>,
    audio_stream: Option<u32>,
    subtitle_stream: Option<u32>,
    preload: bool,
    copy_video: bool,
) -> Result<(), StatusCode> {
    let startup_segments = if copy_video { 1 } else { HLS_STARTUP_SEGMENTS };
    // This lock only protects inspecting/replacing the shared HLS directory
    // and registering the child. Do not hold it while waiting for FFmpeg's
    // first segment: a replacement player session must be able to join the
    // active transcode (or cancel it) immediately.
    // A bounded preload must finish before appending the continuous stream.
    // Release the start lock between checks so other viewers can start/cancel.
    let waiting = Instant::now();
    let start_guard = loop {
        let guard = state.transcode_start_lock.lock().await;
        let mut active = state.active_transcodes.lock().await;
        let wait = active.get_mut(key).is_some_and(|job| job.preload && job.child.try_wait().ok().flatten().is_none());
        if !wait { break guard; }
        drop(active); drop(guard);
        if waiting.elapsed() > Duration::from_secs(60) { return Err(StatusCode::SERVICE_UNAVAILABLE); }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    if !input.is_file() { return Err(StatusCode::NOT_FOUND); }
    transcode_retention::note_access(key);
    let directory = state.transcodes_dir.join(key);
    let playlist = directory.join("stream.m3u8");
    // Backfill ownership when reusing caches created before source tracking.
    if directory.is_dir() {
        write_transcode_source(state, input, &directory).await?;
    }
    let preloaded_marker = directory.join("preloaded");
    let is_preloaded = preloaded_marker.is_file();
    let playlist_complete = playlist_is_complete(&playlist).await;
    let mut prefix_seconds = 0.0;
    match resolve_preloaded_hls_action(is_preloaded, preload, copy_video, playlist_complete) {
        PreloadedHlsAction::ReuseComplete => {
            tracing::info!(
                reason = "playback_hls_cache_reuse",
                transcode_key = %key,
                session = %session,
                attempt_id = ?attempt_id,
                input = %input.display(),
                height,
                start_seconds = start,
                "Reused completed HLS cache without launching FFmpeg"
            );
            return Ok(());
        }
        PreloadedHlsAction::AppendPrefix => {
            let contents = tokio::fs::read_to_string(&playlist).await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            prefix_seconds = playlist_segments_with_durations(&contents).iter().map(|(_, duration)| duration).sum();
            // Remove ENDLIST before the player attaches; hls.js must keep polling.
            tokio::fs::write(&playlist, contents.replace("#EXT-X-ENDLIST", "")).await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            state.active_transcodes.lock().await.remove(key);
            let _ = tokio::fs::remove_file(&preloaded_marker).await;
        }
        PreloadedHlsAction::ReplaceClean => {
            if directory.is_dir() {
                let _ = tokio::fs::remove_dir_all(&directory).await;
            }
        }
        PreloadedHlsAction::StartFresh => {}
    }
    tokio::fs::create_dir_all(&directory).await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let marker = directory.join("started");
    if prefix_seconds == 0.0 && directory.is_dir() && playlist.is_file() && !marker.is_file() {
        tokio::fs::remove_dir_all(&directory)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        tokio::fs::create_dir_all(&directory)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    }
    if prefix_seconds == 0.0 && marker.is_file() {
        let joined_active = {
            let mut active = state.active_transcodes.lock().await;
            if let Some(transcode) = active.get_mut(key) {
                transcode.sessions.insert(session.to_owned());
                true
            } else {
                false
            }
        };
        if joined_active {
            tracing::info!(
                reason = "playback_hls_active_transcode_join",
                transcode_key = %key,
                session = %session,
                attempt_id = ?attempt_id,
                input = %input.display(),
                height,
                start_seconds = start,
                "Joined active FFmpeg transcode without launching another process"
            );
            drop(start_guard);
            return wait_for_playlist(state, key, &playlist, attempt_id, startup_segments).await;
        }
        // A marker without an active child cannot ever produce a playlist.
        // This commonly follows a rapid player-session replacement; waiting
        // for the marker's 30-second expiry made the next episode appear to
        // hang before it could start its own transcode.
        tracing::warn!(
            reason = "orphaned_transcode_start_marker",
            transcode_key = %key,
            input = %input.display(),
            "Discarding HLS startup marker with no active FFmpeg child"
        );
        tokio::fs::remove_dir_all(&directory)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        tokio::fs::create_dir_all(&directory)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    }
    write_transcode_source(state, input, &directory).await?;
    tokio::fs::write(&marker, b"")
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let segment_pattern = directory.join("segment_%05d.ts");
    let log = std::fs::File::create(directory.join("ffmpeg.log"))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let log_err = log
        .try_clone()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    // Stream-copied seeks must use -noaccurate_seek with -avoid_negative_ts make_zero
    // so both video and encoded audio start together from the landed keyframe.
    // Otherwise encode both timelines accurately (CPU H.264 avoids D3D/OpenCL hangs).
    let software_video = if !copy_video && height == source_height && subtitle_stream.is_none() {
        hidden_async_command(&state.ffprobe_path)
            .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=codec_name", "-of", "default=noprint_wrappers=1:nokey=1"])
            .arg(input)
            .output().await.ok()
            .filter(|output| output.status.success())
            .is_some_and(|output| video_codec_is_remux_safe(String::from_utf8_lossy(&output.stdout).trim()))
    } else { false };
    let bounded_preload = is_bounded_preload(preload, copy_video);
    if bounded_preload {
        tokio::fs::write(&preloaded_marker, b"").await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    }
    let mut command = hidden_async_command(&state.ffmpeg_path);
    command
        .args(build_hls_ffmpeg_args(
            input,
            height,
            start,
            prefix_seconds,
            audio_stream,
            subtitle_stream,
            preload,
            copy_video,
            software_video,
            &segment_pattern,
            &playlist,
        ))
        .stdout(log)
        .stderr(log_err)
        .kill_on_drop(true);
    let child = command
        .spawn()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    tracing::info!(
        reason = "playback_hls_new_transcode",
        software_video,
        copy_video,
        preload,
        prefix_seconds,
        audio_stream = ?audio_stream,
        subtitle_stream = ?subtitle_stream,
        transcode_key = %key,
        session = %session,
        attempt_id = ?attempt_id,
        input = %input.display(),
        output = %playlist.display(),
        ffmpeg = %state.ffmpeg_path.display(),
        pid = ?child.id(),
        height,
        source_height,
        start_seconds = start,
        "Launched continuous FFmpeg HLS transcode"
    );
    state.active_transcodes.lock().await.insert(
        key.to_owned(),
        ActiveTranscode {
            preload: bounded_preload,
            child,
            directory: directory.clone(),
            sessions: BTreeSet::from([session.to_owned()]),
            video_path: input
                .strip_prefix(&state.library_root)
                .unwrap_or(input)
                .to_string_lossy()
                .replace('\\', "/"),
            quality: format!("{height}p"),
            started_at: unix_now(),
            initiated_by,
        },
    );
    drop(start_guard);
    if bounded_preload {
        for _ in 0..600 {
            if playlist_is_complete(&playlist).await {
                tracing::info!(reason = "playback_next_preloaded", transcode_key = %key, "Next episode prefix ready");
                return Ok(());
            }
            if state.active_transcodes.lock().await.get_mut(key).is_none_or(|job| job.child.try_wait().ok().flatten().is_some()) {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    // A copy preload keeps remuxing in the background; hand back once there is
    // a few segments' worth to cache. The real start joins the same job.
    let startup_segments = if preload { HLS_STARTUP_SEGMENTS } else { startup_segments };
    wait_for_playlist(state, key, &playlist, attempt_id, startup_segments).await
}

pub(crate) async fn wait_for_playlist(
    state: &AppState,
    key: &str,
    playlist: &Path,
    attempt_id: Option<&str>,
    startup_segments: usize,
) -> Result<(), StatusCode> {
    let started = std::time::Instant::now();
    for _ in 0..600 {
        if let Some(segment_count) =
            playlist_playable_segment_count(playlist, startup_segments).await
        {
            tracing::info!(
                target: "tms_server::playback",
                reason = "playback_hls_ready",
                transcode_key = %key,
                attempt_id = ?attempt_id,
                segment_count,
                minimum_segments = startup_segments,
                wait_ms = started.elapsed().as_millis() as u64,
                "HLS transcode playlist ready for playback"
            );
            return Ok(());
        }
        let exited = {
            let mut active = state.active_transcodes.lock().await;
            if !active.contains_key(key) {
                // A newer seek or quality request cancelled this job. 410 tells
                // the player the request was superseded, not that playback failed.
                tracing::info!(
                    target: "tms_server::playback",
                    reason = "playback_hls_superseded",
                    transcode_key = %key,
                    attempt_id = ?attempt_id,
                    wait_ms = started.elapsed().as_millis() as u64,
                    "HLS request superseded before its playlist was ready"
                );
                return Err(StatusCode::GONE);
            }
            active
                .get_mut(key)
                .and_then(|transcode| transcode.child.try_wait().ok().flatten())
                .is_some()
        };
        if exited {
            if let Some(transcode) = state.active_transcodes.lock().await.remove(key) {
                tracing::warn!(
                    transcode_key = %key,
                    pid = ?transcode.child.id(),
                    video_path = %transcode.video_path,
                    initiated_by = ?transcode.initiated_by,
                    attempt_id = ?attempt_id,
                    reason = "ffmpeg_exited_before_playlist",
                    "FFmpeg transcode ended before playback became ready"
                );
            }
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tracing::warn!(
        target: "tms_server::playback",
        reason = "playback_hls_ready_timeout",
        transcode_key = %key,
        attempt_id = ?attempt_id,
        minimum_segments = startup_segments,
        wait_ms = started.elapsed().as_millis() as u64,
        "Timed out waiting for the first HLS segment"
    );
    Err(StatusCode::SERVICE_UNAVAILABLE)
}

pub(crate) fn playlist_segment_names(contents: &str) -> Vec<&str> {
    contents
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect()
}

#[allow(dead_code)]
pub(crate) fn playlist_segments_with_durations(contents: &str) -> Vec<(&str, f64)> {
    let mut pending_duration = None;
    let mut segments = Vec::new();
    for line in contents.lines() {
        if let Some(duration) = line.strip_prefix("#EXTINF:") {
            pending_duration = duration
                .split(',')
                .next()
                .and_then(|value| value.parse::<f64>().ok())
                .filter(|value| value.is_finite() && *value > 0.0);
        } else if !line.is_empty() && !line.starts_with('#') {
            if let Some(duration) = pending_duration.take() {
                segments.push((line, duration));
            }
        }
    }
    segments
}

#[allow(dead_code)]
pub(crate) async fn playlist_playable_buffer(playlist: &Path, minimum_seconds: f64) -> Option<(usize, f64)> {
    let Ok(contents) = tokio::fs::read_to_string(playlist).await else {
        return None;
    };
    let segments = playlist_segments_with_durations(&contents);
    let Some(directory) = playlist.parent() else {
        return None;
    };
    let mut buffered_seconds = 0.0;
    for (segment, duration) in &segments {
        if !directory.join(segment).is_file() {
            return None;
        }
        buffered_seconds += duration;
    }
    let complete = contents.contains("#EXT-X-ENDLIST");
    if buffered_seconds < minimum_seconds && !(complete && !segments.is_empty()) {
        return None;
    }
    if complete
        || tokio::fs::metadata(playlist)
            .await
            .ok()
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age < Duration::from_secs(20))
    {
        Some((segments.len(), buffered_seconds))
    } else {
        None
    }
}

pub(crate) async fn playlist_playable_segment_count(playlist: &Path, min_segments: usize) -> Option<usize> {
    let Ok(contents) = tokio::fs::read_to_string(playlist).await else {
        return None;
    };
    let segments = playlist_segment_names(&contents);
    if segments.is_empty() || (segments.len() < min_segments && !contents.contains("#EXT-X-ENDLIST")) {
        return None;
    }
    let Some(directory) = playlist.parent() else {
        return None;
    };
    for segment in segments.iter().take(min_segments) {
        if !directory.join(segment).is_file() {
            return None;
        }
    }
    if contents.contains("#EXT-X-ENDLIST") {
        return Some(segments.len());
    }
    tokio::fs::metadata(playlist)
        .await
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age < Duration::from_secs(20))
        .then_some(segments.len())
}

pub(crate) async fn playlist_is_playable(playlist: &Path) -> bool {
    playlist_playable_segment_count(playlist, 1).await.is_some()
}

pub(crate) async fn playlist_is_complete(playlist: &Path) -> bool {
    tokio::fs::read_to_string(playlist)
        .await
        .is_ok_and(|contents| contents.contains("#EXT-X-ENDLIST"))
        && playlist_is_playable(playlist).await
}

/// Seconds after the last playback heartbeat that a viewer still counts as
/// watching. Restart scripts defer swapping the server while this is active.
pub(crate) const PLAYBACK_ACTIVE_WINDOW_SECONDS: u64 = 60;

pub(crate) fn recent_playback_count(reported_at: impl Iterator<Item = u64>, now: u64) -> usize {
    reported_at
        .filter(|reported| now.saturating_sub(*reported) <= PLAYBACK_ACTIVE_WINDOW_SECONDS)
        .count()
}

/// Counts only, no user or media details, so local scripts can poll it
/// without credentials.
pub(crate) async fn playback_active(State(state): State<AppState>) -> Json<Value> {
    let transcodes = state
        .active_transcodes
        .lock()
        .await
        .values()
        .filter(|job| !job.preload && !job.sessions.is_empty())
        .count();
    let viewers = recent_playback_count(
        state.active_playback.lock().await.values().map(|playback| playback.reported_at),
        unix_now(),
    );
    Json(serde_json::json!({
        "active": transcodes > 0 || viewers > 0,
        "transcodes": transcodes,
        "viewers": viewers,
        "windowSeconds": PLAYBACK_ACTIVE_WINDOW_SECONDS,
    }))
}
