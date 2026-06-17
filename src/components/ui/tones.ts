export type Tone = "cyan" | "blue" | "gold" | "green" | "red" | "amber" | "muted";

export const toneVar: Record<Tone, string> = {
  cyan: "var(--accent-cyan)",
  blue: "var(--accent-blue)",
  gold: "var(--accent-gold)",
  green: "var(--status-green)",
  red: "var(--status-red)",
  amber: "var(--status-amber)",
  muted: "var(--text-muted)",
};

export const toneRgb: Record<Tone, string> = {
  cyan: "77, 184, 200",
  blue: "58, 123, 213",
  gold: "201, 168, 76",
  green: "61, 186, 110",
  red: "217, 85, 85",
  amber: "224, 130, 48",
  muted: "86, 120, 158",
};

export const toneAlpha = (tone: Tone, alpha: number) => `rgba(${toneRgb[tone]}, ${alpha})`;
