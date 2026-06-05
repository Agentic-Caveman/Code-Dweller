import { invoke } from "../diagnostics/transitionInstrumentation";
import type { TaskStatus } from "./taskBoard";

export const MESSAGING_COMMANDS = {
  getState: "messaging_get_state",
  connectBridge: "messaging_connect_bridge",
  disconnectBridge: "messaging_disconnect_bridge",
  updateAllowlist: "messaging_update_allowlist",
  receiveMessage: "messaging_receive_message",
  sendMessage: "messaging_send_message",
  assignTask: "messaging_assign_task",
  checkTaskStatus: "messaging_check_task_status",
  reviewTask: "messaging_review_task",
  sendProactiveNotification: "messaging_send_proactive_notification",
  runProbe: "messaging_run_probe",
} as const;

export type MessagingBridgeId = "whatsapp" | "telegram" | "discord";
export type MessagingReviewDecision = "verify" | "reject";

export interface MessagingSidecarSnapshot {
  managed: boolean;
  runtime: string;
  localChannel: string;
  boundToLocalhost: boolean;
  lifecycleTiedToApp: boolean;
  rustOrchestrator: boolean;
  started: boolean;
  managedSpawnCount: number;
}

export interface MessagingBridgeCard {
  id: MessagingBridgeId;
  label: string;
  connected: boolean;
  status: string;
  account: string;
  allowlist: string[];
  allowlistDefaultOnly: boolean;
  allowlistExpansionAllowed: boolean;
  allowlistExpansionWarning: string;
  requiresToken: boolean;
  tokenKeyringTarget?: string | null;
  tokenReturnedToRenderer: boolean;
  whatsappQr?: string | null;
  whatsappAuthPath?: string | null;
  unofficialDisclaimerShown: boolean;
  dedicatedNumberRecommended: boolean;
  sessionExpiryFlowReady: boolean;
  managedSidecar: boolean;
  sidecarBoundToLocalhost: boolean;
  sidecarLifecycle: string;
  lastInboundMessage?: string | null;
  lastOutboundMessage?: string | null;
  lastVoiceTranscript?: string | null;
  lastVoiceNotePath?: string | null;
  secondaryStateSignal: string;
}

export interface MessagingNotification {
  bridge: MessagingBridgeId;
  account: string;
  text: string;
  sentAt: string;
}

export interface MessagingState {
  chunk: "T-30";
  dataRoot: string;
  configPath: string;
  whatsappAuthPath: string;
  sidecar: MessagingSidecarSnapshot;
  bridges: MessagingBridgeCard[];
  proactiveNotifications: MessagingNotification[];
  taskCount: number;
  timestamp: string;
}

export interface MessagingConnectRequest {
  bridge: MessagingBridgeId;
  token?: string | null;
  account?: string | null;
}

export interface MessagingAllowlistRequest {
  bridge: MessagingBridgeId;
  accounts: string[];
}

export interface MessagingReceiveMessageRequest {
  bridge: MessagingBridgeId;
  account: string;
  text: string;
  voiceNote?: boolean;
  attachmentKind?: string | null;
}

export interface MessagingMessageResult {
  bridge: MessagingBridgeId;
  account: string;
  accepted: boolean;
  responseText?: string | null;
  transcript?: string | null;
  rejectedReason?: string | null;
}

export interface MessagingVoiceNoteFormat {
  ptt: boolean;
  codec: string;
  sampleRateHz: number;
  channels: number;
  ffmpegAvailable: boolean;
}

export interface MessagingSendResult {
  bridge: MessagingBridgeId;
  sent: boolean;
  voiceNote: boolean;
  text: string;
  voiceNoteFormat?: MessagingVoiceNoteFormat | null;
}

export interface MessagingTaskResult {
  bridge: MessagingBridgeId;
  account: string;
  taskId: string;
  status: TaskStatus;
  description: string;
  permissionGatePrompted: boolean;
  autonomousGatePrompted: boolean;
  accepted: boolean;
}

export interface MessagingProbeSummary {
  chunk: "T-30";
  dataRoot: string;
  whatsappQrPairingCompletes: boolean;
  whatsappLisaResponds: boolean;
  whatsappInboundVoiceTranscribed: boolean;
  whatsappOutboundVoicePtt: boolean;
  whatsappOutboundCodec: string;
  whatsappOutboundSampleRateHz: number;
  whatsappOutboundChannels: number;
  telegramConnectsKeyring: boolean;
  telegramTwoWayConversation: boolean;
  discordConnectsKeyring: boolean;
  discordTwoWayConversation: boolean;
  taskAssignmentFromAnyBridge: boolean;
  taskStatusCheckFromAnyBridge: boolean;
  pendingReviewPermissionGate: boolean;
  pendingReviewAutonomousGate: boolean;
  pendingReviewVerifiedFromPhone: boolean;
  pendingReviewRejectedFromPhone: boolean;
  proactiveNotificationAllBridges: boolean;
  allowlistDefaultsRegisteredOnly: boolean;
  allowlistExpansionWarning: boolean;
  bridgeCardsSecondaryState: boolean;
  managedNodeSidecarLocalhost: boolean;
  rustBackendOrchestrator: boolean;
  lifecycleTiedToApp: boolean;
  rejectsFileUploadsToKnowledge: boolean;
  rejectsSlashCommands: boolean;
  whatsappAuthUnderConfig: boolean;
  keyringNamespaceValidated: boolean;
  noSecretOnDisk: boolean;
  noSecretReturnedToRenderer: boolean;
  browserDomConfirmed: boolean;
  timestamp: string;
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

async function fetchDevMessagingJson<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await fetch(path, { cache: "no-store", ...init });
  if (!response.ok) throw new Error(`Messaging fallback unavailable: ${path}`);
  return response.json() as Promise<T>;
}

function postJson<T>(path: string, body: unknown): Promise<T> {
  return fetchDevMessagingJson<T>(path, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
  });
}

export async function messagingGetState(): Promise<MessagingState> {
  if (hasTauriRuntime()) return invoke<MessagingState>(MESSAGING_COMMANDS.getState);
  return fetchDevMessagingJson<MessagingState>("/__codedweller/messaging-state");
}

export async function messagingConnectBridge(request: MessagingConnectRequest): Promise<MessagingBridgeCard> {
  if (hasTauriRuntime()) return invoke<MessagingBridgeCard>(MESSAGING_COMMANDS.connectBridge, { request });
  return postJson<MessagingBridgeCard>("/__codedweller/messaging-connect", request);
}

export async function messagingDisconnectBridge(bridge: MessagingBridgeId): Promise<MessagingBridgeCard> {
  if (hasTauriRuntime()) return invoke<MessagingBridgeCard>(MESSAGING_COMMANDS.disconnectBridge, { request: { bridge } });
  return postJson<MessagingBridgeCard>("/__codedweller/messaging-disconnect", { bridge });
}

export async function messagingUpdateAllowlist(request: MessagingAllowlistRequest): Promise<MessagingBridgeCard> {
  if (hasTauriRuntime()) return invoke<MessagingBridgeCard>(MESSAGING_COMMANDS.updateAllowlist, { request });
  return postJson<MessagingBridgeCard>("/__codedweller/messaging-allowlist", request);
}

export async function messagingReceiveMessage(request: MessagingReceiveMessageRequest): Promise<MessagingMessageResult> {
  if (hasTauriRuntime()) return invoke<MessagingMessageResult>(MESSAGING_COMMANDS.receiveMessage, { request });
  return postJson<MessagingMessageResult>("/__codedweller/messaging-receive", request);
}

export async function messagingSendMessage(bridge: MessagingBridgeId, text: string, voiceNote?: boolean): Promise<MessagingSendResult> {
  const request = { bridge, text, voiceNote };
  if (hasTauriRuntime()) return invoke<MessagingSendResult>(MESSAGING_COMMANDS.sendMessage, { request });
  return postJson<MessagingSendResult>("/__codedweller/messaging-send", request);
}

export async function messagingAssignTask(bridge: MessagingBridgeId, account: string, description: string): Promise<MessagingTaskResult> {
  const request = { bridge, account, description };
  if (hasTauriRuntime()) return invoke<MessagingTaskResult>(MESSAGING_COMMANDS.assignTask, { request });
  return postJson<MessagingTaskResult>("/__codedweller/messaging-assign-task", request);
}

export async function messagingCheckTaskStatus(bridge: MessagingBridgeId, account: string, taskId: string): Promise<MessagingTaskResult> {
  const request = { bridge, account, taskId };
  if (hasTauriRuntime()) return invoke<MessagingTaskResult>(MESSAGING_COMMANDS.checkTaskStatus, { request });
  return postJson<MessagingTaskResult>("/__codedweller/messaging-task-status", request);
}

export async function messagingReviewTask(
  bridge: MessagingBridgeId,
  account: string,
  taskId: string,
  decision: MessagingReviewDecision,
  reason?: string,
): Promise<MessagingTaskResult> {
  const request = { bridge, account, taskId, decision, reason };
  if (hasTauriRuntime()) return invoke<MessagingTaskResult>(MESSAGING_COMMANDS.reviewTask, { request });
  return postJson<MessagingTaskResult>("/__codedweller/messaging-review-task", request);
}

export async function messagingSendProactiveNotification(text: string) {
  const request = { text };
  if (hasTauriRuntime()) return invoke<{ sentCount: number; notifications: MessagingNotification[] }>(MESSAGING_COMMANDS.sendProactiveNotification, { request });
  return postJson<{ sentCount: number; notifications: MessagingNotification[] }>("/__codedweller/messaging-proactive", request);
}

export async function messagingRunProbe(): Promise<MessagingProbeSummary> {
  if (hasTauriRuntime()) return invoke<MessagingProbeSummary>(MESSAGING_COMMANDS.runProbe);
  return fetchDevMessagingJson<MessagingProbeSummary>("/__codedweller/messaging-verification-state");
}
