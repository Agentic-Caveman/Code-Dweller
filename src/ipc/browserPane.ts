import { invoke } from "../diagnostics/transitionInstrumentation";
import type { BrowserPaneMouseKind } from "../lib/browserPaneInput";

export interface TabInfo {
  id: number;
  url: string;
  title: string;
  active: boolean;
}

export interface PaneState {
  open: boolean;
  tabs: TabInfo[];
  activeId: number | null;
  /** Native WebView2 visibility, not inferred from a populated URL bar. */
  hidden?: boolean;
}

export interface Bounds extends Record<string, unknown> {
  x: number;
  y: number;
  width: number;
  height: number;
}

/** Emitted whenever a tab commits a navigation or changes title. */
export const BROWSER_PANE_NAVIGATED = "browser-pane-navigated";

export const browserPaneOpen = (paneId: string, windowLabel: string, bounds: Bounds, url?: string) =>
  invoke<PaneState>("browser_pane_open", { paneId, windowLabel, bounds, url });

/** Prevent the previous WebView from reclaiming a pane during detach/dock. */
export const browserPaneSetTransferTarget = (paneId: string, windowLabel: string) =>
  invoke<void>("browser_pane_set_transfer_target", { paneId, windowLabel });

export const browserPaneSetBounds = (paneId: string, bounds: Bounds, windowLabel?: string) =>
  invoke<void>("browser_pane_set_bounds", { paneId, bounds, windowLabel });

export const browserPaneState = (paneId: string) =>
  invoke<PaneState>("browser_pane_state", { paneId });

export const browserPaneNavigate = (paneId: string, id: number, url: string) =>
  invoke<PaneState>("browser_pane_navigate", { paneId, id, url });

export const browserPaneNewTab = (paneId: string, url?: string) =>
  invoke<PaneState>("browser_pane_new_tab", { paneId, url });

export const browserPaneSelectTab = (paneId: string, id: number) =>
  invoke<PaneState>("browser_pane_select_tab", { paneId, id });

export const browserPaneCloseTab = (paneId: string, id: number) =>
  invoke<PaneState>("browser_pane_close_tab", { paneId, id });

/** delta 0 reloads, -1 back, 1 forward. */
export const browserPaneHistory = (paneId: string, id: number, delta: number) =>
  invoke<void>("browser_pane_history", { paneId, id, delta });

export const browserPaneMouse = (
  paneId: string,
  kind: BrowserPaneMouseKind,
  x: number,
  y: number,
  wheel = 0,
  buttons = 0,
  tabId?: number,
  modifiers?: number,
) => invoke<void>("browser_pane_mouse", {
  paneId, kind, x, y, wheel, buttons,
  ...(tabId === undefined ? {} : { tabId }),
  ...(modifiers === undefined ? {} : { modifiers }),
});

export const browserPaneFocus = (paneId: string, focused: boolean) =>
  invoke<void>("browser_pane_focus", { paneId, focused });

export const browserPaneSnapshot = (paneId: string) =>
  invoke<unknown>("browser_pane_snapshot", { paneId });

/** Freeze the active tab as a Cave Paintings frame. */
export const browserPaneCapture = (paneId: string) =>
  invoke<import("./paintings").CapturedFrame>("browser_pane_capture", { paneId });

/** Hide without discarding tabs — used when the Browser tab is switched away. */
export const browserPaneSetVisible = (paneId: string, visible: boolean, windowLabel?: string) =>
  invoke<void>("browser_pane_set_visible", { paneId, visible, windowLabel });

export const browserPaneClose = (paneId: string) =>
  invoke<void>("browser_pane_close", { paneId });

/** Arm or disarm the in-page element picker. One selection per arming. */
export const browserPaneSetPicker = (paneId: string, active: boolean) =>
  invoke<void>("browser_pane_set_picker", { paneId, active });

/**
 * A picked element, rebuilt from the live DOM rather than from anything the
 * page claimed. `resolved: false` means the selector no longer matches.
 */
export interface PickedElement {
  paneId: string;
  generation: number;
  url: string | null;
  selector: string;
  tag: string;
  role: string;
  name: string;
  credential: boolean;
  submitLike: boolean;
  rect: { x: number; y: number; width: number; height: number } | null;
  html: string;
  resolved: boolean;
}

export const BROWSER_PANE_ELEMENT_PICKED = "browser-pane-element-picked";

/**
 * Turn the in-page ink surface on or off.
 *
 * The drawing happens inside the page's own document, so it stacks over the
 * live page normally — no freezing, no capture, and the page keeps scrolling
 * underneath while marks stay put on the glass.
 */
export const browserPaneSetInk = (paneId: string, active: boolean) =>
  invoke<void>("browser_pane_set_ink", { paneId, active });

/** Marks are described, not trusted: the raster is taken on the Rust side. */
export interface InkMark {
  kind: "pencil" | "line" | "rect" | "ellipse" | "text";
  color: string;
  x: number;
  y: number;
  width: number;
  height: number;
  text?: string | null;
  points?: number;
}

export interface InkCommit {
  paneId: string;
  frame: import("./paintings").CapturedFrame;
  manifest: string;
  markCount: number;
  url: string | null;
}

/** Emitted when the user hits Add to chat inside the page. */
export const BROWSER_PANE_INK_COMMITTED = "browser-pane-ink-committed";
/** Emitted when ink mode ends without producing anything. */
export const BROWSER_PANE_INK_CLOSED = "browser-pane-ink-closed";

/**
 * Open the pane's context menu at a normalized point (0–1) in the browser
 * hole. The guest page has its own CSS pixel scale; converting to its viewport
 * locally avoids displaced menus at non-100% zoom and mixed-monitor DPI.
 *
 * WebView2's own menu is disabled: in composition hosting it positions itself
 * from bounds that sit at the window origin, so it opened nowhere near the
 * click. Ours is drawn in the page, because the browser composites over the
 * app and a menu built from our DOM would be behind the page.
 */
export const browserPaneContextMenu = (paneId: string, x: number, y: number, tabId?: number) =>
  invoke<void>("browser_pane_context_menu", {
    paneId, x, y,
    ...(tabId === undefined ? {} : { tabId }),
  });

/** The two menu entries that belong to the pane's chrome, not to the page. */
export const BROWSER_PANE_MENU_ACTION = "browser-pane-menu-action";

/** A directory Code Dweller has authorized itself to serve to the browser. */
export interface AuthorizedRoute {
  url: string;
  routeId: string;
  scopeRoot: string;
  /** True when the user was asked; false when the file was already in scope. */
  prompted: boolean;
}

/**
 * Open a local file in the browser.
 *
 * The path is never given to the browser. Code Dweller authorizes a directory
 * scope, serves it over its own loopback endpoint, and the tab navigates to an
 * http URL carrying an opaque route id — so `file://` stays refused and the
 * trust boundary is untouched.
 */
export const browserPaneOpenLocal = (
  paneId: string,
  path: string,
  sessionId: string | null,
  sandboxHtml = false,
) =>
  invoke<AuthorizedRoute>("browser_pane_open_local", {
    paneId,
    path,
    sessionId: sessionId ?? null,
    sandboxHtml,
  });
