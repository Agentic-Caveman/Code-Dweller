import { FileText } from "lucide-react";
import type { ArtifactLinkDescriptor } from "../../lib/toolTimeline";
import { usePlanArtifactStore } from "../../stores/planArtifactStore";
import { useChatHistoryStoreForSurface } from "../../stores/chatHistoryContext";
import { uiModelActionSessionId } from "../../stores/chatHistoryStore";
import { openPanelDocked } from "../../panels/panelController";

/**
 * Generic inline chat artifact row shared by slash-plan and agentic workflow
 * plans. Same placement and interaction pattern; each target keeps its own
 * store and destination view.
 */
export function ChatArtifactLink({ descriptor }: { descriptor: ArtifactLinkDescriptor }) {
  const focusArtifact = usePlanArtifactStore((state) => state.focusArtifact);
  const chatStore = useChatHistoryStoreForSurface();
  const sessionId = chatStore(uiModelActionSessionId);
  const open = () => {
    // Dock/open the viewport (no-op if already docked), then ask it to switch
    // to the Artifacts tab and surface the current implementation plan.
    if (sessionId) void openPanelDocked("artifacts", sessionId);
    focusArtifact(sessionId);
  };
  const Icon = FileText;
  const detail = null;
  return (
    <button
      type="button"
      data-chat-artifact={descriptor.artifactType}
      data-plan-id={"planId" in descriptor ? descriptor.planId ?? "" : ""}
      onClick={open}
      // A reference, not a container: an icon, a weight and a colour, the way
      // a link reads. Boxing it made a one-line pointer look like a panel and
      // gave it the same rank as the things it points into.
      className="group flex min-w-0 items-center gap-2 self-start py-1 text-left"
    >
      <Icon size={13} className="shrink-0 text-[var(--mode-accent)]" />
      <span className="min-w-0 truncate text-body font-semibold text-[var(--mode-accent)] underline decoration-transparent underline-offset-2 transition group-hover:decoration-current">
        {descriptor.label}
      </span>
      {detail && (
        <span className="mono shrink-0 text-label text-[var(--text-muted)]">{detail}</span>
      )}
      <span className="mono shrink-0 text-label uppercase tracking-[0.6px] text-[var(--text-muted)] transition group-hover:text-[var(--text-secondary)]">
        {descriptor.artifactType === "workflow_plan" ? "Review plan" : "Open in Artifacts"}
      </span>
    </button>
  );
}
