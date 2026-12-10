import type { ToolTimeline } from "./toolTimeline";
import type { ChatTimelineMessage } from "../stores/chatHistoryStore";
import type { AgentRunEvidenceArtifact, RunEvidenceDisposition } from "../components/chat/AgentRunEvidenceCard";
import { pathsInScope, type DiffScope } from "./workspaceTreeModel";
import type { DiffCardItem } from "./turnEditEvidence";

export type DiffReviewTarget =
  | { kind: "turn"; timeline: ToolTimeline }
  | { kind: "run"; artifact: AgentRunEvidenceArtifact; disposition: RunEvidenceDisposition };

/** Retain only the clicked card's evidence identity, not the entire tool transcript. */
export function turnReviewTarget(timeline: ToolTimeline): DiffReviewTarget {
  return { kind: "turn", timeline: {
    ...timeline, host: { ...timeline.host },
    items: timeline.items.filter((item): item is DiffCardItem => item.kind === "diffCard").map(item => ({ ...item })),
  } };
}

/** Last Turn means the latest completed assistant turn, even if it edited nothing. */
export function latestTurnReview(messages: readonly ChatTimelineMessage[]): DiffReviewTarget | null {
  for (let i = messages.length - 1; i >= 0; i--) {
    const message = messages[i];
    if (message.role !== "assistant" || message.status === "streaming" || message.status === "notice") continue;
    return message.toolTimeline ? turnReviewTarget(message.toolTimeline) : null;
  }
  return null;
}

export function reviewTargetKey(target: DiffReviewTarget): string {
  return target.kind === "turn"
    ? JSON.stringify(["turn", target.timeline.host.messageId, target.timeline.host.requestId, target.timeline.items.map(item => item.kind === "diffCard" ? [item.id, item.evidenceId] : item.id)])
    : JSON.stringify(["run", target.artifact.runSessionId, target.artifact.correctionRound]);
}

export function reviewStats(target: DiffReviewTarget | null, scope: DiffScope = null): { added: number; removed: number } {
  const files: Array<{path: string; added: number; removed: number}> = target?.kind === "turn"
    ? target.timeline.items.filter((item): item is DiffCardItem => item.kind === "diffCard")
    : target?.kind === "run" ? target.artifact.files : [];
  return pathsInScope(files, scope).reduce((sum, item) => ({
    added: sum.added + item.added, removed: sum.removed + item.removed,
  }), { added: 0, removed: 0 });
}
