import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { WebviewWindow } from "@tauri-apps/api/webviewWindow";
import { Dropdown } from "../ui/Dropdown";
import { SmallButton } from "./primitives";

type Server = { serverId: string; captureId: number; modelId: string; pid: number; status: string };
type LogLine = { seq: number; text: string };
type Measurements = {
  prefillTps: number | null;
  prefillSource: string | null;
  decodeTps: number | null;
  decodeSource: string | null;
  context: number | null;
  layerSplit: string | null;
  pipeline: string | null;
  loadMode: string | null;
  offloadedLayers: string | null;
};
type Snapshot = {
  servers: Server[];
  selected: Server | null;
  measurements: Measurements;
  lines: LogLine[];
  reset: boolean;
  lastSeq: number;
  droppedLines: number;
};

async function openMonitor(serverId?: string) {
  const label = `llama-monitor-${serverId ? `server-${serverId.replace(/[^a-zA-Z0-9_-]/g, "_")}` : "all"}`;
  const existing = await WebviewWindow.getByLabel(label);
  if (existing) {
    await existing.show();
    await existing.setFocus();
    return;
  }
  const url = new URL(window.location.href);
  url.search = "";
  url.hash = "";
  url.searchParams.set("llamaMonitor", "1");
  if (serverId) url.searchParams.set("serverId", serverId);
  const windowHandle = new WebviewWindow(label, {
    url: url.toString(),
    title: "Llama Server Monitor - Code Dweller",
    width: 1120,
    height: 700,
    minWidth: 560,
    minHeight: 340,
    resizable: true,
    decorations: true,
    visible: true,
    focus: true,
  });
  await new Promise<void>((resolve, reject) => {
    void windowHandle.once("tauri://created", () => resolve());
    void windowHandle.once<string>("tauri://error", (event) => reject(new Error(event.payload)));
  });
}

export function LlamaMonitorButton({ serverId }: { serverId?: string }) {
  const [opening, setOpening] = useState(false);
  const [error, setError] = useState<string | null>(null);
  return <>
    <SmallButton tone="muted" disabled={opening} data-llama-monitor-button onClick={() => {
      setOpening(true);
      setError(null);
      void openMonitor(serverId).catch((cause) => setError(String(cause))).finally(() => setOpening(false));
    }} title="Open the live llama-server console">Monitor</SmallButton>
    {error && <span role="alert" className="text-meta text-[var(--status-red)]">{error}</span>}
  </>;
}

function rate(value: number | null | undefined) {
  return value == null ? "Not reported" : value.toFixed(2);
}

function Metric({ label, value, detail, title }: { label: string; value: string; detail?: string; title?: string }) {
  return <div className="min-w-0 rounded-panel border border-[var(--glass-border)] bg-[var(--glass-bg-faint)] p-3" title={title}>
    <div className="mono text-meta text-[var(--text-secondary)]">{label}</div>
    <div className="mono mt-1 break-words text-title font-semibold text-[var(--text-primary)]">{value}</div>
    {detail && <div className="text-meta text-[var(--text-muted)]">{detail}</div>}
  </div>;
}

export function LlamaServerMonitor({ initialServerId }: { initialServerId?: string }) {
  const [serverId, setServerId] = useState(initialServerId ?? "");
  const [snapshot, setSnapshot] = useState<Snapshot | null>(null);
  const [lines, setLines] = useState<LogLine[]>([]);
  const [follow, setFollow] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [copyNotice, setCopyNotice] = useState<string | null>(null);
  const consoleRef = useRef<HTMLPreElement>(null);

  useEffect(() => {
    let stopped = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let captureId: number | undefined;
    let after: number | undefined;
    setSnapshot(null);
    setLines([]);
    setCopyNotice(null);
    async function poll() {
      try {
        const next = await invoke<Snapshot>("llama_monitor_snapshot", {
          serverId: serverId || null,
          captureId: captureId ?? null,
          after: after ?? null,
        });
        if (stopped) return;
        captureId = next.selected?.captureId;
        after = next.lastSeq;
        setSnapshot(next);
        setError(null);
        setLines((previous) => {
          if (next.reset) return next.lines;
          if (!next.lines.length && (previous[0]?.seq ?? Infinity) > next.droppedLines) return previous;
          return [...previous.filter((line) => line.seq > next.droppedLines), ...next.lines];
        });
      } catch (cause) {
        if (!stopped) setError(String(cause));
      } finally {
        if (!stopped) timer = setTimeout(poll, 750);
      }
    }
    void poll();
    return () => { stopped = true; clearTimeout(timer); };
  }, [serverId]);

  const text = useMemo(() => lines.map((line) => line.text).join("\n"), [lines]);
  useLayoutEffect(() => {
    if (follow && consoleRef.current) consoleRef.current.scrollTop = consoleRef.current.scrollHeight;
  }, [text, follow]);
  const server = snapshot?.selected;
  const metrics = snapshot?.measurements;
  const options = [{ value: "", label: "Latest server (automatic)" }, ...(snapshot?.servers ?? []).map((item) => ({
    value: item.serverId, label: `${item.serverId} - ${item.status} (PID ${item.pid})`,
  }))];
  if (serverId && !options.some((option) => option.value === serverId)) options.push({ value: serverId, label: `${serverId} - waiting for output` });

  return <main className="flex h-dvh min-h-0 flex-col gap-3 overflow-hidden bg-[var(--bg-base)] p-4 text-[var(--text-primary)]">
    <div className="flex shrink-0 flex-wrap items-center gap-2">
      <h1 className="mr-auto text-title font-semibold">Llama Server Monitor</h1>
      <div className="min-w-52"><Dropdown value={serverId} options={options} onChange={setServerId} /></div>
    </div>
    {server && <div className="flex shrink-0 flex-wrap items-center gap-x-3 gap-y-1 text-ui">
      <span className="mono font-semibold">{server.serverId} / PID {server.pid}</span>
      <span className={server.status === "Ready" ? "text-[var(--status-green)]" : "text-[var(--text-secondary)]"}>{server.status}</span>
      <span className="min-w-0 break-all text-[var(--text-muted)]" title={server.modelId}>{server.modelId.split(/[\\/]/).pop()}</span>
    </div>}
    <div className="grid shrink-0 grid-cols-2 gap-2 sm:grid-cols-4">
      <Metric label="Prefill speed" value={rate(metrics?.prefillTps)} detail="tokens/sec - latest reported" title={metrics?.prefillSource ?? undefined} />
      <Metric label="Decode speed" value={rate(metrics?.decodeTps)} detail="tokens/sec - latest reported" title={metrics?.decodeSource ?? undefined} />
      <Metric label="Context capacity" value={metrics?.context?.toLocaleString() ?? "Not reported"} detail="tokens" />
      <Metric label="GPU layer split" value={metrics?.layerSplit ?? "Not reported"} detail={metrics?.offloadedLayers ? `${metrics.offloadedLayers} layers offloaded` : undefined} />
    </div>
    <div className="mono flex shrink-0 flex-wrap gap-x-5 text-meta text-[var(--text-secondary)]">
      <span>Pipeline: {metrics?.pipeline ?? "Not reported"}</span>
      <span>Load mode: {metrics?.loadMode ?? "Not reported"}</span>
    </div>
    <div className="flex shrink-0 flex-wrap items-center gap-2">
      <span className="mr-auto text-ui font-semibold">Server output</span>
      <SmallButton tone="muted" onClick={() => setFollow((value) => !value)}>{follow ? "Pause auto-scroll" : "Resume auto-scroll"}</SmallButton>
      <SmallButton tone="muted" disabled={!text} onClick={() => {
        void navigator.clipboard.writeText(text).then(() => setCopyNotice("Copied")).catch((cause) => setCopyNotice(`Copy failed: ${String(cause)}`));
      }}>Copy output</SmallButton>
      {copyNotice && <span className="text-meta text-[var(--text-secondary)]" role="status">{copyNotice}</span>}
    </div>
    {error && <div className="shrink-0 text-ui text-[var(--status-red)]" role="alert">{error}</div>}
    {!!snapshot?.droppedLines && <div className="shrink-0 text-meta text-[var(--text-muted)]">{snapshot.droppedLines.toLocaleString()} older lines omitted from the 2 MiB display history.</div>}
    <pre ref={consoleRef} className="mono m-0 min-h-0 flex-1 select-text overflow-auto whitespace-pre rounded-panel border border-[var(--glass-border)] bg-[rgba(0,0,0,0.35)] p-3 text-meta leading-relaxed text-[var(--text-secondary)]" aria-label="Llama server stdout and stderr">{text || "Waiting for llama-server output. Load a local model to begin."}</pre>
    <div className="shrink-0 text-meta text-[var(--text-muted)]">{server?.status === "Capture ended" ? "Retained output from an ended capture" : "Live output"} - {follow ? "Auto-scroll on" : "Auto-scroll paused"}. Measurements are reported by llama-server; startup probes may appear here too.</div>
  </main>;
}
