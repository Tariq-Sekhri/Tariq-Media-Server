import type { CaptionCue, CaptionSource, SubtitleTrack, WatchDetails } from "./types";

export const captionSelectionKey = (details: WatchDetails) => {
  if (details.series?.trim()) return `series:${details.series.trim().toLocaleLowerCase()}`;
  // Metadata enrichment can replace a provisional IMDb ID after this page
  // has loaded. The media folder does not change during that lookup, so it
  // keeps a user's source choice stable across refreshes.
  if (details.folder.trim()) return `folder:${details.folder.trim().toLocaleLowerCase()}`;
  return `imdb:${details.imdbId?.trim().toLocaleLowerCase() ?? details.src}`;
};
export const captionSource = (track: SubtitleTrack): Exclude<CaptionSource, "off"> => {
  if (track.mode === "burn_in") return "local_pgs";
  if (track.url.startsWith("/api/remote-subtitle")) return "remote";
  return "local";
};
export const cueTime = (value: string) => value.trim().split(":").reduce((total, part) => total * 60 + Number(part), 0);
export const parseVtt = (source: string): CaptionCue[] => source.replace(/\r/g, "").split(/\n\n+/).flatMap((block) => {
  const lines = block.trim().split("\n");
  const timingIndex = lines.findIndex((line) => line.includes(" --> "));
  if (timingIndex < 0) return [];
  const [start, endPart] = lines[timingIndex].split(" --> ");
  return [{ start: cueTime(start), end: cueTime(endPart.split(" ")[0]), text: lines.slice(timingIndex + 1).join("\n").replace(/<[^>]+>/g, "") }];
});
export const subtitleSource = (track: SubtitleTrack) => {
  if (track.mode === "burn_in") return "Local";
  if (track.url.startsWith("/api/remote-subtitle")) return "Remote";
  if (track.url.startsWith("/api/embedded-subtitle")) return "Embedded";
  return "Local";
};
