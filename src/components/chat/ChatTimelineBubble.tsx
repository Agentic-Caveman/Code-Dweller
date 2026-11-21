import { lazy, Suspense, useEffect, useMemo, useRef, useState } from "react";
import { ChevronDown, Maximize2 } from "lucide-react";
import { ChatMessageMarkdown } from "./ChatMessageMarkdown";
import { ToolTimelineBlock, TurnDiffCards } from "./ToolTimelineBlock";
import { AgentRunEvidenceCard, type AgentRunEvidenceArtifact, type RunEvidenceDisposition } from "./AgentRunEvidenceCard";
import type { ToolTimeline } from "../../lib/toolTimeline";
import { modeExperiencePolicy } from "../../lib/interactionModePolicy";
import type { InteractionMode } from "../../stores/chatHistoryStore";
import type { ActionEvent } from "@openuidev/react-lang";
import { hasCavemanOpenUI } from "../../lib/cavemanOpenUIRequest";

const CavemanGeneratedOpenUI = lazy(() => import("./CavemanGeneratedOpenUI")
  .then((module) => ({ default: module.CavemanGeneratedOpenUI })));

export type ChatTimelineBubblePart =
  | { kind: "reasoning"; id: string; content: string }
  | { kind: "tools"; id: string; timeline: ToolTimeline; answerStarted?: boolean }
  | { kind: "markdown"; id: string; content: string }
  | { kind: "diffs"; id: string; timeline: ToolTimeline }
  | { kind: "evidence"; id: string; artifact: AgentRunEvidenceArtifact };

function ReasoningBlock({
  content,
  streaming,
  onExpand,
}: {
  content: string;
  streaming: boolean;
  onExpand?: (content: string) => void;
}) {
  const [open, setOpen] = useState(streaming);
  const wasStreamingRef = useRef(streaming);

  useEffect(() => {
    if (streaming) {
      wasStreamingRef.current = true;
      setOpen(true);
    } else if (wasStreamingRef.current) {
      wasStreamingRef.current = false;
      setOpen(false);
    }
  }, [streaming]);

  return (
    <div
      data-chat-reasoning-block
      // A disclosure, not a card. This was a bordered, tinted box wrapping a
      // one-word label, which gave a piece of chrome the same visual rank as
      // the answer beneath it — and when collapsed it left an empty box on
      // screen saying nothing. The open body carries a rule instead, so the
      // reasoning is bounded while it is showing and leaves no trace when it
      // is not.
      className="mb-2"
    >
      <div className="mono flex w-full items-center text-meta font-semibold uppercase tracking-[1px] text-[var(--mode-accent)]">
        <button
          type="button"
          data-chat-reasoning-toggle
          aria-expanded={open}
          onClick={() => setOpen((value) => {
            return !value;
          })}
          className="flex min-w-0 flex-1 items-center gap-2 py-1.5 text-left"
        >
          <ChevronDown size={11} className={`transition-transform ${open ? "" : "-rotate-90"}`} />
          <span>Reasoning</span>
          {streaming && <span className="text-[var(--text-muted)]">thinking…</span>}
        </button>
        {onExpand && (
          <button
            type="button"
            data-chat-reasoning-expand
            title="Expand reasoning"
            aria-label="Expand reasoning"
            onClick={() => onExpand(content)}
            className="flex h-6 w-6 shrink-0 items-center justify-center text-[var(--text-muted)] transition hover:text-[var(--mode-accent)]"
          >
            <Maximize2 size={12} />
          </button>
        )}
      </div>
      {open && (
        <div
          data-chat-reasoning-scroll
          className="whitespace-pre-wrap break-words border-l border-[rgba(var(--mode-accent-rgb),0.28)] pl-3 text-body leading-[1.6] text-[var(--text-secondary)]"
        >
          {content}
        </div>
      )}
    </div>
  );
}

/**
 * Store-free assistant-turn presentation used by main chat and task activity.
 * `onExpandReasoning` is injected rather than reaching for the center-stage
 * store directly, so this stays renderable without any store wired up.
 */
export function ChatTimelineBubble({
  parts,
  streaming,
  empty,
  onExpandReasoning,
  interactionMode,
  runName,
  runDisposition,
  onOpenUIAction,
  openUIState,
  onOpenUIStateChange,
  openUISessionId,
  openUIMessageId,
}: {
  parts: ChatTimelineBubblePart[];
  streaming: boolean;
  empty?: string;
  onExpandReasoning?: (content: string) => void;
  /** The owning session's mode. Resolved into a presentation policy once,
   *  here, and handed to every renderer below — no leaf reads a store to
   *  invent its own. Omitted, the turn renders with full technical detail. */
  interactionMode?: InteractionMode;
  /** Resolves a delegated run id to its worker name for operational rows. */
  runName?: (runId: string) => string | null;
  /** Where a delegated run's changes stand, from the run projection. */
  runDisposition?: (runId: string) => RunEvidenceDisposition;
  onOpenUIAction?: (event: ActionEvent) => void;
  openUIState?: Record<string, Record<string, unknown>>;
  onOpenUIStateChange?: (blockIndex: number, state: Record<string, unknown>) => void;
  openUISessionId?: string | null;
  openUIMessageId?: string;
}) {
  const policy = modeExperiencePolicy(interactionMode);
  const toolContext = useMemo(
    () => ({ detail: policy.toolDetail, runName }),
    [policy.toolDetail, runName],
  );
  return (
    <div data-chat-timeline-bubble className="flex min-w-0 flex-col">
      {parts.map((part) => {
        if (part.kind === "reasoning") {
          return (
            <ReasoningBlock
              key={part.id}
              content={part.content}
              streaming={streaming}
              onExpand={onExpandReasoning}
            />
          );
        }
        if (part.kind === "tools") {
          return (
            <ToolTimelineBlock
              key={part.id}
              timeline={part.timeline}
              streaming={streaming}
              answerStarted={part.answerStarted}
              context={toolContext}
            />
          );
        }
        if (part.kind === "diffs") {
          return <TurnDiffCards key={part.id} timeline={part.timeline} streaming={streaming} detail={policy.diffDetail} />;
        }
        if (part.kind === "evidence") {
          return (
            <AgentRunEvidenceCard
              key={part.id}
              artifact={part.artifact}
              variant={policy.evidenceDetail}
              disposition={runDisposition?.(part.artifact.runSessionId) ?? null}
            />
          );
        }
        if ((interactionMode === "caveman" || interactionMode === "agentic") &&
            hasCavemanOpenUI(part.content)) {
          return (
            <Suspense key={part.id} fallback={
              <div role="status" className="py-2 text-ui text-[var(--text-muted)]">Building interactive interface…</div>
            }>
              <CavemanGeneratedOpenUI content={part.content} streaming={streaming} onAction={onOpenUIAction}
                initialState={openUIState} onStateChange={onOpenUIStateChange}
                sessionId={openUISessionId} messageId={openUIMessageId} />
            </Suspense>
          );
        }
        return <ChatMessageMarkdown key={part.id} content={part.content} streaming={streaming} />;
      })}
      {parts.length === 0 && empty ? <span className="text-body font-semibold text-[var(--text-muted)]">{empty}</span> : null}
      {streaming && (
        <span
          data-chat-stream-cursor="true"
          aria-hidden="true"
          className="ml-0.5 inline-block h-[1.05em] w-[0.55em] translate-y-[0.18em] select-none bg-[var(--mode-accent)] [animation:blink_1s_step-end_infinite]"
        />
      )}
    </div>
  );
}
