import { describe, expect, it } from "bun:test";
import {
  exactMessageTimestamp,
  formatMessageTimestamp,
  msUntilTimestampChanges,
} from "./messageTimestamp";

/**
 * The stored value is absolute epoch milliseconds — the moment the person
 * pressed Enter. Everything here is a rendering of that one number, which is
 * why none of these strings is ever persisted.
 */
describe("message timestamps", () => {
  // A fixed local reference point so the expectations do not drift with the
  // machine clock. Constructed from local parts, because the contract is about
  // what the person sees in their own timezone.
  const now = new Date(2026, 8, 3, 15, 3, 0).getTime();

  it("reads as just now under a minute", () => {
    expect(formatMessageTimestamp(now - 1_000, now)).toBe("just now");
    expect(formatMessageTimestamp(now - 59_000, now)).toBe("just now");
  });

  it("counts minutes while recency is what matters", () => {
    expect(formatMessageTimestamp(now - 60_000, now)).toBe("1 minute ago");
    expect(formatMessageTimestamp(now - 7 * 60_000, now)).toBe("7 minutes ago");
  });

  it("switches to a clock time once the message is older than an hour", () => {
    const earlier = new Date(2026, 8, 3, 11, 20, 0).getTime();
    expect(formatMessageTimestamp(earlier, now)).toBe(
      new Intl.DateTimeFormat(undefined, { hour: "numeric", minute: "2-digit" }).format(
        new Date(earlier),
      ),
    );
  });

  it("names yesterday rather than showing a bare time", () => {
    const yesterday = new Date(2026, 8, 2, 15, 3, 0).getTime();
    expect(formatMessageTimestamp(yesterday, now)).toContain("Yesterday, ");
  });

  it("falls back to a full date once further back", () => {
    const older = new Date(2026, 7, 20, 15, 3, 0).getTime();
    const rendered = formatMessageTimestamp(older, now);
    expect(rendered).not.toContain("ago");
    expect(rendered).not.toContain("Yesterday");
    expect(rendered).toContain("2026");
  });

  it("always exposes the exact local timestamp for the tooltip", () => {
    const exact = exactMessageTimestamp(now - 7 * 60_000);
    expect(exact).toContain("2026");
    // The short label is relative; the exact one never is.
    expect(exact).not.toContain("ago");
  });

  it("reports when the label would next change, so one ticker can serve many", () => {
    // 30s old: becomes "1 minute ago" in another 30s.
    expect(msUntilTimestampChanges(now - 30_000, now)).toBe(30_000);
    // 90s old: ticks at the next whole minute.
    expect(msUntilTimestampChanges(now - 90_000, now)).toBe(30_000);
    // Past an hour the label is a fixed clock time and stops ticking, so a
    // shared ticker never needs to wake for it again.
    expect(msUntilTimestampChanges(now - 3 * 3_600_000, now)).toBe(Number.POSITIVE_INFINITY);
  });

  it("renders nothing for a missing or invalid stamp rather than a fake time", () => {
    expect(formatMessageTimestamp(0, now)).toBe("");
    expect(formatMessageTimestamp(Number.NaN, now)).toBe("");
    expect(exactMessageTimestamp(0)).toBe("");
  });
});
