import { invoke } from "../diagnostics/transitionInstrumentation";

export const BOOT_COMMANDS = {
  getContext: "boot_get_context",
  runProbe: "boot_run_probe",
  preferencesGet: "preferences_get",
  preferencesSet: "preferences_set",
} as const;

export interface AppPreferences {
  agentName: string;
  userName: string;
  firstRun: boolean;
}

export interface PreferencePatch {
  agentName?: string;
  userName?: string;
  firstRun?: boolean;
}

export interface BootContext {
  content: string;
  path: string;
  bootPath: string;
  cavemanPath: string;
  dataRoot: string;
  exists: boolean;
  source: "first-run" | "caveman";
  firstRunBefore: boolean;
  firstRunAfter: boolean;
  agentName: string;
  userName: string;
  seededBoot: boolean;
  seededCaveman: boolean;
  repairedCavemanPaths: boolean;
  timestamp: string;
}

export interface BootProbeSummary {
  chunk: "T-20";
  dataRoot: string;
  bootInjectedFirstLaunchOnly: boolean;
  cavemanInjectedEverySession: boolean;
  agentNamingReadsPrefs: boolean;
  embeddingOnboardingStep: boolean;
  embeddingSkipOption: boolean;
  nomicDownloadOffered: boolean;
  bootPathUsesDataRoot: boolean;
  cavemanPathUsesDataRoot: boolean;
  sourceRootSeparatedFromTheCave: boolean;
  staleCavemanPathRepaired: boolean;
  noHardcodedAppDataPaths: boolean;
  browserDomConfirmed: boolean;
  firstRunBefore: boolean;
  firstRunAfter: boolean;
  secondSource: string;
  timestamp: string;
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

async function fetchJson<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await fetch(path, { cache: "no-store", ...init });
  if (!response.ok) throw new Error(`${path} returned HTTP ${response.status}`);
  return response.json() as Promise<T>;
}

export async function getPreferences(): Promise<AppPreferences> {
  if (hasTauriRuntime()) {
    return invoke<AppPreferences>(BOOT_COMMANDS.preferencesGet);
  }
  return fetchJson<AppPreferences>("/__codedweller/preferences");
}

export async function setPreferences(patch: PreferencePatch): Promise<AppPreferences> {
  if (hasTauriRuntime()) {
    return invoke<AppPreferences>(BOOT_COMMANDS.preferencesSet, { patch });
  }
  return fetchJson<AppPreferences>("/__codedweller/preferences", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(patch),
  });
}

export async function getBootContext(): Promise<BootContext> {
  if (hasTauriRuntime()) {
    return invoke<BootContext>(BOOT_COMMANDS.getContext);
  }
  return fetchJson<BootContext>("/__codedweller/boot-context");
}

export async function runBootProbe(): Promise<BootProbeSummary> {
  if (hasTauriRuntime()) {
    return invoke<BootProbeSummary>(BOOT_COMMANDS.runProbe);
  }
  return fetchJson<BootProbeSummary>("/__codedweller/boot-verification-state");
}
