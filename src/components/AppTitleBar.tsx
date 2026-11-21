import { useEffect, useState } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Minus, Square, Copy, X } from "lucide-react";
import "./AppTitleBar.css";

const isTauri = () => "__TAURI_INTERNALS__" in globalThis;

/** Only the main window uses custom chrome; detached panels retain native
 * decorations and their existing close persistence handlers. */
export function AppTitleBar() {
  const [maximized, setMaximized] = useState(false);
  const [windowError, setWindowError] = useState<string | null>(null);

  useEffect(() => {
    if (!isTauri()) return;
    const current = getCurrentWindow();
    let live = true;
    let unsubscribe: (() => void) | undefined;
    void current.isMaximized().then((value) => {
      if (live) setMaximized(value);
    }).catch(console.error);
    void current.onResized(() => {
      void current.isMaximized().then((value) => {
        if (live) setMaximized(value);
      }).catch(console.error);
    }).then((dispose) => {
      if (live) unsubscribe = dispose;
      else dispose();
    }).catch(console.error);
    return () => { live = false; unsubscribe?.(); };
  }, []);

  const execute = async (action: "minimize" | "toggleMaximize" | "close") => {
    if (!isTauri()) return;
    setWindowError(null);
    try {
      const current = getCurrentWindow();
      await current[action]();
      if (action === "toggleMaximize") setMaximized(await current.isMaximized());
    } catch (error) {
      setWindowError("Window action failed: " + String(error));
    }
  };

  const onBackgroundDown = (event: React.MouseEvent<HTMLElement>) => {
    if (event.button !== 0 || !isTauri()) return;
    if ((event.target as HTMLElement).closest("button")) return;
    const current = getCurrentWindow();
    if (event.detail === 2) {
      void execute("toggleMaximize");
    } else if (event.detail === 1) {
      void current.startDragging().catch((error) => setWindowError("Window drag failed: " + String(error)));
    }
  };

  return (
    <header className="cd-titlebar" data-app-titlebar onMouseDown={onBackgroundDown}>
      <div className="cd-titlebar-brand" aria-label="Code Dweller">
        <img className="cd-titlebar-icon" src="/code-dweller-cave-icon.png" alt="" draggable={false} />
        <span className="cd-titlebar-wordmark-crop">
          <img src="/code-dweller-wordmark.png" alt="Code Dweller" draggable={false} />
        </span>
      </div>
      <div className="cd-titlebar-drag-surface" aria-hidden="true" />
      {windowError && <span role="alert" className="cd-titlebar-error">{windowError}</span>}
      <div className="cd-titlebar-actions" role="group" aria-label="Window controls">
        <button type="button" aria-label="Minimize" title="Minimize" onClick={() => void execute("minimize")} data-window-minimize><Minus size={16} strokeWidth={1.8} /></button>
        <button type="button" aria-label={maximized ? "Restore" : "Maximize"} title={maximized ? "Restore" : "Maximize"} onClick={() => void execute("toggleMaximize")} data-window-maximize>{maximized ? <Copy size={14} strokeWidth={1.8} /> : <Square size={14} strokeWidth={1.8} />}</button>
        <button type="button" className="cd-titlebar-close" aria-label="Close window" title="Close" onClick={() => void execute("close")} data-window-close><X size={18} strokeWidth={1.9} /></button>
      </div>
    </header>
  );
}
