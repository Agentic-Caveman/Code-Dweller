import type { ReactElement } from "react";
import { Cpu, GitFork } from "lucide-react";
import { useActiveModelPoller, useActiveModelStatus } from "../stores/activeModelStore";
import { useModelPresentation, activeModelLogo } from "../models/modelPresentation";
import { usePreferencesStore } from "../stores/preferencesStore";
import { ProviderLogo } from "./model/ProviderLogo";

interface ActiveModelIndicatorProps {
  compact?: boolean;
  /** The session whose binding is shown and polled. Required: this renders both
   *  inside a surface and inside the model centre, and guessing was the bug. */
  sessionId: string | null;
}

export { shortModelId } from "../models/modelPresentation";

function Pill({
  compact,
  tone,
  icon,
  label,
  prefix,
  suffix,
  title,
  data,
  logoKey,
  providerLabel,
}: {
  compact: boolean;
  tone: string;
  icon: "cpu" | "fork";
  label: string;
  prefix?: string;
  suffix?: string;
  title: string;
  data: Record<string, string | boolean>;
  logoKey?: string;
  providerLabel?: string;
}) {
  const Icon = icon === "fork" ? GitFork : Cpu;
  return (
    <div
      {...Object.fromEntries(Object.entries(data).map(([key, value]) => [key, String(value)]))}
      className={
        compact
          ? "flex h-7 max-w-[180px] items-center gap-1.5 rounded-panel border border-[rgba(var(--mode-accent-rgb),0.22)] bg-[rgba(var(--mode-accent-rgb),0.07)] px-2"
          : "flex h-8 max-w-[280px] items-center gap-2 rounded-panel border border-[rgba(var(--mode-accent-rgb),0.22)] bg-[rgba(22,22,25,0.68)] px-3"
      }
      title={title}
    >
      {logoKey ? (
        <ProviderLogo logoKey={logoKey} providerLabel={providerLabel ?? label} size={compact ? "sm" : "md"} />
      ) : (
        <Icon size={compact ? 12 : 13} className="shrink-0" style={{ color: tone }} />
      )}
      {prefix && (
        <span className="mono shrink-0 text-label font-semibold uppercase tracking-[0.6px] text-[var(--text-muted)]">
          {prefix}
        </span>
      )}
      <span className="mono min-w-0 truncate text-meta font-semibold" style={{ color: tone }}>
        {label}
      </span>
      {!compact && suffix && (
        <span className="mono shrink-0 text-label text-[var(--text-muted)]">{suffix}</span>
      )}
    </div>
  );
}

// Role-aware model pills. One pill when a single model serves both the main
// agent and sub-agents (or nothing is loaded); the main-agent pill is prefixed
// with the agent's name when it is caveman-exclusive, and a separate sub-agent
// pill appears whenever sub-agents have their own model.
export function ActiveModelIndicator({ compact = false, sessionId }: ActiveModelIndicatorProps) {
  const indicatorSessionId = sessionId;
  const status = useActiveModelStatus(indicatorSessionId);
  const agentName = usePreferencesStore((store) => store.preferences?.agentName?.trim() || "Caveman");
  useActiveModelPoller(indicatorSessionId);

  // Both the label and the logo come from one canonical presentation per role:
  // the catalog already resolved this model's brand, and a local route must not
  // flatten it back to the lettered placeholder.
  const main = useModelPresentation(status?.modelId);
  const subagent = useModelPresentation(status?.subagentModelId);

  const mainLoaded = Boolean(status?.loaded && status?.modelId);
  const mainRole = status?.modelRole ?? (mainLoaded ? "both" : null);
  const subagentModelId = status?.subagentModelId ?? null;
  const isLocal = (status?.route ?? "local") === "local";
  // One shared rule decides the pill logo: canonical identity first, route
  // mark only for models the catalog has not seen.
  const mainLogo = activeModelLogo(main, status?.route, status?.providerId, "Model");
  const subagentLogo = activeModelLogo(subagent, status?.subagentRoute, status?.subagentProviderId, "Sub-agent model");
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
        label={main?.label ?? ""}
        suffix={isLocal ? `${status?.contextMax ?? 0} ctx` : status?.route}
        title={status?.modelId ?? ""}
        logoKey={mainLogo.logoKey}
        providerLabel={mainLogo.providerLabel}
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
        label={subagent?.label ?? ""}
        suffix={status?.subagentRoute ?? undefined}
        title={subagentModelId}
        logoKey={subagentLogo.logoKey}
        providerLabel={subagentLogo.providerLabel}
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
