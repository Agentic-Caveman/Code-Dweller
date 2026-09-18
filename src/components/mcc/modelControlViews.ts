import type { LocalServerStatus } from "../../ipc/modelControl";
import type { CanonicalCatalog, CanonicalModel } from "../../models/modelCatalog";

export interface LocalModelView {
  model: CanonicalModel;
  serverIds: string[];
  loaded: boolean;
  activeSessionCount: number;
  capacity: CanonicalModel["availability"];
}

export interface FrontierProviderView {
  providerId: string;
  providerLabel: string;
  kind: "frontier" | "subscription";
  connected: boolean;
  models: CanonicalModel[];
}

/** The Local MCC view intentionally contains only local models and servers. */
export function localModelViews(catalog: CanonicalCatalog): LocalModelView[] {
  return catalog.models
    .filter((model) => model.kind === "local")
    .map((model) => ({
      model,
      serverIds: [...model.loadedServerIds],
      loaded: model.loadedServerIds.length > 0,
      activeSessionCount: model.activeSessionCount,
      capacity: model.availability,
    }))
    .sort((left, right) => {
      const loaded = Number(right.loaded) - Number(left.loaded);
      if (loaded !== 0) return loaded;
      return left.model.label.localeCompare(right.model.label) || left.model.key.localeCompare(right.model.key);
    });
}

/** The Frontier MCC view is provider-first and never mixes local servers in. */
export function frontierProviderViews(catalog: CanonicalCatalog): FrontierProviderView[] {
  return catalog.providers
    .filter((provider): provider is typeof provider & { kind: "frontier" | "subscription" } => provider.kind === "frontier" || provider.kind === "subscription")
    .map((provider) => ({
      providerId: provider.id,
      providerLabel: provider.label,
      kind: provider.kind,
      connected: provider.connected,
      models: provider.modelKeys
        .map((key) => catalog.modelsByKey[key])
        .filter((model): model is CanonicalModel => Boolean(model))
        .sort((left, right) => left.label.localeCompare(right.label) || left.key.localeCompare(right.key)),
    }))
    .filter((provider) => provider.models.length > 0)
    .sort((left, right) => left.providerLabel.localeCompare(right.providerLabel) || left.providerId.localeCompare(right.providerId));
}

// `frontierModelGroups` lived here: the same grouping derived from a model
// list alone, because `frontierProviderViews` needs a whole catalog and the
// MCC rail only has models. It was a second implementation of the composer
// picker's `groupFrontierProviders`, and the two had already drifted — the
// rail sorted alphabetically with no control while the picker offered five
// orderings. The rail uses the picker's now, so this one is gone rather than
// left to drift further.

/** Status text used by both MCC sections; it never claims an orphan is unloaded. */
export function localServerStatus(server: LocalServerStatus): "loaded" | "eject-failed" | "idle" {
  if (server.unloadFailed || server.orphanPid) return "eject-failed";
  if (server.loaded) return "loaded";
  return "idle";
}
