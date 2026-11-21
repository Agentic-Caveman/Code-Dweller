import { afterEach, expect, test } from "bun:test";
import { act } from "react";
import TestRenderer from "react-test-renderer";
import { BridgeConversationStatus } from "../src/components/messaging/BridgeConversationStatus";
import { useMessagingStore } from "../src/stores/messagingStore";
import type { MessagingState } from "../src/ipc/messaging";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const originalFetch = globalThis.fetch;
afterEach(() => { globalThis.fetch = originalFetch; useMessagingStore.setState({ state: null }); });

test("bridge settings show the conversation title and clear it when its tag moves", async () => {
  globalThis.fetch = (async () => new Response(JSON.stringify([{ sessionId: "a", title: "Website work" }, { sessionId: "b", title: "Release planning" }]))) as typeof fetch;
  const bind = (sessionId: string) => useMessagingStore.setState({ state: { sessionBindings: [{ bridge: "discord", sessionId, revision: 1 }] } as MessagingState });
  let view!: TestRenderer.ReactTestRenderer;
  await act(async () => { view = TestRenderer.create(<BridgeConversationStatus bridge="discord" />); });
  expect(JSON.stringify(view.toJSON())).toContain("No conversation selected");
  await act(async () => { bind("a"); });
  expect(JSON.stringify(view.toJSON())).toContain("Conversation: Website work");
  await act(async () => { bind("b"); });
  expect(JSON.stringify(view.toJSON())).toContain("Conversation: Release planning");
  expect(JSON.stringify(view.toJSON())).not.toContain("Website work");
  await act(async () => { useMessagingStore.setState({ state: null }); });
  expect(JSON.stringify(view.toJSON())).toContain("No conversation selected");
  await act(async () => view.unmount());
});
