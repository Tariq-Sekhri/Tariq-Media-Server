#![cfg_attr(windows, windows_subsystem = "windows")]

use std::{
    any::Any,
    collections::hash_map::DefaultHasher,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    env,
    future::Future,
    hash::{Hash, Hasher},
    io::{Read, Seek, SeekFrom},
    net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Multipart, Path as AxumPath, Query, State},
    http::{HeaderMap, HeaderValue, Response as HttpResponse, StatusCode, header::CACHE_CONTROL},
    response::{IntoResponse, Redirect, Response},
    routing::{delete, get, post, put},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower_http::{
    catch_panic::CatchPanicLayer,
    compression::CompressionLayer,
    cors::CorsLayer,
    services::ServeDir,
    set_header::SetResponseHeaderLayer,
    trace::{OnResponse, TraceLayer},
};

use walkdir::WalkDir;
mod activity;
mod admin_logs;
mod admin_processes;
mod auth;
mod browser_media;
mod client_reports;
mod file_access;
mod folder_covers;
mod folder_downloads;
mod folder_picker;
mod libraries;
mod library_scan;
mod magnet_links;
mod media_moves;
mod media_upload;
mod models;
mod notes;
mod organize;
mod paths;
mod skip_segments;
mod storage;
mod subtitle_ocr_worker;
mod subtitles;
mod thumbnails;
mod title_metadata;
mod transcode;
mod trash;
mod trickplay;
mod user_state;
mod users;
mod ytdlp_jobs;
mod ytdlp_tool;
mod discovery;
mod qbit;
mod persistence;
use persistence::{read_persisted_json, replace_private_file, write_persisted_json};
mod preview_discovery;
mod playback_diagnostics;
mod transcode_retention;
mod subtitle_ocr;
mod uploads;
mod watch_rooms;
mod ytdlp_archive;

#[cfg(test)]
mod reservation_tests;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
use std::{ffi::OsStr, os::windows::ffi::OsStrExt};

#[cfg(windows)]
use windows_sys::Win32::UI::Shell::StrCmpLogicalW;

#[cfg(windows)]
use windows_sys::Win32::{
    System::{
        SystemInformation::GetTickCount,
        Threading::{HIGH_PRIORITY_CLASS, IDLE_PRIORITY_CLASS},
    },
    UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO},
};

use {activity::*, admin_logs::*, admin_processes::*, auth::*, browser_media::*, client_reports::*, file_access::*, folder_covers::*, folder_downloads::*, folder_picker::*, libraries::*, library_scan::*, magnet_links::*, media_moves::*, media_upload::*, models::*, notes::*, organize::*, paths::*, skip_segments::*, storage::*, subtitle_ocr_worker::*, subtitles::*, thumbnails::*, title_metadata::*, transcode::*, trash::*, trickplay::*, user_state::*, users::*, ytdlp_jobs::*, ytdlp_tool::*};
use crate::qbit::{connect_qbittorrent, connect_qbittorrent_for_status, control_magnet_download, magnet_download_status, prepare_magnet_download, qbittorrent_torrent_is_complete, qbittorrent_torrent_is_stopped, qbittorrent_torrents, queue_magnet_download, read_magnet_jobs, spawn_download_watcher, torrent_content_path, vpn_binding_error, QbittorrentSession, QbittorrentTorrent};

#[derive(Clone)]
struct AppState {
    library_root: PathBuf,
    libraries_path: PathBuf,
    users_path: PathBuf,
    sessions_path: PathBuf,
    legacy_folder_types_path: PathBuf,
    logs_dir: PathBuf,
    user_state_path: PathBuf,
    folder_covers_path: PathBuf,
    automatic_folder_covers_path: PathBuf,
    folder_covers_dir: PathBuf,
    profile_avatars_dir: PathBuf,
    trash_dir: PathBuf,
    trash_path: PathBuf,
    delete_requests_path: PathBuf,
    storage_path: PathBuf,
    upload_sessions_path: PathBuf,
    uploads_dir: PathBuf,
    upload_sessions_lock: Arc<tokio::sync::Mutex<()>>,
    upload_write_locks: uploads::UploadWriteLocks,
    download_jobs_path: PathBuf,
    magnet_jobs_path: PathBuf,
    folder_downloads_dir: PathBuf,
    ytdlp_dir: PathBuf,
    ytdlp_path: PathBuf,
    ytdlp_staging_dir: PathBuf,
    ytdlp_settings_path: PathBuf,
    transcodes_dir: PathBuf,
    skip_segments_path: PathBuf,
    shared_todo_path: PathBuf,
    skip_fingerprints_dir: PathBuf,
    trickplay_dir: PathBuf,
    browser_media_dir: PathBuf,
    grid_thumbs_dir: PathBuf,
    title_metadata_dir: PathBuf,
    ffmpeg_path: PathBuf,
    ffprobe_path: PathBuf,
    qbittorrent_url: Option<String>,
    qbittorrent_username: Option<String>,
    qbittorrent_password: Option<String>,
    vpn_interface: Option<String>,
    wyzie_api_key: Option<String>,
    subdl_api_key: Option<String>,
    qbittorrent_exe: PathBuf,
    proton_launcher_path: PathBuf,
    qbittorrent_cookie: Arc<tokio::sync::Mutex<Option<String>>>,
    qbittorrent_session_lock: Arc<tokio::sync::Mutex<()>>,
    active_downloads: Arc<tokio::sync::Mutex<BTreeSet<String>>>,
    qbit_zero_progress: Arc<tokio::sync::Mutex<HashMap<String, ZeroProgressObservation>>>,
    qbit_last_recovery: Arc<tokio::sync::Mutex<Option<Instant>>>,
    qbit_restart_lock: Arc<tokio::sync::Mutex<()>>,
    ytdlp_tool: Arc<tokio::sync::Mutex<YtDlpToolStatus>>,
    ytdlp_notify: Arc<tokio::sync::Notify>,
    ytdlp_archive: Arc<tokio::sync::Mutex<ytdlp_archive::DownloadArchive>>,
    active_transcodes: Arc<tokio::sync::Mutex<BTreeMap<String, ActiveTranscode>>>,
    transcode_start_lock: Arc<tokio::sync::Mutex<()>>,
    http: reqwest::Client,
    // qBittorrent runs locally, so a long or unbounded request only leaves the
    // magnet safety screen spinning. Keep its health checks decisively bounded.
    qbittorrent_http: reqwest::Client,
    persistence_lock: Arc<tokio::sync::Mutex<()>>,
    magnet_operation_lock: Arc<tokio::sync::Mutex<()>>,
    discovery_lock: Arc<tokio::sync::Mutex<()>>,
    active_trickplay_libraries: Arc<tokio::sync::Mutex<BTreeMap<String, ActiveTrickplay>>>,
    finished_trickplay_libraries: Arc<tokio::sync::Mutex<BTreeMap<String, FinishedTrickplay>>>,
    trickplay_run_lock: Arc<tokio::sync::Mutex<()>>,
    trickplay_control_notify: Arc<tokio::sync::Notify>,
    preview_discovery: Arc<preview_discovery::DiscoverySignal>,
    active_thumbnail_libraries: Arc<tokio::sync::Mutex<BTreeMap<String, ActiveThumbnails>>>,
    active_browser_media_libraries: Arc<tokio::sync::Mutex<BTreeMap<String, ActiveBrowserMedia>>>,
    finished_browser_media_libraries:
        Arc<tokio::sync::Mutex<BTreeMap<String, FinishedBrowserMedia>>>,
    browser_media_control_notify: Arc<tokio::sync::Notify>,
    thumbnail_run_lock: Arc<tokio::sync::Mutex<()>>,
    thumbnail_control_notify: Arc<tokio::sync::Notify>,
    active_playback: Arc<tokio::sync::Mutex<HashMap<String, ActivePlayback>>>,
    subtitle_text_dir: PathBuf,
    subtitle_ocr: Arc<SubtitleOcrQueue>,
    watch_rooms: watch_rooms::SharedWatchRooms,
    library_duration_cache_path: PathBuf,
    library_duration_cache: Arc<tokio::sync::Mutex<HashMap<String, CachedLibraryDuration>>>,
    library_cache: Arc<tokio::sync::RwLock<HashMap<Option<String>, Vec<LibraryEntry>>>>,
    library_scan_locks:
        Arc<tokio::sync::Mutex<HashMap<Option<String>, std::sync::Weak<tokio::sync::Mutex<()>>>>>,
    library_cache_generation: Arc<std::sync::atomic::AtomicU64>,
    quality_cache: Arc<tokio::sync::Mutex<HashMap<String, (u64, QualityResponse)>>>,
    log_line_cache: Arc<tokio::sync::Mutex<HashMap<String, (u64, usize)>>>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
struct CachedLibraryDuration {
    size: u64,
    modified_at: u64,
    duration: Option<f64>,
}

struct ActiveTranscode {
    preload: bool,
    child: tokio::process::Child,
    directory: PathBuf,
    sessions: BTreeSet<String>,
    video_path: String,
    quality: String,
    started_at: u64,
    initiated_by: Option<String>,
}

struct ActivePlayback {
    started_at: Instant,
    started_position: f64,
    user_name: String,
    video_path: String,
    reported_at: u64,
}

struct ActiveTrickplay {
    started_at: u64,
    initiated_by: Option<String>,
    ffmpeg_pid: Option<u32>,
    current_video: Option<String>,
    current_output_dir: Option<PathBuf>,
    current_video_started_at: Option<u64>,
    current_expected_frames: Option<u64>,
    completed_videos: usize,
    total_videos: usize,
    inventory_complete: bool,
    paused_until: Option<u64>,
    max_speed: bool,
    waits_for_idle: bool,
}

/// A library whose previews are all generated keeps reporting 100% instead of
/// vanishing from the queue, which is the only way to tell "finished" apart from
/// "never started".
struct FinishedTrickplay {
    started_at: u64,
    initiated_by: Option<String>,
    total_videos: usize,
    generated_videos: usize,
    failed_videos: usize,
}

struct ActiveThumbnails {
    started_at: u64,
    initiated_by: Option<String>,
    current_file: Option<String>,
    completed_files: usize,
    total_files: usize,
    inventory_complete: bool,
    paused_until: Option<u64>,
}

struct ActiveBrowserMedia {
    started_at: u64,
    initiated_by: Option<String>,
    ffmpeg_pid: Option<u32>,
    current_file: Option<String>,
    completed_files: usize,
    total_files: usize,
    inventory_complete: bool,
    scanned_files: usize,
    scan_total: usize,
    paused_until: Option<u64>,
    max_speed: bool,
}

struct FinishedBrowserMedia {
    started_at: u64,
    initiated_by: Option<String>,
    total_files: usize,
    generated_files: usize,
    failed_files: usize,
}

/// Keeps the normal request trace quiet while preserving actionable latency and
/// error telemetry in the rotating server logs.
#[derive(Clone, Copy)]
struct PerformanceResponseLogger;

impl<B> OnResponse<B> for PerformanceResponseLogger {
    fn on_response(self, response: &HttpResponse<B>, latency: Duration, span: &tracing::Span) {
        let latency_ms = latency.as_millis() as u64;
        let status = response.status();
        if status.is_server_error() {
            tracing::error!(parent: span, %status, latency_ms, "HTTP request failed");
        } else if status.is_client_error() {
            tracing::warn!(parent: span, %status, latency_ms, "HTTP request rejected");
        } else if latency >= Duration::from_secs(2) {
            tracing::warn!(parent: span, %status, latency_ms, "Very slow HTTP request completed");
        } else if latency >= Duration::from_millis(250) {
            tracing::info!(parent: span, %status, latency_ms, "Slow HTTP request completed");
        }
    }
}

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
    library_root: String,
    library_available: bool,
}

fn current_unix_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn opened_timestamp(state: &UserState, path: &str) -> u64 {
    let accessed = state.last_accessed.get(path).copied().unwrap_or(0);
    let played = state
        .playback
        .get(path)
        .map(|playback| playback.updated)
        .unwrap_or(0);
    accessed.max(played)
}

#[derive(Serialize)]
struct AdminPerformanceResponse {
    lines: Vec<String>,
    /// Server-side metric events: endpoint timings, request stages, downloads.
    server_lines: Vec<String>,
    /// Client error reports, grouped by screen on the metrics page.
    error_lines: Vec<String>,
}

#[derive(Serialize)]
struct ClearPerformanceResponse {
    removed: usize,
}

fn opened_timestamp_for_library_entry(state: &UserState, entry: &LibraryEntry) -> u64 {
    let mut timestamp = opened_timestamp(state, &entry.path);
    if entry.kind != "folder" {
        return timestamp;
    }

    let prefix = format!("{}/", entry.path);
    // User activity is persisted for the concrete media file. A folder/title
    // card should sort by its newest descendant activity, otherwise a show
    // such as Monarch falls back to its added date after an episode is played.
    for (path, accessed) in state.last_accessed.range(prefix.clone()..) {
        if !path.starts_with(&prefix) {
            break;
        }
        timestamp = timestamp.max(*accessed);
    }
    for (path, playback) in state.playback.range(prefix.clone()..) {
        if !path.starts_with(&prefix) {
            break;
        }
        timestamp = timestamp.max(playback.updated);
    }
    timestamp
}

fn touch_last_accessed(states: &mut UserStates, user_id: u64, path: &str) -> u64 {
    let now = current_unix_timestamp();
    states
        .users
        .entry(user_id)
        .or_default()
        .last_accessed
        .insert(path.to_string(), now);
    now
}

fn panic_summary(payload: &(dyn Any + Send)) -> String {
    payload
        .downcast_ref::<&'static str>()
        .map(|message| (*message).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic payload".to_owned())
}

/// Keeps a background worker alive for the lifetime of the process. A worker
/// that panics is restarted after a pause instead of disappearing silently,
/// which previously stalled downloads until TMS was restarted by hand.
fn supervise<Factory, Worker>(name: &'static str, mut worker: Factory)
where
    Factory: FnMut() -> Worker + Send + 'static,
    Worker: Future<Output = ()> + Send + 'static,
{
    tokio::spawn(async move {
        let mut restarts: u32 = 0;
        loop {
            match tokio::spawn(worker()).await {
                Ok(()) => return,
                Err(error) if error.is_panic() => {
                    restarts += 1;
                    let summary = panic_summary(error.into_panic().as_ref());
                    // Back off gradually so a worker that fails immediately on
                    // every attempt cannot saturate the CPU or the log file.
                    let pause = Duration::from_secs(5 * u64::from(restarts.min(12)));
                    tracing::error!(
                        worker = name,
                        restarts,
                        panic = %summary,
                        retry_in_seconds = pause.as_secs(),
                        "Background worker panicked; restarting it"
                    );
                    tokio::time::sleep(pause).await;
                }
                Err(_) => return,
            }
        }
    });
}

/// Requests are buffered in memory before a handler can check who sent them.
/// Only the streamed whole-file upload needs more than an upload chunk or note.
const MAX_BODY_BYTES: usize = 65 * 1024 * 1024;

const MAX_UPLOAD_BODY_BYTES: usize = 20 * 1024 * 1024 * 1024;

const MAX_SIGN_IN_BODY_BYTES: usize = 64 * 1024;

#[tokio::main]
async fn main() {
    let library_root = env::var_os("TMS_LIBRARY_ROOT")
        .or_else(|| env::var_os("FRAMEBOX_LIBRARY_ROOT"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\TariqsMediaServer"));
    let data_root = library_root.join(".tms-data");
    let port = env::var("TMS_PORT")
        .or_else(|_| env::var("FRAMEBOX_PORT"))
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(8787);
    let configured_bind = env::var("TMS_BIND_ADDRESS")
        .or_else(|_| env::var("FRAMEBOX_BIND_ADDRESS"))
        .unwrap_or_else(|_| "127.0.0.1".to_owned());
    let bind_ip = configured_bind
        .parse::<IpAddr>()
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let logs_dir = data_root.join("logs");
    let _ = std::fs::create_dir_all(&logs_dir);
    let file_appender = tracing_appender::rolling::daily(&logs_dir, "tms");
    let (log_writer, _log_guard) = tracing_appender::non_blocking(file_appender);
    let mut log_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
    for directive in ["tms_server=info", "tower_http=info"] {
        if let Ok(parsed) = directive.parse() {
            log_filter = log_filter.add_directive(parsed);
        }
    }
    tracing_subscriber::fmt()
        .with_env_filter(log_filter)
        .with_writer(log_writer)
        .with_ansi(false)
        .with_target(true)
        .with_thread_ids(true)
        .with_timer(tracing_subscriber::fmt::time::LocalTime::rfc_3339())
        .init();

    // A panic anywhere would otherwise only reach stderr, which the launcher
    // discards. Recording it keeps every failure diagnosable from the log file.
    let default_panic_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map(|location| format!("{}:{}", location.file(), location.line()))
            .unwrap_or_else(|| "unknown location".to_owned());
        tracing::error!(
            location = %location,
            panic = %panic_summary(info.payload()),
            "Panic caught; TMS keeps running"
        );
        default_panic_hook(info);
    }));

    if bind_ip.to_string() != configured_bind {
        tracing::warn!(
            configured = %configured_bind,
            using = %bind_ip,
            "TMS_BIND_ADDRESS is not a valid IP address; falling back to loopback"
        );
    }

    let library_duration_cache_path = data_root.join("library-durations.json");
    let library_duration_cache = std::fs::read(&library_duration_cache_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let state = AppState {
        library_root: library_root.clone(),
        discovery_lock: Arc::new(tokio::sync::Mutex::new(())),
        libraries_path: data_root.join("libraries.json"),
        users_path: data_root.join("users.json"),
        sessions_path: data_root.join("sessions.json"),
        legacy_folder_types_path: data_root.join("folder-types.json"),
        logs_dir,
        user_state_path: data_root.join("user-state.json"),
        folder_covers_path: data_root.join("folder-covers.json"),
        automatic_folder_covers_path: data_root.join("automatic-folder-covers.json"),
        folder_covers_dir: data_root.join("folder-covers"),
        profile_avatars_dir: data_root.join("profile-avatars"),
        trash_dir: data_root.join("trash"),
        trash_path: data_root.join("trash.json"),
        delete_requests_path: data_root.join("delete-requests.json"),
        storage_path: data_root.join("storage-allocations.json"),
        upload_sessions_path: data_root.join("upload-sessions.json"),
        uploads_dir: data_root.join("uploads"),
        upload_sessions_lock: Arc::new(tokio::sync::Mutex::new(())),
        upload_write_locks: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        download_jobs_path: data_root.join("yt-dlp-jobs.json"),
        magnet_jobs_path: data_root.join("magnet-jobs.json"),
        folder_downloads_dir: data_root.join("folder-downloads"),
        ytdlp_dir: data_root.join("yt-dlp"),
        ytdlp_path: data_root.join("yt-dlp").join("yt-dlp.exe"),
        ytdlp_staging_dir: data_root.join("yt-dlp").join("staging"),
        ytdlp_settings_path: data_root.join("yt-dlp").join("settings.json"),
        transcodes_dir: data_root.join("transcodes"),
        skip_segments_path: data_root.join("skip-segments.json"),
        shared_todo_path: data_root.join("shared-todo.json"),
        skip_fingerprints_dir: data_root.join("skip-fingerprints"),
        trickplay_dir: data_root.join("trickplay"),
        browser_media_dir: data_root.join("browser-media"),
        grid_thumbs_dir: data_root.join("grid-thumbs"),
        title_metadata_dir: data_root.join("title-metadata"),
        ffmpeg_path: env::var_os("TMS_FFMPEG")
            .or_else(|| env::var_os("FRAMEBOX_FFMPEG"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files\Jellyfin\Server\ffmpeg.exe")),
        ffprobe_path: env::var_os("TMS_FFPROBE")
            .or_else(|| env::var_os("FRAMEBOX_FFPROBE"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files\Jellyfin\Server\ffprobe.exe")),
        qbittorrent_url: env::var("TMS_QBITTORRENT_URL")
            .or_else(|_| env::var("FRAMEBOX_QBITTORRENT_URL"))
            .ok()
            .map(|value| value.trim().trim_end_matches('/').to_owned())
            .filter(|value| value.starts_with("http://") || value.starts_with("https://")),
        qbittorrent_username: env::var("TMS_QBITTORRENT_USERNAME")
            .or_else(|_| env::var("FRAMEBOX_QBITTORRENT_USERNAME"))
            .ok()
            .filter(|value| !value.trim().is_empty()),
        qbittorrent_password: env::var("TMS_QBITTORRENT_PASSWORD")
            .or_else(|_| env::var("FRAMEBOX_QBITTORRENT_PASSWORD"))
            .ok(),
        vpn_interface: env::var("TMS_VPN_INTERFACE")
            .or_else(|_| env::var("FRAMEBOX_VPN_INTERFACE"))
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty()),
        wyzie_api_key: env::var("TMS_WYZIE_API_KEY")
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty()),
        subdl_api_key: env::var("TMS_SUBDL_API_KEY")
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty()),
        qbittorrent_exe: env::var_os("TMS_QBITTORRENT_EXE")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files\qBittorrent\qbittorrent.exe")),
        proton_launcher_path: env::var_os("TMS_PROTON_LAUNCHER")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(r"C:\Program Files\Proton\VPN\ProtonVPN.Launcher.exe")
            }),
        qbittorrent_cookie: Arc::new(tokio::sync::Mutex::new(None)),
        qbittorrent_session_lock: Arc::new(tokio::sync::Mutex::new(())),
        active_downloads: Arc::new(tokio::sync::Mutex::new(BTreeSet::new())),
        qbit_zero_progress: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        qbit_last_recovery: Arc::new(tokio::sync::Mutex::new(None)),
        qbit_restart_lock: Arc::new(tokio::sync::Mutex::new(())),
        ytdlp_tool: Arc::new(tokio::sync::Mutex::new(YtDlpToolStatus::default())),
        ytdlp_notify: Arc::new(tokio::sync::Notify::new()),
        ytdlp_archive: Arc::new(tokio::sync::Mutex::new(ytdlp_archive::DownloadArchive::default())),
        active_transcodes: Arc::new(tokio::sync::Mutex::new(BTreeMap::new())),
        transcode_start_lock: Arc::new(tokio::sync::Mutex::new(())),
        http: reqwest::Client::new(),
        qbittorrent_http: reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(8))
            .build()
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "Falling back to a default qBittorrent HTTP client");
                reqwest::Client::new()
            }),
        persistence_lock: Arc::new(tokio::sync::Mutex::new(())),
        magnet_operation_lock: Arc::new(tokio::sync::Mutex::new(())),
        active_trickplay_libraries: Arc::new(tokio::sync::Mutex::new(BTreeMap::new())),
        finished_trickplay_libraries: Arc::new(tokio::sync::Mutex::new(BTreeMap::new())),
        trickplay_run_lock: Arc::new(tokio::sync::Mutex::new(())),
        trickplay_control_notify: Arc::new(tokio::sync::Notify::new()),
        preview_discovery: Arc::new(preview_discovery::DiscoverySignal::default()),
        active_thumbnail_libraries: Arc::new(tokio::sync::Mutex::new(BTreeMap::new())),
        active_browser_media_libraries: Arc::new(tokio::sync::Mutex::new(BTreeMap::new())),
        finished_browser_media_libraries: Arc::new(tokio::sync::Mutex::new(BTreeMap::new())),
        browser_media_control_notify: Arc::new(tokio::sync::Notify::new()),
        thumbnail_run_lock: Arc::new(tokio::sync::Mutex::new(())),
        thumbnail_control_notify: Arc::new(tokio::sync::Notify::new()),
        active_playback: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        subtitle_text_dir: data_root.join("subtitle-text"),
        subtitle_ocr: Arc::new(SubtitleOcrQueue::default()),
        watch_rooms: Arc::new(watch_rooms::WatchRooms::default()),
        library_duration_cache_path,
        library_duration_cache: Arc::new(tokio::sync::Mutex::new(library_duration_cache)),
        library_cache: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
        library_scan_locks: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        library_cache_generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        quality_cache: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        log_line_cache: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
    };
    ensure_external_library_mounts(&state).await;
    spawn_download_watcher(state.clone());
    discovery::requests::start_worker(state.clone());
    spawn_endpoint_stats_logger();
    spawn_ytdlp_tool_updater(state.clone());
    spawn_ytdlp_worker(state.clone());
    spawn_storage_maintenance(state.clone());
    uploads::spawn_upload_session_sweep(state.clone());
    spawn_trickplay_cache_sweep(state.clone());
    spawn_background_indexer(state.clone());
    spawn_preview_discovery_worker(state.clone());
    spawn_subtitle_ocr_worker(state.clone());
    spawn_subtitle_ocr_backlog_scanner(state.clone());
    playback_diagnostics::signal()
        .load_settings(data_root.join("playback-throttle.json"))
        .await;
    playback_diagnostics::spawn_served_logger();
    playback_diagnostics::spawn_runtime_stall_logger();
    transcode_retention::start(state.clone());
    {
        let state = state.clone();
        playback_diagnostics::spawn_playback_end_watcher(move || {
            state.trickplay_control_notify.notify_waiters();
            state.thumbnail_control_notify.notify_waiters();
            state.browser_media_control_notify.notify_waiters();
            state.subtitle_ocr.notify.notify_waiters();
        });
    }
    watch_rooms::spawn_room_sweeper(state.watch_rooms.clone());
    for (library, config) in read_libraries(&state).await {
        schedule_browser_media_library(state.clone(), library.clone());
        if config.trickplay_enabled {
            schedule_library_preload(state.clone(), library, TrickplayRun::Automatic, None);
        }
    }
    let transcode_files = Router::new()
        .fallback_service(ServeDir::new(state.transcodes_dir.clone()))
        .layer(SetResponseHeaderLayer::overriding(
            CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        ));

    let app = Router::new()
        .merge(discovery::routes())
        .route("/api/health", get(health))
        .route("/api/playback/active", get(playback_active))
        .route("/api/library", get(library))
        .route(
            "/api/libraries",
            get(libraries).put(update_library).post(create_library),
        )
        .route("/api/libraries/{name}", delete(delete_library))
        .route(
            "/api/libraries/{name}/trickplay",
            post(run_trickplay_library),
        )
        .route(
            "/api/admin/library-locations",
            get(admin_library_locations).post(create_library_location),
        )
        .route(
            "/api/admin/library-locations/folder",
            delete(remove_library_folder_mount),
        )
        .route(
            "/api/admin/library-locations/browse",
            get(browse_library_locations),
        )
        .route(
            "/api/admin/library-locations/pick-folder",
            post(pick_library_location_folder),
        )
        .route("/api/folders", post(create_folder))
        .route("/api/media", delete(delete_media))
        .route("/api/delete-requests", get(my_delete_requests).post(request_media_delete))
        .route("/api/admin/delete-requests", get(admin_delete_requests))
        .route("/api/admin/delete-requests/{id}", post(resolve_delete_request))
        .route("/api/move", post(move_media))
        .route("/api/move/batch", post(move_media_batch))
        .route("/api/rename", post(rename_media))
        .route("/api/trash", get(trash).delete(empty_trash))
        .route("/api/trash/{id}/restore", post(restore_trash))
        .route("/api/trash/{id}", delete(permanently_delete_trash))
        .route("/api/uploads", post(upload_file).layer(DefaultBodyLimit::max(MAX_UPLOAD_BODY_BYTES)))
        .route(
            "/api/uploads/sessions",
            get(uploads::list_upload_sessions).post(uploads::create_upload_session),
        )
        .route(
            "/api/uploads/sessions/{id}",
            get(uploads::get_upload_session)
                .put(uploads::put_upload_chunk)
                .delete(uploads::cancel_upload_session),
        )
        .route(
            "/api/uploads/sessions/{id}/complete",
            post(uploads::complete_upload_session),
        )
        .route("/api/folder-download", post(download_folder))
        .route("/api/storage/quota", get(storage_quota))
        .route(
            "/api/downloads/magnet",
            get(magnet_download_status).post(queue_magnet_download),
        )
        .route(
            "/api/downloads/magnet/prepare",
            post(prepare_magnet_download),
        )
        .route(
            "/api/downloads/magnet/control",
            post(control_magnet_download),
        )
        .route(
            "/api/downloads/yt-dlp",
            get(ytdlp_jobs).post(queue_ytdlp_download),
        )
        .route(
            "/api/downloads/yt-dlp/refresh",
            post(refresh_ytdlp_jobs),
        )
        .route(
            "/api/downloads/yt-dlp/inspect",
            post(inspect_ytdlp_download),
        )
        .route(
            "/api/downloads/yt-dlp/cookies/refresh",
            post(refresh_ytdlp_cookies),
        )
        .route(
            "/api/downloads/yt-dlp/{id}/control",
            post(control_ytdlp_download),
        )
        .route(
            "/api/library-title-folders",
            get(libraries).put(update_title_folder),
        )
        .route("/api/admin/logs", get(admin_logs))
        .route("/api/admin/performance", get(admin_performance))
        .route("/api/admin/performance/clear", post(clear_admin_performance))
        .route("/api/admin/logs/prune", post(prune_admin_logs))
        .route("/api/admin/processes", get(admin_processes))
        .route("/api/admin/processes/{id}/control", post(control_admin_process))
        .route("/api/client-errors", post(report_client_error))
        .route("/api/client-performance", post(report_client_performance))
        .route("/api/playback-diagnostics", post(report_playback_diagnostics))
        .route(
            "/api/admin/playback-throttle",
            get(admin_playback_throttle).put(update_admin_playback_throttle),
        )
        .route(
            "/api/admin/users/{id}/playback-buffer",
            get(admin_user_playback_buffer).put(update_admin_user_playback_buffer),
        )
        .route("/api/admin/users", get(admin_users).post(create_admin_user))
        .route(
            "/api/admin/downloads",
            get(admin_download_status).post(update_ytdlp_tool),
        )
        .route(
            "/api/admin/downloads/settings",
            put(update_ytdlp_settings),
        )
        .route(
            "/api/admin/downloads/cookies",
            get(admin_get_ytdlp_cookies)
                .post(admin_update_ytdlp_cookies)
                .delete(admin_delete_ytdlp_cookies),
        )
        .route(
            "/api/admin/downloads/cookies/extract",
            post(admin_extract_ytdlp_cookies),
        )
        .route(
            "/api/admin/downloads/cookies/test",
            post(admin_test_ytdlp_cookies),
        )
        .route(
            "/api/admin/users/{id}",
            axum::routing::put(update_admin_user).delete(delete_admin_user),
        )
        .route("/api/admin/users/{id}/sessions", get(admin_user_sessions))
        .route(
            "/api/admin/users/{id}/sessions/{token}",
            axum::routing::delete(revoke_admin_user_session),
        )
        .route("/api/auth/login", post(login).layer(DefaultBodyLimit::max(MAX_SIGN_IN_BODY_BYTES)))
        .route(
            "/api/auth/setup",
            get(setup_status)
                .post(setup_admin)
                .layer(DefaultBodyLimit::max(MAX_SIGN_IN_BODY_BYTES)),
        )
        .route("/api/auth/session", get(current_session).post(refresh_session))
        .route("/api/auth/activity", post(record_session_activity))
        .route("/api/auth/logout", post(logout))
        .route(
            "/api/profile",
            get(profile)
                .put(change_profile_password)
                .post(upload_profile_avatar),
        )
        .route("/api/profile/sessions", get(profile_sessions))
        .route(
            "/api/profile/sessions/{token}",
            axum::routing::delete(revoke_profile_session),
        )
        .route("/api/watch-rooms", get(watch_rooms::list_rooms).post(watch_rooms::create_room))
        .route("/api/watch-rooms/socket", get(watch_rooms::room_socket))
        .route("/api/activity", post(playback_activity))
        .route("/api/activity/access", post(access_activity))
        .route("/api/activity/file-download", post(file_download_activity))
        .route("/api/favorites", get(favorites).put(update_favorite))
        .route("/api/user-state", get(user_state))
        .route(
            "/api/playback-preferences",
            axum::routing::put(update_playback_preferences),
        )
        .route(
            "/api/caption-selection",
            axum::routing::put(update_caption_selection),
        )
        .route("/api/organize", axum::routing::put(organize_item))
        .route("/api/tags", post(create_tag))
        .route("/api/tags/{name}", axum::routing::delete(delete_tag))
        .route("/api/playlists", post(create_playlist))
        .route(
            "/api/playlists/{id}",
            axum::routing::put(update_playlist).delete(delete_playlist),
        )
        .route(
            "/api/playlists/{id}/clean-filenames",
            post(clean_playlist_filenames),
        )
        .route(
            "/api/folder-covers",
            get(folder_covers)
                .put(update_folder_cover)
                .delete(clear_folder_cover),
        )
        .route("/api/folder-covers/automatic", post(generate_automatic_folder_cover))
        .route("/api/title-metadata", get(title_metadata))
        .route("/api/skip-segments", get(skip_segments))
        .route(
            "/api/shared-todo",
            get(shared_todo).put(update_shared_todo),
        )
        .route("/api/subtitles", get(subtitles))
        .route("/api/subtitle", get(subtitle_file))
        .route("/api/embedded-subtitle", get(embedded_subtitle_file))
        .route("/api/subtitle-text-status", get(subtitle_text_status))
        .route("/api/remote-subtitle", get(remote_subtitle_file))
        .route("/api/preview-frame", get(preview_frame))
        .route("/api/grid-thumb", get(grid_thumb))
        .route("/api/qualities", get(qualities))
        .route("/api/transcode", get(transcode).delete(cancel_transcode))
        .route("/api/transcode/variant", get(auto_transcode_variant))
        // ServeDir reads 64 KiB per disk request by default. When the drive is
        // saturated a single read can take 1-2 s, which capped direct play at
        // well under 1 Mbps; larger reads keep video flowing through stalls.
        .nest_service("/media", ServeDir::new(&library_root).with_buf_chunk_size(MEDIA_READ_CHUNK_BYTES))
        .nest_service("/folder-downloads", ServeDir::new(state.folder_downloads_dir.clone()))
        .nest_service("/trash-files", ServeDir::new(state.trash_dir.clone()))
        .nest_service(
            "/folder-covers",
            ServeDir::new(state.folder_covers_dir.clone()),
        )
        .nest_service(
            "/profile-avatars",
            ServeDir::new(state.profile_avatars_dir.clone()),
        )
        .nest("/transcodes", transcode_files)
        .nest_service("/browser-media", ServeDir::new(state.browser_media_dir.clone()))
        // Every file and per-file endpoint is checked against the caller's
        // library access before it reaches a handler or static file service.
        .layer(axum::middleware::from_fn_with_state(state.clone(), file_access_guard))
        .layer(axum::middleware::from_fn_with_state(state.clone(), track_playback_transfer))
        .layer(axum::middleware::from_fn(record_endpoint_timing))
        // Library responses can be many megabytes of repetitive JSON. Mobile
        // WebViews otherwise spend most of startup transferring that payload.
        .layer(CompressionLayer::new())
        .layer(CorsLayer::permissive())
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(
            TraceLayer::new_for_http()
                // Rejected and slow responses name their route. The query string
                // is left out because media URLs can carry session tokens.
                .make_span_with(|request: &axum::http::Request<_>| {
                    tracing::info_span!("request", method = %request.method(), path = %request.uri().path())
                })
                .on_response(PerformanceResponseLogger),
        )
        // Outermost layer: a panic inside any handler becomes a 500 for that one
        // request instead of tearing down the connection or the server.
        .layer(CatchPanicLayer::custom(|payload: Box<dyn Any + Send>| {
            tracing::error!(
                panic = %panic_summary(payload.as_ref()),
                "Request handler panicked; returning 500"
            );
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "message": "TMS hit an unexpected error handling this request. It has been logged."
                })),
            )
                .into_response()
        }))
        .with_state(state);

    let address = SocketAddr::new(bind_ip, port);
    let Some(listener) = bind_with_retry(address).await else {
        tracing::error!(%address, "Could not bind the TMS port; another process is holding it");
        std::process::exit(1);
    };
    tracing::info!(%address, library = %library_root.display(), "TMS server ready");
    if let Err(error) = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    {
        tracing::error!(%error, "TMS server stopped serving");
    }
}

/// A restart usually races the previous process releasing the port. Retrying
/// briefly turns that race into a short delay instead of a failed startup.
async fn bind_with_retry(address: SocketAddr) -> Option<tokio::net::TcpListener> {
    for attempt in 1..=120_u32 {
        match tokio::net::TcpListener::bind(address).await {
            Ok(listener) => return Some(listener),
            Err(error) => {
                tracing::warn!(
                    %address,
                    attempt,
                    %error,
                    "Could not bind the TMS port yet; retrying"
                );
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    }
    None
}

#[cfg(test)]
mod auth_persistence_tests;

#[cfg(test)]
mod reported_regression_tests;
mod playback_progress;

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

async fn launch_local_helper(path: &Path, arguments: &[&str]) -> Result<(), String> {
    if !path.is_file() {
        return Err(format!("{} is not installed.", path.display()));
    }
    hidden_async_command(path)
        .args(arguments)
        .spawn()
        .map(|_| ())
        .map_err(|_| format!("Could not start {}.", path.display()))
}

async fn health(State(state): State<AppState>) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok",
        library_root: state.library_root.display().to_string(),
        library_available: state.library_root.is_dir(),
    })
}

async fn shutdown_signal() {
    if let Err(error) = tokio::signal::ctrl_c().await {
        tracing::warn!(%error, "Ctrl-C handler unavailable; keeping TMS running");
        std::future::pending::<()>().await;
    }
}

// Every server-launched tool must remain invisible in interactive Windows sessions.
fn hidden_async_command(program: impl AsRef<std::ffi::OsStr>) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(program);
    command.creation_flags_windows_hidden();
    command
}

fn hidden_sync_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    command.creation_flags_windows_hidden();
    command
}

trait WindowsHiddenCommand {
    fn creation_flags_windows_hidden(&mut self) -> &mut Self;
}

impl WindowsHiddenCommand for tokio::process::Command {
    fn creation_flags_windows_hidden(&mut self) -> &mut Self {
        #[cfg(windows)]
        self.creation_flags(0x08000000);
        self
    }
}

impl WindowsHiddenCommand for std::process::Command {
    fn creation_flags_windows_hidden(&mut self) -> &mut Self {
        #[cfg(windows)]
        self.creation_flags(0x08000000);
        self
    }
}

#[cfg(test)]
mod tests;
