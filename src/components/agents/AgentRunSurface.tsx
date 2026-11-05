import { useEffect } from "react";
import { emit } from "@tauri-apps/api/event";
import { useFocusedSessionId } from "../../stores/surfaceFocusStore";
import { useAgentRunStore } from "../../stores/agentRunStore";
import { AgentRunRail } from "./AgentRunRail";

/**
 * Roster-only entry point. Opening a row asks the owning Main Agent workspace
 * to mount the Subagent's normal ChatSurface; this panel never renders chat.
 */
export function AgentRunSurface({ parentSessionId }: { parentSessionId?: string | null } = {}) {
  // The roster lists one session's runs. A workspace tile names the session it
  // belongs to, because two workspaces are on screen in dual session and the
  // unfocused one must not list its neighbour's runs; callers that name nothing
  // mean "whatever is on screen", which is the focused session.
  const focusedSessionId = useFocusedSessionId();
  const sessionId = parentSessionId !== undefined ? parentSessionId : focusedSessionId;
  const load = useAgentRunStore((state) => state.load);

  useEffect(() => {
    void load(sessionId ?? "");
  }, [load, sessionId]);

  if (!sessionId) return null;

  return (
    <AgentRunRail
      parentSessionId={sessionId}
      onOpenRun={(runId) => {
        void emit("workspace-open-subagent", { parentSessionId: sessionId, runId });
      }}
    />
  );
}
