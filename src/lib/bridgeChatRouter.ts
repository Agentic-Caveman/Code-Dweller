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
// Messages for one bridge conversation are processed in order. Separate bridge
// conversations have independent queues and may use their own session runtime
// concurrently; a background bridge turn must not block an unrelated chat.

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
  openSessionStore,
  findChatHistoryStore,
  type ChatHistoryStoreHook,
} from "../stores/chatHistoryStore";
import { inferenceRebaseTokenCounter } from "../ipc/inference";
import { useMessagingStore } from "../stores/messagingStore";
import { sessionLoopCreate, sessionLoopList, sessionLoopStop } from "../ipc/sessionLoops";
import { planProjectionForSession, usePlanArtifactStore } from "../stores/planArtifactStore";
import { usePermissionStore } from "../stores/permissionStore";
import { deriveMode, useAutonomousModeStore, autonomousSnapshotForSession } from "../stores/autonomousModeStore";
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
import { focusedChatHistoryStore } from "../stores/surfaceFocusStore";
const STREAM_POLL_MS = 750;

let routerStarted = false;
const queuesByConversation = new Map<string, Promise<void>>();

interface RoutedBridgeSession {
  conversationKey: string;
  route: BridgeSessionRoute;
  store: ChatHistoryStoreHook;
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function waitForIdleChat(chatStore: ChatHistoryStoreHook): Promise<boolean> {
  const deadline = Date.now() + STREAM_WAIT_TIMEOUT_MS;
  while (chatStore.getState().isStreaming) {
    if (Date.now() >= deadline) return false;
    await sleep(STREAM_POLL_MS);
  }
  return true;
}

/**
 * The store for the session this bridge turn belongs to.
 *
 * The session registry answers, so a bridge conversation and a surface showing
 * the same session share one store. The bridge used to keep its own map beside
 * the registry, which meant a background turn and an on-screen surface could
 * hold two stores for one session and diverge.
 */
async function storeForSession(sessionId: string): Promise<ChatHistoryStoreHook> {
  return openSessionStore(sessionId);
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

async function restoreDesktopInferenceCounter(store: ChatHistoryStoreHook): Promise<void> {
  const desktop = store.getState();
  // §3.6 — restore against the window the desktop session's occupancy was
  // recorded under, not whichever model the bridge turn happened to load.
  await inferenceRebaseTokenCounter(
    desktop.tokenCount,
    desktop.contextSize,
    desktop.sessionModel?.contextMax ?? null,
    desktop.sessionId,
  ).catch((error) => {
    console.warn("bridge session could not restore desktop inference counter", error);
  });
}

async function mayInterruptActiveDesktop(payload: MessagingAgentInboundPayload): Promise<boolean> {
  if (!/^\/(?:interrupt|steer)(?:\s|$)/i.test(payload.text.trim())) return false;
  const route = await ensureBridgeSessionRoute(bridgeConversationKey(payload));
  // "Is the targeted session live on a surface" — asked of the route's own
  // session, not of whichever session the app is displaying.
  return Boolean(
    route.target === "desktop" &&
      route.attachedSessionId &&
      findChatHistoryStore(route.attachedSessionId),
  );
}

async function routeInbound(payload: MessagingAgentInboundPayload): Promise<void> {
  const label = BRIDGE_LABELS[payload.bridge] ?? payload.bridge;
  const routed = await resolveBridgeSession(payload);
  if (!(await mayInterruptActiveDesktop(payload)) && !(await waitForIdleChat(routed.store))) {
    await messagingSendBridgeReply(
      payload.bridge,
      payload.chatId,
      "Code Dweller is busy with another task right now — try again in a bit.",
      false,
    ).catch((error) => console.error("bridge busy reply delivery failed", error));
    return;
  }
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
    // The rewrite belongs to the session whose answer it is rewriting. Without
    // that owner the pass registered as an ownerless run and could not be
    // stopped from the active-runs list.
    spoken = (await rewriteForSpeech(reply, routed.store.getState().sessionId)) ?? reply;
  }
    try {
      await messagingSendBridgeReply(payload.bridge, payload.chatId, spoken, voiceOut);
    } catch (error) {
      console.error("bridge reply delivery failed", error);
    }
  } finally {
    // Only a bridge-owned background store needs the borrowed-from session's
    // counter restored; a turn that ran in a mounted surface never moved it.
    const attached = findChatHistoryStore(bridgeRouteSessionId(routed.route) ?? "");
    if (attached && routed.store !== attached) {
      await restoreDesktopInferenceCounter(attached);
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
      // "/route desktop" from a bridge means "attach me to the session on
      // screen", which is a presentation question and the one place this file
      // legitimately asks it.
      const desktopStore = focusedChatHistoryStore();
      const desktop = desktopStore?.getState();
      if (!desktop?.sessionId) {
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
    interrupt: (replacementText) =>
      replacementText
        ? chatStore.getState().interruptActive(replacementText)
        : chatStore.getState().stopActive(),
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
      const sessionId = chatStore.getState().sessionId;
      if (!sessionId) return { ok: false, reason: "No owning session." };
      const result = await sessionLoopCreate({
        sessionId,
        prompt,
        intervalCount,
        intervalUnit,
      });
      return { ok: result.ok, reason: result.reason };
    },
    listLoops: async (): Promise<SlashLoopEntry[]> => {
      const sessionId = chatStore.getState().sessionId;
      if (!sessionId) return [];
      return (await sessionLoopList(sessionId)).map((loop) => ({
        id: loop.id,
        title: loop.prompt,
        taskDescription: loop.prompt,
        intervalCount: loop.intervalCount,
        intervalUnit: loop.intervalUnit,
        enabled: loop.enabled,
        nextRunAt: loop.nextRunAt,
      }));
    },
    stopLoop: async (target) => {
      const sessionId = chatStore.getState().sessionId;
      if (!sessionId) return { ok: false, reason: "No owning session." };
      const loops = await sessionLoopList(sessionId);
      const index = Number.parseInt(target, 10);
      const match =
        Number.isFinite(index) && index >= 1 && index <= loops.length
          ? loops[index - 1]
          : loops.find((pulse) => pulse.id === target);
      if (!match) return { ok: false, reason: "no matching loop" };
      const result = await sessionLoopStop(sessionId, match.id);
      return { ok: result.ok, reason: result.reason };
    },
    armPlanFirst: () => chatStore.getState().armPlanFirst(),
    getPlanArtifact: () => {
      // A bridge conversation is attached to a session; it reports that
      // session's plan, not whichever plan was last projected.
      const current = planProjectionForSession(
        usePlanArtifactStore.getState(),
        chatStore.getState().sessionId,
      ).current;
      return current ? { planId: current.planId, status: current.status } : null;
    },
    respondToPlan: async (decision, note) => {
      const store = usePlanArtifactStore.getState();
      const planOwner = chatStore.getState().sessionId;
      if (decision === "accept") return store.accept(planOwner);
      if (decision === "reject") return store.reject(planOwner, note ?? "");
      return store.cancel(planOwner);
    },
    getPendingPermissions: async () => {
      await usePermissionStore.getState().initialize(chatStore.getState().sessionId).catch(() => undefined);
      return activePermissionRequests(chatStore.getState().sessionId);
    },
    respondToPermission: (requestId, decision, context) =>
      usePermissionStore.getState().respond(requestId, decision, context),
    getPermissionMode: async () => {
      // The bridge conversation is a session; its mode governs its own turns.
      const store = useAutonomousModeStore.getState();
      const owner = routed.store.getState().sessionId;
      if (!store.loadedSessions[owner ?? " unscoped"]) await store.load(owner);
      return deriveMode(autonomousSnapshotForSession(useAutonomousModeStore.getState(), owner));
    },
    setPermissionMode: async (mode) => {
      const store = useAutonomousModeStore.getState();
      const owner = routed.store.getState().sessionId;
      if (mode === "fafo") {
        await store.setFafo(true, owner);
      } else {
        await store.setMode(mode, owner);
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
    if (!(await waitForIdleChat(chatStore))) {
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
    const conversationKey = bridgeConversationKey(payload);
    const previous = queuesByConversation.get(conversationKey) ?? Promise.resolve();
    const next = previous.then(() => routeInbound(payload)).catch(() => undefined);
    queuesByConversation.set(conversationKey, next);
    void next.finally(() => {
      if (queuesByConversation.get(conversationKey) === next) queuesByConversation.delete(conversationKey);
    });
  });
}
