import type { ApiLibraryEntry } from "../lib/media";
import type { PlaybackPreferences } from "../lib/playback";
import type { LibraryConfig, Playlist, TagDefinition, TrailerMetadata } from "../lib/types";
import type { WatchProgress } from "../lib/watch-progress";

export type Section = "discover" | "library" | "recent" | "new" | "favorites" | "playlists" | "offline" | "trash" | "notes";
export type SortField = "opened" | "date" | "name" | "size" | "length" | "type";
export type SortDirection = "asc" | "desc";
export type SidebarSort = "count" | "recent" | "name";
export type CollectionSidebarSort = "count" | "opened" | "name";
export type BackgroundMagnetDownload = { hash: string; name: string; state: string; progress: number; download_speed: number; eta: number; completed?: number; total?: number; amount_left?: number; complete: boolean; stopped: boolean; speed_cap_enabled?: boolean | null };
export type BackgroundMagnetStatus = { downloads?: BackgroundMagnetDownload[]; connected?: boolean; message?: string; qbittorrent_checked?: boolean };
export type BackendState = "loading" | "cached" | "online" | "offline";
export type EpisodeMetadata = { id: string; name?: string; title?: string; season: number; episode: number; thumbnail?: string; released?: string };
export type TitleMetadata = { id: string; name: string; type: "movie" | "series"; releaseInfo?: string; imdbRating?: string; runtime?: string; genres?: string[]; description?: string; poster?: string; background?: string; trailers?: TrailerMetadata[]; videos?: EpisodeMetadata[] };
export type UserState = { favorites: string[]; playback: Record<string, WatchProgress>; last_accessed?: Record<string, number>; tags: Record<string, string[]>; tag_catalog?: Record<string, TagDefinition>; playlists: Record<string, Playlist>; playback_preferences?: PlaybackPreferences };
// "needs-file" rows come back from the server after a reload: the partial
// upload is safe there, but the browser needs the file selected again.
export type UploadQueueStatus = "pending" | "uploading" | "paused" | "complete" | "error" | "needs-file";
export type UploadQueueItem = { id: string; file: File | null; name: string; size: number; lastModified: number; parentPath: string; relativePath: string; status: UploadQueueStatus; progress: number; uploadedBytes: number; speed: number; sessionId?: string; error?: string };
export type UploadCandidate = { file: File; relativePath?: string };
export type WebkitEntry = { isFile: boolean; isDirectory: boolean; fullPath: string };
export type WebkitFileEntry = WebkitEntry & { file: (success: (file: File) => void, failure?: () => void) => void };
export type WebkitDirectoryEntry = WebkitEntry & { createReader: () => { readEntries: (success: (entries: WebkitEntry[]) => void, failure?: () => void) => void } };
export type StorageQuota = { storage_quota_bytes: number | null; used_bytes: number; reserved_bytes: number; available_bytes: number | null; unlimited: boolean };
export type SidebarContext = { kind: "playlists" | "tags"; x: number; y: number } | { kind: "playlist"; playlist: Playlist; x: number; y: number } | { kind: "tag"; tagName: string; x: number; y: number };
export type LibraryCache = {
  version: 13;
  userId: number;
  savedAt: number;
  entries: ApiLibraryEntry[];
  pages: Record<string, ApiLibraryEntry[]>;
  favoritePaths: string[];
  userState: UserState;
  libraries: Record<string, LibraryConfig>;
  folderCovers: Record<string, string>;
  titleMetadata: Record<string, TitleMetadata>;
};
export type OfflineUserState = Pick<UserState, "favorites" | "tags" | "tag_catalog" | "playlists"> & Record<string, unknown>;
export type CatalogFilter = "all" | "movie" | "series";
export type LibraryView = "grid" | "list";
export type LibraryServerBatch = {
  id: number;
  count: number;
  durationMs: number;
  imageCount: number;
  imagesLoaded: number;
  imagesFailed: number;
  imagesReadyMs?: number;
};
export type LibraryDebugInfo = {
  cacheState?: "hit" | "miss";
  cacheLoadTimeMs?: number;
  serverLoadTimeMs?: number;
  totalWaitMs?: number;
  imageLoadTimeMs?: number;
  serverBatches?: LibraryServerBatch[];
  folder?: string | null;
};
export type LibraryBrowsePreferences = { sort: SortField; sortDirection: SortDirection; tag: string; view: LibraryView };
export type LibraryBrowsePreferenceStore = { version: 3; root: LibraryBrowsePreferences; folders: Record<string, LibraryBrowsePreferences> };
