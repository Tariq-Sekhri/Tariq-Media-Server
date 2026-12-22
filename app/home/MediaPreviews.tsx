"use client";

/* Dynamic media comes directly from the local server, so Next's image optimizer is not applicable. */
/* eslint-disable @next/next/no-img-element */

import { useEffect, useRef, useState } from "react";
import { gridThumbUrl, type MediaItem } from "../lib/media";
import type { CardTiming } from "../lib/catalog-title";
import { isAbortError } from "../lib/auth";
import { readCachedAspectRatio, readCachedThumbFrame, writeCachedAspectRatio, writeCachedThumbFrame } from "../lib/thumb-cache";
import { useViewportMedia } from "../lib/use-viewport-load";
import { reportImageResult } from "../lib/image-metrics";
import { applyVideoPreviewTime, ensureFrameAt, playPreviewFromStart, resetPreviewFrame, stopVideoPreview, waitForMetadata } from "../lib/video-preview";
import CachedArtworkImage from "../CachedArtworkImage";
import type { EpisodeMetadata } from "./types";

export function CatalogBadgeIcon({ kind }: { kind: "movie" | "series" }) {
  if (kind === "series") {
    return (
      <svg className="catalog-badge-icon" viewBox="0 0 24 24" aria-hidden="true">
        <rect x="8.5" y="10.5" width="12" height="8.5" rx="1.4" fill="currentColor" opacity="0.3" />
        <rect x="7" y="9" width="12" height="8.5" rx="1.4" fill="currentColor" opacity="0.52" />
        <rect x="5.5" y="7.5" width="12" height="8.5" rx="1.4" fill="currentColor" opacity="0.74" />
        <rect x="4" y="6" width="12" height="8.5" rx="1.4" fill="currentColor" />
        <path className="catalog-badge-icon-play" d="M9.1 9.2v5.6l4.2-2.8z" />
      </svg>
    );
  }

  return (
    <svg className="catalog-badge-icon catalog-badge-icon-movie" viewBox="0 0 24 24" aria-hidden="true">
      <circle cx="12" cy="11" r="7.6" fill="none" stroke="currentColor" strokeWidth="1.55" />
      <circle cx="12" cy="11" r="0.95" fill="currentColor" />
      <circle cx="12" cy="5.75" r="1.65" fill="none" stroke="currentColor" strokeWidth="1.55" />
      <circle cx="12" cy="16.25" r="1.65" fill="none" stroke="currentColor" strokeWidth="1.55" />
      <circle cx="6.75" cy="11" r="1.65" fill="none" stroke="currentColor" strokeWidth="1.55" />
      <circle cx="17.25" cy="11" r="1.65" fill="none" stroke="currentColor" strokeWidth="1.55" />
      <circle cx="8.95" cy="7.95" r="0.55" fill="currentColor" />
      <circle cx="15.05" cy="7.95" r="0.55" fill="currentColor" />
      <circle cx="8.95" cy="14.05" r="0.55" fill="currentColor" />
      <circle cx="15.05" cy="14.05" r="0.55" fill="currentColor" />
      <path d="M19.6 18.6h3.6" fill="none" stroke="currentColor" strokeWidth="1.55" strokeLinecap="round" />
    </svg>
  );
}
export function VideoPreviewThumb({ src, className, videoPath, onRatio }: { src: string; className?: string; videoPath?: string; onRatio?: (ratio: number) => void }) {
  const { ref, shouldLoad } = useViewportMedia<HTMLDivElement>();
  const videoRef = useRef<HTMLVideoElement>(null);
  const onRatioRef = useRef(onRatio);
  onRatioRef.current = onRatio;
  const previewTimeRef = useRef(0);
  const [frameSrc, setFrameSrc] = useState(() => (videoPath ? readCachedThumbFrame(videoPath) : null) ?? "");
  const [videoReady, setVideoReady] = useState(() => Boolean(videoPath && readCachedThumbFrame(videoPath)));

  useEffect(() => {
    if (!shouldLoad || !videoPath || frameSrc) return;
    const cached = readCachedThumbFrame(videoPath);
    if (cached) {
      setFrameSrc(cached);
      setVideoReady(true);
      return;
    }
    let cancelled = false;
    const url = gridThumbUrl(videoPath);
    const img = new Image();
    const startedAt = performance.now();
    img.onload = () => {
      reportImageResult(img, "loaded", startedAt, "invisible-preload");
      if (cancelled) return;
      if (img.naturalWidth && img.naturalHeight) {
        writeCachedAspectRatio(videoPath, img.naturalWidth / img.naturalHeight);
        onRatioRef.current?.(img.naturalWidth / img.naturalHeight);
      }
      writeCachedThumbFrame(videoPath, url);
      setFrameSrc(url);
      setVideoReady(true);
    };
    img.onerror = () => {
      reportImageResult(img, "failed", startedAt, "invisible-preload");
      if (!cancelled) setFrameSrc("");
    };
    img.src = url;
    return () => {
      cancelled = true;
    };
  }, [shouldLoad, videoPath, frameSrc, onRatio]);

  useEffect(() => {
    if (!shouldLoad || frameSrc) return;
    previewTimeRef.current = 0;
    const video = videoRef.current;
    if (!video) return;
    let cancelled = false;
    const prepare = async () => {
      try {
        await waitForMetadata(video);
        if (cancelled) return;
        const { videoWidth, videoHeight } = video;
        if (videoWidth && videoHeight) {
          if (videoPath) writeCachedAspectRatio(videoPath, videoWidth / videoHeight);
          onRatioRef.current?.(videoWidth / videoHeight);
        }
        setVideoReady(true);
        await ensureFrameAt(video, 0, () => cancelled);
        if (cancelled) return;
        previewTimeRef.current = await applyVideoPreviewTime(video, () => cancelled);
      } catch (error) {
        if (cancelled || isAbortError(error)) return;
        previewTimeRef.current = 0;
        setVideoReady(true);
      }
    };
    void prepare();
    return () => {
      cancelled = true;
      stopVideoPreview(video);
    };
  }, [shouldLoad, src, frameSrc, videoPath]);

  const showMedia = shouldLoad || Boolean(frameSrc) || videoReady;

  return <div ref={ref} className={`viewport-media-slot${showMedia && (frameSrc || videoReady) ? " ready" : ""}`}>
    {showMedia && frameSrc ? (
      <img className={className} src={frameSrc} alt="" decoding="async" fetchPriority="high" />
    ) : null}
    {showMedia && !frameSrc ? <video
      ref={videoRef}
      className={className}
      src={src}
      muted
      playsInline
      preload="metadata"
      style={videoReady ? undefined : { opacity: 0 }}
    /> : null}
  </div>;
}
export function CatalogRuntimeBadge({ timing }: { timing: CardTiming }) {
  return (
    <span
      className="catalog-runtime-badge pointer-events-none absolute bottom-[10px] left-[10px] z-[4] inline-flex min-h-[28px] max-w-[calc(100%-20px)] flex-wrap items-center gap-x-1.5 rounded-[7px] border border-solid border-[rgba(255,255,255,0.2)] bg-[rgba(12,15,18,0.88)] px-[9px] py-[6px] text-[12px] leading-none font-semibold tracking-[0.01em] text-white tabular-nums shadow-[0_2px_10px_rgba(0,0,0,0.45)] backdrop-blur-[8px]"
      aria-label={timing.ariaLabel}
      suppressHydrationWarning
    >
      <span className="whitespace-nowrap text-white">{timing.primary}</span>
      {timing.finish && (
        <span className="whitespace-nowrap font-semibold text-[rgba(255,255,255,0.88)]">({timing.finish})</span>
      )}
    </span>
  );
}
export function CatalogArtwork({ src, name, initial, metadataPending }: { src?: string; name: string; initial: string; metadataPending: boolean }) {
  const [imageResult, setImageResult] = useState<{ src: string; failed: boolean } | null>(null);
  const imageSettled = Boolean(src && imageResult?.src === src);
  const imageFailed = imageSettled && imageResult?.failed;
  const loading = metadataPending || Boolean(src && !imageSettled);

  return <>
    {src && !imageFailed ? <CachedArtworkImage
      key={src}
      className="catalog-poster-image"
      src={src}
      alt={`${name} cover`}
      loading="lazy"
      style={!imageSettled ? { opacity: 0 } : undefined}
      onLoad={() => setImageResult({ src, failed: false })}
      onError={() => setImageResult({ src, failed: true })}
    /> : null}
    {!loading && (!src || imageFailed) ? <div className="folder-shape"><span>{initial}</span></div> : null}
    {loading ? <div className={`catalog-artwork-loading${imageSettled && !imageFailed ? " with-artwork" : ""}`} role="status" aria-label={`Loading ${name}`}>
      <span className="library-loading-spinner" aria-hidden="true" />
      <span>{metadataPending ? "Loading details…" : "Loading artwork…"}</span>
    </div> : null}
  </>;
}
export function ViewportImageThumb({ src, path, onRatio }: { src: string; path?: string; onRatio?: (ratio: number) => void }) {
  const { ref, shouldLoad } = useViewportMedia<HTMLDivElement>();
  const ready = (shouldLoad || Boolean(path && readCachedAspectRatio(path))) && Boolean(src);

  return <div ref={ref} className={`viewport-video-preview ${ready ? "ready" : ""}`}>
    <span className="preview-skeleton" />
    {shouldLoad && src ? (
      <img
        className="thumb-video"
        src={src}
        alt=""
        decoding="async"
        fetchPriority="high"
        onLoad={(event) => {
          const img = event.currentTarget;
          reportImageResult(img, "loaded");
          if (img.naturalWidth && img.naturalHeight) {
            const ratio = img.naturalWidth / img.naturalHeight;
            if (path) writeCachedAspectRatio(path, ratio);
            onRatio?.(ratio);
          }
        }}
        onError={(event) => reportImageResult(event.currentTarget, "failed")}
      />
    ) : null}
  </div>;
}
export function ViewportVideoPreview({ item, onRatio, onDuration, onPreviewResult }: { item: MediaItem; onRatio: (ratio: number) => void; onDuration: (duration: number) => void; onPreviewResult?: (outcome: "loaded" | "failed") => void }) {
  const { ref: containerRef, shouldLoad } = useViewportMedia<HTMLDivElement>();
  const videoRef = useRef<HTMLVideoElement>(null);
  const onRatioRef = useRef(onRatio);
  const onDurationRef = useRef(onDuration);
  const onPreviewResultRef = useRef(onPreviewResult);
  onRatioRef.current = onRatio;
  onDurationRef.current = onDuration;
  onPreviewResultRef.current = onPreviewResult;
  const previewTimeRef = useRef(0);
  const hoveringRef = useRef(false);
  const [hovering, setHovering] = useState(false);
  const [frameSrc, setFrameSrc] = useState(() => (item.path ? readCachedThumbFrame(item.path) : null) ?? "");
  const [videoReady, setVideoReady] = useState(() => Boolean(item.path && readCachedThumbFrame(item.path)));
  const ready = Boolean(frameSrc || videoReady);

  useEffect(() => {
    if (!shouldLoad || !item.path || frameSrc) return;
    const cached = readCachedThumbFrame(item.path);
    if (cached) {
      setFrameSrc(cached);
      setVideoReady(true);
      return;
    }
    let cancelled = false;
    const url = gridThumbUrl(item.path);
    const img = new Image();
    const startedAt = performance.now();
    img.onload = () => {
      reportImageResult(img, "loaded", startedAt, "invisible-preload");
      onPreviewResultRef.current?.("loaded");
      if (cancelled) return;
      if (img.naturalWidth && img.naturalHeight) {
        writeCachedAspectRatio(item.path!, img.naturalWidth / img.naturalHeight);
        onRatioRef.current(img.naturalWidth / img.naturalHeight);
      }
      writeCachedThumbFrame(item.path!, url);
      setFrameSrc(url);
      setVideoReady(true);
    };
    img.onerror = () => {
      reportImageResult(img, "failed", startedAt, "invisible-preload");
      // A missing grid JPEG is not a failed card: the visible video fallback
      // below takes over and reports once it has real media metadata.
      if (!cancelled) setFrameSrc("");
    };
    img.src = url;
    return () => {
      cancelled = true;
    };
  }, [shouldLoad, item.path, frameSrc]);

  useEffect(() => {
    if (!shouldLoad || !item.src || frameSrc) return;
    let cancelled = false;
    let video = videoRef.current;
    previewTimeRef.current = 0;
    const stop = () => cancelled || hoveringRef.current;
    const prepare = async (element: HTMLVideoElement) => {
      try {
        await waitForMetadata(element);
        if (cancelled) return;
        const { videoWidth, videoHeight, duration } = element;
        if (videoWidth && videoHeight) {
          if (item.path) writeCachedAspectRatio(item.path, videoWidth / videoHeight);
          onRatioRef.current(videoWidth / videoHeight);
        }
        if (Number.isFinite(duration)) onDurationRef.current(duration);
        setVideoReady(true);
        onPreviewResultRef.current?.("loaded");
        await ensureFrameAt(element, 0, stop);
        if (cancelled) return;
        previewTimeRef.current = await applyVideoPreviewTime(element, stop);
      } catch (error) {
        if (cancelled || isAbortError(error)) return;
        previewTimeRef.current = 0;
        setVideoReady(true);
        onPreviewResultRef.current?.("failed");
      }
    };
    const start = () => {
      video = videoRef.current;
      if (!video) {
        if (!cancelled) window.requestAnimationFrame(start);
        return;
      }
      void prepare(video);
    };
    start();
    return () => {
      cancelled = true;
      if (video) stopVideoPreview(video);
    };
  }, [shouldLoad, item.path, item.src, frameSrc]);

  const showMedia = shouldLoad || ready;

  return <div
    ref={containerRef}
    className={`viewport-video-preview ${ready ? "ready" : ""}`}
    onMouseEnter={() => {
      if (!showMedia) return;
      hoveringRef.current = true;
      setHovering(true);
      const video = videoRef.current;
      if (video) playPreviewFromStart(video);
    }}
    onMouseLeave={() => {
      hoveringRef.current = false;
      setHovering(false);
      const video = videoRef.current;
      if (video) resetPreviewFrame(video, previewTimeRef.current);
    }}
  >
    <span className="preview-skeleton" />
    {showMedia && frameSrc && !hovering ? (
      <img className="thumb-video" src={frameSrc} alt="" decoding="async" fetchPriority="high" />
    ) : null}
    {showMedia && item.src && (hovering || !frameSrc) ? <video
      ref={videoRef}
      className="thumb-video"
      src={item.src}
      muted
      loop
      playsInline
      preload="metadata"
      style={{ opacity: frameSrc && !hovering ? 0 : videoReady ? 1 : 0 }}
    /> : null}
  </div>;
}
export function EpisodeVideoPreview({ item, episode, onRatio, onDuration, onPreviewResult }: { item: MediaItem; episode?: EpisodeMetadata; onRatio: (ratio: number) => void; onDuration: (duration: number) => void; onPreviewResult?: (outcome: "loaded" | "failed") => void }) {
  const { ref, shouldLoad } = useViewportMedia<HTMLDivElement>();
  const [imageFailed, setImageFailed] = useState(false);
  const cachedRatio = item.path ? readCachedAspectRatio(item.path) : null;
  if (!episode?.thumbnail || imageFailed) {
    return <ViewportVideoPreview item={item} onRatio={onRatio} onDuration={onDuration} onPreviewResult={onPreviewResult} />;
  }
  return <div ref={ref} className={`viewport-video-preview ${shouldLoad || cachedRatio ? "ready" : ""}`}>
    <span className="preview-skeleton" />
    {shouldLoad ? <>
      <img
        className="thumb-video episode-thumbnail"
        src={episode.thumbnail}
        alt={episode.name ?? episode.title ? `${episode.name ?? episode.title} episode image` : `Season ${episode.season}, episode ${episode.episode}`}
        decoding="async"
        fetchPriority="high"
        onLoad={(event) => {
          const img = event.currentTarget;
          reportImageResult(img, "loaded");
          onPreviewResult?.("loaded");
          if (img.naturalWidth && img.naturalHeight) {
            const ratio = img.naturalWidth / img.naturalHeight;
            if (item.path) writeCachedAspectRatio(item.path, ratio);
            onRatio(ratio);
          }
        }}
        onError={(event) => { reportImageResult(event.currentTarget, "failed"); setImageFailed(true); }}
      />
      <VideoDurationProbe item={item} onRatio={onRatio} onDuration={onDuration} shouldLoad={shouldLoad} />
    </> : null}
  </div>;
}
export function VideoDurationProbe({ item, onRatio, onDuration, shouldLoad = true }: { item: MediaItem; onRatio: (ratio: number) => void; onDuration: (duration: number) => void; shouldLoad?: boolean }) {
  if (!shouldLoad) return null;
  return <div className="duration-probe" aria-hidden="true"><video src={item.src} preload="metadata" onLoadedMetadata={(event) => { const { duration, videoWidth, videoHeight } = event.currentTarget; if (Number.isFinite(duration)) onDuration(duration); if (videoWidth && videoHeight) { if (item.path) writeCachedAspectRatio(item.path, videoWidth / videoHeight); onRatio(videoWidth / videoHeight); } }} /></div>;
}
