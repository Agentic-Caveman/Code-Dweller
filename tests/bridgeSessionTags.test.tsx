import { afterEach, expect, test } from "bun:test";
import { act } from "react";
import TestRenderer from "react-test-renderer";
import { SessionBridgeTags } from "../src/components/messaging/SessionBridgeTags";
import { useMessagingStore } from "../src/stores/messagingStore";
import type { MessagingState } from "../src/ipc/messaging";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
afterEach(() => useMessagingStore.setState({ state: null }));

test("retagging shows a bridge only on its newly connected session", async () => {
  useMessagingStore.setState({ state: { sessionBindings: [
    { bridge: "discord", sessionId: "a", revision: 1 },
    { bridge: "telegram", sessionId: "b", revision: 2 },
    { bridge: "whatsapp", sessionId: "b", revision: 3 },
  ] } as MessagingState });
  let view!: TestRenderer.ReactTestRenderer;
  await act(async () => { view = TestRenderer.create(<><SessionBridgeTags sessionId="a" /><SessionBridgeTags sessionId="b" /></>); });
  expect(view.root.findAllByProps({ "data-session-bridge-tags": true })[0].findAllByProps({ "data-bridge-session-tag": "discord" })).toHaveLength(1);
  await act(async () => { useMessagingStore.setState({ state: { sessionBindings: [
    { bridge: "discord", sessionId: "b", revision: 4 },
    { bridge: "telegram", sessionId: "b", revision: 2 },
    { bridge: "whatsapp", sessionId: "b", revision: 3 },
  ] } as MessagingState }); });
  const groups = view.root.findAllByProps({ "data-session-bridge-tags": true });
  expect(groups).toHaveLength(1);
  expect(groups[0].findAllByProps({ "data-bridge-session-tag": "discord" })).toHaveLength(1);
  expect(groups[0].findAllByProps({ "data-bridge-session-tag": "telegram" })).toHaveLength(1);
  expect(groups[0].findAllByType("svg").map((icon) => icon.props["data-brand-mark"]))
    .toEqual(["discord", "telegram", "whatsapp"]);
  await act(async () => view.unmount());
});
