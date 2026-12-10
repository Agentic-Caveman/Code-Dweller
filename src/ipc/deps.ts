import { invoke } from "../diagnostics/transitionInstrumentation";

/**
 * Frontend bindings for the unified opt-in dependency install manager
 * (`src-tauri/src/deps_install.rs`). Covers the self-hosted manifest components
 * (llama-runtime) plus shared installed-state / attribution
 * for registry-installed components (messaging-bridge, omnivoice, voice models).
 */

export const DEPS_COMMANDS = {
  state: "dependency_state",
  checkUpdate: "check_dependency_update",
  install: "install_dependency",
  runtimeTerms: "runtime_download_terms",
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
  /** direct: installDependency; reviewed: a validated, single-use install plan. */
  installMode?: "direct" | "reviewed";
  removable?: boolean;
}

// React StrictMode deliberately remounts effects in dev, and MCC sections can
// also unmount/remount quickly while the user switches between Integration
// categories. Dependency state may perform a full component integrity walk, so
// share one in-flight request per component instead of launching duplicate disk
// scans for the same id. The entry disappears as soon as the request settles;
// later explicit refreshes still revalidate the component normally.
const dependencyStateInFlight = new Map<string, Promise<DependencyState>>();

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

/**
 * Whether an installed component is still the published one.
 *
 * `status` carries the whole answer, and "could not tell" is deliberately NOT
 * folded into "no update": every failed check would otherwise read as up to
 * date, which is how a component silently stops updating forever.
 *
 * - `current` — installed identity matches the published manifest
 * - `update-available` — content identity differs, and there is no evidence
 *   that the installed source release is newer than the published one
 * - `local-newer` — an explicitly identified local source release is newer
 *   than the published release; the older artifact is not an upgrade
 * - `lane-changed` — this machine now resolves to a different backend lane than
 *   it installed for; needs a reinstall, but the versions are from different
 *   artifacts and comparing them would say nothing
 * - `not-installed` — nothing to compare
 * - `unknown` — offline, DNS failure, unpublished lane. `detail` says which.
 */
export type DependencyUpdateStatus =
  | "not-installed"
  | "current"
  | "update-available"
  | "local-newer"
  | "lane-changed"
  | "unknown";

export interface DependencyUpdate {
  id: string;
  status: DependencyUpdateStatus;
  installedVersion: string | null;
  availableVersion: string | null;
  installedLane: string | null;
  resolvedLane: string | null;
  detail: string | null;
}

/** Network call — do not put this on a render path. */
export async function checkDependencyUpdate(id: string): Promise<DependencyUpdate> {
  return invoke<DependencyUpdate>(DEPS_COMMANDS.checkUpdate, { id });
}

export async function dependencyState(id: string): Promise<DependencyState> {
  if (hasTauriRuntime()) {
    const existing = dependencyStateInFlight.get(id);
    if (existing) return existing;

    const request = invoke<DependencyState>(DEPS_COMMANDS.state, { id });
    const shared = request.finally(() => {
      if (dependencyStateInFlight.get(id) === shared) dependencyStateInFlight.delete(id);
    });
    dependencyStateInFlight.set(id, shared);
    return shared;
  }
  return { id, installed: true, version: "dev", path: "" };
}

/** Start a manifest-backed install (llama-runtime). Progress
 * arrives on the `deps-install:progress` event. */
export interface RuntimeDownloadTerms {
  schema: number;
  agreementVersion: string;
  lane: string;
  version: string;
  manifestSha256: string;
  acceptanceSha256: string;
  agreement: string;
  noticeLinks: { name: string; url: string; sha256: string }[];
}

export async function runtimeDownloadTerms(): Promise<RuntimeDownloadTerms> {
  if (!hasTauriRuntime()) throw new Error("Runtime terms require the native application");
  return invoke<RuntimeDownloadTerms>(DEPS_COMMANDS.runtimeTerms);
}

export async function installDependency(id: string, runtimeVendorTermsAcceptedSha256?: string): Promise<void> {
  if (hasTauriRuntime()) return invoke<void>(DEPS_COMMANDS.install, {
    id,
    ...(runtimeVendorTermsAcceptedSha256 === undefined ? {} : { runtimeVendorTermsAcceptedSha256 }),
  });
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
