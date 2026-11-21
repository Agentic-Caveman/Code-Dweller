import { invoke } from "../diagnostics/transitionInstrumentation";
import type { RunStatus } from "./agentRuns";

export const MESSAGING_COMMANDS = {
  getState: "messaging_get_state",
  installBridge: "messaging_install_bridge",
  connectBridge: "messaging_connect_bridge",
  disconnectBridge: "messaging_disconnect_bridge",
  updateAllowlist: "messaging_update_allowlist",
  receiveMessage: "messaging_receive_message",
  sendMessage: "messaging_send_message",
  assignTask: "messaging_assign_task",
  checkTaskStatus: "messaging_check_task_status",
  reviewTask: "messaging_review_task",
  sendProactiveNotification: "messaging_send_proactive_notification",
  setDmPolicy: "messaging_set_dm_policy",
  respondPairing: "messaging_respond_pairing",
  sendBridgeReply: "messaging_send_bridge_reply",
  setConversationalVoice: "messaging_set_conversational_voice",
} as const;

/** Emitted by the Rust orchestrator whenever sidecar events change bridge state. */
export const MESSAGING_UPDATED_EVENT = "messaging-bridge-updated";
/** Accepted plain inbound message: the renderer routes it through the live
 * caveman chat session and replies via messagingSendBridgeReply. */
export const MESSAGING_AGENT_INBOUND_EVENT = "messaging-bridge-agent-inbound";

export interface MessagingAgentInboundPayload {
  bridge: MessagingBridgeId;
  senderId: string;
  senderDisplay: string;
  chatId: string;
  text: string;
  isVoiceTranscript: boolean;
  timestamp: string;
  ingressReceipt?: string;
  sessionId?: string;
}

export interface MessagingOperatorGrant {
  bridge: MessagingBridgeId;
  senderId: string;
  approvePrograms: boolean;
}

export async function messagingSetOperator(request: MessagingOperatorGrant, enabled: boolean): Promise<MessagingOperatorGrant[]> {
  return invoke("messaging_set_operator", { request, enabled });
}

export interface MessagingSessionBinding {
  bridge: MessagingBridgeId;
  sessionId: string;
  revision: number;
}

export async function messagingBindSession(bridge: MessagingBridgeId, sessionId: string): Promise<MessagingSessionBinding[]> {
  return invoke("messaging_bind_session", { bridge, sessionId });
}

/** Unlink a conversation only. Unlike disconnectBridge, this does not log out
 * the bridge account or delete its authentication credentials. */
export async function messagingUnbindSession(bridge: MessagingBridgeId, sessionId: string): Promise<MessagingSessionBinding[]> {
  return invoke("messaging_unbind_session", { bridge, sessionId });
}

export async function messagingPublishSessionReply(sessionId: string, messageId: string, text: string, ingressReceipt?: string): Promise<void> {
  if (!hasTauriRuntime()) return;
  return invoke("messaging_publish_session_reply", { sessionId, messageId, text, ingressReceipt });
}

export async function messagingValidateIngress(receipt: string): Promise<{ sessionId: string }> {
  return invoke("messaging_validate_ingress", { receipt });
}

export async function messagingReportIngressError(receipt: string): Promise<void> {
  return invoke("messaging_report_ingress_error", { receipt });
}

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

export interface MessagingPendingPairing {
  code: string;
  senderId: string;
  senderDisplay: string;
  chatId: string;
  requestedAt: string;
  expiresAt: string;
}

export interface MessagingBridgeCard {
  id: MessagingBridgeId;
  label: string;
  connected: boolean;
  status: string;
  account: string;
  allowlist: string[];
  /** Optional labels keyed by the authorized account ID. Never grants access. */
  allowlistNames?: Record<string, string>;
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
  dmPolicy: string;
  pendingPairings: MessagingPendingPairing[];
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
  conversationalVoiceReplies: boolean;
  timestamp: string;
  operators?: MessagingOperatorGrant[];
  sessionBindings?: MessagingSessionBinding[];
}

export interface MessagingConnectRequest {
  bridge: MessagingBridgeId;
  token?: string | null;
  account?: string | null;
}

export interface MessagingAllowlistRequest {
  bridge: MessagingBridgeId;
  accounts: string[];
  names?: Record<string, string>;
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
  runId: string;
  status: RunStatus;
  description: string;
  permissionGatePrompted: boolean;
  autonomousGatePrompted: boolean;
  accepted: boolean;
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

/** Opt-in install of the bridge sidecar deps (npm). Fire-and-forget: progress
 * streams over the `deps-install:progress` event (see ipc/deps.ts). No dev
 * fallback — the mock backend ships deps in-tree, so install is a no-op there. */
export async function messagingInstallBridge(): Promise<void> {
  if (hasTauriRuntime()) return invoke<void>(MESSAGING_COMMANDS.installBridge);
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

export async function messagingCheckTaskStatus(bridge: MessagingBridgeId, account: string, runId: string): Promise<MessagingTaskResult> {
  const request = { bridge, account, runId };
  if (hasTauriRuntime()) return invoke<MessagingTaskResult>(MESSAGING_COMMANDS.checkTaskStatus, { request });
  return postJson<MessagingTaskResult>("/__codedweller/messaging-task-status", request);
}

export async function messagingReviewTask(
  bridge: MessagingBridgeId,
  account: string,
  runId: string,
  decision: MessagingReviewDecision,
  reason?: string,
): Promise<MessagingTaskResult> {
  const request = { bridge, account, runId, decision, reason };
  if (hasTauriRuntime()) return invoke<MessagingTaskResult>(MESSAGING_COMMANDS.reviewTask, { request });
  return postJson<MessagingTaskResult>("/__codedweller/messaging-review-task", request);
}

export async function messagingSetDmPolicy(bridge: MessagingBridgeId, policy: "allowlist" | "pairing"): Promise<MessagingBridgeCard> {
  const request = { bridge, policy };
  if (hasTauriRuntime()) return invoke<MessagingBridgeCard>(MESSAGING_COMMANDS.setDmPolicy, { request });
  return postJson<MessagingBridgeCard>("/__codedweller/messaging-dm-policy", request);
}

export async function messagingRespondPairing(bridge: MessagingBridgeId, code: string, approve: boolean): Promise<MessagingBridgeCard> {
  const request = { bridge, code, approve };
  if (hasTauriRuntime()) return invoke<MessagingBridgeCard>(MESSAGING_COMMANDS.respondPairing, { request });
  return postJson<MessagingBridgeCard>("/__codedweller/messaging-pairing", request);
}

export async function messagingSendBridgeReply(bridge: MessagingBridgeId, chatId: string, text: string, voiceNote?: boolean, ingressReceipt?: string): Promise<MessagingSendResult> {
  const request = { bridge, chatId, text, voiceNote, ingressReceipt };
  if (hasTauriRuntime()) return invoke<MessagingSendResult>(MESSAGING_COMMANDS.sendBridgeReply, { request });
  return postJson<MessagingSendResult>("/__codedweller/messaging-bridge-reply", request);
}

export async function messagingSetConversationalVoice(enabled: boolean): Promise<boolean> {
  const request = { enabled };
  if (hasTauriRuntime()) return invoke<boolean>(MESSAGING_COMMANDS.setConversationalVoice, { request });
  return postJson<boolean>("/__codedweller/messaging-conversational-voice", request);
}

export async function messagingSendProactiveNotification(text: string) {
  const request = { text };
  if (hasTauriRuntime()) return invoke<{ sentCount: number; notifications: MessagingNotification[] }>(MESSAGING_COMMANDS.sendProactiveNotification, { request });
  return postJson<{ sentCount: number; notifications: MessagingNotification[] }>("/__codedweller/messaging-proactive", request);
}
