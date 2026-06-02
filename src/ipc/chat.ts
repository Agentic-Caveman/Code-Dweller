import { invoke } from "@tauri-apps/api/core";

export const CHAT_COMMANDS = {
  readCaveman: "chat_read_caveman",
  recordProbe: "chat_record_probe",
  recordCompletionProbe: "chat_record_completion_probe",
  recordSmartPasteProbe: "smart_paste_record_probe",
  recordSmartPasteRagProbe: "smart_paste_rag_record_probe",
} as const;

export interface CavemanPrompt {
  content: string;
  path: string;
  dataRoot: string;
  exists: boolean;
  timestamp: string;
}

export interface ChatProbeSummary {
  chunk: "T-07";
  dataRoot: string;
  loadedModelStreamed: boolean;
  conversationHistoryMaintained: boolean;
  stopCancelsPartial: boolean;
  noModelHandledGracefully: boolean;
  cavemanInjected: boolean;
  zeroWindowBridgeCalls: boolean;
  typedCommandsOnly: boolean;
  firstResponseLength: number;
  secondPayloadMessageCount: number;
  stoppedResponseLength: number;
  noModelMessage: string;
  timestamp: string;
}

export interface ChatCompletionProbeSummary {
  chunk: "T-07b";
  dataRoot: string;
  copyEditRegenerateWork: boolean;
  copyWorked: boolean;
  editWorked: boolean;
  regenerateWorked: boolean;
  incognitoToggleWorks: boolean;
  systemMessageInjected: boolean;
  memoryBlockingActive: boolean;
  sessionTitleAppearedImmediately: boolean;
  titleInferenceCalls: number;
  sessionTitle: string;
  rightClickPasteSameSink: boolean;
  ctrlVPasteTriggered: boolean;
  rightClickPasteTriggered: boolean;
  smartPasteSinkHits: number;
  zeroWindowBridgeCalls: boolean;
  typedCommandsOnly: boolean;
  timestamp: string;
}

export interface SmartPasteProbeSummary {
  chunk: "T-11";
  dataRoot?: string | null;
  largePasteTriggersModal: boolean;
  pasteAsIsRawInput: boolean;
  attachCardInputArea: boolean;
  inputCleanAfterAttach: boolean;
  sentCardCollapsedTimeline: boolean;
  cardExpandsFullText: boolean;
  dismissRemovesWithoutSending: boolean;
  multipleCardsAttach: boolean;
  codePasteBypassesCard: boolean;
  summarizeRequiresLoadedModelError: boolean;
  summaryError?: string | null;
  summaryAttachmentCreated?: boolean;
  noLoadedModel?: boolean;
  filenameGeneratedCorrectly: boolean;
  zeroWindowBridgeCalls: boolean;
  typedCommandsOnly: boolean;
  timestamp?: string | null;
}

export interface SmartPasteRagProbeSummary {
  chunk: "T-11b";
  dataRoot?: string | null;
  ragPathActivates: boolean;
  embeddingSidecarRunsAlongsideInference: boolean;
  embeddingArgsIncludeEmbeddingFlag: boolean;
  retrievalTopNCorrect: boolean;
  cardShowsChunkCount: boolean;
  codePasteBypassesRag: boolean;
  noEmbeddingModelFallbackFullInjection: boolean;
  underThresholdFullInjection: boolean;
  retrievedChunkCount: number;
  topRetrievedLabels: string[];
  fallbackPayloadContainsFullText: boolean;
  ragPayloadOmitsFullText: boolean;
  zeroWindowBridgeCalls: boolean;
  typedCommandsOnly: boolean;
  timestamp?: string | null;
}

export function readCavemanPrompt(): Promise<CavemanPrompt> {
  return invoke<CavemanPrompt>(CHAT_COMMANDS.readCaveman);
}

export function recordChatProbeSummary(summary: ChatProbeSummary): Promise<void> {
  return invoke<void>(CHAT_COMMANDS.recordProbe, { summary });
}

export function recordChatCompletionProbeSummary(summary: ChatCompletionProbeSummary): Promise<void> {
  return invoke<void>(CHAT_COMMANDS.recordCompletionProbe, { summary });
}

export function recordSmartPasteProbeSummary(
  summary: SmartPasteProbeSummary,
): Promise<SmartPasteProbeSummary> {
  return invoke<SmartPasteProbeSummary>(CHAT_COMMANDS.recordSmartPasteProbe, { summary });
}

export function recordSmartPasteRagProbeSummary(
  summary: SmartPasteRagProbeSummary,
): Promise<SmartPasteRagProbeSummary> {
  return invoke<SmartPasteRagProbeSummary>(CHAT_COMMANDS.recordSmartPasteRagProbe, { summary });
}
