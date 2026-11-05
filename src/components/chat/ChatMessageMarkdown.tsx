import { lazy, memo, Suspense } from "react";
import type { ChatMessageMarkdownProps } from "./ChatMessageMarkdownRenderer";

export type { ChatMessageMarkdownProps } from "./ChatMessageMarkdownRenderer";

const ChatMessageMarkdownRenderer = lazy(() => import("./ChatMessageMarkdownRenderer"));

/** Load the markdown/Shiki renderer only when assistant markdown is visible. */
export const ChatMessageMarkdown = memo(function ChatMessageMarkdown({
  content,
  streaming,
}: ChatMessageMarkdownProps) {
  return (
    <Suspense
      fallback={
        <div className="chat-message-markdown whitespace-pre-wrap leading-relaxed text-[var(--text-primary)]">
          {content || " "}
        </div>
      }
    >
      <ChatMessageMarkdownRenderer content={content} streaming={streaming} />
    </Suspense>
  );
});
