import { useEffect, useState, useRef } from "react";
import { Cpu, Activity } from "lucide-react";
import { placementEvidence, requestPlacementRecalibration, type PlacementEvidence } from "../../ipc/placementOptimization";
import { useModelControlStore } from "../../stores/modelControlStore";
import type { RuntimePlacementReport } from "../../ipc/modelControl";
import { Dropdown } from "../ui/Dropdown";
import { isAdaptivePlacement } from "../modelControlSettings";
import { ParserProfilesPanel } from "./ParserProfilesPanel";

const panel = "rounded-[var(--r-md)] border border-[var(--glass-border)] bg-[var(--glass-bg-faint)] p-4";
const control = "rounded-panel border border-[var(--border)] bg-[var(--bg-base)] px-3 py-2 text-body font-semibold text-[var(--mode-accent)] disabled:opacity-50";
const title = "mb-3 flex items-center gap-2 text-title font-semibold text-[var(--text-primary)]";
const muted = "text-body text-[var(--text-secondary)]";
const statuses: Record<string, string> = {
  checking: "Checking configuration",
  discovering_candidates: "Discovering placement candidates",
  calibrating: "Calibrating GPU placement",
  calibrating_ram: "Calibrating partial GPU / RAM placement",
  validating_allocation: "Validating allocation",
  loading_model: "Loading model",
  ready: "Model ready",
  calibrated: "Calibration saved",
  cache_reused: "Saved calibration reused",
  unsupported_runtime: "Compatible adaptive runtime unavailable; standard fitting",
  unsupported_configuration: "Configuration not supported; standard fitting",
  deferred: "Calibration deferred; standard fitting",
  state_unavailable: "Calibration storage unavailable; standard fitting",
  identity_unavailable: "Could not verify calibration identity; standard fitting",
  calibration_failed: "Calibration failed; model not launched",
  calibration_blocked: "Calibration blocked; model not launched",
  live_fit_rejected: "Measured placements failed the live memory check",
  no_feasible_placement: "No verified full-GPU placement; model not launched",
  cancelled: "Load cancelled",
  interrupted: "Calibration interrupted",
  identity_changed_at_launch: "Configuration changed during launch; selection rechecked by runtime",
  load_failed: "Model failed to become ready",
  failed: "Placement failed",
};

function split(value: number[] | null | undefined) {
  return value?.join(":") ?? "Not recorded";
}

function duration(seconds: number | null | undefined) {
  return seconds == null ? "Not measured" : `${seconds.toFixed(2)} s`;
}

export function RuntimePlacementDetails({ report }: { report?: RuntimePlacementReport | null }) {
  const entries = Object.entries(report?.layerSplit?.devices ?? {})
    .filter(([name]) => name !== "CPU")
    .sort(([a], [b]) => a.localeCompare(b, undefined, { numeric: true }));
  const ratio = report?.layerSplit
    ? entries.length ? entries.map(([, count]) => count).join(":") : "No GPU-assigned layers"
    : report?.layerSplitNotApplicable ? "Not a whole-layer split (row/tensor mode)" : "Not reported by runtime";
  const pipeline = report?.pipelineParallelism == null ? "Not reported by runtime" : report.pipelineParallelism ? "Enabled" : "Disabled";
  const mmap = report?.effectiveMmap == null ? "Not reported by runtime" : report.effectiveMmap ? "Enabled" : "Disabled";
  const partialRam = report?.partialRamOffload == null ? "Not reported by runtime" : report.partialRamOffload ? "Enabled" : "Disabled";
  const modelBuffers = Object.entries(report?.modelBuffersMib ?? {})
    .sort(([a], [b]) => a.localeCompare(b, undefined, { numeric: true }))
    .map(([name, mib]) => `${name === "CPU_Mapped" ? "CPU file-backed weights" : name}: ${mib.toLocaleString()} MiB`)
    .join(", ") || "Not reported by runtime";
  return <div className="flex flex-wrap gap-x-4 gap-y-1 text-[var(--text-secondary)]">
    <span>Actual GPU layer split: {ratio}{entries.length > 0 && <span> ({entries.map(([name, count]) => `${name}: ${count}`).join(", ")})</span>}</span>
    {report?.layerSplit && <span>CPU-assigned layers: {report.layerSplit.devices.CPU ?? 0}</span>}
    <span>Actual pipeline parallelism: {pipeline}</span>
    <span>Effective mmap: {mmap}</span>
    <span>Partial RAM offload: {partialRam}</span>
    <span>Model buffers: {modelBuffers}</span>
    {Boolean(report?.fileBackedModelBytes) && <span>Ordinary model weights: {((report?.fileBackedModelBytes ?? 0) / 1024 ** 3).toFixed(2)} GiB file-backed (mmap)</span>}
    {!report?.mtp?.sharedWeights && Boolean(report?.mtp?.fileBackedModelBytes) && <span>Draft ordinary weights: {((report?.mtp?.fileBackedModelBytes ?? 0) / 1024 ** 3).toFixed(2)} GiB file-backed (mmap)</span>}
    {Object.entries(report?.lookupCache ?? {}).map(([tier, cache]) => <span key={tier}>Lookup {tier} cache ({cache.device}): {(cache.payloadBytes / 1048576).toFixed(2)} MiB payload + {(cache.tagBytes / 1048576).toFixed(2)} MiB host indices</span>)}
    {!report?.mtp?.sharedWeights && Object.entries(report?.mtp?.lookupCache ?? {}).map(([tier, cache]) => <span key={`draft-${tier}`}>Draft lookup {tier} cache ({cache.device}): {(cache.payloadBytes / 1048576).toFixed(2)} MiB payload + {(cache.tagBytes / 1048576).toFixed(2)} MiB host indices</span>)}
    {Boolean(report?.fileBackedLookupBytes || report?.ramLookupBytes) && <span>Lookup table: {report?.fileBackedLookupBytes ? `${(report.fileBackedLookupBytes / 1024 ** 3).toFixed(2)} GiB file-backed (SSD)` : ""}{report?.fileBackedLookupBytes && report?.ramLookupBytes ? "; " : ""}{report?.ramLookupBytes ? `${(report.ramLookupBytes / 1024 ** 3).toFixed(2)} GiB RAM allocation` : ""}</span>}
    {report?.mtp && !report.mtp.sharedWeights && Boolean(report.mtp.fileBackedLookupBytes || report.mtp.ramLookupBytes) && <span>Draft lookup table: {report.mtp.fileBackedLookupBytes ? `${(report.mtp.fileBackedLookupBytes / 1024 ** 3).toFixed(2)} GiB file-backed (SSD)` : ""}{report.mtp.fileBackedLookupBytes && report.mtp.ramLookupBytes ? "; " : ""}{report.mtp.ramLookupBytes ? `${(report.mtp.ramLookupBytes / 1024 ** 3).toFixed(2)} GiB RAM allocation` : ""}</span>}
  </div>;
}

export function PlacementMeasurements({ evidence }: { evidence: PlacementEvidence }) {
  const { calibration, attempt } = evidence;
  if (!calibration) return <p className={muted}>No compatible calibration measurements recorded for this attempt.</p>;
  const stock = calibration.rows[0];
  const fullLayers = attempt?.baseline?.reduce((total, n) => total + n, 0);
  const shapes = [...new Set(calibration.rows.flatMap(row => row.conditions?.shape ? [row.conditions.shape.join("/")] : []))];
  const measuredShape = shapes.length === 1 && calibration.rows.every(row => row.conditions?.shape) ? shapes[0].split("/") : null;
  const change = (value: number, baseline: number) => {
    const percent = (value / baseline - 1) * 100;
    return `${percent >= 0 ? "+" : ""}${percent.toFixed(1)}%`;
  };
  return <div className="flex flex-col gap-2">
    <p className={muted}>{calibration.expanded ? "Saved measured shortlist" : "Legacy partial calibration (not qualified for reuse)"} · {measuredShape ? `${Number(measuredShape[0]).toLocaleString()} prompt / ${Number(measuredShape[1]).toLocaleString()} generated tokens per sample` : "Sample workload varies or is not recorded"} · ranking workload {calibration.prompt_tokens.toLocaleString()} / {calibration.generated_tokens.toLocaleString()} · calibration {duration(calibration.calibration_seconds)}</p>
    <div className="overflow-x-auto">
      <table className="w-full text-left text-body text-[var(--text-primary)]">
        <thead className="text-[var(--text-muted)]"><tr><th>Context</th><th>GPU split</th><th>CPU layers</th><th>Pipeline</th><th>Prefill (t/s)</th><th>Decode (t/s)</th><th>Samples</th><th>Observed VRAM (MiB)</th><th>Host RAM required</th></tr></thead>
        <tbody>{calibration.rows.map((row, index) => {
          const selected = (attempt?.selectionSource === "measured" || attempt?.selectionSource === "measured_ram") && row.qualified === true && row.context === attempt.context && typeof row.pipeline_parallelism === "boolean" && row.pipeline_parallelism === attempt.selectedPipeline && split(attempt.selected) === split(row.split) && (attempt.selectedLoadMode ?? null) === (row.load_mode ?? null);
          return <tr key={`${row.context ?? "unknown"}:${split(row.split)}:${row.load_mode ?? "requested"}:${row.pipeline_parallelism}:${row.sample_pairs?.[0]?.id ?? index}`} className="border-t border-[var(--glass-border)]">
            <td>{row.context?.toLocaleString() ?? "Not recorded"}</td>
            <td className="py-2">{split(row.split)}{row.load_mode ? ` · mmap ${row.load_mode === "mmap" ? "on" : "off"}` : ""}{index === 0 ? " · First measured row" : ""}{selected ? " · Selected by fitter" : ""}</td>
            <td>{fullLayers == null ? "Not recorded" : Math.max(0, fullLayers - row.split.reduce((total, n) => total + n, 0))}</td>
            <td>{row.pipeline_parallelism == null ? "Not recorded" : row.pipeline_parallelism ? "On" : "Off"}</td>
            <td>{row.prefill_tps.toFixed(2)} {index > 0 && stock && <span className="text-[var(--text-muted)]">({change(row.prefill_tps, stock.prefill_tps)})</span>}</td>
            <td>{row.decode_tps.toFixed(2)} {index > 0 && stock && <span className="text-[var(--text-muted)]">({change(row.decode_tps, stock.decode_tps)})</span>}</td>
            <td>{row.samples}</td>
            <td>{row.memory?.map(m => ((m.start_free_bytes - m.min_free_bytes) / 1048576).toFixed(0)).join(" / ") ?? "Not measured"}</td>
            <td>{row.host_required_bytes == null ? "Not measured" : `${(row.host_required_bytes / 1024 ** 3).toFixed(2)} GiB`}</td>
          </tr>;
        })}</tbody>
      </table>
    </div>
    <p className={muted}>VRAM is the observed dedicated-memory increase during ready and benchmark phases, not a dry-run estimate. Host RAM reports the runtime estimate for that measured trial. Rates compare calibration requests, not guaranteed live speedups. Model quality across placements has not been independently verified.</p>
  </div>;
}

export function PersistedTrialJournal({ path }: { path?: string | null }) {
  if (!path) return null;
  return <details className={muted}>
    <summary className="cursor-pointer">Persisted trial journal</summary>
    <code className="select-text break-all">{path}</code>
  </details>;
}

export function OptimizationPanel() {
  const models = useModelControlStore(s => s.state?.models);
  const localServers = useModelControlStore(s => s.state?.localServers);
  const modelId = useModelControlStore(s => s.selectedModelId);
  const profile = useModelControlStore(s => s.profile);
  const selectModel = useModelControlStore(s => s.selectModel);
  const updateProfile = useModelControlStore(s => s.updateProfile);
  const [evidence, setEvidence] = useState<PlacementEvidence | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [selecting, setSelecting] = useState(false);
  const selected = models?.find(m => m.id === modelId && m.role === "llm") ?? null;
  const selectedId = selected?.id;
  const currentId = useRef(selectedId);
  currentId.current = selectedId;
  const [evidenceId, setEvidenceId] = useState<string | null>(null);
  const visible = evidenceId === selectedId ? evidence : null;
  const adaptive = isAdaptivePlacement(profile.gpuLayersMode);
  const requestedPipeline = profile.pipelineParallelism === null ? "Auto" : profile.pipelineParallelism ? "Enabled" : "Disabled";

  useEffect(() => {
    setEvidence(null);
    setEvidenceId(null);
    setError(null);
    if (!selectedId) return;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      try {
        const next = await placementEvidence(selectedId);
        if (!stopped) { setEvidence(next); setEvidenceId(selectedId); }
      } catch (err) {
        if (!stopped) setError(String(err));
      } finally {
        if (!stopped) timer = setTimeout(poll, 2000);
      }
    };
    void poll();
    return () => { stopped = true; clearTimeout(timer); };
  }, [selectedId]);

  const recalibrate = async () => {
    if (!selectedId || busy) return;
    setBusy(true);
    setError(null);
    try {
      await requestPlacementRecalibration(selectedId);
      // Polling refreshes authoritative state; no optimistic profile mutation.
      const next = await placementEvidence(selectedId);
      if (currentId.current === selectedId) { setEvidence(next); setEvidenceId(selectedId); }
    } catch (err) {
      if (currentId.current === selectedId) setError(String(err));
    } finally { setBusy(false); }
  };

  const attempt = visible?.attempt;
  const residents = localServers?.filter(s => s.loaded && s.healthReady && s.modelId.replace(/\\/g, "/") === selectedId?.replace(/\\/g, "/")) ?? [];
  const history = visible?.history;
  const estimate = visible?.estimatedWorkload;
  return <section className="flex min-h-0 flex-1 flex-col overflow-auto bg-[var(--bg-base)] px-6 py-5">
    <div className="mx-auto flex w-full max-w-[1120px] flex-col gap-4">
      <div className={panel}>
        <h2 className={title}><Cpu size={15} className="text-[var(--mode-accent)]" />Adaptive GPU Placement</h2>
        <div className="flex flex-wrap items-center gap-2">
          <Dropdown ariaLabel="Local model for GPU placement" className="min-w-[280px] flex-1" triggerClassName="h-9 rounded-panel px-3 text-body" value={selectedId ?? ""} disabled={selecting || busy} placeholder="Select a local model" options={(models ?? []).filter(m => m.role === "llm").map(m => ({ value: m.id, label: `${m.displayName || m.name} · ${m.quant} · ${m.id}` }))} onChange={id => { setSelecting(true); void selectModel(id).catch(err => setError(String(err))).finally(() => setSelecting(false)); }} />
          <button type="button" className={control} disabled={!selected || selecting || busy} onClick={() => updateProfile({ gpuLayersMode: adaptive ? "auto" : "adaptive", ...(adaptive ? { contextMode: "custom" as const } : {}), ...(profile.gpuLayersMode === "adaptive_ram" ? { adaptiveRamOffload: false, adaptiveRamMode: "off" as const } : {}) })}>{adaptive ? "Switch to standard fitting" : "Use adaptive fitting"}</button>
          <button type="button" className={control} disabled={!selected || !adaptive || selecting || busy || visible?.recalibrationRequested || attempt?.status === "calibrating" || attempt?.status === "calibrating_ram" || attempt?.status === "checking"} onClick={() => void recalibrate()}>Recalibrate on next load</button>
        </div>
        <p className={muted}>Adaptive fitting measures GPU placements and validates allocation with the runtime. The first compatible load may take longer. Saved results are reused until relevant settings change or recalibration is requested. Recalibration does not restart an active model.</p>
        {error && <p role="alert" className="text-body text-[var(--status-amber)]">{error}</p>}
        {selected && <div className="mt-3 flex flex-col gap-2">
          <div className="text-body text-[var(--text-primary)]">Current fitting mode: {adaptive ? (profile.gpuLayersMode === "adaptive_ram" ? "Adaptive GPU + RAM" : "Adaptive") : profile.gpuLayersMode === "auto" ? "Standard" : profile.gpuLayersMode === "all" ? "All layers" : "Manual"}</div>
          <div className="text-body text-[var(--text-primary)]">Pipeline control request: {requestedPipeline}</div>
          {residents.map(server => <div key={server.serverId} className="text-body">
            {residents.length > 1 && <span className={muted}>{server.serverId} · PID {server.pid ?? "unknown"}</span>}
            <RuntimePlacementDetails report={server.runtimePlacement} />
          </div>)}
          {visible?.recalibrationRequested && <p className={muted}>Recalibration requested; pending a compatible adaptive load.</p>}
          {attempt ? <>
            <div className="text-body font-semibold text-[var(--text-primary)]">Last adaptive attempt: {statuses[attempt.status] ?? attempt.status}</div>
            {attempt.detail && <p className={muted}>{attempt.detail}</p>}
            <p className={muted}>Evidence is from the last adaptive attempt, not a guarantee that current model settings or memory still match. The runtime validates the fingerprint and live memory at load.</p>
            <div className="grid grid-cols-2 gap-2 text-body text-[var(--text-secondary)]">
              <span>Allocated context: {attempt.context?.toLocaleString() ?? "Not recorded"}</span>
              <span>Model readiness: {attempt.ready ? "Confirmed at load" : "Not confirmed"}</span>
              <span>Initial proportional split: {split(attempt.baseline)}</span>
              <span>Calibration reference: {split(attempt.reference)}</span>
              <span>Fitter-selected candidate: {split(attempt.selected)}{attempt.selectionSource === "graph_heuristic" ? " (graph heuristic; not measured)" : attempt.selectionSource === "stock" ? " (stock fitter)" : attempt.selectionSource === "measured_ram" ? " (measured partial GPU / RAM placement)" : ""}</span>
              <span>Fitting time: {duration(attempt.fitSeconds)}</span>
              <span>Ranking input: {attempt.workload?.map(v => v.toLocaleString()).join(" / ") ?? "Not recorded"}</span>
            </div>
            {!!attempt.budget?.length && <details className={muted}>
              <summary className="cursor-pointer">Estimated GPU memory checks ({attempt.budget.length} device estimates)</summary>
              <div className="max-h-64 overflow-auto">
                <table className="w-full text-left"><thead><tr><th>Split</th><th>Device</th><th>Estimated MiB</th><th>Free MiB</th><th>Estimated fit</th></tr></thead>
                <tbody>{attempt.budget.map((b, i) => <tr key={i}><td>{split(b.split)}</td><td>CUDA{b.device}</td><td>{(b.usedBytes / 1048576).toFixed(0)}</td><td>{(b.availableBytes / 1048576).toFixed(0)}</td><td>{b.usedBytes <= b.availableBytes ? "Within reported free memory" : "Above reported free memory"}</td></tr>)}</tbody></table>
              </div>
            </details>}
            {!!attempt.trials?.length && <details className={muted}>
              <summary className="cursor-pointer">Actual calibration trials ({attempt.trials.length})</summary>
              {attempt.trials.map((trial, i) => <div key={i} className="mt-1"><strong>{split(trial.split)} · {trial.result}</strong>{trial.detail && <pre className="whitespace-pre-wrap break-words">{trial.detail}</pre>}</div>)}
            </details>}
            <PersistedTrialJournal path={visible?.trialJournalPath} />
          </> : <p className={muted}>{visible ? "No adaptive load recorded for this model." : "Reading placement evidence…"}</p>}
          {visible && <PlacementMeasurements evidence={visible} />}
        </div>}
      </div>
      <div className={panel}>
        <h2 className={title}><Activity size={15} className="text-[var(--mode-accent)]" />Workload Profile</h2>
        <p className={muted}>Processed prompt and generated token counts inform ranking of existing measured GPU placements. Usage observations do not trigger additional benchmarks.</p>
        {estimate ? <div className="mt-2 grid grid-cols-3 gap-2 text-body text-[var(--text-primary)]">
          <span>{history?.total ?? 0} observed requests ({history?.requests.length ?? 0} retained)</span>
          <span>{estimate[0].toLocaleString()} estimated prompt tokens</span>
          <span>{estimate[1].toLocaleString()} estimated generated tokens</span>
        </div> : <p className={muted}>No workload estimate for this adaptive configuration yet.</p>}
        {estimate && !history?.total && <p className={muted}>Using a context-aware initial estimate, not observed usage.</p>}
      </div>
      <ParserProfilesPanel />
    </div>
  </section>;
}
