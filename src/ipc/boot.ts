import { invoke } from "../diagnostics/transitionInstrumentation";

export const BOOT_COMMANDS = {
  getContext: "boot_get_context",
  preferencesGet: "preferences_get",
  preferencesSet: "preferences_set",
} as const;

export type ChatGptSubscriptionReasoningEffort =
  | "none"
  | "minimal"
  | "low"
  | "medium"
  | "high"
  | "xhigh";

export interface AppPreferences {
  agentName: string;
  userName: string;
  firstRun: boolean;
  agentViewportOpenByDefault: boolean;
  autoCompactAt75: boolean;
  chatgptSubscriptionReasoningEffort: ChatGptSubscriptionReasoningEffort;
}

export interface PreferencePatch {
  agentName?: string;
  userName?: string;
  firstRun?: boolean;
  agentViewportOpenByDefault?: boolean;
  autoCompactAt75?: boolean;
  chatgptSubscriptionReasoningEffort?: ChatGptSubscriptionReasoningEffort;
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
  seededAgenticCaveman: boolean;
  seededCodeDweller: boolean;
  repairedCavemanPaths: boolean;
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

export async function getBootContext(mode?: "agentic" | "caveman" | "code"): Promise<BootContext> {
  if (hasTauriRuntime()) {
    return invoke<BootContext>(BOOT_COMMANDS.getContext, { mode });
  }
  const query = mode ? `?mode=${encodeURIComponent(mode)}` : "";
  return fetchJson<BootContext>(`/__codedweller/boot-context${query}`);
}
