import {
  inferenceDetachedSnapshot,
  pendingDetachedGenerationHandles,
  retireDetachedGenerationHandle,
  type DetachedGenerationHandle,
  type InferenceDonePayload,
  type InferenceTokenPayload,
} from "../ipc/inference";
import { openSessionStore } from "../stores/chatHistoryStore";
import { useInferenceStreamStore } from "../stores/inferenceStreamStore";
import { useStreamingMessageStore } from "../stores/streamingMessageStore";
import { publishCompletedDocumentArtifacts, publishCompletedShellDocumentArtifacts } from "./completedDocumentDelivery";
import { planProjectionForSession, usePlanArtifactStore } from "../stores/planArtifactStore";
import { modeExperiencePolicy } from "./interactionModePolicy";

/** Exact sequence-based replay of the renderer-visible stream. Subscriptions
 * are registered BEFORE reading the Rust snapshot, preventing gaps across
 * the snapshot/live boundary. Duplicates are ignored by run-owned sequence. */
export function createDetachedTokenReplay(
  accept: (token: InferenceTokenPayload) => void,
) {
  let lastSeq = -1;
  let live = false;
  let buffered: InferenceTokenPayload[] = [];
  const acceptOnce = (token: InferenceTokenPayload) => {
    const seq = token.seq;
    if (typeof seq !== "number" || !Number.isFinite(seq) || seq <= lastSeq) return;
    lastSeq = seq;
    accept(token);
  };
  return {
    receive: (token: InferenceTokenPayload) => {
      if (!live) buffered.push(token);
      else acceptOnce(token);
    },
    replay: (tokens: InferenceTokenPayload[]) => {
      for (const token of [...tokens].sort((a, b) => (a.seq ?? 0) - (b.seq ?? 0))) acceptOnce(token);
      live = true;
      for (const token of buffered) acceptOnce(token);
      buffered = [];
    },
  };
}

const activeReattachments = new Set<string>();

/**
 * Recover detached Main-chat streams after a renderer reload in the SAME app
 * process. Application restart is different: the durable request marker
 * prevents replay, and the UI presents a stopped/inspection notice.
 *
 * This function does not initiate inference or re-run any tool.
 */
export async function reattachDetachedGenerationsAfterReload(isCancelled: () => boolean):
  Promise<() => void> {
  const detachFns: Array<() => void> = [];
  for (const handle of pendingDetachedGenerationHandles()) {
    if (isCancelled()) break;
    if (!handle.sessionId || !handle.hostMessageId || activeReattachments.has(handle.requestId)) continue;
    activeReattachments.add(handle.requestId);
    try {
      const cleanup = await reattachOne(handle, isCancelled);
      if (cleanup) detachFns.push(cleanup);
      else activeReattachments.delete(handle.requestId);
    } catch (error) {
      // Keep the durable handle and request ownership intact. A failure to
      // render cannot restart or cancel an already executing model/tool run.
      console.error("[inference] detached renderer reattachment failed", error);
      activeReattachments.delete(handle.requestId);
    }
  }
  return () => {
    for (const stop of detachFns) stop();
  };
}

async function reattachOne(
  handle: DetachedGenerationHandle,
  isCancelled: () => boolean,
): Promise<(() => void) | null> {
  const { requestId, sessionId, hostMessageId } = handle;
  if (!sessionId || !hostMessageId) return null;
  const existing = useInferenceStreamStore.getState().runsBySession[sessionId];
  if (existing) {
    // A React/HMR remount is NOT a WebView reload. The original renderer
    // already owns this stream, and attaching a second consumer would create
    // duplicate output or interfere with the legitimate request.
    return null;
  }
  const store = await openSessionStore(sessionId);
  if (isCancelled()) return null;
  const streaming = useStreamingMessageStore.getState();
  if (!streaming.hasStream(hostMessageId)) streaming.startStream(hostMessageId);
  const current = store.getState();
  store.setState({
    messages: current.messages.some((message) => message.id === hostMessageId)
      ? current.messages.map((message) =>
          message.id === hostMessageId ? { ...message, status: "streaming", requestId } : message,
        )
      : [...current.messages, {
          id: hostMessageId, role: "assistant" as const, content: "",
          status: "streaming" as const, requestId, createdAt: Date.now(),
        }],
    activeRequestId: requestId,
    activeAssistantMessageId: hostMessageId,
    isStreaming: true,
    liveRuns: {
      ...current.liveRuns,
      [sessionId]: { sessionId, requestId, assistantMessageId: hostMessageId },
    },
  });
  const replay = createDetachedTokenReplay((token) => {
    if (isCancelled()) return;
    const updated = useStreamingMessageStore.getState();
    if (token.kind === "streamReset") {
      updated.resetToCommittedBoundary(hostMessageId);
      return;
    }
    const snapshot = updated.getStreamSnapshot(hostMessageId);
    if (!snapshot) return;
    if (token.kind === "content") {
      updated.notify(hostMessageId, snapshot.content + token.token, snapshot.reasoningContent);
    } else if (token.kind === "reasoning") {
      updated.notify(hostMessageId, snapshot.content, snapshot.reasoningContent + token.token);
    }
  });
  let caughtUp = false;
  let replayTruncated = false;
  const awaitingTerminal: Array<{ kind: "done" | "error"; result?: InferenceDonePayload; error?: unknown }> = [];
  let finished = false;
  const finish = async (kind: "done" | "error", result?: InferenceDonePayload, error?: unknown) => {
    if (finished || isCancelled()) return;
    if (!caughtUp) {
      awaitingTerminal.push({ kind, result, error });
      return;
    }
    finished = true;
    const snapshot = useStreamingMessageStore.getState().getStreamSnapshot(hostMessageId);
    const content = snapshot?.content ?? "";
    const reasoningContent = snapshot?.reasoningContent ?? "";
    const current = store.getState();
    // A bounded replay may omit the beginning of the output. Never publish
    // its tail as a complete answer or pass it to the next model turn as if
    // it were the original text.
    const nextStatus = replayTruncated ? "stopped" as const
      : kind === "error" ? "error" as const : "ready" as const;
    store.setState({
      messages: current.messages.map((message) => message.id === hostMessageId
        ? {
            ...message, content, reasoningContent, status: nextStatus, requestId,
            ...(kind === "error" ? { error: String(error) } : {}),
            ...(replayTruncated ? {
              recordKind: "partialModelOutput" as const,
              recordNote: "Renderer recovered only a bounded tail of the original output. Not safe as a complete model-history turn.",
            } : {}),
            ...(!replayTruncated && result?.nativeToolTranscript
              ? { nativeToolTranscript: result.nativeToolTranscript }
              : {}),
            ...(result?.turnPerformance ? { turnPerformance: result.turnPerformance } : {}),
          }
        : message),
      isStreaming: false,
      activeRequestId: current.activeRequestId === requestId ? null : current.activeRequestId,
      activeAssistantMessageId:
        current.activeAssistantMessageId === hostMessageId ? null : current.activeAssistantMessageId,
      liveRuns: Object.fromEntries(
        Object.entries(current.liveRuns).filter(([owner, value]) =>
          owner !== sessionId || value.requestId !== requestId,
        ),
      ),
    });
    useStreamingMessageStore.getState().stopStream(hostMessageId);
    if (kind === "done" && !replayTruncated) {
      // A detached generation finishes outside chatHistoryStore.sendMessage.
      // Mirror its success-only artifact publication, including the durable
      // timeline evidence recovered from the session after a WebView reload.
      publishCompletedDocumentArtifacts(
        sessionId, store.getState().messages, content,
        modeExperiencePolicy(store.getState().interactionMode).artifactArrival,
      );
      await publishCompletedShellDocumentArtifacts(
        sessionId, store.getState().messages, content,
        modeExperiencePolicy(store.getState().interactionMode).artifactArrival,
        store.getState().workspaceRoot,
      );
      const paths = planProjectionForSession(usePlanArtifactStore.getState(), sessionId).createdPaths.slice(-64);
      if (paths.length) store.setState((state) => ({
        messages: state.messages.map((message) => message.id === hostMessageId
          ? { ...message, producedArtifactPaths: paths }
          : message),
      }));
    }
    try {
      await store.getState().saveCurrentSession({ ownerSessionId: sessionId });
      retireDetachedGenerationHandle(requestId);
    } catch (saveError) {
      console.error("[inference] recovered completion could not be saved", saveError);
      // Preserve the handle for retry/reconciliation, never falsely claim a
      // completed turn was durably saved when the revision check rejected it.
    }
  };
  await useInferenceStreamStore.getState().attachStream(sessionId, requestId, {
    hostMessageId,
    onToken: (token) => replay.receive(token),
    onDone: (result) => { void finish("done", result); },
    onError: (error) => { void finish("error", undefined, error.error); },
  });
  if (isCancelled()) {
    useInferenceStreamStore.getState().detachAttachedStream(sessionId, requestId);
    return null;
  }
  const snapshot = await inferenceDetachedSnapshot(handle);
  if (snapshot.state === "unknown") {
    // A full process restart invalidated the in-memory stream. No tool replay.
    useInferenceStreamStore.getState().detachAttachedStream(sessionId, requestId);
    store.getState().insertAssistantNotice(
      "An interrupted agent request needs review after the app restarted. Previously executed tools were not run again.",
      { variant: "panel" },
    );
    retireDetachedGenerationHandle(requestId);
    return null;
  }
  if (snapshot.truncated) {
    replayTruncated = true;
    store.getState().insertAssistantNotice(
      "The recovered stream exceeds the safe replay buffer. Its complete output cannot be reconstructed automatically. Review the saved execution records before continuing.",
      { variant: "panel" },
    );
  }
  replay.replay(snapshot.tokens);
  caughtUp = true;
  if (awaitingTerminal.length) {
    const terminal = awaitingTerminal[0];
    void finish(terminal.kind, terminal.result, terminal.error);
  } else if (snapshot.state.state === "completed") {
    void finish("done", snapshot.state.result);
  } else if (snapshot.state.state === "failed") {
    void finish("error", undefined, snapshot.state.error);
  }
  return () => {
    activeReattachments.delete(requestId);
    useInferenceStreamStore.getState().detachAttachedStream(sessionId, requestId);
  };
}
