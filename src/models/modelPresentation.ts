import { useModelCatalogStore } from "./modelCatalogStore";
import type { CanonicalModel } from "./modelCatalog";

/**
 * The one path from a runtime model id to its display identity.
 *
 * Surfaces like the active-model pills only know the id the sidecar reports.
 * They used to each invent their own logo — most fatally by flattening every
 * local route to `"local"`, which threw away the brand the catalog had already
 * resolved (Qwen, Ornith, Meta…). `local` is a runtime route, not a brand; the
 * canonical record is authoritative for both name and logo.
 *
 * A model the catalog has not seen yet (scan still running, or a session still
 * pointing at a deleted file) falls back deliberately: the tidied filename as
 * the label and the lettered placeholder as the logo — genuinely unresolved,
 * not silently rebranded.
 */
export interface ModelPresentation {
  modelId: string;
  label: string;
  logoKey: string;
  providerLabel: string;
  /** True when identity came from the canonical catalog rather than fallback. */
  canonical: boolean;
  /** The full canonical record when one exists. */
  model: CanonicalModel | null;
}

export function shortModelId(modelId: string) {
  const parts = modelId.split(/[\\/]/).filter(Boolean);
  return (parts.length ? parts[parts.length - 1] : modelId).replace(/\.gguf$/i, "") || modelId;
}

export function modelPresentation(models: readonly CanonicalModel[], modelId: string): ModelPresentation {
  const match = models.find((model) => model.modelId === modelId);
  if (match) {
    return { modelId, label: match.label, logoKey: match.logoKey, providerLabel: match.providerLabel, canonical: true, model: match };
  }
  return { modelId, label: shortModelId(modelId), logoKey: "local", providerLabel: "Local", canonical: false, model: null };
}

export function useModelPresentation(modelId: string | null | undefined): ModelPresentation | null {
  const models = useModelCatalogStore((store) => store.catalog.models);
  if (!modelId) return null;
  return modelPresentation(models, modelId);
}

/**
 * The logo a role pill shows for an active model.
 *
 * The canonical record always wins — a local route is a transport detail, not
 * a brand. A model the catalog has not seen keeps whatever mark its route
 * implies, which means only genuinely unknown *local* models fall back to the
 * lettered placeholder.
 */
export function activeModelLogo(
  presentation: Pick<ModelPresentation, "canonical" | "logoKey" | "providerLabel"> | null | undefined,
  route: string | null | undefined,
  providerId: string | null | undefined,
  fallbackProviderLabel: string,
): { logoKey: string; providerLabel: string } {
  if (presentation?.canonical) {
    return { logoKey: presentation.logoKey, providerLabel: presentation.providerLabel };
  }
  const isLocal = (route ?? "local") === "local";
  return {
    logoKey: isLocal ? "local" : providerId || route || "model",
    // The display label for an unknown local model is "Local"; route strings
    // are for transport, not for showing to people.
    providerLabel: isLocal ? "Local" : providerId || route || fallbackProviderLabel,
  };
}
