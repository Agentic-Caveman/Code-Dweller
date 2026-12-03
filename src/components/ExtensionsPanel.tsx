import { useEffect, useMemo, useState, useSyncExternalStore, type ReactNode } from "react";
import { Check, Copy, PackagePlus, Plug, RefreshCw, ShieldAlert, ShieldCheck, Trash2, X } from "lucide-react";
import { invoke } from "../diagnostics/transitionInstrumentation";
import { describeError } from "../lib/describeError";
import { copyableWorkspacePath } from "../lib/workspacePathIdentity";
import { pluginAiSetupPrompt, type PluginSourceKind } from "../lib/pluginAiSetupPrompt";
import type { ExtensionRegistrySnapshot } from "../ipc/extensions";
import { useOptionalChatHistoryStore } from "../stores/chatHistoryContext";
import { uiModelActionSessionId } from "../stores/chatHistoryStore";
import { useExtensionsStore } from "../stores/extensionsStore";

type PluginManifestView = {
  id: string;
  version: string;
  description?: string;
  skills?: string | null;
  commands?: string | null;
  hooks?: string | null;
  mcpServers?: string | null;
  agents?: string | null;
  alwaysOn?: { skill: string; defaultEnabled: boolean; scope: string } | null;
};

type PluginRecordView = {
  manifest: PluginManifestView;
  sourceUri: string;
  sourceRevision: string | null;
  integrated: boolean;
  digest: string;
  enabled: boolean;
  diagnostics: string[];
};

type ExtensionInspection = {
  sourceUri: string;
  sourceRevision: string | null;
  manifest: PluginManifestView;
  digest: string;
  skills: string[];
  commands: string[];
  hooks: HookDeclaration[];
  executableHooks: number;
  mcpServers: McpServerInspection[];
  agents: string[];
  diagnostics: string[];
  errors: string[];
  requiresAuthorization: boolean;
};

type HookDeclaration = {
  id: string;
  event: string;
  matcher?: string | null;
  type: "inject" | "notify" | "process";
  content?: string;
  command?: string[];
  timeoutMs?: number;
  envAllowlist?: string[];
};

type HookReview = { hook: HookDeclaration; digest: string; approved: boolean };

type McpServerInspection = {
  id: string;
  name: string;
  transport: string;
  command: string;
  args: string[];
  url: string;
  environmentVariables: string[];
  enabledByDefault: boolean;
};

type ExtensionsManagerSnapshot = ExtensionRegistrySnapshot & {
  alwaysOn: Record<string, boolean>;
};

type ExtensionVerification = {
  id: string;
  verified: boolean;
  expectedDigest: string;
  actualDigest: string | null;
  sourceRevision: string | null;
  diagnostics: string[];
};

type InspectionPurpose = { kind: "install" } | { kind: "update" | "enable"; pluginId: string };

type Inspection = {
  source: string;
  purpose: InspectionPurpose;
  integrated: boolean;
  result: ExtensionInspection;
};

function pluginRecord(value: unknown): PluginRecordView | null {
  if (!value || typeof value !== "object") return null;
  const record = value as Record<string, unknown>;
  const manifest = record.manifest;
  if (!manifest || typeof manifest !== "object") return null;
  const packageManifest = manifest as Record<string, unknown>;
  if (
    typeof packageManifest.id !== "string" ||
    typeof packageManifest.version !== "string" ||
    typeof record.sourceUri !== "string" ||
    typeof record.digest !== "string" ||
    typeof record.enabled !== "boolean"
  ) return null;
  return {
    manifest: packageManifest as unknown as PluginManifestView,
    sourceUri: record.sourceUri,
    sourceRevision: typeof record.sourceRevision === "string" ? record.sourceRevision : null,
    digest: record.digest,
    integrated: record.integrated === true,
    enabled: record.enabled,
    diagnostics: Array.isArray(record.diagnostics) ? record.diagnostics.filter((entry): entry is string => typeof entry === "string") : [],
  };
}

function currentPlugin(snapshot: ExtensionRegistrySnapshot, id: string): PluginRecordView | null {
  return pluginRecord(snapshot.plugins[id]);
}

function applySnapshot(snapshot: ExtensionsManagerSnapshot) {
  const current = useExtensionsStore.getState().snapshot;
  if (!current || snapshot.registryRevision >= current.registryRevision) {
    useExtensionsStore.setState({ snapshot, loading: false, error: null });
  }
}

function useSurfaceSessionId(): string | null {
  const store = useOptionalChatHistoryStore();
  const subscribe = useMemo(() => store ? (listener: () => void) => store.subscribe(listener) : () => () => undefined, [store]);
  const getSnapshot = useMemo(() => store ? () => uiModelActionSessionId(store.getState()) : () => null, [store]);
  return useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
}

// shortcut: redacts common credential formats, upgrade to backend redaction if extension metadata uses custom encodings.
function redactSensitiveText(value: string): string {
  return value
    .replace(/\b(Bearer\s+)[A-Za-z0-9._~+/-]+/gi, "$1[redacted]")
    .replace(/\b((?:--)?(?:api[_-]?key|token|secret|password|passwd|credential|authorization|auth)\b\s*[:=]\s*)(?:"[^"]*"|'[^']*'|[^\s,;&]+)/gi, "$1[redacted]")
    .replace(/(https?:\/\/)[^/@\s]+@/gi, "$1[redacted]@")
    .replace(/([?&][^=&#]*(?:token|secret|password|api[_-]?key|auth|credential)[^=&#]*=)[^&#\s]*/gi, "$1[redacted]")
    .replace(/\b(?:sk-[A-Za-z0-9_-]{12,}|gh[pousr]_[A-Za-z0-9_]{12,}|xox[baprs]-[A-Za-z0-9-]{10,}|AKIA[0-9A-Z]{16})\b/gi, "[redacted]");
}

function displayArgv(argv: string[]): string {
  return argv.map((part, index) => {
    if (index > 0 && /(?:token|secret|password|passwd|api[_-]?key|credential|authorization|auth)/i.test(argv[index - 1])) return "[redacted]";
    return redactSensitiveText(copyableWorkspacePath(part));
  }).join(" ");
}

function ActionButton({
  children,
  onClick,
  disabled = false,
  tone = "muted",
  ...props
}: {
  children: ReactNode;
  onClick: () => void;
  disabled?: boolean;
  tone?: "muted" | "accent" | "danger";
  "aria-label"?: string;
}) {
  const toneClass = tone === "danger"
    ? "border-[var(--status-red)]/40 text-[var(--status-red)] hover:bg-[var(--status-red)]/10"
    : tone === "accent"
      ? "border-[var(--accent-blue)]/45 text-[var(--accent-blue)] hover:bg-[var(--accent-blue)]/10"
      : "border-[var(--glass-border-hi)] text-[var(--text-secondary)] hover:bg-[var(--glass-bg-hover)]";
  return (
    <button
      type="button"
      disabled={disabled}
      onClick={onClick}
      className={`inline-flex items-center justify-center gap-1.5 rounded-control border px-3 py-1.5 text-meta font-semibold transition disabled:cursor-not-allowed disabled:opacity-45 ${toneClass}`}
      {...props}
    >
      {children}
    </button>
  );
}

function sourceKindFor(value: string): PluginSourceKind {
  if (/^https?:\/\/github\.com\//i.test(value)) return "github";
  if (/^(?:https?:\/\/|ssh:\/\/|git@)/i.test(value)) return "git";
  return "directory";
}

function ContributionSummary({ skills, commands, agents, hooks, servers }: {
  skills: string[]; commands: string[]; agents: string[]; hooks: number; servers: number;
}) {
  const counts = [
    { count: skills.length, singular: "skill", plural: "skills" },
    { count: commands.length, singular: "command", plural: "commands" },
    { count: agents.length, singular: "agent declaration", plural: "agent declarations" },
    { count: hooks, singular: "hook", plural: "hooks" },
    { count: servers, singular: "MCP server", plural: "MCP servers" },
  ].filter((item) => item.count > 0);
  return (
    <div className="mt-3">
      <h4 className="m-0 text-ui font-semibold">What this plugin adds</h4>
      {counts.length ? (
        <div className="mt-2 flex flex-wrap gap-2">
          {counts.map((item) => <span key={item.singular} className="rounded-control border border-[var(--glass-border-hi)] bg-[var(--bg-raised)] px-2.5 py-1 text-ui">
            <span className="font-semibold">{item.count}</span> {item.count === 1 ? item.singular : item.plural}
          </span>)}
        </div>
      ) : <p className="mt-1 text-ui text-[var(--text-muted)]">No supported skills or tools were found.</p>}
      {(skills.length > 0 || commands.length > 0 || agents.length > 0) && (
        <details className="mt-3 rounded-panel border border-[var(--glass-border)] bg-[var(--bg-raised)] p-3">
          <summary className="cursor-pointer text-ui font-medium">See included skills and other capabilities</summary>
          {skills.length > 0 && <div className="mt-3"><p className="m-0 text-meta font-semibold">Skills</p><div className="mt-1 flex flex-wrap gap-1.5">{skills.map((name) =>
            <span key={name} className="rounded-control bg-[var(--glass-bg-hover)] px-2 py-1 text-meta">{redactSensitiveText(name)}</span>)}</div></div>}
          {commands.length > 0 && <p className="mt-2 text-meta">Commands: {commands.map(redactSensitiveText).join(", ")}</p>}
          {agents.length > 0 && <p className="mt-2 text-meta">Agent declarations: {agents.map(redactSensitiveText).join(", ")} (imported declarations are not executable agents)</p>}
        </details>
      )}
    </div>
  );
}

export function ExtensionsPanel({ onClose }: { onClose?: () => void } = {}) {
  const snapshot = useExtensionsStore((state) => state.snapshot) as ExtensionsManagerSnapshot | null;
  const loading = useExtensionsStore((state) => state.loading);
  const storeError = useExtensionsStore((state) => state.error);
  const sessionId = useSurfaceSessionId();
  const [source, setSource] = useState("");
  const [sourceKind, setSourceKind] = useState<PluginSourceKind>("github");
  const [integrateLocal, setIntegrateLocal] = useState(true);
  const [selectedPluginId, setSelectedPluginId] = useState<string | null>(null);
  const [inspection, setInspection] = useState<Inspection | null>(null);
  const [selectedSkillNames, setSelectedSkillNames] = useState<string[]>([]);
  const [reviewedPackages, setReviewedPackages] = useState<Record<string, ExtensionInspection>>({});
  const [reviewedHooks, setReviewedHooks] = useState<Record<string, HookReview[]>>({});
  const [verificationById, setVerificationById] = useState<Record<string, ExtensionVerification>>({});
  const [confirmUninstallId, setConfirmUninstallId] = useState<string | null>(null);
  const [busyAction, setBusyAction] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const plugins = useMemo(() => Object.entries(snapshot?.plugins ?? {})
    .flatMap(([id, value]) => {
      const record = pluginRecord(value);
      return record ? [{ id, record }] : [];
    })
    .sort((left, right) => left.id.localeCompare(right.id)), [snapshot]);
  const selectedPlugin = plugins.find((plugin) => plugin.id === selectedPluginId) ?? null;
  const integrationIssue = selectedPlugin ? snapshot?.integrationIssues?.[selectedPlugin.id] : undefined;

  useEffect(() => {
    void useExtensionsStore.getState().start().catch(() => undefined);
  }, []);

  useEffect(() => {
    if (!plugins.length) {
      if (selectedPluginId !== null) setSelectedPluginId(null);
    } else if (!plugins.some((plugin) => plugin.id === selectedPluginId)) {
      setSelectedPluginId(plugins[0].id);
    }
  }, [plugins, selectedPluginId]);

  async function runAction<T>(key: string, action: () => Promise<T>, onSuccess: (result: T) => void) {
    setBusyAction(key);
    setActionError(null);
    setNotice(null);
    try {
      onSuccess(await action());
    } catch (error) {
      setActionError(describeError(error));
    } finally {
      setBusyAction(null);
    }
  }

  function inspectSource(value: string, purpose: InspectionPurpose, integrated = sourceKind === "directory" && integrateLocal) {
    const trimmedSource = value.trim();
    if (!trimmedSource) return;
    void runAction("inspect", () => invoke<ExtensionInspection>("extensions_inspect", { source: trimmedSource }), (result) => {
      setInspection({ source: trimmedSource, purpose, integrated, result });
      if (purpose.kind === "install") setSelectedSkillNames(result.skills);
      if (result.manifest.id) setReviewedPackages((current) => ({ ...current, [result.manifest.id]: result }));
    });
  }

  function updateSource(value: string) {
    setSource(value);
    setInspection(null);
    setSelectedSkillNames([]);
    setNotice(null);
  }

  async function copyAiSetupRequest(value: string, kind: PluginSourceKind, pluginId?: string, installed = false, integrated = kind === "directory" && integrateLocal) {
    setActionError(null);
    setNotice(null);
    try {
      const prompt = pluginAiSetupPrompt({ source: redactSensitiveText(value), kind, pluginId, installed, integrated });
      if (!navigator.clipboard?.writeText) throw new Error("Clipboard access is unavailable. Allow clipboard access and try again.");
      await navigator.clipboard.writeText(prompt);
      setNotice("AI setup request copied. Paste it into any Code Dweller chat session. That session's selected model will handle the request.");
    } catch (error) {
      setActionError(`Could not copy AI setup request: ${describeError(error)}`);
    }
  }

  function beginInspectPlugin(id: string, purpose: "update" | "enable") {
    const plugin = plugins.find((item) => item.id === id);
    if (!plugin) return;
    setSelectedPluginId(id);
    setInspection(null);
    setSource(plugin.record.sourceUri);
    setSourceKind(plugin.record.sourceUri.startsWith("https://") ? "git" : "directory");
    setIntegrateLocal(plugin.record.integrated);
    if (purpose === "enable") {
      // Reinspect the installed, digest-pinned package. The remote repository
      // may have moved since installation and must not control activation.
      void runAction("inspect", () => invoke<ExtensionInspection>("extensions_inspect_installed", { id }), (result) => {
        if (result.manifest.id !== id || result.digest.toLowerCase() !== plugin.record.digest.toLowerCase()) {
          throw new Error("Installed plugin changed since installation; verify or reinstall it first.");
        }
        setInspection({ source: plugin.record.sourceUri, purpose: { kind: "enable", pluginId: id }, integrated: plugin.record.integrated, result });
        setReviewedPackages((current) => ({ ...current, [id]: result }));
      });
    } else {
      inspectSource(plugin.record.sourceUri, { kind: purpose, pluginId: id }, plugin.record.integrated);
    }
  }

  function mutateRegistry(command: "extensions_install" | "extensions_update" | "extensions_plugin_set_enabled" | "extensions_uninstall", args: Record<string, unknown>, expectedId: string, expectedDigest?: string, expectedEnabled?: boolean, expectedIntegrated?: boolean) {
    void runAction(command, () => invoke<ExtensionsManagerSnapshot>(command, args), (next) => {
      setReviewedHooks((previous) => { const updated = { ...previous }; delete updated[expectedId]; return updated; });
      const updated = currentPlugin(next, expectedId);
      if (command === "extensions_uninstall") {
        if (updated) throw new Error(`The backend still reports ${expectedId} as installed.`);
        applySnapshot(next);
        setSelectedPluginId(null);
        setConfirmUninstallId(null);
        setInspection(null);
        setNotice(selectedPlugin?.record.integrated ? `Removed integration ${expectedId}. Original files were left unchanged.` : `Uninstalled ${expectedId}.`);
        return;
      }
      if (!updated || (expectedDigest && updated.digest.toLowerCase() !== expectedDigest.toLowerCase()) ||
        (expectedEnabled !== undefined && updated.enabled !== expectedEnabled) ||
        (expectedIntegrated !== undefined && updated.integrated !== expectedIntegrated)) {
        throw new Error(`The backend response did not confirm the requested state for ${expectedId}.`);
      }
      applySnapshot(next);
      setSelectedPluginId(expectedId);
      setInspection(null);
      setConfirmUninstallId(null);
      setNotice(command === "extensions_install"
        ? `${updated.integrated ? "Integrated" : "Installed"} ${expectedId}. It's off until you select Review & Enable. Nothing from this plugin can run yet.`
        : command === "extensions_update"
          ? updated.integrated ? `Registered the reviewed local files for ${expectedId}.${updated.enabled ? "" : " Enable the plugin when ready."}` : `Updated ${expectedId} to the inspected digest.`
          : `${expectedId} is ${updated.enabled ? "on and ready to use" : "turned off"}.`);
    });
  }

  function installInspected(enableAfterInstall = false) {
    if (!inspection || inspection.purpose.kind !== "install" || inspection.result.errors.length) return;
    const { result, source: inspectedSource, integrated } = inspection;
    const setupMode = integrated ? { integrated: true } : {};
    const installSelection = selectedSkillNames.length === result.skills.length ? {} : { selectedSkills: selectedSkillNames };
    if (enableAfterInstall) {
      // This shortcut is only for packages without executable hooks or MCP
      // servers. The user explicitly chooses activation and the backend still
      // independently revalidates the pinned package before enabling it.
      if (result.requiresAuthorization) return;
      void runAction("install-and-enable", async () => {
        const installed = await invoke<ExtensionsManagerSnapshot>("extensions_install", {
          source: inspectedSource, revision: result.sourceRevision, expectedDigest: result.digest, ...setupMode, ...installSelection,
        });
        const installedRecord = currentPlugin(installed, result.manifest.id);
        if (!installedRecord || installedRecord.enabled || installedRecord.integrated !== integrated || installedRecord.digest.toLowerCase() !== result.digest.toLowerCase()) {
          throw new Error("Installation did not confirm the inspected plugin. Activation was not attempted.");
        }
        // If activation fails, still show the accurately installed-but-off
        // state and let the user retry the normal review/enable path.
        applySnapshot(installed);
        setSelectedPluginId(result.manifest.id);
        setInspection(null);
        return invoke<ExtensionsManagerSnapshot>("extensions_plugin_set_enabled", { id: result.manifest.id, enabled: true });
      }, (activated) => {
        const current = currentPlugin(activated, result.manifest.id);
        if (!current?.enabled || current.integrated !== integrated || current.digest.toLowerCase() !== result.digest.toLowerCase()) {
          throw new Error("Activation was not confirmed by the backend. Check the plugin status before using it.");
        }
        applySnapshot(activated);
        setSelectedPluginId(result.manifest.id);
        setNotice(`${integrated ? "Integrated" : "Installed"} and turned on ${result.manifest.id}. Its skills are ready to use.`);
      });
      return;
    }
    mutateRegistry("extensions_install", {
      source: inspectedSource,
      revision: result.sourceRevision,
      expectedDigest: result.digest,
      ...setupMode,
      ...installSelection,
    }, result.manifest.id, result.digest, false, integrated);
  }

  function updateInspected() {
    if (!inspection || inspection.purpose.kind !== "update" || inspection.result.errors.length) return;
    const { result, source: inspectedSource, purpose } = inspection;
    if (result.manifest.id !== purpose.pluginId) return;
    const installed = snapshot ? currentPlugin(snapshot, purpose.pluginId) : null;
    const changedIntegration = inspection.integrated && installed?.digest.toLowerCase() !== result.digest.toLowerCase();
    mutateRegistry("extensions_update", {
      source: inspectedSource,
      revision: result.sourceRevision,
      expectedDigest: result.digest,
    }, purpose.pluginId, result.digest, changedIntegration ? false : undefined, inspection.integrated);
  }

  function enableInspected() {
    if (!inspection || inspection.purpose.kind !== "enable" || inspection.result.errors.length) return;
    const { result, purpose } = inspection;
    const installed = snapshot ? currentPlugin(snapshot, purpose.pluginId) : null;
    if (
      result.manifest.id !== purpose.pluginId ||
      !installed ||
      installed.digest.toLowerCase() !== result.digest.toLowerCase()
    ) return;
    mutateRegistry("extensions_plugin_set_enabled", { id: purpose.pluginId, enabled: true }, purpose.pluginId, installed.digest, true);
  }

  function setAlwaysOn(id: string, enabled: boolean, scope: "user" | "session") {
    const scopedSessionId = scope === "session" ? sessionId : null;
    if (scope === "session" && !scopedSessionId) return;
    const key = scopedSessionId ? `${id}:always-on:${scopedSessionId}` : `${id}:always-on`;
    const args = scopedSessionId ? { id, enabled, sessionId: scopedSessionId } : { id, enabled };
    void runAction(`always-on-${id}`, () => invoke<ExtensionsManagerSnapshot>("extensions_set_always_on", args), (next) => {
      if (next.alwaysOn[key] !== enabled) throw new Error(`The backend did not confirm the always-on state for ${id}.`);
      applySnapshot(next);
      setNotice(`Always-on ${enabled ? "enabled" : "disabled"} for ${id} (${scope} scope).`);
    });
  }

  function reviewInstalledHooks(id: string) {
    void runAction(`review-hooks-${id}`, () => invoke<HookReview[]>("extensions_review_hooks", { id }), (reviews) => {
      setReviewedHooks((current) => ({ ...current, [id]: reviews }));
    });
  }

  function setHookApproval(id: string, review: HookReview, approved: boolean) {
    void runAction(`approve-hook-${id}-${review.hook.id}`, () => invoke<HookReview[]>("extensions_set_hook_approval", {
      id, hookId: review.hook.id, expectedDigest: review.digest, approved,
    }), (reviews) => {
      setReviewedHooks((current) => ({ ...current, [id]: reviews }));
      setNotice(`${id}:${review.hook.id} ${approved ? "approved" : "approval revoked"}. Normal Run permissions still apply.`);
    });
  }

  const candidate = inspection?.result ?? null;
  const candidatePurpose = inspection?.purpose;
  const candidateHasErrors = Boolean(candidate?.errors.length);
  const enablePlugin = candidatePurpose?.kind === "enable" && snapshot
    ? currentPlugin(snapshot, candidatePurpose.pluginId)
    : null;
  const canEnable = Boolean(
    candidate && candidatePurpose?.kind === "enable" && enablePlugin &&
    !candidateHasErrors &&
    candidate.manifest.id === candidatePurpose.pluginId &&
    candidate.digest.toLowerCase() === enablePlugin.digest.toLowerCase()
  );
  const canUpdate = Boolean(candidate && candidatePurpose?.kind === "update" && !candidateHasErrors && candidate.manifest.id === candidatePurpose.pluginId);
  const selectedEntries = selectedPlugin ? (snapshot?.entries ?? []).filter((entry) => entry.ownerPluginId === selectedPlugin.id) : [];

  return (
    <section className="flex h-full min-h-0 flex-col bg-[var(--bg-base)] text-[var(--text-primary)]" aria-label="Extensions manager" aria-busy={busyAction !== null}>
      <header className="flex shrink-0 items-center justify-between border-b border-[var(--glass-border)] px-5 py-4">
        <div className="flex items-center gap-3">
          <div className="flex h-9 w-9 items-center justify-center rounded-panel border border-[var(--accent-blue)]/35 bg-[var(--accent-blue)]/10 text-[var(--accent-blue)]">
            <Plug size={16} />
          </div>
          <div>
            <h2 className="m-0 text-subhead font-semibold">Plugins</h2>
            <p className="m-0 mt-0.5 text-meta text-[var(--text-muted)]">Add new skills and tools. Choose when each plugin can run.</p>
          </div>
        </div>
        {onClose && (
          <button type="button" aria-label="Close extensions" onClick={onClose} className="rounded-control p-2 text-[var(--text-muted)] hover:bg-[var(--glass-bg-hover)] hover:text-[var(--text-primary)]">
            <X size={16} />
          </button>
        )}
      </header>

      {(actionError || storeError || notice) && (
        <div className="shrink-0 px-5 pt-3" aria-live="polite">
          {actionError && <p role="alert" className="m-0 rounded-panel border border-[var(--status-red)]/35 bg-[var(--status-red)]/8 px-3 py-2 text-ui text-[var(--status-red)]">{actionError}</p>}
          {!actionError && storeError && <p role="alert" className="m-0 rounded-panel border border-[var(--status-red)]/35 bg-[var(--status-red)]/8 px-3 py-2 text-ui text-[var(--status-red)]">{storeError}</p>}
          {notice && <p role="status" className="m-0 rounded-panel border border-[var(--status-green)]/35 bg-[var(--status-green)]/8 px-3 py-2 text-ui text-[var(--status-green)]">{notice}</p>}
        </div>
      )}

      <div className="grid min-h-0 flex-1 grid-cols-1 lg:grid-cols-[minmax(250px,0.8fr)_minmax(0,1.6fr)]">
        <aside className="min-h-0 overflow-y-auto border-b border-[var(--glass-border)] p-4 lg:border-b-0 lg:border-r">
          <details className="rounded-surface border border-[var(--glass-border)] bg-[var(--glass-bg)] p-3" data-add-plugin>
            <summary className="flex cursor-pointer items-center gap-2 text-ui font-semibold"><PackagePlus size={15} /> Add a plugin</summary>
          <form
            className="mt-3"
            onSubmit={(event) => { event.preventDefault(); inspectSource(source, { kind: "install" }); }}
          >
            <p className="mb-2 text-meta text-[var(--text-muted)]">Paste a plugin's GitHub link or select a folder. You can review what it contains before installing.</p>
            <label htmlFor="extension-source-kind" className="mb-1 block text-meta text-[var(--text-muted)]">Where is the plugin?</label>
            <select
              id="extension-source-kind"
              aria-label="Extension source type"
              value={sourceKind}
              onChange={(event) => { setSourceKind(event.target.value as typeof sourceKind); setIntegrateLocal(true); setInspection(null); }}
              className="mb-2 w-full rounded-control border border-[var(--glass-border-hi)] bg-[var(--bg-raised)] px-2.5 py-2 text-ui text-[var(--text-primary)]"
            >
              <option value="github">GitHub</option>
              <option value="git">Other Git repository</option>
              <option value="directory">Folder on this computer</option>
            </select>
            <label htmlFor="extension-source" className="mb-1 block text-meta text-[var(--text-muted)]">{sourceKind === "directory" ? "Folder path" : "Repository link"}</label>
            <input
              id="extension-source"
              aria-label="Extension source"
              value={sourceKind === "directory" ? copyableWorkspacePath(source) : source}
              onChange={(event) => updateSource(event.target.value)}
              placeholder={sourceKind === "directory" ? "C:\\path\\to\\extension" : "https://github.com/owner/repository"}
              className="w-full rounded-control border border-[var(--glass-border-hi)] bg-[var(--bg-raised)] px-2.5 py-2 text-ui text-[var(--text-primary)] placeholder:text-[var(--text-muted)]"
              autoComplete="off"
              spellCheck={false}
            />
            {sourceKind === "directory" && (
              <fieldset className="mb-3 space-y-2 text-meta text-[var(--text-secondary)]">
                <legend className="mb-1 font-semibold">Setup method</legend>
                <label className="flex cursor-pointer items-start gap-2 rounded-control border border-[var(--glass-border)] p-2">
                  <input type="radio" name="extension-setup-method" aria-label="Integrate existing installation" checked={integrateLocal} onChange={() => { setIntegrateLocal(true); setInspection(null); }} />
                  <span><strong>Integrate existing installation</strong><span className="mt-1 block text-[var(--text-muted)]">Use the existing folder directly. No duplicate files or dependency installation. External changes require review.</span></span>
                </label>
                <label className="flex cursor-pointer items-start gap-2 rounded-control border border-[var(--glass-border)] p-2">
                  <input type="radio" name="extension-setup-method" aria-label="Install a managed copy" checked={!integrateLocal} onChange={() => { setIntegrateLocal(false); setInspection(null); }} />
                  <span><strong>Install a managed copy</strong><span className="mt-1 block text-[var(--text-muted)]">Copy the package and its existing dependencies into Code Dweller's managed storage.</span></span>
                </label>
              </fieldset>
            )}
            <div className="flex flex-wrap gap-2">
              <ActionButton aria-label="Inspect source" disabled={!source.trim() || busyAction !== null} onClick={() => inspectSource(source, { kind: "install" })} tone="accent">
                <ShieldCheck size={13} /> {busyAction === "inspect" ? "Checking plugin…" : "Check plugin"}
              </ActionButton>
              <ActionButton aria-label="Copy AI setup request" disabled={!source.trim()} onClick={() => void copyAiSetupRequest(source, sourceKind)}>
                <Copy size={13} /> Configure with AI
              </ActionButton>
            </div>
            <p className="mb-0 mt-2 text-meta text-[var(--text-muted)]">Automatic setup imports what Code Dweller recognizes. Configure with AI copies a request to paste into any chat session; no model is selected here.</p>
          </form>
          </details>

          <div className="mb-2 mt-5 flex items-center justify-between">
            <h3 className="m-0 text-meta font-semibold uppercase tracking-[1px] text-[var(--text-muted)]">Installed</h3>
            <button type="button" aria-label="Refresh extensions" disabled={loading || busyAction !== null} onClick={() => void useExtensionsStore.getState().refresh().catch((error) => setActionError(describeError(error)))} className="rounded-control p-1.5 text-[var(--text-muted)] hover:bg-[var(--glass-bg-hover)] disabled:opacity-50">
              <RefreshCw size={13} className={loading ? "animate-spin" : ""} />
            </button>
          </div>
          {plugins.length === 0 ? (
            <p className="rounded-surface border border-dashed border-[var(--glass-border-hi)] p-3 text-ui text-[var(--text-muted)]">No installed plugins.</p>
          ) : (
            <div className="flex flex-col gap-2">
              {plugins.map(({ id, record }) => (
                <button
                  type="button"
                  key={id}
                  aria-label={`Select ${id}`}
                  aria-pressed={selectedPluginId === id}
                  onClick={() => { setSelectedPluginId(id); setInspection(null); setConfirmUninstallId(null); setActionError(null); }}
                  className={`w-full rounded-surface border p-3 text-left transition ${selectedPluginId === id ? "border-[var(--accent-blue)]/50 bg-[var(--accent-blue)]/8" : "border-[var(--glass-border)] bg-[var(--glass-bg)] hover:border-[var(--glass-border-hi)]"}`}
                >
                  <span className="flex items-center justify-between gap-2">
                    <span className="truncate text-ui font-semibold">{id}</span>
                    <span className={`shrink-0 rounded-control px-2 py-0.5 text-micro font-semibold ${snapshot?.integrationIssues?.[id] ? "bg-[var(--status-amber)]/12 text-[var(--status-amber)]" : record.enabled ? "bg-[var(--status-green)]/12 text-[var(--status-green)]" : "bg-[var(--glass-bg-hover)] text-[var(--text-muted)]"}`}>
                      {snapshot?.integrationIssues?.[id] ? "Needs review" : record.enabled ? "On" : "Off"}
                    </span>
                  </span>
                  <span className="mt-1 block truncate text-meta text-[var(--text-muted)]">v{record.manifest.version}</span>
                </button>
              ))}
            </div>
          )}
        </aside>

        <main className="min-h-0 overflow-y-auto p-4 md:p-5">
          {candidate && inspection && (
            <section className="mb-4 rounded-surface border border-[var(--accent-blue)]/35 bg-[var(--accent-blue)]/5 p-4" aria-label="Inspected extension" data-extension-inspection>
              <div className="flex flex-wrap items-start justify-between gap-3">
                <div className="min-w-0">
                  <p className="m-0 mb-2 text-meta font-semibold text-[var(--accent-blue)]">{candidateHasErrors ? "Needs attention" : candidatePurpose?.kind === "enable" ? "Ready to turn on" : candidatePurpose?.kind === "update" ? "Ready to review changes" : inspection.integrated ? "Ready to integrate" : "Ready to install"}</p>
                  <div className="flex items-center gap-2">
                    <ShieldCheck size={15} className="text-[var(--accent-blue)]" />
                    <h3 className="m-0 truncate text-subhead font-semibold">{candidate.manifest.id} <span className="text-[var(--text-muted)]">v{candidate.manifest.version}</span></h3>
                  </div>
                  {candidate.manifest.description && <p className="m-0 mt-1 text-ui text-[var(--text-secondary)]">{candidate.manifest.description}</p>}
                </div>
                {inspection.purpose.kind === "install" && (
                  <div className="flex flex-wrap gap-2">
                    {!candidate.requiresAuthorization && (
                      <ActionButton aria-label="Install and enable inspected extension" disabled={busyAction !== null || candidateHasErrors || (candidate.skills.length > 0 && selectedSkillNames.length === 0)} onClick={() => installInspected(true)} tone="accent">
                        <Check size={13} /> {inspection.integrated ? "Integrate & Turn On" : "Install & Turn On"}
                      </ActionButton>
                    )}
                    <ActionButton aria-label="Install inspected extension" disabled={busyAction !== null || candidateHasErrors || (candidate.skills.length > 0 && selectedSkillNames.length === 0)} onClick={() => installInspected(false)} tone={candidate.requiresAuthorization ? "accent" : "muted"}>
                      <PackagePlus size={13} /> {inspection.integrated ? "Integrate only (keep off)" : "Install only (keep off)"}
                    </ActionButton>
                    <ActionButton aria-label="Copy inspected plugin AI setup request" onClick={() => void copyAiSetupRequest(inspection.source, sourceKindFor(inspection.source), candidate.manifest.id, false, inspection.integrated)}>
                      <Copy size={13} /> Configure with AI
                    </ActionButton>
                  </div>
                )}
                {candidatePurpose?.kind === "update" && canUpdate && (
                  <ActionButton aria-label={`Update ${candidatePurpose.pluginId} to inspected revision`} disabled={busyAction !== null} onClick={updateInspected} tone="accent">
                    <RefreshCw size={13} /> {inspection.integrated ? "Review and register current files" : "Update to inspected revision"}
                  </ActionButton>
                )}
                {canEnable && candidatePurpose?.kind === "enable" && (
                  <ActionButton aria-label={`Enable ${candidatePurpose.pluginId}`} disabled={busyAction !== null} onClick={enableInspected} tone="accent">
                    <Check size={13} /> Turn on this plugin
                  </ActionButton>
                )}
              </div>

              {inspection.integrated && <p className="mt-3 text-meta text-[var(--text-secondary)]">Uses the original local folder. Files will not be copied or removed. Changes to the reviewed package require a fresh review before use.</p>}
              <ContributionSummary skills={candidate.skills} commands={candidate.commands} agents={candidate.agents} hooks={candidate.hooks.length} servers={candidate.mcpServers.length} />
              {candidatePurpose?.kind === "install" && candidate.skills.length > 0 && (
                <div className="mt-3 rounded-panel border border-[var(--glass-border)] bg-[var(--bg-raised)] p-3">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <h4 className="m-0 text-ui font-semibold">Choose which skills to {inspection.integrated ? "include" : "install"} ({selectedSkillNames.length} of {candidate.skills.length})</h4>
                    <div className="flex gap-2">
                      <ActionButton aria-label="Select all plugin skills" onClick={() => setSelectedSkillNames([...candidate.skills])}>All</ActionButton>
                      <ActionButton aria-label="Clear plugin skill selection" onClick={() => setSelectedSkillNames([])}>None</ActionButton>
                    </div>
                  </div>
                  <div className="mt-2 grid max-h-52 grid-cols-1 gap-2 overflow-y-auto sm:grid-cols-2">
                    {candidate.skills.map((name) => <label key={name} className="flex cursor-pointer items-center gap-2 rounded-control border border-[var(--glass-border)] px-2 py-1.5 text-meta">
                      <input type="checkbox" aria-label={`Install skill ${name}`} checked={selectedSkillNames.includes(name)}
                        onChange={(event) => {
                          const checked = event.target.checked;
                          setSelectedSkillNames((old) => checked ? [...old, name] : old.filter((item) => item !== name));
                        }} />
                      {name}
                    </label>)}
                  </div>
                  {selectedSkillNames.length === 0 && <p className="mt-2 text-meta text-[var(--status-amber)]">Select at least one skill to install this skill pack.</p>}
                </div>
              )}

              <div className={`mt-3 rounded-panel border p-2.5 text-ui ${candidate.requiresAuthorization ? "border-[var(--status-amber)]/35 bg-[var(--status-amber)]/7 text-[var(--status-amber)]" : "border-[var(--glass-border)] bg-[var(--bg-raised)] text-[var(--text-secondary)]"}`}>
                {candidate.requiresAuthorization ? <ShieldAlert size={14} className="mr-1 inline" /> : <ShieldCheck size={14} className="mr-1 inline" />}
                {candidate.requiresAuthorization
                  ? "This plugin includes executable hooks or external tools. Review their commands below. Installing does not grant permission to run hooks, and any executable hook needs separate approval."
                  : "No executable hooks or external tool servers were found. Installation will not grant additional permissions."}
              </div>
              {candidatePurpose?.kind === "install" && !candidateHasErrors && <p className="m-0 mt-2 text-ui text-[var(--text-secondary)]">
                {candidate.requiresAuthorization
                  ? `This package includes tools requiring separate approval. ${inspection.integrated ? "Integrate" : "Install"} it switched off, then review and enable its components.`
                  : `${inspection.integrated ? "Integrate" : "Install"} & Turn On makes its skills available immediately. The keep-off option requires Review & Enable later.`}
              </p>}
              {candidate.requiresAuthorization && <InspectionLaunchers inspection={candidate} />}

              {candidatePurpose?.kind === "enable" && !candidateHasErrors && candidate.digest.toLowerCase() !== (enablePlugin?.digest ?? "").toLowerCase() && (
                <p className="m-0 mt-2 text-ui text-[var(--status-amber)]">The inspected source does not match the installed digest. Inspect the installed revision or update it before enabling.</p>
              )}
              {candidate.errors.length > 0 && <DiagnosticList title="Errors" items={candidate.errors} tone="danger" />}
              <details className="mt-3 rounded-panel border border-[var(--glass-border)] bg-[var(--bg-raised)] p-3">
                <summary className="cursor-pointer text-ui font-medium">Technical details</summary>
                <div className="mt-3 grid gap-2 sm:grid-cols-2">
                  <InfoField label="Source" value={copyableWorkspacePath(candidate.sourceUri)} breakAll />
                  <InfoField label="Source revision" value={candidate.sourceRevision || "Local directory"} breakAll />
                  <InfoField label="Package fingerprint (SHA-256)" value={candidate.digest} breakAll mono />
                </div>
                <DiagnosticList title="Import and compatibility details" items={candidate.diagnostics} tone="neutral" />
                <p className="mt-2 text-meta text-[var(--text-muted)]">Some optional metadata may not be used by Code Dweller. Imported plugins are not automatically license-verified.</p>
              </details>
            </section>
          )}

          {selectedPlugin && !candidate ? (
            <section className="rounded-surface border border-[var(--glass-border)] bg-[var(--glass-bg)] p-4" aria-label={`Plugin details for ${selectedPlugin.id}`}>
              <div className="flex flex-wrap items-start justify-between gap-3">
                <div className="min-w-0">
                  <div className="flex flex-wrap items-center gap-2">
                    <h3 className="m-0 break-all text-subhead font-semibold">{selectedPlugin.id}</h3>
                    <span className={`rounded-control px-2 py-0.5 text-meta font-semibold ${integrationIssue ? "bg-[var(--status-amber)]/12 text-[var(--status-amber)]" : selectedPlugin.record.enabled ? "bg-[var(--status-green)]/12 text-[var(--status-green)]" : "bg-[var(--glass-bg-hover)] text-[var(--text-muted)]"}`}>
                      {integrationIssue ? "Needs review" : selectedPlugin.record.enabled ? "On · ready to use" : "Off · not active"}
                    </span>
                  </div>
                  <p className="m-0 mt-1 text-ui text-[var(--text-secondary)]">{selectedPlugin.record.manifest.description || "No description provided."}</p>
                  {selectedPlugin.record.integrated && <p className="m-0 mt-2 text-meta text-[var(--text-muted)]">Integrated local folder: {copyableWorkspacePath(selectedPlugin.record.sourceUri)}. Original files are managed by you.</p>}
                  {integrationIssue && <p className="m-0 mt-2 text-meta text-[var(--status-amber)]">{integrationIssue}</p>}
                </div>
                <div className="flex flex-wrap gap-1.5">
                  {selectedPlugin.record.enabled ? (
                    <ActionButton aria-label={`Disable ${selectedPlugin.id}`} disabled={busyAction !== null} onClick={() => mutateRegistry("extensions_plugin_set_enabled", { id: selectedPlugin.id, enabled: false }, selectedPlugin.id, selectedPlugin.record.digest, false)} tone="danger">
                      Disable
                    </ActionButton>
                  ) : (
                    <ActionButton aria-label={`Review ${selectedPlugin.id} before enabling`} disabled={busyAction !== null || Boolean(integrationIssue)} onClick={() => beginInspectPlugin(selectedPlugin.id, "enable")} tone="accent">
                      <ShieldCheck size={13} /> Review & Enable
                    </ActionButton>
                  )}
                  <ActionButton aria-label={`Copy AI setup request for ${selectedPlugin.id}`} onClick={() => void copyAiSetupRequest(selectedPlugin.record.sourceUri, sourceKindFor(selectedPlugin.record.sourceUri), selectedPlugin.id, true, selectedPlugin.record.integrated)}>
                    <Copy size={13} /> Configure with AI
                  </ActionButton>
                </div>
              </div>

              <details className="mt-3 rounded-panel border border-[var(--glass-border)] bg-[var(--bg-raised)] p-3">
                <summary className="cursor-pointer text-ui text-[var(--text-secondary)]">More actions</summary>
                <div className="mt-3 flex flex-wrap gap-2">
                  <ActionButton aria-label={`Inspect update for ${selectedPlugin.id}`} disabled={busyAction !== null || !selectedPlugin.record.sourceUri} onClick={() => beginInspectPlugin(selectedPlugin.id, "update")}>
                    <RefreshCw size={13} /> {selectedPlugin.record.integrated ? "Review local changes" : "Check for update"}
                  </ActionButton>
                  <ActionButton aria-label={`Verify ${selectedPlugin.id}`} disabled={busyAction !== null} onClick={() => void runAction(`verify-${selectedPlugin.id}`, () => invoke<ExtensionVerification>("extensions_verify", { id: selectedPlugin.id }), (result) => setVerificationById((current) => ({ ...current, [selectedPlugin.id]: result })))}>
                    <ShieldCheck size={13} /> {selectedPlugin.record.integrated ? "Verify integration" : "Verify installation"}
                  </ActionButton>
                  {confirmUninstallId === selectedPlugin.id ? (
                    <>
                      <ActionButton aria-label={`Confirm uninstall ${selectedPlugin.id}`} disabled={busyAction !== null} onClick={() => mutateRegistry("extensions_uninstall", { id: selectedPlugin.id }, selectedPlugin.id)} tone="danger">{selectedPlugin.record.integrated ? "Confirm removal (keep files)" : "Confirm uninstall"}</ActionButton>
                      <ActionButton aria-label="Cancel uninstall" disabled={busyAction !== null} onClick={() => setConfirmUninstallId(null)}>Cancel</ActionButton>
                    </>
                  ) : (
                    <ActionButton aria-label={`Uninstall ${selectedPlugin.id}`} disabled={busyAction !== null} onClick={() => setConfirmUninstallId(selectedPlugin.id)} tone="danger">
                      <Trash2 size={13} /> {selectedPlugin.record.integrated ? "Remove integration" : "Uninstall"}
                    </ActionButton>
                  )}
                </div>
              </details>

              {!selectedPlugin.record.enabled && (
                <div className="mt-4 rounded-panel border border-[var(--accent-blue)]/35 bg-[var(--accent-blue)]/5 p-3 text-ui">
                  <p className="m-0 font-semibold">This plugin is {selectedPlugin.record.integrated ? "integrated" : "installed"}, but switched off.</p>
                  <p className="m-0 mt-1 text-[var(--text-secondary)]">
                    Code Dweller installs plugins off by default. Its {selectedEntries.filter((entry) => entry.kind === "skill").length} skills will become available when you select Review & Enable above.
                  </p>
                </div>
              )}
              {selectedEntries.some((entry) => !entry.valid) && <p role="alert" className="mt-3 text-ui text-[var(--status-red)]">{selectedEntries.filter((entry) => !entry.valid).length} included capabilities need repair. Expand the list below for details.</p>}
              <div className="mt-4">
                <h4 className="m-0 text-ui font-semibold">{selectedPlugin.record.integrated ? "What you integrated" : "What you installed"}</h4>
                <p className="m-0 mt-1 text-ui text-[var(--text-secondary)]">
                  {selectedEntries.filter((entry) => entry.kind === "skill").length} skills · {selectedEntries.filter((entry) => entry.kind === "command").length} commands
                  {selectedPlugin.record.enabled ? " · available in chat" : " · ready after you enable the plugin"}
                </p>
                <details className="mt-3 rounded-panel border border-[var(--glass-border)] bg-[var(--bg-raised)] p-3">
                  <summary className="cursor-pointer text-ui font-medium">Browse included skills and commands ({selectedEntries.length})</summary>
                  <div className="mt-3 flex flex-col gap-1.5">
                  {selectedEntries.map((entry) => (
                    <div key={entry.id} className="rounded-panel border border-[var(--glass-border)] bg-[var(--bg-raised)] px-3 py-2">
                      <div className="flex flex-wrap items-center justify-between gap-2 text-ui">
                        <span className="font-medium">{entry.id.startsWith(`${selectedPlugin.id}:`) ? entry.id.slice(selectedPlugin.id.length + 1) : entry.id}</span>
                        {!entry.valid
                          ? <span className="text-[var(--status-red)]">Needs repair</span>
                          : selectedPlugin.record.enabled && !entry.enabled
                            ? <span className="text-[var(--status-amber)]">Turned off individually</span>
                            : null}
                      </div>
                      {entry.description && <p className="m-0 mt-1 text-meta text-[var(--text-muted)]">{entry.description}</p>}
                      {entry.diagnostics.map((diagnostic, index) => <p key={`${entry.id}-diagnostic-${index}`} className="m-0 mt-1 text-meta text-[var(--status-amber)]">{diagnostic}</p>)}
                    </div>
                  ))}
                  {selectedPlugin.record.manifest.hooks && <p className="m-0 text-ui text-[var(--text-secondary)]">Hooks declared at {selectedPlugin.record.manifest.hooks}</p>}
                  {selectedPlugin.record.manifest.mcpServers && <p className="m-0 text-ui text-[var(--text-secondary)]">MCP declarations at {selectedPlugin.record.manifest.mcpServers}</p>}
                  {selectedPlugin.record.manifest.agents && <p className="m-0 text-ui text-[var(--text-secondary)]">Agent declarations at {selectedPlugin.record.manifest.agents}</p>}
                  {!snapshot?.entries.some((entry) => entry.ownerPluginId === selectedPlugin.id) && !selectedPlugin.record.manifest.hooks && !selectedPlugin.record.manifest.mcpServers && !selectedPlugin.record.manifest.agents && (
                    <p className="m-0 text-ui text-[var(--text-muted)]">No registered contributions.</p>
                  )}
                  </div>
                </details>
                </div>
              <details className="mt-4 rounded-panel border border-[var(--glass-border)] bg-[var(--bg-raised)] p-3">
                <summary className="cursor-pointer text-ui font-medium">Technical details</summary>
                <div className="mt-3 grid gap-2 sm:grid-cols-2">
                  <InfoField label="Version" value={selectedPlugin.record.manifest.version} />
                  <InfoField label="Setup method" value={selectedPlugin.record.integrated ? "Integrated local folder" : "Managed copy"} />
                  <InfoField label="Source" value={copyableWorkspacePath(selectedPlugin.record.sourceUri)} breakAll />
                  <InfoField label="Source revision" value={selectedPlugin.record.sourceRevision || "Local source"} breakAll />
                  <InfoField label="Installed fingerprint (SHA-256)" value={selectedPlugin.record.digest} breakAll mono />
                </div>
                <DiagnosticList title="Import and compatibility details" items={selectedPlugin.record.diagnostics} tone="neutral" />
              </details>

              {reviewedPackages[selectedPlugin.id]?.digest.toLowerCase() === selectedPlugin.record.digest.toLowerCase() && (
                <InspectionLaunchers inspection={reviewedPackages[selectedPlugin.id]} />
              )}

              {selectedPlugin.record.manifest.alwaysOn?.scope === "user" && (
                <div className="mt-4 rounded-panel border border-[var(--glass-border)] bg-[var(--bg-raised)] p-3">
                  <label className="flex items-center justify-between gap-3 text-ui font-semibold">
                    <span>User-scope always-on instructions</span>
                    <input
                      type="checkbox"
                      role="switch"
                      aria-label={`Always-on for ${selectedPlugin.id}`}
                      checked={snapshot?.alwaysOn?.[`${selectedPlugin.id}:always-on`] ?? false}
                      disabled={busyAction !== null}
                      onChange={(event) => setAlwaysOn(selectedPlugin.id, event.target.checked, "user")}
                    />
                  </label>
                  <p className="m-0 mt-1 text-meta text-[var(--text-muted)]">Off until enabled here. This setting applies across sessions.</p>
                </div>
              )}
              {selectedPlugin.record.manifest.alwaysOn?.scope === "session" && sessionId && (
                <div className="mt-4 rounded-panel border border-[var(--glass-border)] bg-[var(--bg-raised)] p-3">
                  <label className="flex items-center justify-between gap-3 text-ui font-semibold">
                    <span>Session-scope always-on instructions</span>
                    <input
                      type="checkbox"
                      role="switch"
                      aria-label={`Always-on for ${selectedPlugin.id} in this session`}
                      checked={snapshot?.alwaysOn?.[`${selectedPlugin.id}:always-on:${sessionId}`] ?? snapshot?.alwaysOn?.[`${selectedPlugin.id}:always-on`] ?? false}
                      disabled={busyAction !== null}
                      onChange={(event) => setAlwaysOn(selectedPlugin.id, event.target.checked, "session")}
                    />
                  </label>
                  <p className="m-0 mt-1 text-meta text-[var(--text-muted)]">Off until enabled for this session. It overrides the user-scope setting here.</p>
                </div>
              )}
              {selectedPlugin.record.manifest.alwaysOn?.scope === "session" && !sessionId && (
                <p className="m-0 mt-4 text-meta text-[var(--text-muted)]">Session-scoped control requires an active session.</p>
              )}

              {selectedPlugin.record.manifest.hooks && (
              <details className="mt-4 rounded-panel border border-[var(--glass-border)] bg-[var(--bg-raised)] p-3">
                <summary className="cursor-pointer text-ui font-medium">Advanced hook permissions</summary>
                <p className="m-0 mt-2 text-ui text-[var(--text-secondary)]">Automatic actions need your approval before they can run. Normal Code Dweller permissions still apply.</p>
                    <div className="mt-2">
                      <ActionButton disabled={busyAction !== null} onClick={() => reviewInstalledHooks(selectedPlugin.id)} aria-label={`Review installed hooks for ${selectedPlugin.id}`}>
                        Review installed hooks
                      </ActionButton>
                    </div>
                    {reviewedHooks[selectedPlugin.id]?.length === 0 && <p className="mt-2 text-ui text-[var(--text-muted)]">No hook declarations in the installed package.</p>}
                    {reviewedHooks[selectedPlugin.id]?.map((review) => (
                      <article key={review.hook.id} className="mt-2 rounded-panel border border-[var(--glass-border-hi)] p-2.5" aria-label={`Installed hook ${review.hook.id}`}>
                        <div className="text-ui font-semibold">{review.hook.id} · {review.hook.event} · {review.hook.type}</div>
                        {review.hook.matcher && <p className="mt-1 break-all text-meta">Matcher: {redactSensitiveText(review.hook.matcher)}</p>}
                        {review.hook.type === "process" && (
                          <>
                            <code className="mt-1 block break-all text-meta">{displayArgv(review.hook.command ?? [])}</code>
                            <p className="mt-1 text-meta">Timeout: {review.hook.timeoutMs} ms · Allowed environment variable names: {review.hook.envAllowlist?.join(", ") || "none"}</p>
                            <p className="mt-1 break-all text-meta">Hook content SHA-256: {review.digest}</p>
                            <p className="mt-1 text-ui" role="status">{review.approved ? "Exact-content approval active" : "Execution blocked: exact-content approval required"}</p>
                            <ActionButton disabled={busyAction !== null} tone={review.approved ? "danger" : "accent"}
                              aria-label={`${review.approved ? "Revoke" : "Approve"} executable hook ${review.hook.id}`}
                              onClick={() => setHookApproval(selectedPlugin.id, review, !review.approved)}>
                              {review.approved ? "Revoke approval" : "Approve this exact hook"}
                            </ActionButton>
                          </>
                        )}
                        {review.hook.type === "inject" && <pre className="mt-1 max-h-32 overflow-auto whitespace-pre-wrap break-words text-meta">{redactSensitiveText(review.hook.content ?? "")}</pre>}
                        {review.hook.type === "notify" && <p className="mt-1 text-meta">Notification only; no executable permission.</p>}
                      </article>
                    ))}
              </details>
              )}

              <details className="mt-3 rounded-panel border border-[var(--glass-border)] bg-[var(--bg-raised)] p-3" aria-live="polite" open={verificationById[selectedPlugin.id] ? !verificationById[selectedPlugin.id].verified : undefined}>
                <summary className="cursor-pointer text-ui font-semibold">Verification details{verificationById[selectedPlugin.id]?.verified ? " · passed" : verificationById[selectedPlugin.id] ? " · needs attention" : ""}</summary>
                {verificationById[selectedPlugin.id] ? (
                  <>
                    <p className={`m-0 mt-1 text-ui font-semibold ${verificationById[selectedPlugin.id].verified ? "text-[var(--status-green)]" : "text-[var(--status-red)]"}`}>
                      {verificationById[selectedPlugin.id].verified ? "Verified" : "Verification failed"}
                    </p>
                    <p className="m-0 mt-1 break-all text-meta text-[var(--text-muted)]">Expected: {verificationById[selectedPlugin.id].expectedDigest}<br />Actual: {verificationById[selectedPlugin.id].actualDigest ?? "unavailable"}</p>
                    {verificationById[selectedPlugin.id].diagnostics.map((diagnostic, index) => <p key={`verification-${index}`} className="m-0 mt-1 text-meta text-[var(--status-amber)]">{diagnostic}</p>)}
                  </>
                ) : <p className="m-0 mt-1 text-meta text-[var(--text-muted)]">No verification result is available in this panel yet.</p>}
              </details>
            </section>
          ) : !candidate ? (
            <div className="flex min-h-56 items-center justify-center rounded-surface border border-dashed border-[var(--glass-border-hi)] p-6 text-center text-ui text-[var(--text-muted)]">
              {loading ? "Loading extension registry…" : "Inspect a package or select an installed plugin to see its details."}
            </div>
          ) : null}
        </main>
      </div>
    </section>
  );
}

function InspectionLaunchers({ inspection }: { inspection: ExtensionInspection }) {
  return (
    <div className="mt-3 rounded-panel border border-[var(--glass-border)] bg-[var(--bg-raised)] p-3">
      <h4 className="m-0 text-ui font-semibold">Hook and MCP review</h4>
      {inspection.hooks.length === 0 && inspection.mcpServers.length === 0 && (
        <p className="m-0 mt-1 text-meta text-[var(--text-muted)]">No hooks or MCP launchers declared.</p>
      )}
      {inspection.hooks.map((hook) => (
        <article key={hook.id} className="mt-2 rounded-panel border border-[var(--glass-border)] p-2.5">
          <div className="flex flex-wrap items-center gap-2 text-ui font-semibold">
            <span>{hook.id}</span><span className="text-meta text-[var(--text-muted)]">{hook.event} · {hook.type}</span>
          </div>
          {hook.matcher && <p className="m-0 mt-1 text-meta text-[var(--text-muted)]">Matcher: {redactSensitiveText(hook.matcher)}</p>}
          {hook.type === "process" ? (
            <>
              <code className="mt-1 block break-all text-meta text-[var(--text-primary)]">{displayArgv(hook.command ?? [])}</code>
              <p className="m-0 mt-1 text-meta text-[var(--text-secondary)]">
                Timeout: {hook.timeoutMs ?? "backend default"} ms · Environment allowlist: {hook.envAllowlist?.join(", ") || "none"} (names only)
              </p>
              <p className="m-0 mt-1 text-meta font-semibold text-[var(--status-amber)]">Separate exact-content approval required before this process hook can run.</p>
            </>
          ) : hook.type === "inject" ? (
            <pre className="m-0 mt-1 max-h-32 overflow-auto whitespace-pre-wrap break-words text-meta text-[var(--text-secondary)]">{redactSensitiveText(hook.content ?? "")}</pre>
          ) : <p className="m-0 mt-1 text-meta text-[var(--text-secondary)]">Notification hook; it launches no process.</p>}
        </article>
      ))}
      {inspection.mcpServers.map((server) => (
        <article key={server.id} className="mt-2 rounded-panel border border-[var(--glass-border)] p-2.5">
          <div className="flex flex-wrap items-center gap-2 text-ui font-semibold">
            <span>{server.name}</span><span className="text-meta text-[var(--text-muted)]">{server.transport} · {server.id}</span>
          </div>
          {server.transport === "stdio" ? (
            <code className="mt-1 block break-all text-meta text-[var(--text-primary)]">{displayArgv([server.command, ...server.args].filter(Boolean))}</code>
          ) : (
            <code className="mt-1 block break-all text-meta text-[var(--text-primary)]">{redactSensitiveText(server.url)}</code>
          )}
          <p className="m-0 mt-1 text-meta text-[var(--text-secondary)]">
            Enabled by default: {server.enabledByDefault ? "yes" : "no"} · Environment variable names: {server.environmentVariables.join(", ") || "none"}
          </p>
        </article>
      ))}
    </div>
  );
}

function InfoField({ label, value, breakAll = false, mono = false }: { label: string; value: string; breakAll?: boolean; mono?: boolean }) {
  return (
    <div className="min-w-0 rounded-panel border border-[var(--glass-border)] bg-[var(--bg-raised)] p-2.5">
      <div className="text-meta font-semibold text-[var(--text-muted)]">{label}</div>
      <div className={`mt-1 text-ui text-[var(--text-secondary)] ${breakAll ? "break-all" : "break-words"} ${mono ? "font-mono text-meta" : ""}`}>{value}</div>
    </div>
  );
}

function DiagnosticList({ title, items, tone = "warning" }: { title: string; items: string[]; tone?: "warning" | "danger" | "neutral" }) {
  if (!items.length) return null;
  const color = tone === "danger" ? "var(--status-red)" : tone === "neutral" ? "var(--text-muted)" : "var(--status-amber)";
  return (
    <div className="mt-2" style={{ color }}>
      <div className="text-meta font-semibold">{title}</div>
      <ul className="m-0 mt-1 flex flex-col gap-1 pl-5 text-ui">
        {items.map((item, index) => <li key={`${title}-${index}`}>{item}</li>)}
      </ul>
    </div>
  );
}
