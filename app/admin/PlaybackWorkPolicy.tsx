"use client";

import { useEffect, useState } from "react";
import { API_BASE } from "../lib/media";
import { authFetch } from "../lib/auth";
import type { PlaybackThrottle } from "./types";

export function PlaybackWorkPolicy() {
  const [settings, setSettings] = useState<PlaybackThrottle | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  const url = `${API_BASE}/api/admin/playback-throttle`;

  useEffect(() => {
    const controller = new AbortController();
    void authFetch(url, { signal: controller.signal }).then(async (response) => {
      if (!response.ok) throw new Error();
      const data = await response.json() as { settings: PlaybackThrottle };
      if (!controller.signal.aborted) setSettings(data.settings);
    }).catch(() => {
      if (!controller.signal.aborted) setError("Could not load the playback work policy.");
    });
    return () => controller.abort();
  }, [url]);

  const saveMode = async (mode: PlaybackThrottle["mode"]) => {
    if (!settings) return;
    setSaving(true);
    setError("");
    try {
      const response = await authFetch(url, {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ ...settings, mode }),
      });
      if (!response.ok) throw new Error();
      setSettings(await response.json() as PlaybackThrottle);
    } catch {
      setError("Could not save the playback work policy.");
    } finally {
      setSaving(false);
    }
  };

  return <div className="mb-3 flex flex-wrap items-center gap-2 text-sm">
    {settings && <label className="flex flex-wrap items-center gap-2">
      <span>Background work during playback</span>
      <select className="rounded-md border border-[#343a42] bg-[#0d1115] px-2 py-1.5 text-[#e8ebed]"
        value={settings.mode} disabled={saving} onChange={(event) => void saveMode(event.target.value as PlaybackThrottle["mode"])}>
        <option value="pause">Pause media processing</option>
        <option value="limit">Limit speed</option>
        <option value="off">Run normally</option>
      </select>
    </label>}
    {error && <span role="status">{error}</span>}
  </div>;
}
