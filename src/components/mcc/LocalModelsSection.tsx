import { ArrowUpRight, Star, Unlink } from "lucide-react";
import type { CanonicalModel } from "../../models/modelCatalog";
import type { LocalServerStatus } from "../../ipc/modelControl";
import { ProviderLogo } from "../model/ProviderLogo";
import { localModelViews } from "./modelControlViews";

/**
 * The Local tab's in-use list (§11.2): loaded servers' models and the real
 * session owners of their persistent runtime slots, named individually.
 *
 * This component existed and was imported by nothing, so the counts it renders
 * were never on screen — a model in use by three sessions looked the same as an
 * idle one.
 */
export function LocalModelsSection({
  models,
  localServers,
  sessionLabels,
  focusedSessionId,
  selectedKey,
  onSelect,
  onToggleFavorite,
  onOpenSession,
  onUnbind,
  pendingUnbindSessionId,
  emptyLabel = "No local models loaded or installed.",
}: {
  models: CanonicalModel[];
  localServers: LocalServerStatus[];
  sessionLabels: Readonly<Record<string, string>>;
  focusedSessionId?: string | null;
  selectedKey?: string | null;
  onSelect?: (model: CanonicalModel) => void;
  onToggleFavorite?: (model: CanonicalModel) => void;
  /** Navigate to the exact owning session, not the currently focused pane. */
  onOpenSession?: (sessionId: string) => void;
  /** §7.4 unbind — releases only this owner's selection and slot; stops no server. */
  onUnbind?: (sessionId: string) => void;
  pendingUnbindSessionId?: string | null;
  emptyLabel?: string;
}) {
  const catalog = { models, providers: [], modelsByKey: Object.fromEntries(models.map((model) => [model.key, model])), providersById: {} } as Parameters<typeof localModelViews>[0];
  const views = localModelViews(catalog);
  return (
    <section data-local-models-section className="flex min-w-0 flex-col gap-2">
      <div className="mono text-label font-semibold uppercase tracking-[2px] text-[var(--mode-accent)]">Local models</div>
      {views.length === 0 && <div className="text-ui text-[var(--text-muted)]">{emptyLabel}</div>}
      {views.map(({ model, loaded, serverIds, capacity }) => {
        // Models In Use describes this running server instance, not historical
        // selections saved by sessions that have never claimed this instance.
        // The runtime pool is the authority for its actual resident owners.
        const serverOwners = localServers
          .filter((server) => serverIds.includes(server.serverId) && server.modelId === model.modelId)
          .flatMap((server) => server.activeOwners);
        const owners = [...new Set(serverOwners.map((owner) => owner.sessionId?.trim())
          .filter((id): id is string => Boolean(id)))];
        const busyOwners = new Set(serverOwners
          .filter((owner) => Boolean(owner.requestId?.trim()))
          .map((owner) => owner.sessionId?.trim()));
        owners.sort((left, right) =>
          (sessionLabels[left] ?? left).localeCompare(sessionLabels[right] ?? right) || left.localeCompare(right));
        return (
        <div key={model.key} data-local-model-row={model.key} className={`group relative flex flex-wrap items-center gap-2 rounded-panel border px-3 py-2 ${selectedKey === model.key ? "border-[rgba(var(--mode-accent-rgb),0.34)] bg-[rgba(var(--mode-accent-rgb),0.08)]" : "border-transparent bg-[rgba(22,22,25,0.42)]"}`}>
          <button type="button" onClick={() => onSelect?.(model)} className="flex min-w-[220px] flex-1 items-center gap-2 text-left">
            <ProviderLogo logoKey={model.logoKey} providerLabel={model.providerLabel} size="sm" />
            <span className="mono min-w-0 flex-1 truncate text-meta font-semibold text-[var(--text-primary)]">{model.label}</span>
            <span className="mono shrink-0 text-micro text-[var(--text-muted)]">{loaded ? `${serverIds.length} server${serverIds.length === 1 ? "" : "s"} running` : capacity.toUpperCase()}</span>
            <span className="mono shrink-0 text-micro text-[var(--status-green)]">{owners.length} session{owners.length === 1 ? "" : "s"}</span>
          </button>
          <button type="button" aria-label={model.favorite ? `Remove ${model.label} from favorites` : `Add ${model.label} to favorites`} title={model.favorite ? "Remove from favorites" : "Add to favorites"} onClick={() => onToggleFavorite?.(model)} className="flex h-6 w-6 shrink-0 items-center justify-center rounded-control opacity-70 hover:opacity-100">
            <Star size={11} fill={model.favorite ? "var(--accent-gold)" : "none"} stroke={model.favorite ? "var(--accent-gold)" : "var(--text-muted)"} />
          </button>
          <div className="flex w-full flex-wrap items-center gap-1.5 border-t border-[var(--glass-border)] pt-2" data-local-model-bound-sessions={model.key}>
            <span className="mono mr-1 text-micro text-[var(--text-muted)]">Resident sessions</span>
            {owners.length === 0 && <span className="text-meta text-[var(--text-muted)]">None</span>}
            {owners.map((id) => {
              const name = sessionLabels[id] ?? `Session ${id}`;
              const running = busyOwners.has(id);
              return (
                <div key={id} data-local-model-bound-session={id}
                  className={`flex max-w-full items-center gap-1 rounded-control border pl-2 pr-1 py-1 ${id === focusedSessionId
                    ? "border-[rgba(var(--mode-accent-rgb),0.35)] text-[var(--mode-accent)]"
                    : "border-[var(--border)] text-[var(--text-secondary)]"}`}>
                  <button type="button" data-local-model-open-session={id}
                    disabled={!onOpenSession} title={`Open ${name}`} aria-label={`Open ${name}`}
                    onClick={() => onOpenSession?.(id)}
                    className="mono flex min-w-0 items-center gap-1 truncate text-micro hover:underline disabled:cursor-default disabled:no-underline">
                    <span className="truncate">{name}{id === focusedSessionId ? " · Focused" : ""}</span>
                    <ArrowUpRight size={12} className="shrink-0" aria-hidden="true" />
                  </button>
                  {onUnbind && (
                    <button type="button" data-local-model-unbind={id}
                      disabled={running || Boolean(pendingUnbindSessionId)}
                      title={running ? `Cannot unbind ${name} during an active inference request.`
                        : `Unbind ${name} from this model without stopping the shared server.`}
                      aria-label={`Unbind ${name}`}
                      onClick={() => onUnbind(id)}
                      className="ml-1 flex h-6 shrink-0 items-center gap-1 rounded-control border border-[var(--border)] px-1.5 text-micro hover:bg-[rgba(255,255,255,0.06)] disabled:cursor-not-allowed disabled:opacity-40">
                      <Unlink size={12} aria-hidden="true" />
                      <span>{pendingUnbindSessionId === id ? "Unbinding…" : "Unbind"}</span>
                    </button>
                  )}
                </div>
              );
            })}
          </div>
        </div>
        );
      })}
    </section>
  );
}
