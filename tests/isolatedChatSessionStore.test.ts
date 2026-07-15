import { describe, expect, test } from "bun:test";
import { createChatHistoryStore } from "../src/stores/chatHistoryStore";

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
});
