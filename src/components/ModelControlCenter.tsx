import { useEffect, useState, type ButtonHTMLAttributes, type ReactNode } from "react";
import { Cpu, Download, ExternalLink, Folder, KeyRound, LogIn, MessageCircle, Mic, Power, QrCode, Search, ShieldCheck, Volume2 } from "lucide-react";
import { ActiveModelIndicator } from "./ActiveModelIndicator";
import type { FrontierProviderCard, FrontierProviderId } from "../ipc/frontier";
import type { HuggingFaceExplorerResult, ModelGpuInfo, ModelLibraryEntry } from "../ipc/modelControl";
import type { MessagingBridgeCard as MessagingBridge } from "../ipc/messaging";
import type { ModelProfile } from "../ipc/sidecar";
import type { TtsProviderCard as TtsProvider } from "../ipc/tts";
import { useFrontierStore } from "../stores/frontierStore";
import { useModelControlStore } from "../stores/modelControlStore";
import { useMessagingStore } from "../stores/messagingStore";
import { useSubscription } from "../hooks/useSubscription";
import { useTts } from "../hooks/useTts";
import { useTransitionLifecycle } from "../diagnostics/transitionInstrumentation";

type ModelControlTab = "Local" | "Explorer" | "Frontier" | "Integrations";
type Tone = "cyan" | "blue" | "gold" | "green" | "red" | "amber" | "muted";

const toneVar: Record<Tone, string> = {
  cyan: "var(--accent-cyan)",
  blue: "var(--accent-blue)",
  gold: "var(--accent-gold)",
  green: "var(--status-green)",
  red: "var(--status-red)",
  amber: "var(--status-amber)",
  muted: "var(--text-muted)",
};

const toneRgb: Record<Tone, string> = {
  cyan: "77, 184, 200",
  blue: "58, 123, 213",
  gold: "201, 168, 76",
  green: "61, 186, 110",
  red: "217, 85, 85",
  amber: "217, 144, 58",
  muted: "61, 90, 122",
};

const toneAlpha = (tone: Tone, alpha: number) => `rgba(${toneRgb[tone]}, ${alpha})`;

export function ModelControlCenter() {
  useTransitionLifecycle("ModelControlCenter");
  const [activeTab, setActiveTab] = useState<ModelControlTab>("Local");
  const refresh = useModelControlStore((state) => state.refresh);
  const error = useModelControlStore((state) => state.error);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  useEffect(() => {
    const handler = (event: Event) => {
      const tab = (event as CustomEvent).detail;
      if (tab === "Local" || tab === "Explorer" || tab === "Frontier" || tab === "Integrations") {
        setActiveTab(tab);
      }
    };
    window.addEventListener("codedweller:model-control-tab", handler);
    return () => window.removeEventListener("codedweller:model-control-tab", handler);
  }, []);

  return (
    <div className="absolute inset-y-0 left-[60px] right-0 z-40 flex min-h-0 overflow-hidden bg-[var(--bg-base)]" data-model-control-center>
      <div className="flex min-w-0 flex-1 flex-col overflow-hidden">
        <header className="flex h-[72px] shrink-0 items-center gap-7 bg-[rgba(8,14,24,0.35)] px-6">
          <div data-session-title="Model Control Center" className="min-w-[260px] text-[14.5px] font-semibold text-[var(--text-primary)]">
            Model Control Center
          </div>
          <TabSwitcher activeTab={activeTab} onChange={setActiveTab} />
          <RuntimeLanePill />
          <div className="ml-auto flex items-center gap-2">
            {error && <span className="max-w-[360px] truncate text-[11px] font-semibold text-[var(--status-red)]">{error}</span>}
            <ActiveModelIndicator />
          </div>
        </header>
        <ModelControlDomProof />
        {activeTab === "Local" && <LocalModelPanel />}
        {activeTab === "Explorer" && <ExplorerPanel />}
        {activeTab === "Frontier" && <FrontierPanel />}
        {activeTab === "Integrations" && <IntegrationsPanel />}
      </div>
    </div>
  );
}

function ModelControlDomProof() {
  const state = useModelControlStore((store) => store.state);
  const selectedModelId = useModelControlStore((store) => store.selectedModelId);
  const profile = useModelControlStore((store) => store.profile);
  const explorerResults = useModelControlStore((store) => store.explorerResults);
  const selected = state?.models.find((model) => model.id === selectedModelId) ?? state?.models.find((model) => !model.isMmproj) ?? null;
  const gpus = state?.hardware.gpus ?? [];
  const currentVramMb = estimateProjectedVram(selected, profile, gpus);
  const minVramMb = estimateProjectedVram(selected, { ...profile, nGpuLayers: 0 }, gpus);
  const maxVramMb = estimateProjectedVram(selected, { ...profile, nGpuLayers: selected?.layerCount ?? 0 }, gpus);

  return (
    <span
      className="hidden"
      data-model-control-dom-proof="true"
      data-library-count={state?.models.length ?? 0}
      data-embedding-count={state?.embeddingModels.length ?? 0}
      data-hf-count={Math.max(explorerResults.length, state?.explorerResults.length ?? 0)}
      data-vram-projection={currentVramMb}
      data-vram-min={minVramMb}
      data-vram-max={maxVramMb}
      data-tensor-split-ready={Boolean(selected)}
      data-tensor-split-parts={Array.isArray(profile.tensorSplit) ? profile.tensorSplit.length : 0}
      data-runtime-lane={state?.runtime.resolved.lane ?? ""}
      data-runtime-binary={state?.runtime.resolved.binaryFile ?? ""}
      data-runtime-ffmpeg={state?.runtime.ffmpegAvailable ?? false}
      data-runtime-parallel={state?.runtime.recommendedParallel ?? 0}
    />
  );
}

function RuntimeLanePill() {
  const runtime = useModelControlStore((store) => store.state?.runtime ?? null);
  if (!runtime) return null;
  const ffmpegMissing = !runtime.ffmpegAvailable;
  return (
    <div
      data-runtime-lane-pill="true"
      data-runtime-lane={runtime.resolved.lane}
      data-runtime-binary={runtime.resolved.binaryFile}
      data-ffmpeg-available={runtime.ffmpegAvailable}
      title={runtime.resolved.reason}
      className="mono flex h-12 items-center gap-3 rounded-[11px] border border-[var(--border)] bg-[rgba(13,27,46,0.5)] px-4 text-[12px] font-semibold text-[var(--text-secondary)]"
    >
      <span className="text-[var(--accent-cyan)]">{runtime.resolved.laneLabel}</span>
      <span className={ffmpegMissing ? "text-[var(--status-amber)]" : "text-[var(--status-green)]"}>
        ffmpeg {ffmpegMissing ? "missing" : "ok"}
      </span>
      <span>parallel {runtime.recommendedParallel}</span>
    </div>
  );
}

function TabSwitcher({ activeTab, onChange }: { activeTab: ModelControlTab; onChange: (tab: ModelControlTab) => void }) {
  const tabs: ModelControlTab[] = ["Local", "Explorer", "Frontier", "Integrations"];
  return (
    <div data-model-switcher className="grid h-12 w-[420px] grid-cols-4 rounded-[14px] border border-[var(--border)] bg-[rgba(8,14,24,0.5)] p-1">
      {tabs.map((tab) => (
        <button
          key={tab}
          type="button"
          data-model-control-tab={tab}
          data-active={activeTab === tab}
          onClick={() => onChange(tab)}
          className={`rounded-[10px] border-0 bg-transparent text-[14px] font-semibold transition ${
            activeTab === tab
              ? "bg-[rgba(20,34,54,0.78)] text-[var(--text-primary)] shadow-[inset_0_0_0_1px_rgba(77,184,200,0.2)]"
              : "text-[var(--text-muted)]"
          }`}
        >
          {tab}
        </button>
      ))}
    </div>
  );
}

function LocalModelPanel() {
  const state = useModelControlStore((store) => store.state);
  const selectedModelId = useModelControlStore((store) => store.selectedModelId);
  const profile = useModelControlStore((store) => store.profile);
  const selectModel = useModelControlStore((store) => store.selectModel);
  const updateProfile = useModelControlStore((store) => store.updateProfile);
  const setOffloadLayers = useModelControlStore((store) => store.setOffloadLayers);
  const setTensorSplitText = useModelControlStore((store) => store.setTensorSplitText);
  const saveSelectedProfile = useModelControlStore((store) => store.saveSelectedProfile);
  const loadSelectedModel = useModelControlStore((store) => store.loadSelectedModel);
  const unloadActiveModel = useModelControlStore((store) => store.unloadActiveModel);
  const selectEmbeddingModel = useModelControlStore((store) => store.selectEmbeddingModel);
  const [query, setQuery] = useState("");
  const [saving, setSaving] = useState(false);
  const [loading, setLoading] = useState(false);

  const models = state?.models ?? [];
  const selected = models.find((model) => model.id === selectedModelId) ?? models.find((model) => !model.isMmproj) ?? null;
  const filtered = models.filter((model) => model.id.toLowerCase().includes(query.toLowerCase()));
  const projectedVramMb = estimateProjectedVram(selected, profile, state?.hardware.gpus ?? []);
  const layerCount = selected?.layerCount ?? 1;
  const offloadLayers = Math.max(0, Math.min(Number(profile.nGpuLayers ?? 0), layerCount));
  const gpuCount = state?.hardware.gpus.length ?? 0;
  const tensorSplit = tensorSplitTextForGpuCount(profile.tensorSplit, gpuCount);
  const splitError = tensorSplitError(profile.tensorSplit, gpuCount);

  const handleSave = async () => {
    setSaving(true);
    try {
      await saveSelectedProfile();
    } finally {
      setSaving(false);
    }
  };

  const handleLoad = async () => {
    setLoading(true);
    try {
      await loadSelectedModel();
    } finally {
      setLoading(false);
    }
  };

  return (
    <div className="grid min-h-0 flex-1 grid-cols-[300px_minmax(0,1fr)] overflow-hidden" data-model-control-local>
      <aside className="min-h-0 p-2">
        <div className="flex h-full flex-col overflow-hidden rounded-[10px] border border-[var(--glass-border-hi)] bg-[rgba(20,34,54,0.5)] shadow-[0_18px_44px_rgba(0,0,0,0.28)]">
          <div className="flex items-center gap-2 px-3 py-3">
            <Folder size={13} className="text-[var(--accent-cyan)]" />
            <span className="mono text-[10px] font-semibold uppercase tracking-[2px] text-[var(--text-secondary)]">Local Models</span>
            <span data-model-library-count className="mono ml-auto text-[10px] text-[var(--text-muted)]">
              {models.length}
            </span>
          </div>
          <label className="mx-2 mb-2 flex h-9 items-center gap-2 rounded-[8px] border border-[var(--border)] bg-[rgba(8,14,24,0.34)] px-3">
            <Search size={12} className="shrink-0 text-[var(--text-muted)]" />
            <input
              value={query}
              onChange={(event) => setQuery(event.currentTarget.value)}
              placeholder="Search models..."
              className="min-w-0 flex-1 border-0 bg-transparent text-[11.5px] text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
            />
          </label>
          <div className="rail-scroll flex-1 overflow-auto px-2 pb-3">
            {filtered.map((model) => (
              <button
                key={model.id}
                type="button"
                data-model-library-row={model.id}
                data-active={model.id === selected?.id}
                onClick={() => void selectModel(model.id)}
                className={`mb-1.5 w-full rounded-[8px] border px-3 py-2.5 text-left transition ${
                  model.id === selected?.id
                    ? "border-[rgba(77,184,200,0.3)] bg-[rgba(77,184,200,0.08)]"
                    : "border-transparent bg-transparent hover:bg-[rgba(77,184,200,0.04)]"
                }`}
              >
                <div className="flex items-center gap-2">
                  <StatusDot tone={model.id === state?.inferenceStatus.modelId ? "green" : "muted"} pulse={model.id === state?.inferenceStatus.modelId} />
                  <span className="mono min-w-0 flex-1 truncate text-[11px] font-bold text-[var(--text-primary)]">{model.name}</span>
                  <Badge tone={model.isMmproj ? "amber" : "blue"}>{model.isMmproj ? "MMPROJ" : model.quant}</Badge>
                </div>
                <div className="mono mt-1.5 flex items-center justify-between text-[9.5px] text-[var(--text-muted)]">
                  <span>{formatBytes(model.sizeBytes)}</span>
                  <span>{formatDate(model.lastModified)}</span>
                </div>
              </button>
            ))}
          </div>
        </div>
      </aside>
      <section className="min-h-0 overflow-auto px-7 py-6">
        {selected ? (
          <>
            <div className="mb-5 flex items-center gap-3">
              <h1 className="m-0 min-w-0 truncate text-[18px] font-bold text-[var(--text-primary)]">{selected.name}</h1>
              <Badge tone="blue">GGUF</Badge>
              <span className="mono text-[10px] text-[var(--text-muted)]">
                {formatBytes(selected.sizeBytes)} · {selected.layerCount} layers · {selected.contextLength.toLocaleString()} ctx
              </span>
              <span className="ml-auto" />
              <SmallButton tone="blue" onClick={handleSave} disabled={saving}>
                {saving ? "Saving" : "Save"}
              </SmallButton>
              <SmallButton tone="amber" onClick={() => void unloadActiveModel()}>
                Unload
              </SmallButton>
              <SmallButton tone="gold" filled onClick={handleLoad} disabled={loading || Boolean(splitError)}>
                {loading ? "Loading" : "Load Model"}
              </SmallButton>
            </div>
            <div className="mono mb-5 truncate text-[10px] text-[var(--text-secondary)]">{selected.path}</div>
            <div className="grid max-w-[1720px] grid-cols-[minmax(0,1fr)_560px] gap-5">
              <div className="col-span-full flex min-w-0 flex-col gap-4">
                <PanelCard title="Projected VRAM Allocation">
                  <VramMeters projectedVramMb={projectedVramMb} tensorSplit={profile.tensorSplit} />
                </PanelCard>
                <PanelCard title="GPU Offload">
                  <div className="mb-3 flex items-center justify-between">
                    <span data-offload-layers className="mono text-[10px] text-[var(--text-secondary)]">
                      {offloadLayers} / {layerCount} layers
                    </span>
                    <span data-vram-projection={projectedVramMb} className="mono text-[10px] text-[var(--text-secondary)]">
                      projected {formatMb(projectedVramMb)}
                    </span>
                  </div>
                  <div className="grid h-4 gap-0.5" style={{ gridTemplateColumns: `repeat(${layerCount}, minmax(0, 1fr))` }}>
                    {Array.from({ length: layerCount }).map((_, index) => (
                      <div key={index} className={index < offloadLayers ? "bg-[var(--accent-gold)]" : "bg-[rgba(255,255,255,0.06)]"} />
                    ))}
                  </div>
                  <input
                    data-offload-slider
                    data-layer-offload-slider
                    aria-label="GPU offload layers"
                    data-help="Adjust how many model layers run on the GPU. Lower this if VRAM pressure makes inference unstable."
                    type="range"
                    min={0}
                    max={layerCount}
                    value={offloadLayers}
                    onChange={(event) => setOffloadLayers(Number(event.currentTarget.value))}
                    className="mt-3 w-full accent-[var(--accent-gold)]"
                  />
                </PanelCard>
              </div>
              <PanelCard title="Context + Placement">
                <FieldNumber
                  label="Context Size"
                  value={Number(profile.ctxSize ?? selected.contextLength)}
                  min={512}
                  max={selected.contextLength}
                  step={512}
                  onChange={(ctxSize) => updateProfile({ ctxSize })}
                />
                <ToggleRow label="Flash Attention" checked={Boolean(profile.flashAttention)} onChange={(flashAttention) => updateProfile({ flashAttention })} />
                <div className="grid grid-cols-2 gap-3">
                  <SelectRow label="K Cache" value={profile.cacheTypeK ?? "f16"} options={["f16", "q8_0", "q4_0", "q5_1"]} onChange={(cacheTypeK) => updateProfile({ cacheTypeK })} />
                  <SelectRow label="V Cache" value={profile.cacheTypeV ?? "f16"} options={["f16", "q8_0", "q4_0", "q5_1"]} onChange={(cacheTypeV) => updateProfile({ cacheTypeV })} />
                </div>
                <div className="grid grid-cols-2 gap-3">
                  <SelectRow
                    label="MMProj"
                    value={profile.mmproj ?? ""}
                    options={["", ...(state?.mmprojModels.map((model) => model.id) ?? [])]}
                    labels={["None", ...(state?.mmprojModels.map((model) => model.name) ?? [])]}
                    onChange={(mmproj) => updateProfile({ mmproj: mmproj || null })}
                  />
                  <SelectRow
                    label="Embedding"
                    value={profile.embeddingModelId ?? ""}
                    options={["", ...(state?.embeddingModels.map((model) => model.id) ?? [])]}
                    labels={["None", ...(state?.embeddingModels.map((model) => model.name) ?? [])]}
                    onChange={(embeddingModelId) => void selectEmbeddingModel(embeddingModelId || null)}
                    dataKey="embedding-model-select"
                  />
                </div>
                <div className="my-1 h-px bg-[rgba(77,184,200,0.08)]" />
                {splitError && (
                  <p data-tensor-split-error className="mono m-0 text-[10px] font-semibold text-[var(--status-red)]">
                    {splitError}
                  </p>
                )}
                <TensorSplitControls value={tensorSplit} onChange={setTensorSplitText} />
              </PanelCard>
              <PanelCard title="Generation">
                <FieldNumber label="Batch Size" value={Number(profile.batchSize ?? 2048)} min={64} max={8192} step={64} onChange={(batchSize) => updateProfile({ batchSize })} />
                <FieldNumber label="Micro Batch" value={Number(profile.ubatchSize ?? 512)} min={32} max={4096} step={32} onChange={(ubatchSize) => updateProfile({ ubatchSize })} />
                <FieldNumber label="Threads" value={Number(profile.threads ?? 0)} min={0} max={64} step={1} onChange={(threads) => updateProfile({ threads: threads || undefined })} />
                <ToggleRow label="mmap" checked={Boolean(profile.mmap ?? true)} onChange={(mmap) => updateProfile({ mmap })} />
                <ToggleRow label="Keep in memory" checked={Boolean(profile.mlock)} onChange={(mlock) => updateProfile({ mlock })} />
                <ToggleRow label="Embedding Mode" checked={Boolean(profile.embeddingMode)} onChange={(embeddingMode) => updateProfile({ embeddingMode })} />
              </PanelCard>
            </div>
          </>
        ) : (
          <div className="rounded-[10px] border border-[var(--border)] bg-[rgba(13,27,46,0.5)] p-8 text-[13px] text-[var(--text-secondary)]">
            No GGUF models found under the configured data root.
          </div>
        )}
      </section>
    </div>
  );
}

function VramMeters({ projectedVramMb, tensorSplit }: { projectedVramMb: number; tensorSplit?: number[] | null }) {
  const hardware = useModelControlStore((store) => store.state?.hardware ?? null);
  const gpus = hardware?.gpus ?? [];
  const projectedByGpu = splitProjectedVram(projectedVramMb, validTensorSplitForGpuCount(tensorSplit, gpus.length), gpus.length);

  if (gpus.length === 0) {
    return (
      <p data-vram-cpu-only className="mono m-0 text-[10px] text-[var(--text-muted)]">
        CPU-only mode. No detected GPU VRAM allocation is available.
      </p>
    );
  }

  return (
    <>
      {gpus.map((gpu, index) => {
        const projected = projectedByGpu[index] ?? 0;
        const total = Math.max(gpu.vramTotalMb, projected, 1);
        const pct = Math.min(100, Math.round(((gpu.vramUsedMb + projected) / total) * 100));
        return <Meter key={gpu.index} label={`${gpu.name} · ${formatMb(total)}`} value={`${formatMb(gpu.vramUsedMb + projected)} / ${formatMb(total)}`} pct={pct} />;
      })}
      <p className="mono m-0 pt-1 text-[10px] text-[var(--text-muted)]">
        Projected total includes weights, KV cache, compute buffers, and recurrent state overhead.
      </p>
    </>
  );
}

function TensorSplitControls({ value, onChange }: { value: string; onChange: (value: string) => void }) {
  const gpus = useModelControlStore((store) => store.state?.hardware.gpus ?? []);
  const [draft, setDraft] = useState(value);
  useEffect(() => setDraft(value), [value]);

  if (gpus.length === 0) {
    return (
      <div data-tensor-split-control data-tensor-split-mode="cpu" data-tensor-split-row-count={0}>
        <div className="mono mb-1 text-[10px] font-semibold uppercase tracking-[1.1px] text-[var(--text-muted)]">Tensor Split</div>
        <p className="mono m-0 text-[10px] text-[var(--text-muted)]">CPU-only mode. Tensor split is unavailable.</p>
      </div>
    );
  }

  if (gpus.length === 1) {
    return (
      <div data-tensor-split-control data-tensor-split-mode="single" data-tensor-split-row-count={1}>
        <div className="mono mb-1 text-[10px] font-semibold uppercase tracking-[1.1px] text-[var(--text-muted)]">Tensor Split</div>
        <p className="mono m-0 text-[10px] text-[var(--text-muted)]">
          Single GPU detected: {gpus[0]?.name}. Multi-GPU tensor split is unavailable.
        </p>
      </div>
    );
  }

  const parts = draft
    ? draft.split(",").map((part) => part.trim())
    : Array.from({ length: gpus.length }, () => "");
  const invalid = parts.length !== gpus.length || parts.some((part) => {
    const value = Number(part);
    return !Number.isFinite(value) || value < 0;
  });
  const commitDraft = () => onChange(draft);

  return (
    <div data-tensor-split-control data-tensor-split-mode="multi" data-tensor-split-row-count={gpus.length} data-tensor-split-valid={!invalid}>
      <div className="mono mb-1 text-[10px] font-semibold uppercase tracking-[1.1px] text-[var(--text-muted)]">Tensor Split</div>
      <div className="grid grid-cols-2 gap-2">
        {gpus.map((gpu, index) => (
          <label key={gpu.index} className="grid grid-cols-[1fr_72px] items-center gap-2">
            <span className="truncate text-[11.5px] font-semibold text-[var(--text-primary)]">{gpu.name}</span>
            <input
              data-tensor-split-input={index}
              value={parts[index] ?? ""}
              onChange={(event) => {
                const next = [...parts];
                next[index] = event.currentTarget.value;
                setDraft(next.join(","));
              }}
              onBlur={commitDraft}
              onKeyDown={(event) => {
                if (event.key === "Enter") {
                  commitDraft();
                  event.currentTarget.blur();
                }
              }}
              className="h-8 rounded-[7px] border border-[var(--border)] bg-[rgba(20,34,54,0.72)] px-2 text-right text-[12px] font-semibold text-[var(--text-primary)] outline-none"
            />
          </label>
        ))}
      </div>
      {invalid && (
        <p className="mono m-0 pt-1 text-[10px] text-[var(--status-red)]">
          Enter one finite non-negative value per detected GPU.
        </p>
      )}
    </div>
  );
}

function ExplorerPanel() {
  const query = useModelControlStore((store) => store.explorerQuery);
  const fitVramOnly = useModelControlStore((store) => store.fitVramOnly);
  const results = useModelControlStore((store) => store.explorerResults);
  const activeDownload = useModelControlStore((store) => store.activeDownload);
  const searchExplorer = useModelControlStore((store) => store.searchExplorer);
  const downloadExplorerModel = useModelControlStore((store) => store.downloadExplorerModel);
  const totalVramMb = useModelControlStore((store) => store.state?.hardware.totalVramMb ?? 0);
  const [draft, setDraft] = useState(query);

  useEffect(() => {
    void searchExplorer(query, fitVramOnly);
  }, [fitVramOnly, query, searchExplorer]);

  return (
    <section className="min-h-0 flex-1 overflow-auto px-6 py-5" data-model-control-explorer>
      <div className="mb-4 flex items-center gap-3 rounded-[10px] border border-[rgba(58,123,213,0.22)] bg-[rgba(58,123,213,0.05)] px-4 py-3">
        <Cpu size={13} className="text-[var(--accent-blue)]" />
        <SectionLabel tone="blue">Detected VRAM · {formatMb(totalVramMb)}</SectionLabel>
        <span data-hf-result-count={results.length} className="ml-auto mono text-[10px] text-[var(--text-muted)]">
          HuggingFace GGUF explorer
        </span>
      </div>
      <div className="mb-4 grid grid-cols-[minmax(0,1fr)_180px] gap-3">
        <label className="flex h-10 min-w-0 items-center gap-2 rounded-[10px] border border-[var(--border)] bg-[rgba(13,27,46,0.6)] px-3">
          <Search size={13} className="shrink-0 text-[var(--text-muted)]" />
          <input
            value={draft}
            onChange={(event) => setDraft(event.currentTarget.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter") void searchExplorer(draft, fitVramOnly);
            }}
            placeholder="Search HuggingFace GGUF models..."
            className="min-w-0 flex-1 border-0 bg-transparent text-[12.5px] text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
          />
        </label>
        <button
          type="button"
          data-fit-vram-filter={fitVramOnly}
          onClick={() => void searchExplorer(draft, !fitVramOnly)}
          className="rounded-[9px] border border-[var(--border)] bg-[rgba(13,27,46,0.6)] px-3 text-[12px] font-semibold text-[var(--text-secondary)]"
        >
          Fits VRAM
        </button>
      </div>
      <div className="grid grid-cols-[minmax(0,1fr)_300px] gap-5">
        <div className="flex min-w-0 flex-col gap-3">
          {results.map((model) => (
            <ExplorerModelCard key={model.id} model={model} onDownload={() => void downloadExplorerModel(model)} />
          ))}
        </div>
        <aside className="sticky top-0 h-fit rounded-[12px] border border-[var(--border)] bg-[rgba(13,27,46,0.62)] p-4">
          <SectionLabel tone="gold">Download Queue</SectionLabel>
          <div className="mt-3 rounded-[10px] border border-[rgba(201,168,76,0.18)] bg-[rgba(201,168,76,0.06)] p-3" data-download-queue>
            {activeDownload ? (
              <>
                <div className="text-[12px] font-semibold text-[var(--text-primary)]">{activeDownload.modelName}</div>
                <div className="mono mt-1 text-[10px] text-[var(--text-muted)]">{activeDownload.filename}</div>
                <Meter label={activeDownload.status} value={`${Math.round(activeDownload.percent)}%`} pct={activeDownload.percent} />
              </>
            ) : (
              <div className="mono text-[10px] text-[var(--text-muted)]">No active downloads</div>
            )}
          </div>
        </aside>
      </div>
    </section>
  );
}

function ExplorerModelCard({ model, onDownload }: { model: HuggingFaceExplorerResult; onDownload: () => void }) {
  const caps = [
    model.vision ? "vision" : null,
    model.tools ? "tools" : null,
    model.reasoning ? "reasoning" : null,
  ].filter((cap): cap is string => Boolean(cap));
  return (
    <article data-hf-result-row={model.id} className="grid grid-cols-[42px_minmax(0,1fr)_auto] items-start gap-4 rounded-[12px] border border-[var(--border)] bg-[rgba(13,27,46,0.52)] p-4">
      <div className="flex h-10 w-10 items-center justify-center rounded-[8px] border text-[15px] font-bold" style={{ borderColor: toneAlpha("blue", 0.45), background: toneAlpha("blue", 0.14), color: toneVar.blue }}>
        {model.family.slice(0, 1)}
      </div>
      <div className="min-w-0">
        <div className="mb-1 flex flex-wrap items-center gap-2">
          <h2 className="m-0 text-[14px] font-semibold text-[var(--text-primary)]">{model.name}</h2>
          <Badge tone={model.fitsDetectedVram ? "green" : "amber"}>{model.fitsDetectedVram ? "Fits" : "Large"}</Badge>
        </div>
        <p className="m-0 text-[12px] leading-5 text-[var(--text-secondary)]">{model.description}</p>
        <div className="mt-3 flex flex-wrap items-center gap-2">
          {caps.map((cap) => (
            <Badge key={cap} tone="gold">{cap}</Badge>
          ))}
          <Badge tone="blue">{model.quantization}</Badge>
          <span className="mono text-[10.5px] text-[var(--text-secondary)]">{model.requiredVramGb.toFixed(1)} GB VRAM</span>
        </div>
      </div>
      <div className="flex flex-col items-end gap-2">
        <SmallButton tone="blue">
          <span className="inline-flex items-center gap-1.5"><ExternalLink size={10} /> Card</span>
        </SmallButton>
        <SmallButton tone="gold" filled onClick={onDownload}>
          <span className="inline-flex items-center gap-1.5"><Download size={10} /> Download</span>
        </SmallButton>
      </div>
    </article>
  );
}

function FrontierPanel() {
  const providers = useFrontierStore((state) => state.providers);
  const refresh = useFrontierStore((state) => state.refresh);
  const error = useFrontierStore((state) => state.error);
  const statusMessage = useFrontierStore((state) => state.statusMessage);
  const { refresh: refreshSubscription, refreshModels: refreshSubscriptionModels, error: subscriptionError, statusMessage: subscriptionStatusMessage } = useSubscription();
  const bannerMessage = error ?? subscriptionError ?? statusMessage ?? subscriptionStatusMessage;
  const bannerTone = error || subscriptionError ? toneVar.red : toneVar.green;

  useEffect(() => {
    void refresh();
    void refreshSubscription();
    void refreshSubscriptionModels();
  }, [refresh, refreshSubscription, refreshSubscriptionModels]);

  return (
    <section
      className="min-h-0 flex-1 overflow-auto px-7 py-6"
      data-model-control-frontier
      data-frontier-panel
      data-frontier-card-count={providers.length}
    >
      <div className="mb-5">
        <h1 className="m-0 text-[18px] font-semibold text-[var(--text-primary)]">Frontier Models</h1>
        <p className="m-0 mt-1 max-w-[760px] text-[12.5px] leading-5 text-[var(--text-muted)]">Connect API keys or an existing subscription while keeping local models as the default runtime.</p>
        {bannerMessage && (
          <div className="mt-2 text-[11.5px] font-semibold" style={{ color: bannerTone }}>
            {bannerMessage}
          </div>
        )}
      </div>
      <div className="grid max-w-[1180px] grid-cols-[minmax(0,1fr)_320px] gap-5">
        <div className="flex min-w-0 flex-col gap-3">
          {providers.map((provider) => (
            <ProviderCard key={provider.id} provider={provider} />
          ))}
        </div>
        <PanelCard title="Routing Policy">
          <SelectRow label="Default" value="local-first" options={["local-first", "frontier-first"]} labels={["Local first", "Frontier first"]} onChange={() => undefined} />
          <SelectRow label="Fallback" value="openrouter" options={["openrouter", "none"]} labels={["OpenRouter", "None"]} onChange={() => undefined} />
          <div className="rounded-[8px] border border-[rgba(77,184,200,0.16)] bg-[rgba(77,184,200,0.05)] p-3" data-frontier-key-storage="keyring">
            <div className="flex items-center gap-2">
              <ShieldCheck size={13} className="text-[var(--accent-cyan)]" />
              <span className="text-[12px] font-semibold text-[var(--text-primary)]">Key Storage</span>
            </div>
            <p className="m-0 mt-2 text-[11.5px] leading-5 text-[var(--text-secondary)]">Provider credentials are surfaced here only as connection state.</p>
          </div>
        </PanelCard>
      </div>
    </section>
  );
}

function IntegrationsPanel() {
  const { state: ttsState, providers, refresh: refreshTts, selectEngine, connectCloud, disconnectCloud, statusMessage: ttsStatusMessage } = useTts();
  const messagingState = useMessagingStore((store) => store.state);
  const messagingBridges = useMessagingStore((store) => store.bridges);
  const refreshMessaging = useMessagingStore((store) => store.refresh);
  const connectMessaging = useMessagingStore((store) => store.connect);
  const disconnectMessaging = useMessagingStore((store) => store.disconnect);
  const messagingStatusMessage = useMessagingStore((store) => store.statusMessage);

  useEffect(() => {
    void refreshTts().catch(() => undefined);
    void refreshMessaging().catch(() => undefined);
  }, [refreshMessaging, refreshTts]);

  return (
    <section
      className="min-h-0 flex-1 overflow-auto px-6 py-5"
      data-model-control-integrations
      data-tts-panel="true"
      data-tts-provider-count={providers.length}
      data-tts-ffmpeg={ttsState?.ffmpegAvailable ?? false}
      data-tts-recommended-engine={ttsState?.recommendedEngine ?? ""}
      data-tts-managed-spawn-count={ttsState?.managedSpawnCount ?? 0}
      data-messaging-panel="true"
      data-messaging-bridge-count={messagingBridges.length}
      data-messaging-sidecar-localhost={messagingState?.sidecar.boundToLocalhost ?? false}
      data-messaging-rust-orchestrator={messagingState?.sidecar.rustOrchestrator ?? false}
      data-messaging-lifecycle={messagingState?.sidecar.lifecycleTiedToApp ?? false}
    >
      <div className="mb-5 flex items-start justify-between gap-4">
        <div>
          <h1 className="m-0 text-[18px] font-semibold text-[var(--text-primary)]">Integrations</h1>
          <p className="m-0 mt-1 max-w-[760px] text-[12.5px] leading-5 text-[var(--text-muted)]">{ttsState?.hardwareRecommendation ?? "Voice engines and messaging bridges load through managed sidecars."}</p>
        </div>
        <div className="mono rounded-[8px] border border-[var(--border)] bg-[rgba(8,14,24,0.45)] px-3 py-2 text-[10px] text-[var(--text-secondary)]">
          ffmpeg {ttsState?.ffmpegAvailable ? "ok" : "missing"} · bridge {messagingState?.sidecar.started ? "online" : "idle"}
        </div>
      </div>
      {(ttsStatusMessage || messagingStatusMessage) && <div className="mb-3 text-[11.5px] font-semibold text-[var(--status-green)]">{messagingStatusMessage ?? ttsStatusMessage}</div>}
      <div className="grid max-w-[1320px] grid-cols-[minmax(0,1fr)_360px] gap-5">
        <div className="flex min-w-0 flex-col gap-5">
          <div className="flex min-w-0 flex-col gap-3">
            <SectionLabel>Messaging Bridges</SectionLabel>
            {messagingBridges.map((bridge) => (
              <MessagingBridgeCard
                key={bridge.id}
                bridge={bridge}
                onConnect={() => void connectMessaging(bridge.id, bridge.requiresToken ? `${bridge.id}-ui-token` : undefined)}
                onDisconnect={() => void disconnectMessaging(bridge.id)}
              />
            ))}
          </div>
          <div className="flex min-w-0 flex-col gap-3">
            <SectionLabel>Voice Engines</SectionLabel>
            {providers.map((provider) => (
              <TtsProviderCard
                key={provider.id}
                provider={provider}
                onSelect={() => void selectEngine(provider.id)}
                onConnect={() =>
                  void (provider.requiresApiKey
                    ? connectCloud(provider.id, "tts-ui-placeholder-key")
                    : selectEngine(provider.id))
                }
                onDisconnect={() => void disconnectCloud(provider.id)}
              />
            ))}
          </div>
        </div>
        <PanelCard title="Runtime">
          <div className="rounded-[8px] border border-[rgba(77,184,200,0.16)] bg-[rgba(77,184,200,0.05)] p-3" data-messaging-runtime-card="true">
            <div className="flex items-center gap-2">
              <MessageCircle size={14} className="text-[var(--accent-cyan)]" />
              <span className="text-[12px] font-semibold text-[var(--text-primary)]">Node Bridge Sidecar</span>
            </div>
            <div className="mono mt-2 text-[10px] text-[var(--text-muted)]">
              {messagingState?.sidecar.localChannel ?? "127.0.0.1:0"} · Rust orchestrated
            </div>
          </div>
          <div className="flex items-center gap-2 rounded-[8px] border border-[rgba(77,184,200,0.16)] bg-[rgba(77,184,200,0.05)] p-3">
            <Volume2 size={14} className="text-[var(--accent-cyan)]" />
            <div className="min-w-0">
              <div className="text-[12px] font-semibold text-[var(--text-primary)]">{ttsState?.settings.selectedEngine ?? "kokoro"}</div>
              <div className="mono mt-1 text-[10px] text-[var(--text-muted)]">{ttsState?.settings.ttsRoute ?? "cpu"} route</div>
            </div>
          </div>
          <div className="rounded-[8px] border border-[rgba(201,168,76,0.18)] bg-[rgba(201,168,76,0.06)] p-3" data-tts-key-storage="keyring">
            <div className="flex items-center gap-2">
              <ShieldCheck size={13} className="text-[var(--accent-gold)]" />
              <span className="text-[12px] font-semibold text-[var(--text-primary)]">Key Storage</span>
            </div>
            <p className="m-0 mt-2 text-[11.5px] leading-5 text-[var(--text-secondary)]">Cloud cards only expose connection state.</p>
          </div>
        </PanelCard>
      </div>
    </section>
  );
}

function MessagingBridgeCard({
  bridge,
  onConnect,
  onDisconnect,
}: {
  bridge: MessagingBridge;
  onConnect: () => void;
  onDisconnect: () => void;
}) {
  const tone: Tone = bridge.connected ? "green" : bridge.requiresToken ? "amber" : "cyan";
  return (
    <article
      data-messaging-bridge-card={bridge.id}
      data-messaging-connected={bridge.connected}
      data-messaging-status={bridge.status}
      data-messaging-allowlist-default={bridge.allowlistDefaultOnly}
      data-messaging-warning={bridge.allowlistExpansionWarning}
      data-messaging-keyring-target={bridge.tokenKeyringTarget ?? ""}
      data-messaging-secret-returned={bridge.tokenReturnedToRenderer}
      data-messaging-whatsapp-qr={bridge.whatsappQr ?? ""}
      data-messaging-managed-sidecar={bridge.managedSidecar}
      data-messaging-sidecar-localhost={bridge.sidecarBoundToLocalhost}
      data-messaging-secondary-state={bridge.secondaryStateSignal}
      className="rounded-[11px] border border-[var(--glass-border)] bg-[rgba(13,27,46,0.42)] p-4"
    >
      <div className="flex items-start gap-3">
        <div
          className="flex h-10 w-10 shrink-0 items-center justify-center rounded-[8px] border"
          style={{ borderColor: toneAlpha(tone, 0.42), background: toneAlpha(tone, 0.12), color: toneVar[tone] }}
        >
          {bridge.id === "whatsapp" ? <QrCode size={15} /> : <MessageCircle size={15} />}
        </div>
        <div className="min-w-0 flex-1">
          <h3 className="m-0 truncate text-[13px] font-semibold text-[var(--text-primary)]">{bridge.label}</h3>
          <div className="mono mt-1 text-[10px]" style={{ color: toneVar[tone] }}>
            {bridge.status} · {bridge.secondaryStateSignal}
          </div>
          <div className="mt-2 flex flex-wrap gap-1">
            {bridge.allowlist.map((account) => (
              <span key={account} className="rounded-[6px] border border-[var(--border)] px-2 py-1 text-[10px] text-[var(--text-secondary)]">
                {account}
              </span>
            ))}
          </div>
        </div>
        <SmallButton tone={bridge.connected ? "red" : tone} onClick={bridge.connected ? onDisconnect : onConnect}>
          {bridge.connected ? "Disconnect" : bridge.id === "whatsapp" ? "Pair" : "Connect"}
        </SmallButton>
      </div>
    </article>
  );
}

function TtsProviderCard({
  provider,
  onSelect,
  onConnect,
  onDisconnect,
}: {
  provider: TtsProvider;
  onSelect: () => void;
  onConnect: () => void;
  onDisconnect: () => void;
}) {
  const tone: Tone = provider.selected ? "cyan" : provider.connected ? "green" : provider.requiresApiKey ? "amber" : "muted";
  return (
    <article
      data-tts-provider-card={provider.id}
      data-tts-provider-kind={provider.kind}
      data-tts-connected={provider.connected}
      data-tts-selected={provider.selected}
      data-tts-managed-sidecar={provider.managedSidecar}
      data-tts-keyring-only={!provider.secretsReturnedToRenderer}
      data-tts-allows-clone={provider.allowsClone}
      className="rounded-[11px] border border-[var(--glass-border)] bg-[rgba(13,27,46,0.42)] p-4"
    >
      <div className="flex items-start gap-3">
        <div
          className="flex h-10 w-10 shrink-0 items-center justify-center rounded-[8px] border text-[15px] font-bold"
          style={{ borderColor: toneAlpha(tone, 0.42), background: toneAlpha(tone, 0.12), color: toneVar[tone] }}
        >
          {provider.kind === "local" ? <Mic size={15} /> : <KeyRound size={15} />}
        </div>
        <div className="min-w-0 flex-1">
          <h3 className="m-0 truncate text-[13px] font-semibold text-[var(--text-primary)]">{provider.label}</h3>
          <div className="mono mt-1 text-[10px]" style={{ color: toneVar[tone] }}>
            {provider.status} · {provider.recommendation}
          </div>
          <div className="mt-2 flex flex-wrap gap-1">
            {provider.voices.map((voice) => (
              <span key={voice} className="rounded-[6px] border border-[var(--border)] px-2 py-1 text-[10px] text-[var(--text-secondary)]">
                {voice}
              </span>
            ))}
          </div>
        </div>
        <div className="flex shrink-0 gap-1">
          <SmallButton tone={provider.selected ? "green" : "cyan"} onClick={onSelect}>
            {provider.selected ? "Active" : "Use"}
          </SmallButton>
          <SmallButton tone={provider.connected ? "red" : "gold"} onClick={provider.connected && provider.requiresApiKey ? onDisconnect : onConnect}>
            {provider.connected ? "Disconnect" : "Connect"}
          </SmallButton>
        </div>
      </div>
    </article>
  );
}

const frontierTone: Record<FrontierProviderId, Tone> = {
  openai: "green",
  chatgpt: "cyan",
  anthropic: "amber",
  google: "blue",
  openrouter: "gold",
};

const frontierLetter: Record<FrontierProviderId, string> = {
  openai: "O",
  chatgpt: "C",
  anthropic: "A",
  google: "G",
  openrouter: "R",
};

function ProviderCard({ provider }: { provider: FrontierProviderCard }) {
  const [apiKey, setApiKey] = useState("");
  const [busy, setBusy] = useState(false);
  const connect = useFrontierStore((state) => state.connect);
  const disconnect = useFrontierStore((state) => state.disconnect);
  const setEnabled = useFrontierStore((state) => state.setEnabled);
  const { status: subscriptionStatus, startDeviceFlow: startSubscriptionDeviceFlow, cancelDeviceFlow: cancelSubscriptionDeviceFlow, disconnect: disconnectSubscription } = useSubscription();
  const tone = frontierTone[provider.id];
  const isSubscription = provider.kind === "subscription" && provider.id === "chatgpt";
  const subscriptionPending = Boolean(isSubscription && subscriptionStatus?.pendingAuth);
  const subscriptionConnected = Boolean(isSubscription && subscriptionStatus?.connected);
  const subscriptionNeedsReauth = Boolean(isSubscription && subscriptionStatus?.needsReauth);
  const subscriptionModelCount = isSubscription ? subscriptionStatus?.modelCount ?? provider.modelCount : provider.modelCount;
  const subscriptionEndpoint = isSubscription ? subscriptionStatus?.responsesEndpoint ?? "" : "";
  const connected = isSubscription ? subscriptionConnected : provider.connected;
  const statusTone: Tone = connected ? tone : subscriptionPending ? "amber" : subscriptionNeedsReauth ? "red" : "muted";
  const statusText = isSubscription
    ? subscriptionPending
      ? "Device flow pending"
      : connected
        ? "Connected"
        : subscriptionNeedsReauth
          ? "Re-auth needed"
          : "Not connected"
    : connected
      ? "Connected"
      : "Not connected";

  const handleConnect = async () => {
    setBusy(true);
    try {
      if (isSubscription) {
        await startSubscriptionDeviceFlow();
      } else {
        await connect(provider.id, apiKey);
        setApiKey("");
      }
    } finally {
      setBusy(false);
    }
  };

  const handleDisconnect = async () => {
    setBusy(true);
    try {
      if (isSubscription) {
        if (subscriptionPending) {
          await cancelSubscriptionDeviceFlow();
        } else {
          await disconnectSubscription();
        }
      } else {
        await disconnect(provider.id);
      }
    } finally {
      setBusy(false);
    }
  };

  return (
    <article
      data-frontier-card={provider.id}
      data-provider-kind={provider.kind}
      data-provider-enabled={provider.enabled}
      data-provider-connected={connected}
      data-model-count={subscriptionModelCount}
      data-subscription-oauth-card={isSubscription ? "chatgpt" : undefined}
      data-subscription-connected={isSubscription ? connected : undefined}
      data-subscription-pending={isSubscription ? subscriptionPending : undefined}
      data-subscription-reauth={isSubscription ? subscriptionNeedsReauth : undefined}
      data-subscription-model-count={isSubscription ? subscriptionModelCount : undefined}
      data-subscription-responses-endpoint={isSubscription ? subscriptionEndpoint : undefined}
      className="rounded-[8px] border p-4"
      style={{ borderColor: connected || subscriptionPending ? toneAlpha(statusTone, 0.32) : "var(--border)", background: connected || subscriptionPending ? toneAlpha(statusTone, 0.06) : "rgba(13,27,46,0.5)" }}
    >
      <div className="flex items-start gap-3">
        <div className="flex h-9 w-9 shrink-0 items-center justify-center rounded-[8px] border text-[15px] font-bold" style={{ borderColor: toneAlpha(tone, 0.45), background: toneAlpha(tone, 0.14), color: toneVar[tone] }}>
          {frontierLetter[provider.id]}
        </div>
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <h2 className="m-0 text-[13.5px] font-semibold text-[var(--text-primary)]">{provider.label}</h2>
            <Badge tone={provider.kind === "subscription" ? "cyan" : tone}>{provider.kind === "subscription" ? "subscription" : "api key"}</Badge>
            <Badge tone={provider.enabled ? "green" : "muted"}>{provider.enabled ? "enabled" : "disabled"}</Badge>
          </div>
          <p className="m-0 mt-1 text-[11.5px] leading-5 text-[var(--text-muted)]">{provider.description}</p>
          <div className="mt-2 flex flex-wrap items-center gap-2">
            <StatusDot tone={statusTone} pulse={connected || subscriptionPending} />
            <span data-subscription-status={isSubscription ? statusText : undefined} className="mono text-[10.5px]" style={{ color: toneVar[statusTone] }}>{statusText}</span>
            {provider.account && <span className="mono text-[10.5px] text-[var(--text-secondary)]">{provider.account}</span>}
            <span className="mono text-[10.5px] text-[var(--text-secondary)]">{subscriptionModelCount} models</span>
          </div>
          {isSubscription && subscriptionStatus?.pending && (
            <div
              className="mt-3 flex max-w-[560px] flex-wrap items-center gap-2 rounded-[8px] border border-[rgba(217,144,58,0.22)] bg-[rgba(217,144,58,0.07)] px-3 py-2"
              data-subscription-pending-code={subscriptionStatus.pending.userCode}
            >
              <span className="mono text-[11px] font-semibold text-[var(--status-amber)]">{subscriptionStatus.pending.userCode}</span>
              <a
                href={subscriptionStatus.pending.verificationUriComplete}
                target="_blank"
                rel="noreferrer"
                className="inline-flex items-center gap-1.5 text-[11px] font-semibold text-[var(--accent-cyan)]"
              >
                <ExternalLink size={10} /> Open
              </a>
            </div>
          )}
          {provider.error && <div className="mt-2 text-[11px] font-semibold text-[var(--status-red)]">{provider.error}</div>}
          {isSubscription && subscriptionStatus?.lastError && <div className="mt-2 text-[11px] font-semibold text-[var(--status-red)]">{subscriptionStatus.lastError}</div>}
          <label className="mt-3 flex items-center gap-2 text-[11.5px] font-semibold text-[var(--text-primary)]">
            <input
              data-frontier-feature-toggle={provider.id}
              type="checkbox"
              aria-label={`${provider.label} feature flag`}
              data-help={`Toggle the ${provider.label} feature flag.`}
              checked={provider.enabled}
              onChange={(event) => void setEnabled(provider.id, event.currentTarget.checked).catch(() => undefined)}
              className="h-4 w-4 accent-[var(--accent-gold)]"
            />
            Feature flag
          </label>
          {provider.kind === "api-key" && (
            <div className="mt-3 flex max-w-[560px] flex-wrap items-center gap-2">
              <div className="relative min-w-[220px] flex-1">
                <KeyRound size={12} className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-[var(--text-muted)]" />
                <input
                  data-frontier-key-input={provider.id}
                  value={apiKey}
                  type="password"
                  autoComplete="off"
                  spellCheck={false}
                  placeholder={`${provider.label} key`}
                  onChange={(event) => setApiKey(event.currentTarget.value)}
                  className="h-9 w-full rounded-[7px] border border-[var(--border)] bg-[rgba(20,34,54,0.72)] pl-8 pr-3 text-[12px] font-semibold text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
                />
              </div>
              <SmallButton tone={tone} filled disabled={busy || apiKey.trim().length === 0} onClick={handleConnect}>
                <span className="inline-flex items-center gap-1.5"><KeyRound size={11} /> Connect</span>
              </SmallButton>
            </div>
          )}
        </div>
        {provider.kind === "api-key" ? (
          <SmallButton tone={connected ? "red" : tone} disabled={busy || !connected} onClick={handleDisconnect}>
            <span className="inline-flex items-center gap-1.5"><Power size={11} /> Disconnect</span>
          </SmallButton>
        ) : (
          <SmallButton
            tone={subscriptionPending ? "amber" : connected ? "red" : "cyan"}
            filled={!subscriptionPending && !connected}
            disabled={busy}
            onClick={subscriptionPending || connected ? handleDisconnect : handleConnect}
            data-subscription-connect={!subscriptionPending && !connected ? "true" : undefined}
            data-subscription-cancel={subscriptionPending ? "true" : undefined}
            data-subscription-disconnect={connected ? "true" : undefined}
          >
            <span className="inline-flex items-center gap-1.5">
              {subscriptionPending || connected ? <Power size={11} /> : <LogIn size={11} />}
              {subscriptionPending ? "Cancel" : connected ? "Disconnect" : "Connect"}
            </span>
          </SmallButton>
        )}
      </div>
    </article>
  );
}

function PanelCard({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="rounded-[12px] border border-[var(--border)] bg-[rgba(13,27,46,0.58)] p-4">
      <div className="mono mb-4 text-[10px] font-semibold uppercase tracking-[1.5px] text-[var(--text-muted)]">{title}</div>
      <div className="flex flex-col gap-3">{children}</div>
    </section>
  );
}

function FieldNumber({ label, value, min, max, step, onChange }: { label: string; value: number; min: number; max: number; step: number; onChange: (value: number) => void }) {
  return (
    <label className="grid grid-cols-[1fr_110px] items-center gap-3">
      <span className="text-[12.5px] font-semibold text-[var(--text-primary)]">{label}</span>
      <input
        aria-label={label}
        data-help={`Set ${label}.`}
        value={Number.isFinite(value) ? value : 0}
        min={min}
        max={max}
        step={step}
        type="number"
        onChange={(event) => onChange(Number(event.currentTarget.value))}
        className="h-8 rounded-[7px] border border-[var(--border)] bg-[rgba(20,34,54,0.75)] px-2 text-right text-[12px] font-semibold text-[var(--text-primary)] outline-none"
      />
    </label>
  );
}

function SelectRow({ label, value, options, labels, onChange, dataKey }: { label: string; value: string; options: string[]; labels?: string[]; onChange: (value: string) => void; dataKey?: string }) {
  return (
    <label className="block">
      <span className="mono mb-1.5 block text-[10px] font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)]">{label}</span>
      <select
        data-model-control-select={dataKey ?? label}
        value={value}
        onChange={(event) => onChange(event.currentTarget.value)}
        className="h-9 w-full rounded-[8px] border border-[var(--border)] bg-[rgba(20,34,54,0.72)] px-3 text-[12px] font-semibold text-[var(--text-primary)] outline-none"
      >
        {options.map((option, index) => (
          <option key={`${label}-${option || "none"}`} value={option}>
            {labels?.[index] ?? option}
          </option>
        ))}
      </select>
    </label>
  );
}

function ToggleRow({ label, checked, onChange }: { label: string; checked: boolean; onChange: (checked: boolean) => void }) {
  return (
    <label className="flex items-center gap-2 py-2">
      <span className="text-[12px] font-semibold text-[var(--text-primary)]">{label}</span>
      <span className="ml-auto" />
      <input
        type="checkbox"
        aria-label={label}
        data-help={`Toggle ${label}.`}
        checked={checked}
        onChange={(event) => onChange(event.currentTarget.checked)}
        className="h-4 w-4 accent-[var(--accent-gold)]"
      />
    </label>
  );
}

function Meter({ label, value, pct }: { label: string; value: string; pct: number }) {
  return (
    <div>
      <div className="mono mb-1.5 flex items-center justify-between text-[10px] text-[var(--text-secondary)]">
        <span>{label}</span>
        <span>{value}</span>
      </div>
      <div className="h-1.5 rounded-full bg-[rgba(255,255,255,0.06)]">
        <div className="h-full rounded-full bg-[var(--accent-gold)] shadow-[0_0_8px_rgba(201,168,76,0.38)]" style={{ width: `${Math.max(0, Math.min(100, pct))}%` }} />
      </div>
    </div>
  );
}

function Badge({ children, tone = "cyan" }: { children: ReactNode; tone?: Tone }) {
  return (
    <span className="mono inline-flex h-5 items-center rounded-[6px] border px-2 text-[9px] font-semibold uppercase tracking-[0.8px]" style={{ borderColor: toneAlpha(tone, 0.34), color: toneVar[tone], background: toneAlpha(tone, 0.08) }}>
      {children}
    </span>
  );
}

type SmallButtonProps = {
  children: ReactNode;
  tone?: Tone;
  filled?: boolean;
} & Omit<ButtonHTMLAttributes<HTMLButtonElement>, "children" | "type">;

function SmallButton({ children, tone = "cyan", filled = false, disabled = false, onClick, ...buttonProps }: SmallButtonProps) {
  return (
    <button
      {...buttonProps}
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

function StatusDot({ tone = "green", pulse = false }: { tone?: Tone; pulse?: boolean }) {
  return <span className={`inline-block h-1.5 w-1.5 shrink-0 rounded-full ${pulse ? "animate-pulse" : ""}`} style={{ background: toneVar[tone], boxShadow: pulse ? `0 0 8px ${toneVar[tone]}` : undefined }} />;
}

function SectionLabel({ children, tone = "cyan" }: { children: ReactNode; tone?: Tone }) {
  return <span className="mono text-[10px] font-semibold uppercase tracking-[1.3px]" style={{ color: toneVar[tone] }}>{children}</span>;
}

function estimateProjectedVram(model: ModelLibraryEntry | null, profile: Pick<ModelProfile, "nGpuLayers" | "ctxSize">, gpus: ModelGpuInfo[]) {
  if (!model) return 0;
  const layers = Math.max(0, Math.min(Number(profile.nGpuLayers ?? 0), model.layerCount || 1));
  const layerFraction = layers / Math.max(model.layerCount || 1, 1);
  const weightMb = model.sizeMb * layerFraction;
  const kvMb = Math.max(1, Math.round((Number(profile.ctxSize ?? model.contextLength) / 1024) * 6));
  const overhead = gpus.length > 1 ? 512 : 256;
  return Math.round(weightMb + kvMb + overhead);
}

function tensorSplitTextForGpuCount(tensorSplit: number[] | null | undefined, gpuCount: number) {
  return gpuCount > 1 && tensorSplit?.length ? tensorSplit.join(", ") : "";
}

function validTensorSplitForGpuCount(tensorSplit: number[] | null | undefined, gpuCount: number) {
  if (!tensorSplit?.length) return null;
  if (gpuCount <= 1) return null;
  if (tensorSplit.length !== gpuCount) return null;
  if (tensorSplit.some((value) => !Number.isFinite(value) || value < 0)) return null;
  return tensorSplit;
}

function tensorSplitError(tensorSplit: number[] | null | undefined, gpuCount: number) {
  if (gpuCount <= 1 || !tensorSplit?.length) return null;
  if (tensorSplit.length !== gpuCount) {
    return `Tensor split has ${tensorSplit.length} entries for ${gpuCount} detected GPUs.`;
  }
  if (tensorSplit.some((value) => !Number.isFinite(value) || value < 0)) {
    return "Tensor split values must be finite non-negative numbers.";
  }
  return null;
}

function splitProjectedVram(projectedVramMb: number, tensorSplit: number[] | null | undefined, gpuCount: number) {
  if (gpuCount <= 0) return [];
  if (gpuCount === 1) return [projectedVramMb];
  const weights = Array.from({ length: gpuCount }, (_, index) => {
    const value = Number(tensorSplit?.[index] ?? (index === 0 ? 1 : 0));
    return Number.isFinite(value) && value > 0 ? value : 0;
  });
  const total = weights.reduce((sum, value) => sum + value, 0);
  if (total <= 0) return weights.map((_, index) => (index === 0 ? projectedVramMb : 0));
  let allocated = 0;
  return weights.map((weight, index) => {
    if (index === weights.length - 1) return Math.max(0, projectedVramMb - allocated);
    const share = Math.round((projectedVramMb * weight) / total);
    allocated += share;
    return share;
  });
}

function formatBytes(bytes: number) {
  if (bytes >= 1_073_741_824) return `${(bytes / 1_073_741_824).toFixed(1)} GB`;
  if (bytes >= 1_048_576) return `${(bytes / 1_048_576).toFixed(1)} MB`;
  return `${bytes.toLocaleString()} B`;
}

function formatMb(mb: number) {
  if (mb >= 1024) return `${(mb / 1024).toFixed(1)} GB`;
  return `${Math.round(mb).toLocaleString()} MB`;
}

function formatDate(value: string) {
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  return date.toLocaleDateString(undefined, { month: "short", day: "numeric" });
}
