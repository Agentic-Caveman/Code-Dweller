export type Tone = "accent" | "orange" | "blue" | "gold" | "purple" | "green" | "red" | "amber" | "muted";

export const toneVar: Record<Tone, string> = {
  accent: "var(--mode-accent)",
  orange: "var(--accent-orange)",
  blue: "var(--accent-blue)",
  gold: "var(--accent-gold)",
  purple: "var(--accent-purple)",
  green: "var(--status-green)",
  red: "var(--status-red)",
  amber: "var(--status-amber)",
  muted: "var(--text-muted)",
};

export const toneRgb: Record<Tone, string> = {
  accent: "var(--mode-accent-rgb)",
  orange: "232, 134, 60",
  blue: "79, 157, 217",
  gold: "201, 168, 76",
  purple: "155, 107, 207",
  green: "61, 186, 110",
  red: "217, 85, 85",
  amber: "217, 165, 58",
  muted: "133, 122, 102",
};

export const toneAlpha = (tone: Tone, alpha: number) => `rgba(${toneRgb[tone]}, ${alpha})`;
