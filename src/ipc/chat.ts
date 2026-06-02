import { invoke } from "@tauri-apps/api/core";

export const CHAT_COMMANDS = {
  readCaveman: "chat_read_caveman",
  recordProbe: "chat_record_probe",
  recordCompletionProbe: "chat_record_completion_probe",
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

export function readCavemanPrompt(): Promise<CavemanPrompt> {
  return invoke<CavemanPrompt>(CHAT_COMMANDS.readCaveman);
}

export function recordChatProbeSummary(summary: ChatProbeSummary): Promise<void> {
  return invoke<void>(CHAT_COMMANDS.recordProbe, { summary });
}

export function recordChatCompletionProbeSummary(summary: ChatCompletionProbeSummary): Promise<void> {
  return invoke<void>(CHAT_COMMANDS.recordCompletionProbe, { summary });
}
