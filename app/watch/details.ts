import { authFetch, getSessionUser } from "../lib/auth";
import { API_BASE, episodeNumbers, isMovieWatch, isShowWatch, type MediaItem } from "../lib/media";
import { savesWatchProgress, episodeFinished, writeLocalWatchProgress } from "../lib/watch-progress";
import { updateSnapshotPlayback } from "../lib/browse-cache";
import { queueSourceForItem, readQueueSource, writeQueueSource } from "../lib/playback-queue";
import type { WatchDetails } from "./types";

export const pathLeaf = (value: string | undefined) => {
  const parts = (value ?? "").split("/").filter(Boolean);
  return parts[parts.length - 1] ?? "";
};
export const fileLabel = (value: string) => value
  .replace(/\.[^/.]+$/, "")
  .replace(/[._]+/g, " ")
  .replace(/\s+/g, " ")
  .trim();
export const episodeIdentity = (details: WatchDetails) => {
  const parsed = episodeNumbers(`${details.folder}/${details.name}`);
  const season = Number.isFinite(details.season) && (details.season ?? 0) > 0 ? details.season : parsed?.season;
  const episode = Number.isFinite(details.episode) && (details.episode ?? 0) > 0 ? details.episode : parsed?.episode;
  if (!season || !episode) return undefined;
  return { season, episode, code: `S${String(season).padStart(2, "0")}E${String(episode).padStart(2, "0")}` };
};
export const movieTitleCandidate = (details: WatchDetails) => {
  const folderName = pathLeaf(details.folder);
  return folderName && !/^(?:movies?|media|videos?|downloads?)$/i.test(folderName)
    ? fileLabel(folderName)
    : fileLabel(details.name);
};
export const parseWatchDetails = (search: string): WatchDetails | null => {
  if (typeof window === "undefined") return null;
  const params = new URLSearchParams(search);
  const offlineBundleId = params.get("offlineBundle") ?? undefined;
  const offlineFileId = params.get("offlineFile") ?? undefined;
  const offline = Boolean(offlineBundleId && offlineFileId);
  const src = params.get("src") ?? (offline ? `offline:${offlineBundleId}:${offlineFileId}` : null);
  if (!src || (!offline && !src.startsWith(`${API_BASE}/media/`))) return null;
  const suppliedSeries = params.get("series") ?? undefined;
  const series = suppliedSeries?.match(/(?:^|\/)(?:Season[ ._-]*0*\d{1,3}|Specials?)$/i)
    ? suppliedSeries.slice(0, suppliedSeries.lastIndexOf("/"))
    : suppliedSeries;
  return {
    src,
    sourcePath: params.get("path") ?? undefined,
    offline,
    offlineBundleId,
    offlineFileId,
    name: params.get("name") ?? "Video",
    size: params.get("size") ?? "",
    folder: params.get("folder") ?? "My library",
    series,
    imdbId: params.get("imdb") ?? undefined,
    season: params.has("season") ? Number(params.get("season")) : undefined,
    episode: params.has("episode") ? Number(params.get("episode")) : undefined,
    queueSource: readQueueSource(params),
    customQueue: params.get("queue") === "custom",
    queueLabel: params.get("queueLabel") ?? undefined,
    queueFolder: params.get("queueFolder") ?? undefined,
    queueSort: params.get("queueSort") ?? undefined,
    queueDirection: params.get("queueDirection") ?? undefined,
    queueShuffle: params.get("queueShuffle") === "1",
    queueShuffleSeed: params.get("queueShuffleSeed") ?? undefined,
    startAt: Number(params.get("start") ?? 0) || 0,
    playIntent: params.get("play") === "1",
    playAttemptId: params.get("playAttempt") ?? (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function"
      ? crypto.randomUUID()
      : `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`),
    playAttemptStartedAt: Number(params.get("playStartedAt") ?? 0) || Date.now(),
    kind: params.get("kind") ?? "video",
    moviesTv: params.get("catalog") === "movies_tv",
    catalogKind: params.get("catalogKind") === "movie" || params.get("catalogKind") === "series" || params.get("catalogKind") === "episode"
      ? params.get("catalogKind") as "movie" | "series" | "episode"
      : undefined,
  };
};
export const detailsMediaPath = (details: WatchDetails) => details.sourcePath
  ?? (details.src.startsWith(`${API_BASE}/media/`) ? decodeURIComponent(details.src.slice(`${API_BASE}/media/`.length)) : "");
export const browseReturnUrl = (details: WatchDetails | null, search: string) => {
  if (typeof window === "undefined") return "/";
  const explicit = new URLSearchParams(search).get("return");
  // Only accept an in-app browse route. A Watch URL may be opened directly,
  // so it must never turn the Back button into an external redirect.
  if (explicit?.startsWith("/") && !explicit.startsWith("//") && !explicit.startsWith("/watch")) return explicit;
  if (!details) return "/";
  const libraryRoot = details.folder.split("/").filter(Boolean)[0];
  // Catalog titles should return to their library's Movies & Shows top level;
  // ordinary media returns to the folder containing the actual file.
  const folder = details.moviesTv ? libraryRoot : details.folder;
  return folder ? `/?${new URLSearchParams({ folder })}` : "/";
};
export const paramsForItem = (item: MediaItem, base: WatchDetails, search: string) => {
  const params = new URLSearchParams({ name: item.name, size: item.size, folder: item.parent ?? base.folder, kind: item.kind });
  if (typeof window !== "undefined") {
    const sessionId = new URLSearchParams(search).get("playbackSession");
    if (sessionId) params.set("playbackSession", sessionId);
  }
  if (item.offline?.bundleId && item.offline.fileId) {
    params.set("offlineBundle", item.offline.bundleId);
    params.set("offlineFile", item.offline.fileId);
  } else if (item.src) {
    params.set("src", item.src);
  }
  if (item.path) params.set("path", item.path);
  if (base.series) params.set("series", base.series);
  if (base.imdbId && (!base.series || item.path?.startsWith(`${base.series}/`))) {
    params.set("imdb", base.imdbId);
    if (base.series) {
      const episode = episodeNumbers(`${item.parent ?? ""}/${item.name}`);
      if (episode) {
        params.set("season", String(episode.season));
        params.set("episode", String(episode.episode));
      }
    }
  }
  if (base.queueSource) {
    writeQueueSource(params, base.queueSource);
    if (base.queueLabel) params.set("queueLabel", base.queueLabel);
  }
  if (base.customQueue) {
    params.set("queue", "custom");
    if (base.queueLabel) params.set("queueLabel", base.queueLabel);
  }
  if (base.queueFolder && !isMovieWatch(base)) {
    params.set("queueFolder", base.queueFolder);
    if (base.queueSort) params.set("queueSort", base.queueSort);
    if (base.queueDirection) params.set("queueDirection", base.queueDirection);
    if (base.queueShuffle) params.set("queueShuffle", "1");
    if (base.queueShuffleSeed) params.set("queueShuffleSeed", base.queueShuffleSeed);
    if (base.queueLabel) params.set("queueLabel", base.queueLabel);
  }
  if (base.moviesTv) params.set("catalog", "movies_tv");
  if (base.catalogKind) params.set("catalogKind", base.catalogKind);
  if (base.playIntent) params.set("play", "1");
  if (base.playAttemptId) params.set("playAttempt", base.playAttemptId);
  if (base.playAttemptStartedAt) params.set("playStartedAt", String(base.playAttemptStartedAt));
  if (!base.queueSource && typeof window !== "undefined") {
    const returnTo = new URLSearchParams(search).get("return");
    if (returnTo?.startsWith("/") && !returnTo.startsWith("//") && !returnTo.startsWith("/watch")) params.set("return", returnTo);
  }
  return params;
};
export const watchDetailsFromItem = (item: MediaItem, base: WatchDetails): WatchDetails => {
  const next: WatchDetails = {
    ...base,
    queueSource: base.queueSource ? queueSourceForItem(base.queueSource, item) : undefined,
    src: item.src!,
    sourcePath: item.path,
    offline: Boolean(item.offline?.bundleId && item.offline.fileId),
    offlineBundleId: item.offline?.bundleId,
    offlineFileId: item.offline?.fileId,
    name: item.name,
    size: item.size,
    folder: item.parent ?? base.folder,
    startAt: 0,
    kind: item.kind,
    catalogKind: item.catalogKind,
    series: base.series && item.path?.startsWith(`${base.series}/`) ? base.series : undefined,
    imdbId: (base.series ? item.path?.startsWith(`${base.series}/`) : item.parent === base.folder) ? base.imdbId : undefined,
    season: undefined,
    episode: undefined,
  };
  if (base.series && item.path?.startsWith(`${base.series}/`)) {
    const episode = episodeNumbers(`${item.parent ?? ""}/${item.name}`);
    if (episode) {
      next.season = episode.season;
      next.episode = episode.episode;
    }
  }
  return next;
};
export const sendPlaybackActivity = (details: WatchDetails, event: "started" | "resumed" | "paused" | "stopped" | "completed", position: number, duration: number) => {
  if (!Number.isFinite(position) || !Number.isFinite(duration) || duration <= 0) return;
  const path = detailsMediaPath(details);
  const completed = event === "completed" || (isShowWatch(details) && episodeFinished({ position, duration, updated: 0 }));
  const progress = { position: Math.max(0, position), duration, updated: Math.floor(Date.now() / 1000), completed };
  writeLocalWatchProgress(getSessionUser()?.id, path, progress);
  if (savesWatchProgress(path)) updateSnapshotPlayback(path, progress);
  if (details.offline) return;
  void authFetch(`${API_BASE}/api/activity`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ save_progress: savesWatchProgress(path), event: completed ? "completed" : event, media_name: details.name, path, position: Math.max(0, position), duration: Math.max(0, duration) }),
    keepalive: true,
  }).catch(() => undefined);
};
