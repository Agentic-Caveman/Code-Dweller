import { afterEach, beforeAll, describe, expect, test, vi } from "vitest";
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
  requestIdleCallback: (_callback?: () => void) => 1,
  cancelIdleCallback: () => undefined,
  setTimeout: globalThis.setTimeout.bind(globalThis),
  clearTimeout: globalThis.clearTimeout.bind(globalThis),
};

const documentStub = {
  body: {},
  documentElement: { dataset: {} as Record<string, string> },
  activeElement: null,
  querySelector: (_selector?: string) => null,
  querySelectorAll: () => [],
};

class StubMutationObserver {
  static callback: MutationCallback;
  constructor(callback: MutationCallback) { StubMutationObserver.callback = callback; }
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
  test("new controls get labels without revisiting the whole chat document", () => {
    vi.useFakeTimers();
    const timeout = vi.spyOn(windowStub, "setTimeout").mockImplementation(globalThis.setTimeout.bind(globalThis));
    const clear = vi.spyOn(windowStub, "clearTimeout").mockImplementation(globalThis.clearTimeout.bind(globalThis));
    class ElementStub {
      dataset = {};
      isConnected = true;
      textContent = "Copy response";
      attributes = new Map<string, string>();
      getAttribute(name: string) { return this.attributes.get(name) ?? null; }
      setAttribute(name: string, value: string) { this.attributes.set(name, value); }
      matches(selector: string) { return selector.startsWith("button,"); }
      querySelectorAll() { return []; }
      closest() { return null; }
      contains(other: unknown) { return other === this; }
    }
    Object.assign(globalThis, { HTMLElement: ElementStub });
    const button = new ElementStub();
    let documentScans = 0;
    const query = vi.spyOn(documentStub, "querySelectorAll").mockImplementation((...args: unknown[]) => {
      if (String(args[0]).startsWith("button,")) documentScans++;
      return [];
    });
    let renderer: ReturnType<typeof TestRenderer.create> | undefined;
    try {
      act(() => { renderer = TestRenderer.create(createElement(AccessibilityRuntime)); });
      act(() => {
        StubMutationObserver.callback([{ addedNodes: [button], target: documentStub.body }] as unknown as MutationRecord[], {} as MutationObserver);
        vi.advanceTimersByTime(400);
      });
      expect(button.getAttribute("aria-label")).toBe("Copy response");
      expect(button.getAttribute("data-help")).toBe("Copy response.");
      expect(documentScans).toBe(0);
    } finally {
      act(() => renderer?.unmount());
      query.mockRestore();
      timeout.mockRestore();
      clear.mockRestore();
      vi.useRealTimers();
    }
  });

  test("an open native Git dialog keeps keyboard focus ahead of a background permission dialog", () => {
    const focused = vi.fn();
    const modal = { querySelectorAll: () => [], getClientRects: () => [{}], focus: focused };
    const background = { querySelectorAll: () => [], getClientRects: () => [{}], focus: vi.fn() };
    const query = vi.spyOn(documentStub, "querySelector").mockImplementation((selector?: string) =>
      (selector === "dialog[open]" ? modal : background) as never);
    const nativeTimeout = windowStub.setTimeout;
    const idle = vi.spyOn(windowStub, "requestIdleCallback").mockImplementation((callback) => { callback?.(); return 1; });
    windowStub.setTimeout = ((callback: () => void) => { callback(); return 1; }) as typeof windowStub.setTimeout;
    Object.assign(globalThis, { HTMLElement: class {} });
    let renderer: ReturnType<typeof TestRenderer.create>;
    try {
      act(() => { renderer = TestRenderer.create(createElement(AccessibilityRuntime)); });
      expect(focused).toHaveBeenCalled();
      expect(background.focus).not.toHaveBeenCalled();
    } finally {
      act(() => renderer?.unmount());
      windowStub.setTimeout = nativeTimeout;
      query.mockRestore();
      idle.mockRestore();
    }
  });

  test("a dialog in a hidden chat cannot steal focus from the visible view", () => {
    const hidden = { querySelectorAll: () => [], getClientRects: () => [], focus: vi.fn() };
    const visible = { querySelectorAll: () => [], getClientRects: () => [{}], focus: vi.fn() };
    const query = vi.spyOn(documentStub, "querySelector").mockImplementation((selector?: string) =>
      (selector === "dialog[open]" ? null : hidden) as never);
    const queryAll = vi.spyOn(documentStub, "querySelectorAll").mockImplementation((...args: unknown[]) =>
      (String(args[0]).startsWith('[role="dialog"]') ? [hidden, visible] : []) as never);
    const idle = vi.spyOn(windowStub, "requestIdleCallback").mockImplementation((callback) => { callback?.(); return 1; });
    const timeout = vi.spyOn(windowStub, "setTimeout").mockImplementation(((callback: () => void) => { callback(); return 1; }) as typeof windowStub.setTimeout);
    Object.assign(globalThis, { HTMLElement: class {} });
    let renderer: ReturnType<typeof TestRenderer.create> | undefined;
    try {
      act(() => { renderer = TestRenderer.create(createElement(AccessibilityRuntime)); });
      expect(hidden.focus).not.toHaveBeenCalled();
      expect(visible.focus).toHaveBeenCalled();
    } finally {
      act(() => renderer?.unmount());
      query.mockRestore(); queryAll.mockRestore(); idle.mockRestore(); timeout.mockRestore();
    }
  });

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
