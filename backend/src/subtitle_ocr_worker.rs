//! Background conversion of picture subtitles to text.
use super::*;

// ---------------------------------------------------------------------------
// Image subtitle (PGS) to text conversion.
//
// Bitmap subtitles are OCR'd once in the background and cached as WebVTT in
// the data directory, so the player renders them like any other text track.
// The library backlog only runs while the computer is idle and nobody is
// playing; a file somebody opens jumps the queue and runs at idle CPU priority.
// ---------------------------------------------------------------------------

pub(crate) const SUBTITLE_TEXT_VERSION: &str = "ocr-v2";

pub(crate) const SUBTITLE_OCR_BATCH: usize = 40;

pub(crate) const SUBTITLE_OCR_RESCAN: Duration = Duration::from_secs(30 * 60);

pub(crate) const SUBTITLE_OCR_EXTRACT_SHARE: f64 = 0.3;

#[derive(Default)]
pub(crate) struct SubtitleOcrQueue {
    pub(crate) state: tokio::sync::Mutex<SubtitleOcrState>,
    pub(crate) notify: tokio::sync::Notify,
}

#[derive(Default)]
pub(crate) struct SubtitleOcrState {
    pub(crate) priority: std::collections::VecDeque<String>,
    pub(crate) backlog: std::collections::VecDeque<String>,
    /// Cache keys already queued by the backlog scanner in this process.
    pub(crate) queued_keys: HashSet<String>,
    /// Cache keys whose conversion failed; these fall back to burn-in.
    pub(crate) failed: HashSet<String>,
    pub(crate) current: Option<SubtitleOcrCurrent>,
    pub(crate) paused_until: Option<u64>,
    pub(crate) max_speed: bool,
    pub(crate) converted_files: usize,
    pub(crate) converted_tracks: usize,
}

pub(crate) struct SubtitleOcrCurrent {
    pub(crate) video_path: String,
    pub(crate) priority: bool,
    pub(crate) stage: &'static str,
    pub(crate) progress: f64,
    pub(crate) pid: Option<u32>,
    pub(crate) started_at: u64,
}

pub(crate) enum SubtitleOcrOutcome {
    Converted(usize),
    NothingToDo,
    Preempted,
    Failed(String),
}

impl SubtitleOcrQueue {
    pub(crate) async fn has_failed(&self, key: &str) -> bool {
        self.state.lock().await.failed.contains(key)
    }

    pub(crate) async fn progress_for(&self, video_path: &str) -> f64 {
        self.state
            .lock()
            .await
            .current
            .as_ref()
            .filter(|current| current.video_path == video_path)
            .map_or(0.0, |current| current.progress)
    }

    /// Moves a file someone is watching to the front of the queue.
    pub(crate) async fn prioritize(&self, video_path: &str) {
        let mut state = self.state.lock().await;
        if state.current.as_ref().is_some_and(|current| current.video_path == video_path) {
            return;
        }
        state.backlog.retain(|path| path != video_path);
        state.priority.retain(|path| path != video_path);
        state.priority.push_front(video_path.to_owned());
        drop(state);
        self.notify.notify_one();
    }

    pub(crate) async fn update(&self, stage: &'static str, progress: f64, pid: Option<u32>) {
        if let Some(current) = self.state.lock().await.current.as_mut() {
            current.stage = stage;
            current.progress = progress.clamp(0.0, 1.0);
            current.pid = pid;
        }
    }
}

pub(crate) async fn subtitle_text_key(video_path: &str, video: &Path) -> Option<String> {
    let metadata = tokio::fs::metadata(video).await.ok()?;
    Some(format!("{SUBTITLE_TEXT_VERSION}-{}", media_cache_key(video_path, &metadata)))
}

pub(crate) fn subtitle_text_path(state: &AppState, key: &str, stream_index: u32) -> PathBuf {
    state.subtitle_text_dir.join(key).join(format!("stream-{stream_index}.vtt"))
}

pub(crate) fn tesseract_path() -> Option<&'static Path> {
    static PATH: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    PATH.get_or_init(|| {
        if let Some(path) = env::var_os("TMS_TESSERACT").map(PathBuf::from).filter(|path| path.is_file()) {
            return Some(path);
        }
        let installed = PathBuf::from(r"C:\Program Files\Tesseract-OCR\tesseract.exe");
        if installed.is_file() {
            return Some(installed);
        }
        env::var_os("PATH").and_then(|paths| {
            env::split_paths(&paths)
                .flat_map(|dir| [dir.join("tesseract.exe"), dir.join("tesseract")])
                .find(|path| path.is_file())
        })
    })
    .as_deref()
}

pub(crate) fn low_priority_command(program: impl AsRef<std::ffi::OsStr>) -> tokio::process::Command {
    let mut command = hidden_async_command(program);
    #[cfg(windows)]
    command.as_std_mut().creation_flags(0x0800_0000 | IDLE_PRIORITY_CLASS);
    command.kill_on_drop(true);
    command
}

/// Whether a running job should stop: backlog work yields to files someone is
/// waiting on, to playback and other activity, and to an administrator pause.
pub(crate) async fn subtitle_ocr_should_yield(state: &AppState, priority: bool) -> bool {
    if priority {
        return false;
    }
    let (waiting, paused, max_speed) = {
        let queue = state.subtitle_ocr.state.lock().await;
        (
            !queue.priority.is_empty(),
            queue.paused_until.is_some_and(|until| until > unix_now()),
            queue.max_speed,
        )
    };
    waiting
        || paused
        || (playback_in_progress(state).await && playback_diagnostics::signal().pauses_background())
        || (!max_speed && !trickplay_idle_window(state).await)
}

pub(crate) async fn next_subtitle_ocr_job(state: &AppState) -> (String, bool) {
    loop {
        let backlog_ready = {
            let mut queue = state.subtitle_ocr.state.lock().await;
            if let Some(path) = queue.priority.pop_front() {
                return (path, true);
            }
            !queue.backlog.is_empty() && !queue.paused_until.is_some_and(|until| until > unix_now())
        };
        if backlog_ready && !subtitle_ocr_should_yield(state, false).await {
            if let Some(path) = state.subtitle_ocr.state.lock().await.backlog.pop_front() {
                return (path, false);
            }
        }
        tokio::select! {
            _ = state.subtitle_ocr.notify.notified() => {},
            _ = tokio::time::sleep(Duration::from_secs(60)) => {},
        }
    }
}

pub(crate) fn spawn_subtitle_ocr_worker(state: AppState) {
    supervise("subtitle-ocr", move || {
        let state = state.clone();
        async move {
            loop {
                let (video_path, priority) = next_subtitle_ocr_job(&state).await;
                let started = Instant::now();
                state.subtitle_ocr.state.lock().await.current = Some(SubtitleOcrCurrent {
                    video_path: video_path.clone(),
                    priority,
                    stage: "Checking tracks",
                    progress: 0.0,
                    pid: None,
                    started_at: unix_now(),
                });
                let outcome = convert_video_subtitles(&state, &video_path, priority).await;
                let mut queue = state.subtitle_ocr.state.lock().await;
                queue.current = None;
                match outcome {
                    SubtitleOcrOutcome::Converted(tracks) => {
                        queue.converted_files += 1;
                        queue.converted_tracks += tracks;
                        tracing::info!(video_path = %video_path, tracks, priority, seconds = started.elapsed().as_secs_f64(), "Converted image subtitles to text");
                    }
                    SubtitleOcrOutcome::NothingToDo => {}
                    SubtitleOcrOutcome::Preempted => {
                        tracing::info!(video_path = %video_path, "Paused image subtitle conversion for other activity");
                        if !queue.backlog.contains(&video_path) && !queue.priority.contains(&video_path) {
                            queue.backlog.push_front(video_path);
                        }
                    }
                    SubtitleOcrOutcome::Failed(error) => {
                        tracing::warn!(video_path = %video_path, %error, "Image subtitle conversion failed; burn-in remains available");
                    }
                }
            }
        }
    });
}

/// Queues every library file that may carry image subtitles. Files that were
/// already checked have a `complete` marker, so a rescan is only a directory walk.
pub(crate) fn spawn_subtitle_ocr_backlog_scanner(state: AppState) {
    supervise("subtitle-ocr-backlog", move || {
        let state = state.clone();
        async move {
            tokio::time::sleep(Duration::from_secs(120)).await;
            loop {
                if tesseract_path().is_some() {
                    let libraries = read_libraries(&state).await.into_keys().collect::<Vec<_>>();
                    let library_root = state.library_root.clone();
                    let text_dir = state.subtitle_text_dir.clone();
                    let scanned = tokio::task::spawn_blocking(move || scan_subtitle_ocr_candidates(&library_root, &libraries, &text_dir))
                        .await
                        .unwrap_or_default();
                    let (pending, valid_keys) = scanned;
                    let mut queued = 0;
                    {
                        let mut queue = state.subtitle_ocr.state.lock().await;
                        for (video_path, key) in pending {
                            if queue.failed.contains(&key) || !queue.queued_keys.insert(key) {
                                continue;
                            }
                            if !queue.priority.contains(&video_path) && !queue.backlog.contains(&video_path) {
                                queue.backlog.push_back(video_path);
                                queued += 1;
                            }
                        }
                    }
                    if queued > 0 {
                        tracing::info!(queued, "Queued library files for image subtitle conversion");
                        state.subtitle_ocr.notify.notify_one();
                    }
                    // Drop text converted for files that changed or were removed.
                    if let Ok(mut entries) = tokio::fs::read_dir(&state.subtitle_text_dir).await {
                        while let Ok(Some(entry)) = entries.next_entry().await {
                            let name = entry.file_name().to_string_lossy().into_owned();
                            if name.starts_with("ocr-") && !valid_keys.contains(&name) {
                                let _ = tokio::fs::remove_dir_all(entry.path()).await;
                            }
                        }
                    }
                }
                tokio::time::sleep(SUBTITLE_OCR_RESCAN).await;
            }
        }
    });
}

pub(crate) fn scan_subtitle_ocr_candidates(
    library_root: &Path,
    libraries: &[String],
    text_dir: &Path,
) -> (Vec<(String, String)>, HashSet<String>) {
    let mut pending = Vec::new();
    let mut valid = HashSet::new();
    for library in libraries {
        for entry in WalkDir::new(library_root.join(library)).follow_links(true).into_iter().filter_map(Result::ok) {
            let path = entry.path();
            let container = path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| matches!(extension.to_ascii_lowercase().as_str(), "mkv" | "m2ts" | "mts"));
            if !entry.file_type().is_file() || !container {
                continue;
            }
            let (Ok(relative), Ok(metadata)) = (path.strip_prefix(library_root), entry.metadata()) else { continue };
            let video_path = relative.to_string_lossy().replace('\\', "/");
            let key = format!("{SUBTITLE_TEXT_VERSION}-{}", media_cache_key(&video_path, &metadata));
            if !text_dir.join(&key).join("complete").is_file() {
                pending.push((video_path, key.clone()));
            }
            valid.insert(key);
        }
    }
    (pending, valid)
}

pub(crate) async fn probe_duration_seconds(state: &AppState, input: &Path) -> Option<f64> {
    let output = hidden_async_command(&state.ffprobe_path)
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "default=nw=1:nk=1"])
        .arg(input)
        .output()
        .await
        .ok()?;
    String::from_utf8_lossy(&output.stdout).trim().parse::<f64>().ok().filter(|value| *value > 0.0)
}

pub(crate) async fn convert_video_subtitles(state: &AppState, video_path: &str, priority: bool) -> SubtitleOcrOutcome {
    let Ok(input) = safe_library_path(&state.library_root, video_path) else {
        return SubtitleOcrOutcome::NothingToDo;
    };
    let Some(key) = subtitle_text_key(video_path, &input).await else {
        return SubtitleOcrOutcome::NothingToDo;
    };
    let output_dir = state.subtitle_text_dir.join(&key);
    if output_dir.join("complete").is_file() {
        return SubtitleOcrOutcome::NothingToDo;
    }
    let Some(tesseract) = tesseract_path() else {
        return SubtitleOcrOutcome::Failed("Tesseract OCR is not installed".to_owned());
    };
    let streams = embedded_subtitle_streams(state, &input)
        .await
        .into_iter()
        .filter(|stream| stream.ocr && !subtitle_text_path(state, &key, stream.index).is_file())
        .map(|stream| stream.index)
        .collect::<Vec<_>>();
    let finish = |dir: PathBuf| async move {
        let _ = tokio::fs::create_dir_all(&dir).await;
        let _ = tokio::fs::write(dir.join("complete"), b"").await;
    };
    if streams.is_empty() {
        finish(output_dir).await;
        return SubtitleOcrOutcome::NothingToDo;
    }
    let work_dir = output_dir.join("work");
    let _ = tokio::fs::remove_dir_all(&work_dir).await;
    if let Err(error) = tokio::fs::create_dir_all(&work_dir).await {
        return SubtitleOcrOutcome::Failed(format!("Could not create the work folder: {error}"));
    }
    let outcome = convert_subtitle_streams(state, &input, &key, &streams, &work_dir, tesseract, priority).await;
    let _ = tokio::fs::remove_dir_all(&work_dir).await;
    match outcome {
        SubtitleOcrOutcome::Converted(count) => {
            finish(output_dir).await;
            SubtitleOcrOutcome::Converted(count)
        }
        SubtitleOcrOutcome::Failed(error) => {
            state.subtitle_ocr.state.lock().await.failed.insert(key);
            SubtitleOcrOutcome::Failed(error)
        }
        other => other,
    }
}

pub(crate) async fn convert_subtitle_streams(
    state: &AppState,
    input: &Path,
    key: &str,
    streams: &[u32],
    work_dir: &Path,
    tesseract: &Path,
    priority: bool,
) -> SubtitleOcrOutcome {
    use tokio::io::AsyncBufReadExt;

    // 1. Copy the subtitle packets out in one demux pass.
    let duration = probe_duration_seconds(state, input).await;
    let mut command = low_priority_command(&state.ffmpeg_path);
    command.args(["-v", "error", "-nostdin", "-y", "-progress", "pipe:1", "-nostats", "-i"]).arg(input);
    for stream in streams {
        command
            .args(["-map", &format!("0:{stream}"), "-c", "copy", "-f", "sup"])
            .arg(work_dir.join(format!("stream-{stream}.sup")));
    }
    command.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return SubtitleOcrOutcome::Failed(format!("Could not start FFmpeg: {error}")),
    };
    state.subtitle_ocr.update("Reading subtitles", 0.0, child.id()).await;
    let mut lines = tokio::io::BufReader::new(child.stdout.take().expect("piped stdout")).lines();
    let mut check = tokio::time::interval(Duration::from_secs(2));
    loop {
        tokio::select! {
            line = lines.next_line() => match line {
                Ok(Some(line)) => {
                    if let (Some(micros), Some(duration)) = (line.strip_prefix("out_time_us=").and_then(|value| value.trim().parse::<f64>().ok()), duration) {
                        let fraction = (micros / 1_000_000.0 / duration).clamp(0.0, 1.0);
                        state.subtitle_ocr.update("Reading subtitles", fraction * SUBTITLE_OCR_EXTRACT_SHARE, child.id()).await;
                    }
                }
                _ => break,
            },
            _ = check.tick() => {
                if subtitle_ocr_should_yield(state, priority).await {
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                    return SubtitleOcrOutcome::Preempted;
                }
            }
        }
    }
    let status = child.wait().await;
    if !status.as_ref().is_ok_and(|status| status.success()) {
        let mut stderr = String::new();
        if let Some(mut pipe) = child.stderr.take() {
            use tokio::io::AsyncReadExt;
            let _ = pipe.read_to_string(&mut stderr).await;
        }
        return SubtitleOcrOutcome::Failed(format!("FFmpeg could not extract subtitles: {}", stderr.trim()));
    }

    // 2. Decode the bitmaps and OCR each distinct image once.
    let mut parsed = Vec::new();
    for stream in streams {
        let path = work_dir.join(format!("stream-{stream}.sup"));
        let events = tokio::task::spawn_blocking(move || {
            std::fs::read(&path).map(|data| subtitle_ocr::parse_pgs(&data)).unwrap_or_default()
        })
        .await
        .unwrap_or_default();
        parsed.push((*stream, events));
    }
    let mut images: Vec<(usize, usize, Vec<u8>)> = Vec::new();
    let mut image_ids: HashMap<u64, usize> = HashMap::new();
    let mut placements: Vec<(u32, Vec<(u64, u64, Vec<(u16, u16, Option<usize>)>)>)> = Vec::new();
    for (stream, events) in &parsed {
        let mut cues = Vec::with_capacity(events.len());
        for event in events {
            let parts = event
                .bitmaps
                .iter()
                .map(|bitmap| {
                    let image = subtitle_ocr::prepare_for_ocr(bitmap).map(|prepared| {
                        let mut hasher = DefaultHasher::new();
                        prepared.hash(&mut hasher);
                        let hash = hasher.finish();
                        *image_ids.entry(hash).or_insert_with(|| {
                            images.push(prepared);
                            images.len() - 1
                        })
                    });
                    (bitmap.y, bitmap.x, image)
                })
                .collect::<Vec<_>>();
            cues.push((event.start_ms, event.end_ms, parts));
        }
        placements.push((*stream, cues));
    }
    drop(parsed);

    let mut texts: Vec<String> = Vec::with_capacity(images.len());
    for (batch_number, batch) in images.chunks(SUBTITLE_OCR_BATCH).enumerate() {
        // Backlog work waits out playback here instead of discarding progress,
        // but still hands over to a file somebody is waiting on.
        if !priority {
            loop {
                let (waiting, paused) = {
                    let queue = state.subtitle_ocr.state.lock().await;
                    (!queue.priority.is_empty(), queue.paused_until.is_some_and(|until| until > unix_now()))
                };
                if waiting || paused {
                    return SubtitleOcrOutcome::Preempted;
                }
                if !subtitle_ocr_should_yield(state, false).await {
                    break;
                }
                tokio::select! {
                    _ = state.subtitle_ocr.notify.notified() => {},
                    _ = tokio::time::sleep(Duration::from_secs(30)) => {},
                }
            }
        }
        match ocr_subtitle_batch(tesseract, work_dir, batch_number, batch).await {
            Ok(batch_texts) => texts.extend(batch_texts),
            Err(error) => return SubtitleOcrOutcome::Failed(error),
        }
        let fraction = texts.len() as f64 / images.len().max(1) as f64;
        state
            .subtitle_ocr
            .update("Reading text", SUBTITLE_OCR_EXTRACT_SHARE + fraction * (1.0 - SUBTITLE_OCR_EXTRACT_SHARE), None)
            .await;
    }

    // 3. Write one WebVTT file per track.
    let mut converted = 0;
    for (stream, events) in placements {
        let mut cues: Vec<(u64, u64, String)> = Vec::with_capacity(events.len());
        for (start, end, mut parts) in events {
            parts.sort_by_key(|(y, x, _)| (*y, *x));
            let text = parts
                .iter()
                .filter_map(|(_, _, image)| image.and_then(|index| texts.get(index)))
                .map(|text| subtitle_ocr::clean_ocr_text(text))
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            if text.is_empty() {
                continue;
            }
            // Palette animations split one line into several display sets.
            if let Some(previous) = cues.last_mut() {
                if previous.2 == text && start <= previous.1 + 100 {
                    previous.1 = previous.1.max(end);
                    continue;
                }
            }
            cues.push((start, end, text));
        }
        let vtt = subtitle_ocr::build_vtt(&cues);
        let target = subtitle_text_path(state, key, stream);
        let temporary = target.with_extension("vtt.tmp");
        if let Err(error) = tokio::fs::write(&temporary, vtt).await {
            return SubtitleOcrOutcome::Failed(format!("Could not save converted subtitles: {error}"));
        }
        if let Err(error) = tokio::fs::rename(&temporary, &target).await {
            return SubtitleOcrOutcome::Failed(format!("Could not save converted subtitles: {error}"));
        }
        converted += 1;
        tracing::info!(stream, cues = cues.len(), images = images.len(), "Saved converted subtitle track");
    }
    SubtitleOcrOutcome::Converted(converted)
}

/// Runs Tesseract once over a batch of images (one page each) and returns the
/// text per image. Pages are separated by form feeds.
pub(crate) async fn ocr_subtitle_batch(
    tesseract: &Path,
    work_dir: &Path,
    batch_number: usize,
    batch: &[(usize, usize, Vec<u8>)],
) -> Result<Vec<String>, String> {
    let dir = work_dir.to_path_buf();
    let images = batch.to_vec();
    let list = tokio::task::spawn_blocking(move || -> Result<PathBuf, String> {
        let mut list = String::new();
        for (index, (width, height, pixels)) in images.into_iter().enumerate() {
            let path = dir.join(format!("b{batch_number:05}-{index:03}.png"));
            let image = image::GrayImage::from_raw(width as u32, height as u32, pixels).ok_or("Invalid subtitle bitmap")?;
            image.save(&path).map_err(|error| format!("Could not write subtitle bitmap: {error}"))?;
            list.push_str(&path.to_string_lossy());
            list.push('\n');
        }
        let list_path = dir.join(format!("b{batch_number:05}.txt"));
        std::fs::write(&list_path, list).map_err(|error| format!("Could not write OCR list: {error}"))?;
        Ok(list_path)
    })
    .await
    .map_err(|error| error.to_string())??;
    let run = |target: PathBuf| async move {
        low_priority_command(tesseract)
            .arg(&target)
            .args(["stdout", "-l", "eng", "--psm", "6"])
            .env("OMP_THREAD_LIMIT", "1")
            .output()
            .await
            .map_err(|error| format!("Could not start Tesseract: {error}"))
            .and_then(|output| {
                if output.status.success() {
                    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
                } else {
                    Err(format!("Tesseract failed: {}", String::from_utf8_lossy(&output.stderr).trim()))
                }
            })
    };
    let output = run(list.clone()).await?;
    let mut pages = output.split('\u{c}').map(|page| page.trim().to_owned()).collect::<Vec<_>>();
    if pages.last().is_some_and(String::is_empty) && pages.len() == batch.len() + 1 {
        pages.pop();
    }
    if pages.len() != batch.len() {
        // Fall back to one image per run so text never shifts onto the wrong cue.
        pages.clear();
        for index in 0..batch.len() {
            let text = run(work_dir.join(format!("b{batch_number:05}-{index:03}.png"))).await?;
            pages.push(text.replace('\u{c}', "").trim().to_owned());
        }
    }
    Ok(pages)
}

pub(crate) async fn subtitle_text_status(
    State(state): State<AppState>,
    Query(query): Query<VideoPathQuery>,
) -> Result<Json<Value>, StatusCode> {
    let video = safe_library_path(&state.library_root, &query.video_path)?;
    let key = subtitle_text_key(&query.video_path, &video).await.ok_or(StatusCode::NOT_FOUND)?;
    let dir = state.subtitle_text_dir.join(&key);
    let mut ready = Vec::new();
    if let Ok(mut entries) = tokio::fs::read_dir(&dir).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(index) = name.strip_prefix("stream-").and_then(|rest| rest.strip_suffix(".vtt")).and_then(|value| value.parse::<u32>().ok()) {
                ready.push(index);
            }
        }
    }
    ready.sort_unstable();
    let complete = dir.join("complete").is_file();
    let failed = state.subtitle_ocr.has_failed(&key).await;
    if !complete && !failed {
        // Re-queue after a server restart lost the in-memory queue.
        state.subtitle_ocr.prioritize(&query.video_path).await;
    }
    let (progress, stage) = {
        let queue = state.subtitle_ocr.state.lock().await;
        queue
            .current
            .as_ref()
            .filter(|current| current.video_path == query.video_path)
            .map_or((0.0, "Queued"), |current| (current.progress, current.stage))
    };
    Ok(Json(serde_json::json!({
        "ready": ready,
        "complete": complete,
        "failed": failed,
        "progress": progress,
        "stage": stage,
    })))
}

pub(crate) async fn subtitle_ocr_admin_process(state: &AppState, idle: bool) -> Option<AdminProcess> {
    let queue = state.subtitle_ocr.state.lock().await;
    if queue.current.is_none() && queue.priority.is_empty() && queue.backlog.is_empty() {
        return None;
    }
    let paused = queue.paused_until.is_some_and(|until| until > unix_now());
    let waiting = queue.priority.len() + queue.backlog.len();
    let current = queue.current.as_ref();
    let status = background_work_status(current.is_some(), paused, true, idle, queue.max_speed || current.is_some_and(|current| current.priority));
    let detail = format!(
        "{}{} waiting · {} files converted this session{}",
        current.map(|current| format!("{} · ", current.stage)).unwrap_or_default(),
        waiting,
        queue.converted_files,
        if paused {
            " · paused"
        } else if queue.max_speed {
            " · not waiting for idle"
        } else {
            " · library backlog runs only when idle and nothing is playing"
        }
    );
    Some(AdminProcess {
        id: "subtitle-text".to_owned(),
        kind: "Subtitle text conversion".to_owned(),
        status: status.to_owned(),
        title: current
            .map(|current| current.video_path.rsplit('/').next().unwrap_or(&current.video_path).to_owned())
            .unwrap_or_else(|| "Image subtitles".to_owned()),
        detail,
        user_name: None,
        progress: current.map(|current| current.progress),
        started_at: current.map_or_else(unix_now, |current| current.started_at),
        pid: current.and_then(|current| current.pid),
        eta: None,
        eta_seconds: None,
        avg_item_seconds: None,
        current_item: None,
        destination_path: None,
        speed: None,
        error: None,
        paused_until: queue.paused_until,
        transfer: None,
        actions: if paused {
            Vec::new()
        } else if queue.max_speed {
            vec!["stop".to_owned(), "low".to_owned()]
        } else {
            vec!["stop".to_owned(), "max".to_owned()]
        },
    })
}
