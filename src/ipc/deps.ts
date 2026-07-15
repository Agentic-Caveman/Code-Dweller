import { invoke } from "../diagnostics/transitionInstrumentation";

/**
 * Frontend bindings for the unified opt-in dependency install manager
 * (`src-tauri/src/deps_install.rs`). Covers the self-hosted manifest components
 * (llama-runtime, chrome-headless) plus shared installed-state / attribution
 * for registry-installed components (messaging-bridge, omnivoice, voice models).
 */

export const DEPS_COMMANDS = {
  state: "dependency_state",
  install: "install_dependency",
  uninstall: "uninstall_dependency",
  attributions: "dependency_attributions",
} as const;

/** Progress frames for every dependency install (manifest- or registry-backed). */
export const DEPS_INSTALL_PROGRESS_EVENT = "deps-install:progress";

export type DepInstallPhase =
  | "resolving"
  | "downloading"
  | "verifying"
  | "unpacking"
  | "ready"
  | "failed";

export interface DepInstallProgress {
  component: string;
  phase: DepInstallPhase;
  downloadedBytes: number;
  totalBytes: number | null;
  file: string | null;
  message: string | null;
}

export interface DependencyState {
  id: string;
  installed: boolean;
  version: string | null;
  path: string;
}

export interface DepAttribution {
  component: string;
  name: string;
  author: string;
  repoUrl: string;
  sponsorUrl: string | null;
  /** "registry" (author gets the traffic) | "self-hosted" (our patched build). */
  sourceKind: "registry" | "self-hosted";
  license: string;
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

export async function dependencyState(id: string): Promise<DependencyState> {
  if (hasTauriRuntime()) return invoke<DependencyState>(DEPS_COMMANDS.state, { id });
  return { id, installed: true, version: "dev", path: "" };
}

/** Start a manifest-backed install (llama-runtime / chrome-headless). Progress
 * arrives on the `deps-install:progress` event. */
export async function installDependency(id: string): Promise<void> {
  if (hasTauriRuntime()) return invoke<void>(DEPS_COMMANDS.install, { id });
}

export async function uninstallDependency(id: string): Promise<void> {
  if (hasTauriRuntime()) return invoke<void>(DEPS_COMMANDS.uninstall, { id });
}

export async function dependencyAttributions(): Promise<DepAttribution[]> {
  if (hasTauriRuntime()) return invoke<DepAttribution[]>(DEPS_COMMANDS.attributions);
  return [];
}

/** Group attributions by their component id for per-card rendering. */
export function attributionsByComponent(list: DepAttribution[]): Map<string, DepAttribution[]> {
  const map = new Map<string, DepAttribution[]>();
  for (const entry of list) {
    const bucket = map.get(entry.component) ?? [];
    bucket.push(entry);
    map.set(entry.component, bucket);
  }
  return map;
}
