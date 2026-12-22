//! Request, response and stored record types shared across the server.
use super::*;

#[derive(Clone, Serialize)]
pub(crate) struct LibraryEntry {
    pub(crate) path: String,
    pub(crate) device_path: Option<String>,
    pub(crate) name: String,
    pub(crate) kind: &'static str,
    pub(crate) preview_path: Option<String>,
    pub(crate) preview_kind: Option<&'static str>,
    pub(crate) item_count: Option<u64>,
    /// Server-owned Movies & TV classification.  Both clients consume this
    /// instead of re-scanning the library independently.
    pub(crate) catalog_kind: Option<&'static str>,
    pub(crate) catalog_title_path: Option<String>,
    pub(crate) size: u64,
    pub(crate) created_at: u64,
    pub(crate) duration: Option<f64>,
    pub(crate) thumbnail_aspect_ratio: Option<f64>,
    #[serde(skip)]
    pub(crate) modified_at: u64,
}

#[derive(Default, Deserialize)]
pub(crate) struct LibraryQuery {
    pub(crate) sort: Option<String>,
    pub(crate) direction: Option<String>,
    pub(crate) folder: Option<String>,
    pub(crate) under: Option<String>,
    pub(crate) offset: Option<usize>,
    pub(crate) limit: Option<usize>,
    // Playback queues need the inventory, not per-file thumbnail reads or probes.
    pub(crate) metadata: Option<bool>,
}

#[derive(Clone, Copy)]
pub(crate) struct ZeroProgressObservation {
    pub(crate) first_seen: Instant,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct LibraryMember {
    pub(crate) name: String,
    #[serde(default = "default_true")]
    pub(crate) can_view: bool,
    #[serde(default)]
    pub(crate) can_delete: bool,
    #[serde(default)]
    pub(crate) can_move: bool,
    #[serde(default)]
    pub(crate) can_create_folders: bool,
    #[serde(default)]
    pub(crate) can_upload: bool,
    #[serde(default)]
    pub(crate) can_download: bool,
    #[serde(default)]
    pub(crate) can_rename: bool,
}

pub(crate) fn default_true() -> bool {
    true
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct LibraryConfig {
    pub(crate) content_type: String,
    #[serde(default)]
    pub(crate) members: Vec<LibraryMember>,
    #[serde(default)]
    pub(crate) title_folders: BTreeSet<String>,
    #[serde(default)]
    pub(crate) trickplay_enabled: bool,
    #[serde(default)]
    pub(crate) folder_structure_static: bool,
    /// Absolute source for a folder mounted into the main TMS root. This is
    /// persisted, but stripped from the public libraries response; only the
    /// admin-only locations endpoint exposes server filesystem paths.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) source_path: Option<String>,
    /// External folders mounted below this library. These are persisted so a
    /// server restart can restore their managed junctions just like a whole
    /// external library.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) folder_mounts: Vec<LibraryFolderMount>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct LibraryFolderMount {
    /// Relative path below the library where the junction lives.
    pub(crate) path: String,
    /// Absolute source path outside the main TMS root.
    pub(crate) source_path: String,
}

#[derive(Deserialize)]
pub(crate) struct LibraryUpdate {
    pub(crate) path: String,
    pub(crate) content_type: String,
    pub(crate) members: Vec<LibraryMember>,
    #[serde(default)]
    pub(crate) trickplay_enabled: bool,
    #[serde(default)]
    pub(crate) folder_structure_static: bool,
}

#[derive(Deserialize)]
pub(crate) struct TitleFolderUpdate {
    pub(crate) path: String,
    pub(crate) title_folder: bool,
}

#[derive(Deserialize)]
pub(crate) struct CreateFolderRequest {
    pub(crate) parent_path: String,
    pub(crate) name: String,
}

#[derive(Deserialize)]
pub(crate) struct CreateLibraryRequest {
    pub(crate) name: String,
    pub(crate) content_type: String,
}

#[derive(Deserialize)]
pub(crate) struct CreateLibraryLocationRequest {
    pub(crate) name: String,
    pub(crate) path: String,
    #[serde(default)]
    pub(crate) content_type: String,
    #[serde(default)]
    pub(crate) destination_library: Option<String>,
    #[serde(default)]
    pub(crate) destination_folder: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct RemoveLibraryFolderMountRequest {
    pub(crate) library: String,
    pub(crate) folder_path: String,
}

#[derive(Default, Deserialize)]
pub(crate) struct BrowseLibraryLocationsQuery {
    pub(crate) path: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct LibraryLocationEntry {
    pub(crate) name: String,
    pub(crate) path: String,
    pub(crate) external: bool,
    pub(crate) available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) parent_library: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) folder_path: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct LibraryLocationsResponse {
    pub(crate) main_root: String,
    pub(crate) main_root_available: bool,
    pub(crate) locations: Vec<LibraryLocationEntry>,
}

#[derive(Serialize)]
pub(crate) struct FolderBrowserEntry {
    pub(crate) name: String,
    pub(crate) path: String,
}

#[derive(Serialize)]
pub(crate) struct FolderBrowserResponse {
    pub(crate) current_path: Option<String>,
    pub(crate) parent_path: Option<String>,
    pub(crate) folders: Vec<FolderBrowserEntry>,
}

#[derive(Serialize)]
pub(crate) struct PickFolderResponse {
    pub(crate) path: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct DeleteMediaRequest {
    pub(crate) path: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct DeleteRequest {
    pub(crate) id: String,
    pub(crate) path: String,
    pub(crate) requested_by: u64,
    pub(crate) requested_by_name: String,
    pub(crate) requested_at: u64,
}

#[derive(Deserialize)]
pub(crate) struct ResolveDeleteRequest {
    pub(crate) action: String,
}

#[derive(Deserialize)]
pub(crate) struct MoveMediaRequest {
    pub(crate) source_path: String,
    pub(crate) destination_path: String,
    #[serde(default)]
    pub(crate) conflict_strategy: Option<ConflictStrategy>,
}

#[derive(Deserialize)]
pub(crate) struct BatchMoveMediaRequest {
    pub(crate) source_paths: Vec<String>,
    pub(crate) destination_path: String,
    #[serde(default)]
    pub(crate) conflict_strategy: Option<ConflictStrategy>,
}

#[derive(Serialize)]
pub(crate) struct BatchMoveMediaResponse {
    pub(crate) moved_count: usize,
}

#[derive(Serialize)]
pub(crate) struct MediaMutationResponse {
    pub(crate) path: String,
    pub(crate) name: String,
}

#[derive(Deserialize)]
pub(crate) struct RenameMediaRequest {
    pub(crate) source_path: String,
    pub(crate) new_name: String,
    #[serde(default)]
    pub(crate) conflict_strategy: Option<ConflictStrategy>,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ConflictStrategy {
    AutoRename,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct TrashEntry {
    pub(crate) id: String,
    pub(crate) original_path: String,
    pub(crate) stored_name: String,
    pub(crate) name: String,
    pub(crate) kind: String,
    pub(crate) size: u64,
    pub(crate) deleted_at: u64,
    pub(crate) deleted_by: u64,
    #[serde(default)]
    pub(crate) library_config: Option<LibraryConfig>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct StoredUser {
    pub(crate) id: u64,
    pub(crate) name: String,
    pub(crate) password_hash: Option<String>,
    pub(crate) created_at: u64,
    #[serde(default)]
    pub(crate) is_admin: bool,
    #[serde(default)]
    pub(crate) admin_permissions: AdminPermissions,
    #[serde(default)]
    pub(crate) password_version: u64,
    #[serde(default)]
    pub(crate) avatar: Option<String>,
    #[serde(default = "default_storage_quota")]
    pub(crate) storage_quota_bytes: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct AdminPermissions {
    #[serde(default)]
    pub(crate) access_admin_panel: bool,
    #[serde(default)]
    pub(crate) view_users: bool,
    #[serde(default)]
    pub(crate) create_users: bool,
    #[serde(default)]
    pub(crate) edit_users: bool,
    #[serde(default)]
    pub(crate) delete_users: bool,
    #[serde(default)]
    pub(crate) view_logs: bool,
    #[serde(default)]
    pub(crate) view_processes: bool,
    #[serde(default)]
    pub(crate) manage_libraries: bool,
    #[serde(default)]
    pub(crate) manage_downloads: bool,
    #[serde(default)]
    pub(crate) logout_other_users: bool,
    #[serde(default)]
    pub(crate) logout_admins: bool,
}

impl AdminPermissions {
    pub(crate) fn full() -> Self {
        Self {
            access_admin_panel: true,
            view_users: true,
            create_users: true,
            edit_users: true,
            delete_users: true,
            view_logs: true,
            view_processes: true,
            manage_libraries: true,
            manage_downloads: true,
            logout_other_users: true,
            logout_admins: true,
        }
    }
}

pub(crate) fn effective_admin_permissions(user: &StoredUser) -> AdminPermissions {
    if user.is_admin {
        AdminPermissions::full()
    } else {
        user.admin_permissions
    }
}

pub(crate) fn has_admin_capability(
    user: &StoredUser,
    capability: impl FnOnce(AdminPermissions) -> bool,
) -> bool {
    let permissions = effective_admin_permissions(user);
    permissions.access_admin_panel && capability(permissions)
}

#[derive(Serialize)]
pub(crate) struct AdminUser {
    pub(crate) id: u64,
    pub(crate) name: String,
    pub(crate) password_set: bool,
    pub(crate) created_at: u64,
    pub(crate) last_active_at: Option<u64>,
    pub(crate) is_admin: bool,
    pub(crate) admin_permissions: AdminPermissions,
    pub(crate) storage_quota_bytes: Option<u64>,
    pub(crate) used_bytes: u64,
    pub(crate) reserved_bytes: u64,
    pub(crate) available_bytes: Option<u64>,
}

impl AdminUser {
    pub(crate) fn from_user(user: &StoredUser, ledger: &StorageLedger, last_active_at: Option<u64>) -> Self {
        let (used_bytes, reserved_bytes) = storage_usage(ledger, user.id);
        Self {
            id: user.id,
            name: user.name.clone(),
            password_set: user.password_hash.is_some(),
            created_at: user.created_at,
            last_active_at,
            is_admin: user.is_admin,
            admin_permissions: effective_admin_permissions(user),
            storage_quota_bytes: storage_quota_limit(user),
            used_bytes,
            reserved_bytes,
            available_bytes: storage_quota_limit(user)
                .map(|limit| limit.saturating_sub(used_bytes.saturating_add(reserved_bytes))),
        }
    }
}

pub(crate) const DEFAULT_STORAGE_QUOTA_BYTES: u64 = 100 * 1024 * 1024 * 1024;

pub(crate) fn default_storage_quota() -> Option<u64> {
    Some(DEFAULT_STORAGE_QUOTA_BYTES)
}

// Administrators own the server and are never subject to account storage limits.
// Keep this centralized so legacy admin records that still contain a quota are
// treated as unlimited everywhere, including active download reservations.
pub(crate) fn storage_quota_limit(user: &StoredUser) -> Option<u64> {
    if user.is_admin {
        None
    } else {
        user.storage_quota_bytes
    }
}

#[derive(Deserialize)]
pub(crate) struct CreateUserRequest {
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) password: String,
    #[serde(default)]
    pub(crate) is_admin: bool,
    #[serde(default)]
    pub(crate) admin_permissions: AdminPermissions,
    #[serde(default = "default_storage_quota")]
    pub(crate) storage_quota_bytes: Option<u64>,
}

#[derive(Deserialize)]
pub(crate) struct UpdateUserRequest {
    pub(crate) password: Option<String>,
    pub(crate) is_admin: Option<bool>,
    pub(crate) admin_permissions: Option<AdminPermissions>,
    #[serde(default, deserialize_with = "deserialize_present_nullable_quota")]
    pub(crate) storage_quota_bytes: Option<Option<u64>>,
}

pub(crate) fn deserialize_present_nullable_quota<'de, D>(
    deserializer: D,
) -> Result<Option<Option<u64>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<u64>::deserialize(deserializer).map(Some)
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct StoredSession {
    /// Revocable, per-device credential that remains valid until logout or revocation.
    pub(crate) token: String,
    #[serde(default)]
    pub(crate) access_token: String,
    #[serde(default)]
    pub(crate) expires_at: u64,
    pub(crate) user_id: u64,
    pub(crate) password_version: u64,
    pub(crate) created_at: u64,
    #[serde(default)]
    pub(crate) last_active_at: u64,
    #[serde(default)]
    pub(crate) device_id: String,
    #[serde(default)]
    pub(crate) device_name: String,
    #[serde(default)]
    pub(crate) user_agent: String,
    #[serde(default)]
    pub(crate) ip_address: String,
}

#[derive(Serialize)]
pub(crate) struct SessionDevice {
    pub(crate) token: String,
    pub(crate) created_at: u64,
    pub(crate) device: String,
    pub(crate) user_agent: String,
    pub(crate) ip_address: String,
    pub(crate) current: bool,
    pub(crate) expires_at: u64,
}

#[derive(Deserialize)]
pub(crate) struct FolderDownloadQuery {
    pub(crate) path: String,
}

#[derive(Serialize)]
pub(crate) struct FolderDownloadResponse {
    pub(crate) url: String,
    pub(crate) filename: String,
    pub(crate) item_count: usize,
}

impl SessionDevice {
    pub(crate) fn from_session(session: &StoredSession, current_access_token: Option<&str>) -> Self {
        Self {
            token: session_public_id(session),
            created_at: session.created_at,
            device: if session.device_name.is_empty() {
                device_name(&session.user_agent)
            } else {
                session.device_name.clone()
            },
            user_agent: session.user_agent.clone(),
            ip_address: session.ip_address.clone(),
            current: current_access_token
                .is_some_and(|token| session_accepts_access_token(session, token)),
            expires_at: effective_session_expiry(session),
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct LoginRequest {
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) password: String,
    #[serde(default)]
    pub(crate) device_id: String,
    #[serde(default)]
    pub(crate) device_name: String,
}

#[derive(Deserialize)]
pub(crate) struct RefreshSessionRequest {
    pub(crate) refresh_token: String,
    #[serde(default)]
    pub(crate) device_id: String,
}

#[derive(Serialize)]
pub(crate) struct AuthSessionResponse {
    pub(crate) token: String,
    pub(crate) refresh_token: String,
    pub(crate) expires_at: u64,
    pub(crate) user: SessionUser,
}

#[derive(Serialize)]
pub(crate) struct SetupStatus {
    pub(crate) required: bool,
}

#[derive(Deserialize)]
pub(crate) struct SetupAdminRequest {
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) password: String,
    #[serde(default)]
    pub(crate) device_id: String,
    #[serde(default)]
    pub(crate) device_name: String,
}

#[derive(Serialize)]
pub(crate) struct SessionUser {
    pub(crate) id: u64,
    pub(crate) name: String,
    pub(crate) is_admin: bool,
    pub(crate) admin_permissions: AdminPermissions,
    pub(crate) password_set: bool,
}

#[derive(Serialize)]
pub(crate) struct ProfileResponse {
    pub(crate) avatar: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct ProfilePasswordRequest {
    pub(crate) current_password: String,
    pub(crate) new_password: String,
}

#[derive(Deserialize)]
pub(crate) struct FavoriteUpdate {
    pub(crate) path: String,
    pub(crate) favorite: bool,
}

#[derive(Clone, Deserialize, Serialize, Default)]
pub(crate) struct PlaybackState {
    pub(crate) position: f64,
    pub(crate) duration: f64,
    pub(crate) updated: u64,
    #[serde(default)]
    pub(crate) completed: bool,
}

/// Forward playback buffer in GB. 0 asks the player for the largest buffer
/// the browser allows; explicit sizes cap it below that.
pub(crate) fn default_playback_buffer_gb() -> u16 {
    0
}

pub(crate) fn valid_playback_buffer_gb(value: u16) -> bool {
    matches!(value, 0 | 1 | 2 | 5 | 10)
}

pub(crate) fn default_auto_next_enabled() -> bool {
    true
}

pub(crate) fn default_image_seconds() -> u32 {
    5
}

pub(crate) fn default_caption_font_size() -> u16 {
    100
}

pub(crate) fn default_caption_text_color() -> String {
    "#ffffff".to_owned()
}

pub(crate) fn default_caption_background_color() -> String {
    "#000000".to_owned()
}

pub(crate) fn default_caption_background_opacity() -> f32 {
    0.0
}

pub(crate) fn default_caption_font_family() -> String {
    "system".to_owned()
}

pub(crate) fn default_caption_text_edge() -> String {
    "outline".to_owned()
}

pub(crate) fn default_caption_position_x() -> f32 {
    48.46434
}

pub(crate) fn default_caption_position_y() -> f32 {
    94.269875
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct CaptionPreferences {
    #[serde(default = "default_caption_font_size")]
    pub(crate) font_size: u16,
    #[serde(default = "default_caption_text_color")]
    pub(crate) text_color: String,
    #[serde(default = "default_caption_background_color")]
    pub(crate) background_color: String,
    #[serde(default = "default_caption_background_opacity")]
    pub(crate) background_opacity: f32,
    #[serde(default = "default_caption_font_family")]
    pub(crate) font_family: String,
    #[serde(default = "default_caption_text_edge")]
    pub(crate) text_edge: String,
    #[serde(default = "default_caption_position_x")]
    pub(crate) position_x: f32,
    #[serde(default = "default_caption_position_y")]
    pub(crate) position_y: f32,
}

impl Default for CaptionPreferences {
    fn default() -> Self {
        Self {
            font_size: default_caption_font_size(),
            text_color: default_caption_text_color(),
            background_color: default_caption_background_color(),
            background_opacity: default_caption_background_opacity(),
            font_family: default_caption_font_family(),
            text_edge: default_caption_text_edge(),
            position_x: default_caption_position_x(),
            position_y: default_caption_position_y(),
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct PlaybackPreferences {
    #[serde(default)]
    pub(crate) auto_skip_enabled: bool,
    #[serde(default)]
    pub(crate) auto_skip_by_show: BTreeMap<String, bool>,
    #[serde(default = "default_auto_next_enabled")]
    pub(crate) auto_next_enabled: bool,
    #[serde(default)]
    pub(crate) captions_enabled: bool,
    #[serde(default)]
    pub(crate) intro_seconds: u32,
    #[serde(default)]
    pub(crate) ending_seconds: u32,
    #[serde(default = "default_playback_buffer_gb")]
    pub(crate) buffer_gb: u16,
    #[serde(default = "default_image_seconds")]
    pub(crate) image_seconds: u32,
    #[serde(default)]
    pub(crate) load_all_items: bool,
    #[serde(default)]
    pub(crate) caption_preferences: CaptionPreferences,
}

impl Default for PlaybackPreferences {
    fn default() -> Self {
        Self {
            auto_skip_enabled: false,
            auto_skip_by_show: BTreeMap::new(),
            auto_next_enabled: default_auto_next_enabled(),
            captions_enabled: false,
            intro_seconds: 0,
            ending_seconds: 0,
            buffer_gb: default_playback_buffer_gb(),
            image_seconds: default_image_seconds(),
            load_all_items: false,
            caption_preferences: CaptionPreferences::default(),
        }
    }
}

#[derive(Clone, Deserialize, Serialize, Default)]
pub(crate) struct UserState {
    #[serde(default)]
    pub(crate) favorites: BTreeSet<String>,
    #[serde(default)]
    pub(crate) playback: BTreeMap<String, PlaybackState>,
    #[serde(default)]
    pub(crate) last_accessed: BTreeMap<String, u64>,
    #[serde(default)]
    pub(crate) tags: BTreeMap<String, BTreeSet<String>>,
    #[serde(default)]
    pub(crate) tag_catalog: BTreeMap<String, TagDefinition>,
    #[serde(default)]
    pub(crate) playlists: BTreeMap<String, Playlist>,
    #[serde(default)]
    pub(crate) playback_preferences: PlaybackPreferences,
    #[serde(default)]
    pub(crate) caption_selections: BTreeMap<String, CaptionSelection>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct CaptionSelection {
    pub(crate) source: String,
    #[serde(default)]
    pub(crate) track_label: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, Default)]
pub(crate) struct UserStates {
    #[serde(default)]
    pub(crate) users: BTreeMap<u64, UserState>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct StorageAllocation {
    pub(crate) id: String,
    pub(crate) user_id: u64,
    pub(crate) source: String,
    pub(crate) path: String,
    pub(crate) bytes: u64,
    pub(crate) created_at: u64,
    #[serde(default)]
    pub(crate) trash_id: Option<String>,
    #[serde(default)]
    pub(crate) job_id: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct StorageReservation {
    pub(crate) id: String,
    pub(crate) user_id: u64,
    pub(crate) source: String,
    pub(crate) bytes: u64,
    pub(crate) created_at: u64,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub(crate) struct StorageLedger {
    #[serde(default)]
    pub(crate) allocations: Vec<StorageAllocation>,
    #[serde(default)]
    pub(crate) reservations: Vec<StorageReservation>,
}

#[derive(Serialize)]
pub(crate) struct StorageQuotaResponse {
    pub(crate) storage_quota_bytes: Option<u64>,
    pub(crate) used_bytes: u64,
    pub(crate) reserved_bytes: u64,
    pub(crate) available_bytes: Option<u64>,
    pub(crate) unlimited: bool,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Playlist {
    pub(crate) id: String,
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) paths: BTreeSet<String>,
    pub(crate) created_at: u64,
    #[serde(default)]
    pub(crate) updated_at: u64,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct TagDefinition {
    pub(crate) name: String,
    pub(crate) created_at: u64,
    #[serde(default)]
    pub(crate) updated_at: u64,
}

#[derive(Deserialize)]
pub(crate) struct CreatePlaylistRequest {
    pub(crate) name: String,
}

#[derive(Deserialize)]
pub(crate) struct CreateTagRequest {
    pub(crate) name: String,
}

#[derive(Deserialize)]
pub(crate) struct UpdatePlaylistRequest {
    pub(crate) name: String,
}

#[derive(Deserialize)]
pub(crate) struct OrganizeItemRequest {
    pub(crate) path: String,
    #[serde(default)]
    pub(crate) tags: Vec<String>,
    #[serde(default)]
    pub(crate) playlist_ids: BTreeSet<String>,
}

#[derive(Deserialize)]
pub(crate) struct MagnetDownloadRequest {
    pub(crate) magnet: String,
    pub(crate) destination_path: String,
}

#[derive(Deserialize)]
pub(crate) struct MagnetPrepareRequest {
    pub(crate) destination_path: String,
}

#[derive(Deserialize)]
pub(crate) struct MagnetControlRequest {
    pub(crate) hash: String,
    pub(crate) action: String,
}

#[derive(Default, Deserialize)]
pub(crate) struct MagnetStatusQuery {
    #[serde(default)]
    pub(crate) check_route: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct AutomaticFolderCoverRequest {
    pub(crate) folder_path: String,
    #[serde(default)]
    pub(crate) refresh: bool,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub(crate) struct YtDlpToolStatus {
    pub(crate) ready: bool,
    pub(crate) checking: bool,
    pub(crate) version: Option<String>,
    pub(crate) error: Option<String>,
    pub(crate) updated_at: Option<u64>,
}

#[derive(Deserialize)]
pub(crate) struct YtDlpInspectRequest {
    pub(crate) url: String,
    pub(crate) destination_path: String,
    pub(crate) mode: String,
}

#[derive(Serialize, Clone)]
pub(crate) struct YtDlpPreviewItem {
    pub(crate) title: String,
    pub(crate) duration_seconds: Option<u64>,
}

#[derive(Serialize)]
pub(crate) struct YtDlpInspection {
    pub(crate) title: String,
    pub(crate) extractor: String,
    pub(crate) item_count: Option<u64>,
    pub(crate) estimated_bytes: Option<u64>,
    pub(crate) estimated_bytes_is_approx: bool,
    pub(crate) preview_items: Vec<YtDlpPreviewItem>,
    pub(crate) mode: String,
    pub(crate) destination_path: String,
    pub(crate) quota: StorageQuotaResponse,
}

#[derive(Deserialize)]
pub(crate) struct YtDlpQueueRequest {
    pub(crate) url: String,
    pub(crate) destination_path: String,
    pub(crate) mode: String,
    #[serde(default)]
    pub(crate) tags: Vec<String>,
    #[serde(default)]
    pub(crate) favorite: bool,
    pub(crate) playlist_id: Option<String>,
    pub(crate) new_playlist_name: Option<String>,
    pub(crate) folder_path: Option<String>,
    pub(crate) new_folder_name: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct YtDlpControlRequest {
    pub(crate) action: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct YtDlpJob {
    pub(crate) id: String,
    pub(crate) user_id: u64,
    pub(crate) user_name: String,
    pub(crate) url: String,
    pub(crate) destination_path: String,
    pub(crate) mode: String,
    pub(crate) title: String,
    pub(crate) extractor: String,
    pub(crate) item_count: Option<u64>,
    pub(crate) estimated_bytes: Option<u64>,
    pub(crate) reserved_bytes: u64,
    pub(crate) downloaded_bytes: u64,
    pub(crate) progress: f64,
    pub(crate) speed: Option<String>,
    pub(crate) eta: Option<String>,
    pub(crate) current_item: Option<String>,
    pub(crate) status: String,
    pub(crate) error: Option<String>,
    pub(crate) created_at: u64,
    pub(crate) updated_at: u64,
    #[serde(default)]
    pub(crate) process_pid: Option<u32>,
    #[serde(default)]
    pub(crate) cancel_requested: bool,
    #[serde(default)]
    pub(crate) tags: Vec<String>,
    #[serde(default)]
    pub(crate) favorite: bool,
    #[serde(default)]
    pub(crate) playlist_id: Option<String>,
    #[serde(default)]
    pub(crate) new_playlist_name: Option<String>,
    #[serde(default)]
    pub(crate) folder_path: Option<String>,
    #[serde(default)]
    pub(crate) new_folder_name: Option<String>,
    #[serde(default)]
    pub(crate) cookie_refresh_attempted: bool,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub(crate) struct YtDlpJobs {
    #[serde(default)]
    pub(crate) jobs: Vec<YtDlpJob>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub(crate) struct YtDlpThrottleSettings {
    #[serde(default)]
    pub(crate) sleep_interval_seconds: u64,
    #[serde(default)]
    pub(crate) max_sleep_interval_seconds: u64,
    #[serde(default)]
    pub(crate) limit_rate: String,
}

#[derive(Serialize, Clone, Debug)]
pub(crate) struct YtDlpCookiesStatus {
    pub(crate) exists: bool,
    pub(crate) size_bytes: u64,
    pub(crate) updated_at: Option<u64>,
    pub(crate) line_count: usize,
    pub(crate) sample_domains: Vec<String>,
    pub(crate) has_youtube_auth: bool,
}

#[derive(Serialize)]
pub(crate) struct AdminDownloadStatus {
    pub(crate) tool: YtDlpToolStatus,
    pub(crate) throttle: YtDlpThrottleSettings,
    pub(crate) cookies: YtDlpCookiesStatus,
}

#[derive(Serialize)]
pub(crate) struct AdminProcessTransfer {
    pub(crate) state: String,
    pub(crate) download_speed: u64,
    pub(crate) upload_speed: u64,
    pub(crate) completed_bytes: u64,
    pub(crate) total_bytes: u64,
    pub(crate) remaining_bytes: u64,
    pub(crate) eta_seconds: u64,
    pub(crate) seeds: u64,
    pub(crate) peers: u64,
}

#[derive(Serialize)]
pub(crate) struct AdminProcess {
    pub(crate) id: String,
    pub(crate) kind: String,
    pub(crate) status: String,
    pub(crate) title: String,
    pub(crate) detail: String,
    pub(crate) user_name: Option<String>,
    pub(crate) progress: Option<f64>,
    pub(crate) started_at: u64,
    pub(crate) pid: Option<u32>,
    pub(crate) eta: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) eta_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) avg_item_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) current_item: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) destination_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) speed: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) paused_until: Option<u64>,
    pub(crate) transfer: Option<AdminProcessTransfer>,
    pub(crate) actions: Vec<String>,
}

#[derive(Serialize)]
pub(crate) struct AdminProcessesResponse {
    pub(crate) processes: Vec<AdminProcess>,
}

#[derive(Deserialize)]
pub(crate) struct AdminProcessControlRequest {
    pub(crate) action: String,
}

#[derive(Deserialize)]
pub(crate) struct MetadataQuery {
    pub(crate) title: String,
    pub(crate) kind: String,
    pub(crate) year: Option<String>,
    pub(crate) tmdb_id: Option<u64>,
    pub(crate) seasons: Option<usize>,
    pub(crate) episodes: Option<usize>,
}

#[derive(Deserialize)]
pub(crate) struct SkipSegmentsQuery {
    pub(crate) video_path: String,
    #[serde(default)]
    pub(crate) imdb_id: String,
    pub(crate) season: Option<u32>,
    pub(crate) episode: Option<u32>,
    pub(crate) duration: f64,
    #[serde(default)]
    pub(crate) refresh: bool,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct SkipSegmentIdentity {
    pub(crate) video_path: String,
    pub(crate) imdb_id: String,
    pub(crate) season: Option<u32>,
    pub(crate) episode: Option<u32>,
    pub(crate) duration: f64,
    pub(crate) file_size: u64,
    pub(crate) modified_at: u64,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct SkipSegmentEvidence {
    pub(crate) kind: String,
    pub(crate) start: f64,
    pub(crate) end: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) provider_confidence: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) submission_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) label: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct SkipProviderEvidence {
    pub(crate) provider: String,
    pub(crate) status: String,
    pub(crate) latency_ms: u64,
    pub(crate) segments: Vec<SkipSegmentEvidence>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) raw: Option<Value>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct SkipSegmentDecision {
    pub(crate) kind: String,
    pub(crate) start: f64,
    pub(crate) end: f64,
    pub(crate) confidence: f64,
    pub(crate) agreement: usize,
    pub(crate) providers: Vec<String>,
    pub(crate) reason: String,
    pub(crate) auto_skip_safe: bool,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct SkipSegmentsResponse {
    pub(crate) identity: SkipSegmentIdentity,
    pub(crate) providers: Vec<SkipProviderEvidence>,
    pub(crate) segments: Vec<SkipSegmentDecision>,
    pub(crate) fetched_at: u64,
    pub(crate) cache_status: String,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub(crate) struct SkipSegmentsCache {
    pub(crate) entries: BTreeMap<String, SkipSegmentsResponse>,
}

#[derive(Clone, Copy, Serialize)]
pub(crate) struct FingerprintRange {
    pub(crate) target_start: f64,
    pub(crate) target_end: f64,
    pub(crate) peer_start: f64,
    pub(crate) peer_end: f64,
}

#[derive(Clone, Copy, Serialize)]
pub(crate) struct BlackInterval {
    pub(crate) start: f64,
    pub(crate) end: f64,
}

#[derive(Deserialize)]
pub(crate) struct VideoPathQuery {
    pub(crate) video_path: String,
}

#[derive(Deserialize)]
pub(crate) struct PreviewFrameQuery {
    pub(crate) video_path: String,
    pub(crate) time: f64,
    pub(crate) subtitle_stream: Option<u32>,
}

#[derive(Deserialize)]
pub(crate) struct GridThumbQuery {
    pub(crate) path: String,
}

#[derive(Deserialize)]
pub(crate) struct SubtitlePathQuery {
    pub(crate) path: String,
}

#[derive(Deserialize)]
pub(crate) struct RemoteSubtitleQuery {
    pub(crate) url: String,
    /// The library file the subtitles are shown over. When given, the cue
    /// times are fitted to that file's own subtitle timing.
    pub(crate) video_path: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct EmbeddedSubtitleQuery {
    pub(crate) video_path: String,
    pub(crate) stream_index: u32,
}

#[derive(Deserialize)]
pub(crate) struct StremioSubtitle {
    pub(crate) id: String,
    pub(crate) url: String,
    pub(crate) lang: String,
}

#[derive(Deserialize)]
pub(crate) struct WyzieSubtitle {
    pub(crate) url: String,
    pub(crate) language: String,
    pub(crate) source: String,
}

#[derive(Deserialize)]
pub(crate) struct SubdlSearchResult {
    #[serde(default)]
    pub(crate) subtitles: Vec<SubdlSubtitle>,
}

#[derive(Deserialize)]
pub(crate) struct SubdlSubtitle {
    #[serde(default)]
    pub(crate) release_name: String,
    #[serde(default)]
    pub(crate) unpack_files: Vec<SubdlSubtitleFile>,
}

#[derive(Deserialize)]
pub(crate) struct SubdlSubtitleFile {
    pub(crate) name: String,
    pub(crate) url: String,
    pub(crate) language: String,
    #[serde(default)]
    pub(crate) format: String,
}

#[derive(Serialize)]
pub(crate) struct SubtitleTrack {
    pub(crate) label: String,
    pub(crate) language: String,
    pub(crate) url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) stream_index: Option<u32>,
    /// Conversion progress (0-1) while an image track is being turned into text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) progress: Option<f64>,
}

#[derive(Deserialize)]
pub(crate) struct CaptionSelectionUpdate {
    pub(crate) key: String,
    pub(crate) source: String,
    #[serde(default)]
    pub(crate) track_label: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct TranscodeQuery {
    #[serde(default)]
    pub(crate) preload: bool,
    pub(crate) video_path: String,
    pub(crate) quality: String,
    pub(crate) start: Option<f64>,
    /// The viewer's forward buffer preference (0 = browser maximum). FFmpeg
    /// output is not limited by it; it is validated and logged for diagnosis.
    pub(crate) buffer_gb: Option<u16>,
    pub(crate) session: Option<String>,
    pub(crate) attempt_id: Option<String>,
    pub(crate) audio_stream: Option<u32>,
    pub(crate) subtitle_stream: Option<u32>,
    /// The client can decode the source video, so FFmpeg may copy it.
    #[serde(default)]
    pub(crate) copy_video: bool,
}

#[derive(Deserialize)]
pub(crate) struct AutoTranscodeVariantQuery {
    pub(crate) video_path: String,
    pub(crate) height: u32,
    pub(crate) start: u64,
    pub(crate) session: String,
    pub(crate) attempt_id: Option<String>,
    pub(crate) audio_stream: Option<u32>,
    pub(crate) subtitle_stream: Option<u32>,
}

#[derive(Deserialize)]
pub(crate) struct CancelTranscodeQuery {
    pub(crate) session: String,
}

#[derive(Serialize, Clone)]
pub(crate) struct QualityResponse {
    pub(crate) source_height: u32,
    pub(crate) video_codec: Option<String>,
    pub(crate) video_profile: Option<String>,
    pub(crate) levels: Vec<u32>,
    pub(crate) audio_codec: Option<String>,
    pub(crate) audio_compatible: bool,
    pub(crate) audio_tracks: Vec<AudioTrack>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) duration: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) browser_media_url: Option<String>,
    /// Lets HLS decide whether it can copy the video without another probe.
    #[serde(skip)]
    pub(crate) video_pix_fmt: Option<String>,
    #[serde(skip)]
    pub(crate) start_time: f64,
}

#[derive(Serialize, Clone)]
pub(crate) struct AudioTrack {
    pub(crate) stream_index: u32,
    pub(crate) label: String,
    pub(crate) language: String,
    #[serde(default)]
    pub(crate) is_default: bool,
}

#[derive(Serialize)]
pub(crate) struct TranscodeResponse {
    pub(crate) url: String,
    pub(crate) offset: f64,
    pub(crate) session: String,
}

#[derive(Deserialize)]
pub(crate) struct AdminLogsQuery {
    pub(crate) sort: Option<String>,
    pub(crate) direction: Option<String>,
    pub(crate) offset: Option<usize>,
    pub(crate) page_size: Option<usize>,
    pub(crate) level: Option<String>,
    pub(crate) emitter: Option<String>,
    pub(crate) actor: Option<String>,
    pub(crate) kind: Option<String>,
    pub(crate) search: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct AdminLogsResponse {
    pub(crate) files: Vec<String>,
    pub(crate) lines: Vec<String>,
    pub(crate) actors: Vec<String>,
    pub(crate) total_events: usize,
    pub(crate) stored_events: usize,
    pub(crate) total_bytes: u64,
}

#[derive(Deserialize)]
pub(crate) struct AdminLogPruneRequest {
    pub(crate) count: usize,
}

#[derive(Deserialize)]
pub(crate) struct ClientErrorReport {
    pub(crate) message: String,
    #[serde(default)]
    pub(crate) kind: String,
    #[serde(default)]
    pub(crate) stack: String,
    #[serde(default)]
    pub(crate) route: String,
    #[serde(default)]
    pub(crate) source: String,
    #[serde(default)]
    pub(crate) line: u32,
    #[serde(default)]
    pub(crate) column: u32,
    #[serde(default)]
    pub(crate) user_agent: String,
}

#[derive(Deserialize)]
pub(crate) struct ClientPerformanceReport {
    pub(crate) event: String,
    pub(crate) duration_ms: u64,
    #[serde(default)]
    pub(crate) route: String,
    #[serde(default)]
    pub(crate) details: serde_json::Value,
}

#[derive(Deserialize)]
pub(crate) struct PlaybackActivity {
    pub(crate) event: String,
    pub(crate) media_name: String,
    pub(crate) path: String,
    pub(crate) position: f64,
    pub(crate) duration: f64,
    #[serde(default = "default_true")]
    pub(crate) save_progress: bool,
}

#[derive(Deserialize)]
pub(crate) struct FileDownloadActivity {
    pub(crate) path: String,
    pub(crate) media_name: String,
}

#[derive(Deserialize)]
pub(crate) struct AccessActivity {
    pub(crate) path: String,
}
