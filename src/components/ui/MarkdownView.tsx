import { memo } from "react";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { CodeBlock } from "./CodeBlock";

// PLAN-GATE-001: themed GFM markdown renderer for plan/summary artifacts.
// Fenced code blocks delegate to the existing Prism CodeBlock; everything else
// uses the app's CSS variables so artifacts match the glass theme. Memoized —
// remark re-parses the whole document on every render otherwise.
export const MarkdownView = memo(function MarkdownView({ markdown }: { markdown: string }) {
  return (
    <div className="markdown-view text-[13px] leading-relaxed text-[var(--text-primary)] [&_h1]:mt-4 [&_h1]:mb-2 [&_h1]:text-lg [&_h1]:font-semibold [&_h2]:mt-4 [&_h2]:mb-2 [&_h2]:text-base [&_h2]:font-semibold [&_h2]:text-[var(--accent-orange,#e8863c)] [&_h3]:mt-3 [&_h3]:mb-1.5 [&_h3]:text-sm [&_h3]:font-semibold [&_p]:my-2 [&_ul]:my-2 [&_ul]:list-disc [&_ul]:pl-5 [&_ol]:my-2 [&_ol]:list-decimal [&_ol]:pl-5 [&_li]:my-0.5 [&_blockquote]:my-2 [&_blockquote]:border-l-2 [&_blockquote]:border-[var(--glass-border)] [&_blockquote]:pl-3 [&_blockquote]:text-[var(--text-secondary)] [&_table]:my-2 [&_table]:w-full [&_table]:border-collapse [&_th]:border [&_th]:border-[var(--glass-border)] [&_th]:px-2 [&_th]:py-1 [&_th]:text-left [&_td]:border [&_td]:border-[var(--glass-border)] [&_td]:px-2 [&_td]:py-1 [&_a]:text-[var(--accent-blue)] [&_a]:underline [&_hr]:my-3 [&_hr]:border-[var(--glass-border)]">
      <ReactMarkdown
        remarkPlugins={[remarkGfm]}
        components={{
          code({ className, children, ...props }) {
            const match = /language-(\w+)/.exec(className ?? "");
            const text = String(children ?? "").replace(/\n$/, "");
            if (match || text.includes("\n")) {
              return (
                <div className="my-2 overflow-hidden rounded-md border border-[var(--glass-border)] bg-[rgba(12,12,14,0.6)] p-2">
                  <CodeBlock code={text} language={match?.[1] ?? "text"} showLineNumbers={false} />
                </div>
              );
            }
            return (
              <code
                className="mono rounded bg-[rgba(231,229,224,0.08)] px-1 py-0.5 text-[12px]"
                {...props}
              >
                {children}
              </code>
            );
          },
        }}
      >
        {markdown}
      </ReactMarkdown>
    </div>
  );
});
