import { describe, expect, test } from "bun:test";
import {
  attachBridgeRouteToDesktop,
  bridgeConversationKey,
  bridgeRouteSessionId,
  getBridgeSessionRoute,
  resetBridgeSessionRoutesForTests,
  selectPrivateBridgeRoute,
  type BridgeSessionRoute,
} from "../src/lib/bridgeSessionRoutes";

function privateRoute(): BridgeSessionRoute {
  return {
    conversationKey: "telegram:chat-123",
    privateSessionId: "private-1",
    target: "bridge",
    attachedSessionId: null,
    updatedAt: "2026-07-10T00:00:00.000Z",
  };
}

describe("bridge session routes", () => {
  test("conversation identity is bridge plus stable chat id", () => {
    expect(bridgeConversationKey({ bridge: "telegram", chatId: "chat-123" })).toBe(
      "telegram:chat-123",
    );
  });

  test("desktop attachment pins an exact session without replacing the private session", () => {
    resetBridgeSessionRoutesForTests();
    const attached = attachBridgeRouteToDesktop(privateRoute(), "desktop-9");
    expect(bridgeRouteSessionId(attached)).toBe("desktop-9");
    expect(attached.privateSessionId).toBe("private-1");
    expect(getBridgeSessionRoute(attached.conversationKey)).toEqual(attached);
  });

  test("returning to bridge restores the original private session", () => {
    resetBridgeSessionRoutesForTests();
    const attached = attachBridgeRouteToDesktop(privateRoute(), "desktop-9");
    const restored = selectPrivateBridgeRoute(attached);
    expect(restored.target).toBe("bridge");
    expect(restored.attachedSessionId).toBeNull();
    expect(bridgeRouteSessionId(restored)).toBe("private-1");
  });
});
