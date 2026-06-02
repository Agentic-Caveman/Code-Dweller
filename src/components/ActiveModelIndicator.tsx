import { useEffect, useState } from "react";
import { Cpu } from "lucide-react";
import type { SidecarStatus } from "../ipc/sidecar";
import { refreshActiveModelStatus, useModelControlStore } from "../stores/modelControlStore";

interface ActiveModelIndicatorProps {
  compact?: boolean;
}

function shortModelId(modelId: string) {
  const parts = modelId.split(/[\\/]/).filter(Boolean);
  return (parts.length ? parts[parts.length - 1] : modelId).replace(/\.gguf$/i, "") || modelId;
}

export function ActiveModelIndicator({ compact = false }: ActiveModelIndicatorProps) {
  const storeStatus = useModelControlStore((state) => state.state?.inferenceStatus ?? null);
  const [status, setStatus] = useState<SidecarStatus | null>(storeStatus);

  useEffect(() => {
    let cancelled = false;
    const refresh = () => {
      void refreshActiveModelStatus()
        .then((nextStatus) => {
          if (!cancelled) setStatus(nextStatus);
        })
        .catch(() => {
          if (!cancelled) setStatus((current) => current ?? storeStatus);
        });
    };
    refresh();
    const interval = window.setInterval(refresh, 4000);
    return () => {
      cancelled = true;
      window.clearInterval(interval);
    };
  }, [storeStatus]);

  const loaded = Boolean(status?.loaded);
  const label = loaded ? shortModelId(status?.modelId ?? "") : "No local model";
  const tone = loaded ? "var(--status-green)" : "var(--text-muted)";

  return (
    <div
      data-active-model-indicator="true"
      data-active-model-loaded={loaded}
      data-active-model-id={status?.modelId ?? ""}
      className={
        compact
          ? "flex h-7 max-w-[160px] items-center gap-1.5 rounded-[8px] border border-[rgba(77,184,200,0.22)] bg-[rgba(77,184,200,0.07)] px-2"
          : "flex h-8 max-w-[260px] items-center gap-2 rounded-[9px] border border-[rgba(77,184,200,0.22)] bg-[rgba(13,27,46,0.68)] px-3"
      }
      title={loaded ? status?.modelId : "No local model loaded"}
    >
      <Cpu size={compact ? 12 : 13} className="shrink-0" style={{ color: tone }} />
      <span className="mono min-w-0 truncate text-[10.5px] font-semibold" style={{ color: tone }}>
        {label}
      </span>
      {!compact && (
        <span className="mono shrink-0 text-[9.5px] text-[var(--text-muted)]">
          {loaded ? `${status?.contextMax ?? 0} ctx` : "idle"}
        </span>
      )}
    </div>
  );
}
