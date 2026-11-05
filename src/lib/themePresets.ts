/**
 * The one field of a Shiki theme this module reads.
 *
 * Structural rather than imported: the real type lives in @shikijs/types, a
 * further transitive package, and taking a dependency on it to name a single
 * optional record would be a worse trade than describing it here.
 */
interface ShikiThemeColors {
  colors?: Record<string, string | undefined>;
}

/**
 * Colour themes derived from the Shiki themes already on disk.
 *
 * Shiki ships 66 VS Code themes and the app already depends on it for syntax
 * highlighting, so the palettes were sitting in node_modules the whole time.
 * Each theme carries the full editor colour set — ayu-dark alone exposes 335
 * entries — which is far more than token colours: backgrounds, borders,
 * line-number greys and diagnostic colours are all in there, and those are the
 * things an app shell is actually made of.
 *
 * So a theme here is a mapping, not a hand-authored palette. Adding one is
 * adding its name to THEME_PRESETS.
 */

/**
 * The offered palettes. All dark: light mode is not shipped yet.
 *
 * Each entry carries its own loader, spelled as a literal `import()`, because a
 * template-literal specifier is not statically analyzable: the bundler cannot
 * tell which modules to include, so it resolves under a Node test runner and
 * throws "Failed to resolve module specifier" in the browser. Green tests, dead
 * feature. Keeping the loader beside the id also means a preset cannot be added
 * without one.
 */
export const THEME_PRESETS = [
  { id: "codedweller", label: "Code Dweller", load: null },
  { id: "ayu-dark", label: "Ayu Dark", load: () => import("@shikijs/themes/ayu-dark") },
  { id: "everforest-dark", label: "Everforest", load: () => import("@shikijs/themes/everforest-dark") },
  { id: "github-dark", label: "GitHub", load: () => import("@shikijs/themes/github-dark-default") },
  { id: "gruvbox-dark", label: "Gruvbox", load: () => import("@shikijs/themes/gruvbox-dark-hard") },
  { id: "monokai", label: "Monokai", load: () => import("@shikijs/themes/monokai") },
  { id: "night-owl", label: "Night Owl", load: () => import("@shikijs/themes/night-owl") },
  { id: "nord", label: "Nord", load: () => import("@shikijs/themes/nord") },
  { id: "tokyo-night", label: "Tokyo Night", load: () => import("@shikijs/themes/tokyo-night") },
  { id: "vitesse-dark", label: "Vitesse", load: () => import("@shikijs/themes/vitesse-dark") },
] as const;

export type ThemePresetId = (typeof THEME_PRESETS)[number]["id"];

export const DEFAULT_THEME_PRESET: ThemePresetId = "codedweller";

export function isThemePresetId(value: string): value is ThemePresetId {
  return THEME_PRESETS.some((preset) => preset.id === value);
}

/** The tokens a preset drives. Everything else in :root is left alone. */
export interface ThemeTokens {
  "--bg-base": string;
  "--bg-elevated": string;
  "--bg-surface": string;
  "--bg-hover": string;
  "--border": string;
  "--text-primary": string;
  "--text-secondary": string;
  "--text-muted": string;
  "--status-red": string;
  "--status-amber": string;
}

export const THEME_TOKEN_NAMES = [
  "--bg-base",
  "--bg-elevated",
  "--bg-surface",
  "--bg-hover",
  "--border",
  "--text-primary",
  "--text-secondary",
  "--text-muted",
  "--status-red",
  "--status-amber",
] as const satisfies ReadonlyArray<keyof ThemeTokens>;

type Colors = Record<string, string | undefined>;

/** First key that carries a value. Themes vary in which ones they define. */
function pick(colors: Colors, ...keys: string[]): string | undefined {
  for (const key of keys) {
    const value = colors[key];
    if (typeof value === "string" && value.length > 0) return value;
  }
  return undefined;
}

/** Contrast the faintest tier is not allowed to fall below. */
export const MIN_MUTED_CONTRAST = 4.5;

function channels(hex: string): [number, number, number] | null {
  const raw = hex.replace("#", "");
  const full = raw.length === 3 ? raw.replace(/./g, (c) => c + c) : raw;
  if (full.length < 6) return null;
  const value = Number.parseInt(full.slice(0, 6), 16);
  if (Number.isNaN(value)) return null;
  return [(value >> 16) & 255, (value >> 8) & 255, value & 255];
}

/** Alpha as 0-1, or 1 when the hex carries none. */
function alphaOf(hex: string): number {
  const raw = hex.replace("#", "");
  if (raw.length !== 8) return 1;
  const value = Number.parseInt(raw.slice(6, 8), 16);
  return Number.isNaN(value) ? 1 : value / 255;
}

function relativeLuminance([r, g, b]: [number, number, number]): number {
  const channel = (v: number) => {
    const s = v / 255;
    return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
  };
  return 0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b);
}

function contrast(a: [number, number, number], b: [number, number, number]): number {
  const [hi, lo] = [relativeLuminance(a), relativeLuminance(b)].sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
}

/**
 * Lift a colour away from its background until it clears `MIN_MUTED_CONTRAST`.
 *
 * Editor themes push their faintest grey well past what is comfortable outside
 * an editor — ayu-dark's is 3.07:1, and it carries timestamps, counts and the
 * quiet labels under things in 462 places. Faithfulness to the theme is not
 * worth that, so the tier is floored rather than copied.
 *
 * Any alpha is composited over the background first: a translucent grey renders
 * dimmer than its own hex suggests, so measuring the raw value would understate
 * exactly the case this exists to catch.
 */
export function floorContrast(color: string, background: string, minimum = MIN_MUTED_CONTRAST): string {
  const bg = channels(background);
  const raw = channels(color);
  if (!bg || !raw) return color;

  const alpha = alphaOf(color);
  const flat: [number, number, number] = [
    raw[0] * alpha + bg[0] * (1 - alpha),
    raw[1] * alpha + bg[1] * (1 - alpha),
    raw[2] * alpha + bg[2] * (1 - alpha),
  ];
  // Measured on the rounded hex, never the raw float. Channels round to 8 bits
  // on the way out, and that rounding can drop the result back under the line —
  // everforest-dark landed at 4.4893 against a 4.5 target that way. Verify what
  // is actually returned.
  const settled = (value: [number, number, number]) => {
    const hex = toHex(value);
    const back = channels(hex);
    return { hex, ok: back ? contrast(back, bg) >= minimum : false };
  };

  const asIs = settled(flat);
  if (asIs.ok) return asIs.hex;

  // Move away from the background, so this works for a light theme too rather
  // than assuming everything is dark and lightening blindly.
  const target: [number, number, number] =
    relativeLuminance(bg) > 0.5 ? [0, 0, 0] : [255, 255, 255];
  let best = asIs.hex;
  for (let step = 1; step <= 255; step += 1) {
    const amount = step / 255;
    const candidate = settled([
      flat[0] + (target[0] - flat[0]) * amount,
      flat[1] + (target[1] - flat[1]) * amount,
      flat[2] + (target[2] - flat[2]) * amount,
    ]);
    best = candidate.hex;
    if (candidate.ok) break;
  }
  return best;
}

function toHex([r, g, b]: [number, number, number]): string {
  return `#${[r, g, b].map((v) => Math.max(0, Math.min(255, Math.round(v))).toString(16).padStart(2, "0")).join("")}`;
}

/**
 * Blend two colours. Used for the tones an editor theme has no opinion about:
 * an editor needs one foreground, an interface needs a ramp of three, and the
 * middle of that ramp has to be interpolated rather than invented.
 */
function mix(from: string, to: string, amount: number): string | undefined {
  const a = channels(from);
  const b = channels(to);
  if (!a || !b) return undefined;
  return toHex([
    a[0] + (b[0] - a[0]) * amount,
    a[1] + (b[1] - a[1]) * amount,
    a[2] + (b[2] - a[2]) * amount,
  ]);
}

/** How much dimmer than the primary text the faintest tier has to be. */
const MIN_MUTED_STEP = 1.3;

/**
 * Choose the faintest text tier.
 *
 * No single colour key survives contact with real themes. `descriptionForeground`
 * is genuinely dim in ayu-dark (#5a6378) but is the foreground at 90% alpha in
 * nord (#d8dee9e6); night-owl omits it entirely and its
 * `editorLineNumber.activeForeground` (#C5E4FD) is *brighter* than its
 * foreground, which produced an inverted ramp where the faintest tier was the
 * most prominent thing on screen.
 *
 * So candidates are measured rather than ranked: composite any alpha, keep the
 * ones actually dimmer than the primary text by a real step, and take the
 * dimmest. When a theme offers nothing that qualifies, the tier is derived by
 * dimming the foreground toward the background instead — an invented tone that
 * reads correctly beats a borrowed one that doesn't.
 */
function deriveMuted(colors: Colors, background: string, foreground: string): string | undefined {
  const bg = channels(background);
  const fg = channels(foreground);
  if (!bg || !fg) return undefined;

  const flatten = (color: string): [number, number, number] | null => {
    const raw = channels(color);
    if (!raw) return null;
    const alpha = alphaOf(color);
    return [
      raw[0] * alpha + bg[0] * (1 - alpha),
      raw[1] * alpha + bg[1] * (1 - alpha),
      raw[2] * alpha + bg[2] * (1 - alpha),
    ];
  };

  const fgContrast = contrast(fg, bg);
  const candidates = [
    colors["editorLineNumber.foreground"],
    colors["descriptionForeground"],
    colors["editorWhitespace.foreground"],
    colors["editorLineNumber.activeForeground"],
  ]
    .filter((value): value is string => typeof value === "string" && value.length > 0)
    .map(flatten)
    .filter((value): value is [number, number, number] => value !== null)
    .filter((value) => fgContrast / contrast(value, bg) >= MIN_MUTED_STEP)
    .sort((a, b) => contrast(a, bg) - contrast(b, bg));

  if (candidates[0]) return floorContrast(toHex(candidates[0]), background);

  // Nothing usable in the theme: walk the foreground toward the background
  // until it is a step down, then let the floor pull it back if it overshoots.
  for (let step = 1; step <= 100; step += 1) {
    const amount = step / 100;
    const candidate: [number, number, number] = [
      fg[0] + (bg[0] - fg[0]) * amount,
      fg[1] + (bg[1] - fg[1]) * amount,
      fg[2] + (bg[2] - fg[2]) * amount,
    ];
    if (fgContrast / contrast(candidate, bg) >= MIN_MUTED_STEP) {
      return floorContrast(toHex(candidate), background);
    }
  }
  return undefined;
}

/**
 * Map an editor theme onto the app's tokens.
 *
 * Every lookup is a fallback chain because coverage is uneven — ayu-dark has no
 * `gitDecoration.addedResourceForeground`, others have no `descriptionForeground`
 * — and a theme that half-applies looks broken in a way a theme that declines to
 * apply does not. Anything with no source at all keeps the app's own value,
 * which is why the return type is partial.
 */
export function deriveThemeTokens(theme: ShikiThemeColors): Partial<ThemeTokens> {
  const colors = (theme.colors ?? {}) as Colors;
  const tokens: Partial<ThemeTokens> = {};

  const base = pick(colors, "editor.background", "editorGroupHeader.tabsBackground");
  const foreground = pick(colors, "editor.foreground", "foreground");

  if (base) tokens["--bg-base"] = base;

  const elevated = pick(colors, "editorWidget.background", "sideBar.background", "panel.background");
  if (elevated) tokens["--bg-elevated"] = elevated;

  const surface = pick(
    colors,
    "sideBarSectionHeader.background",
    "editorWidget.background",
    "input.background",
  );
  if (surface) tokens["--bg-surface"] = surface;

  // Hover often carries alpha (ayu-dark: #47526640). That is correct as-is —
  // it is meant to sit over whatever is beneath it — so it passes through.
  const hover = pick(colors, "list.hoverBackground", "list.activeSelectionBackground");
  if (hover) tokens["--bg-hover"] = hover;

  const border = pick(colors, "panel.border", "editorGroup.border", "contrastBorder");
  if (border) tokens["--border"] = border;

  if (foreground) tokens["--text-primary"] = foreground;

  // Floored before secondary is derived, so the interpolation starts from a
  // readable end and the whole lower ramp rises with it rather than leaving
  // secondary hanging above a muted that just moved.
  const muted = base && foreground ? deriveMuted(colors, base, foreground) : undefined;
  if (muted) tokens["--text-muted"] = muted;

  // Secondary sits between the two ends rather than coming from the theme.
  // Without it the ramp collapses to two steps, and two tones that close stop
  // reading as a hierarchy at all.
  if (foreground && muted) {
    const secondary = mix(foreground, muted, 0.55);
    if (secondary) tokens["--text-secondary"] = secondary;
  }

  const red = pick(colors, "editorError.foreground", "errorForeground", "gitDecoration.deletedResourceForeground");
  if (red) tokens["--status-red"] = red;

  const amber = pick(colors, "editorWarning.foreground", "editorGutter.modifiedBackground");
  if (amber) tokens["--status-amber"] = amber;

  return tokens;
}

/** Lazily fetch one Shiki theme. Loading all 66 to use one would be absurd. */
export async function loadThemePreset(id: ThemePresetId): Promise<Partial<ThemeTokens> | null> {
  const preset = THEME_PRESETS.find((entry) => entry.id === id);
  if (!preset?.load) return null;
  const module = (await preset.load()) as { default?: ShikiThemeColors } & ShikiThemeColors;
  return deriveThemeTokens(module.default ?? module);
}
