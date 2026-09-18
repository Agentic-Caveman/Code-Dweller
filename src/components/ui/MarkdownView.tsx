import { lazy, memo, Suspense } from "react";

const MarkdownViewRenderer = lazy(() => import("./MarkdownViewRenderer"));

export const MarkdownView = memo(function MarkdownView({ markdown }: { markdown: string }) {
  return (
    <Suspense
      fallback={
        <div className="markdown-view whitespace-pre-wrap text-subhead leading-relaxed text-[var(--text-primary)]">
          {markdown}
        </div>
      }
    >
      <MarkdownViewRenderer markdown={markdown} />
    </Suspense>
  );
});
