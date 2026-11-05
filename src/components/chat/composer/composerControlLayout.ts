export type ComposerControlLayoutMode = "full" | "compact" | "tight";

export function modeForWidth(width: number): ComposerControlLayoutMode {
  if (width >= 620) return "full";
  if (width >= 460) return "compact";
  return "tight";
}
