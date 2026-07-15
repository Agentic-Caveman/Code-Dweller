import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { ReactNode } from "react";
import { listen } from "@tauri-apps/api/event";
import { Plug, RefreshCw, Trash2 } from "lucide-react";
import {
  MCP_STATE_EVENT,
  mcpConnect,
  mcpDisconnect,
  mcpGetState,
  mcpPreflight,
  mcpRemoveServer,
  mcpSetEnabled,
  mcpUpsertServer,
  type McpInstallSuggestion,
  type McpPreflightReport,
  type McpServerSnapshot,
  type McpTransport,
} from "../ipc/mcp";
import { consoleStart, consoleStateSnapshot, consoleSubmitCommand } from "../ipc/console";
import { toneAlpha, toneVar, type Tone } from "./ui/tones";
import { Dropdown } from "./ui/Dropdown";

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
      className="rounded-[7px] border px-3 py-1.5 text-[11px] font-semibold transition disabled:cursor-not-allowed disabled:opacity-50"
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
      className="mt-2 rounded-[8px] border p-2.5 text-[11.5px] leading-5"
      style={{ borderColor: toneAlpha(tone, 0.34), background: toneAlpha(tone, 0.06), color: "var(--text-secondary)" }}
    >
      <span className="mono text-[10px] font-semibold uppercase tracking-[1px]" style={{ color: toneVar[tone] }}>
        {report.found ? "Runtime found" : "Runtime missing"}
      </span>
      <p className="m-0 mt-1">{report.note}</p>
      {!report.found && report.install && (
        <div className="mt-2 flex flex-wrap items-center gap-2">
          <SmallButton tone="amber" filled disabled={installBusy} onClick={() => onInstall(report.install as McpInstallSuggestion)}>
            {installBusy ? "Installing in console..." : report.install.label}
          </SmallButton>
          <span className="mono text-[10px] text-[var(--text-muted)]">runs visibly in the built-in console</span>
        </div>
      )}
    </div>
  );
}

export function McpServersSection() {
  const [servers, setServers] = useState<McpServerSnapshot[]>([]);
  const [form, setForm] = useState<FormState>(EMPTY_FORM);
  const [formOpen, setFormOpen] = useState(false);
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
      setError(actionError instanceof Error ? actionError.message : String(actionError));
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
        setError(installError instanceof Error ? installError.message : String(installError));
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
      setError(saveError instanceof Error ? saveError.message : String(saveError));
    }
  }, [form]);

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
    "w-full rounded-[7px] border border-[var(--border)] bg-[rgba(14,14,16,0.6)] px-2.5 py-1.5 text-[12px] text-[var(--text-primary)] outline-none focus:border-[var(--accent)]";

  return (
    <div className="flex min-w-0 flex-col gap-3" data-mcp-section>
      <div className="flex items-center justify-between">
        <span className="mono text-[10px] font-semibold uppercase tracking-[1.3px]" style={{ color: toneVar.accent }}>
          MCP Servers
        </span>
        <SmallButton
          tone="accent"
          onClick={() => {
            setForm(EMPTY_FORM);
            setFormPreflight(null);
            setFormOpen((open) => !open);
          }}
        >
          {formOpen ? "Close" : "Add Server"}
        </SmallButton>
      </div>
      {error && (
        <div className="text-[11.5px] font-semibold text-[var(--status-amber)]" data-mcp-error>
          {error}
        </div>
      )}
      {formOpen && (
        <article className="rounded-[11px] border border-[var(--glass-border)] bg-[rgba(22,22,25,0.42)] p-4" data-mcp-form>
          <div className="grid grid-cols-[minmax(0,1fr)_130px] gap-2">
            <input
              className={inputClass}
              placeholder="Server name (e.g. Filesystem)"
              value={form.name}
              onChange={(event) => setForm((prev) => ({ ...prev, name: event.target.value }))}
            />
            <Dropdown
              className="w-full"
              triggerClassName="text-[12px]"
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
              onChange={(event) => setForm((prev) => ({ ...prev, url: event.target.value }))}
            />
          )}
          <textarea
            className={`${inputClass} mono mt-2 min-h-[54px] resize-y`}
            placeholder={"Environment variables, one per line:\nAPI_KEY=..."}
            value={form.envText}
            onChange={(event) => setForm((prev) => ({ ...prev, envText: event.target.value }))}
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
      {servers.length === 0 && !formOpen ? (
        <div
          className="rounded-[8px] border border-[var(--border)] bg-[rgba(22,22,25,0.5)] p-4 text-[12px] font-semibold text-[var(--text-secondary)]"
          data-mcp-empty-state
        >
          No MCP servers configured. Add one to give the model extra tools — servers run as local processes or remote
          endpoints you control.
        </div>
      ) : (
        servers.map((snapshot) => {
          const tone = statusTone(snapshot);
          const busy = busyId === snapshot.config.id;
          return (
            <article
              key={snapshot.config.id}
              data-mcp-server={snapshot.config.id}
              data-mcp-status={snapshot.status}
              className="rounded-[11px] border border-[var(--glass-border)] bg-[rgba(22,22,25,0.42)] p-4"
            >
              <div className="flex items-start gap-3">
                <div
                  className="flex h-10 w-10 shrink-0 items-center justify-center rounded-[8px] border"
                  style={{ borderColor: toneAlpha(tone, 0.42), background: toneAlpha(tone, 0.12), color: toneVar[tone] }}
                >
                  <Plug size={15} />
                </div>
                <div className="min-w-0 flex-1">
                  <h3 className="m-0 truncate text-[13px] font-semibold text-[var(--text-primary)]">{snapshot.config.name}</h3>
                  <div className="mono mt-1 text-[10px]" style={{ color: toneVar[tone] }}>
                    {statusLabel(snapshot)} · {snapshot.config.transport}
                    {snapshot.serverInfo ? ` · ${snapshot.serverInfo}` : ""}
                  </div>
                  <p className="m-0 mt-2 truncate text-[11.5px] leading-5 text-[var(--text-secondary)] mono">
                    {snapshot.config.transport === "stdio"
                      ? [snapshot.config.command, ...snapshot.config.args].filter(Boolean).join(" ")
                      : snapshot.config.url}
                  </p>
                  {snapshot.error && (
                    <p className="m-0 mt-1 text-[11.5px] leading-5 text-[var(--status-amber)]" data-mcp-server-error>
                      {snapshot.error}
                    </p>
                  )}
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
                          className="mono rounded-[6px] border border-[var(--border)] px-2 py-1 text-[10px] text-[var(--text-secondary)]"
                        >
                          {tool.name}
                        </span>
                      ))}
                      {snapshot.tools.length > 8 && (
                        <span className="mono px-1 py-1 text-[10px] text-[var(--text-muted)]">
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
        })
      )}
    </div>
  );
}
