import { lazy, memo, Suspense } from "react";

const MarkdownViewRenderer = lazy(() => import("./MarkdownViewRenderer"));

export const MarkdownView = memo(function MarkdownView({
  markdown,
  onSourceLink,
  huggingFaceRepo,
}: {
  markdown: string;
  huggingFaceRepo?: string;
  /** Optional host-owned link routing (e.g. Artifacts local file citations). */
  onSourceLink?: (href: string) => boolean;
}) {
  return (
    <Suspense
      fallback={
        <div className="markdown-view whitespace-pre-wrap text-subhead leading-relaxed text-[var(--text-primary)]">
          {markdown}
        </div>
      }
    >
      <MarkdownViewRenderer markdown={markdown} onSourceLink={onSourceLink} huggingFaceRepo={huggingFaceRepo} />
    </Suspense>
  );
});
