import type { AdminPermissions } from "../lib/auth";

export type LogsResponse = { files: string[]; lines: string[]; actors: string[]; total_events: number; stored_events: number; total_bytes: number; server_lines?: string[]; error_lines?: string[] };
export type PlaybackThrottle = { mode: "pause" | "limit" | "off"; limit_read_mb_per_sec: number };
export type AdminUser = { id: number; name: string; password_set: boolean; created_at: number; last_active_at: number | null; is_admin: boolean; admin_permissions: AdminPermissions; storage_quota_bytes: number | null; used_bytes: number; reserved_bytes: number; available_bytes: number | null };
export type LibraryLocation = { name: string; path: string; external: boolean; available: boolean; parent_library?: string; folder_path?: string };
export type LibraryLocationsResponse = { main_root: string; main_root_available: boolean; locations: LibraryLocation[] };
export type FolderBrowserResponse = { current_path: string | null; parent_path: string | null; folders: { name: string; path: string }[] };
export type DeleteRequest = { id: string; path: string; requested_by: number; requested_by_name: string; requested_at: number };
export type AdminSection = "overview" | "notifications" | "users" | "metrics" | "processes" | "locations" | "libraries" | "downloads" | "trash";
export type AdminLoadTiming = {
  cacheState: "hit" | "miss";
  cacheLoadTimeMs: number;
  serverState: "loading" | "connected" | "disconnected";
  serverLoadTimeMs?: number;
  totalLoadTimeMs?: number;
};
export type YtDlpCookiesStatus = {
  exists: boolean;
  size_bytes: number;
  updated_at: number | null;
  line_count: number;
  sample_domains: string[];
  has_youtube_auth: boolean;
};
export type AdminDownloadStatus = {
  tool: { ready: boolean; checking: boolean; version: string | null; error: string | null; updated_at: number | null };
  throttle: {
    sleep_interval_seconds: number;
    max_sleep_interval_seconds: number;
    limit_rate: string;
  };
  cookies?: YtDlpCookiesStatus;
};
export type AdminProcessTransfer = { state: string; download_speed: number; upload_speed: number; completed_bytes: number; total_bytes: number; remaining_bytes: number; eta_seconds: number; seeds: number; peers: number };
export type AdminProcess = {
  id: string;
  kind: string;
  status: string;
  title: string;
  detail: string;
  user_name: string | null;
  progress: number | null;
  started_at: number;
  pid: number | null;
  eta: string | null;
  eta_seconds?: number | null;
  avg_item_seconds?: number | null;
  current_item?: string | null;
  destination_path?: string | null;
  speed?: string | null;
  error?: string | null;
  paused_until?: number | null;
  transfer: AdminProcessTransfer | null;
  actions: string[];
};
