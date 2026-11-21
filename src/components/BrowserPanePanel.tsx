import { emit, listen } from "@tauri-apps/api/event";
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import {
  ArrowLeft,
  ArrowRight,
  MousePointerSquareDashed,
  Pencil,
  Plus,
  RotateCw,
  X,
} from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import {
  browserPaneCloseTab,
  browserPaneHistory,
  browserPaneMouse,
  browserPaneNavigate,
  browserPaneNewTab,
  browserPaneOpen,
  browserPaneOpenLocal,
  browserPaneSelectTab,
  browserPaneSetBounds,
  browserPaneSetVisible,
  browserPaneState,
  browserPaneContextMenu,
  browserPaneSetInk,
  browserPaneSetPicker,
  BROWSER_PANE_ELEMENT_PICKED,
  BROWSER_PANE_INK_CLOSED,
  BROWSER_PANE_INK_COMMITTED,
  BROWSER_PANE_MENU_ACTION,
  BROWSER_PANE_NAVIGATED,
  type InkCommit,
  type PaneState,
  type PickedElement,
} from "../ipc/browserPane";
import {
  BrowserPaneInputQueue,
  mouseButtonTransitions,
  mouseModifierMask,
  WheelDeltaAccumulator,
  type BrowserPaneInput,
  type BrowserPaneMouseInput,
} from "../lib/browserPaneInput";
import { useChatHistoryStoreForSurface } from "../stores/chatHistoryContext";
import { uiModelActionSessionId } from "../stores/chatHistoryStore";
import { subscribeBrowserLocalOpen, takeBrowserLocalOpen } from "../lib/browserLocalOpen";
import { nativeSurfacesSuppressed, subscribeNativeSuppression } from "../lib/nativeOverlaySuppression";
import { useBrowserActivityStore } from "../stores/browserActivityStore";

const EMPTY: PaneState = { open: false, tabs: [], activeId: null };

/**
 * Does this read as a path on this machine rather than a web address?
 *
 * Only a shape that could not be a hostname counts: a drive letter, a UNC
 * share, a POSIX absolute path, or an explicit `./`. Anything else goes to the
 * address resolver as before, so `example.com` stays a website and a bare word
 * stays a search.
 */
function looksLocal(value: string): boolean {
  const text = value.trim();
  if (!text || /^[a-z][a-z0-9+.-]*:\/\//i.test(text)) return false;
  return (
    /^[a-zA-Z]:[\/]/.test(text) ||
    text.startsWith("\\\\") ||
    text.startsWith("/") ||
    text.startsWith("./") ||
    text.startsWith("../") ||
    text.startsWith(".\\") ||
    text.startsWith("..\\")
  );
}

/** `about:blank` is the idle page, not a destination — it reads as "New tab". */
function tabLabel(tab: { title: string; url: string }): string {
  const title = tab.title.trim();
  if (title && title !== "about:blank") return title;
  const url = tab.url.trim();
  if (url && url !== "about:blank") return url;
  return "New tab";
}

/**
 * The browser pane.
 *
 * The page itself is a composition-hosted WebView2 rendered above this window's
 * webview. CSS hiding an inactive workspace tab cannot hide that native surface,
 * so its visibility must follow tab selection and overlay suppression. Also:
 *
 *   1. the hole's rect has to be pushed down every frame — the OS knows nothing
 *      about DOM layout, and panel drags move the hole without firing a resize;
 *   2. pointer input lands on the hole, not the browser, so it is forwarded.
 *      Keyboard follows focus, handed over on click.
 */
export function BrowserPanePanel({
  isActive = true,
  onDock,
  ownerSessionIdOverride,
}: {
  isActive?: boolean;
  onDock?: () => Promise<void>;
  /** Detached windows know their owner before chat history hydration. */
  ownerSessionIdOverride?: string | null;
} = {}) {
  const chatStore = useChatHistoryStoreForSurface();
  const sessionFromStore = chatStore(uiModelActionSessionId);
  const ownerSessionId = ownerSessionIdOverride ?? sessionFromStore;
  const holeRef = useRef<HTMLDivElement | null>(null);
  const addressRef = useRef<HTMLInputElement | null>(null);
  const lastMouseFailure = useRef("");
  const ownedRef = useRef(false);
  const pressedButtonsRef = useRef(0);
  const pressedTabIdRef = useRef<number | null>(null);
  const capturedPointerIdRef = useRef<number | null>(null);
  const wheelDeltaRef = useRef(new WheelDeltaAccumulator());
  const lastSentRef = useRef("");
  // Read live, never cached: the embedded browser is positioned in physical
  // pixels, and `devicePixelRatio` carries both the monitor's scale factor and
  // the webview's UI zoom. A value captured at mount goes stale the moment the
  // user zooms (Ctrl +/-) or drags the window onto a display with a different
  // scale, and the pane then paints somewhere other than its hole.
  const readDpr = () => window.devicePixelRatio || 1;
  const windowLabel = useRef(getCurrentWebviewWindow().label);
  const paneId = ownerSessionId ?? ["unowned-browser", windowLabel.current].join(":");
  const paneStateOwnerRef = useRef<string | null>(paneId);
  if (paneStateOwnerRef.current !== paneId) paneStateOwnerRef.current = null;
  const [state, setState] = useState<PaneState>(EMPTY);
  const [address, setAddress] = useState("");
  const [docking, setDocking] = useState(false);
  const [dockError, setDockError] = useState<string | null>(null);
  const [navigationError, setNavigationError] = useState<string | null>(null);
  const [openAttempt, setOpenAttempt] = useState(0);
  const [editing, setEditing] = useState(false);
  const [picking, setPicking] = useState(false);
  const [inking, setInking] = useState(false);
  const [picked, setPicked] = useState<PickedElement | null>(null);
  const suppressed = useSyncExternalStore(subscribeNativeSuppression, nativeSurfacesSuppressed);
  const visible = isActive && !suppressed;
  const shouldBeVisibleRef = useRef(visible);
  shouldBeVisibleRef.current = visible;

  const active = state.tabs.find((tab) => tab.active) ?? null;
  const inputQueueOwner = useMemo(() => {
    const tabIdRef = { current: null as number | null };
    const queue = new BrowserPaneInputQueue(
      (input: BrowserPaneInput) => input.kind === "context-menu"
        ? browserPaneContextMenu(paneId, input.x, input.y, input.tabId)
        : browserPaneMouse(
          paneId, input.kind, input.x, input.y, input.wheel, input.buttons, input.tabId, input.modifiers,
        ),
      () => tabIdRef.current,
      (error, input) => {
        const message = error instanceof Error ? error.message
          : typeof error === "object" && error !== null && "message" in error
            ? String(error.message) : String(error);
        if (lastMouseFailure.current === message) return;
        lastMouseFailure.current = message;
        console.error("[browser-pane] native mouse forwarding failed", {
          paneId, kind: input.kind, error: message,
        });
      },
    );
    return { paneId, tabIdRef, queue };
  }, [paneId]);
  inputQueueOwner.tabIdRef.current = paneStateOwnerRef.current === paneId ? active?.id ?? null : null;
  const inputQueue = inputQueueOwner.queue;

  const rect = useCallback(() => {
    const node = holeRef.current;
    if (!node) return null;
    const r = node.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) return null;
    const dpr = readDpr();
    return {
      x: Math.round(r.left * dpr),
      y: Math.round(r.top * dpr),
      width: Math.round(r.width * dpr),
      height: Math.round(r.height * dpr),
    };
  }, []);

  // A local result someone asked to view here (an HTML output). Claimed only
  // once this panel owns the native host, which is what the authorized
  // loopback route needs to navigate a tab.
  const openPendingLocal = useCallback(async () => {
    if (!ownedRef.current) return;
    const request = takeBrowserLocalOpen(ownerSessionId);
    if (!request) return;
    try {
      const current = await browserPaneState(paneId);
      if (current.tabs.length === 0) await browserPaneNewTab(paneId);
      await browserPaneOpenLocal(paneId, request.path, ownerSessionId, request.sandboxHtml);
      setState(await browserPaneState(paneId));
    } catch {
      /* refusal surfaces as the page not changing */
    }
  }, [ownerSessionId, paneId]);
  const openPendingLocalRef = useRef(openPendingLocal);
  openPendingLocalRef.current = openPendingLocal;
  useEffect(() => subscribeBrowserLocalOpen(() => void openPendingLocalRef.current()), []);

  // A failed transfer may have moved native ownership before its readiness
  // acknowledgement was lost. Explicit rollback reopens the original host.
  useEffect(() => {
    const subscription = listen<{ paneId: string; windowLabel: string }>("browser-panel-retry-open", ({ payload }) => {
      if (payload.paneId === paneId && payload.windowLabel === windowLabel.current) {
        setOpenAttempt((attempt) => attempt + 1);
      }
    });
    return () => { void subscription.then((unlisten) => unlisten()).catch(() => undefined); };
  }, [paneId]);

  // Workspace tabs stay mounted while inactive. Release the native surface
  // whenever this tab is hidden, but retain its pages for the next activation.
  useEffect(() => {
    if (!visible) return;
    let cancelled = false;
    let frame = 0;
    const label = windowLabel.current;
    const start = () => {
      if (cancelled) return;
      const bounds = rect();
      if (!bounds) {
        // A newly docked workspace surface may mount before its split group
        // has received its first measurable size. The old one-shot return
        // meant no browser open and no readiness event, so Dock hung forever.
        frame = requestAnimationFrame(start);
        return;
      }
      void (async () => {
      try {
        const next = await browserPaneOpen(paneId, label, bounds);
        if (cancelled) return;
        ownedRef.current = true;
        await browserPaneSetVisible(paneId, true, label);
        if (cancelled) return;
        paneStateOwnerRef.current = paneId;
        const previous = useBrowserActivityStore.getState().bySession[paneId];
        if (previous?.lastError) {
          useBrowserActivityStore.getState().record({ ...previous, lastError: null });
        }
        setState(next);
        const selected = next.tabs.find((tab) => tab.active);
        setAddress(selected && selected.url !== "about:blank" ? selected.url : "");
        // The old host must not be discarded until the replacement has
        // actually completed its native WebView2 rehost. The workstation
        // controller uses this acknowledgement to finish Detach/Dock.
        await emit("browser-panel-host-ready", { paneId, windowLabel: label });
        await openPendingLocalRef.current();
      } catch (error) {
        ownedRef.current = false;
        if (!cancelled) {
          const message = error instanceof Error ? error.message : String(error);
          const previous = useBrowserActivityStore.getState().bySession[paneId];
          useBrowserActivityStore.getState().record({
            sessionId: paneId,
            activeCalls: previous?.activeCalls ?? 0,
            used: previous?.used ?? false,
            lastError: message,
          });
          console.error("[browser-pane] native host initialization failed", {
            paneId, windowLabel: label, error,
          });
          // A failed native rehost must abort the detach/dock transaction.
          // Otherwise the panel controller waits for a success event that
          // will never arrive, while the receiving Browser looks empty.
          void emit("browser-panel-host-failed", {
            paneId,
            windowLabel: label,
            error: error instanceof Error ? error.message : String(error),
          }).catch(() => undefined);
        }
      }
      })();
    };
    frame = requestAnimationFrame(start);
    return () => {
      cancelled = true;
      cancelAnimationFrame(frame);
      ownedRef.current = false;
      lastSentRef.current = "";
      // Hide, do not close. Switching viewport tabs must not throw away the
      // pages you had open — the host and its tabs stay alive underneath.
      void browserPaneSetVisible(paneId, false, label).catch(() => undefined);
    };
  }, [paneId, rect, visible, openAttempt]);

  // A late hide from a previous React effect (notably after HMR or a
  // detach/dock) can land AFTER the replacement's visible=true command.
  // Then the address bar still has the live page but the composition surface
  // is blank. Reconcile the native hidden flag while this browser is on
  // screen. Never expose a browser behind an intentional modal suppression.
  useEffect(() => {
    if (!visible) return;
    let disposed = false;
    let inFlight = false;
    const reconcile = async (forceRepaint = false) => {
      if (inFlight || !ownedRef.current || !shouldBeVisibleRef.current || disposed) return;
      inFlight = true;
      try {
        const native = await browserPaneState(paneId);
        if (native.open && (native.hidden === true || forceRepaint) && !disposed &&
            shouldBeVisibleRef.current && ownedRef.current) {
          await browserPaneSetVisible(paneId, true, windowLabel.current);
          if (!disposed) setState(await browserPaneState(paneId));
        }
      } catch (error) {
        if (!disposed) console.warn("[browser-pane] visibility reconciliation failed", error);
      } finally {
        inFlight = false;
      }
    };
    const interval = globalThis.setInterval(() => void reconcile(), 2000);
    // A retained DirectComposition controller can lose its visible frame
    // during a window/display transition without changing pane.hidden.
    // Reapplying its layout on focus is safe and does not reset navigation.
    const onFocus = () => void reconcile(true);
    window.addEventListener?.("focus", onFocus);
    return () => {
      disposed = true;
      globalThis.clearInterval(interval);
      window.removeEventListener?.("focus", onFocus);
    };
  }, [paneId, visible]);

  // Follow the hole every frame. Enumerating the events that move it does not
  // work: panel resize writes sibling styles directly, so a pushed panel moves
  // without any resize or scroll event firing.
  useEffect(() => {
    let frame = 0;
    let disposed = false;
    let inFlight = false;
    const tick = () => {
      if (disposed) return;
      frame = requestAnimationFrame(tick);
      if (!ownedRef.current) return;
      const bounds = rect();
      if (!bounds) return;
      const key = `${bounds.x},${bounds.y},${bounds.width},${bounds.height}`;
      if (key === lastSentRef.current || inFlight) return;
      lastSentRef.current = key;
      inFlight = true;
      void browserPaneSetBounds(paneId, bounds, windowLabel.current)
        .catch(() => {
          lastSentRef.current = "";
        })
        .finally(() => {
          inFlight = false;
        });
    };
    frame = requestAnimationFrame(tick);
    return () => {
      disposed = true;
      cancelAnimationFrame(frame);
    };
  }, [paneId, rect]);

  // The page owns the address, not the text box: redirects and link clicks
  // change it without the frontend asking.
  useEffect(() => {
    const pending = listen<{ paneId: string; tabId: number; navigationError?: string | null }>(BROWSER_PANE_NAVIGATED, (event) => {
      if (event.payload?.paneId !== paneId) return;
      if (Object.prototype.hasOwnProperty.call(event.payload, "navigationError")) {
        setNavigationError(event.payload.navigationError ?? null);
      }
      void browserPaneState(paneId)
        .then((next) => {
          setState(next);
          const current = next.tabs.find((tab) => tab.active);
          if (current && !editing) {
            setAddress(current.url === "about:blank" ? "" : current.url);
          }
        })
        .catch(() => undefined);
    });
    return () => {
      void pending.then((un) => un()).catch(() => undefined);
    };
  }, [editing, paneId]);

  // Annotate and Pick live on the pane's chrome, so the menu forwards them
  // here rather than acting on the page itself.
  useEffect(() => {
    const pending = listen<{ paneId: string; action: string }>(BROWSER_PANE_MENU_ACTION, (event) => {
      if (event.payload?.paneId !== paneId) return;
      if (event.payload.action === "annotate") {
        setInking(true);
        void browserPaneSetInk(paneId, true).catch(() => setInking(false));
      }
      if (event.payload.action === "pick") {
        setPicking(true);
        void browserPaneSetPicker(paneId, true).catch(() => setPicking(false));
      }
    });
    return () => {
      void pending.then((un) => un()).catch(() => undefined);
    };
  }, [paneId]);

  // One selection per arming: the backend disarms as soon as a pick lands.
  useEffect(() => {
    const pending = listen<PickedElement>(BROWSER_PANE_ELEMENT_PICKED, (event) => {
      if (event.payload?.paneId !== paneId) return;
      setPicking(false);
      setPicked(event.payload?.resolved ? event.payload : null);
    });
    return () => {
      void pending.then((un) => un()).catch(() => undefined);
    };
  }, [paneId]);

  const toLocal = useCallback((event: { clientX: number; clientY: number }) => {
    const node = holeRef.current;
    if (!node) return { x: 0, y: 0 };
    const r = node.getBoundingClientRect();
    const dpr = readDpr();
    return {
      x: Math.round((event.clientX - r.left) * dpr),
      y: Math.round((event.clientY - r.top) * dpr),
    };
  }, []);

  const enqueueMouse = useCallback((
    kind: BrowserPaneMouseInput["kind"],
    x: number,
    y: number,
    wheel = 0,
    buttons = 0,
    modifiers = 0,
    tabId = inputQueueOwner.tabIdRef.current,
  ) => {
    if (tabId === null) return;
    const input: BrowserPaneMouseInput = { kind, tabId, x, y, wheel, buttons, modifiers };
    void inputQueue.enqueue(input);
  }, [inputQueue]);

  const enqueueContextMenu = useCallback((tabId: number, x: number, y: number) => {
    const input: BrowserPaneInput = { kind: "context-menu", tabId, x, y };
    void inputQueue.enqueue(input);
  }, [inputQueue]);

  const releasePointerCapture = useCallback((pointerId = capturedPointerIdRef.current) => {
    if (pointerId === null || capturedPointerIdRef.current !== pointerId) return;
    capturedPointerIdRef.current = null;
    try {
      const node = holeRef.current;
      if (node?.hasPointerCapture?.(pointerId)) node.releasePointerCapture?.(pointerId);
    } catch {
      // Pointer capture can already be released by the browser during teardown.
    }
  }, []);

  const cancelPointer = useCallback((
    pointerId: number,
    tabId = pressedTabIdRef.current ?? inputQueueOwner.tabIdRef.current,
  ) => {
    if (capturedPointerIdRef.current !== pointerId && pressedButtonsRef.current === 0) return;
    pressedButtonsRef.current = 0;
    pressedTabIdRef.current = null;
    wheelDeltaRef.current.reset();
    releasePointerCapture(pointerId);
    if (tabId !== null) enqueueMouse("cancel", 0, 0, 0, 0, 0, tabId);
  }, [enqueueMouse, releasePointerCapture]);

  useEffect(() => {
    inputQueue.activate();
    inputQueueOwner.tabIdRef.current = paneStateOwnerRef.current === paneId ? active?.id ?? null : null;
    return () => {
      const tabId = pressedTabIdRef.current ?? inputQueueOwner.tabIdRef.current;
      const finalCancel = pressedButtonsRef.current !== 0 && tabId !== null
        ? { kind: "cancel" as const, tabId, x: 0, y: 0, wheel: 0, buttons: 0, modifiers: 0 }
        : undefined;
      pressedButtonsRef.current = 0;
      pressedTabIdRef.current = null;
      inputQueueOwner.tabIdRef.current = null;
      wheelDeltaRef.current.reset();
      releasePointerCapture();
      inputQueue.dispose(finalCancel);
    };
  }, [inputQueueOwner, releasePointerCapture]);

  useEffect(() => {
    if (visible) return;
    const tabId = pressedTabIdRef.current ?? inputQueueOwner.tabIdRef.current;
    if (pressedButtonsRef.current !== 0 && tabId !== null) {
      pressedButtonsRef.current = 0;
      pressedTabIdRef.current = null;
      enqueueMouse("cancel", 0, 0, 0, 0, 0, tabId);
    }
    wheelDeltaRef.current.reset();
    releasePointerCapture();
  }, [enqueueMouse, inputQueueOwner, releasePointerCapture, visible]);

  const previousTabIdRef = useRef<number | null>(active?.id ?? null);
  const previousPaneIdRef = useRef(paneId);
  useEffect(() => {
    const currentTabId = active?.id ?? null;
    if (previousPaneIdRef.current !== paneId) {
      previousPaneIdRef.current = paneId;
      previousTabIdRef.current = currentTabId;
      return;
    }
    const previousTabId = previousTabIdRef.current;
    previousTabIdRef.current = currentTabId;
    if (previousTabId !== null && previousTabId !== currentTabId && pressedButtonsRef.current !== 0) {
      pressedButtonsRef.current = 0;
      pressedTabIdRef.current = null;
      wheelDeltaRef.current.reset();
      releasePointerCapture();
      enqueueMouse("cancel", 0, 0, 0, 0, 0, previousTabId);
    }
  }, [active?.id, enqueueMouse, paneId, releasePointerCapture]);

  const cancelHeldButtons = useCallback(() => {
    if (pressedButtonsRef.current === 0) return;
    const tabId = pressedTabIdRef.current ?? inputQueueOwner.tabIdRef.current;
    pressedButtonsRef.current = 0;
    pressedTabIdRef.current = null;
    wheelDeltaRef.current.reset();
    releasePointerCapture();
    if (tabId !== null) enqueueMouse("cancel", 0, 0, 0, 0, 0, tabId);
  }, [enqueueMouse, inputQueueOwner, releasePointerCapture]);

  const handleWheel = useCallback((event: WheelEvent) => {
    event.preventDefault();
    const { x, y } = toLocal(event);
    const bounds = holeRef.current?.getBoundingClientRect();
    const modifiers = mouseModifierMask(event);
    // WebView2 wants 120-unit wheel ticks. DOM pixel deltas are fractional
    // trackpad motion; the accumulator carries sub-tick remainders forward.
    const vertical = wheelDeltaRef.current.normalize(-event.deltaY, event.deltaMode, bounds?.height ?? 1, "vertical");
    const horizontal = wheelDeltaRef.current.normalize(event.deltaX, event.deltaMode, bounds?.width ?? 1, "horizontal");
    if (vertical !== 0) enqueueMouse("wheel", x, y, vertical, event.buttons, modifiers);
    if (horizontal !== 0) enqueueMouse("hwheel", x, y, horizontal, event.buttons, modifiers);
  }, [enqueueMouse, toLocal]);

  useEffect(() => {
    const node = holeRef.current;
    if (!node) return;
    node.addEventListener("wheel", handleWheel, { passive: false });
    return () => node.removeEventListener("wheel", handleWheel);
  }, [handleWheel]);

  useEffect(() => {
    // Tauri reports blur when focus moves into the guest WebView2.
    // Cancel on native window deactivation and keep capture across the handoff.
    const pending = listen<{ windowLabel: string }>("browser-pane-window-deactivated", ({ payload }) => {
      if (payload.windowLabel === windowLabel.current) cancelHeldButtons();
    });
    const observedDocument = typeof document === "undefined" ? null : document;
    const onVisibilityChange = () => {
      if (observedDocument?.visibilityState === "hidden") cancelHeldButtons();
    };
    observedDocument?.addEventListener?.("visibilitychange", onVisibilityChange);
    return () => {
      void pending.then((unlisten) => unlisten()).catch(() => undefined);
      observedDocument?.removeEventListener?.("visibilitychange", onVisibilityChange);
    };
  }, [cancelHeldButtons]);

  // Cave Paintings, drawn inside the page.
  //
  // The old lane froze the page into a PNG and handed it to the app-side
  // overlay, because our own DOM cannot draw above the browser's surface. That
  // is why it could not scroll and why it stretched. The ink surface now lives
  // in the page's own document instead, so it stacks over the page normally;
  // the toolbar, the marks and the commit all happen in there, and the only
  // thing that comes back is the finished raster.
  const annotate = useCallback(async () => {
    const next = !inking;
    setInking(next);
    try {
      await browserPaneSetInk(paneId, next);
    } catch {
      setInking(false);
    }
  }, [inking, paneId]);

  // Add to chat inside the page lands here as a finished frame plus a manifest
  // of what was drawn — the same pair the app-side painting attachment carries.
  useEffect(() => {
    const committed = listen<InkCommit>(BROWSER_PANE_INK_COMMITTED, (event) => {
      const payload = event.payload;
      if (payload?.paneId !== paneId) return;
      setInking(false);
      if (!payload?.frame) return;
      void chatStore.getState().addPaintingAttachment({
        manifest: payload.manifest,
        imageBase64: payload.frame.pngBase64,
        title: payload.url ?? "browser page",
        objectCount: payload.markCount,
        imageMeta: {
          width: payload.frame.physicalWidth,
          height: payload.frame.physicalHeight,
          mimeType: "image/png",
          byteLength: Math.floor((payload.frame.pngBase64.length * 3) / 4),
          source: "painting",
        },
        hasUsefulAnchors: payload.markCount > 0,
      });
    });
    const closed = listen<{ paneId: string }>(BROWSER_PANE_INK_CLOSED, (event) => {
      if (event.payload?.paneId === paneId) setInking(false);
    });
    return () => {
      void committed.then((un) => un()).catch(() => undefined);
      void closed.then((un) => un()).catch(() => undefined);
    };
  }, [chatStore, paneId]);

  const go = useCallback(async () => {
    if (!active) return;
    setEditing(false);
    setNavigationError(null);
    try {
      // A local path is authorized and served, never handed over as `file://`.
      // Opening one inside the project is silent; outside it, the ordinary
      // permission prompt appears and this call waits for the answer.
      if (looksLocal(address)) {
        await browserPaneOpenLocal(paneId, address, ownerSessionId);
        setState(await browserPaneState(paneId));
        return;
      }
      setState(await browserPaneNavigate(paneId, active.id, address));
    } catch (error) {
      setNavigationError(error instanceof Error ? error.message : String(error));
    }
  }, [active, address, ownerSessionId, paneId]);

  // Borderless glyphs. A border per button reads as a form; a browser toolbar
  // is bare icons that only acquire a surface on hover.
  const chip =
    "flex h-8 w-8 shrink-0 items-center justify-center rounded-panel text-[var(--text-secondary)] transition-colors hover:bg-[rgba(255,255,255,0.07)] hover:text-[var(--text-primary)]";

  return (
    <section
      data-browser-pane
      data-tab-count={state.tabs.length}
      className="flex h-full min-h-[240px] flex-col overflow-hidden border border-[var(--glass-border)]"
    >
      {/* tab strip */}
      <div className="flex h-9 shrink-0 items-center gap-1 px-2">
        {state.tabs.map((tab) => (
          <button
            key={tab.id}
            type="button"
            data-browser-tab={tab.id}
            onClick={() => void browserPaneSelectTab(paneId, tab.id).then(setState).catch(() => undefined)}
            className={`group flex h-7 min-w-0 max-w-[190px] items-center gap-2 rounded-panel px-2 text-ui ${
              tab.active
                ? "bg-[rgba(255,255,255,0.06)] text-[var(--text-primary)]"
                : "text-[var(--text-secondary)]"
            }`}
          >
            <span className="truncate">{tabLabel(tab)}</span>
            <span
              role="button"
              tabIndex={-1}
              aria-label="Close tab"
              onClick={(event) => {
                event.stopPropagation();
                void browserPaneCloseTab(paneId, tab.id).then(setState).catch(() => undefined);
              }}
              className="shrink-0 opacity-0 group-hover:opacity-100"
            >
              <X size={11} />
            </span>
          </button>
        ))}
        <button
          type="button"
          title="New tab"
          onClick={() => void browserPaneNewTab(paneId).then(setState).catch(() => undefined)}
          className={chip}
        >
          <Plus size={12} />
        </button>
        <span className="min-w-0 flex-1" />
        {onDock && (
          <button
            type="button"
            title="Dock"
            disabled={docking}
            onClick={() => {
              if (docking) return;
              setDockError(null);
              setDocking(true);
              void onDock().catch((error) => {
                setDockError(error instanceof Error ? error.message : String(error));
              }).finally(() => setDocking(false));
            }}
            className="mono shrink-0 rounded-panel border border-[rgba(var(--mode-accent-rgb),0.28)] px-2 py-1 text-meta font-semibold uppercase text-[var(--mode-accent)]"
          >
            {docking ? "Docking…" : "Dock"}
          </button>
        )}
      </div>
      {dockError && <div role="alert" className="border-b border-[var(--status-red)] px-3 py-2 text-meta text-[var(--status-red)]">Dock failed: {dockError}</div>}

      {/* address bar */}
      <div className="flex h-10 shrink-0 items-center gap-2 border-b border-[var(--glass-border)] px-2">
        <button
          type="button"
          title="Back"
          onClick={() => active && void browserPaneHistory(paneId, active.id, -1)}
          className={chip}
        >
          <ArrowLeft size={12} />
        </button>
        <button
          type="button"
          title="Forward"
          onClick={() => active && void browserPaneHistory(paneId, active.id, 1)}
          className={chip}
        >
          <ArrowRight size={12} />
        </button>
        <button
          type="button"
          title="Reload"
          onClick={() => active && void browserPaneHistory(paneId, active.id, 0)}
          className={chip}
        >
          <RotateCw size={12} />
        </button>
        <input
          ref={addressRef}
          value={address}
          placeholder="Type a URL"
          spellCheck={false}
          aria-label="Address"
          onFocus={() => setEditing(true)}
          onBlur={() => setEditing(false)}
          onChange={(event) => setAddress(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter") void go();
          }}
          className="min-w-0 flex-1 rounded-full bg-[rgba(255,255,255,0.06)] px-4 py-1.5 text-center text-ui text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)] focus:bg-[rgba(255,255,255,0.10)]"
        />
        <button
          type="button"
          title={inking ? "Stop annotating" : "Annotate this page"}
          aria-pressed={inking}
          onClick={() => void annotate()}
          className={inking ? `${chip} text-[var(--mode-accent)]` : chip}
        >
          <Pencil size={13} />
        </button>
        <button
          type="button"
          title={picking ? "Cancel picking" : "Pick an element"}
          aria-pressed={picking}
          onClick={() => {
            const next = !picking;
            setPicking(next);
            void browserPaneSetPicker(paneId, next).catch(() => setPicking(false));
          }}
          className={
            picking ? `${chip} border-[var(--mode-accent)] text-[var(--mode-accent)]` : chip
          }
        >
          <MousePointerSquareDashed size={12} />
        </button>

      </div>

      {picked && (
        <div className="flex shrink-0 items-center gap-2 border-b border-[var(--glass-border)] bg-[rgba(16,16,18,0.92)] px-3 py-2">
          <span className="mono truncate text-meta text-[var(--text-secondary)]">
            {picked.html || `<${picked.tag}>`}
          </span>
          <button
            type="button"
            onClick={() => {
              // Same composer collection as paintings and images, so an element
              // and a painting compose in one message.
              chatStore.getState().addBrowserElementAttachment({
                html: picked.html,
                selector: picked.selector,
                tag: picked.tag,
                role: picked.role,
                name: picked.name,
                url: picked.url,
                rect: picked.rect,
                generation: picked.generation,
              });
              setPicked(null);
            }}
            className="mono ml-auto shrink-0 rounded-panel border border-[var(--glass-border)] px-2 py-1 text-meta text-[var(--text-primary)]"
          >
            Add to chat
          </button>
          <button
            type="button"
            onClick={() => setPicked(null)}
            className="mono shrink-0 text-meta text-[var(--text-muted)] underline"
          >
            clear
          </button>
        </div>
      )}

      {/* The browser is composited over this hole. Pointer events land here
          and are forwarded; the hole itself never paints anything. */}
      <div
        ref={holeRef}
        data-browser-hole
        className="relative min-h-0 flex-1"
        onPointerMove={(event) => {
          const { x, y } = toLocal(event);
          const previousButtons = pressedButtonsRef.current;
          const ownsGesture = pressedTabIdRef.current !== null && previousButtons !== 0;
          const tabId = ownsGesture ? pressedTabIdRef.current : inputQueueOwner.tabIdRef.current;
          if (ownsGesture) {
            for (const kind of mouseButtonTransitions(previousButtons, event.buttons)) {
              enqueueMouse(kind, x, y, 0, event.buttons, mouseModifierMask(event), tabId);
            }
            pressedButtonsRef.current = event.buttons;
            if (event.buttons === 0) pressedTabIdRef.current = null;
          }
          // A held button may have originated outside the hole, or the gesture
          // may already have been canceled. Forward only hover movement then;
          // never adopt the OS button mask or synthesize a new down here.
          enqueueMouse("move", x, y, 0, ownsGesture ? event.buttons : 0, mouseModifierMask(event), tabId);
        }}
        onPointerDown={(event) => {
          // Keep the app webview from claiming DOM focus; native down focuses
          // the guest and sends the button atomically on the UI thread.
          event.preventDefault();
          // The host can briefly regain focus during the native handoff.
          addressRef.current?.blur();
          const existingPointer = capturedPointerIdRef.current;
          if (existingPointer !== null && existingPointer !== event.pointerId) {
            cancelPointer(existingPointer);
          }
          try {
            event.currentTarget.setPointerCapture?.(event.pointerId);
            if (event.currentTarget.hasPointerCapture?.(event.pointerId)) {
              capturedPointerIdRef.current = event.pointerId;
            }
          } catch {
            // Pointer capture can fail if a browser/OS transition already canceled the pointer.
          }
          const { x, y } = toLocal(event);
          const previousButtons = pressedButtonsRef.current;
          const tabId = pressedTabIdRef.current ?? inputQueueOwner.tabIdRef.current;
          for (const kind of mouseButtonTransitions(previousButtons, event.buttons)) {
            enqueueMouse(kind, x, y, 0, event.buttons, mouseModifierMask(event), tabId);
          }
          pressedButtonsRef.current = event.buttons;
          if (event.buttons === 0) pressedTabIdRef.current = null;
          else pressedTabIdRef.current = tabId;
        }}
        onPointerUp={(event) => {
          const { x, y } = toLocal(event);
          const previousButtons = pressedButtonsRef.current;
          const tabId = pressedTabIdRef.current ?? inputQueueOwner.tabIdRef.current;
          for (const kind of mouseButtonTransitions(previousButtons, event.buttons)) {
            enqueueMouse(kind, x, y, 0, event.buttons, mouseModifierMask(event), tabId);
          }
          pressedButtonsRef.current = event.buttons;
          if (event.buttons === 0) {
            pressedTabIdRef.current = null;
            releasePointerCapture(event.pointerId);
          }
        }}
        onPointerCancel={(event) => cancelPointer(event.pointerId)}
        onLostPointerCapture={(event) => {
          if (capturedPointerIdRef.current !== event.pointerId) return;
          if (pressedButtonsRef.current !== 0) cancelPointer(event.pointerId);
          else capturedPointerIdRef.current = null;
        }}
        onPointerLeave={(event) => {
          // Pointer capture delivers the eventual up outside the hole. If
          // capture was lost while pressed, cancel rather than strand a button.
          if (pressedButtonsRef.current !== 0) {
            if (capturedPointerIdRef.current === event.pointerId) return;
            cancelPointer(event.pointerId);
            return;
          }
          // WebView2 LEAVE has no point; do not pass out-of-bounds DOM coords.
          enqueueMouse("leave", 0, 0);
        }}
        onContextMenu={(event) => {
          // WebView2's own menu is disabled: in composition hosting it places
          // itself from bounds that sit at the window origin, so it opened in
          // the middle of the app. Our menu is drawn in the GUEST page, whose
          // CSS viewport can have a different scale than Code Dweller's UI
          // (DPI, app zoom, WebView2 zoom). Pass the fractional click position
          // inside the hole and convert using the GUEST viewport dimensions.
          event.preventDefault();
          const tabId = inputQueueOwner.tabIdRef.current;
          const host = holeRef.current?.getBoundingClientRect();
          if (tabId === null || !host || host.width <= 0 || host.height <= 0) return;
          const fraction = (distance: number, length: number) =>
            Math.min(1, Math.max(0, distance / length));
          enqueueContextMenu(
            tabId,
            fraction(event.clientX - host.left, host.width),
            fraction(event.clientY - host.top, host.height),
          );
        }}
      />
      {navigationError && <div role="alert" className="mx-3 mb-3 rounded-panel border border-red-500/40 bg-[var(--bg-base)] p-3 text-ui text-[var(--text-primary)]">
        Could not load this page: {navigationError}
      </div>}
    </section>
  );
}
