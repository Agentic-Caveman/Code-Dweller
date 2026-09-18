import { afterEach, describe, expect, test } from "bun:test";
import {
  chatHistoryStoreForSessionId,
  createChatHistoryStore,
  resetChatHistoryRegistryForTests,
} from "../src/stores/chatHistoryStore";

afterEach(() => resetChatHistoryRegistryForTests());

describe("isolated chat session stores", () => {
  test("a bridge runtime can change session and mode without changing the desktop runtime", () => {
    const desktop = createChatHistoryStore();
    const bridge = createChatHistoryStore();
    desktop.setState({ sessionId: "desktop-1", interactionMode: "caveman" });
    bridge.setState({ sessionId: "bridge-1", interactionMode: "code" });

    expect(desktop.getState().sessionId).toBe("desktop-1");
    expect(desktop.getState().interactionMode).toBe("caveman");
    expect(bridge.getState().sessionId).toBe("bridge-1");
    expect(bridge.getState().interactionMode).toBe("code");
  });

  test("a mounted surface can route its session-owned events to its own store", () => {
    const surface = chatHistoryStoreForSessionId("dual-surface-session");

    expect(chatHistoryStoreForSessionId("dual-surface-session")).toBe(surface);
  });

  test("reasoning selections remain owned by each mounted session surface", () => {
    const left = createChatHistoryStore();
    const right = createChatHistoryStore();

    left.setState({ sessionId: "reasoning-left", cavemanReasoningEffort: "low" });
    right.setState({ sessionId: "reasoning-right", cavemanReasoningEffort: "xhigh" });

    expect(left.getState().cavemanReasoningEffort).toBe("low");
    expect(right.getState().cavemanReasoningEffort).toBe("xhigh");
  });
});
