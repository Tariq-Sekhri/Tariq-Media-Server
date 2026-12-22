//! Storage quotas, reservations and allocations.
use super::*;

pub(crate) async fn read_storage_ledger(path: &Path) -> StorageLedger {
    read_persisted_json(path).await.unwrap_or_default()
}

pub(crate) async fn write_storage_ledger(path: &Path, ledger: &StorageLedger) -> Result<(), StatusCode> {
    write_persisted_json(path, ledger).await
}

pub(crate) fn storage_usage(ledger: &StorageLedger, user_id: u64) -> (u64, u64) {
    let used = ledger
        .allocations
        .iter()
        .filter(|allocation| allocation.user_id == user_id)
        .fold(0_u64, |total, allocation| {
            total.saturating_add(allocation.bytes)
        });
    let reserved = ledger
        .reservations
        .iter()
        .filter(|reservation| reservation.user_id == user_id)
        .fold(0_u64, |total, reservation| {
            total.saturating_add(reservation.bytes)
        });
    (used, reserved)
}

pub(crate) fn storage_quota_response(user: &StoredUser, ledger: &StorageLedger) -> StorageQuotaResponse {
    let (used_bytes, reserved_bytes) = storage_usage(ledger, user.id);
    let available_bytes = storage_quota_limit(user)
        .map(|limit| limit.saturating_sub(used_bytes.saturating_add(reserved_bytes)));
    StorageQuotaResponse {
        storage_quota_bytes: storage_quota_limit(user),
        used_bytes,
        reserved_bytes,
        available_bytes,
        unlimited: storage_quota_limit(user).is_none(),
    }
}

pub(crate) fn reserve_storage(
    ledger: &mut StorageLedger,
    user: &StoredUser,
    reservation_id: &str,
    source: &str,
    bytes: u64,
) -> bool {
    reserve_storage_with_override(ledger, user, reservation_id, source, bytes, false)
}

// Only trusted server-side admin request decisions may opt out of quota checks.
// The allocation still belongs to the selected user and counts toward usage.
pub(crate) fn reserve_storage_with_override(
    ledger: &mut StorageLedger,
    user: &StoredUser,
    reservation_id: &str,
    source: &str,
    bytes: u64,
    quota_override: bool,
) -> bool {
    let (used, _) = storage_usage(ledger, user.id);
    let reserved = ledger.reservations.iter()
        .filter(|reservation| reservation.user_id == user.id && reservation.id != reservation_id)
        .fold(0_u64, |total, reservation| total.saturating_add(reservation.bytes));
    if !quota_override && storage_quota_limit(user)
        .is_some_and(|limit| used.saturating_add(reserved).saturating_add(bytes) > limit)
    {
        return false;
    }
    // Replace only after validation, so rejection preserves the previous hold.
    ledger.reservations.retain(|reservation| reservation.id != reservation_id);
    ledger.reservations.push(StorageReservation {
        id: reservation_id.to_owned(),
        user_id: user.id,
        source: source.to_owned(),
        bytes,
        created_at: unix_now(),
    });
    true
}

pub(crate) fn release_storage_reservation(ledger: &mut StorageLedger, reservation_id: &str) {
    ledger
        .reservations
        .retain(|reservation| reservation.id != reservation_id);
}

pub(crate) fn finalize_storage_reservation(
    ledger: &mut StorageLedger,
    reservation_id: &str,
    user_id: u64,
    source: &str,
    job_id: Option<&str>,
    files: &[(String, u64)],
) {
    release_storage_reservation(ledger, reservation_id);
    for (path, bytes) in files {
        ledger.allocations.push(StorageAllocation {
            id: uuid::Uuid::new_v4().to_string(),
            user_id,
            source: source.to_owned(),
            path: path.clone(),
            bytes: *bytes,
            created_at: unix_now(),
            trash_id: None,
            job_id: job_id.map(str::to_owned),
        });
    }
}

pub(crate) fn path_is_within(path: &str, parent: &str) -> bool {
    path == parent || path.starts_with(&format!("{parent}/"))
}

pub(crate) fn rewrite_storage_paths(ledger: &mut StorageLedger, source: &str, destination: &str) {
    for allocation in &mut ledger.allocations {
        if allocation.trash_id.is_some() || !path_is_within(&allocation.path, source) {
            continue;
        }
        allocation.path = if allocation.path == source {
            destination.to_owned()
        } else {
            format!("{destination}{}", &allocation.path[source.len()..])
        };
    }
}

pub(crate) fn mark_storage_trashed(ledger: &mut StorageLedger, original_path: &str, trash_id: &str) {
    for allocation in &mut ledger.allocations {
        if allocation.trash_id.is_none() && path_is_within(&allocation.path, original_path) {
            allocation.trash_id = Some(trash_id.to_owned());
        }
    }
}

pub(crate) fn restore_storage_from_trash(ledger: &mut StorageLedger, trash_id: &str) {
    for allocation in &mut ledger.allocations {
        if allocation.trash_id.as_deref() == Some(trash_id) {
            allocation.trash_id = None;
        }
    }
}

pub(crate) fn release_storage_from_trash(ledger: &mut StorageLedger, trash_id: &str) {
    ledger
        .allocations
        .retain(|allocation| allocation.trash_id.as_deref() != Some(trash_id));
}

pub(crate) async fn reconcile_storage_ledger(state: &AppState, ledger: &mut StorageLedger) {
    let trash_entries = read_trash(state).await;
    let trash_by_id = trash_entries
        .iter()
        .map(|entry| (entry.id.as_str(), entry))
        .collect::<BTreeMap<_, _>>();
    let mut retained = Vec::with_capacity(ledger.allocations.len());
    for mut allocation in ledger.allocations.drain(..) {
        let physical = if let Some(trash_id) = allocation.trash_id.as_deref() {
            let Some(entry) = trash_by_id.get(trash_id) else {
                continue;
            };
            let mut path = trash_storage_path(state, entry);
            if allocation.path != entry.original_path {
                let suffix = allocation
                    .path
                    .strip_prefix(&format!("{}/", entry.original_path))
                    .unwrap_or("");
                path = path.join(suffix);
            }
            path
        } else {
            state.library_root.join(&allocation.path)
        };
        let Ok(metadata) = tokio::fs::metadata(&physical).await else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        allocation.bytes = metadata.len();
        retained.push(allocation);
    }
    ledger.allocations = retained;
}

pub(crate) async fn storage_quota(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<StorageQuotaResponse>, StatusCode> {
    let user = authenticated_user(&state, &headers)
        .await
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let _guard = state.persistence_lock.lock().await;
    let mut ledger = read_storage_ledger(&state.storage_path).await;
    reconcile_storage_ledger(&state, &mut ledger).await;
    write_storage_ledger(&state.storage_path, &ledger).await?;
    Ok(Json(storage_quota_response(&user, &ledger)))
}

pub(crate) fn spawn_storage_maintenance(state: AppState) {
    supervise("storage-maintenance", move || {
        let state = state.clone();
        async move {
            let mut interval = tokio::time::interval(Duration::from_secs(60 * 60));
            loop {
                interval.tick().await;
                let _guard = state.persistence_lock.lock().await;
                let mut trash = read_trash(&state).await;
                let _ = purge_expired_trash(&state, &mut trash).await;
                let mut ledger = read_storage_ledger(&state.storage_path).await;
                reconcile_storage_ledger(&state, &mut ledger).await;
                let _ = write_storage_ledger(&state.storage_path, &ledger).await;
            }
        }
    });
}

pub(crate) async fn release_job_storage(state: &AppState, job_id: &str) {
    let _guard = state.persistence_lock.lock().await;
    let mut ledger = read_storage_ledger(&state.storage_path).await;
    release_storage_reservation(&mut ledger, job_id);
    ledger.allocations.retain(|allocation| allocation.job_id.as_deref() != Some(job_id));
    if let Err(status) = write_storage_ledger(&state.storage_path, &ledger).await {
        tracing::error!(job_id, %status, "Could not return storage for a failed download");
    }
}

pub(crate) async fn release_persisted_reservation(state: &AppState, reservation_id: &str) {
    let _guard = state.persistence_lock.lock().await;
    let mut ledger = read_storage_ledger(&state.storage_path).await;
    release_storage_reservation(&mut ledger, reservation_id);
    let _ = write_storage_ledger(&state.storage_path, &ledger).await;
}
