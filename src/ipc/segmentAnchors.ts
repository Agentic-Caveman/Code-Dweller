import { invoke } from "../diagnostics/transitionInstrumentation";

export const SEGMENT_ANCHOR_COMMANDS = {
  forSession: "segment_anchors_for_session",
} as const;

/** The bounded, validated Rust record used to hydrate a session's anchor rows. */
export interface PersistedSegmentAnchor {
  anchorId: string;
  sessionId?: string | null;
  requestId: string;
  runId: string;
  agentId?: string | null;
  route: string;
  createdAt: string;
  segmentIndex: number;
  toolCallCount: number;
  evidenceRefCount: number;
  contextPressureAtCreation: number;
  triggerReason: string;
  validationStatus: string;
}

export function segmentAnchorsForSession(sessionId: string): Promise<PersistedSegmentAnchor[]> {
  return invoke<PersistedSegmentAnchor[]>(SEGMENT_ANCHOR_COMMANDS.forSession, { sessionId });
}
