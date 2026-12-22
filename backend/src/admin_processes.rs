//! Live work shown in the admin panel, and the controls that act on it.
use super::*;

#[cfg(windows)]
pub(crate) fn is_pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let mut exit_code: u32 = 0;
        let success = GetExitCodeProcess(handle, &mut exit_code);
        CloseHandle(handle);
        success != 0 && exit_code == 259
    }
}

#[cfg(not(windows))]
pub(crate) fn is_pid_alive(pid: u32) -> bool {
    hidden_sync_command("kill")
        .args(["-0", &pid.to_string()])
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

pub(crate) async fn kill_pid_tree(pid: u32) {
    #[cfg(windows)]
    {
        let _ = hidden_async_command("taskkill.exe")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .creation_flags(0x08000000)
            .status()
            .await;
    }
    #[cfg(not(windows))]
    {
        let _ = hidden_async_command("kill")
            .args(["-9", &pid.to_string()])
            .status()
            .await;
    }
}

pub(crate) async fn admin_processes(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<AdminProcessesResponse>, StatusCode> {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return Err(StatusCode::UNAUTHORIZED);
    };
    if !has_admin_capability(&user, |permissions| permissions.view_processes) {
        return Err(StatusCode::FORBIDDEN);
    }

    let idle = trickplay_idle_window(&state).await;
    let mut processes = Vec::new();
    for job in reconcile_ytdlp_jobs(&state).await.jobs {
        if job.status != "complete" && job.status != "completed" && job.status != "cancelled" {
            let staging = state.ytdlp_staging_dir.join(&job.id);
            let stats = estimate_playlist_stats(&staging, &job);
            let eta_seconds = stats.as_ref().map(|s| s.eta_seconds);
            let avg_item_seconds = stats.as_ref().map(|s| s.avg_item_seconds);
            let actions = if job.status == "running" {
                vec!["interrupt".to_owned(), "cancel".to_owned()]
            } else if matches!(job.status.as_str(), "failed" | "interrupted") {
                vec!["retry".to_owned(), "cancel".to_owned()]
            } else {
                vec!["cancel".to_owned()]
            };
            processes.push(AdminProcess {
                id: format!("ytdlp:{}", job.id),
                kind: format!("yt-dlp {}", job.mode),
                status: job.status.clone(),
                title: job.title.clone(),
                detail: format!("{} · {}", job.destination_path, job.mode),
                user_name: Some(job.user_name.clone()),
                progress: Some(job.progress.clamp(0.0, 1.0)),
                started_at: job.created_at,
                pid: job.process_pid,
                eta: job.eta.clone(),
                eta_seconds,
                avg_item_seconds,
                current_item: job.current_item.clone(),
                destination_path: Some(job.destination_path.clone()),
                speed: job.speed.clone(),
                error: job.error.clone(),
                paused_until: None,
                transfer: None,
                actions,
            });
        }
    }
    let live_magnets = match tokio::time::timeout(
        Duration::from_secs(4),
        connect_qbittorrent_for_status(&state),
    )
    .await
    {
        Ok(Ok(session)) => match tokio::time::timeout(
            Duration::from_secs(4),
            qbittorrent_torrents(&state, &session),
        )
        .await
        {
            Ok(Ok(torrents)) => torrents
                .into_iter()
                .map(|torrent| (torrent.hash.to_lowercase(), torrent))
                .collect::<HashMap<_, _>>(),
            _ => HashMap::new(),
        },
        _ => HashMap::new(),
    };
    let magnet_owners = read_users(&state.users_path).await;
    for job in read_magnet_jobs(&state.magnet_jobs_path).await.jobs {
        if matches!(job.status.as_str(), "downloading" | "cancel_pending") {
            let speed_cap_enabled = job.uses_speed_cap(&magnet_owners);
            let torrent = live_magnets.get(&job.hash.to_lowercase());
            let stopped = torrent.is_some_and(qbittorrent_torrent_is_stopped);
            let complete = torrent.is_some_and(qbittorrent_torrent_is_complete);
            processes.push(AdminProcess {
                id: format!("magnet:{}", job.hash),
                kind: "magnet download".to_owned(),
                status: if job.status == "cancel_pending" {
                    "cancelling".to_owned()
                } else if complete {
                    "complete".to_owned()
                } else if stopped {
                    "paused".to_owned()
                } else if torrent.is_none() {
                    "status unavailable".to_owned()
                } else {
                    job.status.clone()
                },
                title: torrent
                    .filter(|torrent| !torrent.name.is_empty())
                    .map(|torrent| torrent.name.clone())
                    .unwrap_or_else(|| format!("Magnet {}", &job.hash[..job.hash.len().min(12)])),
                detail: job.destination_path.clone(),
                user_name: Some(job.user_name),
                progress: torrent.map(|torrent| torrent.progress.clamp(0.0, 1.0)),
                started_at: torrent.map_or(job.created_at, |torrent| torrent.added_on),
                pid: None,
                eta: None,
                eta_seconds: None,
                avg_item_seconds: None,
                current_item: None,
                destination_path: Some(job.destination_path),
                speed: None,
                error: if job.status == "cancel_pending" { Some(job.error.clone().unwrap_or_else(|| "Cancellation saved. Waiting for qBittorrent and file cleanup; this job will disappear when cleanup finishes.".to_owned())) } else { torrent.is_none().then(|| "Live torrent status is unavailable; download activity cannot be confirmed.".to_owned()) },
                paused_until: None,
                transfer: torrent.map(|torrent| AdminProcessTransfer {
                    state: torrent.state.clone(),
                    download_speed: torrent.dlspeed,
                    upload_speed: torrent.upspeed,
                    completed_bytes: torrent.completed,
                    total_bytes: torrent.size,
                    remaining_bytes: torrent.amount_left,
                    eta_seconds: torrent.eta,
                    seeds: torrent.num_seeds,
                    peers: torrent.num_leechs,
                }),
                actions: if job.status == "cancel_pending" { vec!["cancel".to_owned()] } else {
                    let mut actions = magnet_work_actions(torrent.is_some(), stopped);
                    if user.is_admin && !complete {
                        actions.insert(1, if speed_cap_enabled { "uncap" } else { "cap" }.to_owned());
                    }
                    actions
                },
            });
        }
    }
    {
        let active = state.active_transcodes.lock().await;
        for (key, transcode) in active.iter() {
            processes.push(AdminProcess {
                id: format!("transcode:{key}"),
                kind: "FFmpeg transcode".to_owned(),
                status: "running".to_owned(),
                title: transcode.video_path.clone(),
                detail: format!(
                    "{} · {} viewer session{}",
                    transcode.quality,
                    transcode.sessions.len(),
                    if transcode.sessions.len() == 1 {
                        ""
                    } else {
                        "s"
                    }
                ),
                progress: None,
                started_at: transcode.started_at,
                user_name: transcode.initiated_by.clone(),
                pid: transcode.child.id(),
                eta: None,
                eta_seconds: None,
                avg_item_seconds: None,
                current_item: None,
                destination_path: None,
                speed: None,
                error: None,
                paused_until: None,
                transfer: None,
                actions: vec!["kill".to_owned()],
            });
        }
    }

    for (library, thumbnails) in state.active_thumbnail_libraries.lock().await.iter() {
        let is_running = thumbnails.current_file.is_some();
        let is_paused = thumbnails
            .paused_until
            .is_some_and(|until| until > unix_now());
        let progress = if !thumbnails.inventory_complete {
            0.0
        } else if thumbnails.total_files == 0 {
            1.0
        } else {
            thumbnails.completed_files.min(thumbnails.total_files) as f64
                / thumbnails.total_files as f64
        };
        processes.push(AdminProcess {
            id: format!("thumbnails:{}", library),
            kind: "Grid thumbnail generation".to_owned(),
            status: background_work_status(is_running, is_paused, thumbnails.inventory_complete, idle, false).to_owned(),
            title: thumbnails
                .current_file
                .clone()
                .unwrap_or_else(|| library.clone()),
            detail: if is_paused {
                format!("Library {library} · paused")
            } else if is_running {
                format!("Library {} · active thumbnail generation", library)
            } else {
                format!("Library {} · waiting to generate thumbnails", library)
            },
            progress: Some(progress),
            started_at: thumbnails.started_at,
            user_name: thumbnails.initiated_by.clone(),
            pid: None,
            eta: None,
            eta_seconds: None,
            avg_item_seconds: None,
            current_item: None,
            destination_path: None,
            speed: None,
            error: None,
            paused_until: thumbnails.paused_until,
            transfer: None,
            actions: vec![],
        });
    }

    for (library, browser_media) in state.active_browser_media_libraries.lock().await.iter() {
        let is_running = browser_media.ffmpeg_pid.is_some() || browser_media.current_file.is_some();
        let is_paused = browser_media
            .paused_until
            .is_some_and(|until| until > unix_now());
        let progress = if !browser_media.inventory_complete {
            if browser_media.scan_total == 0 { 0.0 } else { browser_media.scanned_files as f64 / browser_media.scan_total as f64 }
        } else if browser_media.total_files == 0 {
            1.0
        } else {
            browser_media.completed_files.min(browser_media.total_files) as f64
                / browser_media.total_files as f64
        };
        processes.push(AdminProcess {
            id: format!("browser-media:{library}"),
            kind: "Browser audio remux".to_owned(),
            status: background_work_status(is_running, is_paused, browser_media.inventory_complete, idle, browser_media.max_speed).to_owned(),
            title: browser_media
                .current_file
                .clone()
                .unwrap_or_else(|| library.clone()),
            detail: if is_paused {
                format!("Library {library} · paused")
            } else if !browser_media.inventory_complete {
                format!("Library {library} · checking audio compatibility · {} / {} files scanned", browser_media.scanned_files, browser_media.scan_total)
            } else if is_running {
                format!(
                    "Library {library} · {} AAC remux",
                    if browser_media.max_speed {
                        "max-speed"
                    } else {
                        "low priority"
                    }
                )
            } else if browser_media.max_speed {
                format!("Library {library} · max speed requested, waiting for the FFmpeg slot")
            } else {
                format!("Library {library} · waiting to remux incompatible audio")
            },
            progress: Some(progress),
            started_at: browser_media.started_at,
            user_name: browser_media.initiated_by.clone(),
            pid: browser_media.ffmpeg_pid,
            eta: None,
            eta_seconds: None,
            avg_item_seconds: None,
            current_item: None,
            destination_path: None,
            speed: None,
            error: None,
            paused_until: browser_media.paused_until,
            transfer: None,
            actions: if is_paused {
                Vec::new()
            } else if browser_media.max_speed {
                vec!["stop".to_owned(), "low".to_owned()]
            } else {
                vec!["stop".to_owned(), "max".to_owned()]
            },
        });
    }

    for (library, finished) in state.finished_browser_media_libraries.lock().await.iter() {
        processes.push(AdminProcess {
            id: format!("browser-media-finished:{library}"),
            kind: "Browser audio remux".to_owned(),
            status: if finished.failed_files > 0 { "finished with errors" } else { "complete" }.to_owned(),
            title: library.clone(),
            detail: format!("Library {library} · {} · {} already cached · {} remuxed · {} failed",
                if finished.failed_files > 0 { "Remux incomplete" } else { "Ready for playback" },
                finished.total_files.saturating_sub(finished.generated_files + finished.failed_files),
                finished.generated_files, finished.failed_files),
            progress: Some(preview_completion(finished.total_files, finished.failed_files)),
            started_at: finished.started_at,
            user_name: finished.initiated_by.clone(),
            pid: None, eta: None, eta_seconds: None, avg_item_seconds: None,
            current_item: None, destination_path: None, speed: None, error: None,
            paused_until: None, transfer: None, actions: Vec::new(),
        });
    }

    // Scheduled libraries stay visible, but only a spawned FFmpeg child is
    // running. This lets the queue distinguish real work from idle waiting.
    for (library, trickplay) in state.active_trickplay_libraries.lock().await.iter() {
        let is_running = trickplay.ffmpeg_pid.is_some();
        let is_paused = trickplay
            .paused_until
            .is_some_and(|until| until > unix_now());
        let progress = if !trickplay.inventory_complete {
            0.0
        } else if trickplay.total_videos == 0 {
            1.0
        } else {
            trickplay.completed_videos.min(trickplay.total_videos) as f64
                / trickplay.total_videos as f64
        };
        let eta_seconds = trickplay.current_output_dir.as_ref().and_then(|output_dir| {
            let started_at = trickplay.current_video_started_at?;
            let expected = trickplay.current_expected_frames?;
            trickplay_eta_seconds(output_dir, started_at, expected)
        });
        processes.push(AdminProcess {
            id: format!("trickplay:{library}"),
            kind: "FFmpeg timeline-preview generation".to_owned(),
            status: background_work_status(is_running, is_paused, trickplay.inventory_complete, idle, trickplay.max_speed || !trickplay.waits_for_idle).to_owned(),
            title: trickplay
                .current_video
                .clone()
                .unwrap_or_else(|| library.clone()),
            detail: if is_paused {
                format!("Library {library} · paused")
            } else if is_running {
                format!(
                    "Library {library} · {} thumbnail generation",
                    if trickplay.max_speed {
                        "max-speed"
                    } else {
                        "low priority"
                    }
                )
            } else if trickplay.max_speed {
                format!("Library {library} · max speed requested, waiting for the FFmpeg slot")
            } else {
                format!("Library {library} · waiting for idle time and the FFmpeg slot")
            },
            user_name: trickplay.initiated_by.clone(),
            progress: Some(progress),
            started_at: trickplay.started_at,
            pid: trickplay.ffmpeg_pid,
            eta: None,
            eta_seconds,
            avg_item_seconds: None,
            current_item: None,
            destination_path: None,
            speed: None,
            error: None,
            paused_until: trickplay.paused_until,
            transfer: None,
            actions: if is_paused {
                Vec::new()
            } else if trickplay.max_speed {
                vec!["stop".to_owned(), "low".to_owned()]
            } else {
                vec!["stop".to_owned(), "max".to_owned()]
            },
        });
    }
    for (library, finished) in state.finished_trickplay_libraries.lock().await.iter() {
        processes.push(AdminProcess {
            id: format!("trickplay-finished:{library}"),
            kind: "FFmpeg timeline-preview generation".to_owned(),
            status: if finished.failed_videos > 0 { "finished with errors" } else { "complete" }.to_owned(),
            title: library.clone(),
            detail: format!(
                "Library {library} · {} already cached · {} generated · {} failed · {} total",
                finished.total_videos.saturating_sub(finished.generated_videos + finished.failed_videos),
                finished.generated_videos, finished.failed_videos, finished.total_videos
            ),
            user_name: finished.initiated_by.clone(),
            progress: Some(preview_completion(finished.total_videos, finished.failed_videos)),
            started_at: finished.started_at,
            pid: None,
            eta: None,
            eta_seconds: None,
            avg_item_seconds: None,
            current_item: None,
            destination_path: None,
            speed: None,
            error: None,
            paused_until: None,
            transfer: None,
            actions: if finished.failed_videos > 0 { vec!["retry".to_owned()] } else { Vec::new() },
        });
    }
    {
        let mut active = state.active_playback.lock().await;
        active.retain(|_, playback| playback.started_at.elapsed() < TRICKPLAY_PLAYBACK_GRACE);
        for (id, playback) in active.iter() {
            processes.push(AdminProcess {
                id: format!("playback:{id}"),
                kind: "active playback".to_owned(),
                status: "running".to_owned(),
                title: playback.video_path.clone(),
                detail: "Direct playback activity reported by the player".to_owned(),
                user_name: Some(playback.user_name.clone()),
                progress: None,
                started_at: playback.reported_at,
                pid: None,
                eta: None,
                eta_seconds: None,
                avg_item_seconds: None,
                current_item: None,
                destination_path: None,
                speed: None,
                error: None,
                paused_until: None,
                transfer: None,
                actions: Vec::new(),
            });
        }
    }
    if let Some(process) = subtitle_ocr_admin_process(&state, idle).await {
        processes.push(process);
    }
    let queue_rank = |status: &str| match status {
        "running" | "downloading" => 0,
        "complete" => 2,
        _ => 1,
    };
    processes.sort_by(|left, right| {
        queue_rank(&left.status)
            .cmp(&queue_rank(&right.status))
            .then_with(|| right.started_at.cmp(&left.started_at))
            .then_with(|| left.kind.cmp(&right.kind))
    });
    Ok(Json(AdminProcessesResponse { processes }))
}

pub(crate) fn magnet_work_actions(has_live_status: bool, stopped: bool) -> Vec<String> {
    vec![
        if !has_live_status || stopped { "resume" } else { "pause" }.to_owned(),
        "cancel".to_owned(),
    ]
}

pub(crate) async fn control_admin_process(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Json(request): Json<AdminProcessControlRequest>,
) -> StatusCode {
    let Some(user) = authenticated_user(&state, &headers).await else {
        return StatusCode::UNAUTHORIZED;
    };
    if !has_admin_capability(&user, |permissions| permissions.view_processes) {
        return StatusCode::FORBIDDEN;
    }
    if let Some(library) = id.strip_prefix("trickplay-finished:") {
        if request.action != "retry" { return StatusCode::BAD_REQUEST; }
        let retryable = state.finished_trickplay_libraries.lock().await
            .get(library).is_some_and(|run| run.failed_videos > 0);
        if !retryable { return StatusCode::NOT_FOUND; }
        schedule_trickplay_library(state.clone(), library.to_owned(), TrickplayRun::Manual, Some(user.name.clone()));
        return StatusCode::ACCEPTED;
    }
    if let Some(key) = id.strip_prefix("transcode:") {
        if request.action != "kill" {
            return StatusCode::BAD_REQUEST;
        }
        let Some(mut transcode) = state.active_transcodes.lock().await.remove(key) else {
            return StatusCode::NOT_FOUND;
        };
        let pid = transcode.child.id();
        let _ = transcode.child.start_kill();
        let _ = transcode.child.wait().await;
        let _ = tokio::fs::remove_dir_all(&transcode.directory).await;
        tracing::warn!(transcode_key = %key, pid = ?pid, video_path = %transcode.video_path, initiated_by = ?transcode.initiated_by, reason = "admin_kill", "Administrator killed FFmpeg transcode");
        return StatusCode::NO_CONTENT;
    }
    if let Some(library) = id.strip_prefix("trickplay:") {
        if !matches!(request.action.as_str(), "stop" | "max" | "low") {
            return StatusCode::BAD_REQUEST;
        }
        let (pid, paused_until, max_speed) = {
            let mut active = state.active_trickplay_libraries.lock().await;
            let Some(trickplay) = active.get_mut(library) else {
                return StatusCode::NOT_FOUND;
            };
            match request.action.as_str() {
                "stop" => {
                    trickplay.paused_until =
                        Some(unix_now().saturating_add(Duration::from_secs(60 * 60).as_secs()))
                }
                "max" => {
                    trickplay.max_speed = true;
                    trickplay.paused_until = None;
                }
                "low" => trickplay.max_speed = false,
                _ => unreachable!(),
            }
            (
                trickplay.ffmpeg_pid,
                trickplay.paused_until,
                trickplay.max_speed,
            )
        };
        if request.action == "stop" {
            if let Some(pid) = pid {
                let _ = hidden_async_command("taskkill.exe")
                    .args(["/PID", &pid.to_string(), "/T", "/F"])
                    .output()
                    .await;
            }
            tracing::warn!(library, pid = ?pid, paused_until = ?paused_until, reason = "admin_stop", "Administrator paused timeline-preview generation for one hour");
        } else {
            tracing::info!(
                library,
                max_speed,
                reason = "admin_speed",
                "Administrator changed timeline-preview generation speed"
            );
        }
        state.trickplay_control_notify.notify_waiters();
        return StatusCode::ACCEPTED;
    }
    if id == "subtitle-text" {
        if !matches!(request.action.as_str(), "stop" | "max" | "low") {
            return StatusCode::BAD_REQUEST;
        }
        let pid = {
            let mut queue = state.subtitle_ocr.state.lock().await;
            match request.action.as_str() {
                "stop" => queue.paused_until = Some(unix_now().saturating_add(60 * 60)),
                "max" => {
                    queue.max_speed = true;
                    queue.paused_until = None;
                }
                _ => queue.max_speed = false,
            }
            queue.current.as_ref().filter(|current| !current.priority).and_then(|current| current.pid)
        };
        if request.action == "stop" {
            if let Some(pid) = pid {
                let _ = hidden_async_command("taskkill.exe")
                    .args(["/PID", &pid.to_string(), "/T", "/F"])
                    .output()
                    .await;
            }
        }
        tracing::info!(action = %request.action, reason = "admin_control", "Administrator changed subtitle text conversion");
        state.subtitle_ocr.notify.notify_one();
        return StatusCode::ACCEPTED;
    }
    if let Some(library) = id.strip_prefix("browser-media:") {
        if !matches!(request.action.as_str(), "stop" | "max" | "low") {
            return StatusCode::BAD_REQUEST;
        }
        let (pid, paused_until, max_speed) = {
            let mut active = state.active_browser_media_libraries.lock().await;
            let Some(browser_media) = active.get_mut(library) else {
                return StatusCode::NOT_FOUND;
            };
            match request.action.as_str() {
                "stop" => {
                    browser_media.paused_until =
                        Some(unix_now().saturating_add(Duration::from_secs(60 * 60).as_secs()))
                }
                "max" => {
                    browser_media.max_speed = true;
                    browser_media.paused_until = None;
                }
                "low" => browser_media.max_speed = false,
                _ => unreachable!(),
            }
            (
                browser_media.ffmpeg_pid,
                browser_media.paused_until,
                browser_media.max_speed,
            )
        };
        if request.action == "stop" {
            if let Some(pid) = pid {
                let _ = hidden_async_command("taskkill.exe")
                    .args(["/PID", &pid.to_string(), "/T", "/F"])
                    .output()
                    .await;
            }
            tracing::warn!(library, pid = ?pid, paused_until = ?paused_until, reason = "admin_stop", "Administrator paused browser audio remux for one hour");
        } else {
            tracing::info!(
                library,
                max_speed,
                reason = "admin_speed",
                "Administrator changed browser audio remux speed"
            );
        }
        state.browser_media_control_notify.notify_waiters();
        return StatusCode::ACCEPTED;
    }
    if let Some(job_id) = id.strip_prefix("ytdlp:") {
        let action = match request.action.as_str() {
            "kill" | "cancel" => "cancel",
            "interrupt" => "interrupt",
            "retry" => "retry",
            _ => return StatusCode::BAD_REQUEST,
        };
        let (status, _) = match control_ytdlp_download(
            State(state),
            headers,
            AxumPath(job_id.to_owned()),
            Json(YtDlpControlRequest {
                action: action.to_owned(),
            }),
        )
        .await
        {
            Ok(Json(_)) => (StatusCode::ACCEPTED, ()),
            Err((status, _)) => (status, ()),
        };
        return status;
    }
    if let Some(hash) = id.strip_prefix("magnet:") {
        let action = match request.action.as_str() {
            "pause" => "pause",
            "resume" => "resume",
            "kill" | "cancel" => "cancel",
            _ => return StatusCode::BAD_REQUEST,
        };
        let (status, _) = control_magnet_download(
            State(state),
            headers,
            Json(MagnetControlRequest {
                hash: hash.to_owned(),
                action: action.to_owned(),
            }),
        )
        .await;
        return status;
    }
    StatusCode::BAD_REQUEST
}
