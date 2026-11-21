import { invoke } from "../diagnostics/transitionInstrumentation";

export interface ProjectLspPreference {
  root: string;
  enabled: boolean;
  idleMinutes: number;
}

export type LspActivationMode = "alwaysOn" | "perProject";

export interface LspGlobalSettings {
  installed: boolean;
  mode: LspActivationMode | null;
}

/** Operator setup only; no agent permission broker or download is invoked. */
export function getLspGlobalSettings(): Promise<LspGlobalSettings> {
  return invoke<LspGlobalSettings>("project_lsp_global_get", {});
}

export function setLspGlobalSettings(installed: boolean, mode: LspActivationMode | null): Promise<LspGlobalSettings> {
  return invoke<LspGlobalSettings>("project_lsp_global_set", { installed, mode });
}

export interface ProjectLspSetupStatus {
  state: "off" | "setupRequired" | "ready" | "blocked" | "error";
  languages: LanguageKey[];
  detail: string | null;
}

export async function getProjectLspSetupStatus(root: string): Promise<ProjectLspSetupStatus> {
  return invoke<ProjectLspSetupStatus>("project_lsp_setup_status", { root });
}

export async function getProjectLsp(root: string): Promise<ProjectLspPreference> {
  return invoke<ProjectLspPreference>("project_lsp_get", { root });
}

// ---------------------------------------------------------------------------
// Operator component lifecycle
//
// These are operator IPC commands, not model tools. Manual maintenance uses
// reviewed plans; ordinary project enablement handles its own authorized setup.
// ---------------------------------------------------------------------------

export type LanguageKey = "rust" | "python" | "typescript" | "go";
export type ComponentAction = "install" | "repair" | "uninstall";

export const PROJECT_LSP_LANGUAGES: ReadonlyArray<{
  id: LanguageKey;
  label: string;
  server: string;
}> = [
  { id: "rust", label: "Rust", server: "rust-analyzer" },
  { id: "python", label: "Python", server: "pyright" },
  { id: "typescript", label: "TypeScript/JavaScript", server: "typescript-language-server" },
  { id: "go", label: "Go", server: "gopls" },
];

/**
 * Mirrors the vendor's four-language source mode. Custom names a verified
 * catalog identity for the same upstream LSP, never an executable path.
 */
export type LanguageSourceMode =
  | { mode: "auto" }
  | { mode: "managed" }
  | {
    mode: "custom";
    version: string;
    catalog_path: string;
    /** Rust's `catalog_sha256` field is serialized as `catalogSha256`. */
    catalogSha256: string;
  }
  | { mode: "explicit"; executable: string; expectedSha256: string };

export interface LanguageSourceModeView {
  language: LanguageKey;
  mode: LanguageSourceMode;
}

export function defaultLanguageSourceModes(): LanguageSourceModeView[] {
  return PROJECT_LSP_LANGUAGES.map(({ id }) => ({ language: id, mode: { mode: "auto" } }));
}

/**
 * App IPC contract: the Tauri adapter validates the selected source against
 * the vendored Flint LSP catalog before saving it.
 *
 * project_lsp_source_modes({}) -> { language, mode }[]
 * project_lsp_source_mode_set({ language, mode }) -> { language, mode }
 * Custom mode is { mode: "custom", version, catalog_path, catalogSha256 }.
 * A verified operator-selected Rust/Go executable is { mode: "explicit", executable, expectedSha256 }.
 */
export async function getLanguageSourceModes(): Promise<LanguageSourceModeView[]> {
  return invoke<LanguageSourceModeView[]>("project_lsp_source_modes", {});
}

/** Opens the native picker, then returns only an executable identity verified by Flint. */
export async function pickExplicitLanguageSource(
  language: LanguageKey,
): Promise<Extract<LanguageSourceMode, { mode: "explicit" }> | null> {
  return invoke<Extract<LanguageSourceMode, { mode: "explicit" }> | null>(
    "project_lsp_source_mode_pick_explicit",
    { language },
  );
}

export async function setLanguageSourceMode(
  language: LanguageKey,
  mode: LanguageSourceMode,
): Promise<LanguageSourceModeView> {
  return invoke<LanguageSourceModeView>("project_lsp_source_mode_set", { language, mode });
}

export interface ProjectLanguages {
  project: { canonicalRoot: string };
  candidates: Array<{ language: LanguageKey; strongMarkers: string[]; extensionCounts: Record<string, number> }>;
  complete: boolean;
  coverageReasons: string[];
  tooling: Array<{ language: LanguageKey; source: "system" | "managed" | "custom" | "setup_when_needed" | "unavailable"; detail: string | null }>;
}

/** Scan the selected session workspace without launching a server or downloading tools. */
export async function detectProjectLanguages(sessionId: string): Promise<ProjectLanguages> {
  return invoke<ProjectLanguages>("project_lsp_detect", { sessionId });
}

export interface ComponentState {
  componentId: string;
  version: string | null;
  target: string | null;
  installed: boolean;
  verified: boolean;
  installedBytes: number | null;
  manifestSha256: string | null;
  /** "https", "offline-bundle", or "in-memory". */
  source: string | null;
  sourceUrl: string | null;
  detail: string | null;
}

export interface LanguageStatus {
  language: LanguageKey;
  components: ComponentState[];
}

export interface ComponentStatus {
  stateRoot: string;
  /** Digest of the catalog both resolution and installation use. */
  catalogSha256: string | null;
  catalogSource: string | null;
  target: string | null;
  /** The pinned release origin manifests are fetched from. */
  releaseOrigin: string;
  languages: LanguageStatus[];
  detail: string | null;
}

export interface PlannedComponent {
  componentId: string;
  version: string;
  target: string;
  source: string;
  sourceUrl: string | null;
  manifestSha256: string;
  installed: boolean;
  verified: boolean;
  installedBytes: number | null;
  /** Null for release delivery: the artifact size lives in the manifest. */
  downloadBytes: number | null;
  /** What the byte figures actually measure. */
  sizeBasis: string;
}

export interface ComponentPlan {
  token: string;
  action: ComponentAction;
  language: LanguageKey | null;
  componentId: string | null;
  target: string;
  catalogSha256: string;
  /** "release-https". */
  delivery: string;
  /** Every origin the download policy allows, including the manifest origin. */
  allowedOrigins: string[];
  expiresInSeconds: number;
  components: PlannedComponent[];
  warnings: string[];
}

export interface ComponentApplyResult {
  action: ComponentAction;
  components: string[];
  status: ComponentStatus;
}

/** Read-only. Never installs, repairs, or removes anything. */
export async function getComponentStatus(): Promise<ComponentStatus> {
  return invoke<ComponentStatus>("project_lsp_components_status", {});
}

/**
 * Review step. Returns sizes, sources, and a single-use token; performs no
 * filesystem or network effect.
 */
export async function planComponentAction(
  action: ComponentAction,
  options: { language?: LanguageKey; componentId?: string } = {},
): Promise<ComponentPlan> {
  return invoke<ComponentPlan>("project_lsp_components_plan", {
    action,
    language: options.language ?? null,
    componentId: options.componentId ?? null,
  });
}

/** Confirmation step. Performs exactly the reviewed action, once. */
export async function applyComponentPlan(token: string): Promise<ComponentApplyResult> {
  return invoke<ComponentApplyResult>("project_lsp_components_apply", { token });
}

/** Human-readable byte size for operator review. */
export function formatBytes(bytes: number | null): string {
  if (bytes === null || !Number.isFinite(bytes) || bytes < 0) return "unknown size";
  if (bytes < 1024) return `${bytes} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let value = bytes / 1024;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${value.toFixed(value >= 10 ? 0 : 1)} ${units[unit]}`;
}

/** Where a component's bytes would come from, for the confirmation text. */
export function describeSource(component: { source: string | null; sourceUrl: string | null }): string {
  if (component.source === "https") return component.sourceUrl ?? "HTTPS (catalog origin)";
  if (component.source === "offline-bundle") return "verified offline bundle";
  if (component.source === "in-memory") return "in-memory fixture (not installable)";
  return "unknown source";
}
