"use client";

import { useRef, useState } from "react";
import { volumeFromSlider, volumeLabelFromSlider } from "../lib/media";
import { formatAudioTime } from "./format";

export const AUDIO_WAVEFORM = Array.from({ length: 42 }).map((_, i) => {
  const norm = (i / 41) * Math.PI;
  const window = Math.sin(norm);
  const noise = Math.sin(i * 2.1) * Math.cos(i * 1.3);
  return Math.max(8, (Math.abs(noise) * 45 + 15) * window);
});
export const audioWaveformFor = (name: string) => {
  let seed = 0;
  for (let i = 0; i < name.length; i += 1) seed = (seed * 31 + name.charCodeAt(i)) | 0;
  return AUDIO_WAVEFORM.map((height, index) => {
    const variation = 0.72 + (Math.abs(Math.sin(seed * 0.017 + index * 1.71)) * 0.56);
    return Math.max(7, Math.round(height * variation));
  });
};
export function PreviewAudioPlayer({ src, name }: { src: string; name: string }) {
  const audioRef = useRef<HTMLAudioElement>(null);
  const [playing, setPlaying] = useState(false);
  const [currentTime, setCurrentTime] = useState(0);
  const [duration, setDuration] = useState(0);
  const [volume, setVolume] = useState(1);
  const seek = (time: number) => {
    const audio = audioRef.current;
    if (!audio) return;
    const nextTime = Math.max(0, Math.min(duration || audio.duration || 0, time));
    audio.currentTime = nextTime;
    setCurrentTime(nextTime);
  };
  const togglePlayback = () => {
    const audio = audioRef.current;
    if (!audio) return;
    if (audio.paused) void audio.play(); else audio.pause();
  };
  return <div className="preview-audio-player">
    <audio ref={audioRef} className="preview-audio-source" src={src} preload="metadata" autoPlay onLoadedMetadata={(event) => setDuration(event.currentTarget.duration)} onTimeUpdate={(event) => setCurrentTime(event.currentTarget.currentTime)} onPlay={() => setPlaying(true)} onPause={() => setPlaying(false)} onEnded={() => { setPlaying(false); setCurrentTime(0); }} />
    <div className="preview-audio-title"><span aria-hidden="true">♫</span><div><b>{name}</b><small>Audio player</small></div></div>
    <div className="preview-audio-controls">
      <button type="button" onClick={() => seek(currentTime - 5)} aria-label="Skip back 5 seconds" title="Back 5 seconds">-5</button>
      <button type="button" className="preview-audio-play" onClick={togglePlayback} aria-label={playing ? "Pause" : "Play"}>{playing ? "Pause" : "Play"}</button>
      <button type="button" onClick={() => seek(currentTime + 5)} aria-label="Skip forward 5 seconds" title="Forward 5 seconds">+5</button>
      <span>{formatAudioTime(currentTime)} / {formatAudioTime(duration)}</span>
    </div>
    <input className="preview-audio-seek" aria-label="Playback position" type="range" min="0" max={duration || 0} step="0.1" value={Math.min(currentTime, duration || 0)} onChange={(event) => seek(Number(event.target.value))} />
    <div className="preview-audio-volume"><span aria-hidden="true">{volume === 0 ? "Muted" : `Volume ${volumeLabelFromSlider(volume)}`}</span><input aria-label="Volume" aria-valuetext={volumeLabelFromSlider(volume)} type="range" min="0" max="1" step="0.01" value={volume} onChange={(event) => { const nextPosition = Number(event.target.value); setVolume(nextPosition); if (audioRef.current) audioRef.current.volume = volumeFromSlider(nextPosition); }} /></div>
  </div>;
}
export function NowPlayingEq({ active }: { active: boolean }) {
  return (
    <span className={`now-playing-eq${active ? " active" : ""}`} aria-hidden="true">
      <i /><i /><i /><i />
    </span>
  );
}
