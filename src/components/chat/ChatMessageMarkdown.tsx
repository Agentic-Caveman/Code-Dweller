import { lazy, memo, Suspense, useState, type MouseEvent } from "react";
import type { ChatMessageMarkdownProps } from "./ChatMessageMarkdownRenderer";
import { SharedImageViewer, type ViewedImage } from "./SharedImageViewer";

export type { ChatMessageMarkdownProps } from "./ChatMessageMarkdownRenderer";

const ChatMessageMarkdownRenderer = lazy(() => import("./ChatMessageMarkdownRenderer"));

/** Load the markdown/Shiki renderer only when assistant markdown is visible. */
export const ChatMessageMarkdown = memo(function ChatMessageMarkdown({
  content,
  streaming,
}: ChatMessageMarkdownProps) {
  const [viewer, setViewer] = useState<{ images: ViewedImage[]; index: number } | null>(null);
  const onImageClick = (event: MouseEvent<HTMLDivElement>) => {
    const image = (event.target as Element).closest?.("img") as HTMLImageElement | null;
    if (!image) return;
    const images = Array.from(event.currentTarget.querySelectorAll<HTMLImageElement>("img"))
      .filter((node) => /^(https?:|data:image\/)/i.test(node.currentSrc || node.src))
      .map((node) => ({ src: node.currentSrc || node.src, alt: node.alt }));
    const index = images.findIndex((item) => item.src === (image.currentSrc || image.src));
    if (index === -1) return;
    event.preventDefault();
    event.stopPropagation();
    setViewer({ images, index });
  };
  return (
    <div onClickCapture={onImageClick}>
    <Suspense
      fallback={
        <div className="chat-message-markdown whitespace-pre-wrap leading-relaxed text-[var(--text-primary)]">
          {content || " "}
        </div>
      }
    >
      <ChatMessageMarkdownRenderer content={content} streaming={streaming} />
    </Suspense>
    {viewer && <SharedImageViewer title="Message images" images={viewer.images}
      initialIndex={viewer.index} onClose={() => setViewer(null)} />}
    </div>
  );
});
