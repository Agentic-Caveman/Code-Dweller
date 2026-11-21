import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import {
  NATIVE_BLOCKING_OVERLAY_SELECTOR,
  watchNativeOverlaySuppression,
} from "./NativeOverlaySuppressionRuntime";
import { nativeSurfacesSuppressed, suppressNativeSurfaces } from "../lib/nativeOverlaySuppression";

class FakeElement {
  nodeType = 1;
  rects = 1;
  visibility = "visible";
  modal = false;
  bounds = { left: 250, top: 250, right: 350, bottom: 350 };
  children: FakeElement[] = [];
  constructor(public overlay: boolean, public hole = false) {}
  matches(selector?: string) {
    if (selector === "dialog:modal") return this.modal;
    return selector === "[data-browser-hole]" ? this.hole : this.overlay;
  }
  querySelector(selector?: string) {
    return this.children.find((child) => child.matches(selector)) ?? null;
  }
  getClientRects() { return Array.from({ length: this.rects }, () => ({})); }
  getBoundingClientRect() { return this.bounds as DOMRect; }
}

let elements: FakeElement[];
let notify: (records: MutationRecord[]) => void;
let cleanup: (() => void) | null;
let query: ReturnType<typeof vi.fn>;
let disconnected: boolean;
let scroll: (() => void) | undefined;
let resize: (() => void) | undefined;
let browserHole: FakeElement;

function mutation(record: Partial<MutationRecord>) {
  notify([{
    type: "childList",
    target: {} as Node,
    addedNodes: [] as unknown as NodeList,
    removedNodes: [] as unknown as NodeList,
    ...record,
  } as MutationRecord]);
}

beforeEach(() => {
  elements = [];
  cleanup = null;
  disconnected = false;
  scroll = undefined;
  resize = undefined;
  browserHole = new FakeElement(false, true);
  browserHole.bounds = { left: 200, top: 200, right: 700, bottom: 700 };
  // A real querySelectorAll excludes elements whose matching attribute (such
  // as dialog[open]) has been removed.
  query = vi.fn((selector: string) => selector === "[data-browser-hole]"
    ? [browserHole] : elements.filter((element) => element.overlay));
  vi.stubGlobal("window", {
    innerWidth: 1000,
    innerHeight: 800,
    getComputedStyle: (node: FakeElement) => ({ visibility: node.visibility }),
    addEventListener: (name: string, callback: () => void) => { if (name === "resize") resize = callback; },
    removeEventListener: (name: string) => { if (name === "resize") resize = undefined; },
  });
  vi.stubGlobal("MutationObserver", class {
    constructor(callback: typeof notify) { notify = callback; }
    observe() {}
    disconnect() { disconnected = true; }
  });
  const fakeDocument = {
    body: {},
    querySelectorAll: query,
    addEventListener: (name: string, callback: () => void) => { if (name === "scroll") scroll = callback; },
    removeEventListener: (name: string) => { if (name === "scroll") scroll = undefined; },
  } as unknown as Document;
  cleanup = watchNativeOverlaySuppression(fakeDocument);
});

afterEach(() => {
  cleanup?.();
  vi.unstubAllGlobals();
  expect(disconnected).toBe(true);
  expect(nativeSurfacesSuppressed()).toBe(false);
});

describe("native WebView2 overlay presentation", () => {
  test("the commit dialog's modal backdrop hides a browser beside the dialog until it closes", () => {
    const dialog = new FakeElement(true);
    dialog.bounds = { left: 20, top: 250, right: 180, bottom: 350 };
    elements.push(dialog);
    mutation({ type: "attributes", target: dialog as unknown as Node, attributeName: "open" });
    expect(nativeSurfacesSuppressed()).toBe(false);

    dialog.modal = true;
    mutation({ type: "attributes", target: dialog as unknown as Node, attributeName: "open" });
    expect(nativeSurfacesSuppressed()).toBe(true);

    dialog.modal = false;
    dialog.overlay = false;
    mutation({ type: "attributes", target: dialog as unknown as Node, attributeName: "open" });
    expect(nativeSurfacesSuppressed()).toBe(false);
  });

  test("a visible model-change dialog hides the native browser until removed", () => {
    const dialog = new FakeElement(true);
    elements.push(dialog);
    mutation({ addedNodes: [dialog] as unknown as NodeList });
    expect(nativeSurfacesSuppressed()).toBe(true);

    elements.splice(0);
    mutation({ removedNodes: [dialog] as unknown as NodeList });
    expect(nativeSurfacesSuppressed()).toBe(false);
  });

  test("nested dialogs and menus keep the browser hidden until the final overlay closes", () => {
    const dialog = new FakeElement(true);
    const menu = new FakeElement(true);
    elements.push(dialog);
    mutation({ addedNodes: [dialog] as unknown as NodeList });
    elements.push(menu);
    mutation({ addedNodes: [menu] as unknown as NodeList });
    elements.splice(elements.indexOf(dialog), 1);
    mutation({ removedNodes: [dialog] as unknown as NodeList });
    expect(nativeSurfacesSuppressed()).toBe(true);
    elements.splice(0);
    mutation({ removedNodes: [menu] as unknown as NodeList });
    expect(nativeSurfacesSuppressed()).toBe(false);
  });

  test("hidden workspace dialogs and hidden model-picker menus do not suppress the browser", () => {
    const dialog = new FakeElement(true);
    dialog.rects = 0;
    elements.push(dialog);
    mutation({ addedNodes: [dialog] as unknown as NodeList });
    expect(nativeSurfacesSuppressed()).toBe(false);
    dialog.rects = 1;
    dialog.visibility = "hidden";
    mutation({ type: "attributes", target: dialog as unknown as Node, attributeName: "style" });
    expect(nativeSurfacesSuppressed()).toBe(false);
    dialog.visibility = "visible";
    mutation({ type: "attributes", target: dialog as unknown as Node, attributeName: "style" });
    expect(nativeSurfacesSuppressed()).toBe(true);
  });

  test("off-screen OpenUI listboxes never hide the visible browser pane", () => {
    const generatedChips = new FakeElement(true);
    // Reproduces the real issue: role=listbox at y=-2893 still has a layout
    // rect and is included in querySelectorAll, but is not on the screen.
    generatedChips.bounds = { left: 92, top: -2893, right: 746, bottom: -2819 };
    elements.push(generatedChips);
    mutation({ addedNodes: [generatedChips] as unknown as NodeList });
    expect(nativeSurfacesSuppressed()).toBe(false);

    // Even after scrolling the inline controls into view, a listbox in the
    // chat column must not hide the separate browser column.
    generatedChips.bounds = { left: 20, top: 250, right: 180, bottom: 320 };
    scroll?.();
    expect(nativeSurfacesSuppressed()).toBe(false);

    // A real popup crossing over the browser does need suppression.
    generatedChips.bounds = { left: 400, top: 300, right: 800, bottom: 380 };
    scroll?.();
    expect(nativeSurfacesSuppressed()).toBe(true);

    generatedChips.bounds = { left: 20, top: 250, right: 180, bottom: 320 };
    scroll?.();
    expect(nativeSurfacesSuppressed()).toBe(false);
  });

  test("moving or hiding the browser hole releases overlay suppression", () => {
    const dialog = new FakeElement(true);
    elements.push(dialog);
    mutation({ addedNodes: [dialog] as unknown as NodeList });
    expect(nativeSurfacesSuppressed()).toBe(true);

    browserHole.bounds = { left: 800, top: 200, right: 950, bottom: 700 };
    resize?.();
    expect(nativeSurfacesSuppressed()).toBe(false);
    browserHole.bounds = { left: 200, top: 200, right: 700, bottom: 700 };
    resize?.();
    expect(nativeSurfacesSuppressed()).toBe(true);

    browserHole.rects = 0;
    mutation({ type: "attributes", target: browserHole as unknown as Node, attributeName: "style" });
    expect(nativeSurfacesSuppressed()).toBe(false);
  });

  test("imperative native dialog open/close and an ancestor's visibility changes are observed", () => {
    const dialog = new FakeElement(true);
    const ancestor = new FakeElement(false);
    ancestor.children.push(dialog);
    elements.push(dialog);
    mutation({ type: "attributes", target: dialog as unknown as Node, attributeName: "open" });
    expect(nativeSurfacesSuppressed()).toBe(true);
    dialog.rects = 0;
    mutation({ type: "attributes", target: ancestor as unknown as Node, attributeName: "class" });
    expect(nativeSurfacesSuppressed()).toBe(false);
    dialog.rects = 1;
    mutation({ type: "attributes", target: dialog as unknown as Node, attributeName: "open" });
    expect(nativeSurfacesSuppressed()).toBe(true);
    dialog.overlay = false;
    mutation({ type: "attributes", target: dialog as unknown as Node, attributeName: "open" });
    expect(nativeSurfacesSuppressed()).toBe(false);
  });

  test("ordinary streaming text doesn't rescan the DOM, and suppression composes with other owners", () => {
    const firstReads = query.mock.calls.length;
    mutation({ addedNodes: [{ nodeType: 3 }] as unknown as NodeList });
    expect(query).toHaveBeenCalledTimes(firstReads);

    const releasePainting = suppressNativeSurfaces();
    const dialog = new FakeElement(true);
    elements.push(dialog);
    mutation({ addedNodes: [dialog] as unknown as NodeList });
    elements.splice(0);
    mutation({ removedNodes: [dialog] as unknown as NodeList });
    expect(nativeSurfacesSuppressed()).toBe(true);
    releasePainting();
    expect(nativeSurfacesSuppressed()).toBe(false);
  });

  test("covers existing center-stage layers, native dialogs, prompt cards and popup menus", () => {
    for (const selector of [
      'dialog[open]',
      '[role="dialog"]',
      '[role="menu"]',
      '[role="listbox"]',
      '[data-center-stage-overlay]',
      '[data-paint-overlay]',
      '[data-vision-warning]',
      '[data-smart-paste-modal]',
      '[data-first-run-flow]',
      '[data-task-activity-modal]',
    ]) {
      expect(NATIVE_BLOCKING_OVERLAY_SELECTOR).toContain(selector);
    }
  });
});
