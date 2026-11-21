import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { createElement } from "react";
import TestRenderer, { act } from "react-test-renderer";
import { BrowserPanePanel } from "./BrowserPanePanel";
import { suppressNativeSurfaces } from "../lib/nativeOverlaySuppression";
import { watchNativeOverlaySuppression } from "./NativeOverlaySuppressionRuntime";
import { requestBrowserLocalOpen } from "../lib/browserLocalOpen";

const { invoke, ownerSession } = vi.hoisted(() => ({
  invoke: vi.fn(),
  ownerSession: { id: null as string | null },
}));
const nativeListeners = vi.hoisted(() => new Map<string, (event: { payload: Record<string, unknown> }) => void>());
const focusListeners = vi.hoisted(() => new Set<(event: { payload: boolean }) => void>());
vi.mock("../diagnostics/transitionInstrumentation", () => ({ invoke }));
vi.mock("@tauri-apps/api/webviewWindow", () => ({
  getCurrentWebviewWindow: () => ({
    label: "main",
    onFocusChanged: async (listener: (event: { payload: boolean }) => void) => {
      focusListeners.add(listener);
      return () => focusListeners.delete(listener);
    },
  }),
}));
vi.mock("@tauri-apps/api/event", () => ({
  emit: vi.fn(async () => undefined),
  listen: async (name: string, listener: (event: { payload: Record<string, unknown> }) => void) => {
    nativeListeners.set(name, listener);
    return () => nativeListeners.delete(name);
  },
}));
vi.mock("../stores/chatHistoryContext", () => ({
  useChatHistoryStoreForSurface: () => () => ownerSession.id,
}));
vi.mock("../stores/chatHistoryStore", () => ({ uiModelActionSessionId: () => null }));

const paneState = {
  open: true,
  activeId: 7,
  tabs: [{ id: 7, active: true, title: "Retained page", url: "https://example.com" }],
};
let renderer: ReturnType<typeof TestRenderer.create> | undefined;
const blurAddress = vi.fn();
const releases: Array<() => void> = [];
type AnimationFrameCallback = (time: number) => void;
const pendingFrames = new Map<number, AnimationFrameCallback>();
let nextFrameId = 0;

beforeEach(() => {
  blurAddress.mockClear();
  nativeListeners.clear();
  focusListeners.clear();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("window", { devicePixelRatio: 1 });
  pendingFrames.clear();
  nextFrameId = 0;
  vi.stubGlobal("requestAnimationFrame", (callback: AnimationFrameCallback) => {
    const id = ++nextFrameId;
    pendingFrames.set(id, callback);
    return id;
  });
  vi.stubGlobal("cancelAnimationFrame", (id: number) => {
    pendingFrames.delete(id);
  });
  invoke.mockReset();
  invoke.mockImplementation(async (command: string) =>
    command === "browser_pane_open" || command === "browser_pane_state" ? paneState : undefined,
  );
  ownerSession.id = null;
});

afterEach(async () => {
  await act(async () => {
    renderer?.unmount();
    for (const release of releases.splice(0)) release();
  });
  renderer = undefined;
  pendingFrames.clear();
  vi.unstubAllGlobals();
});

async function flushAnimationFrames() {
  await act(async () => {
    const callbacks = [...pendingFrames.values()];
    pendingFrames.clear();
    for (const callback of callbacks) callback(0);
  });
}

async function render(isActive: boolean) {
  await act(async () => {
    const element = createElement(BrowserPanePanel, { isActive });
    if (renderer) renderer.update(element);
    else renderer = TestRenderer.create(element, {
      createNodeMock: (node) => node.props["data-browser-hole"] !== undefined
        ? {
          getBoundingClientRect: () => ({ left: 100, top: 80, width: 640, height: 480 }),
          addEventListener: () => undefined,
          removeEventListener: () => undefined,
        }
        : node.props["aria-label"] === "Address" ? { blur: blurAddress } : null,
    });
  });
  await flushAnimationFrames();
}

const visibility = () => invoke.mock.calls
  .filter(([command]) => command === "browser_pane_set_visible")
  .map(([, args]) => args.visible);

describe("browser workspace tab visibility", () => {
  test("guest WebView focus keeps the mouse gesture alive until pointerup", async () => {
    await render(true);
    const hole = renderer!.root.findByProps({ "data-browser-hole": true });
    const event = {
      pointerId: 1, clientX: 260, clientY: 440,
      currentTarget: { setPointerCapture: vi.fn(), hasPointerCapture: () => true },
      preventDefault: vi.fn(),
    };
    await act(async () => hole.props.onPointerDown({ ...event, buttons: 1 }));
    expect(blurAddress).toHaveBeenCalledOnce();
    // Tauri emits this when its own WebView loses focus to the browser guest.
    await act(async () => {
      for (const listener of focusListeners) listener({ payload: false });
    });
    await act(async () => hole.props.onPointerUp({ ...event, buttons: 0 }));

    expect(invoke.mock.calls
      .filter(([command]) => command === "browser_pane_mouse")
      .map(([, args]) => [args.kind, args.x, args.y]))
      .toEqual([["leftdown", 160, 360], ["leftup", 160, 360]]);
  });

  test("native window deactivation cancels a held mouse button", async () => {
    await render(true);
    const hole = renderer!.root.findByProps({ "data-browser-hole": true });
    const event = {
      pointerId: 1, clientX: 260, clientY: 440,
      currentTarget: { setPointerCapture: vi.fn(), hasPointerCapture: () => true },
      preventDefault: vi.fn(),
    };
    await act(async () => hole.props.onPointerDown({ ...event, buttons: 1 }));
    await act(async () => {
      nativeListeners.get("browser-pane-window-deactivated")?.({ payload: { windowLabel: "main" } });
    });
    await act(async () => hole.props.onPointerUp({ ...event, buttons: 0 }));

    expect(invoke.mock.calls
      .filter(([command]) => command === "browser_pane_mouse")
      .map(([, args]) => args.kind))
      .toEqual(["leftdown", "cancel"]);
  });

  test("context menu uses pane-relative fractions instead of host CSS pixels", async () => {
    await render(true);
    const hole = renderer!.root.findByProps({ "data-browser-hole": true });
    const preventDefault = vi.fn();
    // The mock browser hole starts at (100,80) and measures 640×480 CSS px.
    // Its GUEST viewport can be differently zoomed (e.g. 880×660 CSS px), so
    // forwarding (160,360) as raw CSS coordinates would misplace the menu.
    await act(async () => hole.props.onContextMenu({
      clientX: 260, clientY: 440, preventDefault,
    }));
    expect(preventDefault).toHaveBeenCalledOnce();
    expect(invoke).toHaveBeenCalledWith("browser_pane_context_menu", {
      paneId: "unowned-browser:main", x: 0.25, y: 0.75, tabId: 7,
    });

    await act(async () => hole.props.onContextMenu({
      clientX: 900, clientY: 30, preventDefault,
    }));
    expect(invoke).toHaveBeenLastCalledWith("browser_pane_context_menu", {
      paneId: "unowned-browser:main", x: 1, y: 0, tabId: 7,
    });
  });
  test("pointer leave sends zero coordinates and a native mouse failure is handled", async () => {
    await render(true);
    const hole = renderer!.root.findByProps({ "data-browser-hole": true });
    await act(async () => hole.props.onPointerLeave({ clientX: 138, clientY: -3 }));
    expect(invoke).toHaveBeenCalledWith("browser_pane_mouse", {
      paneId: "unowned-browser:main", kind: "leave", x: 0, y: 0, wheel: 0, buttons: 0, tabId: 7, modifiers: 0,
    });
    const diagnostic = vi.spyOn(console, "error").mockImplementation(() => undefined);
    try {
      invoke.mockImplementation(async (command: string) => {
        if (command === "browser_pane_mouse") throw { code: "BROWSER_FAILED", message: "Class not registered" };
        return undefined;
      });
      await act(async () => {
        hole.props.onPointerLeave({ clientX: 138, clientY: -3 });
        await Promise.resolve();
      });
      expect(diagnostic).toHaveBeenCalledWith("[browser-pane] native mouse forwarding failed",
        expect.objectContaining({ kind: "leave", error: "Class not registered" }));
    } finally { diagnostic.mockRestore(); }
  });
  test("failed native navigation displays the actual WebView2 error instead of a silent blank page", async () => {
    await render(true);
    await act(async () => {
      nativeListeners.get("browser-pane-navigated")?.({ payload: {
        paneId: "unowned-browser:main", tabId: 7,
        navigationError: "Cannot connect to the website",
      } });
      await Promise.resolve();
    });
    expect(JSON.stringify(renderer?.toJSON())).toContain('"role":"alert"');
    expect(JSON.stringify(renderer?.toJSON())).toContain("Cannot connect to the website");
    await act(async () => {
      nativeListeners.get("browser-pane-navigated")?.({ payload: {
        paneId: "unowned-browser:main", tabId: 7, navigationError: null,
      } });
      await Promise.resolve();
    });
    expect(JSON.stringify(renderer?.toJSON())).not.toContain("Could not load this page:");
  });
  test("a stale native hide after reattachment is repaired without changing tabs", async () => {
    let reconcile!: () => void;
    const original = vi.spyOn(globalThis, "setInterval").mockImplementation((callback) => {
      reconcile = callback as () => void;
      return 739 as unknown as ReturnType<typeof setInterval>;
    });
    try {
      await render(true);
      expect(visibility().at(-1)).toBe(true);
      invoke.mockImplementation(async (command: string) => {
        if (command === "browser_pane_state") return { ...paneState, hidden: true };
        if (command === "browser_pane_open") return paneState;
        return undefined;
      });
      await act(async () => { reconcile(); await Promise.resolve(); });
      expect(visibility().at(-1)).toBe(true);
      expect(visibility()).toHaveLength(2);
      expect(invoke.mock.calls.filter(([command]) => command === "browser_pane_set_visible").at(-1)?.[1])
        .toMatchObject({ paneId: "unowned-browser:main", visible: true, windowLabel: "main" });
      expect(invoke.mock.calls.some(([command]) => command === "browser_pane_close")).toBe(false);
    } finally { original.mockRestore(); }
  });

  test("window focus recommits an apparently visible but stale composition surface", async () => {
    let focus!: () => void;
    vi.stubGlobal("window", {
      devicePixelRatio: 1,
      addEventListener: (name: string, callback: () => void) => {
        if (name === "focus") focus = callback;
      },
      removeEventListener: () => undefined,
    });
    await render(true);
    expect(visibility()).toEqual([true]);
    await act(async () => { focus(); await Promise.resolve(); });
    expect(visibility()).toEqual([true, true]);
    expect(invoke.mock.calls.some(([command]) => command === "browser_pane_close")).toBe(false);
  });
  test("auto-opened HTML uses the isolated local preview route", async () => {
    const path = String.raw`E:\project\page.html`;
    ownerSession.id = "result-session";
    requestBrowserLocalOpen(path, ownerSession.id, true);

    await render(true);

    expect(invoke.mock.calls.find(([command]) => command === "browser_pane_open")?.[1])
      .toMatchObject({ paneId: ownerSession.id, windowLabel: "main" });
    expect(invoke.mock.calls.find(([command]) => command === "browser_pane_open_local"))
      .toEqual(["browser_pane_open_local", {
        paneId: ownerSession.id,
        path,
        sessionId: ownerSession.id,
        sandboxHtml: true,
      }]);
  });

  test("switching tabs hides the native surface and returning keeps its page", async () => {
    await render(true);
    expect(visibility().at(-1)).toBe(true);
    await render(false);
    expect(visibility().at(-1)).toBe(false);
    await render(true);
    expect(visibility().at(-1)).toBe(true);
    expect(JSON.stringify(renderer?.toJSON())).toContain("Retained page");
    expect(invoke.mock.calls.some(([command]) => command === "browser_pane_close")).toBe(false);
  });

  test("an initially inactive browser never claims the native surface", async () => {
    await render(false);
    expect(invoke).not.toHaveBeenCalled();
  });

  test("releasing an overlay cannot reveal an inactive browser", async () => {
    await render(true);
    await act(async () => { releases.push(suppressNativeSurfaces()); });
    expect(visibility().at(-1)).toBe(false);
    await render(false);
    await act(async () => { releases.pop()?.(); });
    expect(visibility().at(-1)).toBe(false);
    await render(true);
    expect(visibility().at(-1)).toBe(true);
  });

  test("an overlay already open at mount suppresses the browser until released", async () => {
    releases.push(suppressNativeSurfaces());
    await render(true);
    expect(invoke).not.toHaveBeenCalled();
    await act(async () => { releases.pop()?.(); });
    await flushAnimationFrames();
    expect(visibility().at(-1)).toBe(true);
  });

  test("a DOM model-change dialog suppresses the native browser and restores the same tab on close", async () => {
    await render(true);
    expect(visibility().at(-1)).toBe(true);
    const dialog = {
      nodeType: 1,
      matches: () => true,
      querySelector: () => null,
      getClientRects: () => [{}],
      getBoundingClientRect: () => ({ left: 250, top: 250, right: 500, bottom: 400 }),
    };
    const browserHole = {
      getClientRects: () => [{}],
      getBoundingClientRect: () => ({ left: 200, top: 200, right: 700, bottom: 700 }),
    };
    let overlays: typeof dialog[] = [];
    let notify!: (records: MutationRecord[]) => void;
    vi.stubGlobal("document", {
      body: {},
      querySelectorAll: (selector: string) => selector === "[data-browser-hole]" ? [browserHole] : overlays,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
    });
    vi.stubGlobal("window", {
      devicePixelRatio: 1,
      innerWidth: 1000,
      innerHeight: 800,
      getComputedStyle: () => ({ visibility: "visible" }),
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
    });
    vi.stubGlobal("MutationObserver", class {
      constructor(callback: typeof notify) { notify = callback; }
      observe() {}
      disconnect() {}
    });
    const stop = watchNativeOverlaySuppression();
    try {
      await act(async () => {
        overlays = [dialog];
        notify([{
          type: "childList",
          addedNodes: [dialog],
          removedNodes: [],
        } as unknown as MutationRecord]);
      });
      expect(visibility().at(-1)).toBe(false);
      await act(async () => {
        overlays = [];
        notify([{
          type: "childList",
          addedNodes: [],
          removedNodes: [dialog],
        } as unknown as MutationRecord]);
      });
      await flushAnimationFrames();
      expect(visibility().at(-1)).toBe(true);
      expect(invoke.mock.calls.some(([command]) => command === "browser_pane_close")).toBe(false);
    } finally {
      await act(async () => stop());
    }
  });

  test("a pending open cannot show the browser after its tab loses selection", async () => {
    let finishOpen!: (state: typeof paneState) => void;
    invoke.mockImplementation((command: string) => command === "browser_pane_open"
      ? new Promise((resolve) => { finishOpen = resolve; })
      : Promise.resolve());
    await render(true);
    await render(false);
    await act(async () => { finishOpen(paneState); });
    expect(visibility()).not.toContain(true);
  });
});
