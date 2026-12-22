

export const formatBytes = (bytes: number | null | undefined) => {
  if (bytes === null || bytes === undefined) return "Unlimited";
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  const unit = Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), units.length - 1);
  return `${(bytes / 1024 ** unit).toFixed(unit >= 3 ? 1 : 0)} ${units[unit]}`;
};
export const formatRate = (bytes: number) => bytes > 0 ? `${formatBytes(bytes)}/s` : "Waiting";
export const formatEta = (seconds: number) => {
  if (!Number.isFinite(seconds) || seconds <= 0 || seconds >= 8_640_000) return "Calculating";
  const rounded = Math.ceil(seconds);
  const hours = Math.floor(rounded / 3600);
  const minutes = Math.floor((rounded % 3600) / 60);
  const remainder = rounded % 60;
  if (hours) return `${hours}h ${minutes}m`;
  if (minutes) return `${minutes}m ${remainder}s`;
  return `${remainder}s`;
};
export const estimateEtaFromProgress = (progress: number | null, startedAt: number, now: number): number | null => {
  if (progress == null || progress <= 0 || progress >= 1) return null;
  const elapsedSeconds = Math.max(0, now / 1000 - startedAt);
  if (elapsedSeconds < 5) return null;
  const estimate = Math.ceil(elapsedSeconds * (1 - progress) / progress);
  return Number.isFinite(estimate) && estimate > 0 && estimate < 8_640_000 ? estimate : null;
};
export const parseEtaSeconds = (eta: string): number | null => {
  if (!eta || typeof eta !== "string") return null;
  const str = eta.trim().toLowerCase();
  let total = 0;
  let matched = false;
  const dMatch = /(\d+)\s*d/.exec(str);
  if (dMatch) { total += parseInt(dMatch[1], 10) * 86400; matched = true; }
  const hMatch = /(\d+)\s*h/.exec(str);
  if (hMatch) { total += parseInt(hMatch[1], 10) * 3600; matched = true; }
  const mMatch = /(\d+)\s*m/.exec(str);
  if (mMatch) { total += parseInt(mMatch[1], 10) * 60; matched = true; }
  const sMatch = /(\d+)\s*s/.exec(str);
  if (sMatch) { total += parseInt(sMatch[1], 10); matched = true; }
  if (matched) return total;

  const colonParts = str.split(":").map((p) => parseInt(p, 10));
  if (colonParts.length === 3 && colonParts.every((n) => !isNaN(n))) {
    return colonParts[0] * 3600 + colonParts[1] * 60 + colonParts[2];
  }
  if (colonParts.length === 2 && colonParts.every((n) => !isNaN(n))) {
    return colonParts[0] * 60 + colonParts[1];
  }
  return null;
};
export const formatEstimatedCompletion = (etaSeconds: number | null | undefined, etaString: string | null | undefined): string | null => {
  let seconds = etaSeconds;
  if (seconds == null && etaString) {
    seconds = parseEtaSeconds(etaString);
  }
  if (seconds == null || seconds <= 0 || !Number.isFinite(seconds)) return null;
  const completionDate = new Date(Date.now() + seconds * 1000);
  return completionDate.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
};
export const formatAvgDownloadTime = (seconds: number | null | undefined): string | null => {
  if (seconds == null || seconds <= 0 || !Number.isFinite(seconds)) return null;
  if (seconds < 60) return `${Math.round(seconds)}s/item`;
  const mins = Math.floor(seconds / 60);
  const remSecs = Math.round(seconds % 60);
  if (seconds < 3600) return remSecs > 0 ? `${mins}m ${remSecs}s/item` : `${mins}m/item`;
  const hours = Math.floor(seconds / 3600);
  const remMins = Math.floor((seconds % 3600) / 60);
  return remMins > 0 ? `${hours}h ${remMins}m/item` : `${hours}h/item`;
};
export const formatDownloadSpeed = (speed: string | null | undefined): string | null => {
  if (!speed || speed === "NA") return null;
  const num = parseFloat(speed);
  if (!isNaN(num) && num > 0) return formatRate(num);
  return speed;
};
export const formatCreatedDate = (timestamp: number) => timestamp
  ? new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric", year: "numeric" }).format(new Date(timestamp * 1000))
  : "Unknown";
