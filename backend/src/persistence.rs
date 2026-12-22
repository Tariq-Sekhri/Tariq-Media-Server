//! JSON files on disk are the source of truth for accounts, user state,
//! libraries and downloads. Every request needs some of them, so parsed copies
//! are kept in memory and reused until the file changes. Writes stay atomic and
//! drop the cached copy before they return.
use std::{
    any::{Any, TypeId},
    collections::HashMap,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, MutexGuard},
    time::{Duration, Instant, SystemTime},
};

use axum::http::StatusCode;
use serde::{Serialize, de::DeserializeOwned};

/// Changes whenever a file is replaced or edited, including by other programs.
type Stamp = (SystemTime, u64);

struct CachedValue {
    stamp: Stamp,
    checked_at: Instant,
    value: Arc<dyn Any + Send + Sync>,
}

#[derive(Default)]
struct CachedFile {
    /// Bumped by each write so a slow read cannot store what it replaced.
    generation: u64,
    values: HashMap<TypeId, CachedValue>,
}

static CACHE: LazyLock<Mutex<HashMap<PathBuf, CachedFile>>> = LazyLock::new(Default::default);

#[derive(Debug)]
pub(crate) enum ReadError {
    Corrupt(serde_json::Error),
    Io(std::io::Error),
}

fn cache() -> MutexGuard<'static, HashMap<PathBuf, CachedFile>> {
    CACHE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn stamp(metadata: &std::fs::Metadata) -> Option<Stamp> {
    Some((metadata.modified().ok()?, metadata.len()))
}

fn cached_with_stamp<T: Send + Sync + 'static>(path: &Path, stamp: Stamp) -> Option<Arc<T>> {
    let mut cache = cache();
    let entry = cache.get_mut(path)?.values.get_mut(&TypeId::of::<T>())?;
    if entry.stamp != stamp {
        return None;
    }
    entry.checked_at = Instant::now();
    entry.value.clone().downcast().ok()
}

/// A copy confirmed against the disk within `max_age`, without touching the disk.
pub(crate) fn recently_checked<T: Send + Sync + 'static>(path: &Path, max_age: Duration) -> Option<Arc<T>> {
    let cache = cache();
    let entry = cache.get(path)?.values.get(&TypeId::of::<T>())?;
    if entry.checked_at.elapsed() > max_age {
        return None;
    }
    entry.value.clone().downcast().ok()
}

fn last_known<T: Send + Sync + 'static>(path: &Path) -> Option<Arc<T>> {
    cache().get(path)?.values.get(&TypeId::of::<T>())?.value.clone().downcast().ok()
}

fn invalidate(path: &Path) {
    let mut cache = cache();
    let file = cache.entry(path.to_owned()).or_default();
    file.generation += 1;
    file.values.clear();
}

fn load<T: DeserializeOwned + Send + Sync + 'static>(path: &Path) -> Result<Option<Arc<T>>, ReadError> {
    match std::fs::metadata(path) {
        Ok(metadata) => {
            if let Some(value) = stamp(&metadata).and_then(|stamp| cached_with_stamp(path, stamp)) {
                return Ok(Some(value));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        // The open below retries and reports this properly.
        Err(_) => {}
    }
    let generation = cache().entry(path.to_owned()).or_default().generation;
    let (bytes, stamp) = match read_with_retry(path) {
        Ok(found) => found,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(ReadError::Io(error)),
    };
    let value = Arc::new(serde_json::from_slice::<T>(&bytes).map_err(ReadError::Corrupt)?);
    if let Some(stamp) = stamp {
        let mut cache = cache();
        let file = cache.entry(path.to_owned()).or_default();
        if file.generation == generation {
            file.values.insert(
                TypeId::of::<T>(),
                CachedValue { stamp, checked_at: Instant::now(), value: value.clone() },
            );
        }
    }
    Ok(Some(value))
}

/// Windows briefly denies opens while a file is being replaced.
fn read_with_retry(path: &Path) -> std::io::Result<(Vec<u8>, Option<Stamp>)> {
    let mut attempt = 0;
    loop {
        let result = (|| {
            let mut file = std::fs::File::open(path)?;
            let stamp = stamp(&file.metadata()?);
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)?;
            Ok((bytes, stamp))
        })();
        match result {
            Err(error) if attempt < 4 && std::io::Error::kind(&error) == std::io::ErrorKind::PermissionDenied => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(10 * attempt));
            }
            other => return other,
        }
    }
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, ReadError> + Send + 'static) -> Result<T, ReadError> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|error| Err(ReadError::Io(std::io::Error::other(error))))
}

/// The parsed file, shared with every other reader. `None` means it does not exist.
pub(crate) async fn read_shared<T: DeserializeOwned + Send + Sync + 'static>(
    path: &Path,
) -> Result<Option<Arc<T>>, ReadError> {
    let path = path.to_owned();
    blocking(move || load(&path)).await
}

/// As `read_shared`, but a file that cannot be used is logged. A temporary read
/// failure returns the last good copy: an empty default here would look like
/// every account or favorite had been deleted.
pub(crate) async fn read_shared_or_last<T: DeserializeOwned + Send + Sync + 'static>(path: &Path) -> Option<Arc<T>> {
    match read_shared(path).await {
        Ok(value) => value,
        Err(ReadError::Corrupt(error)) => {
            tracing::error!(%error, path = %path.display(), "Persisted JSON is corrupt; refusing subsequent overwrites");
            None
        }
        Err(ReadError::Io(error)) => {
            tracing::error!(%error, path = %path.display(), "Could not read persisted JSON");
            last_known(path)
        }
    }
}

/// An owned copy to edit and write back. Missing files are normal on first run.
pub(crate) async fn read_persisted_json<T: DeserializeOwned + Clone + Send + Sync + 'static>(path: &Path) -> Option<T> {
    read_shared_or_last::<T>(path).await.map(Arc::unwrap_or_clone)
}

/// For per-video cache files, which are too numerous to keep in memory.
pub(crate) async fn read_uncached_json<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let bytes = tokio::fs::read(path).await.ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub(crate) async fn write_persisted_json<T: Serialize + DeserializeOwned + Send + Sync + 'static>(
    path: &Path,
    value: &T,
) -> Result<(), StatusCode> {
    let write_started = Instant::now();
    let result = write_inner(path, value).await;
    let elapsed_ms = write_started.elapsed().as_millis();
    if elapsed_ms >= 1000 {
        tracing::warn!(path = %path.display(), elapsed_ms, "Slow persisted JSON write");
    }
    result
}

async fn write_inner<T: Serialize + DeserializeOwned + Send + Sync + 'static>(
    path: &Path,
    value: &T,
) -> Result<(), StatusCode> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        // Never replace damaged state with defaults returned by readers. The
        // read before this write normally validated the file already.
        load::<T>(&path).map_err(|error| {
            tracing::error!(?error, path = %path.display(), "Refusing to overwrite unreadable persisted JSON");
        })?;
        // Background workers save after every pass. Syncing an identical file can
        // take seconds on a busy disk, so only real changes are written.
        if std::fs::read(&path).is_ok_and(|current| current == bytes) {
            return Ok(());
        }
        replace_file(&path, &bytes).map_err(|error| {
            tracing::error!(%error, path = %path.display(), "Could not atomically persist JSON");
        })
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .map_err(|()| StatusCode::INTERNAL_SERVER_ERROR)
}

fn replace_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        replace_private_file(&temporary, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

/// Atomically replaces `destination` and drops its cached copy. A reader holding
/// the destination open makes Windows refuse the replacement for a moment.
pub(crate) fn replace_private_file(temporary: &Path, destination: &Path) -> std::io::Result<()> {
    let mut attempt = 0;
    loop {
        match replace_existing(temporary, destination) {
            Err(error) if attempt < 5 && error.kind() == std::io::ErrorKind::PermissionDenied => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(10 * attempt));
            }
            result => {
                invalidate(destination);
                return result;
            }
        }
    }
}

#[cfg(windows)]
fn replace_existing(temporary: &Path, destination: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    if !destination.exists() {
        return std::fs::rename(temporary, destination);
    }
    let from = temporary
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let to = destination
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let result = unsafe {
        MoveFileExW(
            from.as_ptr(),
            to.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if result == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_existing(temporary: &Path, destination: &Path) -> std::io::Result<()> {
    std::fs::rename(temporary, destination)
}
