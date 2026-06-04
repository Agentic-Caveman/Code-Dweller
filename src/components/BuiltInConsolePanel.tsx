import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { Terminal as XTerm } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import { Check, Pause, Play, Power, RotateCw, SplitSquareHorizontal, Terminal, ToggleLeft, ToggleRight } from "lucide-react";
import { useEffect, useMemo, useRef, useState, type ReactElement, type ReactNode } from "react";
import { CONSOLE_OUTPUT_EVENT_NAME, type ConsoleShell } from "../ipc/console";
import { useSessionUiStore } from "../stores/sessionUiStore";

interface ConsoleOutputEvent {
  sessionId: string;
  chunk: string;
}

function shellLabel(shell: ConsoleShell) {
  return shell === "wslBash" ? "WSL bash" : "PowerShell";
}

function exitMarkerCommand(shell: ConsoleShell) {
  if (shell === "wslBash") {
    return "printf '__CODEDWELLER_EXIT:%s\\n' \"$?\"\n";
  }
  return [
    "$__codedweller_ok=$?;",
    "$__codedweller_code=if ($global:LASTEXITCODE -is [int]) { $global:LASTEXITCODE } elseif ($__codedweller_ok) { 0 } else { 1 };",
    "Write-Host \"__CODEDWELLER_EXIT:$__codedweller_code\"",
    "\r",
  ].join(" ");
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

  useEffect(() => {
    const term = new XTerm({
      cursorBlink: true,
      convertEol: true,
      cols: 100,
      rows: 28,
      fontFamily: '"JetBrains Mono", Consolas, monospace',
      fontSize: 12,
      lineHeight: 1.35,
      theme: {
        background: "#03070d",
        foreground: "#d4e4f7",
        cursor: "#4db8c8",
        selectionBackground: "#1e3352",
        black: "#060d1a",
        brightBlack: "#3d5a7a",
        blue: "#3a7bd5",
        brightBlue: "#6fa5ef",
        cyan: "#4db8c8",
        brightCyan: "#8bdde8",
        green: "#3dba6e",
        brightGreen: "#74dc99",
        red: "#d95555",
        brightRed: "#ee8d8d",
        white: "#d4e4f7",
        brightWhite: "#ffffff",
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
    void load()
      .then((nextSnapshot) => {
        if (cancelled) return;
        if (!nextSnapshot.running) void start().catch(() => undefined);
      })
      .catch(() => {
        if (!cancelled) void start().catch(() => undefined);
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
  const cwd = snapshot?.cwd ?? "";
  const wslEnabled = preferences?.wslEnabled ?? snapshot?.wslEnabled ?? false;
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
    await start(shell);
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
        className="flex min-h-0 flex-1 flex-col bg-[rgba(3,7,13,0.82)]"
      >
        <div className="flex h-11 shrink-0 items-center gap-2 border-b border-[var(--glass-border)] px-3">
          <div className="flex min-w-0 flex-1 items-center gap-2">
            <Terminal size={13} className="shrink-0 text-[var(--accent-cyan)]" />
            <div className="min-w-0">
              <div className="mono truncate text-[10px] font-semibold uppercase tracking-[1px] text-[var(--accent-cyan)]">
                {shellLabel(activeShell)}
              </div>
              <div className="mono truncate text-[10px] text-[var(--text-muted)]">{cwd || "workspace"}</div>
            </div>
          </div>
          <button
            type="button"
            title="Use PowerShell"
            onClick={() => void switchShell("powerShell").catch(() => undefined)}
            className={`flex h-7 w-7 items-center justify-center rounded-[7px] border ${
              activeShell === "powerShell"
                ? "border-[rgba(77,184,200,0.36)] bg-[rgba(77,184,200,0.12)] text-[var(--accent-cyan)]"
                : "border-[var(--glass-border)] text-[var(--text-secondary)]"
            }`}
          >
            <Power size={13} />
          </button>
          <button
            type="button"
            title="Use WSL bash"
            onClick={() => void switchShell("wslBash").catch(() => undefined)}
            className={`flex h-7 w-7 items-center justify-center rounded-[7px] border ${
              activeShell === "wslBash"
                ? "border-[rgba(201,168,76,0.38)] bg-[rgba(201,168,76,0.12)] text-[var(--accent-gold)]"
                : "border-[var(--glass-border)] text-[var(--text-secondary)]"
            }`}
          >
            <SplitSquareHorizontal size={13} />
          </button>
          <button
            type="button"
            title={wslEnabled ? "WSL opt-in enabled" : "WSL opt-in disabled"}
            onClick={() =>
              void setPreferences({
                shell: preferences?.shell ?? activeShell,
                wslEnabled: !wslEnabled,
                dockMode: preferences?.dockMode ?? mode,
              }).catch(() => undefined)
            }
            className="flex h-7 w-7 items-center justify-center rounded-[7px] border border-[var(--glass-border)] text-[var(--text-secondary)]"
          >
            {wslEnabled ? <ToggleRight size={14} /> : <ToggleLeft size={14} />}
          </button>
          <button
            type="button"
            title="Restart console"
            onClick={() => {
              outputLoadedRef.current = false;
              terminalRef.current?.clear();
              void start(activeShell).catch(() => undefined);
            }}
            className="flex h-7 w-7 items-center justify-center rounded-[7px] border border-[var(--glass-border)] text-[var(--text-secondary)]"
          >
            <RotateCw size={13} />
          </button>
          <button
            type="button"
            title={snapshot?.running ? "Stop console" : "Start console"}
            onClick={() => void (snapshot?.running ? stop() : start(activeShell)).catch(() => undefined)}
            className="flex h-7 w-7 items-center justify-center rounded-[7px] border border-[var(--glass-border)] text-[var(--text-secondary)]"
          >
            {snapshot?.running ? <Pause size={13} /> : <Play size={13} />}
          </button>
        </div>
        {snapshot?.fallbackReason && (
          <div
            data-console-fallback="true"
            className="mono border-b border-[rgba(217,144,58,0.24)] bg-[rgba(217,144,58,0.1)] px-3 py-2 text-[10px] text-[var(--status-amber)]"
          >
            {snapshot.fallbackReason}
          </div>
        )}
        <div className="min-h-0 flex-1 overflow-hidden p-2">
          <div
            ref={containerRef}
            data-console-xterm="true"
            className="h-full w-full overflow-hidden rounded-[7px] border border-[rgba(77,184,200,0.12)] bg-[#03070d] p-1"
          />
        </div>
        <div className="mono flex h-8 shrink-0 items-center gap-3 border-t border-[var(--glass-border)] px-3 text-[10px] text-[var(--text-secondary)]">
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
