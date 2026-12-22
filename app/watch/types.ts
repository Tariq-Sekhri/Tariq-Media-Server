import type { PlaybackPreferences } from "../lib/playback";
import type { QueueSource } from "../lib/playback-queue";
import type { WatchProgress } from "../lib/watch-progress";

export type WatchDetails = { queueSource?: QueueSource; src: string; sourcePath?: string; offline?: boolean; offlineBundleId?: string; offlineFileId?: string; name: string; size: string; folder: string; series?: string; imdbId?: string; season?: number; episode?: number; customQueue: boolean; queueLabel?: string; queueFolder?: string; queueSort?: string; queueDirection?: string; queueShuffle: boolean; queueShuffleSeed?: string; startAt: number; playIntent: boolean; playAttemptId?: string; playAttemptStartedAt?: number; kind: string; moviesTv: boolean; catalogKind?: "movie" | "series" | "episode" };
export type SubtitleTrack = { label: string; language: string; url: string; mode?: "burn_in" | "preparing"; stream_index?: number; progress?: number };
export type SubtitleTextStatus = { ready: number[]; complete: boolean; failed: boolean; progress: number };
export type AudioTrack = { stream_index: number; label: string; language: string; is_default: boolean };
export type CaptionCue = { start: number; end: number; text: string };
export type CaptionStatus = { state: "idle" | "loading" | "ready" | "error"; label: string };
export type CaptionSource = "off" | "local" | "local_pgs" | "remote";
export type CaptionSelection = { source: CaptionSource; track_label?: string };
export type UserState = {
  favorites: string[];
  playback: Record<string, WatchProgress>;
  last_accessed?: Record<string, number>;
  tags?: Record<string, string[]>;
  tag_catalog?: Record<string, { name: string; created_at: number; updated_at?: number }>;
  playlists?: Record<string, { id: string; name: string; paths: string[]; created_at: number; updated_at?: number }>;
  playback_preferences?: PlaybackPreferences;
  caption_selections?: Record<string, CaptionSelection>;
};
export type StoredPlaybackQueue = {
  paths: string[];
  createdAt: number;
  offlineEntries?: {
    path: string;
    bundleId: string;
    fileId: string;
    name: string;
    size: string;
    kind: string;
    parent?: string;
  }[];
};
export type StoredQueueOrder = { scope: string; paths: string[]; createdAt: number };
export type SkipSegmentDecision = { kind: "intro" | "recap" | "credits" | "preview"; start: number; end: number; confidence: number; agreement: number; providers: string[]; reason: string; auto_skip_safe: boolean };
export type SkipSegmentEvidence = { kind: string; start: number; end: number; provider_confidence?: number; submission_count?: number; label?: string };
export type SkipProviderEvidence = { provider: string; status: string; latency_ms: number; segments: SkipSegmentEvidence[]; error?: string; raw?: unknown };
export type SkipSegmentsResponse = {
  identity: { video_path: string; imdb_id: string; season?: number; episode?: number; duration: number; file_size: number; modified_at: number };
  providers: SkipProviderEvidence[];
  segments: SkipSegmentDecision[];
  fetched_at: number;
  cache_status: string;
};
export type EpisodeMetadata = { name?: string; title?: string; season: number; episode: number; thumbnail?: string };
export type TitleMetadata = { id?: string; name: string; videos?: EpisodeMetadata[] };
