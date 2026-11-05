import {
  memo,
  createContext,
  useContext,
  useCallback,
  useMemo,
  type ComponentPropsWithoutRef,
  type MouseEvent as ReactMouseEvent,
  type ReactNode,
} from "react";
import { Streamdown, defaultRemarkPlugins } from "streamdown";
import { REHYPE_PLUGINS } from "../../lib/streamdownRehypePlugins";
import { remarkSuppressToolOutput } from "../../lib/remarkSuppressToolOutput";
import { remarkStripEvidenceIndex } from "../../lib/remarkStripEvidenceIndex";
import { streamdownCodePlugin } from "../../lib/streamdownCodePlugin";
import type { AgentRunSource } from "../../ipc/agentRuns";
import { openPanelDocked } from "../../panels/panelController";
import { openAgentRunSource } from "../../lib/openAgentRunSource";
import { parseSourceReference } from "../../lib/sourceReference";
import { useChatHistoryStoreForSurface } from "../../stores/chatHistoryContext";
import { deliverableFromPath, isHtmlDeliverable } from "../../lib/deliverableArtifacts";
import { requestBrowserLocalOpen } from "../../lib/browserLocalOpen";
import { openCodeSurface } from "../../lib/openWorkspaceSurface";

export interface ChatMessageMarkdownProps {
  content: string;
  streaming: boolean;
}

const PLUGINS = { code: streamdownCodePlugin };
const SourceLinkContext = createContext(false);
/** APPEND to Streamdown's defaults, never replace them.
 *
 *  The `remarkPlugins` prop overwrites the default list outright -- Streamdown
 *  composes `[...cjkBefore, ...remarkPlugins, ...cjkAfter, math]`, with no merge
 *  of its own defaults. Passing just our plugin therefore switched off
 *  `remark-gfm`, and with it every GFM feature: tables, strikethrough, task
 *  lists and autolinks. A table the model emitted correctly came out as one
 *  run-on paragraph full of literal pipes, because without GFM those rows are
 *  just consecutive lines of a single CommonMark paragraph.
 *
 *  It also dropped `codeMeta`, the other default, which carries code-fence meta.
 *
 *  MarkdownViewRenderer never passed the prop, so tables always worked there --
 *  which is why this only ever showed up in chat. */
const REMARK_PLUGINS = [
  ...Object.values(defaultRemarkPlugins),
  remarkSuppressToolOutput,
  // Presentation-only: drop the model-facing §6.1 evidence index from what the
  // user sees. Model history keeps the index verbatim.
  remarkStripEvidenceIndex,
];

const ChatMessageMarkdownRenderer = memo(function ChatMessageMarkdownRenderer({
  content,
  streaming,
}: ChatMessageMarkdownProps) {
  const chatStore = useChatHistoryStoreForSurface();
  const sessionId = chatStore((state) => state.sessionId);
  const workspaceRoot = chatStore((state) => state.workspaceRoot);
  const resolveLocalPath = useCallback((path: string): string => {
    if (/^[A-Za-z]:[\\/]/.test(path) || /^\\\\/.test(path) || path.startsWith("/")) return path;
    if (!workspaceRoot) return path;
    return workspaceRoot.replace(/[\\/]$/, "") + "/" + path.replace(/^[\\/]/, "");
  }, [workspaceRoot]);
  const handleSourceLink = useCallback((href: string): boolean => {
    const reference = parseSourceReference(href);
    if (!reference || !sessionId) return false;
    if (reference.path && reference.lineStart === undefined) {
      const artifact = deliverableFromPath(reference.path);
      if (artifact && isHtmlDeliverable(artifact)) {
        requestBrowserLocalOpen(resolveLocalPath(reference.path), sessionId);
        void openPanelDocked("browser", sessionId).catch((error) =>
          console.error("[citation] failed to open HTML result:", error));
        return true;
      }
    }
    const source: AgentRunSource = {
      sourceId: `citation:${href}`,
      toolCallId: `citation:${href}`,
      toolName: "assistant_citation",
      sourceKind: reference.url ? "web" : "repository",
      label: href,
      sourcePath: reference.path ?? null,
      sourceUrl: reference.url ?? null,
      viewKind: "citation",
      lineStart: reference.lineStart ?? null,
      lineEnd: reference.lineEnd ?? null,
    };
    void openAgentRunSource(
      source,
      sessionId,
      workspaceRoot,
      openCodeSurface,
    ).catch((error) => console.error("[citation] failed to open source:", error));
    return true;
  }, [resolveLocalPath, sessionId, workspaceRoot]);
  const components = useMemo(() => ({
    a({ children, href, onClick: originalOnClick, ...props }: ComponentPropsWithoutRef<"a">) {
      const onClick = (event: ReactMouseEvent<HTMLAnchorElement>) => {
        if (href && handleSourceLink(href)) {
          event.preventDefault();
          return;
        }
        originalOnClick?.(event);
      };
      return (
        <a
          {...props}
          href={href}
          onClick={onClick}
          className="text-[var(--mode-accent)] underline hover:opacity-90"
          target="_blank"
          rel="noopener noreferrer"
        >
          <SourceLinkContext.Provider value={true}>{children}</SourceLinkContext.Provider>
        </a>
      );
    },
    inlineCode({ children }: { children?: ReactNode }) {
      const insideLink = useContext(SourceLinkContext);
      const value = typeof children === "string" ? children.trim() : "";
      const reference = value ? parseSourceReference(value) : null;
      // Inline paths are actionable without rewriting the transcript into a
      // citation link, so Workspace/Sources stays reserved for explicit cites.
      if (reference?.path && sessionId && !insideLink) {
        return (
          <a
            href="#"
            onClick={(event) => {
              event.preventDefault();
              handleSourceLink(value);
            }}
            className="rounded-control bg-[rgba(231,229,224,0.08)] px-1 py-0.5 text-[0.94em] text-[var(--mode-accent)] underline decoration-[rgba(var(--mode-accent-rgb),0.45)] underline-offset-2 hover:decoration-current"
            title={"Open " + value}
          >
            <code className="mono">{children}</code>
          </a>
        );
      }
      return (
        <code className="mono rounded-control bg-[rgba(231,229,224,0.08)] px-1 py-0.5 text-[0.94em]">
          {children}
        </code>
      );
    },
  }), [handleSourceLink]);

  return (
    <Streamdown
      plugins={PLUGINS}
      remarkPlugins={REMARK_PLUGINS}
      rehypePlugins={REHYPE_PLUGINS}
      isAnimating={streaming}
      parseIncompleteMarkdown
      className="chat-message-markdown space-y-3 leading-relaxed text-[var(--text-primary)]"
      components={components}
    >
      {content || " "}
    </Streamdown>
  );
});

export default ChatMessageMarkdownRenderer;
