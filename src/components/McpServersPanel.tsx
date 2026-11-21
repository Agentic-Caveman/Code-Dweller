import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { ReactNode } from "react";
import { listen } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import { Plug, RefreshCw, Trash2 } from "lucide-react";
import parallelSymbol from "../assets/parallel-symbol.svg";
import {
  MCP_STATE_EVENT,
  MCP_OAUTH_EVENT,
  mcpConnect,
  mcpDisconnect,
  mcpGetState,
  mcpPreflight,
  mcpRemoveServer,
  mcpSetEnabled,
  mcpUpsertServer,
  mcpOAuthStart,
  mcpOAuthStatus,
  mcpOAuthDisconnect,
  type McpInstallSuggestion,
  type McpPreflightReport,
  type McpServerSnapshot,
  type McpTransport,
} from "../ipc/mcp";
import { consoleStart, consoleStateSnapshot, consoleSubmitCommand } from "../ipc/console";
import { toneAlpha, toneVar, type Tone } from "./ui/tones";
import { Dropdown } from "./ui/Dropdown";
import { describeError } from "../lib/describeError";
import { previewMcpImport, type McpImportCandidate } from "../ipc/mcpImport";

function SmallButton({
  children,
  tone = "accent",
  filled = false,
  disabled = false,
  onClick,
}: {
  children: ReactNode;
  tone?: Tone;
  filled?: boolean;
  disabled?: boolean;
  onClick?: () => void;
}) {
  return (
    <button
      type="button"
      disabled={disabled}
      onClick={onClick}
      className="rounded-panel border px-3 py-1.5 text-ui font-semibold transition disabled:cursor-not-allowed disabled:opacity-50"
      style={{
        borderColor: toneAlpha(tone, 0.34),
        color: filled ? "var(--bg-base)" : toneVar[tone],
        background: filled ? toneVar[tone] : toneAlpha(tone, 0.08),
      }}
    >
      {children}
    </button>
  );
}

function statusTone(snapshot: McpServerSnapshot): Tone {
  if (snapshot.status === "connected") return "green";
  if (snapshot.status === "connecting") return "amber";
  if (snapshot.status === "error") return "red";
  return "muted";
}

function statusLabel(snapshot: McpServerSnapshot): string {
  if (snapshot.status === "connected") {
    return `Connected · ${snapshot.tools.length} tool${snapshot.tools.length === 1 ? "" : "s"}`;
  }
  if (snapshot.status === "connecting") return "Connecting";
  if (snapshot.status === "idle") return `Sleeping · ${snapshot.tools.length} cached tools`;
  if (snapshot.status === "error") return "Error";
  return snapshot.config.enabled ? "Disconnected" : "Disabled";
}

interface FormState {
  id: string;
  name: string;
  transport: McpTransport;
  command: string;
  url: string;
  envText: string;
}

const EMPTY_FORM: FormState = { id: "", name: "", transport: "stdio", command: "", url: "", envText: "" };

const PARALLEL_MCP_URL = "https://search.parallel.ai/mcp";
const PARALLEL_INFO_URL = "https://parallel.ai/mcp";

function isParallelSearchServer(snapshot: McpServerSnapshot): boolean {
  return snapshot.config.transport === "http" &&
    snapshot.config.url.trim().replace(/\/+$/, "") === PARALLEL_MCP_URL;
}

function parseEnvText(text: string): Record<string, string> {
  const env: Record<string, string> = {};
  for (const line of text.split("\n")) {
    const trimmed = line.trim();
    if (!trimmed || trimmed.startsWith("#")) continue;
    const eq = trimmed.indexOf("=");
    if (eq <= 0) continue;
    env[trimmed.slice(0, eq).trim()] = trimmed.slice(eq + 1).trim();
  }
  return env;
}

function envToText(env: Record<string, string>): string {
  return Object.entries(env)
    .map(([key, value]) => `${key}=${value}`)
    .join("\n");
}

/** Poll the built-in console for the exit of a submitted command. */
async function waitForConsoleExit(commandId: string, timeoutMs = 10 * 60 * 1000): Promise<number | null> {
  const startedAt = Date.now();
  while (Date.now() - startedAt < timeoutMs) {
    await new Promise((resolve) => setTimeout(resolve, 2000));
    try {
      const state = await consoleStateSnapshot();
      const record = state.commands.find((entry) => entry.id === commandId);
      if (record && record.exitCode !== null) return record.exitCode;
    } catch {
      // Console not available; keep waiting.
    }
  }
  return null;
}

function PreflightCard({
  report,
  installBusy,
  onInstall,
}: {
  report: McpPreflightReport;
  installBusy: boolean;
  onInstall: (suggestion: McpInstallSuggestion) => void;
}) {
  const tone: Tone = report.found ? "green" : "amber";
  return (
    <div
      data-mcp-preflight={report.found ? "ok" : "missing"}
      className="mt-2 rounded-panel border p-2.5 text-ui leading-5"
      style={{ borderColor: toneAlpha(tone, 0.34), background: toneAlpha(tone, 0.06), color: "var(--text-secondary)" }}
    >
      <span className="mono text-meta font-semibold uppercase tracking-[1px]" style={{ color: toneVar[tone] }}>
        {report.found ? "Runtime found" : "Runtime missing"}
      </span>
      <p className="m-0 mt-1">{report.note}</p>
      {!report.found && report.install && (
        <div className="mt-2 flex flex-wrap items-center gap-2">
          <SmallButton tone="amber" filled disabled={installBusy} onClick={() => onInstall(report.install as McpInstallSuggestion)}>
            {installBusy ? "Installing in console..." : report.install.label}
          </SmallButton>
          <span className="mono text-meta text-[var(--text-muted)]">runs visibly in the built-in console</span>
        </div>
      )}
    </div>
  );
}

function McpOAuthControls({ serverId, enabled }: { serverId: string; enabled: boolean }) {
  const [clientId, setClientId] = useState("");
  const [scope, setScope] = useState("");
  const [authenticated, setAuthenticated] = useState(false);
  const [pending, setPending] = useState(false);
  const [busy, setBusy] = useState(false);
  const [expanded, setExpanded] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let active = true;
    void mcpOAuthStatus(serverId).then((state) => { if (active) setAuthenticated(state.connected); }).catch(() => {});
    const unlisten = listen<{serverId: string; status: string; error?: string}>(MCP_OAUTH_EVENT, (event) => {
      if (event.payload.serverId !== serverId || !active) return;
      setPending(false);
      setAuthenticated(event.payload.status === "connected");
      if (event.payload.error) setError(event.payload.error);
    });
    return () => { active = false; void unlisten.then((stop) => stop()); };
  }, [serverId]);

  const signIn = async () => {
    setBusy(true); setError(null);
    try {
      const { authorizationUrl } = await mcpOAuthStart(serverId, clientId, scope);
      setPending(true);
      await openUrl(authorizationUrl);
    } catch (reason) { setPending(false); setError(describeError(reason)); }
    finally { setBusy(false); }
  };

  const signOut = async () => {
    setBusy(true); setError(null);
    try { await mcpOAuthDisconnect(serverId); setAuthenticated(false); setPending(false); }
    catch (reason) { setError(describeError(reason)); }
    finally { setBusy(false); }
  };

  return (
    <div className="mt-2 text-ui" data-mcp-oauth={serverId}>
      <div className="flex flex-wrap items-center gap-2">
        <SmallButton tone="muted" disabled={busy} onClick={() => setExpanded(!expanded)}>
          {authenticated ? "OAuth connected" : "OAuth sign-in"}
        </SmallButton>
        {pending && <span className="text-[var(--text-muted)]">Complete sign-in in your browser</span>}
      </div>
      {expanded && (
        <div className="mt-2 rounded-panel border border-[var(--border)] p-2">
          <p className="m-0 text-[var(--text-secondary)]">
            {authenticated ? "OAuth credentials are secured in the OS credential store." :
              "OAuth uses protected-resource discovery and PKCE. Leave client ID blank for dynamic registration; enter a pre-registered public client ID if required."}
          </p>
          {!authenticated ? (
            <>
              <input className="mt-2 w-full rounded-control border border-[var(--border)] bg-transparent px-2 py-1" value={clientId}
                onChange={(event) => setClientId(event.target.value)} placeholder="Optional registered OAuth client ID" aria-label="OAuth client ID" />
              <input className="mt-2 w-full rounded-control border border-[var(--border)] bg-transparent px-2 py-1" value={scope}
                onChange={(event) => setScope(event.target.value)} placeholder="Optional scopes, separated by spaces" aria-label="OAuth scopes" />
              <div className="mt-2"><SmallButton tone="green" disabled={busy || !enabled || pending} onClick={() => void signIn()}>
                {busy ? "Preparing..." : "Authorize in browser"}
              </SmallButton></div>
            </>
          ) : (
            <div className="mt-2"><SmallButton tone="red" disabled={busy} onClick={() => void signOut()}>Sign out</SmallButton></div>
          )}
          {error && <p className="mt-2 text-[var(--status-amber)]" role="alert">{error}</p>}
        </div>
      )}
    </div>
  );
}

export function McpServersSection() {
  const [servers, setServers] = useState<McpServerSnapshot[]>([]);
  const parallelServer = servers.find((server) => server.config.id === "parallel-search" && isParallelSearchServer(server))
    ?? servers.find(isParallelSearchServer);
  const otherServers = servers.filter((server) => server.config.id !== parallelServer?.config.id);
  const parallelIdTaken = !parallelServer && servers.some((server) => server.config.id === "parallel-search");
  const [form, setForm] = useState<FormState>(EMPTY_FORM);
  const [formOpen, setFormOpen] = useState(false);
  const [importOpen, setImportOpen] = useState(false);
  const [importText, setImportText] = useState("");
  const [importCandidates, setImportCandidates] = useState<McpImportCandidate[]>([]);
  const [formPreflight, setFormPreflight] = useState<McpPreflightReport | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [installBusy, setInstallBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const preflightTimer = useRef<number | null>(null);

  useEffect(() => {
    let disposed = false;
    void mcpGetState()
      .then((state) => {
        if (!disposed) setServers(state);
      })
      .catch(() => {});
    const unlistenPromise = listen<McpServerSnapshot[]>(MCP_STATE_EVENT, (event) => {
      setServers(event.payload);
    });
    return () => {
      disposed = true;
      void unlistenPromise.then((unlisten) => unlisten());
    };
  }, []);

  // Add-time preflight: check the runtime as soon as the user types a stdio
  // command, so the install affordance appears before save — not after a
  // mysterious spawn failure.
  const scheduleFormPreflight = useCallback((command: string) => {
    if (preflightTimer.current !== null) window.clearTimeout(preflightTimer.current);
    if (!command.trim()) {
      setFormPreflight(null);
      return;
    }
    preflightTimer.current = window.setTimeout(() => {
      void mcpPreflight(command)
        .then(setFormPreflight)
        .catch(() => setFormPreflight(null));
    }, 450);
  }, []);

  const runAction = useCallback(async (id: string, action: () => Promise<McpServerSnapshot[]>) => {
    setBusyId(id);
    setError(null);
    try {
      setServers(await action());
    } catch (actionError) {
      setError(describeError(actionError));
    } finally {
      setBusyId(null);
    }
  }, []);

  // One-click runtime install: submit winget to the visible built-in console,
  // wait for exit 0, then re-run the preflight (the backend re-reads PATH from
  // the registry, so a fresh install is seen without an app relaunch) and
  // reconnect any server that was blocked on the missing runtime.
  const handleInstall = useCallback(
    async (suggestion: McpInstallSuggestion, recheckCommand: string, reconnectId?: string) => {
      setInstallBusy(true);
      setError(null);
      try {
        await consoleStart();
        const record = await consoleSubmitCommand({ command: suggestion.consoleCommand });
        const exitCode = await waitForConsoleExit(record.id);
        if (exitCode === 0) {
          const report = await mcpPreflight(recheckCommand);
          setFormPreflight(report);
          if (report.found && reconnectId) {
            setServers(await mcpConnect(reconnectId));
          }
        } else {
          setError(
            exitCode === null
              ? "Install did not finish; check the built-in console output."
              : `Install exited with code ${exitCode}; check the built-in console output.`,
          );
        }
      } catch (installError) {
        setError(describeError(installError));
      } finally {
        setInstallBusy(false);
      }
    },
    [],
  );

  const handleSave = useCallback(async () => {
    setError(null);
    try {
      const state = await mcpUpsertServer({
        id: form.id,
        name: form.name,
        transport: form.transport,
        command: form.transport === "stdio" ? form.command : "",
        args: [],
        env: parseEnvText(form.envText),
        url: form.transport === "http" ? form.url : "",
        enabled: true,
      });
      setServers(state);
      setForm(EMPTY_FORM);
      setFormPreflight(null);
      setFormOpen(false);
    } catch (saveError) {
      setError(describeError(saveError));
    }
  }, [form]);

  const handleImport = useCallback(async () => {
    setBusyId("mcp-import");
    setError(null);
    let imported = 0;
    try {
      for (const candidate of importCandidates) {
        // Generate a new identifier rather than risk overwriting an existing
        // user-owned or plugin-owned MCP server with the same display name.
        const id = `import-${crypto.randomUUID().replace(/-/g, "")}`;
        setServers(await mcpUpsertServer({ ...candidate.input, id, enabled: false, env: {} }));
        imported += 1;
      }
      setImportCandidates([]);
      setImportOpen(false);
    } catch (importError) {
      setError(`Imported ${imported} of ${importCandidates.length} servers. ${describeError(importError)}`);
      setImportCandidates((items) => items.slice(imported));
    } finally {
      setBusyId(null);
    }
  }, [importCandidates]);

  // The official hosted endpoint needs no local installation or API key.
  // This is opt-in and goes through the same MCP registration/permission path
  // as a manually entered server; Code Dweller hosts no Parallel binaries.
  const addParallelSearch = useCallback(() => {
    void runAction("parallel-search", () => mcpUpsertServer({
      id: "parallel-search",
      name: "Parallel Search",
      transport: "http",
      command: "",
      args: [],
      env: {},
      url: PARALLEL_MCP_URL,
      enabled: true,
    }));
  }, [runAction]);

  const handleEdit = useCallback((snapshot: McpServerSnapshot) => {
    const { config } = snapshot;
    setForm({
      id: config.id,
      name: config.name,
      transport: config.transport,
      command: [config.command, ...config.args].filter(Boolean).join(" "),
      url: config.url,
      envText: envToText(config.env),
    });
    setFormPreflight(snapshot.preflight);
    setFormOpen(true);
  }, []);

  const saveDisabled = useMemo(() => {
    if (!form.name.trim()) return true;
    if (form.transport === "stdio") return !form.command.trim();
    return !form.url.trim();
  }, [form]);

  const inputClass =
    "w-full rounded-panel border border-[var(--border)] bg-[rgba(14,14,16,0.6)] px-2.5 py-1.5 text-body text-[var(--text-primary)] outline-none focus:border-[var(--accent)]";

  return (
    <div className="flex min-w-0 flex-col gap-3" data-mcp-section>
      <div className="flex items-center justify-between">
        <span className="mono text-meta font-semibold uppercase tracking-[1.3px]" style={{ color: toneVar.accent }}>
          MCP Servers
        </span>
        <div className="flex flex-wrap gap-2">
          <SmallButton tone="muted" onClick={() => { setImportOpen((open) => !open); setImportCandidates([]); setImportText(""); }}>
            {importOpen ? "Close Import" : "Import JSON"}
          </SmallButton>
          <SmallButton tone="accent" onClick={() => {
            setForm(EMPTY_FORM);
            setFormPreflight(null);
            setFormOpen((open) => !open);
          }}>
            {formOpen ? "Close" : "Add Server"}
          </SmallButton>
        </div>
      </div>
      {error && (
        <div className="text-ui font-semibold text-[var(--status-amber)]" data-mcp-error>
          {error}
        </div>
      )}
      {importOpen && (
        <article className="rounded-surface border border-[var(--glass-border)] bg-[rgba(22,22,25,0.42)] p-4" data-mcp-import>
          <h3 className="m-0 text-subhead font-semibold">Import MCP client configuration</h3>
          <p className="mt-1 text-ui text-[var(--text-secondary)]">
            Paste a Claude, Cursor, or compatible JSON configuration containing mcpServers or servers.
            Review before importing. Servers are saved disabled. Environment variables and headers are excluded;
            inspect command arguments and URLs for embedded credentials before importing.
          </p>
          {importCandidates.length === 0 ? (
            <>
              <textarea className={`${inputClass} mono mt-2 min-h-[90px] resize-y`} value={importText}
                placeholder={'{"mcpServers": {"docs": {"command": "bunx", "args": ["my-mcp-server"]}}}'}
                onChange={(event) => setImportText(event.target.value)} />
              <div className="mt-2 flex justify-end">
                <SmallButton tone="accent" disabled={!importText.trim()} onClick={() => {
                  try {
                    setImportCandidates(previewMcpImport(importText));
                    setImportText("");
                    setError(null);
                  } catch (error) { setError(describeError(error)); }
                }}>Preview Import</SmallButton>
              </div>
            </>
          ) : (
            <>
              <div className="mt-3 space-y-2">
                {importCandidates.map((candidate, index) => (
                  <div key={`${candidate.sourceName}-${index}`} className="rounded-panel border border-[var(--border)] p-2 text-ui">
                    <div className="font-semibold">{candidate.sourceName} · {candidate.input.transport}</div>
                    <div className="mono break-all text-[var(--text-muted)]">{candidate.input.url || [candidate.input.command, ...candidate.input.args].join(" ")}</div>
                    {candidate.omittedCredentials.length > 0 && (
                      <div className="text-[var(--status-amber)]">Credentials excluded: {candidate.omittedCredentials.join(", ")}. Configure them separately before enabling.</div>
                    )}
                  </div>
                ))}
              </div>
              <div className="mt-3 flex justify-end gap-2">
                <SmallButton tone="muted" onClick={() => setImportCandidates([])}>Back</SmallButton>
                <SmallButton tone="green" filled disabled={busyId !== null} onClick={() => void handleImport()}>
                  {busyId === "mcp-import" ? "Importing..." : `Import ${importCandidates.length} Disabled`}
                </SmallButton>
              </div>
            </>
          )}
        </article>
      )}
      {formOpen && (
        <article className="rounded-surface border border-[var(--glass-border)] bg-[rgba(22,22,25,0.42)] p-4" data-mcp-form>
          <div className="grid grid-cols-[minmax(0,1fr)_130px] gap-2">
            <input
              className={inputClass}
              placeholder="Server name (e.g. Filesystem)"
              value={form.name}
              onChange={(event) => {
                const name = event.target.value;
                setForm((prev) => ({ ...prev, name }));
              }}
            />
            <Dropdown
              className="w-full"
              triggerClassName="text-body"
              value={form.transport}
              onChange={(value) => setForm((prev) => ({ ...prev, transport: value as McpTransport }))}
              options={[
                { value: "stdio", label: "stdio" },
                { value: "http", label: "http" },
              ]}
            />
          </div>
          {form.transport === "stdio" ? (
            <input
              className={`${inputClass} mono mt-2`}
              placeholder="Command (e.g. npx -y @modelcontextprotocol/server-filesystem E:\projects)"
              value={form.command}
              onChange={(event) => {
                const command = event.target.value;
                setForm((prev) => ({ ...prev, command }));
                scheduleFormPreflight(command);
              }}
            />
          ) : (
            <input
              className={`${inputClass} mono mt-2`}
              placeholder="URL (e.g. https://example.com/mcp)"
              value={form.url}
              onChange={(event) => {
                const url = event.target.value;
                setForm((prev) => ({ ...prev, url }));
              }}
            />
          )}
          <textarea
            className={`${inputClass} mono mt-2 min-h-[54px] resize-y`}
            placeholder={"Environment variables, one per line:\nAPI_KEY=..."}
            value={form.envText}
            onChange={(event) => {
              const envText = event.target.value;
              setForm((prev) => ({ ...prev, envText }));
            }}
          />
          {form.transport === "stdio" && formPreflight && (
            <PreflightCard
              report={formPreflight}
              installBusy={installBusy}
              onInstall={(suggestion) => void handleInstall(suggestion, form.command)}
            />
          )}
          <div className="mt-3 flex justify-end gap-2">
            <SmallButton tone="green" filled disabled={saveDisabled} onClick={() => void handleSave()}>
              {form.id ? "Save & Reconnect" : "Add & Connect"}
            </SmallButton>
          </div>
        </article>
      )}
      <article
        className="rounded-surface border border-[var(--glass-border)] bg-[rgba(22,22,25,0.42)] p-4"
        data-parallel-integration-card
        data-parallel-status={parallelServer?.status ?? "not-configured"}
      >
        <div className="flex flex-wrap items-start gap-3">
          <div className="flex h-10 w-10 shrink-0 items-center justify-center rounded-panel border border-[var(--border)] bg-[rgba(16,16,18,0.55)]">
            <img src={parallelSymbol} alt="Parallel logo" width={28} height={28} />
          </div>
          <div className="min-w-0 flex-[1_1_300px]">
            <h3 className="m-0 text-subhead font-semibold text-[var(--text-primary)]">Parallel AI</h3>
            <p className="m-0 mt-0.5 text-ui font-semibold text-[var(--text-secondary)]">Web Search & Page Reading</p>
            <div className="mono mt-1 text-meta" style={{ color: parallelServer ? toneVar[statusTone(parallelServer)] : toneVar.muted }}>
              {parallelServer ? statusLabel(parallelServer) : "Not connected"}
              {" · Hosted service"}
            </div>
            <p className="m-0 mt-2 text-body leading-5 text-[var(--text-secondary)]">
              Give your agents up-to-date web search results with source links, and let them read the contents of web pages. No local installation or API key needed for basic access.
            </p>
            <div className="mt-3 flex flex-wrap items-center gap-1.5">
              <span className="rounded-control border border-[var(--border)] px-2 py-1 text-meta text-[var(--text-secondary)]">Web search</span>
              <span className="rounded-control border border-[var(--border)] px-2 py-1 text-meta text-[var(--text-secondary)]">Read pages</span>
              <span className="text-meta text-[var(--text-muted)]">Free access has usage limits</span>
            </div>
            <div className="mt-2 flex flex-wrap items-center gap-3 text-meta">
              <button type="button" className="text-[var(--text-secondary)] underline decoration-[var(--border)] underline-offset-2 hover:text-[var(--text-primary)]"
                onClick={() => void openUrl(PARALLEL_INFO_URL).catch((err) => setError(describeError(err)))}>
                About Parallel Search
              </button>
              <span className="text-[var(--text-muted)]">Provided by Parallel · Uses MCP automatically</span>
            </div>
            {parallelServer?.error && (
              <p className="m-0 mt-2 text-ui leading-5 text-[var(--status-amber)]" data-parallel-error>{parallelServer.error}</p>
            )}
            {parallelServer && <McpOAuthControls key={`${parallelServer.config.id}:${parallelServer.config.url}`} serverId={parallelServer.config.id} enabled={parallelServer.config.enabled} />}
            {parallelIdTaken && (
              <p className="m-0 mt-2 text-ui leading-5 text-[var(--status-amber)]">
                An unrelated server already uses this connection ID. Edit that server's ID before connecting Parallel.
              </p>
            )}
          </div>
          <div className="flex shrink-0 flex-col items-end gap-2">
            {!parallelServer ? (
              <SmallButton tone="green" filled disabled={busyId !== null || parallelIdTaken} onClick={addParallelSearch}>
                {busyId === "parallel-search" ? "Connecting..." : "Connect"}
              </SmallButton>
            ) : parallelServer.status === "connected" ? (
              <SmallButton tone="red" disabled={busyId !== null} onClick={() => void runAction(parallelServer.config.id, () => mcpDisconnect(parallelServer.config.id))}>
                Disconnect
              </SmallButton>
            ) : !parallelServer.config.enabled ? (
              <SmallButton tone="green" disabled={busyId !== null} onClick={() => void runAction(parallelServer.config.id, () => mcpSetEnabled(parallelServer.config.id, true))}>
                Enable
              </SmallButton>
            ) : (
              <SmallButton tone="green" filled disabled={busyId !== null || parallelServer.status === "connecting"}
                onClick={() => void runAction(parallelServer.config.id, () => mcpConnect(parallelServer.config.id))}>
                {busyId === parallelServer.config.id || parallelServer.status === "connecting" ? "Connecting..." : parallelServer.status === "error" ? "Retry" : "Connect"}
              </SmallButton>
            )}
            {parallelServer && (
              <SmallButton tone="muted" disabled={busyId !== null} onClick={() => void runAction(parallelServer.config.id, () => mcpRemoveServer(parallelServer.config.id))}>
                Remove
              </SmallButton>
            )}
          </div>
        </div>
      </article>
      {otherServers.length > 0 && (
        <div className="mono mt-2 text-meta font-semibold uppercase tracking-[1.3px] text-[var(--text-muted)]">Other MCP Servers</div>
      )}
      {otherServers.map((snapshot) => {
          const tone = statusTone(snapshot);
          const busy = busyId === snapshot.config.id;
          return (
            <article
              key={snapshot.config.id}
              data-mcp-server={snapshot.config.id}
              data-mcp-status={snapshot.status}
              className="rounded-surface border border-[var(--glass-border)] bg-[rgba(22,22,25,0.42)] p-4"
            >
              <div className="flex items-start gap-3">
                <div
                  className="flex h-10 w-10 shrink-0 items-center justify-center rounded-panel border"
                  style={{ borderColor: toneAlpha(tone, 0.42), background: toneAlpha(tone, 0.12), color: toneVar[tone] }}
                >
                  <Plug size={15} />
                </div>
                <div className="min-w-0 flex-1">
                  <h3 className="m-0 truncate text-subhead font-semibold text-[var(--text-primary)]">{snapshot.config.name}</h3>
                  <div className="mono mt-1 text-meta" style={{ color: toneVar[tone] }}>
                    {statusLabel(snapshot)} · {snapshot.config.transport}
                    {snapshot.serverInfo ? ` · ${snapshot.serverInfo}` : ""}
                  </div>
                  <p className="m-0 mt-2 truncate text-ui leading-5 text-[var(--text-secondary)] mono">
                    {snapshot.config.transport === "stdio"
                      ? [snapshot.config.command, ...snapshot.config.args].filter(Boolean).join(" ")
                      : snapshot.config.url}
                  </p>
                  {snapshot.error && (
                    <p className="m-0 mt-1 text-ui leading-5 text-[var(--status-amber)]" data-mcp-server-error>
                      {snapshot.error}
                    </p>
                  )}
                  {snapshot.config.transport === "http" && <McpOAuthControls key={`${snapshot.config.id}:${snapshot.config.url}`} serverId={snapshot.config.id} enabled={snapshot.config.enabled} />}
                  {snapshot.preflight && !snapshot.preflight.found && (
                    <PreflightCard
                      report={snapshot.preflight}
                      installBusy={installBusy}
                      onInstall={(suggestion) =>
                        void handleInstall(
                          suggestion,
                          [snapshot.config.command, ...snapshot.config.args].filter(Boolean).join(" "),
                          snapshot.config.id,
                        )
                      }
                    />
                  )}
                  {snapshot.tools.length > 0 && (
                    <div className="mt-2 flex flex-wrap gap-1">
                      {snapshot.tools.slice(0, 8).map((tool) => (
                        <span
                          key={tool.fullName}
                          title={tool.description}
                          className="mono rounded-control border border-[var(--border)] px-2 py-1 text-meta text-[var(--text-secondary)]"
                        >
                          {tool.name}
                        </span>
                      ))}
                      {snapshot.tools.length > 8 && (
                        <span className="mono px-1 py-1 text-meta text-[var(--text-muted)]">
                          +{snapshot.tools.length - 8} more
                        </span>
                      )}
                    </div>
                  )}
                </div>
                <div className="flex shrink-0 flex-col items-end gap-1.5">
                  {snapshot.status === "connected" ? (
                    <SmallButton tone="red" disabled={busy} onClick={() => void runAction(snapshot.config.id, () => mcpDisconnect(snapshot.config.id))}>
                      Disconnect
                    </SmallButton>
                  ) : (
                    <SmallButton
                      tone="green"
                      disabled={busy || snapshot.status === "connecting"}
                      onClick={() => void runAction(snapshot.config.id, () => mcpConnect(snapshot.config.id))}
                    >
                      {busy || snapshot.status === "connecting" ? "Connecting..." : "Connect"}
                    </SmallButton>
                  )}
                  <div className="flex gap-1.5">
                    <SmallButton tone="muted" disabled={busy} onClick={() => handleEdit(snapshot)}>
                      Edit
                    </SmallButton>
                    <SmallButton
                      tone="muted"
                      disabled={busy}
                      onClick={() =>
                        void runAction(snapshot.config.id, () => mcpSetEnabled(snapshot.config.id, !snapshot.config.enabled))
                      }
                    >
                      {snapshot.config.enabled ? "Disable" : "Enable"}
                    </SmallButton>
                    <SmallButton tone="red" disabled={busy} onClick={() => void runAction(snapshot.config.id, () => mcpRemoveServer(snapshot.config.id))}>
                      <Trash2 size={11} />
                    </SmallButton>
                  </div>
                  {snapshot.status === "error" && (
                    <SmallButton tone="amber" disabled={busy} onClick={() => void runAction(snapshot.config.id, () => mcpConnect(snapshot.config.id))}>
                      <span className="flex items-center gap-1">
                        <RefreshCw size={11} /> Retry
                      </span>
                    </SmallButton>
                  )}
                </div>
              </div>
            </article>
          );
        })}
    </div>
  );
}
