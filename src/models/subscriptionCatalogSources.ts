import type { SubscriptionModel, SubscriptionStatus } from "../ipc/subscription";
import { catalogSourceKey, type SubscriptionCatalogSource } from "./modelCatalog";

/**
 * The subscription providers the canonical catalog carries.
 *
 * This list existed twice — once in the Model Control Center and once in the
 * composer's model picker — and both wrote the same catalog store. Two writers
 * spelling the same thing out separately do not disagree until one of them
 * gains a provider, at which point the catalog gains and loses that provider
 * depending on which component rendered last.
 */
export interface SubscriptionCatalogProvider {
  id: string;
  label: string;
  /** A process on this machine rather than an account — reachable without a
   *  sign-in, so nothing about it can be gated on a connection status. */
  local?: boolean;
}

export const SUBSCRIPTION_CATALOG_PROVIDERS: readonly SubscriptionCatalogProvider[] = [
  { id: "chatgpt", label: "ChatGPT Subscription" },
  { id: "cline-pass", label: "Cline Pass" },
  { id: "xai", label: "Grok Subscription" },
  { id: "claude-subscription", label: "Claude Pro/Max" },
];

/** Just the parts of the subscription store the catalog is built from. */
export interface SubscriptionCatalogState {
  status: SubscriptionStatus | null;
  models: SubscriptionModel[];
  statusesByProvider: Record<string, SubscriptionStatus | null | undefined>;
  modelsByProvider: Record<string, SubscriptionModel[] | null | undefined>;
  rememberedConnectionsByProvider?: Record<string, boolean | undefined>;
}

export function subscriptionCatalogSources(
  state: SubscriptionCatalogState,
): Record<string, SubscriptionCatalogSource> {
  return Object.fromEntries(
    SUBSCRIPTION_CATALOG_PROVIDERS.map((provider) => {
      const status = state.statusesByProvider[provider.id]
        ?? (provider.id === "chatgpt" ? state.status : null);
      const models = state.modelsByProvider[provider.id] ?? (provider.id === "chatgpt" ? state.models : []);
      return [provider.id, {
        label: provider.label,
        // A local provider is a process, not an account: no status could ever
        // report it connected, so gating it on one would hide it permanently.
        // chatgpt predates the per-provider maps and still keeps its state in
        // the bare `status`/`models` fields as well.
        // Older installs saved only their last successful catalog. Keep that
        // selectable during the first refresh after upgrading, too. Any live
        // status (or explicitly remembered disconnect) overrides this fallback.
        connected: provider.local === true || (status
          ? status.connected && !status.needsReauth
          : state.rememberedConnectionsByProvider?.[provider.id] ?? models.length > 0),
        models,
      }];
    }),
  );
}

/**
 * The subscription sources that have actually answered — the providers whose
 * catalog call has succeeded at least once. A provider that is still fetching,
 * or whose fetch failed, is absent, which keeps its favourites pending instead
 * of struck through.
 */
export function subscriptionConfirmedSources(
  state: { modelsHydratedByProvider: Record<string, boolean | undefined> },
): string[] {
  return SUBSCRIPTION_CATALOG_PROVIDERS.filter(
    (provider) => provider.local === true || state.modelsHydratedByProvider[provider.id] === true,
  ).map((provider) => catalogSourceKey("subscription", provider.id));
}
