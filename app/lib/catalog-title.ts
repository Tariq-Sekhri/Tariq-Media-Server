const normalize = (name: string) => name.toLowerCase().replace(/&/g, " and ").replace(/[^\p{L}\p{N}]+/gu, " ").trim();
const releaseNote = /^(?:(?:19|20)\d{2}|(?:bd|blu[- ]?ray|bdrip|web[- .]?dl|webrip|dvdrip|hdtv|hevc|avc|x26[45]|h\.?26[45]|\d{3,4}p|\d+bit|dual[- ]audio|multi[- ]subs|extended(?: edition)?|director'?s cut|remaster(?:ed)?|dubbed|subbed|uncut|unrated)(?:\b.*)?)$/i;

export function catalogTitleQueries(raw: string): string[] {
  let title = raw.replace(/\.(?:mkv|mp4|avi|webm|m4v|mov|ts)$/i, "")
    .replace(/^(?:\s*\[[^\]]+\]\s*)+/, "")
    .replace(/^\s*www\.[\w-]+(?:\.[\w-]+)+\s*[-–—|]+\s*/i, "")
    .replace(/\[[^\]]*\]/g, " ")
    .replace(/[._]+/g, " ");
  // A parenthesized release year and everything after it are release details.
  // A leading title such as "1917" must remain a title.
  title = title.replace(/\s+\((?:19|20)\d{2}\).*$/, "")
    .replace(/\(([^()]*)\)/g, (group, inner: string) => releaseNote.test(inner.trim()) ? " " : group)
    .replace(/\s+\b(?:\d{3,4}p|blu[- ]?ray|bdrip|web[- ]?dl|webrip|hevc|x26[45])\b.*$/i, "")
    .replace(/\s+/g, " ").trim();
  const aliases = [...title.matchAll(/\(([^()]+)\)/g)].map((match) => match[1].trim())
    .filter((value) => /\p{L}/u.test(value) && !releaseNote.test(value) && !/^or\b/i.test(value));
  const primary = title.replace(/\([^()]*\)/g, " ").replace(/\s+/g, " ").trim();
  const seen = new Set<string>();
  // Keep numbered titles intact first (for example "Blade Runner 2049").
  // A bare trailing release year is only a lower-priority search fallback.
  const withoutYear = primary.replace(/\s+(?:19|20)\d{2}$/, "");
  return [title, primary, ...aliases, withoutYear].filter((value) => {
    const key = normalize(value);
    if (!key || seen.has(key)) return false;
    seen.add(key);
    return true;
  }).slice(0, 4);
}

export function catalogTitleMatches(queries: string[], name: string) {
  const candidate = normalize(name);
  return Boolean(candidate && queries.some((query) => {
    const requested = normalize(query);
    return requested && (requested === candidate || requested.startsWith(`${candidate} `) || candidate.startsWith(`${requested} `));
  }));
}

export async function resolveCatalogTitle<T extends { name: string }>(
  queries: string[], kind: "movie" | "series",
  load: (title: string, kind: "movie" | "series") => Promise<{ status: number; metadata?: T }>,
  allowSeriesFallback = false,
): Promise<T> {
  const kinds: ("movie" | "series")[] = kind === "movie" && allowSeriesFallback ? ["movie", "series"] : [kind];
  for (const type of kinds) {
    for (const title of queries) {
      const result = await load(title, type);
      if (result.status !== 200 && result.status !== 404) throw new Error(`Catalog lookup failed (${result.status})`);
      if (result.metadata && catalogTitleMatches(queries, result.metadata.name)) return result.metadata;
    }
  }
  throw new Error("No matching catalog title");
}

export type MovieTiming = {
  minutes: number;
  length: string;
  finish: string;
  label: string;
};

export function parseRuntimeMinutes(runtime?: string | null): number | null {
  if (!runtime) return null;
  const trimmed = runtime.trim();
  if (!trimmed) return null;
  const hoursMatch = trimmed.match(/(\d+)\s*h(?:ours?|rs?)?(?![a-z])/i);
  const minutesMatch = trimmed.match(/(\d+)\s*m(?:in(?:ute)?s?)?(?![a-z])/i);
  if (hoursMatch || minutesMatch) {
    const total = Number(hoursMatch?.[1] ?? 0) * 60 + Number(minutesMatch?.[1] ?? 0);
    return total > 0 ? total : null;
  }
  if (/^\d+$/.test(trimmed)) {
    const total = Number(trimmed);
    return total > 0 ? total : null;
  }
  return null;
}

export function formatMovieLength(totalMinutes: number): string {
  const rounded = Math.round(totalMinutes);
  if (!Number.isFinite(rounded) || rounded <= 0) return "";
  const hours = Math.floor(rounded / 60);
  const minutes = rounded % 60;
  if (hours > 0 && minutes > 0) return `${hours}h ${String(minutes).padStart(2, "0")}m`;
  if (hours > 0) return `${hours}h`;
  return `${minutes}m`;
}

export type CardTiming = {
  primary: string;
  finish?: string;
  label: string;
  ariaLabel: string;
};

export type ActiveSeriesEpisode = {
  season: number;
  episode: number;
  remainingSeconds: number;
};

const formatFinishClock = (targetMs: number, locale?: string) =>
  new Date(targetMs)
    .toLocaleTimeString(locale, { hour: "numeric", minute: "2-digit" })
    .replace(/[\u202f\u00a0]/g, " ")
    .toLowerCase();

export function formatMovieTiming(
  options: { runtime?: string | null; durationSeconds?: number | null },
  nowMs = Date.now(),
  locale?: string,
): MovieTiming | null {
  const durationMinutes =
    typeof options.durationSeconds === "number" && Number.isFinite(options.durationSeconds) && options.durationSeconds >= 60
      ? Math.round(options.durationSeconds / 60)
      : null;
  const minutes = durationMinutes ?? parseRuntimeMinutes(options.runtime);
  if (!minutes || minutes <= 0) return null;
  const length = formatMovieLength(minutes);
  const finish = formatFinishClock(nowMs + minutes * 60_000, locale);
  return {
    minutes,
    length,
    finish,
    label: `${length} (${finish})`,
  };
}

export function formatSeriesTiming(
  options: { runtime?: string | null; activeEpisode?: ActiveSeriesEpisode | null },
  nowMs = Date.now(),
  locale?: string,
): CardTiming | null {
  const active = options.activeEpisode;
  if (active && Number.isFinite(active.remainingSeconds) && active.remainingSeconds >= 60) {
    const minutes = Math.max(1, Math.round(active.remainingSeconds / 60));
    const remaining = formatMovieLength(minutes);
    const finish = formatFinishClock(nowMs + minutes * 60_000, locale);
    const primary = `S${active.season}E${active.episode} · ${remaining} left`;
    return {
      primary,
      finish,
      label: `${primary} (${finish})`,
      ariaLabel: `Season ${active.season} Episode ${active.episode}, ${remaining} left, finishes at ${finish}`,
    };
  }
  const minutes = parseRuntimeMinutes(options.runtime);
  if (!minutes || minutes <= 0) return null;
  const length = formatMovieLength(minutes);
  const finish = formatFinishClock(nowMs + minutes * 60_000, locale);
  const primary = `~${length}/ep`;
  return {
    primary,
    finish,
    label: `${primary} (${finish})`,
    ariaLabel: `About ${length} per episode, finishes at ${finish}`,
  };
}

export function formatEpisodeTiming(
  options: {
    durationSeconds?: number | null;
    fallbackRuntime?: string | null;
    positionSeconds?: number | null;
    completed?: boolean;
  },
  nowMs = Date.now(),
  locale?: string,
): CardTiming | null {
  const exactSeconds =
    typeof options.durationSeconds === "number" && Number.isFinite(options.durationSeconds) && options.durationSeconds >= 60
      ? options.durationSeconds
      : null;
  const fallbackMinutes = parseRuntimeMinutes(options.fallbackRuntime);
  const totalSeconds = exactSeconds ?? (fallbackMinutes ? fallbackMinutes * 60 : null);
  if (!totalSeconds || totalSeconds < 60) return null;

  if (options.completed) {
    const length = formatMovieLength(Math.round(totalSeconds / 60));
    const primary = exactSeconds ? length : `~${length}`;
    return {
      primary,
      label: primary,
      ariaLabel: exactSeconds ? length : `About ${length}`,
    };
  }

  const pos =
    typeof options.positionSeconds === "number" && Number.isFinite(options.positionSeconds)
      ? options.positionSeconds
      : 0;
  if (pos >= 30 && totalSeconds - pos >= 60) {
    const remainingMinutes = Math.max(1, Math.round((totalSeconds - pos) / 60));
    const remaining = formatMovieLength(remainingMinutes);
    const finish = formatFinishClock(nowMs + remainingMinutes * 60_000, locale);
    const primary = `${remaining} left`;
    return {
      primary,
      finish,
      label: `${primary} (${finish})`,
      ariaLabel: `${remaining} left, finishes at ${finish}`,
    };
  }

  const minutes = Math.max(1, Math.round(totalSeconds / 60));
  const length = formatMovieLength(minutes);
  const finish = formatFinishClock(nowMs + minutes * 60_000, locale);
  const primary = exactSeconds ? length : `~${length}`;
  return {
    primary,
    finish,
    label: `${primary} (${finish})`,
    ariaLabel: `${exactSeconds ? length : `About ${length}`}, finishes at ${finish}`,
  };
}
