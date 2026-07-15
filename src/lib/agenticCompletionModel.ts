import type { ChatTimelineMessage } from "../stores/chatHistoryStore";

export function appendAgenticCompletionMessage(
  messages: ChatTimelineMessage[],
  input: {
    taskId: string;
    hostMessageId: string | null;
    content: string;
    createId: () => string;
    now?: () => number;
  },
): { messages: ChatTimelineMessage[]; messageId: string | null } {
  const taskId = input.taskId.trim();
  const content = input.content.trim();
  if (!taskId || !content) return { messages, messageId: null };
  const requestId = `agentic-parent-${taskId}`;
  if (messages.some((message) => message.requestId === requestId)) {
    return { messages, messageId: null };
  }
  if (input.hostMessageId && !messages.some((message) => message.id === input.hostMessageId)) {
    return { messages, messageId: null };
  }
  const messageId = input.createId();
  return {
    messages: [
      ...messages,
      {
        id: messageId,
        role: "assistant",
        content,
        status: "ready",
        requestId,
        createdAt: (input.now ?? Date.now)(),
      },
    ],
    messageId,
  };
}
