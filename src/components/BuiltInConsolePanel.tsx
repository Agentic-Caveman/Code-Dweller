import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { Terminal as XTerm } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import { Check, Play, RotateCw, Terminal } from "lucide-react";
import { useEffect, useMemo, useRef, useState, type ReactElement, type ReactNode } from "react";
import { CONSOLE_OUTPUT_EVENT_NAME, type ConsoleShell } from "../ipc/console";
import { exitMarkerCommand, shellLabel } from "../lib/consoleCommands";
import { useCodeModeStoreForSurface } from "../stores/codeModeContext";
import { useSessionUiStore } from "../stores/sessionUiStore";
import { Dropdown } from "./ui/Dropdown";

interface ConsoleOutputEvent {
  sessionId: string;
  chunk: string;
}

function normalizeInputForBuffer(current: string, data: string) {
  let next = current;
  let submitted = false;
  for (const char of data) {
    if (char === "\r" || char === "\n") {
      submitted = true;
      continue;
    }
    if (char === "\u0003") {
      next = "";
      continue;
    }
    if (char === "\u007f" || char === "\b") {
      next = next.slice(0, -1);
      continue;
    }
    if (char >= " " && char !== "\u001b") next += char;
  }
  return { next, submitted };
}

export function BuiltInConsolePanel({
  mode,
  rightOffset,
  PanelChrome,
}: {
  mode: "docked" | "detached";
  rightOffset?: number;
  PanelChrome: (props: {
    panelId: "console";
    mode: "docked" | "detached";
    rightOffset?: number;
    children: ReactNode;
  }) => ReactElement;
}) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const terminalRef = useRef<XTerm | null>(null);
  const lineBufferRef = useRef("");
  const outputLoadedRef = useRef(false);
  const [domReady, setDomReady] = useState(false);
  const snapshot = useSessionUiStore((state) => state.consoleSnapshot);
  const preferences = useSessionUiStore((state) => state.consolePreferences);
  const loading = useSessionUiStore((state) => state.consoleLoading);
  const error = useSessionUiStore((state) => state.consoleError);
  const load = useSessionUiStore((state) => state.loadConsole);
  const start = useSessionUiStore((state) => state.startConsole);
  const stop = useSessionUiStore((state) => state.stopConsole);
  const write = useSessionUiStore((state) => state.writeConsole);
  const submit = useSessionUiStore((state) => state.submitConsole);
  const resize = useSessionUiStore((state) => state.resizeConsole);
  const setPreferences = useSessionUiStore((state) => state.setConsolePreferences);
  // The console is one backend process; it follows the workspace of the surface
  // that opened it, which is the surface this panel is rendered inside.
  const codeMode = useCodeModeStoreForSurface();

  useEffect(() => {
    // xterm themes need concrete colors — resolve the current accent variable.
    const accentColor =
      getComputedStyle(document.documentElement).getPropertyValue("--mode-accent").trim() || "#e8863c";
    const term = new XTerm({
      cursorBlink: true,
      convertEol: true,
      cols: 100,
      rows: 28,
      fontFamily: '"JetBrains Mono", Consolas, monospace',
      fontSize: 12,
      lineHeight: 1.35,
      theme: {
        background: "#0f0f11",
        foreground: "#e7e5e0",
        cursor: accentColor,
        selectionBackground: "#33333a",
        black: "#101012",
        brightBlack: "#6c6a64",
        blue: "#4f9dd9",
        brightBlue: "#6fa5ef",
        cyan: "#57b0a8",
        brightCyan: "#7fd0c8",
        green: "#3dba6e",
        brightGreen: "#74dc99",
        red: "#d95555",
        brightRed: "#ee8d8d",
        white: "#e7e5e0",
        brightWhite: "#f5f4f0",
        yellow: "#c9a84c",
        brightYellow: "#e7cd72",
      },
    });
    terminalRef.current = term;
    if (containerRef.current) {
      term.open(containerRef.current);
      setDomReady(true);
    }

    const dataDisposable = term.onData((data) => {
      const activeShell = useSessionUiStore.getState().consoleSnapshot?.shell ?? "powerShell";
      const { next, submitted } = normalizeInputForBuffer(lineBufferRef.current, data);
      const command = lineBufferRef.current.trim();
      lineBufferRef.current = submitted ? "" : next;
      if (submitted && command.length > 0) {
        void submit(command).catch(() => undefined);
        void write(data)
          .then(() => write(exitMarkerCommand(activeShell)))
          .catch(() => undefined);
        return;
      }
      void write(data).catch(() => undefined);
    });

    return () => {
      dataDisposable.dispose();
      term.dispose();
      terminalRef.current = null;
    };
  }, [submit, write]);

  useEffect(() => {
    let cancelled = false;
    void load(codeMode)
      .then((nextSnapshot) => {
        if (cancelled) return;
        if (!nextSnapshot.running) void start(codeMode).catch(() => undefined);
      })
      .catch(() => {
        if (!cancelled) void start(codeMode).catch(() => undefined);
      });
    return () => {
      cancelled = true;
    };
  }, [load, start]);

  useEffect(() => {
    let unlisten: UnlistenFn | null = null;
    let cancelled = false;
    void listen<ConsoleOutputEvent>(CONSOLE_OUTPUT_EVENT_NAME, (event) => {
      terminalRef.current?.write(event.payload.chunk);
    }).then((next) => {
      if (cancelled) {
        next();
        return;
      }
      unlisten = next;
    });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  useEffect(() => {
    if (!snapshot || outputLoadedRef.current || !terminalRef.current) return;
    if (snapshot.output) terminalRef.current.write(snapshot.output);
    outputLoadedRef.current = true;
  }, [snapshot]);

  useEffect(() => {
    if (!containerRef.current) return;
    const observer = new ResizeObserver((entries) => {
      const rect = entries[0]?.contentRect;
      if (!rect) return;
      const cols = Math.max(60, Math.floor(rect.width / 7.4));
      const rows = Math.max(10, Math.floor(rect.height / 16.2));
      terminalRef.current?.resize(cols, rows);
      void resize(cols, rows).catch(() => undefined);
    });
    observer.observe(containerRef.current);
    return () => observer.disconnect();
  }, [resize]);

  const commands = snapshot?.commands ?? [];
  const commandCount = commands.length;
  const lastCommand = commands[commandCount - 1] ?? null;
  const outputStreamed = Boolean(snapshot?.output?.length);
  const activeShell = snapshot?.shell ?? preferences?.shell ?? "powerShell";
  const requestedShell = snapshot?.requestedShell ?? activeShell;
  const cwd = snapshot?.cwd ?? "";
  const wslAvailable = snapshot?.wslAvailable ?? false;
  const fallbackReason = requestedShell !== activeShell ? snapshot?.fallbackReason : null;
  const statusText = useMemo(() => {
    if (loading) return "starting";
    if (snapshot?.running) return "running";
    return "stopped";
  }, [loading, snapshot?.running]);

  async function switchShell(shell: ConsoleShell) {
    const nextPreferences = {
      shell,
      wslEnabled: shell === "wslBash" ? true : (preferences?.wslEnabled ?? false),
      dockMode: preferences?.dockMode ?? mode,
    } as const;
    await setPreferences(nextPreferences);
    outputLoadedRef.current = false;
    terminalRef.current?.clear();
    await start(codeMode, shell);
  }

  return (
    <PanelChrome panelId="console" mode={mode} rightOffset={rightOffset}>
      <section
        data-console-panel="true"
        data-console-shell={activeShell}
        data-console-running={snapshot?.running ?? false}
        data-console-cwd={cwd}
        data-console-output-streamed={outputStreamed}
        data-console-command-count={commandCount}
        data-console-last-exit={lastCommand?.exitCode ?? ""}
        data-console-shortcut="Ctrl+`"
        data-console-distinct-from-terminal="true"
        data-console-dom-ready={domReady}
        className="flex min-h-0 flex-1 flex-col bg-[rgba(15,15,17,0.82)]"
      >
        <div className="flex h-11 shrink-0 items-center gap-2 border-b border-[var(--glass-border)] px-3">
          <div className="flex min-w-0 flex-1 items-center gap-2">
            <Terminal size={13} className="shrink-0 text-[var(--mode-accent)]" />
            <div className="min-w-0">
              <div className="mono truncate text-meta font-semibold uppercase tracking-[1px] text-[var(--mode-accent)]">
                {shellLabel(activeShell)}
              </div>
              <div className="mono truncate text-meta text-[var(--text-muted)]">{cwd || "workspace"}</div>
            </div>
          </div>
          <Dropdown
            value={requestedShell}
            onChange={(value) => void switchShell(value as ConsoleShell).catch(() => undefined)}
            triggerClassName="h-7 rounded-panel px-2 text-meta text-[var(--text-secondary)] hover:border-[var(--glass-border-hi)] hover:text-[var(--mode-accent)]"
            options={[
              { value: "powerShell", label: "PowerShell" },
              { value: "wslBash", label: `WSL bash${wslAvailable ? "" : " (unavailable)"}` },
            ]}
          />
          <button
            type="button"
            title="Restart the console."
            onClick={() => {
              outputLoadedRef.current = false;
              terminalRef.current?.clear();
              void start(codeMode, requestedShell).catch(() => undefined);
            }}
            className="flex h-7 w-7 items-center justify-center rounded-panel border border-[var(--glass-border)] text-[var(--text-secondary)]"
          >
            <RotateCw size={13} />
          </button>
          <button
            type="button"
            title={snapshot?.running ? "Stop the console." : "Start the console."}
            onClick={() => void (snapshot?.running ? stop() : start(codeMode, requestedShell)).catch(() => undefined)}
            className="flex h-7 w-7 items-center justify-center rounded-panel border border-[var(--glass-border)] text-[var(--text-secondary)]"
          >
            {snapshot?.running ? <span className="text-subhead leading-none">■</span> : <Play size={13} />}
          </button>
        </div>
        {fallbackReason && (
          <div
            data-console-fallback="true"
            className="mono border-b border-[rgba(217,144,58,0.24)] bg-[rgba(217,144,58,0.1)] px-3 py-2 text-meta text-[var(--status-amber)]"
          >
            {fallbackReason}
          </div>
        )}
        <div className="min-h-0 flex-1 overflow-hidden p-2">
          <div
            ref={containerRef}
            data-console-xterm="true"
            className="h-full w-full overflow-hidden rounded-panel border border-[rgba(231,229,224,0.12)] bg-[#0a0a0c] p-1"
          />
        </div>
        <div className="mono flex h-8 shrink-0 items-center gap-3 border-t border-[var(--glass-border)] px-3 text-meta text-[var(--text-secondary)]">
          <span className="inline-flex items-center gap-1.5">
            <Check size={11} className={snapshot?.running ? "text-[var(--status-green)]" : "text-[var(--text-muted)]"} />
            {statusText}
          </span>
          <span>{commandCount} cmds</span>
          <span>{lastCommand?.exitCode === null || !lastCommand ? "exit -" : `exit ${lastCommand.exitCode}`}</span>
          {error && <span className="ml-auto min-w-0 truncate text-[var(--status-red)]">{error}</span>}
        </div>
      </section>
    </PanelChrome>
  );
}
