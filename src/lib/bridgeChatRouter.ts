// Bridge → live chat routing (messaging-bridges spec §5).
//
// Rust policy accepts an inbound bridge message and emits
// MESSAGING_AGENT_INBOUND_EVENT (the sender already got a temporary
// "Received — processing…" ack). This module injects it into the active
// caveman chat session as a user-originated external message with bridge
// metadata, resolves that conversation's private or desktop-attached session,
// lets the normal chat/agentic pipeline run, and sends the final assistant
// bubble content — never reasoning or tool narration — back to the exact
// originating chat via messaging_send_bridge_reply.
//
// Messages are processed strictly one at a time: the chat pipeline allows a
// process-wide inference runtime is single-turn, so concurrent bridge messages
// queue behind both each other and any turn the user is running locally.

import { listen } from "@tauri-apps/api/event";
import {
  MESSAGING_AGENT_INBOUND_EVENT,
  messagingSendBridgeReply,
  type MessagingAgentInboundPayload,
} from "../ipc/messaging";
import { skillsList, skillsRead } from "../ipc/skills";
import { slashRecordRuntimeEvent } from "../ipc/slash";
import { rewriteForSpeech } from "./speechRewrite";
import {
  createChatHistoryStore,
  useChatHistoryStore,
  type ChatHistoryStoreHook,
} from "../stores/chatHistoryStore";
import { inferenceRebaseTokenCounter } from "../ipc/inference";
import { useMessagingStore } from "../stores/messagingStore";
import { usePulseStore } from "../stores/pulseStore";
import { usePlanArtifactStore } from "../stores/planArtifactStore";
import { usePermissionStore } from "../stores/permissionStore";
import { deriveMode, useAutonomousModeStore } from "../stores/autonomousModeStore";
import {
  dispatchSlashCommand,
  type SlashCommandContext,
  type SlashLoopEntry,
  type SlashSessionRouteResult,
  type SlashSkillEntry,
} from "./slashCommands";
import {
  attachBridgeRouteToDesktop,
  bridgeConversationKey,
  bridgeRouteSessionId,
  ensureBridgeSessionRoute,
  replacePrivateBridgeSession,
  selectPrivateBridgeRoute,
  type BridgeSessionRoute,
} from "./bridgeSessionRoutes";

const BRIDGE_LABELS: Record<string, string> = {
  whatsapp: "WhatsApp",
  telegram: "Telegram",
  discord: "Discord",
};

/** How long a bridge message waits for the local turn to finish before we
 * tell the sender the agent is busy. */
const STREAM_WAIT_TIMEOUT_MS = 5 * 60_000;
const STREAM_POLL_MS = 750;

let routerStarted = false;
let queue: Promise<void> = Promise.resolve();
const backgroundSessionStores = new Map<string, ChatHistoryStoreHook>();

interface RoutedBridgeSession {
  conversationKey: string;
  route: BridgeSessionRoute;
  store: ChatHistoryStoreHook;
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function waitForIdleChat(): Promise<boolean> {
  const deadline = Date.now() + STREAM_WAIT_TIMEOUT_MS;
  while (useChatHistoryStore.getState().isStreaming) {
    if (Date.now() >= deadline) return false;
    await sleep(STREAM_POLL_MS);
  }
  return true;
}

async function storeForSession(sessionId: string): Promise<ChatHistoryStoreHook> {
  const desktop = useChatHistoryStore.getState();
  if (desktop.sessionId === sessionId) return useChatHistoryStore;
  let store = backgroundSessionStores.get(sessionId);
  if (!store) {
    store = createChatHistoryStore();
    backgroundSessionStores.set(sessionId, store);
  }
  if (store.getState().sessionId !== sessionId) {
    await store.getState().loadSessionById(sessionId);
  }
  return store;
}

async function resolveBridgeSession(
  payload: MessagingAgentInboundPayload,
): Promise<RoutedBridgeSession> {
  const conversationKey = bridgeConversationKey(payload);
  let route = await ensureBridgeSessionRoute(conversationKey);
  try {
    const store = await storeForSession(bridgeRouteSessionId(route));
    return { conversationKey, route, store };
  } catch (error) {
    console.warn("bridge session route target is unavailable; falling back", {
      conversationKey,
      sessionId: bridgeRouteSessionId(route),
      error,
    });
  }

  if (route.target === "desktop") {
    route = selectPrivateBridgeRoute(route);
    try {
      const store = await storeForSession(route.privateSessionId);
      return { conversationKey, route, store };
    } catch {
      // The private session may have been deleted independently as well.
    }
  }

  route = await replacePrivateBridgeSession(route);
  const store = await storeForSession(route.privateSessionId);
  return { conversationKey, route, store };
}

async function restoreDesktopInferenceCounter(): Promise<void> {
  const desktop = useChatHistoryStore.getState();
  await inferenceRebaseTokenCounter(desktop.tokenCount, desktop.contextSize).catch((error) => {
    console.warn("bridge session could not restore desktop inference counter", error);
  });
}

async function mayInterruptActiveDesktop(payload: MessagingAgentInboundPayload): Promise<boolean> {
  if (!/^\/interrupt(?:\s|$)/i.test(payload.text.trim())) return false;
  const route = await ensureBridgeSessionRoute(bridgeConversationKey(payload));
  const desktopSessionId = useChatHistoryStore.getState().sessionId;
  return Boolean(
    desktopSessionId &&
      route.target === "desktop" &&
      route.attachedSessionId === desktopSessionId,
  );
}

async function routeInbound(payload: MessagingAgentInboundPayload): Promise<void> {
  const label = BRIDGE_LABELS[payload.bridge] ?? payload.bridge;
  if (!(await mayInterruptActiveDesktop(payload)) && !(await waitForIdleChat())) {
    await messagingSendBridgeReply(
      payload.bridge,
      payload.chatId,
      "Code Dweller is busy with another task right now — try again in a bit.",
      false,
    ).catch((error) => console.error("bridge busy reply delivery failed", error));
    return;
  }
  const routed = await resolveBridgeSession(payload);
  try {
    if (payload.text.trim().startsWith("/")) {
      await routeBridgeSlash(payload, routed);
      return;
    }
    const reply = await runChatTurn(payload, label, routed.store);
    if (!reply) return;

  // Voice in → voice out. Typed messages get the full markdown answer as text;
  // voice notes get a spoken version. Rust always sanitizes markdown before
  // synthesis (the deterministic floor); when conversational-voice is on and a
  // model is loaded, we first rewrite the verbose answer into natural speech so
  // the voice note sounds like a spoken reply rather than a read-aloud doc. The
  // chat bubble the user sees is unaffected either way.
  const voiceOut = payload.isVoiceTranscript;
  let spoken = reply;
  if (voiceOut && conversationalVoiceEnabled()) {
    spoken = (await rewriteForSpeech(reply)) ?? reply;
  }
    try {
      await messagingSendBridgeReply(payload.bridge, payload.chatId, spoken, voiceOut);
    } catch (error) {
      console.error("bridge reply delivery failed", error);
    }
  } finally {
    if (routed.store !== useChatHistoryStore) {
      await restoreDesktopInferenceCounter();
    }
  }
}

async function routeBridgeSlash(
  payload: MessagingAgentInboundPayload,
  routed: RoutedBridgeSession,
): Promise<void> {
  const replies: string[] = [];
  const context = bridgeSlashContext(payload, replies, routed);
  try {
    const result = await dispatchSlashCommand(payload.text, context);
    if (!result.handled && replies.length === 0) {
      replies.push(`Unknown slash command: ${payload.text.trim().split(/\s+/, 1)[0]}`);
    }
  } catch (error) {
    console.error("bridge slash dispatch failed", error);
    replies.push("Code Dweller hit an error handling that slash command.");
  }
  const text = replies.join("\n\n").trim() || "Slash command handled.";
  try {
    await messagingSendBridgeReply(payload.bridge, payload.chatId, text, false);
  } catch (error) {
    console.error("bridge slash reply delivery failed", error);
  }
}

function activePermissionRequests(activeSession: string | null) {
  return usePermissionStore.getState().requests.filter((request) => {
    const requestSessionId = typeof request.sessionId === "string" ? request.sessionId : null;
    return !requestSessionId || !activeSession || requestSessionId === activeSession;
  });
}

function bridgeSlashContext(
  payload: MessagingAgentInboundPayload,
  replies: string[],
  routed: RoutedBridgeSession,
): SlashCommandContext {
  let currentRoute = routed.route;
  const chatStore = routed.store;
  const loopPulses = async () => {
    await usePulseStore.getState().loadSnapshot();
    return usePulseStore
      .getState()
      .pulses.filter((pulse) => pulse.behavior === "custom_task")
      .sort((a, b) => a.createdAt.localeCompare(b.createdAt));
  };

  const routeResult = async (route: BridgeSessionRoute): Promise<SlashSessionRouteResult> => {
    const sessionId = bridgeRouteSessionId(route);
    const store = await storeForSession(sessionId);
    return {
      ok: true,
      target: route.target,
      sessionId,
      title: store.getState().sessionTitle || "New session",
    };
  };

  const setSessionRoute: NonNullable<SlashCommandContext["setSessionRoute"]> = async (target) => {
    if (target === "desktop") {
      const desktop = useChatHistoryStore.getState();
      if (!desktop.sessionId) {
        return {
          ok: false,
          target: currentRoute.target,
          sessionId: bridgeRouteSessionId(currentRoute),
          reason: "No desktop session is currently open.",
        };
      }
      currentRoute = attachBridgeRouteToDesktop(currentRoute, desktop.sessionId);
      return {
        ok: true,
        target: "desktop",
        sessionId: desktop.sessionId,
        title: desktop.sessionTitle || "New session",
      };
    }
    if (target === "new") {
      currentRoute = await replacePrivateBridgeSession(currentRoute);
      return routeResult(currentRoute);
    }
    currentRoute = selectPrivateBridgeRoute(currentRoute);
    try {
      return await routeResult(currentRoute);
    } catch {
      currentRoute = await replacePrivateBridgeSession(currentRoute);
      return routeResult(currentRoute);
    }
  };

  return {
    transport: "bridge",
    sessionId: chatStore.getState().sessionId,
    operatorId: payload.senderId,
    bridgeConversationId: routed.conversationKey,
    bridgeAuthorized: true,
    startNewSession: async () => {
      await setSessionRoute("new");
    },
    openModelCenter: () => {
      replies.push("/model is only available in the desktop app.");
    },
    interrupt: () => chatStore.getState().stopActive(),
    steer: (text) => chatStore.getState().steerActive(text),
    insertAssistantMessage: (content) => {
      replies.push(content);
      return `bridge-slash-${replies.length}`;
    },
    runCompact: (trigger, directive) => chatStore.getState().runCompact(trigger, directive),
    getSessionGoal: () => chatStore.getState().sessionGoal,
    setSessionGoal: (goal) => chatStore.getState().setSessionGoal(goal),
    listSkills: async (): Promise<SlashSkillEntry[]> => {
      const list = await skillsList();
      return list.map((skill) => ({
        id: skill.id,
        name: skill.name,
        description: skill.description,
        origin: skill.origin,
        confidence: skill.confidence,
      }));
    },
    readSkill: async (id) => {
      const body = await skillsRead(id);
      return { id: body.id, name: body.name, content: body.content };
    },
    sendSkill: async (skill, args) => {
      await chatStore.getState().sendSkillMessage(skill, args);
    },
    createLoop: async ({ intervalCount, intervalUnit, prompt }) => {
      const now = new Date();
      const result = await usePulseStore.getState().createPulse({
        title: `Loop: ${prompt.length > 48 ? `${prompt.slice(0, 47)}...` : prompt}`,
        behavior: "custom_task",
        intervalCount,
        intervalUnit,
        startAtHour: now.getHours(),
        startAtMinute: now.getMinutes(),
        missedRunBehavior: "skip",
        taskDescription: prompt,
        enabled: true,
      });
      return { ok: result.ok, reason: result.reason };
    },
    listLoops: async (): Promise<SlashLoopEntry[]> =>
      (await loopPulses()).map((pulse) => ({
        id: pulse.id,
        title: pulse.title,
        taskDescription: pulse.taskDescription ?? null,
        intervalCount: pulse.intervalCount,
        intervalUnit: pulse.intervalUnit,
        enabled: pulse.enabled,
        nextRunAt: pulse.nextRunAt,
      })),
    stopLoop: async (target) => {
      const loops = await loopPulses();
      const index = Number.parseInt(target, 10);
      const match =
        Number.isFinite(index) && index >= 1 && index <= loops.length
          ? loops[index - 1]
          : loops.find((pulse) => pulse.id === target);
      if (!match) return { ok: false, reason: "no matching loop" };
      const result = await usePulseStore.getState().deletePulse(match.id);
      return { ok: result.ok, reason: result.reason };
    },
    armPlanFirst: () => chatStore.getState().armPlanFirst(),
    getPlanArtifact: () => {
      const current = usePlanArtifactStore.getState().current;
      return current ? { planId: current.planId, status: current.status } : null;
    },
    respondToPlan: async (decision, note) => {
      const store = usePlanArtifactStore.getState();
      if (decision === "accept") return store.accept();
      if (decision === "reject") return store.reject(note ?? "");
      return store.cancel();
    },
    getPendingPermissions: async () => {
      await usePermissionStore.getState().initialize().catch(() => undefined);
      return activePermissionRequests(chatStore.getState().sessionId);
    },
    respondToPermission: (requestId, decision, context) =>
      usePermissionStore.getState().respond(requestId, decision, context),
    getPermissionMode: async () => {
      const store = useAutonomousModeStore.getState();
      if (!store.loaded) await store.load();
      return deriveMode(useAutonomousModeStore.getState().snapshot);
    },
    setPermissionMode: async (mode) => {
      const store = useAutonomousModeStore.getState();
      if (mode === "fafo") {
        await store.setFafo(true);
      } else {
        await store.setMode(mode);
      }
    },
    getInteractionMode: () => chatStore.getState().interactionMode,
    setInteractionMode: async (mode) => {
      await chatStore.getState().setInteractionMode(mode);
    },
    getSessionRoute: () => routeResult(currentRoute),
    setSessionRoute,
    getAgentName: () => "Code Dweller",
    emitRuntimeEvent: slashRecordRuntimeEvent,
  };
}

function conversationalVoiceEnabled(): boolean {
  // Default on; the messaging store carries the persisted flag once hydrated.
  return useMessagingStore.getState().state?.conversationalVoiceReplies ?? true;
}


/** Drop a short leading "Here's the spoken version:"-style line if the model
 * added one despite instructions. */
async function runChatTurn(
  payload: MessagingAgentInboundPayload,
  label: string,
  chatStore: ChatHistoryStoreHook,
): Promise<string> {
  const store = chatStore.getState();
  try {
    // Never drop into logs only: reuse the active session or create one.
    await store.ensureSession();
    if (!(await waitForIdleChat())) {
      return `Code Dweller is busy with another task right now — try again in a bit. Your message was received: "${payload.text}"`;
    }
    const marker = payload.isVoiceTranscript ? " (voice note transcript)" : "";
    const content = `[via ${label} · ${payload.senderDisplay}${marker}] ${payload.text}`;
    const result = await chatStore.getState().sendMessage(content);
    if (result.kind === "noModel") {
      return result.noModelMessage ?? "No model is loaded in Code Dweller right now, so this message could not be answered.";
    }
    if (result.kind !== "streamed") {
      return "Code Dweller could not process that message right now.";
    }
    // Prefer the persisted assistant bubble; fall back to the run's content
    // stream. Both carry assistant content only — reasoning and tool tokens
    // are tracked separately and never leave the app.
    const bubble = chatStore
      .getState()
      .messages.find((message) => message.id === result.assistantMessageId);
    const text = (bubble?.content ?? result.run?.content ?? "").trim();
    return text || "Done. (The agent finished without a text response.)";
  } catch (error) {
    console.error("bridge chat turn failed", error);
    return "Code Dweller hit an error processing that message.";
  }
}

/** Idempotent; call once at app startup (Tauri runtime only). */
export async function initBridgeChatRouter(): Promise<void> {
  if (routerStarted) return;
  if (!(globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__) return;
  routerStarted = true;
  await listen<MessagingAgentInboundPayload>(MESSAGING_AGENT_INBOUND_EVENT, (event) => {
    const payload = event.payload;
    queue = queue.then(() => routeInbound(payload)).catch(() => undefined);
  });
}
