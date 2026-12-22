"use client";

import { useEffect, useLayoutEffect, useRef, useState, type VideoHTMLAttributes } from "react";
import { createPortal } from "react-dom";
import { releaseMediaVolume, type MediaItem } from "../lib/media";

export const WATCH_VIDEO_ENGINE_STYLES = ":host{position:absolute;width:1px;height:1px;overflow:hidden;opacity:0;pointer-events:none;left:-9999px;top:0}video{width:1px;height:1px}video::-webkit-media-controls{display:none!important}";
export type MediaShadowHost = HTMLDivElement & { __tmsMediaShadowRoot?: ShadowRoot };
export function getMediaShadowRoot(host: MediaShadowHost) {
  // Keep the media element out of the page layout, but leave the root open so
  // React Strict Mode and Vite hot reload can recover it after effect cleanup.
  // A closed root is permanently undiscoverable once the ref is cleared.
  host.__tmsMediaShadowRoot ||= host.shadowRoot || host.attachShadow({ mode: "open" });
  return host.__tmsMediaShadowRoot;
}
export function ShadowMediaProbe({ tag, src, onLoadedMetadata }: { tag: "video" | "audio"; src: string; onLoadedMetadata: (duration: number) => void }) {
  const hostRef = useRef<MediaShadowHost>(null);
  const onLoadedMetadataRef = useRef(onLoadedMetadata);
  onLoadedMetadataRef.current = onLoadedMetadata;

  useLayoutEffect(() => {
    const host = hostRef.current;
    if (!host) return;
    const shadow = getMediaShadowRoot(host);
    const media = document.createElement(tag);
    media.preload = "metadata";
    media.src = src;
    const handleLoaded = () => {
      if (Number.isFinite(media.duration) && media.duration > 0) onLoadedMetadataRef.current(media.duration);
    };
    media.addEventListener("loadedmetadata", handleLoaded, { once: true });
    shadow.appendChild(media);
    return () => {
      media.removeEventListener("loadedmetadata", handleLoaded);
      media.removeAttribute("src");
      media.load();
      media.remove();
    };
  }, [tag, src]);

  return <div ref={hostRef} />;
}
export function QueueDurationProbe({ item, skip, onDuration }: { item: MediaItem; skip?: boolean; onDuration: (path: string, duration: number) => void }) {
  if (skip || !item.src || !item.path || item.duration || item.kind === "image") return null;
  const handleLoadedMetadata = (mediaDuration: number) => {
    if (Number.isFinite(mediaDuration) && mediaDuration > 0) onDuration(item.path!, mediaDuration);
  };
  return <ShadowMediaProbe tag={item.kind === "audio" ? "audio" : "video"} src={item.src} onLoadedMetadata={handleLoadedMetadata} />;
}
export function QueueVideoSlot({ active, mediaRef, ...props }: VideoHTMLAttributes<HTMLVideoElement> & { active: boolean; mediaRef: (video: HTMLVideoElement | null) => void }) {
  const ref = useRef<HTMLVideoElement | null>(null);
  useEffect(() => {
    const video = ref.current;
    if (video && !active && !props.src) {
      video.pause();
      video.removeAttribute("src");
      video.load();
    }
  }, [active, props.src]);
  useEffect(() => {
    // Capture now: React clears the ref before this cleanup runs on unmount.
    const video = ref.current;
    return () => {
      if (video) { video.pause(); video.removeAttribute("src"); video.load(); releaseMediaVolume(video); }
    };
  }, []);
  const bind = (video: HTMLVideoElement | null) => { ref.current = video; mediaRef(video); };
  // Standby events must never affect the visible player's time, saved progress,
  // playing state, or telemetry. Its source stays identical when promoted.
  return active ? <video {...props} ref={bind} />
    : <video ref={bind} src={props.src} preload={props.src ? "auto" : "none"} muted playsInline />;
}
export function QueueItemMain({ name, active, lengthLabel, onSelect }: { name: string; active: boolean; lengthLabel: string; onSelect: () => void }) {
  const nameRef = useRef<HTMLSpanElement>(null);
  const [tooltip, setTooltip] = useState<{ x: number; y: number } | null>(null);

  const updateTooltip = (clientX: number, clientY: number) => {
    const element = nameRef.current;
    if (!element || element.scrollWidth <= element.clientWidth + 0.5) {
      setTooltip(null);
      return;
    }
    setTooltip({ x: clientX, y: clientY });
  };

  return <>
    <button type="button" className="watch-queue-item-main" role="menuitem" aria-current={active ? "true" : undefined} onClick={onSelect} onMouseEnter={(event) => updateTooltip(event.clientX, event.clientY)} onMouseMove={(event) => updateTooltip(event.clientX, event.clientY)} onMouseLeave={() => setTooltip(null)}>
      <span ref={nameRef} className="watch-queue-item-name">{name}</span>
      <span className={`watch-queue-item-duration${lengthLabel === "…" ? " pending" : ""}`}>{lengthLabel}</span>
    </button>
    {tooltip && typeof document !== "undefined" ? createPortal(<span className="watch-queue-item-tooltip" role="tooltip" style={{ left: tooltip.x, top: tooltip.y }}>{name}</span>, document.body) : null}
  </>;
}
