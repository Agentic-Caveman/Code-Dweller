import { act, createElement } from "react";
import TestRenderer from "react-test-renderer";
import { beforeEach, describe, expect, test, vi } from "vitest";
import { useMessagingStore } from "../../stores/messagingStore";
import type { MessagingState } from "../../ipc/messaging";
import { SessionBridgeTags } from "./SessionBridgeTags";
import { BridgeConversationStatus } from "./BridgeConversationStatus";

vi.mock("../../stores/sessionCatalog", () => ({ listSessionCatalog: vi.fn().mockResolvedValue([]) }));

const unbind = vi.fn();
const bindings = [
  { bridge: "telegram" as const, sessionId: "session-a", revision: 1 },
  { bridge: "discord" as const, sessionId: "session-b", revision: 2 },
];
beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  unbind.mockReset().mockResolvedValue(undefined);
  useMessagingStore.setState({
    unbindSession: unbind,
    state: { sessionBindings: bindings } as MessagingState,
  });
});

describe("per-session bridge disconnection", () => {
  test("header icon offers session-only disconnect, never account logout", async () => {
    let renderer!: TestRenderer.ReactTestRenderer;
    await act(async () => {
      renderer = TestRenderer.create(createElement(SessionBridgeTags, { sessionId: "session-a", interactive: true }));
    });
    expect(renderer.root.findAllByProps({ "data-bridge-session-tag": "discord" })).toHaveLength(0);
    const menu = renderer.root.findByProps({ "aria-label": "Telegram session connection options" });
    expect(menu.type).toBe("summary");
    const disconnect = renderer.root.findByProps({ "data-bridge-session-disconnect": "telegram" });
    await act(async () => disconnect.props.onClick({ stopPropagation: vi.fn() }));
    expect(unbind).toHaveBeenCalledExactlyOnceWith("telegram", "session-a");
    await act(async () => renderer.unmount());
  });

  test("session list tags remain non-interactive inside their parent row button", async () => {
    let renderer!: TestRenderer.ReactTestRenderer;
    await act(async () => {
      renderer = TestRenderer.create(createElement(SessionBridgeTags, { sessionId: "session-a" }));
    });
    expect(renderer.root.findAllByProps({ "data-bridge-session-tag": "telegram" })).toHaveLength(1);
    expect(renderer.root.findAllByType("button")).toHaveLength(0);
    expect(renderer.root.findAllByType("summary")).toHaveLength(0);
    await act(async () => renderer.unmount());
  });

  test("MCC provides the same disconnect for the bound conversation only", async () => {
    let renderer!: TestRenderer.ReactTestRenderer;
    await act(async () => {
      renderer = TestRenderer.create(createElement(BridgeConversationStatus, { bridge: "telegram" }));
    });
    await act(async () => {
      renderer.root.findByProps({ "data-bridge-conversation-unbind": "telegram" }).props.onClick();
    });
    expect(unbind).toHaveBeenCalledExactlyOnceWith("telegram", "session-a");
    await act(async () => renderer.unmount());
  });

  test("MCC omits disconnect when the bridge has no session binding", async () => {
    useMessagingStore.setState({ state: { sessionBindings: [] } as MessagingState });
    let renderer!: TestRenderer.ReactTestRenderer;
    await act(async () => {
      renderer = TestRenderer.create(createElement(BridgeConversationStatus, { bridge: "telegram" }));
    });
    expect(renderer.root.findAllByProps({ "data-bridge-conversation-unbind": "telegram" })).toHaveLength(0);
    await act(async () => renderer.unmount());
  });
});
