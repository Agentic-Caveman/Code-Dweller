import type { AssistantRenderSegmentRoll } from "./assistantRenderSegments";
import { rolledSegmentInsertIndex } from "./assistantRenderSegments";
import type { ChatTimelineMessage } from "../stores/chatHistoryStore";

export interface AssistantMessageSettlement {
  requestId: string;
  content: string;
  reasoningContent: string;
  status: "ready" | "stopped" | "error";
}

export function settleAssistantMessage(
  message: ChatTimelineMessage,
  settlement: AssistantMessageSettlement,
): ChatTimelineMessage {
  return {
    ...message,
    content: settlement.content,
    reasoningContent: settlement.reasoningContent,
    status: settlement.status,
    requestId: settlement.requestId,
    answerStarted: message.answerStarted || settlement.content.length > 0,
  };
}

export function settleAssistantMessageList(
  messages: ChatTimelineMessage[],
  messageId: string,
  settlement: AssistantMessageSettlement,
): ChatTimelineMessage[] {
  return messages.map((message) =>
    message.id === messageId
      ? settleAssistantMessage(message, settlement)
      : message,
  );
}

export function rollAttachedAssistantMessages(
  messages: ChatTimelineMessage[],
  roll: AssistantRenderSegmentRoll,
  priorContent: string,
  priorReasoningContent: string,
): ChatTimelineMessage[] {
  const priorFinalized = settleAssistantMessageList(
    messages,
    roll.hostMessageId,
    {
      requestId: roll.requestId,
      content: priorContent,
      reasoningContent: priorReasoningContent,
      status: "ready",
    },
  );
  const existingSegment = priorFinalized.find((message) => message.id === roll.segmentId);
  const withoutSegment = priorFinalized.filter((message) => message.id !== roll.segmentId);
  const insertionIndex = rolledSegmentInsertIndex(withoutSegment, roll.steerMessageIds);
  const segment: ChatTimelineMessage = existingSegment ?? {
    id: roll.segmentId,
    role: "assistant",
    content: "",
    reasoningContent: "",
    status: "streaming",
    requestId: roll.requestId,
    answerStarted: false,
    createdAt: Date.now(),
  };
  const next = [...withoutSegment];
  next.splice(insertionIndex, 0, {
    ...segment,
    // Re-running placement after a delayed transcript reconcile must never
    // resurrect a segment that onDone/onError (or a later roll) already
    // finalized while that reconcile was in flight.
    status: existingSegment?.status ?? "streaming",
    requestId: roll.requestId,
  });
  return next;
}
