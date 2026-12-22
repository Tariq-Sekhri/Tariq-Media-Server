import type { BackgroundMagnetDownload } from "./types";
import type { LibraryContentType } from "../lib/types";

export const fileNameStem = (name: string) => {
  const extensionIndex = name.lastIndexOf(".");
  return extensionIndex > 0 ? name.slice(0, extensionIndex) : name;
};
export const fileNameExtension = (name: string) => {
  const extensionIndex = name.lastIndexOf(".");
  return extensionIndex > 0 ? name.slice(extensionIndex) : "";
};
export const libraryDisplayName = (name: string) => name.replace(/\bmoives(?= and shows\b)/gi, "Movies");
export const libraryTypeLabel = (contentType: LibraryContentType) => ({ mixed: "Mixed media", movies_tv: "Movies & TV shows", music: "Music", files: "Any files" })[contentType];
export const formatMediaDuration = (seconds?: number) => {
  if (!seconds || !Number.isFinite(seconds)) return "";
  const total = Math.max(0, Math.round(seconds));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const remainder = total % 60;
  return hours ? `${hours}h ${String(minutes).padStart(2, "0")}m` : minutes ? `${minutes}m ${String(remainder).padStart(2, "0")}s` : `${remainder}s`;
};
export const formatListDuration = (seconds?: number) => {
  if (!seconds || !Number.isFinite(seconds)) return "";
  const total = Math.max(0, Math.floor(seconds));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const remainder = total % 60;
  return hours
    ? `${hours}:${String(minutes).padStart(2, "0")}:${String(remainder).padStart(2, "0")}`
    : `${minutes}:${String(remainder).padStart(2, "0")}`;
};
export const formatJobStoppedTime = (timestamp?: number) => {
  if (!timestamp) return "";
  const date = new Date(timestamp * 1000);
  if (Number.isNaN(date.getTime())) return "";
  const isToday = new Date().toDateString() === date.toDateString();
  return isToday
    ? date.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" })
    : date.toLocaleDateString([], { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
};
export const formatUploadSize = (bytes: number) => bytes <= 0
  ? "0 B"
  : bytes >= 1024 ** 4
    ? `${(bytes / 1024 ** 4).toFixed(2)} TB`
  : bytes >= 1024 * 1024 * 1024
    ? `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`
  : bytes >= 1024 * 1024
    ? `${(bytes / (1024 * 1024)).toFixed(bytes >= 10 * 1024 * 1024 ? 0 : 1)} MB`
    : `${Math.max(1, Math.round(bytes / 1024))} KB`;
export const formatUploadRate = (bytesPerSecond: number) => bytesPerSecond > 0 ? `${formatUploadSize(bytesPerSecond)}/s` : "Calculating";
export const magnetRateLabel = (bytesPerSecond: number) => bytesPerSecond > 0 ? `${(bytesPerSecond / 1024 / 1024).toFixed(1)} MB/s` : "Connecting";
export const magnetEtaLabel = (seconds: number) => {
  if (!Number.isFinite(seconds) || seconds <= 0 || seconds >= 8_640_000) return "Calculating";
  const minutes = Math.ceil(seconds / 60);
  return minutes >= 60 ? `${Math.floor(minutes / 60)}h ${minutes % 60}m left` : `${minutes}m left`;
};
// More than this many active downloads collapse into one combined card.
export const MAGNET_GROUP_AFTER = 2;
export const magnetIsPaused = (download: BackgroundMagnetDownload) => /paused|stopped/i.test(download.state);
// The shared start of the release names ("Avatar Seven Havens"), cut at a word
// boundary so a partial episode tag like "S01E0" is not shown.
export const magnetGroupTitle = (downloads: BackgroundMagnetDownload[]) => {
  const names = downloads.map((download) => download.name);
  let prefix = names[0] ?? "";
  for (const name of names.slice(1)) {
    let length = 0;
    while (length < prefix.length && length < name.length && prefix[length].toLowerCase() === name[length].toLowerCase()) length += 1;
    prefix = prefix.slice(0, length);
  }
  if (!names.every((name) => name.length === prefix.length)) prefix = prefix.replace(/[^\s._-]*$/, "");
  const title = prefix.replace(/[._]+/g, " ").replace(/[\s-]+$/, "").trim();
  return title.length >= 3 ? title : "";
};
export const magnetGroupSummary = (downloads: BackgroundMagnetDownload[]) => {
  const sized = downloads.every((download) => (download.total ?? 0) > 0);
  const total = downloads.reduce((sum, download) => sum + (download.total ?? 0), 0);
  const progress = sized && total > 0
    ? downloads.reduce((sum, download) => sum + Math.min(download.total ?? 0, download.completed ?? 0), 0) / total
    : downloads.reduce((sum, download) => sum + Math.max(0, Math.min(1, download.progress)), 0) / Math.max(1, downloads.length);
  const running = downloads.filter((download) => !magnetIsPaused(download));
  const speed = running.reduce((sum, download) => sum + download.download_speed, 0);
  // Downloads share one connection, so the whole batch finishes when its
  // remaining bytes drain at the combined speed, or when the slowest one does.
  const remaining = running.reduce((sum, download) => sum + (download.amount_left ?? 0), 0);
  const etas = running.map((download) => download.eta).filter((eta) => eta > 0 && eta < 8_640_000);
  const eta = speed > 0 && remaining > 0 ? Math.max(remaining / speed, ...etas) : etas.length ? Math.max(...etas) : 0;
  return { progress, speed, eta, paused: downloads.length - running.length };
};
export const formatAudioTime = (seconds: number) => {
  if (!Number.isFinite(seconds) || seconds < 0) return "0:00";
  const rounded = Math.floor(seconds);
  return `${Math.floor(rounded / 60)}:${String(rounded % 60).padStart(2, "0")}`;
};
