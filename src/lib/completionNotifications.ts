import {
  isPermissionGranted,
  onAction,
  sendNotification,
  type Options,
} from "@tauri-apps/plugin-notification";
import { WebviewWindow } from "@tauri-apps/api/webviewWindow";

export interface CompletionNotificationRecord {
  attentionId: string;
  sessionId: string;
  title: string;
  bodyPreview: string;
}

export interface CompletionNotificationAdapter {
  isPermissionGranted: () => Promise<boolean>;
  send: (options: Options) => void;
}

const sentCompletionIds = new Set<string>();
const MAX_NOTIFICATION_BODY_CHARS = 240;

const defaultAdapter: CompletionNotificationAdapter = {
  isPermissionGranted,
  send: sendNotification,
};

export function resetCompletionNotificationState() {
  sentCompletionIds.clear();
}

export async function notifyCompletion(
  record: CompletionNotificationRecord,
  adapter: CompletionNotificationAdapter = defaultAdapter,
): Promise<boolean> {
  const completionId = record.attentionId.trim();
  const sessionId = record.sessionId.trim();
  if (!completionId || !sessionId || sentCompletionIds.has(completionId)) return false;
  try {
    if (!(await adapter.isPermissionGranted())) return false;
    adapter.send({
      title: record.title.trim() || "Code Dweller",
      body: record.bodyPreview.trim().slice(0, MAX_NOTIFICATION_BODY_CHARS),
      extra: { completionId, sessionId },
      autoCancel: true,
    });
    sentCompletionIds.add(completionId);
    return true;
  } catch {
    return false;
  }
}

export async function listenForCompletionNotificationActions(
  onOpen: (sessionId: string, completionId: string) => void,
): Promise<() => void> {
  try {
    const listener = await onAction((notification) => {
      const extra = notification.extra;
      if (!extra || typeof extra !== "object") return;
      const sessionId = typeof extra.sessionId === "string" ? extra.sessionId.trim() : "";
      const completionId = typeof extra.completionId === "string" ? extra.completionId.trim() : "";
      if (sessionId && completionId) onOpen(sessionId, completionId);
    });
    return () => {
      void listener.unregister();
    };
  } catch {
    return () => undefined;
  }
}

export async function focusMainWindow(): Promise<void> {
  const main = await WebviewWindow.getByLabel("main").catch(() => null);
  if (main) await main.setFocus().catch(() => undefined);
}
