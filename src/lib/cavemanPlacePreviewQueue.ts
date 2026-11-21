import type { MapPlaceLocation, OpenPlaceDetails } from "./cavemanPlaceData";

const MAX_ATTEMPTS_PER_PLACE = 3;
const BETWEEN_PLACES_MS = 350;

export function placeRateLimitDelayMs(details: OpenPlaceDetails | null): number {
  const seconds = details?.retryAfterSeconds;
  // Missing Retry-After defaults to one minute, not an immediate retry.
  const duration = typeof seconds === "number" && Number.isFinite(seconds)
    ? seconds * 1000 : 60_000;
  return Math.max(10_000, Math.min(600_000, duration));
}

async function cancellableDelay(ms: number, signal: AbortSignal): Promise<boolean> {
  if (signal.aborted) return false;
  return new Promise<boolean>((resolve) => {
    const finish = (finished: boolean) => {
      clearTimeout(timer);
      signal.removeEventListener("abort", onAbort);
      resolve(finished);
    };
    const onAbort = () => finish(false);
    const timer = setTimeout(() => finish(true), ms);
    signal.addEventListener("abort", onAbort, { once: true });
    if (signal.aborted) onAbort();
  });
}

/**
 * One worker per mounted map, instead of two preview workers racing against
 * the *same* native Wikimedia gate. Retain failed entries and retry after the
 * provider cooldown. Never spin or retry indefinitely.
 */
export async function loadMapPlacePreviews(
  points: MapPlaceLocation[],
  fetchPreview: (point: MapPlaceLocation, refresh: boolean) => Promise<OpenPlaceDetails | null>,
  onResult: (index: number, details: OpenPlaceDetails | null, retryScheduled: boolean) => void,
  signal: AbortSignal,
  wait: (ms: number, signal: AbortSignal) => Promise<boolean> = cancellableDelay,
): Promise<void> {
  const queue = points.map((_, index) => ({ index, attempt: 1 }));
  let allowedAt = 0;
  let first = true;
  while (queue.length && !signal.aborted) {
    const next = queue.shift()!;
    const delay = Math.max(allowedAt - Date.now(), first ? 0 : BETWEEN_PLACES_MS);
    first = false;
    if (delay > 0 && !(await wait(delay, signal))) return;
    if (signal.aborted) return;
    const details = await fetchPreview(points[next.index]!, next.attempt > 1);
    if (signal.aborted) return;
    const limited = details?.status === "rate_limited";
    const willRetry = limited && next.attempt < MAX_ATTEMPTS_PER_PLACE;
    onResult(next.index, details, willRetry);
    if (willRetry) queue.push({ index: next.index, attempt: next.attempt + 1 });
    if (limited) allowedAt = Date.now() + placeRateLimitDelayMs(details);
  }
}
