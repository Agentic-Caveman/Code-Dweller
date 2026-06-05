import { invoke } from "../diagnostics/transitionInstrumentation";

export const BROWSER_COMMANDS = {
  state: "browser_state_snapshot",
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
