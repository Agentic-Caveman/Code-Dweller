import { memo, useMemo, useState, type ComponentPropsWithoutRef, type MouseEvent as ReactMouseEvent, type ReactNode } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { Streamdown, defaultRemarkPlugins } from "streamdown";
import { REHYPE_PLUGINS, huggingFaceRehypePlugins, resolveHuggingFaceLinkUrl } from "../../lib/streamdownRehypePlugins";
import { streamdownCodePlugin } from "../../lib/streamdownCodePlugin";
import { remarkLabelDiagnosticOutput } from "../../lib/remarkLabelDiagnosticOutput";

const PLUGINS = { code: streamdownCodePlugin };
const REMARK_PLUGINS = [...Object.values(defaultRemarkPlugins), remarkLabelDiagnosticOutput];

const MarkdownViewRenderer = memo(function MarkdownViewRenderer({
  markdown,
  onSourceLink,
  huggingFaceRepo,
}: {
  markdown: string;
  huggingFaceRepo?: string;
  onSourceLink?: (href: string) => boolean;
}) {
  const [linkError, setLinkError] = useState(false);
  function openModelCardLink(event: ReactMouseEvent<HTMLAnchorElement>, href: string | undefined) {
    event.preventDefault();
    event.stopPropagation();
    const url = href && huggingFaceRepo && resolveHuggingFaceLinkUrl(href, huggingFaceRepo);
    if (!url) return;
    setLinkError(false);
    void openUrl(url).catch(() => setLinkError(true));
  }
  const rehypePlugins = useMemo(() => huggingFaceRepo ? huggingFaceRehypePlugins(huggingFaceRepo) : REHYPE_PLUGINS, [huggingFaceRepo]);
  return (
    <div className="markdown-view text-subhead leading-relaxed text-[var(--text-primary)] [&_h1]:mt-4 [&_h1]:mb-2 [&_h1]:text-lg [&_h1]:font-semibold [&_h2]:mt-4 [&_h2]:mb-2 [&_h2]:text-base [&_h2]:font-semibold [&_h2]:text-[var(--accent-orange,#e8863c)] [&_h3]:mt-3 [&_h3]:mb-1.5 [&_h3]:text-sm [&_h3]:font-semibold [&_p]:my-2 [&_ul]:my-2 [&_ul]:list-disc [&_ul]:pl-5 [&_ol]:my-2 [&_ol]:list-decimal [&_ol]:pl-5 [&_li]:my-0.5 [&_blockquote]:my-2 [&_blockquote]:border-l-2 [&_blockquote]:border-[var(--glass-border)] [&_blockquote]:pl-3 [&_blockquote]:text-[var(--text-secondary)] [&_table]:my-2 [&_table]:w-full [&_table]:border-collapse [&_th]:border [&_th]:border-[var(--glass-border)] [&_th]:px-2 [&_th]:py-1 [&_th]:text-left [&_td]:border [&_td]:border-[var(--glass-border)] [&_td]:px-2 [&_td]:py-1 [&_a]:text-[var(--accent-blue)] [&_a]:underline [&_hr]:my-3 [&_hr]:border-[var(--glass-border)]">
      {huggingFaceRepo && linkError && <p role="alert" className="text-ui text-[var(--text-secondary)]">Could not open the link in your default browser.</p>}
      <Streamdown
        tableMaxHeight={0}
        plugins={PLUGINS}
        remarkPlugins={REMARK_PLUGINS}
        rehypePlugins={rehypePlugins}
        className="dw-markdown-surface"
        mode={huggingFaceRepo ? "static" : undefined}
        parseIncompleteMarkdown={!huggingFaceRepo}
        components={{
          a({ children, href, onClick: originalOnClick, ...props }: ComponentPropsWithoutRef<"a"> | Record<string, unknown>) {
            const linkHref = typeof href === "string" ? href : undefined;
            if (huggingFaceRepo) {
              const webHref = linkHref && resolveHuggingFaceLinkUrl(linkHref, huggingFaceRepo);
              return webHref ? (
                <a {...props} href={webHref} target="_blank" rel="noopener noreferrer"
                  onClick={(event: ReactMouseEvent<HTMLAnchorElement>) => openModelCardLink(event, webHref)}
                  onAuxClick={(event: ReactMouseEvent<HTMLAnchorElement>) => { if (event.button === 1) openModelCardLink(event, webHref); }}>
                  {children as ReactNode}
                </a>
              ) : <span>{children as ReactNode}</span>;
            }
            return (
              <a
                {...props}
                href={linkHref}
                onClick={(event: ReactMouseEvent<HTMLAnchorElement>) => {
                  if (linkHref && onSourceLink?.(linkHref)) {
                    event.preventDefault();
                    event.stopPropagation();
                    return;
                  }
                  if (typeof originalOnClick === "function") {
                    (originalOnClick as (event: ReactMouseEvent<HTMLAnchorElement>) => void)(event);
                  }
                }}
              >
                {children as ReactNode}
              </a>
            );
          },
          inlineCode({ children }) {
            return (
              <code className="mono rounded bg-[rgba(231,229,224,0.08)] px-1 py-0.5 text-[0.94em]">
                {children}
              </code>
            );
          },
        }}
      >
        {markdown}
      </Streamdown>
    </div>
  );
});

export default MarkdownViewRenderer;
