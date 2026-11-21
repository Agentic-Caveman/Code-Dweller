import {
  planProjectionForSession,
  usePlanArtifactStore,
  type CompletedArtifactMessage,
} from "../stores/planArtifactStore";
import type { ArtifactArrival } from "./interactionModePolicy";
import { verifiedCompletedShellDocuments } from "./completedShellDocuments";

/**
 * The ordinary turn-finalizer and the detached-WebView reattachment path
 * must publish exactly the same file evidence and answer presentation.
 *
 * A WebView reload may miss earlier live toolExecuted events; the completed
 * session's tool timeline contains durable successful-write evidence.
 * Never derive a file identity from the model's prose alone.
 */
export function publishCompletedDocumentArtifacts(
  sessionId: string | null,
  messages: readonly CompletedArtifactMessage[],
  answer: string,
  arrival: ArtifactArrival,
): string[] {
  if (!sessionId || !answer.trim()) return [];
  const artifacts = usePlanArtifactStore.getState();
  artifacts.recordCompletedWriteEvidence(sessionId, messages);
  artifacts.recognizeAnswerDeliverables(sessionId, answer, arrival);
  return planProjectionForSession(usePlanArtifactStore.getState(), sessionId).createdPaths.slice(-64);
}

/** Shell redirections do not produce write_file events. Publish them only
 * AFTER Rust confirms the resolved document is readable for this session. */
export async function publishCompletedShellDocumentArtifacts(
  sessionId: string | null,
  messages: readonly CompletedArtifactMessage[],
  answer: string,
  arrival: ArtifactArrival,
  workspaceRoot: string | null,
  restored: boolean = false,
): Promise<string[]> {
  if (!sessionId || !answer.trim()) return [];
  const verified = await verifiedCompletedShellDocuments(sessionId, messages, workspaceRoot, answer);
  if (!verified.length) return [];
  const artifacts = usePlanArtifactStore.getState();
  artifacts.recordVerifiedDocumentPaths(sessionId, verified);
  if (restored) {
    // Rebuilding an older session must not suddenly pop up a pane that was
    // dismissed before the reload. It does make the documents clickable.
    artifacts.restoreCompletedDeliverables(sessionId, messages, arrival);
  } else {
    artifacts.recognizeAnswerDeliverables(sessionId, answer, arrival);
  }
  return planProjectionForSession(usePlanArtifactStore.getState(), sessionId).createdPaths.slice(-64);
}
