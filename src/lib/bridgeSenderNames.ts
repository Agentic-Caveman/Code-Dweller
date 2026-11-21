import type { MessagingBridgeCard } from "../ipc/messaging";

/** Match the configured account spelling to the ID delivered by the bridge.
 * WhatsApp numbers may have a leading +; older configs may contain a bridge
 * prefix. Names are display metadata and never participate in admission. */
export function bridgeSenderName(
  bridgeName: string | undefined,
  senderId: string | undefined,
  bridges: readonly MessagingBridgeCard[],
): string | null {
  if (!bridgeName || !senderId) return null;
  const bridge = bridges.find((item) => item.id === bridgeName.toLowerCase());
  if (!bridge?.allowlistNames) return null;
  const bare = (value: string) => value.replace(new RegExp(`^${bridge.id}:`, "i"), "").replace(/^\+/, "");
  const match = bridge.allowlist.find((account) => bare(account) === bare(senderId));
  return match ? bridge.allowlistNames[match]?.trim() || null : null;
}
