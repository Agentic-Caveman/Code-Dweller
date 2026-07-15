import type { ReactElement } from "react";
import { Cpu, GitFork } from "lucide-react";
import { useActiveModelPoller, useActiveModelStore } from "../stores/activeModelStore";
import { usePreferencesStore } from "../stores/preferencesStore";

interface ActiveModelIndicatorProps {
  compact?: boolean;
}

export function shortModelId(modelId: string) {
  const parts = modelId.split(/[\\/]/).filter(Boolean);
  return (parts.length ? parts[parts.length - 1] : modelId).replace(/\.gguf$/i, "") || modelId;
}

function Pill({
  compact,
  tone,
  icon,
  label,
  prefix,
  suffix,
  title,
  data,
}: {
  compact: boolean;
  tone: string;
  icon: "cpu" | "fork";
  label: string;
  prefix?: string;
  suffix?: string;
  title: string;
  data: Record<string, string | boolean>;
}) {
  const Icon = icon === "fork" ? GitFork : Cpu;
  return (
    <div
      {...Object.fromEntries(Object.entries(data).map(([key, value]) => [key, String(value)]))}
      className={
        compact
          ? "flex h-7 max-w-[180px] items-center gap-1.5 rounded-[8px] border border-[rgba(var(--mode-accent-rgb),0.22)] bg-[rgba(var(--mode-accent-rgb),0.07)] px-2"
          : "flex h-8 max-w-[280px] items-center gap-2 rounded-[9px] border border-[rgba(var(--mode-accent-rgb),0.22)] bg-[rgba(22,22,25,0.68)] px-3"
      }
      title={title}
    >
      <Icon size={compact ? 12 : 13} className="shrink-0" style={{ color: tone }} />
      {prefix && (
        <span className="mono shrink-0 text-[9.5px] font-semibold uppercase tracking-[0.6px] text-[var(--text-muted)]">
          {prefix}
        </span>
      )}
      <span className="mono min-w-0 truncate text-[10.5px] font-semibold" style={{ color: tone }}>
        {label}
      </span>
      {!compact && suffix && (
        <span className="mono shrink-0 text-[9.5px] text-[var(--text-muted)]">{suffix}</span>
      )}
    </div>
  );
}

// Role-aware model pills. One pill when a single model serves both the main
// agent and sub-agents (or nothing is loaded); the main-agent pill is prefixed
// with the agent's name when it is caveman-exclusive, and a separate sub-agent
// pill appears whenever sub-agents have their own model.
export function ActiveModelIndicator({ compact = false }: ActiveModelIndicatorProps) {
  const status = useActiveModelStore((state) => state.status);
  const agentName = usePreferencesStore((store) => store.preferences?.agentName?.trim() || "Caveman");
  useActiveModelPoller();

  const mainLoaded = Boolean(status?.loaded && status?.modelId);
  const mainRole = status?.modelRole ?? (mainLoaded ? "both" : null);
  const subagentModelId = status?.subagentModelId ?? null;
  const isLocal = (status?.route ?? "local") === "local";
  const green = "var(--status-green)";
  const muted = "var(--text-muted)";

  const pills: ReactElement[] = [];
  if (mainLoaded) {
    const exclusive = mainRole === "caveman" || Boolean(subagentModelId);
    pills.push(
      <Pill
        key="main"
        compact={compact}
        tone={green}
        icon="cpu"
        prefix={exclusive ? agentName : undefined}
        label={shortModelId(status?.modelId ?? "")}
        suffix={isLocal ? `${status?.contextMax ?? 0} ctx` : status?.route}
        title={status?.modelId ?? ""}
        data={{
          "data-active-model-indicator": true,
          "data-active-model-loaded": true,
          "data-active-model-id": status?.modelId ?? "",
          "data-active-model-route": status?.route ?? "",
          "data-active-model-role": exclusive ? "caveman" : "both",
        }}
      />,
    );
  }
  if (subagentModelId) {
    pills.push(
      <Pill
        key="subagent"
        compact={compact}
        tone={green}
        icon="fork"
        prefix="sub-agent"
        label={shortModelId(subagentModelId)}
        suffix={status?.subagentRoute ?? undefined}
        title={subagentModelId}
        data={{
          "data-subagent-model-indicator": true,
          "data-subagent-model-id": subagentModelId,
          "data-subagent-model-route": status?.subagentRoute ?? "",
        }}
      />,
    );
  }
  if (pills.length === 0) {
    pills.push(
      <Pill
        key="idle"
        compact={compact}
        tone={muted}
        icon="cpu"
        label={compact ? "no model" : "no model · idle"}
        title="No model loaded"
        data={{
          "data-active-model-indicator": true,
          "data-active-model-loaded": false,
          "data-active-model-id": "",
          "data-active-model-route": status?.route ?? "",
        }}
      />,
    );
  }

  return <div className="flex min-w-0 items-center gap-1.5">{pills}</div>;
}
