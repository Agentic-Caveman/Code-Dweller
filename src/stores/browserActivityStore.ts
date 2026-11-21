import { listen } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import { create } from "zustand";

export type BrowserActivity = {
  sessionId: string;
  activeCalls: number;
  used: boolean;
  lastError: string | null;
};

export type BrowserActivityStatus = "idle" | "active" | "used" | "error";

const USED_KEY = "codedweller.browser.session-use.v1";

function persistedUsage(): Record<string, true> {
  try {
    const stored = JSON.parse(window.localStorage.getItem(USED_KEY) ?? "{}");
    if (!stored || typeof stored !== "object" || Array.isArray(stored)) return {};
    return Object.fromEntries(Object.entries(stored).filter(([key, value]) => key && value === true)) as Record<string, true>;
  } catch { return {}; }
}

export function browserStatusFor(activity: BrowserActivity | undefined): BrowserActivityStatus {
  if (!activity) return "idle";
  if (activity.lastError) return "error";
  if (activity.activeCalls > 0) return "active";
  return activity.used ? "used" : "idle";
}

export function combinedBrowserStatus(activities: Iterable<BrowserActivity>): BrowserActivityStatus {
  let status: BrowserActivityStatus = "idle";
  for (const activity of activities) {
    const current = browserStatusFor(activity);
    if (current === "error") return "error";
    if (current === "active") status = "active";
    else if (current === "used" && status === "idle") status = "used";
  }
  return status;
}

type BrowserActivityStore = {
  bySession: Record<string, BrowserActivity>;
  record: (activity: BrowserActivity) => void;
  forget: (sessionId: string) => void;
};

export const useBrowserActivityStore = create<BrowserActivityStore>((set) => ({
  bySession: Object.fromEntries(Object.keys(persistedUsage()).map((sessionId) => [sessionId, {
    sessionId, activeCalls: 0, used: true, lastError: null,
  }])),
  record: (activity) => set((state) => {
    if (!activity.sessionId) return state;
    const existing = state.bySession[activity.sessionId];
    const next = { ...activity, used: activity.used || Boolean(existing?.used) };
    if (next.used && !existing?.used) {
      try {
        const persisted = persistedUsage();
        persisted[activity.sessionId] = true;
        window.localStorage.setItem(USED_KEY, JSON.stringify(persisted));
      } catch { /* Browsing works even when persistence is unavailable. */ }
    }
    return { bySession: { ...state.bySession, [activity.sessionId]: next } };
  }),
  forget: (sessionId) => set((state) => {
    if (!state.bySession[sessionId]) return state;
    const bySession = { ...state.bySession };
    delete bySession[sessionId];
    try {
      const persisted = persistedUsage();
      delete persisted[sessionId];
      window.localStorage.setItem(USED_KEY, JSON.stringify(persisted));
    } catch { /* The native browser owner is already deleted. */ }
    return { bySession };
  }),
}));

let subscribed = false;
export function ensureBrowserActivitySubscription(): void {
  if (subscribed || !(globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__) return;
  subscribed = true;
  void listen<BrowserActivity>("browser-activity-changed", ({ payload }) => {
    useBrowserActivityStore.getState().record(payload);
  }).then(() => invoke<BrowserActivity[]>("browser_activity_snapshot"))
    .then((snapshot) => {
      // Snapshot may have been taken before a concurrent live event: don't
      // overwrite an already observed browser status with an older record.
      for (const record of snapshot) {
        if (!useBrowserActivityStore.getState().bySession[record.sessionId]?.activeCalls) {
          useBrowserActivityStore.getState().record(record);
        }
      }
    }).catch(() => { subscribed = false; });
}
