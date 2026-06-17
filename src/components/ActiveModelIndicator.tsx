import { Cpu } from "lucide-react";
import { useActiveModelPoller, useActiveModelStore } from "../stores/activeModelStore";

interface ActiveModelIndicatorProps {
  compact?: boolean;
}

export function shortModelId(modelId: string) {
  const parts = modelId.split(/[\\/]/).filter(Boolean);
  return (parts.length ? parts[parts.length - 1] : modelId).replace(/\.gguf$/i, "") || modelId;
}

export function ActiveModelIndicator({ compact = false }: ActiveModelIndicatorProps) {
  const status = useActiveModelStore((state) => state.status);
  useActiveModelPoller();

  const loaded = Boolean(status?.loaded);
  const isLocal = (status?.route ?? "local") === "local";
  const label = loaded ? shortModelId(status?.modelId ?? "") : compact ? "no local model" : "no local model · idle";
  const tone = loaded ? "var(--status-green)" : "var(--text-muted)";

  return (
    <div
      data-active-model-indicator="true"
      data-active-model-loaded={loaded}
      data-active-model-id={status?.modelId ?? ""}
      data-active-model-route={status?.route ?? ""}
      className={
        compact
          ? "flex h-7 max-w-[160px] items-center gap-1.5 rounded-[8px] border border-[rgba(77,184,200,0.22)] bg-[rgba(77,184,200,0.07)] px-2"
          : "flex h-8 max-w-[260px] items-center gap-2 rounded-[9px] border border-[rgba(77,184,200,0.22)] bg-[rgba(13,27,46,0.68)] px-3"
      }
      title={loaded ? status?.modelId : "No model loaded"}
    >
      <Cpu size={compact ? 12 : 13} className="shrink-0" style={{ color: tone }} />
      <span className="mono min-w-0 truncate text-[10.5px] font-semibold" style={{ color: tone }}>
        {label}
      </span>
      {!compact && (
        <span className="mono shrink-0 text-[9.5px] text-[var(--text-muted)]">
          {loaded ? (isLocal ? `${status?.contextMax ?? 0} ctx` : status?.route) : ""}
        </span>
      )}
    </div>
  );
}
