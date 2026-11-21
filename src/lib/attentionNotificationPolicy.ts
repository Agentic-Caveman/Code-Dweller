import type { AttentionRecord } from "../ipc/sessionAttention";

/** Popups are for a human decision that is not already on screen.
 * All ordinary terminal or status updates stay in the owning session. */
export function shouldNotifyAttention(record: AttentionRecord, ownerOpen: boolean): boolean {
  if (ownerOpen || record.readAt || record.resolvedAt) return false;
  return record.kind === "permissionRequired"
    || (record.kind === "workWaiting" && record.targetPanel === "ask_user");
}
