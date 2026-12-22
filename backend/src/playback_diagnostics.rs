//! Playback connection diagnostics and the shared "playback active" signal.
//!
//! # Reading a playback session from the logs
//!
//! Logs are daily files named `tms.YYYY-MM-DD` in the data directory's `logs`
//! folder. Every line below carries `user_id` and `network` (`tailscale`, `lan`,
//! `local` or `internet`; never the raw address).
//!
//! ```text
//! # Everything about connection quality, in time order:
//! rg 'event="playback_(net|stall|served)"' 'logs/tms.<date>'
//! # One player session (the id is in every client line):
//! rg 'playback_session=<id>' 'logs/tms.<date>'
//! # One viewer, including the server's bytes/s for their streams:
//! rg 'event="playback_(net|stall|served)".*user_id=<id>' 'logs/tms.<date>'
//! # Only Tailscale viewers:
//! rg 'event="playback_(net|stall|served)".*network=tailscale' 'logs/tms.<date>'
//! ```
//!
//! * `playback_net` (client, every ~12 s while playing): `download_mbps` is the
//!   measured throughput of the segments/ranges fetched in that interval,
//!   `needed_mbps` the bitrate being played, `headroom` their ratio (below ~1.3
//!   the link cannot keep up), plus buffer ahead, stalls and dropped frames.
//! * `playback_stall` (client): one line per finished stall with its duration.
//! * `playback_served` (server, every ~15 s per stream): bytes/s actually sent,
//!   per-request transfer rate and time to first byte for each request.
//!
//! See [`grep_help`] for the same text at runtime.

use std::{
    collections::HashMap,
    net::IpAddr,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex, OnceLock, RwLock,
    },
    task::{Context, Poll},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use axum::body::{Body, Bytes};
use axum::http::HeaderMap;
use serde::{Deserialize, Serialize};

/// Returns the grep recipes documented at the top of this module.
#[allow(dead_code)]
pub fn grep_help() -> &'static str {
    "rg 'event=\"playback_(net|stall|served)\"' logs/tms.<date>   # all sessions\n\
     rg 'playback_session=<id>' logs/tms.<date>                  # one player session\n\
     rg 'event=\"playback_(net|stall|served)\".*user_id=<id>' logs/tms.<date>"
}

/// Playback counts as active for this long after the last segment, media range
/// or player heartbeat. Background work resumes at most about this long (plus
/// the watcher interval) after the last viewer stops.
pub const PLAYBACK_ACTIVE_WINDOW: Duration = Duration::from_secs(40);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Background-work throttle
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ThrottleMode {
    /// Pause heavy background work while anyone is playing.
    Pause,
    /// Keep working at reduced speed: idle CPU priority, one FFmpeg thread and
    /// a read-rate cap.
    Limit,
    /// Playback does not affect background work.
    Off,
}

fn default_limit_read_mb_per_sec() -> u32 {
    20
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ThrottleSettings {
    pub mode: ThrottleMode,
    /// Read cap for background media reads in Limit mode, in MB/s.
    #[serde(default = "default_limit_read_mb_per_sec")]
    pub limit_read_mb_per_sec: u32,
}

impl Default for ThrottleSettings {
    fn default() -> Self {
        Self { mode: ThrottleMode::Pause, limit_read_mb_per_sec: default_limit_read_mb_per_sec() }
    }
}

impl ThrottleSettings {
    pub fn valid(&self) -> bool {
        (1..=2_000).contains(&self.limit_read_mb_per_sec)
    }
}

/// Reduced-speed parameters for one background job while playback is active.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThrottleLimit {
    pub read_bytes_per_sec: u64,
}

impl ThrottleLimit {
    /// FFmpeg `-readrate` (multiple of real time) that keeps reading a file of
    /// `file_bytes` lasting `duration_seconds` under the byte cap.
    pub fn ffmpeg_readrate(&self, file_bytes: u64, duration_seconds: f64) -> Option<f64> {
        if file_bytes == 0 || !duration_seconds.is_finite() || duration_seconds <= 0.0 {
            return None;
        }
        let source_bytes_per_sec = file_bytes as f64 / duration_seconds;
        Some((self.read_bytes_per_sec as f64 / source_bytes_per_sec).clamp(0.1, 1_000.0))
    }
}

pub struct PlaybackSignal {
    last_activity_ms: AtomicU64,
    settings: RwLock<ThrottleSettings>,
    settings_path: OnceLock<PathBuf>,
    /// Woken when playback ends, so paused workers resume without waiting out
    /// their own polling interval.
    pub ended: tokio::sync::Notify,
}

pub fn signal() -> &'static PlaybackSignal {
    static SIGNAL: OnceLock<PlaybackSignal> = OnceLock::new();
    SIGNAL.get_or_init(|| PlaybackSignal {
        last_activity_ms: AtomicU64::new(0),
        settings: RwLock::new(ThrottleSettings::default()),
        settings_path: OnceLock::new(),
        ended: tokio::sync::Notify::new(),
    })
}

impl PlaybackSignal {
    /// Records that someone is playing right now.
    pub fn mark(&self) {
        self.last_activity_ms.store(now_ms(), Ordering::Relaxed);
    }

    pub fn active(&self) -> bool {
        let last = self.last_activity_ms.load(Ordering::Relaxed);
        last != 0 && now_ms().saturating_sub(last) < PLAYBACK_ACTIVE_WINDOW.as_millis() as u64
    }

    pub fn settings(&self) -> ThrottleSettings {
        *self.settings.read().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// True while heavy background work should stay paused.
    pub fn pauses_background(&self) -> bool {
        self.settings().mode == ThrottleMode::Pause && self.active()
    }

    /// Reduced-speed parameters while playback is active in Limit mode.
    pub fn limit(&self) -> Option<ThrottleLimit> {
        let settings = self.settings();
        (settings.mode == ThrottleMode::Limit && self.active()).then(|| ThrottleLimit {
            read_bytes_per_sec: u64::from(settings.limit_read_mb_per_sec) * 1_000_000,
        })
    }

    /// Whether the presence of playback should change background work at all.
    pub fn affects_background(&self) -> bool {
        self.settings().mode != ThrottleMode::Off && self.active()
    }

    pub async fn load_settings(&self, path: PathBuf) {
        if let Ok(bytes) = tokio::fs::read(&path).await
            && let Ok(settings) = serde_json::from_slice::<ThrottleSettings>(&bytes)
            && settings.valid()
        {
            *self.settings.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = settings;
        }
        let _ = self.settings_path.set(path);
    }

    pub async fn save_settings(&self, settings: ThrottleSettings) -> std::io::Result<()> {
        if let Some(path) = self.settings_path.get() {
            if let Some(parent) = path.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            let temp = path.with_extension("json.tmp");
            tokio::fs::write(&temp, serde_json::to_vec_pretty(&settings).unwrap_or_default()).await?;
            tokio::fs::rename(&temp, path).await?;
        }
        *self.settings.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = settings;
        self.ended.notify_waiters();
        Ok(())
    }

    /// Waits until heavy background work may continue. Returns immediately when
    /// nothing is playing or the policy is not "pause".
    pub async fn wait_until_background_allowed(&self) {
        let mut logged = false;
        while self.pauses_background() {
            if !logged {
                tracing::info!(target: "tms_server::playback", event = "background_paused_for_playback", "Background work paused while media is playing");
                logged = true;
            }
            tokio::select! {
                _ = self.ended.notified() => {},
                _ = tokio::time::sleep(Duration::from_secs(5)) => {},
            }
        }
        if logged {
            tracing::info!(target: "tms_server::playback", event = "background_resumed_after_playback", "Background work resumed after playback");
        }
    }
}

/// Wakes paused background workers shortly after the last viewer stops.
pub fn spawn_playback_end_watcher(on_end: impl Fn() + Send + Sync + 'static) {
    tokio::spawn(async move {
        let mut was_active = false;
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let active = signal().active();
            if was_active && !active {
                tracing::info!(target: "tms_server::playback", event = "playback_idle", "No media playing; background work may resume");
                signal().ended.notify_waiters();
                on_end();
            }
            was_active = active;
        }
    });
}

/// Record gaps in the runtime's ability to run even a cheap timer. These
/// timestamps let slow HTTP logs be separated from a server-wide stall.
pub fn spawn_runtime_stall_logger() {
    tokio::spawn(async {
        let tick = Duration::from_secs(2);
        loop {
            let started = std::time::Instant::now();
            tokio::time::sleep(tick).await;
            let delayed = started.elapsed().saturating_sub(tick);
            if delayed >= tick {
                tracing::warn!(
                    target: "tms_server::performance",
                    event = "runtime_timer_delayed",
                    delay_ms = delayed.as_millis() as u64,
                    playback_active = signal().active(),
                    "Backend runtime timer was delayed"
                );
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Client network classification
// ---------------------------------------------------------------------------

/// Classifies the viewer's network without exposing the address. The local
/// frontend proxy appends the peer address last to `X-Forwarded-For`, so the
/// last entry is the trustworthy one when the request came through it.
pub fn client_network(peer: Option<IpAddr>, headers: &HeaderMap) -> &'static str {
    let forwarded = headers
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.rsplit(',').next())
        .and_then(|value| value.trim().parse::<IpAddr>().ok());
    let address = match (peer, forwarded) {
        (Some(peer), Some(forwarded)) if peer.to_canonical().is_loopback() => forwarded,
        (Some(peer), _) => peer,
        (None, Some(forwarded)) => forwarded,
        (None, None) => return "unknown",
    };
    classify_address(address)
}

pub fn classify_address(address: IpAddr) -> &'static str {
    match address.to_canonical() {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            if v4.is_loopback() {
                "local"
            } else if a == 100 && (64..128).contains(&b) {
                "tailscale"
            } else if v4.is_private() || v4.is_link_local() {
                "lan"
            } else {
                "internet"
            }
        }
        IpAddr::V6(v6) => {
            let segments = v6.segments();
            if v6.is_loopback() {
                "local"
            } else if segments[0] == 0xfd7a && segments[1] == 0x115c && segments[2] == 0xa1e0 {
                "tailscale"
            } else if (segments[0] & 0xfe00) == 0xfc00 || (segments[0] & 0xffc0) == 0xfe80 {
                "lan"
            } else {
                "internet"
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Client-reported diagnostics
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub struct DownloadSample {
    pub bytes: u64,
    pub ms: f64,
    /// Time to first byte, when the client could measure it.
    #[serde(default)]
    pub ttfb_ms: Option<f64>,
}

#[derive(Deserialize, Default)]
pub struct StallSample {
    /// Seconds into the media where the stall happened.
    #[serde(default)]
    pub position: f64,
    pub duration_ms: f64,
    /// Client clock (ms since epoch) when the stall began.
    #[serde(default)]
    pub started_at: u64,
}

#[derive(Deserialize, Default)]
pub struct PlaybackDiagnosticsReport {
    pub session: String,
    #[serde(default)]
    pub path: String,
    /// `direct`, `copy` (video copied into HLS) or `transcode`.
    #[serde(default)]
    pub delivery: String,
    #[serde(default)]
    pub quality: String,
    #[serde(default)]
    pub rendition_height: u32,
    /// Bitrate of what is actually streamed when known (transcode target).
    #[serde(default)]
    pub rendition_bitrate_bps: u64,
    #[serde(default)]
    pub stream_key: String,
    #[serde(default)]
    pub interval_ms: f64,
    #[serde(default)]
    pub position: f64,
    #[serde(default)]
    pub duration: f64,
    #[serde(default)]
    pub playing: bool,
    #[serde(default)]
    pub buffer_ahead_s: f64,
    #[serde(default)]
    pub stalled_now: bool,
    #[serde(default)]
    pub downloads: Vec<DownloadSample>,
    #[serde(default)]
    pub stalls: Vec<StallSample>,
    #[serde(default)]
    pub dropped_frames: u64,
    #[serde(default)]
    pub total_frames: u64,
    #[serde(default)]
    pub buffer_setting: String,
    #[serde(default)]
    pub buffer_trims: u32,
    /// Direct play only: estimated download rate from how fast the native
    /// buffer grew, and the probe range download.
    #[serde(default)]
    pub estimated_mbps: Option<f64>,
    #[serde(default)]
    pub device_class: String,
    /// Media element state at report time, for stalls that happen with data
    /// already buffered.
    #[serde(default)]
    pub playback_rate: Option<f64>,
    #[serde(default)]
    pub ready_state: Option<u8>,
    #[serde(default)]
    pub network_state: Option<u8>,
    #[serde(default)]
    pub element_paused: Option<bool>,
    #[serde(default)]
    pub seeking: Option<bool>,
    #[serde(default)]
    pub visibility: String,
    #[serde(default)]
    pub audio_only: Option<bool>,
    #[serde(default)]
    pub buffered_ranges: String,
    #[serde(default)]
    pub media_error: Option<u16>,
    /// Recent media element events since the previous report.
    #[serde(default)]
    pub events: Vec<MediaEventSample>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct MediaEventSample {
    #[serde(default)]
    pub at: u64,
    #[serde(default)]
    pub event: String,
    #[serde(default)]
    pub position: f64,
    #[serde(default)]
    pub ready_state: i8,
    #[serde(default)]
    pub network_state: i8,
    #[serde(default)]
    pub buffer_ahead_s: f64,
    #[serde(default)]
    pub detail: String,
}

pub struct DiagnosticsSummary {
    pub samples: usize,
    pub bytes: u64,
    pub download_mbps: Option<f64>,
    pub min_mbps: Option<f64>,
    pub median_mbps: Option<f64>,
    pub max_ttfb_ms: Option<f64>,
    pub stall_count: usize,
    pub stall_ms: f64,
}

fn mbps(bytes: u64, ms: f64) -> Option<f64> {
    (ms > 0.0 && bytes > 0).then(|| bytes as f64 * 8.0 / (ms / 1_000.0) / 1_000_000.0)
}

pub fn summarize(report: &PlaybackDiagnosticsReport) -> DiagnosticsSummary {
    let samples: Vec<&DownloadSample> = report
        .downloads
        .iter()
        .filter(|sample| sample.bytes > 0 && sample.ms.is_finite() && sample.ms > 0.0)
        .collect();
    let bytes = samples.iter().map(|sample| sample.bytes).sum();
    let ms = samples.iter().map(|sample| sample.ms).sum::<f64>();
    let mut rates: Vec<f64> = samples.iter().filter_map(|sample| mbps(sample.bytes, sample.ms)).collect();
    rates.sort_by(|a, b| a.total_cmp(b));
    DiagnosticsSummary {
        samples: samples.len(),
        bytes,
        download_mbps: mbps(bytes, ms),
        min_mbps: rates.first().copied(),
        median_mbps: rates.get(rates.len() / 2).copied(),
        max_ttfb_ms: samples.iter().filter_map(|sample| sample.ttfb_ms).filter(|value| value.is_finite()).reduce(f64::max),
        stall_count: report.stalls.len(),
        stall_ms: report.stalls.iter().map(|stall| stall.duration_ms.max(0.0)).sum(),
    }
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn short(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

/// Writes the client's report as structured log lines. `source_mbps` is the
/// average bitrate of the file on disk.
pub fn log_report(report: &PlaybackDiagnosticsReport, user_id: u64, network: &str, source_mbps: Option<f64>) {
    let summary = summarize(report);
    let needed_mbps = match report.delivery.as_str() {
        "transcode" if report.rendition_bitrate_bps > 0 => Some(report.rendition_bitrate_bps as f64 / 1_000_000.0),
        _ => source_mbps,
    };
    let measured = summary.download_mbps.or(report.estimated_mbps);
    let headroom = measured.zip(needed_mbps).filter(|(_, needed)| *needed > 0.0).map(|(measured, needed)| round2(measured / needed));
    let session = short(&report.session, 64);
    tracing::info!(
        target: "tms_server::playback_net",
        event = "playback_net",
        playback_session = %session,
        user_id,
        network,
        device_class = %short(&report.device_class, 16),
        delivery = %short(&report.delivery, 16),
        quality = %short(&report.quality, 24),
        rendition_height = report.rendition_height,
        stream = %short(&report.stream_key, 32),
        source_mbps = ?source_mbps.map(round2),
        needed_mbps = ?needed_mbps.map(round2),
        download_mbps = ?summary.download_mbps.map(round2),
        estimated_mbps = ?report.estimated_mbps.map(round2),
        headroom = ?headroom,
        min_mbps = ?summary.min_mbps.map(round2),
        median_mbps = ?summary.median_mbps.map(round2),
        max_ttfb_ms = ?summary.max_ttfb_ms.map(|value| value.round() as u64),
        downloads = summary.samples,
        download_bytes = summary.bytes,
        buffer_ahead_s = round2(report.buffer_ahead_s.max(0.0)),
        buffer_setting = %short(&report.buffer_setting, 16),
        buffer_trims = report.buffer_trims,
        stalls = summary.stall_count,
        stall_ms = summary.stall_ms.round() as u64,
        stalled_now = report.stalled_now,
        dropped_frames = report.dropped_frames,
        total_frames = report.total_frames,
        playing = report.playing,
        position_s = report.position.max(0.0).round() as u64,
        interval_ms = report.interval_ms.max(0.0).round() as u64,
        playback_rate = ?report.playback_rate,
        ready_state = ?report.ready_state,
        network_state = ?report.network_state,
        element_paused = ?report.element_paused,
        seeking = ?report.seeking,
        visibility = %short(&report.visibility, 16),
        audio_only = ?report.audio_only,
        buffered = %short(&report.buffered_ranges, 200),
        media_error = ?report.media_error,
        path = %short(&report.path, 400),
        "Playback connection sample"
    );
    // The event trail only matters around trouble; normal playback would
    // otherwise log a line of timeupdate-free noise every report.
    let trouble = report.stalled_now
        || !report.stalls.is_empty()
        || report.media_error.is_some()
        || report.events.iter().any(|event| matches!(event.event.as_str(), "waiting" | "stalled" | "error" | "abort" | "emptied" | "pause"));
    if trouble && !report.events.is_empty() {
        let trail = report
            .events
            .iter()
            .take(40)
            .map(|event| {
                let detail = if event.detail.is_empty() { String::new() } else { format!("({})", short(&event.detail, 80)) };
                format!(
                    "{}:{}{}@{:.1} rs={} ns={} ahead={:.1}",
                    event.at,
                    short(&event.event, 24),
                    detail,
                    event.position,
                    event.ready_state,
                    event.network_state,
                    event.buffer_ahead_s
                )
            })
            .collect::<Vec<_>>()
            .join(" | ");
        tracing::info!(
            target: "tms_server::playback_net",
            event = "playback_media_trail",
            playback_session = %session,
            user_id,
            trail = %trail,
            "Playback media event trail"
        );
    }
    for stall in report.stalls.iter().take(20) {
        tracing::info!(
            target: "tms_server::playback_net",
            event = "playback_stall",
            playback_session = %session,
            user_id,
            network,
            delivery = %short(&report.delivery, 16),
            quality = %short(&report.quality, 24),
            position_s = stall.position.max(0.0).round() as u64,
            duration_ms = stall.duration_ms.max(0.0).round() as u64,
            started_at_ms = stall.started_at,
            buffer_ahead_s = round2(report.buffer_ahead_s.max(0.0)),
            download_mbps = ?summary.download_mbps.map(round2),
            needed_mbps = ?needed_mbps.map(round2),
            "Playback stalled"
        );
    }
}

// ---------------------------------------------------------------------------
// Server-side transfer accounting for segments and media ranges
// ---------------------------------------------------------------------------

const SERVED_LOG_INTERVAL: Duration = Duration::from_secs(15);

#[derive(Default)]
struct TransferWindow {
    user_id: u64,
    network: &'static str,
    kind: &'static str,
    started: Option<Instant>,
    bytes: u64,
    requests: u32,
    completed: u32,
    aborted: u32,
    /// Per finished request: (bytes, ms from first byte to end).
    transfers: Vec<(u64, f64)>,
    ttfb_ms: Vec<u32>,
    last_seen: Option<Instant>,
}

fn transfers() -> &'static Mutex<HashMap<String, TransferWindow>> {
    static TRANSFERS: OnceLock<Mutex<HashMap<String, TransferWindow>>> = OnceLock::new();
    TRANSFERS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The stream a served path belongs to: the HLS output key for transcodes, or
/// the file for direct media. `None` for anything that is not playback.
pub fn transfer_stream(path: &str) -> Option<(&'static str, String)> {
    if let Some(rest) = path.strip_prefix("/transcodes/") {
        let key = rest.split('/').next().unwrap_or_default();
        let is_media = rest.ends_with(".ts") || rest.ends_with(".m4s") || rest.ends_with(".mp4") || rest.ends_with(".aac");
        return (!key.is_empty() && is_media).then(|| ("segment", key.chars().take(32).collect()));
    }
    let (kind, rest) = if let Some(rest) = path.strip_prefix("/media/") {
        ("media", rest)
    } else if let Some(rest) = path.strip_prefix("/browser-media/") {
        ("browser_media", rest)
    } else {
        return None;
    };
    let extension = rest.rsplit('.').next().unwrap_or_default().to_ascii_lowercase();
    const PLAYABLE: [&str; 16] = ["mp4", "m4v", "mkv", "webm", "mov", "avi", "ts", "m2ts", "wmv", "flv", "mp3", "m4a", "flac", "ogg", "opus", "wav"];
    if !PLAYABLE.contains(&extension.as_str()) {
        return None;
    }
    // Identify the file without writing the media name into every line.
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    rest.hash(&mut hasher);
    Some((kind, format!("{kind}-{:012x}", hasher.finish() & 0xffff_ffff_ffff)))
}

struct TransferTracker {
    key: String,
    started: Instant,
    first_byte: Option<Instant>,
    bytes: u64,
    finished: bool,
    last_mark: Instant,
}

impl TransferTracker {
    fn record(&mut self, bytes: usize) {
        let now = Instant::now();
        if self.first_byte.is_none() {
            self.first_byte = Some(now);
            let ttfb = now.duration_since(self.started).as_millis().min(u32::MAX as u128) as u32;
            if let Some(window) = transfers().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get_mut(&self.key)
                && window.ttfb_ms.len() < 400
            {
                window.ttfb_ms.push(ttfb);
            }
        }
        self.bytes += bytes as u64;
        if let Some(window) = transfers().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get_mut(&self.key) {
            window.bytes += bytes as u64;
            window.last_seen = Some(now);
        }
        if now.duration_since(self.last_mark) > Duration::from_secs(2) {
            signal().mark();
            self.last_mark = now;
        }
    }

    fn finish(&mut self, completed: bool) {
        if self.finished {
            return;
        }
        self.finished = true;
        let elapsed_ms = self.first_byte.map(|first| first.elapsed().as_secs_f64() * 1_000.0).unwrap_or(0.0);
        if let Some(window) = transfers().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get_mut(&self.key) {
            if completed { window.completed += 1 } else { window.aborted += 1 }
            if self.bytes > 0 && window.transfers.len() < 400 {
                window.transfers.push((self.bytes, elapsed_ms));
            }
        }
    }
}

/// Response body that counts bytes as the client consumes them.
pub struct CountingBody {
    inner: Body,
    tracker: TransferTracker,
}

impl Drop for CountingBody {
    fn drop(&mut self) {
        self.tracker.finish(false);
    }
}

impl http_body::Body for CountingBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<http_body::Frame<Bytes>, axum::Error>>> {
        let this = &mut *self;
        let poll = Pin::new(&mut this.inner).poll_frame(cx);
        match &poll {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    this.tracker.record(data.len());
                }
            }
            Poll::Ready(None) => this.tracker.finish(true),
            _ => {}
        }
        poll
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.inner.size_hint()
    }
}

/// Starts accounting for one playback request and wraps its body.
pub fn track_transfer(kind: &'static str, stream: String, user_id: u64, network: &'static str, started: Instant, body: Body) -> Body {
    signal().mark();
    {
        let mut map = transfers().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let window = map.entry(stream.clone()).or_default();
        window.user_id = user_id;
        window.network = network;
        window.kind = kind;
        window.started.get_or_insert(started);
        window.requests += 1;
        window.last_seen = Some(started);
    }
    Body::new(CountingBody {
        inner: body,
        tracker: TransferTracker { key: stream, started, first_byte: None, bytes: 0, finished: false, last_mark: started },
    })
}

fn percentile(sorted: &[f64], fraction: f64) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    Some(sorted[((sorted.len() - 1) as f64 * fraction).round() as usize])
}

/// Logs bytes/s served per stream every 15 s while it is active.
pub fn spawn_served_logger() {
    tokio::spawn(async {
        let mut interval = tokio::time::interval(SERVED_LOG_INTERVAL);
        interval.tick().await;
        loop {
            interval.tick().await;
            let now = Instant::now();
            let windows: Vec<(String, TransferWindow)> = {
                let mut map = transfers().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                map.retain(|_, window| window.last_seen.is_some_and(|seen| now.duration_since(seen) < Duration::from_secs(120)) || window.bytes > 0);
                map.iter_mut()
                    .filter(|(_, window)| window.bytes > 0 || window.requests > 0)
                    .map(|(key, window)| {
                        let fresh = TransferWindow {
                            user_id: window.user_id,
                            network: window.network,
                            kind: window.kind,
                            started: Some(now),
                            last_seen: window.last_seen,
                            ..Default::default()
                        };
                        (key.clone(), std::mem::replace(window, fresh))
                    })
                    .collect()
            };
            for (stream, window) in windows {
                let seconds = window.started.map(|started| now.duration_since(started).as_secs_f64()).unwrap_or(SERVED_LOG_INTERVAL.as_secs_f64()).max(1.0);
                let mut rates: Vec<f64> = window
                    .transfers
                    .iter()
                    .filter(|(bytes, ms)| *bytes >= 64 * 1024 && *ms > 0.0)
                    .filter_map(|(bytes, ms)| mbps(*bytes, *ms))
                    .collect();
                rates.sort_by(|a, b| a.total_cmp(b));
                let mut ttfb = window.ttfb_ms.clone();
                ttfb.sort_unstable();
                tracing::info!(
                    target: "tms_server::playback_net",
                    event = "playback_served",
                    stream = %stream,
                    kind = window.kind,
                    user_id = window.user_id,
                    network = window.network,
                    served_bytes = window.bytes,
                    served_mbps = round2(window.bytes as f64 * 8.0 / seconds / 1_000_000.0),
                    window_s = round2(seconds),
                    requests = window.requests,
                    completed = window.completed,
                    aborted = window.aborted,
                    transfer_mbps_min = ?rates.first().copied().map(round2),
                    transfer_mbps_median = ?percentile(&rates, 0.5).map(round2),
                    ttfb_ms_median = ?ttfb.get(ttfb.len() / 2),
                    ttfb_ms_max = ?ttfb.last(),
                    ttfb_ms = ?window.ttfb_ms.iter().take(40).collect::<Vec<_>>(),
                    "Playback bytes served"
                );
            }
        }
    });
}

/// Average bitrate of a file on disk, for comparing with measured throughput.
pub async fn source_mbps(path: &Path, duration_seconds: f64) -> Option<f64> {
    if !duration_seconds.is_finite() || duration_seconds < 1.0 {
        return None;
    }
    let size = tokio::fs::metadata(path).await.ok()?.len();
    mbps(size, duration_seconds * 1_000.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn classifies_networks_without_raw_addresses() {
        // Use network boundaries as fixtures so the tests contain no device addresses.
        let shared_range_start = Ipv4Addr::new(100, 64, 0, 0);
        let shared_range_end = Ipv4Addr::new(100, 127, 255, 255);
        let outside_shared_range = Ipv4Addr::new(100, 63, 255, 255);
        let private_192_range = Ipv4Addr::new(192, 168, 0, 0);
        let private_10_range = Ipv4Addr::new(10, 0, 0, 0);
        let tailscale_v6_prefix = Ipv6Addr::new(0xfd7a, 0x115c, 0xa1e0, 0, 0, 0, 0, 0);
        let documentation_address = Ipv4Addr::new(203, 0, 113, 1);
        assert_eq!(classify_address(shared_range_start.into()), "tailscale");
        assert_eq!(classify_address(shared_range_end.into()), "tailscale");
        assert_eq!(classify_address(outside_shared_range.into()), "internet");
        assert_eq!(classify_address(private_192_range.into()), "lan");
        assert_eq!(classify_address(private_10_range.into()), "lan");
        assert_eq!(classify_address(Ipv4Addr::LOCALHOST.into()), "local");
        assert_eq!(classify_address(shared_range_start.to_ipv6_mapped().into()), "tailscale");
        assert_eq!(classify_address(tailscale_v6_prefix.into()), "tailscale");
        assert_eq!(classify_address(documentation_address.into()), "internet");
    }

    #[test]
    fn proxied_requests_use_the_last_forwarded_address() {
        let mut headers = HeaderMap::new();
        let first_hop = Ipv4Addr::new(203, 0, 113, 1);
        let last_hop = Ipv4Addr::new(100, 64, 0, 0);
        let direct_peer = Ipv4Addr::new(192, 168, 0, 0);
        headers.insert("x-forwarded-for", format!("{first_hop}, {last_hop}").parse().unwrap());
        assert_eq!(client_network(Some(Ipv4Addr::LOCALHOST.into()), &headers), "tailscale");
        assert_eq!(client_network(Some(direct_peer.into()), &headers), "lan");
        assert_eq!(client_network(None, &HeaderMap::new()), "unknown");
    }

    #[test]
    fn summarizes_download_throughput() {
        let report = PlaybackDiagnosticsReport {
            downloads: vec![
                DownloadSample { bytes: 1_000_000, ms: 1_000.0, ttfb_ms: Some(40.0) },
                DownloadSample { bytes: 3_000_000, ms: 1_000.0, ttfb_ms: Some(90.0) },
                DownloadSample { bytes: 0, ms: 5.0, ttfb_ms: None },
            ],
            stalls: vec![StallSample { position: 10.0, duration_ms: 2_500.0, started_at: 0 }],
            ..Default::default()
        };
        let summary = summarize(&report);
        assert_eq!(summary.samples, 2);
        assert_eq!(summary.download_mbps, Some(16.0));
        assert_eq!(summary.min_mbps, Some(8.0));
        assert_eq!(summary.max_ttfb_ms, Some(90.0));
        assert_eq!(summary.stall_count, 1);
        assert_eq!(summary.stall_ms, 2_500.0);
    }

    #[test]
    fn only_playback_paths_are_tracked() {
        assert_eq!(transfer_stream("/transcodes/abc123/seg_00001.ts").map(|value| value.0), Some("segment"));
        assert!(transfer_stream("/transcodes/abc123/stream.m3u8").is_none());
        assert_eq!(transfer_stream("/media/Movies/A.mkv").map(|value| value.0), Some("media"));
        assert!(transfer_stream("/media/Photos/a.jpg").is_none());
        assert!(transfer_stream("/api/library").is_none());
        let first = transfer_stream("/media/Movies/A.mkv").unwrap().1;
        assert!(!first.contains("Movies"));
    }

    #[test]
    fn limit_mode_converts_byte_cap_to_readrate() {
        let limit = ThrottleLimit { read_bytes_per_sec: 20_000_000 };
        // 40 GB over two hours is ~5.6 MB/s, so 20 MB/s is about 3.6x real time.
        let rate = limit.ffmpeg_readrate(40_000_000_000, 7_200.0).unwrap();
        assert!((rate - 3.6).abs() < 0.01, "{rate}");
        assert!(limit.ffmpeg_readrate(0, 10.0).is_none());
    }

    #[test]
    fn default_policy_pauses_during_playback() {
        let settings = ThrottleSettings::default();
        assert_eq!(settings.mode, ThrottleMode::Pause);
        assert!(settings.valid());
        let parsed: ThrottleSettings = serde_json::from_str(r#"{"mode":"limit"}"#).unwrap();
        assert_eq!(parsed.mode, ThrottleMode::Limit);
        assert_eq!(parsed.limit_read_mb_per_sec, 20);
    }
}
