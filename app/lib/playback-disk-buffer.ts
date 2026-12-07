import Hls, { type Fragment } from "hls.js";

const CACHE_PREFIX = "tms-playback-buffer:";
const STALE_AFTER_MS = 24 * 60 * 60 * 1_000;
const MIN_MEMORY_AHEAD = 15;

type Transfer = { bytes: number; ms: number; ttfb_ms: number };

export function createPlaybackDiskBuffer(limitGb: number, video: HTMLVideoElement, onTransfer: (transfer: Transfer) => void) {
  if (!limitGb || typeof caches === "undefined") return undefined;
  const started = Date.now();
  const name = `${CACHE_PREFIX}${started}:${crypto.randomUUID()}`;
  const cache = caches.open(name).catch(() => undefined);
  const abort = new AbortController();
  const entries = new Map<string, { bytes: number; end: number }>();
  let used = 0;
  let fragments: Fragment[] = [];
  let fetching = false;
  let available = true;
  const limit = limitGb * 1_000_000_000;

  void caches.keys().then((keys) => Promise.all(keys.filter((key) =>
    key.startsWith(CACHE_PREFIX) && started - Number(key.slice(CACHE_PREFIX.length).split(":")[0]) > STALE_AFTER_MS,
  ).map((key) => caches.delete(key)))).catch(() => undefined);

  const fill = async () => {
    if (!available || fetching || video.paused || video.seeking || abort.signal.aborted) return;
    const position = video.currentTime;
    let bufferEnd = position;
    for (let index = 0; index < video.buffered.length; index++) {
      if (video.buffered.start(index) <= position && position <= video.buffered.end(index)) {
        bufferEnd = video.buffered.end(index);
        break;
      }
    }
    if (bufferEnd - position < MIN_MEMORY_AHEAD) return;
    fetching = true;
    try {
      const store = await cache;
      if (!store || abort.signal.aborted) return;
      for (const [url, entry] of entries) {
        if (entry.end >= position - 30) continue;
        await store.delete(url);
        used -= entry.bytes;
        entries.delete(url);
      }
      const next = fragments.find((fragment) => fragment.start >= bufferEnd + 4
        && !fragment.byteRange.length && !entries.has(fragment.url));
      // Only cache whole, authenticated TMS media fragments on this origin.
      if (!next || used >= limit) return;
      const url = new URL(next.url);
      if (url.origin !== location.origin || !/^\/transcodes\/[^/]+\/segment_\d+\.ts$/.test(url.pathname)) return;
      const start = performance.now();
      const response = await fetch(url, { signal: abort.signal, priority: "low" });
      const headers = performance.now();
      if (!response.ok || response.status !== 200) return;
      const data = await response.blob();
      const end = performance.now();
      if (abort.signal.aborted || !data.size || used + data.size > limit) return;
      onTransfer({ bytes: data.size, ms: end - start, ttfb_ms: headers - start });
      await store.put(next.url, new Response(data));
      entries.set(next.url, { bytes: data.size, end: next.start + next.duration });
      used += data.size;
    } catch (error) {
      if (error instanceof DOMException && error.name === "QuotaExceededError") available = false;
    } finally {
      fetching = false;
    }
  };

  return {
    async read(url: string) {
      if (!entries.has(url) || abort.signal.aborted) return undefined;
      return (await (await cache)?.match(url))?.arrayBuffer();
    },
    attach(hls: Hls) {
      const timer = window.setInterval(() => void fill(), 750);
      hls.on(Hls.Events.LEVEL_UPDATED, (_event, { details }) => { fragments = details.fragments; });
      hls.on(Hls.Events.DESTROYING, () => {
        window.clearInterval(timer);
        abort.abort();
        void cache.then(() => caches.delete(name)).catch(() => undefined);
      });
    },
  };
}
