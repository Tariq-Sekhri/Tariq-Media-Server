export type Poller = { wake: () => void; stop: () => void };

/**
 * Repeats `run`, waiting the number of milliseconds it returns. Nothing runs
 * while the page is hidden; showing it again, or calling `wake`, runs at once.
 */
export function startPolling(run: () => Promise<number>): Poller {
  let stopped = false;
  let running = false;
  let wakeRequested = false;
  let timer: number | undefined;
  const tick = async () => {
    window.clearTimeout(timer);
    if (stopped) return;
    if (running) {
      wakeRequested = true;
      return;
    }
    running = true;
    let delay: number;
    try {
      delay = await run();
    } catch {
      delay = 5_000;
    } finally {
      running = false;
    }
    if (stopped || document.visibilityState === "hidden") return;
    if (wakeRequested) delay = 0;
    wakeRequested = false;
    timer = window.setTimeout(() => void tick(), delay);
  };
  const onVisibility = () => {
    if (document.visibilityState === "visible") void tick();
    else window.clearTimeout(timer);
  };
  document.addEventListener("visibilitychange", onVisibility);
  if (document.visibilityState !== "hidden") void tick();
  return {
    wake: () => void tick(),
    stop: () => {
      stopped = true;
      window.clearTimeout(timer);
      document.removeEventListener("visibilitychange", onVisibility);
    },
  };
}

/** Returns `current` when `next` holds the same data, so React skips the render. */
export function keepIfEqual<T>(current: T, next: T): T {
  return JSON.stringify(current) === JSON.stringify(next) ? current : next;
}
