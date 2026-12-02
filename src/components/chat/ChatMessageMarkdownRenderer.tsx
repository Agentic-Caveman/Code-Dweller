import {
  memo,
  createContext,
  useContext,
  useCallback,
  useMemo,
  useState,
  isValidElement,
  type ComponentPropsWithoutRef,
  type MouseEvent as ReactMouseEvent,
  type ReactNode,
} from "react";
import { Streamdown, defaultRemarkPlugins } from "streamdown";
import { REHYPE_PLUGINS } from "../../lib/streamdownRehypePlugins";
import { remarkSuppressToolOutput } from "../../lib/remarkSuppressToolOutput";
import { remarkStripEvidenceIndex } from "../../lib/remarkStripEvidenceIndex";
import { streamdownCodePlugin } from "../../lib/streamdownCodePlugin";
import { remarkLabelDiagnosticOutput } from "../../lib/remarkLabelDiagnosticOutput";
import type { AgentRunSource } from "../../ipc/agentRuns";
import { openPanelDocked } from "../../panels/panelController";
import { openAgentRunSource } from "../../lib/openAgentRunSource";
import { CITATION_BASE_ORIGIN, parseSourceReference } from "../../lib/sourceReference";
import { useChatHistoryStoreForSurface } from "../../stores/chatHistoryContext";
import { deliverableFromPath, isHtmlDeliverable, repairVaultedDocumentLinksForDisplay } from "../../lib/deliverableArtifacts";
import { planProjectionForSession, usePlanArtifactStore } from "../../stores/planArtifactStore";
import { requestBrowserLocalOpen } from "../../lib/browserLocalOpen";
import { openCodeSurface } from "../../lib/openWorkspaceSurface";
import { authorizedSourcePath } from "../../lib/sourceFileActions";
import { citationSelectionMarkdown } from "../../lib/citationSelectionClipboard";
import { CavemanCodeBlock } from "./CavemanCodeBlock";

export interface ChatMessageMarkdownProps {
  content: string;
  streaming: boolean;
}

const PLUGINS = { code: streamdownCodePlugin };
const SourceLinkContext = createContext(false);
function sourceLabelText(node: ReactNode): string {
  if (typeof node === "string" || typeof node === "number") return String(node);
  if (Array.isArray(node)) return node.map(sourceLabelText).join("");
  if (isValidElement<{ children?: ReactNode }>(node)) return sourceLabelText(node.props.children);
  return "";
}
function sourceCopyKey(href: string, label: string): string {
  const reference = parseSourceReference(href);
  return JSON.stringify([
    reference?.path ?? reference?.url ?? href,
    reference?.lineStart ?? null,
    label.replace(/^`|`$/g, "").trim(),
  ]);
}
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
  remarkLabelDiagnosticOutput,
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
  const [resolvedTitles, setResolvedTitles] = useState<Record<string, string>>({});
  const createdPaths = usePlanArtifactStore((state) => planProjectionForSession(state, sessionId).createdPaths);
  const renderedContent = useMemo(
    () => repairVaultedDocumentLinksForDisplay(content, createdPaths),
    [content, createdPaths],
  );
  // Streamdown's URL hardening encodes slashes and rewrites :line suffixes to
  // #L... . Keep the original authored Markdown for selection-copy rather than
  // trying to reverse those lossy transformations from the rendered href.
  const authoredLinks = useMemo(() => {
    const links = new Map<string, string>();
    for (const match of content.matchAll(/\[([^\]]+)\]\(([^\s)]+)\)/g)) {
      const [, label, href] = match;
      links.set(sourceCopyKey(href, label), match[0]);
    }
    return links;
  }, [content]);
  // Models sometimes use a short inline filename and later cite the same
  // file with its exact location. Only connect the short label when there is
  // ONE unique explicit citation in this message; never guess by basename.
  const explicitFileByName = useMemo(() => {
    const matches = new Map<string, string | null>();
    for (const [, , href] of content.matchAll(/\[([^\]]+)\]\(([^\s)]+)\)/g)) {
      const source = parseSourceReference(href);
      if (!source?.path) continue;
      const name = source.path.split(/[\\/]/).pop()?.toLowerCase();
      if (!name) continue;
      const previous = matches.get(name);
      if (previous !== undefined && previous !== source.path) matches.set(name, null);
      else if (previous === undefined) matches.set(name, source.path);
    }
    return matches;
  }, [content]);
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
  const onSourceHover = useCallback((href: string) => {
    const reference = parseSourceReference(href);
    if (!reference?.path || !sessionId || resolvedTitles[href]) return;
    void authorizedSourcePath(href, sessionId).then(
      ({ absolute }) => setResolvedTitles((previous) => ({ ...previous, [href]: absolute })),
      () => { /* A missing/foreign path retains the original citation tooltip. */ },
    );
  }, [resolvedTitles, sessionId]);
  const components = useMemo(() => ({
    // Streamdown marks fenced code via the enclosing <pre> (data-block).
    // Render those with the same Shiki-powered surface as OpenUI, while
    // preserving the dedicated inlineCode citation behavior below.
    code({ children, className, ...props }: ComponentPropsWithoutRef<"code"> & { "data-block"?: boolean }) {
      if ("data-block" in props) {
        const language = /(?:^|\s)language-([\w-]+)/.exec(className ?? "")?.[1] ?? "text";
        return <CavemanCodeBlock language={language} codeString={String(children ?? "")} />;
      }
      return <code className={className} {...props}>{children}</code>;
    },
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
          onMouseEnter={href ? () => onSourceHover(href) : undefined}
          title={href ? (resolvedTitles[href] ?? parseSourceReference(href)?.path ?? href) : undefined}
          data-context-session-id={href ? sessionId ?? undefined : undefined}
          data-source-markdown={href ? (authoredLinks.get(sourceCopyKey(href, sourceLabelText(children))) ??
            `[${sourceLabelText(children)}](${href.startsWith(CITATION_BASE_ORIGIN) ? href.slice(CITATION_BASE_ORIGIN.length).replace(/^\//, "") : href})`) : undefined}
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
      // parseSourceReference also parses explicit Markdown links, where an
      // unfamiliar extension can be a genuine filename. Inline code is much
      // less specific: `z.object` and `Callout.description` are expressions,
      // not evidence that a file exists. Link a bare inline token only when
      // it has a recognizable file extension/name or a unique explicit
      // citation elsewhere in this SAME message.
      const inlineLooksLikeFile = Boolean(reference?.path && (
        /[\\/]/.test(reference.path)
        || /\.(?:ts|tsx|js|jsx|mjs|cjs|css|scss|less|html|htm|md|mdx|txt|json|jsonl|yaml|yml|toml|xml|svg|rs|py|go|java|kt|kts|c|h|cc|cpp|hpp|cs|swift|sql|sh|bash|ps1|bat|cmd|log|env|ini|conf|config|pdf|docx|xlsx|pptx|svelte|vue|astro)$/i.test(reference.path)
        || /^(?:Makefile|Dockerfile|LICENSE|README)(?:\.[\w-]+)?$/i.test(reference.path)
        || explicitFileByName.get(reference.path.toLowerCase())
      ));
      const resolvedPath = reference?.path && !/[\\/]/.test(reference.path)
        ? explicitFileByName.get(reference.path.toLowerCase()) || reference.path
        : reference?.path;
      // Inline paths are actionable without rewriting the transcript into a
      // citation link, so Workspace/Sources stays reserved for explicit cites.
      if (inlineLooksLikeFile && sessionId && !insideLink) {
        return (
          <a
            href="#"
            onClick={(event) => {
              event.preventDefault();
              handleSourceLink(resolvedPath ?? value);
            }}
            onMouseEnter={() => onSourceHover(resolvedPath ?? value)}
            title={resolvedTitles[resolvedPath ?? value] ?? resolvedPath}
            data-source-reference-path={resolvedPath}
            data-context-session-id={sessionId}
            data-source-markdown={`\`${value}\``}
            className="rounded-control bg-[rgba(231,229,224,0.08)] px-1 py-0.5 text-[0.94em] text-[var(--mode-accent)] underline decoration-[rgba(var(--mode-accent-rgb),0.45)] underline-offset-2 hover:decoration-current"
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
  }), [authoredLinks, explicitFileByName, handleSourceLink, onSourceHover, resolvedTitles, sessionId]);

  return (
    <>
    <div data-context-session-id={sessionId ?? ""} onCopyCapture={(event) => {
      const selection = window.getSelection();
      if (!selection?.anchorNode || !event.currentTarget.contains(selection.anchorNode)) return;
      const markdown = citationSelectionMarkdown(selection);
      if (!markdown) return;
      event.preventDefault();
      event.clipboardData.setData("text/plain", markdown);
    }}>
    <Streamdown
      tableMaxHeight={0}
      plugins={PLUGINS}
      remarkPlugins={REMARK_PLUGINS}
      rehypePlugins={REHYPE_PLUGINS}
      isAnimating={streaming}
      parseIncompleteMarkdown
      className="chat-message-markdown dw-markdown-surface space-y-3 leading-relaxed text-[var(--text-primary)]"
      components={components}
    >
      {renderedContent || " "}
    </Streamdown>
    </div>
    </>
  );
});

export default ChatMessageMarkdownRenderer;
