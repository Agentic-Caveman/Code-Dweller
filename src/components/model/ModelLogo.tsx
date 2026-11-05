import { ProviderLogo } from "./ProviderLogo";
import type { CanonicalModel } from "../../models/modelCatalog";

export interface ModelLogoProps {
  /** The canonical model — never a hand-invented key. */
  model: CanonicalModel;
  size?: "sm" | "md" | "icon";
}

/**
 * The model-brand logo for a canonical model.
 *
 * Every surface that holds a `CanonicalModel` renders its logo through this
 * wrapper so the brand always comes from the one authoritative resolution in
 * the catalog (`model.logoKey`), never from route/provider state re-derived
 * per component.
 */
export function ModelLogo({ model, size = "sm" }: ModelLogoProps) {
  return <ProviderLogo logoKey={model.logoKey} providerLabel={model.providerLabel} size={size} />;
}
