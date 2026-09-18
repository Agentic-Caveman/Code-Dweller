import { afterEach, beforeAll, describe, expect, test } from "vitest";
import { createElement } from "react";
import TestRenderer, { act } from "react-test-renderer";
import { AccessibilityRuntime } from "./AccessibilityRuntime";
import {
  createChatHistoryStore,
  findChatHistoryStore,
  registerChatHistoryStore,
  resetChatHistoryRegistryForTests,
} from "../stores/chatHistoryStore";
import { useSurfaceFocusStore } from "../stores/surfaceFocusStore";

const SESSION_ID = "accessibility-lifecycle-session";

const windowListeners = new Map<string, Set<EventListener>>();
const windowStub = {
  matchMedia: () => ({ matches: false }),
  addEventListener(type: string, listener: EventListener) {
    const listeners = windowListeners.get(type) ?? new Set<EventListener>();
    listeners.add(listener);
    windowListeners.set(type, listeners);
  },
  removeEventListener(type: string, listener: EventListener) {
    windowListeners.get(type)?.delete(listener);
  },
  requestIdleCallback: () => 1,
  cancelIdleCallback: () => undefined,
  setTimeout: globalThis.setTimeout.bind(globalThis),
  clearTimeout: globalThis.clearTimeout.bind(globalThis),
};

const documentStub = {
  body: {},
  documentElement: { dataset: {} as Record<string, string> },
  activeElement: null,
  querySelector: () => null,
  querySelectorAll: () => [],
};

class StubMutationObserver {
  observe() {}
  disconnect() {}
}

beforeAll(() => {
  Object.assign(globalThis, {
    IS_REACT_ACT_ENVIRONMENT: true,
    window: windowStub,
    document: documentStub,
    MutationObserver: StubMutationObserver,
  });
});

afterEach(() => {
  resetChatHistoryRegistryForTests();
  useSurfaceFocusStore.setState({ sessionBySurface: {}, focusedSurfaceId: null });
  windowListeners.clear();
});

describe("AccessibilityRuntime session message lifecycle", () => {
  test("registering a missing store keeps hooks stable and wires message updates", () => {
    useSurfaceFocusStore.setState({
      sessionBySurface: { "surface-1": SESSION_ID },
      focusedSurfaceId: "surface-1",
    });

    let renderer: ReturnType<typeof TestRenderer.create> | null = null;
    const hookWarnings: string[] = [];
    const originalConsoleError = console.error;
    console.error = (...args: unknown[]) => {
      const message = args.map(String).join(" ");
      if (/hook/i.test(message)) hookWarnings.push(message);
    };

    try {
      act(() => {
        renderer = TestRenderer.create(createElement(AccessibilityRuntime));
      });
      expect(findChatHistoryStore(SESSION_ID)).toBeNull();

      const store = createChatHistoryStore();
      act(() => {
        registerChatHistoryStore(store, SESSION_ID);
        renderer?.update(createElement(AccessibilityRuntime));
      });

      const streamingMessage = {
        id: "assistant-1",
        role: "assistant",
        content: "hello",
        status: "streaming",
        createdAt: 1,
      };
      act(() => {
        store.setState({ messages: [streamingMessage] });
      });
      act(() => {
        store.setState({ messages: [{ ...streamingMessage, status: "ready" }] });
      });

      expect(JSON.stringify(renderer?.toJSON())).toContain("Chat response complete.");
      expect(hookWarnings).toEqual([]);
    } finally {
      console.error = originalConsoleError;
      act(() => renderer?.unmount());
    }
  });
});
