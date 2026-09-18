import { afterEach, beforeAll, describe, expect, test, vi } from "vitest";
import { createElement, useEffect, type ReactNode } from "react";
import TestRenderer, { act } from "react-test-renderer";

// There is no webview to be the current one out here. Only the browser panel
// asks, and only for its own window label.
vi.mock("@tauri-apps/api/webviewWindow", () => ({
  getCurrentWebviewWindow: () => ({ label: "main" }),
}));

// Nor a Tauri event bus for the panels to subscribe to on mount. Their
// subscriptions are not what is under test; where they render is.
vi.mock("@tauri-apps/api/event", () => ({
  listen: async () => () => undefined,
  emit: async () => undefined,
}));

import { AgentViewportPanel } from "../components/AgentViewportPanel";
import { BrowserPanePanel } from "../components/BrowserPanePanel";
import { BuiltInConsolePanel } from "../components/BuiltInConsolePanel";
import { ChatHistoryStoreProvider, useChatHistoryStoreForSurface } from "./chatHistoryContext";
import {
  chatHistoryStoreForSessionId,
  createChatHistoryStore,
  registerChatHistoryStore,
  resetChatHistoryRegistryForTests,
  type ChatHistoryStoreHook,
} from "./chatHistoryStore";
import {
  CodeModeStoreProvider,
  useCodeModeStoreForSurface,
  useOwnedCodeModeStore,
} from "./codeModeContext";
import {
  adoptBlankCodeModeStore,
  codeModeStoreForSessionId,
  createCodeModeStore,
  forgetCodeModeSession,
  registeredCodeModeSessionIds,
  type CodeModeStoreHook,
} from "./codeModeStore";
import {
  codeModeStoreRenderedBySurface,
  storeRenderedBySurface,
  useSurfaceChatStore,
  useSurfaceFocusStore,
} from "./surfaceFocusStore";
import { FocusedSurfacePanelProviders, SurfacePanelProviders } from "./surfacePanelProviders";

/**
 * The provider boundary between a surface and the panels it owns but does not
 * render.
 *
 * The global dock sits outside every `ChatSurface`, so the panels drawn there
 * inherited no owner and threw on their first render. The bug is a topology
 * bug, so these drive the topology: a surface publishing what it renders, an
 * app-level bridge re-providing it, and the real panels underneath — not a
 * panel handed a store by a test.
 */

const windowListeners = new Map<string, Set<EventListener>>();
const windowStub = {
  matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }),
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
  requestAnimationFrame: (callback: FrameRequestCallback) =>
    globalThis.setTimeout(() => callback(0), 0),
  cancelAnimationFrame: (handle: number) => globalThis.clearTimeout(handle),
  setTimeout: globalThis.setTimeout.bind(globalThis),
  clearTimeout: globalThis.clearTimeout.bind(globalThis),
  setInterval: globalThis.setInterval.bind(globalThis),
  clearInterval: globalThis.clearInterval.bind(globalThis),
  getComputedStyle: () => ({ getPropertyValue: () => "" }),
  location: { search: "", href: "http://localhost/", origin: "http://localhost" },
  innerWidth: 1600,
  innerHeight: 900,
  devicePixelRatio: 1,
};

const documentStub = {
  body: {},
  documentElement: { dataset: {} as Record<string, string> },
  activeElement: null,
  querySelector: () => null,
  querySelectorAll: () => [],
  addEventListener() {},
  removeEventListener() {},
};

class StubObserver {
  observe() {}
  unobserve() {}
  disconnect() {}
}

beforeAll(() => {
  Object.assign(globalThis, {
    IS_REACT_ACT_ENVIRONMENT: true,
    window: windowStub,
    document: documentStub,
    location: windowStub.location,
    getComputedStyle: windowStub.getComputedStyle,
    requestAnimationFrame: windowStub.requestAnimationFrame,
    cancelAnimationFrame: windowStub.cancelAnimationFrame,
    MutationObserver: StubObserver,
    ResizeObserver: StubObserver,
  });
});

/** What a panel resolved through the context hooks on its last render. */
interface ResolvedOwner {
  chat: ChatHistoryStoreHook | null;
  codeMode: CodeModeStoreHook | null;
}

function newOwnerRecord(): ResolvedOwner {
  return { chat: null, codeMode: null };
}

/** Stands in for a docked panel: it asks for its owner exactly as they do. */
function PanelProbe({ resolved }: { resolved: ResolvedOwner }) {
  resolved.codeMode = useCodeModeStoreForSurface();
  resolved.chat = useChatHistoryStoreForSurface();
  return null;
}

/** App's `PanelChrome` reads Code Mode; the chrome slot is inside the boundary too. */
function ChromeProbe({ resolved, children }: { resolved: ResolvedOwner; children?: ReactNode }) {
  resolved.codeMode = useCodeModeStoreForSurface();
  return createElement("chrome", null, children);
}

/**
 * `ChatSurface`'s ownership half: the store resolution, the routing effect and
 * the two providers, in the order the real surface runs them.
 */
function Surface({
  surfaceId,
  sessionId,
  children,
}: {
  surfaceId: string;
  sessionId: string | null;
  children?: ReactNode;
}) {
  const chatStore = useSurfaceChatStore(surfaceId, sessionId);
  const surfaceSessionId = chatStore((state) => state.sessionId);
  const codeModeStore = useOwnedCodeModeStore(surfaceId, sessionId, surfaceSessionId);
  const setSurfaceSession = useSurfaceFocusStore((state) => state.setSurfaceSession);
  useEffect(() => {
    setSurfaceSession(surfaceId, surfaceSessionId);
  }, [setSurfaceSession, surfaceId, surfaceSessionId]);
  return createElement(
    ChatHistoryStoreProvider,
    { store: chatStore },
    createElement(CodeModeStoreProvider, { store: codeModeStore }, children),
  );
}

const surface = (surfaceId: string, sessionId: string | null, children?: ReactNode) =>
  createElement(Surface, { surfaceId, sessionId, key: surfaceId }, children);
const probe = (resolved: ResolvedOwner) => createElement(PanelProbe, { resolved, key: "probe" });
const focusedPanels = (children: ReactNode) =>
  createElement(FocusedSurfacePanelProviders, { key: "bridge" }, children);
const panelsFor = (surfaceId: string, children: ReactNode) =>
  createElement(SurfacePanelProviders, { surfaceId, key: `bridge:${surfaceId}` }, children);

/** A registered session, without touching the backend to make one. */
function ownedSession(sessionId: string): ChatHistoryStoreHook {
  const store = createChatHistoryStore();
  store.setState({ sessionId, saveCurrentSession: async () => null });
  registerChatHistoryStore(store, sessionId);
  return store;
}

let renderers: TestRenderer.ReactTestRenderer[] = [];

function render(element: ReactNode): TestRenderer.ReactTestRenderer {
  let renderer!: TestRenderer.ReactTestRenderer;
  act(() => {
    renderer = TestRenderer.create(createElement("app", null, element));
  });
  renderers.push(renderer);
  return renderer;
}

afterEach(() => {
  act(() => {
    for (const renderer of renderers) renderer.unmount();
  });
  renderers = [];
  for (const sessionId of registeredCodeModeSessionIds()) forgetCodeModeSession(sessionId);
  for (const surfaceId of ["surface-1", "surface-2"]) {
    useSurfaceFocusStore.getState().releaseSurface(surfaceId);
  }
  resetChatHistoryRegistryForTests();
  useSurfaceFocusStore.setState({ sessionBySurface: {}, focusedSurfaceId: null });
  windowListeners.clear();
});

describe("global panels resolve the owner of the surface they belong to", () => {
  test("a blank primary surface still owns Project Root's chat and Code Mode runtimes", () => {
    const resolved = newOwnerRecord();
    const surfaceOwner = newOwnerRecord();

    render([
      surface("surface-1", null, probe(surfaceOwner)),
      focusedPanels(probe(resolved)),
    ]);

    // The blank surface is a real presentation target with real runtimes; what
    // it does not have is a session id, which is why the panel cannot be given
    // its owner by looking one up.
    expect(useSurfaceFocusStore.getState().focusedSurfaceId).toBe("surface-1");
    expect(resolved.chat).toBe(surfaceOwner.chat);
    expect(resolved.codeMode).toBe(surfaceOwner.codeMode);
    expect(resolved.chat).toBe(storeRenderedBySurface("surface-1"));
    expect(resolved.codeMode).toBe(codeModeStoreRenderedBySurface("surface-1"));
    expect(resolved.codeMode?.getState().sessionId).toBeNull();
  });

  test("the runtimes that mint the first session survive the render before routing adopts it", async () => {
    const resolved = newOwnerRecord();
    const shell = (sessionId: string | null) =>
      createElement("app", null, [surface("surface-1", sessionId), focusedPanels(probe(resolved))]);
    const renderer = render(shell(null));

    const blankChat = resolved.chat as ChatHistoryStoreHook;
    const blankCodeMode = resolved.codeMode as CodeModeStoreHook;
    expect(blankChat).not.toBeNull();
    expect(blankCodeMode).not.toBeNull();
    // Project Root's own action, on the runtime the panel was handed. The chat
    // carries the same root so adoption has nothing to push to the backend —
    // what is under test here is the lifecycle, not the IPC.
    act(() => {
      blankCodeMode.setState({ workspaceRoot: "E:/picked-before-first-send" });
      blankChat.setState({ workspaceRoot: "E:/picked-before-first-send" });
    });

    // The blank chat mints its own first session, exactly as it does on send.
    // That is a store update, so it re-renders the surface immediately — one
    // render BEFORE the routing effect, with the route still null. A blank slot
    // retired on "the store has an id now" would hand that render a second
    // blank store and drop the session that was just created.
    await act(async () => {
      blankChat.setState({ sessionId: "session-a" });
      registerChatHistoryStore(blankChat, "session-a");
    });

    expect(resolved.chat).toBe(blankChat);
    expect(resolved.codeMode).toBe(blankCodeMode);
    expect(storeRenderedBySurface("surface-1")).toBe(blankChat);
    expect(codeModeStoreRenderedBySurface("surface-1")).toBe(blankCodeMode);
    // Routing adopted the real id rather than seeing null a second time.
    expect(useSurfaceFocusStore.getState().sessionBySurface["surface-1"]).toBe("session-a");
    expect(chatHistoryStoreForSessionId("session-a")).toBe(blankChat);
    // And Code Mode adopted the same blank instance, so the root picked before
    // the session existed is still there.
    expect(codeModeStoreForSessionId("session-a")).toBe(blankCodeMode);
    expect(blankCodeMode.getState().sessionId).toBe("session-a");
    expect(blankCodeMode.getState().workspaceRoot).toBe("E:/picked-before-first-send");

    // The shell now re-renders with the routed session, as `App` does once
    // routing has landed. Same runtimes, resolved by id this time.
    act(() => {
      renderer.update(shell("session-a"));
    });
    expect(resolved.chat).toBe(blankChat);
    expect(resolved.codeMode).toBe(blankCodeMode);

    // Routed back to no session, the surface starts empty. The handoff is over,
    // so the retired slots must not resurrect the runtimes session A now owns.
    act(() => {
      renderer.update(shell(null));
    });
    expect(resolved.chat).not.toBe(blankChat);
    expect(resolved.codeMode).not.toBe(blankCodeMode);
    expect(resolved.chat?.getState().sessionId).toBeNull();
    expect(resolved.codeMode?.getState().sessionId).toBeNull();
    expect(codeModeStoreForSessionId("session-a")).toBe(blankCodeMode);
  });

  test("adoption binds the blank Code Mode runtime to the session, never a copy", async () => {
    const owner = createChatHistoryStore();
    owner.setState({ sessionId: "session-a", saveCurrentSession: async () => null });
    registerChatHistoryStore(owner, "session-a");
    const blank = createCodeModeStore(null);

    await act(async () => {
      await adoptBlankCodeModeStore(blank, "session-a");
    });

    expect(codeModeStoreForSessionId("session-a")).toBe(blank);
    expect(blank.getState().sessionId).toBe("session-a");
  });

  test("an owned surface hands the panel its session's runtimes and no other's", () => {
    const storeA = ownedSession("session-a");
    const storeB = ownedSession("session-b");
    const codeModeB = codeModeStoreForSessionId("session-b");
    const resolved = newOwnerRecord();

    render([surface("surface-1", "session-a"), focusedPanels(probe(resolved))]);

    expect(resolved.chat).toBe(storeA);
    expect(resolved.codeMode).toBe(codeModeStoreForSessionId("session-a"));
    expect(resolved.chat).not.toBe(storeB);
    expect(resolved.codeMode).not.toBe(codeModeB);

    // Writing through the panel reaches session A, and B never hears about it.
    act(() => {
      resolved.codeMode?.setState({ activeFilePath: "src/opened-from-the-panel.ts" });
    });
    expect(codeModeStoreForSessionId("session-a").getState().activeFilePath).toBe(
      "src/opened-from-the-panel.ts",
    );
    expect(codeModeB.getState().activeFilePath).toBeNull();
  });

  test("focusing the second surface repoints the one global panel at its session", () => {
    const storeA = ownedSession("session-a");
    const storeB = ownedSession("session-b");
    const codeModeA = codeModeStoreForSessionId("session-a");
    const resolved = newOwnerRecord();

    render([
      surface("surface-1", "session-a"),
      surface("surface-2", "session-b"),
      focusedPanels(probe(resolved)),
    ]);

    act(() => {
      useSurfaceFocusStore.getState().focusSurface("surface-1");
    });
    expect(resolved.chat).toBe(storeA);
    expect(resolved.codeMode).toBe(codeModeA);
    act(() => {
      resolved.codeMode?.setState({ activeFilePath: "src/a.ts" });
    });

    act(() => {
      useSurfaceFocusStore.getState().focusSurface("surface-2");
    });
    expect(resolved.chat).toBe(storeB);
    expect(resolved.codeMode).toBe(codeModeStoreForSessionId("session-b"));
    // A is still A: focus moved which store the panel renders, not its contents.
    expect(codeModeA.getState().activeFilePath).toBe("src/a.ts");
  });

  test("a focused workstation panel still bridges global chrome to its named session owner", () => {
    const storeA = ownedSession("session-a");
    const codeModeA = codeModeStoreForSessionId("session-a");
    const resolved = newOwnerRecord();

    render(focusedPanels(probe(resolved)));
    act(() => {
      useSurfaceFocusStore.getState().setSurfaceSession("panel:session-a:files", "session-a");
      useSurfaceFocusStore.getState().focusSurface("panel:session-a:files");
    });

    expect(resolved.chat).toBe(storeA);
    expect(resolved.codeMode).toBe(codeModeA);
  });

  test("the routed surface keeps the panel's owner after its own chat unmounts", () => {
    const storeA = ownedSession("session-a");
    const resolved = newOwnerRecord();
    const shell = (chatMounted: boolean) =>
      createElement("app", null, [
        chatMounted ? surface("surface-1", "session-a") : null,
        focusedPanels(probe(resolved)),
      ]);

    const renderer = render(shell(true));
    expect(resolved.chat).toBe(storeA);

    // Leaving Chat for Models or Sessions unmounts the surface. The logical
    // surface outlives the mount, so the open panel must not lose its owner.
    act(() => {
      renderer.update(shell(false));
    });

    expect(useSurfaceFocusStore.getState().focusedSurfaceId).toBe("surface-1");
    expect(storeRenderedBySurface("surface-1")).toBe(storeA);
    expect(resolved.chat).toBe(storeA);
    expect(resolved.codeMode).toBe(codeModeStoreForSessionId("session-a"));
  });

  test("releasing a surface retires both rendered registries and leaves no stale owner", () => {
    ownedSession("session-a");
    ownedSession("session-b");
    const resolved = newOwnerRecord();

    render([
      surface("surface-1", "session-a"),
      surface("surface-2", "session-b"),
      panelsFor("surface-2", probe(resolved)),
    ]);
    expect(resolved.chat).not.toBeNull();

    act(() => {
      useSurfaceFocusStore.getState().releaseSurface("surface-2");
    });

    expect(storeRenderedBySurface("surface-2")).toBeNull();
    expect(codeModeStoreRenderedBySurface("surface-2")).toBeNull();
    // No owner to hand down means nothing renders — never a substitute store.
    expect(useSurfaceFocusStore.getState().focusedSurfaceId).toBe("surface-1");
    expect(useSurfaceFocusStore.getState().sessionBySurface["surface-2"]).toBeUndefined();
  });

  test("a bridge over a surface that has published nothing renders no children", () => {
    const resolved = newOwnerRecord();
    render(panelsFor("surface-9", probe(resolved)));
    expect(resolved.chat).toBeNull();
    expect(resolved.codeMode).toBeNull();
  });
});

describe("every globally docked panel renders under its owner", () => {
  const chrome = ({ children }: { children?: ReactNode }) => createElement("chrome", null, children);

  function mountDockedPanel(panel: ReactNode) {
    ownedSession("session-a");
    return render([surface("surface-1", "session-a"), focusedPanels(panel)]);
  }

  test("Viewport", () => {
    expect(() =>
      mountDockedPanel(
        createElement(AgentViewportPanel, {
          panelId: "viewport",
          mode: "docked",
          PanelChrome: chrome,
        }),
      ),
    ).not.toThrow();
  });

  test("Browser", () => {
    expect(() => mountDockedPanel(createElement(BrowserPanePanel))).not.toThrow();
  });

  test("Console", () => {
    expect(() =>
      mountDockedPanel(
        createElement(BuiltInConsolePanel, { mode: "docked", PanelChrome: chrome }),
      ),
    ).not.toThrow();
  });

  test("panel chrome resolves the same owner the panel it wraps does", () => {
    const chromeOwner = newOwnerRecord();
    const panelOwner = newOwnerRecord();
    ownedSession("session-a");

    render([
      surface("surface-1", "session-a"),
      focusedPanels(
        createElement(ChromeProbe, { resolved: chromeOwner, key: "chrome" }, probe(panelOwner)),
      ),
    ]);

    expect(chromeOwner.codeMode).toBe(codeModeStoreForSessionId("session-a"));
    expect(chromeOwner.codeMode).toBe(panelOwner.codeMode);
  });

  test("the same panels still throw when they are genuinely outside every provider", () => {
    // The guard is the diagnosis. A fallback store here is what let a panel read
    // and write a session it had no relationship to, indistinguishable from
    // correct wiring — so an unowned render must stay loud.
    expect(() => render(createElement(BrowserPanePanel))).toThrow(/ChatHistoryStoreProvider/);
    expect(() =>
      render(createElement(BuiltInConsolePanel, { mode: "docked", PanelChrome: chrome })),
    ).toThrow(/CodeModeStoreProvider/);
    expect(() => render(probe(newOwnerRecord()))).toThrow(/CodeModeStoreProvider/);
  });
});
