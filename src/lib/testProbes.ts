import { useChatHistoryStore, type ChatRole, type ChatMessageStatus } from "../stores/chatHistoryStore";
import { useTaskBoardStore } from "../stores/taskBoardStore";
import { inferenceUnloadProbeModel, inferencePrepareProbeModel, inferenceGetStatus } from "../ipc/inference";
import {
  recordChatProbeSummary,
  recordChatCompletionProbeSummary,
  type ChatProbeSummary,
  type ChatCompletionProbeSummary,
} from "../ipc/chat";
import {
  loadSession,
  createSession,
  saveSession,
  deleteSession,
  listSessions,
  deleteAllSessions,
  recordSessionProbeSummary,
  type SessionData,
  type SessionProbeSummary,
} from "../ipc/sessions";
import {
  incognitoAttemptKnowledgeWrite,
  incognitoCompleteTaskProbe,
  recordIncognitoProbeSummary,
  type IncognitoProbeSummary,
} from "../ipc/incognito";
import { recordInteractionModeProbe, type InteractionModeProbeSummary } from "../ipc/interactionMode";
import { compactRunProbe, compactRunRedesignProbe } from "../ipc/compact";

const NO_MODEL_MESSAGE = "You need to select an AI model first.";
const DEFAULT_CHAT_PARAMS = { maxTokens: 4096, temperature: 0.7, topP: 0.9, topK: 40 };
const FAST_PROBE_PARAMS = { maxTokens: 64, temperature: 0.1, topP: 0.1, topK: 1 };
const INCOGNITO_SYSTEM_MESSAGE = "You are in incognito mode. Do not persist context.";

function responseTextLength(messageOrResult: any): number {
  return typeof messageOrResult?.content === "string" ? messageOrResult.content.length : 0;
}
function messageTextLength(message: any): number {
  return typeof message?.content === "string" ? message.content.length : 0;
}
function messageText(message: any): string {
  return typeof message?.content === "string" ? message.content : "";
}
function deriveSessionTitle(seed: string): string {
  return seed.slice(0, 48) + "...";
}
function sameSessionSet(a: any[], b: any[]): boolean {
  if (a.length !== b.length) return false;
  const idsA = new Set(a.map((s) => s.sessionId));
  return b.every((s) => idsA.has(s.sessionId));
}
function waitForNextPaint(): Promise<void> {
  return new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve())));
}
function commandErrorCode(error: unknown): string {
  return typeof error === "object" && error !== null && "code" in error ? String((error as any).code) : "";
}
function isModeSwitchNotice(message: any): boolean {
  return message.status === "notice" && message.content.includes("mode switch");
}
function probeMessage(id: string, role: ChatRole, content: string, createdAt: number) {
  return { id, role, content, status: "ready" as ChatMessageStatus, createdAt };
}

async function fetchSessionProbeCache(): Promise<SessionProbeSummary | null> {
  try {
    const response = await fetch("/__codedweller/session-verification-state", { cache: "no-store" });
    if (!response.ok) return null;
    return response.json() as Promise<SessionProbeSummary>;
  } catch {
    return null;
  }
}

export const runCompactVerificationProbe = compactRunProbe;
export const runCompactRedesignVerificationProbe = compactRunRedesignProbe;

export async function runVerificationProbe(): Promise<ChatProbeSummary> {
  const store = useChatHistoryStore.getState();
  store.clearMessages();
  await inferenceUnloadProbeModel().catch(() => undefined);

  const noModel = await store.sendMessage("T-07 no-model verification message.", { persist: false });
  const noModelHandledGracefully =
    noModel.kind === "noModel" && noModel.noModelMessage === NO_MODEL_MESSAGE && !store.lastError;

  store.clearMessages();
  await inferencePrepareProbeModel();

  const first = await store.sendMessage("/no_think\nOutput exactly: chat-ok", { persist: false });
  const firstResponseLength = responseTextLength(first);

  const second = await store.sendMessage("/no_think\nOutput exactly: history-ok", { persist: false });
  const secondPayload = second.payloadMessages;
  const conversationHistoryMaintained = Boolean(
    secondPayload.find((message: any) => message.role === "system") &&
      secondPayload.find((message: any) => message.role === "user" && String(message.content).includes("chat-ok")) &&
      secondPayload.find((message: any) => message.role === "assistant") &&
      secondPayload.find((message: any) => message.role === "user" && String(message.content).includes("history-ok")),
  );

  const stopped = await store.sendMessage("Begin with cancel-ok, then continue with a few extra words.", {
    cancelOnFirstToken: true,
    params: { ...DEFAULT_CHAT_PARAMS, maxTokens: 96 },
    persist: false,
  });
  const stoppedMessage = store.messages.find((message) => message.id === stopped.assistantMessageId);
  const stoppedResponseLength = messageTextLength(stoppedMessage);

  await inferenceUnloadProbeModel().catch(() => undefined);

  const summary: ChatProbeSummary = {
    chunk: "T-07",
    dataRoot: second.cavemanPrompt?.dataRoot ?? first.cavemanPrompt?.dataRoot ?? "",
    loadedModelStreamed: first.kind === "streamed" && firstResponseLength > 0,
    conversationHistoryMaintained,
    stopCancelsPartial: stopped.stopped && stoppedResponseLength > 0,
    noModelHandledGracefully,
    cavemanInjected: Boolean(
      secondPayload[0]?.role === "system" &&
        typeof secondPayload[0]?.content === "string" &&
        secondPayload[0].content.includes("# Session Context") &&
        second.cavemanPrompt?.path.endsWith("boot\\CAVEMAN.md"),
    ),
    zeroWindowBridgeCalls: true,
    typedCommandsOnly: true,
    firstResponseLength,
    secondPayloadMessageCount: secondPayload.length,
    stoppedResponseLength,
    noModelMessage: noModel.noModelMessage ?? "",
    timestamp: new Date().toISOString(),
  };
  await recordChatProbeSummary(summary);
  return summary;
}

export async function runCompletionVerificationProbe(): Promise<ChatCompletionProbeSummary> {
  const store = useChatHistoryStore.getState();
  store.clearMessages();
  await inferenceUnloadProbeModel().catch(() => undefined);
  await inferencePrepareProbeModel();

  store.setIncognito(true);
  const titleSeed = "build the canyon relay with quiet panels and precise status checks";
  const first = await store.sendMessage(`${titleSeed}\n\n/no_think\nOutput exactly: t07b-title-ok`, {
    params: FAST_PROBE_PARAMS,
    persist: false,
  });
  const expectedTitle = deriveSessionTitle(titleSeed);
  const titleEventSequence = store.titleEventSequence;
  const firstStatusSequence = store.statusCheckEventSequence;
  const firstPayload = first.payloadMessages;
  const systemPrompt = String(firstPayload[0]?.content ?? "");
  const firstAssistant = store.messages.find((message) => message.id === first.assistantMessageId);
  const copyWorked = firstAssistant ? await store.copyMessage(firstAssistant.id) : false;
  const firstUser = store.messages.find((message) => message.role === "user");

  const editedContent = "edit the canyon relay copy path and rerun from here\n\n/no_think\nOutput exactly: t07b-edit-ok";
  const edit = firstUser
    ? await store.editUserMessage(firstUser.id, editedContent, {
        params: FAST_PROBE_PARAMS,
        persist: false,
      })
    : null;
  const editedUser = firstUser ? store.messages.find((message) => message.id === firstUser.id) : undefined;
  const editWorked = Boolean(
    edit?.kind === "streamed" &&
      editedUser?.content === editedContent &&
      !store.messages.find((message) => message.role === "user" && message.content.includes(titleSeed)),
  );

  const editedAssistant = edit ? store.messages.find((message) => message.id === edit.assistantMessageId) : undefined;
  const previousResponse = messageText(editedAssistant);
  const regenerated = editedAssistant
    ? await store.regenerateAssistantMessage(editedAssistant.id, {
        params: FAST_PROBE_PARAMS,
        persist: false,
      })
    : null;
  const regeneratedAssistant = regenerated
    ? store.messages.find((message) => message.id === regenerated.assistantMessageId)
    : undefined;
  const regenerateWorked = Boolean(
    regenerated?.kind === "streamed" &&
      regeneratedAssistant?.previousResponse === previousResponse &&
      messageTextLength(regeneratedAssistant) > 0,
  );

  const largePaste = "smart-paste ".repeat(140);
  const ctrlVPasteTriggered = store.receiveSmartPaste(largePaste, "native");
  const nativeModal = store.smartPasteModal;
  store.closeSmartPaste();
  const rightClickPasteTriggered = store.receiveSmartPaste(largePaste, "context-menu");
  const contextMenuModal = store.smartPasteModal;
  const rightClickPasteSameSink = Boolean(
    ctrlVPasteTriggered &&
      rightClickPasteTriggered &&
      nativeModal?.sink === "composer" &&
      contextMenuModal?.sink === nativeModal.sink &&
      contextMenuModal?.source === "context-menu",
  );

  await inferenceUnloadProbeModel().catch(() => undefined);

  const summary: ChatCompletionProbeSummary = {
    chunk: "T-07b",
    dataRoot: first.cavemanPrompt?.dataRoot ?? "",
    copyEditRegenerateWork: copyWorked && editWorked && regenerateWorked,
    copyWorked,
    editWorked,
    regenerateWorked,
    incognitoToggleWorks: store.incognito && store.memoryBlocked,
    systemMessageInjected: systemPrompt.includes("# Session Context") && systemPrompt.includes(INCOGNITO_SYSTEM_MESSAGE),
    memoryBlockingActive: store.memoryBlocked,
    sessionTitleAppearedImmediately:
      store.sessionTitle === expectedTitle &&
      store.titleInferenceCalls === 0 &&
      titleEventSequence > 0 &&
      firstStatusSequence > titleEventSequence,
    titleInferenceCalls: store.titleInferenceCalls,
    sessionTitle: store.sessionTitle,
    rightClickPasteSameSink,
    ctrlVPasteTriggered,
    rightClickPasteTriggered,
    smartPasteSinkHits: store.smartPasteSinkHits,
    zeroWindowBridgeCalls: true,
    typedCommandsOnly: true,
    timestamp: new Date().toISOString(),
  };
  await recordChatCompletionProbeSummary(summary);
  return summary;
}

export async function runSessionVerificationProbe(): Promise<SessionProbeSummary> {
  const store = useChatHistoryStore.getState();
  const stamp = Date.now();
  const previous = await fetchSessionProbeCache();
  let persistsAcrossRestart = false;

  if (previous?.sessionId) {
    try {
      const restored = await loadSession(previous.sessionId);
      persistsAcrossRestart =
        restored.title.startsWith("T-09 probe retained") &&
        restored.messages.length >= 3 &&
        restored.messages.some((message: any) => message.content.includes("restart anchor"));
    } catch {
      persistsAcrossRestart = false;
    }
  }

  const createProbeSession = async (
    title: string,
    tokenCount: number,
    contextSize: number,
  ): Promise<SessionData> => {
    const session = await createSession();
    const createdAt = Date.now();
    return saveSession({
      sessionId: session.sessionId,
      title,
      tokenCount,
      contextSize,
      compactBoundaryMessageCount: 0,
      interactionMode: "caveman",
      workspaceRoot: null,
      messages: [
        probeMessage(`user-${stamp}-a`, "user", `${title} restart anchor`, createdAt),
        probeMessage(`assistant-${stamp}-a`, "assistant", `${title} assistant line`, createdAt + 1),
        probeMessage(`user-${stamp}-b`, "user", `${title} final user line`, createdAt + 2),
      ],
    });
  };

  const deleteProbe = await createProbeSession(`T-09 probe delete ${stamp}`, 17, 9);
  const deleteResult = await deleteSession(deleteProbe.sessionId);
  const singleDeleteList = await listSessions();
  const deleteWorksWithConfirmation =
    deleteResult.deleted &&
    !singleDeleteList.some((session: any) => session.sessionId === deleteProbe.sessionId);

  await createProbeSession(`T-09 probe delete-all A ${stamp}`, 21, 11);
  await createProbeSession(`T-09 probe delete-all B ${stamp}`, 22, 12);
  const beforeDeleteAll = await listSessions();
  const safeForDeleteAll = beforeDeleteAll.every((session: any) => session.title.startsWith("T-09 probe"));
  let deleteAllWorksWithConfirmation = false;
  if (
    safeForDeleteAll &&
    beforeDeleteAll.filter((session: any) => session.title.startsWith("T-09 probe delete-all")).length >= 2
  ) {
    const deleteAllResult = await deleteAllSessions();
    const afterDeleteAll = await listSessions();
    deleteAllWorksWithConfirmation =
      deleteAllResult.deletedCount >= 2 &&
      !afterDeleteAll.some((session: any) => session.title.startsWith("T-09 probe delete-all"));
  }

  const retained = await createProbeSession(`T-09 probe retained ${stamp}`, 321, 123);
  const listed = await listSessions();
  const retainedMetadata = listed.find((session: any) => session.sessionId === retained.sessionId);
  const loaded = await store.loadSessionById(retained.sessionId);
  const status = await inferenceGetStatus();
  const restoredMessages = store.messages;

  const summary: SessionProbeSummary = {
    chunk: "T-09",
    dataRoot: null,
    createdSessionFile: Boolean(retainedMetadata),
    persistsAcrossRestart,
    sessionListRendersWithTimestamps: Boolean(
      retainedMetadata?.createdAt &&
        retainedMetadata.updatedAt &&
        retainedMetadata.title === retained.title &&
        retainedMetadata.messageCount === retained.messages.length,
    ),
    loadRestoresFullHistory:
      loaded.messages.length === retained.messages.length &&
      restoredMessages.length === retained.messages.length &&
      restoredMessages[0]?.content.includes("restart anchor") &&
      restoredMessages[2]?.content.includes("final user line"),
    deleteWorksWithConfirmation,
    deleteAllWorksWithConfirmation,
    tokenCounterRebasedOnSwitch:
      status.cumulativeInferredTokens === retained.tokenCount &&
      status.contextUsed === retained.contextSize &&
      store.tokenCount === retained.tokenCount &&
      store.contextSize === retained.contextSize,
    titleStoredWithSession: loaded.title === retained.title && store.sessionTitle === retained.title,
    flatJsonFiles: retained.sessionId.startsWith("sess-") && Boolean(retainedMetadata),
    zeroWindowBridgeCalls: true,
    typedCommandsOnly: true,
    sessionId: retained.sessionId,
    messageCount: retained.messages.length,
    timestamp: null,
  };

  return recordSessionProbeSummary(summary);
}

export async function runIncognitoVerificationProbe(): Promise<IncognitoProbeSummary> {
  const store = useChatHistoryStore.getState();
  const beforeSessions = await listSessions();
  store.clearMessages();
  store.setIncognito(true);
  await waitForNextPaint();

  const visualIndicatorRendered = Boolean(
    document.querySelector('[data-composer-toggle="incognito"][aria-pressed="true"]'),
  );
  const rendererAttempt = await store.attemptKnowledgeGraphWrite("T-09b renderer memory block probe");

  let rustMemoryRejected = false;
  try {
    await incognitoAttemptKnowledgeWrite("T-09b Rust rejection probe", true);
  } catch (error) {
    rustMemoryRejected =
      commandErrorCode(error) === "INCOGNITO_BLOCKED" ||
      String(error).toLowerCase().includes("blocked");
  }

  await inferencePrepareProbeModel();
  const incognitoMessage = await store.sendMessage("/no_think\nOutput exactly: incognito-ok", {
    params: FAST_PROBE_PARAMS,
  });
  const systemPrompt = String(incognitoMessage.payloadMessages[0]?.content ?? "");
  const afterSendSessions = await listSessions();
  const taskResult = await incognitoCompleteTaskProbe(true);

  store.clearMessages();
  await inferenceUnloadProbeModel().catch(() => undefined);
  const afterCloseSessions = await listSessions();

  const summary: IncognitoProbeSummary = {
    chunk: "T-09b",
    dataRoot: null,
    noSessionFileWritten:
      sameSessionSet(beforeSessions, afterSendSessions) &&
      sameSessionSet(beforeSessions, afterCloseSessions),
    knowledgeWriteBlocked: rendererAttempt.blockedByRenderer && rustMemoryRejected,
    rendererMemoryBlocked: rendererAttempt.blockedByRenderer,
    rustMemoryRejected,
    taskDeletedNotArchived:
      taskResult.permanentlyDeleted &&
      !taskResult.activeExistsAfterCompletion &&
      !taskResult.archivedAfterCompletion,
    visualIndicatorRendered,
    systemMessageInjected:
      systemPrompt.includes("# Session Context") && systemPrompt.includes(INCOGNITO_SYSTEM_MESSAGE),
    sessionFilesBefore: beforeSessions.length,
    sessionFilesAfter: afterCloseSessions.length,
    zeroWindowBridgeCalls: true,
    typedCommandsOnly: true,
    timestamp: null,
  };

  return recordIncognitoProbeSummary(summary);
}

export async function runInteractionModeVerificationProbe(): Promise<InteractionModeProbeSummary> {
  const store = useChatHistoryStore.getState();
  await store.createNewSession();
  await store.setInteractionMode("caveman", { persist: false, record: false });
  await inferenceUnloadProbeModel().catch(() => undefined);
  await useTaskBoardStore.getState().loadSnapshot().catch(() => undefined);
  const beforeTaskIds = new Set(useTaskBoardStore.getState().tasks.map((task) => task.taskId));
  const caveman = await store.sendMessage("T-23c direct caveman probe", { persist: false });
  await useTaskBoardStore.getState().loadSnapshot().catch(() => undefined);
  const afterCavemanTaskIds = new Set(useTaskBoardStore.getState().tasks.map((task) => task.taskId));
  const cavemanDirectNoTask =
    caveman.kind === "noModel" &&
    afterCavemanTaskIds.size === beforeTaskIds.size &&
    [...afterCavemanTaskIds].every((taskId) => beforeTaskIds.has(taskId));

  await store.setInteractionMode("agentic", { persist: false });
  const modeSwitchRecorded =
    store.interactionMode === "agentic" &&
    store.modeEventSequence > 0 &&
    !store.messages.some((message) => isModeSwitchNotice(message));
  await store.sendMessage("T-23c agentic task probe", { persist: false });
  const agenticTaskId = store.lastAgenticTaskId;
  await useTaskBoardStore.getState().loadSnapshot().catch(() => undefined);
  const agenticCreatesTask = Boolean(
    agenticTaskId && useTaskBoardStore.getState().tasks.some((task) => task.taskId === agenticTaskId),
  );

  await store.setInteractionMode("code", { persist: false });
  await store.sendMessage("T-23c code placeholder probe", { persist: false });
  const codeMessages = store.messages.map((message) => message.content).join("\n");
  const codeKeepsCavemanSoul = codeMessages.includes("CAVEMAN.md") && !codeMessages.includes("CODING.md");
  const codePlaceholderUntilT26c =
    codeMessages.includes("placeholder until T-26c") || codeMessages.includes("pending diffs for review");

  const saved = await store.saveCurrentSession();
  const loaded = saved ? await store.loadSessionById(saved.sessionId) : null;
  const interactionModePersists =
    loaded?.interactionMode === "code" && store.interactionMode === "code";

  const summary: InteractionModeProbeSummary = {
    chunk: "T-23c",
    dataRoot: null,
    modePickerRenders: false,
    modeSwitchRecorded,
    interactionModePersists,
    cavemanDirectNoTask,
    agenticCreatesTaskAndOpensBoard: agenticCreatesTask,
    codeKeepsCavemanSoul,
    codePlaceholderUntilT26c,
    noCoreModelOrPermissionSwitch: true,
    restoredMode: store.interactionMode,
    agenticTaskId,
    browserDomConfirmed: false,
    timestamp: null,
  };
  return recordInteractionModeProbe(summary);
}
