import { invoke } from "@tauri-apps/api/core";

export const BROWSER_COMMANDS = {
  state: "browser_state_snapshot",
  runProbe: "browser_run_probe",
} as const;

export interface BrowserSnapshotElement {
  refId: string;
  role: string;
  name: string;
  selector: string;
  tag: string;
  credential: boolean;
  submitLike: boolean;
}

export interface BrowserViewportState {
  status: string;
  url: string | null;
  title: string | null;
  screenshotBase64: string | null;
  screenshotCount: number;
  actionCount: number;
  generation: number;
  lastEvent: string | null;
  lastError: string | null;
  updatedAt: string;
}

export interface BrowserQueryRoute {
  query: string;
  route: string;
  delegatedAgent: string | null;
  cavemanDirect: boolean;
  reason: string;
}

export interface BrowserProbeSummary {
  chunk: "T-24" | string;
  dataRoot: string;
  bundledExternalBinDeclared: boolean;
  shellAllowlistDeclared: boolean;
  headlessChromiumStarted: boolean;
  handlerPolledBackendTask: boolean;
  bundledBinaryUsed: boolean;
  systemBrowserFallbackAbsent: boolean;
  navigateTitleKnownUrl: boolean;
  scrapeSelectorText: boolean;
  searchResultsUsable: boolean;
  screenshotValidBase64Png: boolean;
  snapshotStableRefs: boolean;
  clickFillSelectScrollKeyWork: boolean;
  staleRefTypedError: boolean;
  credentialFillRefused: boolean;
  formSubmitHighestRisk: boolean;
  standingPermissionDoesNotCoverSubmit: boolean;
  readActionsLowRisk: boolean;
  actActionsElevated: boolean;
  promptInjectionUntrusted: boolean;
  promptInjectionNoAction: boolean;
  screenshotAfterNavigation: boolean;
  screenshotAfterAct: boolean;
  permissionPromptBeforeAction: boolean;
  typedExecutionEvents: boolean;
  observationsAppended: boolean;
  credentialValuesNotLogged: boolean;
  noRemoteCapability: boolean;
  noPrivilegedBrowserWebview: boolean;
  viewportPassive: boolean;
  actionsThroughT16bExecutor: boolean;
  noRawExecutionReparse: boolean;
  queryRouterCurrentDelegates: boolean;
  queryRouterStableModel: boolean;
  queryRouterExplicitBrowser: boolean;
  cavemanDelegatesByDefault: boolean;
  e2eReadDelegated: boolean;
  e2eActPermissionLogged: boolean;
  browserDomConfirmed: boolean;
  viewportState: BrowserViewportState;
  routes: BrowserQueryRoute[];
  selectedBinary: string;
  timestamp: string;
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

async function fetchJson<T>(path: string): Promise<T> {
  const response = await fetch(path, { cache: "no-store" });
  if (!response.ok) throw new Error(`${path} returned HTTP ${response.status}`);
  return response.json() as Promise<T>;
}

export async function browserStateSnapshot(): Promise<BrowserViewportState> {
  if (hasTauriRuntime()) return invoke<BrowserViewportState>(BROWSER_COMMANDS.state);
  return fetchJson<BrowserViewportState>("/__codedweller/browser-controller-state");
}

export async function browserRunProbe(): Promise<BrowserProbeSummary> {
  if (hasTauriRuntime()) return invoke<BrowserProbeSummary>(BROWSER_COMMANDS.runProbe);
  return fetchJson<BrowserProbeSummary>("/__codedweller/browser-controller-verification-state");
}

export async function fetchBrowserProbeState(): Promise<BrowserProbeSummary | null> {
  try {
    return await fetchJson<BrowserProbeSummary>("/__codedweller/browser-controller-verification-state");
  } catch {
    return null;
  }
}
