import { RefreshCw, ScreenShare } from "lucide-react";
import { useEffect } from "react";
import { useBrowserControllerStore } from "../stores/browserControllerStore";

export function BrowserViewportPanel() {
  const browserState = useBrowserControllerStore((state) => state.state);
  const loaded = useBrowserControllerStore((state) => state.loaded);
  const error = useBrowserControllerStore((state) => state.error);
  const load = useBrowserControllerStore((state) => state.load);

  useEffect(() => {
    void load().catch(() => undefined);
  }, [load]);

  const hasScreenshot = Boolean(browserState?.screenshotBase64);

  return (
    <section
      data-browser-viewport-panel="true"
      data-loaded={loaded}
      data-passive="true"
      data-has-screenshot={hasScreenshot}
      data-screenshot-count={browserState?.screenshotCount ?? 0}
      data-action-count={browserState?.actionCount ?? 0}
      data-status={browserState?.status ?? "idle"}
      className="flex h-full min-h-[240px] flex-col overflow-hidden border border-[var(--glass-border)] bg-[rgba(8,14,24,0.42)]"
    >
      <div className="flex h-10 items-center gap-2 border-b border-[var(--glass-border)] px-3">
        <ScreenShare size={14} className="text-[var(--accent-cyan)]" />
        <div className="min-w-0 flex-1">
          <div className="mono truncate text-[10px] font-semibold uppercase tracking-[1px] text-[var(--accent-cyan)]">
            Browser
          </div>
          <div className="truncate text-[11px] text-[var(--text-secondary)]">
            {browserState?.title || browserState?.url || "No browser activity yet"}
          </div>
        </div>
        <button
          type="button"
          title="Refresh browser state"
          onClick={() => void load().catch(() => undefined)}
          className="flex h-7 w-7 items-center justify-center rounded-[7px] border border-[var(--glass-border)] bg-[rgba(20,34,54,0.42)] text-[var(--text-secondary)]"
        >
          <RefreshCw size={12} />
        </button>
      </div>
      <div className="relative flex min-h-0 flex-1 items-center justify-center bg-[rgba(3,7,13,0.7)]">
        {hasScreenshot ? (
          <img
            data-browser-screenshot="true"
            src={`data:image/png;base64,${browserState?.screenshotBase64}`}
            alt=""
            className="h-full w-full object-contain"
          />
        ) : (
          <div className="mono text-[10px] uppercase tracking-[1.5px] text-[var(--text-muted)]">
            Passive screenshot surface
          </div>
        )}
      </div>
      <div className="mono flex h-8 items-center gap-3 border-t border-[var(--glass-border)] px-3 text-[10px] text-[var(--text-secondary)]">
        <span>{browserState?.status ?? "idle"}</span>
        <span>{browserState?.screenshotCount ?? 0} shots</span>
        <span>{browserState?.actionCount ?? 0} acts</span>
        {error && <span className="ml-auto text-[var(--status-red)]">{error}</span>}
      </div>
    </section>
  );
}
