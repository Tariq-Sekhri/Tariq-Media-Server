use std::{
    collections::HashMap,
    fs,
    io,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock, atomic::{AtomicBool, Ordering}},
    time::{Duration, Instant, SystemTime},
};

use super::AppState;

const DEFAULT_BUDGET: u64 = 96 * 1024 * 1024 * 1024;
const GRACE: Duration = Duration::from_hours(2);
const INTERVAL: Duration = Duration::from_mins(30);
const RETIRED_PREFIX: &str = ".retired-hls-";
static ACCESSES: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
static ENABLED: AtomicBool = AtomicBool::new(false);

fn accesses() -> &'static Mutex<HashMap<String, Instant>> {
    ACCESSES.get_or_init(Default::default)
}

fn is_key(key: &str) -> bool {
    key.len() == 16 && key.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(super) fn note_access(key: &str) {
    if ENABLED.load(Ordering::Relaxed) && is_key(key) {
        accesses().lock().unwrap().insert(key.to_owned(), Instant::now());
    }
}

fn regular_file(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    metadata.is_file()
}

fn regular_dir(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    metadata.is_dir() && !metadata.file_type().is_symlink()
}

struct Entry {
    key: String,
    path: PathBuf,
    bytes: u64,
    modified: SystemTime,
}

// HLS outputs are flat. Never walk into subdirectories or linked entries.
fn inspect(path: &Path) -> Option<(u64, SystemTime)> {
    let directory = fs::symlink_metadata(path).ok()?;
    if !regular_dir(&directory) {
        return None;
    }
    let mut bytes: u64 = 0;
    let mut modified = directory.modified().ok()?;
    for entry in fs::read_dir(path).ok()? {
        let meta = fs::symlink_metadata(entry.ok()?.path()).ok()?;
        if !regular_file(&meta) {
            return None;
        }
        bytes = bytes.saturating_add(meta.len());
        modified = modified.max(meta.modified().ok()?);
    }
    Some((bytes, modified))
}

fn remove_retired(path: &Path) -> io::Result<()> {
    if inspect(path).is_none() {
        return Err(io::Error::other("Retired HLS directory contains unexpected entries"));
    }
    for entry in fs::read_dir(path)? {
        fs::remove_file(entry?.path())?;
    }
    fs::remove_dir(path)
}

fn inventory(root: &Path) -> io::Result<(u64, Vec<Entry>)> {
    let mut total: u64 = 0;
    let mut entries = Vec::new();
    for item in fs::read_dir(root)? {
        let item = item?;
        let key = item.file_name().to_string_lossy().into_owned();
        let path = item.path();
        if let Some(retired) = key.strip_prefix(RETIRED_PREFIX) {
            if uuid::Uuid::parse_str(retired).is_ok() {
                if let Err(error) = remove_retired(&path) {
                    tracing::warn!(%error, "Could not remove retired HLS cache entry");
                }
            }
        } else if is_key(&key) {
            if let Some((bytes, modified)) = inspect(&path) {
                total = total.saturating_add(bytes);
                entries.push(Entry { key, path, bytes, modified });
            }
        }
    }
    Ok((total, entries))
}

async fn sweep(state: &AppState, budget: u64) -> io::Result<()> {
    accesses().lock().unwrap().retain(|_, used| used.elapsed() < GRACE);
    let root = state.transcodes_dir.clone();
    let (root, (mut bytes, mut entries)) = tokio::task::spawn_blocking(move || {
        let root = root.canonicalize()?;
        let entries = inventory(&root)?;
        Ok::<_, io::Error>((root, entries))
    }).await.map_err(io::Error::other)??;
    if bytes <= budget {
        return Ok(());
    }
    let before = bytes;
    let mut removed = 0;
    let cutoff = SystemTime::now() - GRACE;
    entries.sort_unstable_by_key(|entry| entry.modified);
    for entry in entries.into_iter().take_while(|entry| entry.modified < cutoff) {
        if bytes <= budget - budget / 10 {
            break;
        }
        let retired = {
            // Playback creation and cache retirement share the same lock. Only
            // the atomic rename runs while holding it, not segment deletion.
            let _guard = state.transcode_start_lock.lock().await;
            if state.active_transcodes.lock().await.contains_key(&entry.key) {
                continue;
            }
            let recent = accesses().lock().unwrap();
            if recent.contains_key(&entry.key) {
                continue;
            }
            let retired = root.join(format!("{RETIRED_PREFIX}{}", uuid::Uuid::new_v4()));
            if let Err(error) = fs::rename(&entry.path, &retired) {
                tracing::debug!(%error, "Could not retire HLS cache entry");
                continue;
            }
            retired
        };
        match tokio::task::spawn_blocking(move || remove_retired(&retired)).await.map_err(io::Error::other)? {
            Ok(()) => { bytes = bytes.saturating_sub(entry.bytes); removed += 1; }
            Err(error) => tracing::warn!(%error, "Could not remove retired HLS cache entry"),
        }
    }
    tracing::info!(before_bytes = before, after_bytes = bytes, budget_bytes = budget, removed, "HLS cache retention pass");
    Ok(())
}

pub(super) fn start(state: AppState) {
    let budget = std::env::var("TMS_TRANSCODE_CACHE_MAX_BYTES").ok()
        .and_then(|value| value.parse().ok()).unwrap_or(DEFAULT_BUDGET);
    if budget == 0 {
        return;
    }
    ENABLED.store(true, Ordering::Relaxed);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_mins(2)).await;
        loop {
            if let Err(error) = sweep(&state, budget).await {
                tracing::warn!(%error, "HLS cache retention failed");
            }
            tokio::time::sleep(INTERVAL).await;
        }
    });
}
