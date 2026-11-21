import { WrapToggleButton } from "../ui/WrapToggleButton";
import { writeLiveDiffLayout, writeLiveDiffWrap } from "../../lib/liveDiffPreferences";
import type { DiffLayout } from "./DiffRowsView";

export function DiffDisplayControls({ layout, wrap, onLayoutChange, onWrapChange, showLayout = true, wrapDisabled = false }: {
  layout: DiffLayout;
  wrap: boolean;
  onLayoutChange: (layout: DiffLayout) => void;
  onWrapChange: (wrap: boolean) => void;
  showLayout?: boolean;
  wrapDisabled?: boolean;
}) {
  return <>
    {showLayout && <button
      type="button"
      data-live-diff-control="diff-layout"
      data-view-control="diff-layout"
      data-control-option={layout === "unified" ? "split" : "unified"}
      data-control-active={layout}
      title={`Switch to ${layout === "unified" ? "split" : "unified"} diff`}
      onClick={() => {
        const next: DiffLayout = layout === "unified" ? "split" : "unified";
        onLayoutChange(next);
        writeLiveDiffLayout(next);
      }}
      className="shrink-0 rounded-control border border-[var(--glass-border)] px-1.5 py-0.5 text-micro uppercase tracking-[0.4px] text-[var(--text-secondary)] transition hover:border-[var(--glass-border-hi)] hover:text-[var(--mode-accent)]"
    >{layout}</button>}
    <WrapToggleButton wrap={wrap} disabled={wrapDisabled}
      disabledReason="Wrapping is unavailable for oversized diffs because it disables line virtualization"
      dataKey="diff-wrap" onToggle={() => {
      onWrapChange(!wrap);
      writeLiveDiffWrap(!wrap);
    }} />
  </>;
}
