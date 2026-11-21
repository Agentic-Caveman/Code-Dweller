import { describe, expect, test } from "vitest";
import { browserStatusFor, combinedBrowserStatus, type BrowserActivity } from "./browserActivityStore";

function activity(sessionId: string, activeCalls: number, used = true, lastError: string | null = null): BrowserActivity {
  return { sessionId, activeCalls, used, lastError };
}

describe("session-owned browser icon states", () => {
  test("neutral to green to amber, separately for each configured Pulse", () => {
    expect(browserStatusFor(undefined)).toBe("idle");
    expect(browserStatusFor(activity("pulse-1", 1))).toBe("active");
    expect(browserStatusFor(activity("pulse-1", 0))).toBe("used");
    expect(browserStatusFor(activity("pulse-2", 0, false))).toBe("idle");
    expect(combinedBrowserStatus([activity("pulse-1", 0), activity("pulse-2", 2)])).toBe("active");
  });

  test("unresolved browser-host failures take priority over previous use and active calls", () => {
    expect(browserStatusFor(activity("pulse-1", 0, true, "CapturePreview failed"))).toBe("error");
    expect(combinedBrowserStatus([activity("pulse-1", 3), activity("pulse-2", 0, true, "invalid HWND")])).toBe("error");
  });
});
