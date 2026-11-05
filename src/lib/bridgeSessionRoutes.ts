import { createSession } from "../ipc/sessions";
import type { MessagingAgentInboundPayload } from "../ipc/messaging";

export type BridgeSessionTarget = "bridge" | "desktop";

export interface BridgeSessionRoute {
  conversationKey: string;
  privateSessionId: string;
  target: BridgeSessionTarget;
  attachedSessionId: string | null;
  updatedAt: string;
}

interface BridgeSessionRouteSnapshot {
  version: 1;
  routes: Record<string, BridgeSessionRoute>;
}

const STORAGE_KEY = "code-dweller.bridge-session-routes.v1";
let memorySnapshot: BridgeSessionRouteSnapshot = { version: 1, routes: {} };
let loaded = false;

function storage(): Storage | null {
  try {
    return globalThis.localStorage ?? null;
  } catch {
    return null;
  }
}

function loadSnapshot(): BridgeSessionRouteSnapshot {
  if (loaded) return memorySnapshot;
  loaded = true;
  let raw: string | null = null;
  try {
    raw = storage()?.getItem(STORAGE_KEY) ?? null;
  } catch {
    return memorySnapshot;
  }
  if (!raw) return memorySnapshot;
  try {
    const parsed = JSON.parse(raw) as Partial<BridgeSessionRouteSnapshot>;
    if (parsed.version === 1 && parsed.routes && typeof parsed.routes === "object") {
      memorySnapshot = { version: 1, routes: parsed.routes };
    }
  } catch {
    // Corrupt route metadata must never prevent messaging from starting. The
    // next accepted bridge message recreates a clean private-session route.
  }
  return memorySnapshot;
}

function persistSnapshot(): void {
  try {
    storage()?.setItem(STORAGE_KEY, JSON.stringify(memorySnapshot));
  } catch {
    // In-memory routing remains valid for the running app if web storage is
    // unavailable; persistence resumes automatically on the next write.
  }
}

function writeRoute(route: BridgeSessionRoute): BridgeSessionRoute {
  const snapshot = loadSnapshot();
  memorySnapshot = {
    version: 1,
    routes: { ...snapshot.routes, [route.conversationKey]: route },
  };
  persistSnapshot();
  return route;
}

export function bridgeConversationKey(
  payload: Pick<MessagingAgentInboundPayload, "bridge" | "chatId"> & Partial<Pick<MessagingAgentInboundPayload, "senderId">>,
): string {
  return payload.senderId ? JSON.stringify([payload.bridge, payload.chatId, payload.senderId]) : `${payload.bridge}:${payload.chatId}`;
}

export function getBridgeSessionRoute(conversationKey: string): BridgeSessionRoute | null {
  return loadSnapshot().routes[conversationKey] ?? null;
}

export async function ensureBridgeSessionRoute(conversationKey: string): Promise<BridgeSessionRoute> {
  const existing = getBridgeSessionRoute(conversationKey);
  if (existing?.privateSessionId) return existing;
  const session = await createSession();
  return writeRoute({
    conversationKey,
    privateSessionId: session.sessionId,
    target: "bridge",
    attachedSessionId: null,
    updatedAt: new Date().toISOString(),
  });
}

export function attachBridgeRouteToDesktop(
  route: BridgeSessionRoute,
  sessionId: string,
): BridgeSessionRoute {
  return writeRoute({
    ...route,
    target: "desktop",
    attachedSessionId: sessionId,
    updatedAt: new Date().toISOString(),
  });
}

export function selectPrivateBridgeRoute(route: BridgeSessionRoute): BridgeSessionRoute {
  return writeRoute({
    ...route,
    target: "bridge",
    attachedSessionId: null,
    updatedAt: new Date().toISOString(),
  });
}

export async function replacePrivateBridgeSession(route: BridgeSessionRoute): Promise<BridgeSessionRoute> {
  const session = await createSession();
  return writeRoute({
    ...route,
    privateSessionId: session.sessionId,
    target: "bridge",
    attachedSessionId: null,
    updatedAt: new Date().toISOString(),
  });
}

export function bridgeRouteSessionId(route: BridgeSessionRoute): string {
  return route.target === "desktop" && route.attachedSessionId
    ? route.attachedSessionId
    : route.privateSessionId;
}

/** Test-only reset that also makes route persistence deterministic in Bun. */
export function resetBridgeSessionRoutesForTests(): void {
  memorySnapshot = { version: 1, routes: {} };
  loaded = true;
  try {
    storage()?.removeItem(STORAGE_KEY);
  } catch {
    // Tests running without a browser storage implementation use memory only.
  }
}
