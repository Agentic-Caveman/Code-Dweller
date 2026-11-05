import { listen } from "@tauri-apps/api/event";
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import {
  ArrowLeft,
  ArrowRight,
  ExternalLink,
  MousePointerSquareDashed,
  Pencil,
  Plus,
  RotateCw,
  X,
} from "lucide-react";
import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import {
  browserPaneCloseTab,
  browserPaneFocus,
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
import { useChatHistoryStoreForSurface } from "../stores/chatHistoryContext";
import { uiModelActionSessionId } from "../stores/chatHistoryStore";
import { subscribeBrowserLocalOpen, takeBrowserLocalOpen } from "../lib/browserLocalOpen";
import { nativeSurfacesSuppressed, subscribeNativeSuppression } from "../lib/nativeOverlaySuppression";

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
  onPopOut,
  onDock,
  onClose,
}: {
  isActive?: boolean;
  onPopOut?: () => void;
  onDock?: () => void;
  onClose?: () => void;
} = {}) {
  const chatStore = useChatHistoryStoreForSurface();
  const ownerSessionId = chatStore(uiModelActionSessionId);
  const holeRef = useRef<HTMLDivElement | null>(null);
  const ownedRef = useRef(false);
  const lastSentRef = useRef("");
  // Read live, never cached: the embedded browser is positioned in physical
  // pixels, and `devicePixelRatio` carries both the monitor's scale factor and
  // the webview's UI zoom. A value captured at mount goes stale the moment the
  // user zooms (Ctrl +/-) or drags the window onto a display with a different
  // scale, and the pane then paints somewhere other than its hole.
  const readDpr = () => window.devicePixelRatio || 1;
  const windowLabel = useRef(getCurrentWebviewWindow().label);
  const paneId = ownerSessionId ?? ["unowned-browser", windowLabel.current].join(":");
  const [state, setState] = useState<PaneState>(EMPTY);
  const [address, setAddress] = useState("");
  const [editing, setEditing] = useState(false);
  const [picking, setPicking] = useState(false);
  const [inking, setInking] = useState(false);
  const [picked, setPicked] = useState<PickedElement | null>(null);
  const suppressed = useSyncExternalStore(subscribeNativeSuppression, nativeSurfacesSuppressed);
  const visible = isActive && !suppressed;

  const active = state.tabs.find((tab) => tab.active) ?? null;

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

  // Workspace tabs stay mounted while inactive. Release the native surface
  // whenever this tab is hidden, but retain its pages for the next activation.
  useEffect(() => {
    if (!visible) return;
    let cancelled = false;
    const label = windowLabel.current;
    void (async () => {
      const bounds = rect();
      if (!bounds) return;
      try {
        const next = await browserPaneOpen(paneId, label, bounds);
        if (cancelled) return;
        ownedRef.current = true;
        await browserPaneSetVisible(paneId, true);
        if (cancelled) return;
        setState(next);
        await openPendingLocalRef.current();
      } catch {
        ownedRef.current = false;
      }
    })();
    return () => {
      cancelled = true;
      ownedRef.current = false;
      lastSentRef.current = "";
      // Hide, do not close. Switching viewport tabs must not throw away the
      // pages you had open — the host and its tabs stay alive underneath.
      void browserPaneSetVisible(paneId, false).catch(() => undefined);
    };
  }, [paneId, rect, visible]);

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
      void browserPaneSetBounds(paneId, bounds)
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
    const pending = listen<{ paneId: string; tabId: number }>(BROWSER_PANE_NAVIGATED, (event) => {
      if (event.payload?.paneId !== paneId) return;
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

  const toLocal = useCallback((event: React.PointerEvent | React.WheelEvent) => {
    const node = holeRef.current;
    if (!node) return { x: 0, y: 0 };
    const r = node.getBoundingClientRect();
    const dpr = readDpr();
    return {
      x: Math.round((event.clientX - r.left) * dpr),
      y: Math.round((event.clientY - r.top) * dpr),
    };
  }, []);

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
    } catch {
      /* refusal surfaces as the page not changing */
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
        {onPopOut && (
          <button type="button" title="Pop out" onClick={onPopOut} className={chip}>
            <ExternalLink size={12} />
          </button>
        )}
        {onDock && (
          <button
            type="button"
            title="Dock"
            onClick={onDock}
            className="mono shrink-0 rounded-panel border border-[rgba(var(--mode-accent-rgb),0.28)] px-2 py-1 text-meta font-semibold uppercase text-[var(--mode-accent)]"
          >
            Dock
          </button>
        )}
        {onClose && (
          <button
            type="button"
            title="Close"
            onClick={onClose}
            className={`${chip} hover:text-[var(--status-red)]`}
          >
            <X size={12} />
          </button>
        )}
      </div>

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
        className="min-h-0 flex-1"
        onPointerMove={(event) => {
          const { x, y } = toLocal(event);
          void browserPaneMouse(paneId, "move", x, y, 0, event.buttons);
        }}
        onPointerDown={(event) => {
          const { x, y } = toLocal(event);
          void browserPaneFocus(paneId, true);
          void browserPaneMouse(paneId, event.button === 2 ? "rightdown" : "down", x, y, 0, event.buttons);
        }}
        onPointerUp={(event) => {
          const { x, y } = toLocal(event);
          void browserPaneMouse(paneId, event.button === 2 ? "rightup" : "up", x, y, 0, event.buttons);
        }}
        onPointerLeave={(event) => {
          const { x, y } = toLocal(event);
          void browserPaneMouse(paneId, "leave", x, y);
        }}
        onContextMenu={(event) => {
          // WebView2's own menu is disabled: in composition hosting it places
          // itself from bounds that sit at the window origin, so it opened in
          // the middle of the app. This one opens where the click landed.
          event.preventDefault();
          const host = holeRef.current?.getBoundingClientRect();
          // CSS pixels: the menu is positioned by the page, not by the
          // controller, and the page thinks in CSS pixels.
          void browserPaneContextMenu(
            paneId,
            Math.round(event.clientX - (host?.left ?? 0)),
            Math.round(event.clientY - (host?.top ?? 0)),
          ).catch(() => undefined);
        }}
        onWheel={(event) => {
          const { x, y } = toLocal(event);
          // WebView2 wants WHEEL_DELTA units, inverted from DOM deltaY.
          void browserPaneMouse(paneId, "wheel", x, y, Math.round(-event.deltaY), 0);
        }}
      />
    </section>
  );
}
