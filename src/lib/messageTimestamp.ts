/**
 * Rendering for a message's absolute creation time.
 *
 * The stored value is always absolute epoch milliseconds — the moment the
 * person pressed Enter. Relative phrasings are a rendering and never source
 * data: "7 minutes ago" is wrong the instant it is written down, and a
 * persisted one is wrong forever.
 *
 * For a parked message this is the SEND time, not the time a turn eventually
 * read it. The person sent it when they sent it; how long the agent took to
 * get to it is not part of when they said it.
 */

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;

function sameLocalDay(a: Date, b: Date): boolean {
  return (
    a.getFullYear() === b.getFullYear() &&
    a.getMonth() === b.getMonth() &&
    a.getDate() === b.getDate()
  );
}

function isPreviousLocalDay(value: Date, now: Date): boolean {
  const yesterday = new Date(now);
  yesterday.setDate(now.getDate() - 1);
  return sameLocalDay(value, yesterday);
}

const timeOnly = new Intl.DateTimeFormat(undefined, {
  hour: "numeric",
  minute: "2-digit",
});

const fullStamp = new Intl.DateTimeFormat(undefined, {
  month: "short",
  day: "numeric",
  year: "numeric",
  hour: "numeric",
  minute: "2-digit",
});

/**
 * The short label shown next to a message. Progressive: precise where
 * precision is useful, relative where recency is what matters.
 */
export function formatMessageTimestamp(createdAtMs: number, nowMs: number): string {
  if (!Number.isFinite(createdAtMs) || createdAtMs <= 0) return "";
  const elapsed = nowMs - createdAtMs;
  // Clock skew, or a message written moments ahead of this tick.
  if (elapsed < MINUTE) return "just now";
  const created = new Date(createdAtMs);
  const now = new Date(nowMs);
  if (elapsed < HOUR) {
    const minutes = Math.floor(elapsed / MINUTE);
    return `${minutes} minute${minutes === 1 ? "" : "s"} ago`;
  }
  if (sameLocalDay(created, now)) return timeOnly.format(created);
  if (isPreviousLocalDay(created, now)) return `Yesterday, ${timeOnly.format(created)}`;
  return fullStamp.format(created);
}

/** The exact local timestamp, for the title/tooltip behind the short label. */
export function exactMessageTimestamp(createdAtMs: number): string {
  if (!Number.isFinite(createdAtMs) || createdAtMs <= 0) return "";
  return fullStamp.format(new Date(createdAtMs));
}

/**
 * How long until this label would render differently.
 *
 * Lets one shared ticker wake only when something actually changes instead of
 * every message owning a timer that fires once a second to redraw the same
 * string.
 */
export function msUntilTimestampChanges(createdAtMs: number, nowMs: number): number {
  const elapsed = nowMs - createdAtMs;
  if (elapsed < MINUTE) return MINUTE - elapsed;
  if (elapsed < HOUR) return MINUTE - (elapsed % MINUTE);
  // Past an hour the label is a clock time or a date; it stops ticking.
  return Number.POSITIVE_INFINITY;
}
