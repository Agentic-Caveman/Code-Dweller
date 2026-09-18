import { useEffect, useState } from "react";
import {
  exactMessageTimestamp,
  formatMessageTimestamp,
  msUntilTimestampChanges,
} from "../../lib/messageTimestamp";

/**
 * One shared clock for every timestamp on screen.
 *
 * A per-message interval would mean dozens of timers in a long transcript, all
 * waking to redraw strings that mostly did not change. Subscribers share one
 * tick, and the tick is scheduled for the moment the soonest label actually
 * becomes stale rather than on a fixed cadence.
 */
const subscribers = new Set<() => void>();
let timer: ReturnType<typeof setTimeout> | null = null;
let nextWakeAt = Number.POSITIVE_INFINITY;

function scheduleWake(atMs: number) {
  if (!Number.isFinite(atMs) || atMs >= nextWakeAt) return;
  nextWakeAt = atMs;
  if (timer) clearTimeout(timer);
  const delay = Math.max(250, atMs - Date.now());
  timer = setTimeout(() => {
    timer = null;
    nextWakeAt = Number.POSITIVE_INFINITY;
    for (const notify of subscribers) notify();
  }, delay);
}

export function MessageTimestamp({
  createdAtMs,
  className,
}: {
  createdAtMs?: number | null;
  className?: string;
}) {
  const [now, setNow] = useState(() => Date.now());

  useEffect(() => {
    if (!createdAtMs) return;
    const notify = () => setNow(Date.now());
    subscribers.add(notify);
    return () => {
      subscribers.delete(notify);
    };
  }, [createdAtMs]);

  useEffect(() => {
    if (!createdAtMs) return;
    const untilChange = msUntilTimestampChanges(createdAtMs, now);
    if (Number.isFinite(untilChange)) scheduleWake(now + untilChange);
  }, [createdAtMs, now]);

  if (!createdAtMs) return null;
  const label = formatMessageTimestamp(createdAtMs, now);
  if (!label) return null;
  return (
    <time
      dateTime={new Date(createdAtMs).toISOString()}
      // The short label is the readable one; the exact local time is one hover
      // away rather than crowding every row.
      title={exactMessageTimestamp(createdAtMs)}
      className={className}
    >
      {label}
    </time>
  );
}
