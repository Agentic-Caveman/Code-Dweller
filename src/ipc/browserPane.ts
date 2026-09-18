import { invoke } from "../diagnostics/transitionInstrumentation";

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
}

export interface Bounds extends Record<string, unknown> {
  x: number;
  y: number;
  width: number;
  height: number;
}

/** Emitted whenever a tab commits a navigation or changes title. */
export const BROWSER_PANE_NAVIGATED = "browser-pane-navigated";

export const browserPaneOpen = (windowLabel: string, bounds: Bounds, url?: string) =>
  invoke<PaneState>("browser_pane_open", { windowLabel, bounds, url });

export const browserPaneSetBounds = (bounds: Bounds) =>
  invoke<void>("browser_pane_set_bounds", { bounds });

export const browserPaneState = () => invoke<PaneState>("browser_pane_state");

export const browserPaneNavigate = (id: number, url: string) =>
  invoke<PaneState>("browser_pane_navigate", { id, url });

export const browserPaneNewTab = (url?: string) =>
  invoke<PaneState>("browser_pane_new_tab", { url });

export const browserPaneSelectTab = (id: number) =>
  invoke<PaneState>("browser_pane_select_tab", { id });

export const browserPaneCloseTab = (id: number) =>
  invoke<PaneState>("browser_pane_close_tab", { id });

/** delta 0 reloads, -1 back, 1 forward. */
export const browserPaneHistory = (id: number, delta: number) =>
  invoke<void>("browser_pane_history", { id, delta });

export const browserPaneMouse = (
  kind: "move" | "down" | "up" | "rightdown" | "rightup" | "wheel" | "leave",
  x: number,
  y: number,
  wheel = 0,
  buttons = 0,
) => invoke<void>("browser_pane_mouse", { kind, x, y, wheel, buttons });

export const browserPaneFocus = (focused: boolean) =>
  invoke<void>("browser_pane_focus", { focused });

export const browserPaneSnapshot = () => invoke<unknown>("browser_pane_snapshot");

/** Freeze the active tab as a Cave Paintings frame. */
export const browserPaneCapture = () =>
  invoke<import("./paintings").CapturedFrame>("browser_pane_capture");

/** Hide without discarding tabs — used when the Browser tab is switched away. */
export const browserPaneSetVisible = (visible: boolean) =>
  invoke<void>("browser_pane_set_visible", { visible });

export const browserPaneClose = () => invoke<void>("browser_pane_close");

/** Arm or disarm the in-page element picker. One selection per arming. */
export const browserPaneSetPicker = (active: boolean) =>
  invoke<void>("browser_pane_set_picker", { active });

/**
 * A picked element, rebuilt from the live DOM rather than from anything the
 * page claimed. `resolved: false` means the selector no longer matches.
 */
export interface PickedElement {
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
export const browserPaneSetInk = (active: boolean) =>
  invoke<void>("browser_pane_set_ink", { active });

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
 * Open the pane's context menu at a point inside the page.
 *
 * WebView2's own menu is disabled: in composition hosting it positions itself
 * from bounds that sit at the window origin, so it opened nowhere near the
 * click. Ours is drawn in the page, because the browser composites over the
 * app and a menu built from our DOM would be behind the page.
 */
export const browserPaneContextMenu = (x: number, y: number) =>
  invoke<void>("browser_pane_context_menu", { x, y });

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
export const browserPaneOpenLocal = (path: string, sessionId: string | null) =>
  invoke<AuthorizedRoute>("browser_pane_open_local", { path, sessionId: sessionId ?? null });
