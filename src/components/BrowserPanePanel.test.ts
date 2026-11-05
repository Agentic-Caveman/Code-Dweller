import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { createElement } from "react";
import TestRenderer, { act } from "react-test-renderer";
import { BrowserPanePanel } from "./BrowserPanePanel";
import { suppressNativeSurfaces } from "../lib/nativeOverlaySuppression";
import { requestBrowserLocalOpen } from "../lib/browserLocalOpen";

const { invoke, ownerSession } = vi.hoisted(() => ({
  invoke: vi.fn(),
  ownerSession: { id: null as string | null },
}));
vi.mock("../diagnostics/transitionInstrumentation", () => ({ invoke }));
vi.mock("@tauri-apps/api/webviewWindow", () => ({
  getCurrentWebviewWindow: () => ({ label: "main" }),
}));
vi.mock("@tauri-apps/api/event", () => ({ listen: async () => () => undefined }));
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
const releases: Array<() => void> = [];

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("window", { devicePixelRatio: 1 });
  vi.stubGlobal("requestAnimationFrame", () => 1);
  vi.stubGlobal("cancelAnimationFrame", () => undefined);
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
  vi.unstubAllGlobals();
});

async function render(isActive: boolean) {
  await act(async () => {
    const element = createElement(BrowserPanePanel, { isActive });
    if (renderer) renderer.update(element);
    else renderer = TestRenderer.create(element, {
      createNodeMock: (node) => node.props["data-browser-hole"] !== undefined
        ? { getBoundingClientRect: () => ({ left: 100, top: 80, width: 640, height: 480 }) }
        : null,
    });
  });
}

const visibility = () => invoke.mock.calls
  .filter(([command]) => command === "browser_pane_set_visible")
  .map(([, args]) => args.visible);

describe("browser workspace tab visibility", () => {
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
    expect(visibility().at(-1)).toBe(true);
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
