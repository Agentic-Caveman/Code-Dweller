import { act, createElement } from "react";
import TestRenderer from "react-test-renderer";
import { expect, mock, test } from "bun:test";
import type { ChatHistoryStoreHook } from "../stores/chatHistoryStore";

mock.module("@tauri-apps/api/event", () => ({
  TauriEvent: {},
  emit: async () => undefined,
  emitTo: async () => undefined,
  listen: async () => () => undefined,
  once: async () => () => undefined,
}));

const { IntegrationSectionContent } = await import("./ModelControlCenter");
const { useExtensionsStore } = await import("../stores/extensionsStore");

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

test("Integrations mounts ExtensionsPanel under the focused session provider", async () => {
  const state = { incognito: false, sessionId: "focused-session-42", incognitoSessionId: null };
  const sessionStore = Object.assign(
    (selector: (current: typeof state) => unknown) => selector(state),
    { getState: () => state, subscribe: () => () => undefined },
  ) as unknown as ChatHistoryStoreHook;
  const snapshot = {
    registryRevision: 1,
    entries: [],
    plugins: {
      "session-plugin": {
        manifest: {
          schemaVersion: 1,
          id: "session-plugin",
          version: "1.0.0",
          description: "Session scoped plugin",
          skills: "skills",
          commands: null,
          hooks: null,
          mcpServers: null,
          agents: null,
          alwaysOn: { skill: "focus", defaultEnabled: false, scope: "session" },
        },
        sourceUri: "C:\\plugins\\session-plugin",
        sourceRevision: null,
        digest: "a".repeat(64),
        enabled: false,
        diagnostics: [],
      },
    },
    alwaysOn: {},
  };
  useExtensionsStore.setState({ snapshot });
  let renderer!: TestRenderer.ReactTestRenderer;

  await act(async () => {
    renderer = TestRenderer.create(createElement(IntegrationSectionContent, {
      activeSection: "extensions",
      sessionStore,
    }));
  });

  expect(renderer.root.findByProps({ "data-extensions-management-section": true })).toBeDefined();
  expect(renderer.root.findByProps({ "aria-label": "Always-on for session-plugin in this session" }).props.checked).toBe(false);
  await act(async () => renderer.unmount());
});
