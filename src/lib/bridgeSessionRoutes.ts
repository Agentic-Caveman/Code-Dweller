import type { MessagingAgentInboundPayload } from "../ipc/messaging";

export function bridgeConversationKey(
  payload: Pick<MessagingAgentInboundPayload, "bridge" | "chatId"> & Partial<Pick<MessagingAgentInboundPayload, "senderId">>,
): string {
  return JSON.stringify([payload.bridge, payload.chatId, payload.senderId ?? null]);
}
