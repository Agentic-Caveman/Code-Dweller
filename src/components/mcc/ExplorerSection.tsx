import { isAdaptivePlacement } from "../modelControlSettings";
import { useEffect, useMemo, useState } from "react";
import {
  Brain,
  Check,
  Copy,
  Download,
  ExternalLink,
  Eye,
  Heart,
  Pause,
  Play,
  Search,
  Wrench,
  X,
} from "lucide-react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { checkHuggingFaceRepoAccess, getHuggingFaceState, openHuggingFaceIntegration, type HuggingFaceAccountState, type HuggingFaceRepoAccess } from "../../ipc/huggingface";
import { Dropdown } from "../ui/Dropdown";
import { MarkdownView } from "../ui/MarkdownView";
import {
  Badge,
  formatBytes,
  formatMb,
  IconButton,
  Meter,
  SectionLabel,
  SmallButton,
  toneAlpha,
  toneVar,
} from "./primitives";
import {
  downloadJobsFor,
  downloadChoices,
  companionLabel,
  EXPLORER_SORT_LABELS,
  groupRepoFiles,
  FIT_LABEL,
  FIT_TONE,
  formatCompact,
  formatContext,
  formatParams,
  projectorFor,
  relativeTime,
  sortResults,
  type ExplorerGgufFile,
  type ExplorerSort,
} from "./explorerViews";
import { useModelControlStore } from "../../stores/modelControlStore";
import { localLogoKey } from "../../models/modelCatalog";
import { ProviderLogo } from "../model/ProviderLogo";
import type { HuggingFaceExplorerResult, ModelDownloadProgress, ModelGpuInfo } from "../../ipc/modelControl";

/**
 * The Explorer.
 *
 * It used to be a column of tall cards, each of which could unfold a raw dump
 * of every `.gguf` in the repo — twenty-five monospace rows including three
 * that were the vision projector wearing a quant's name — and then offer the
 * same list again in a dropdown to actually pick from. Nothing on screen said
 * what a model was, who made it, whether anyone else used it, or what would
 * happen if you ran it on this machine.
 *
 * So: a list you can scan, and a pane that answers those questions for the one
 * you picked. The choice of quantisation is one control, organised by a per-GPU
 * weight estimate, while the repo's own card carries the rest.
 */
export function ExplorerSection() {
  const query = useModelControlStore((store) => store.explorerQuery);
  const fitVramOnly = useModelControlStore((store) => store.fitVramOnly);
  const results = useModelControlStore((store) => store.explorerResults);
  const nextCursor = useModelControlStore((store) => store.explorerNextCursor);
  const searchLoading = useModelControlStore((store) => store.explorerSearchLoading);
  const searchError = useModelControlStore((store) => store.explorerSearchError);
  const sort = useModelControlStore((store) => store.explorerSort);
  const setSort = useModelControlStore((store) => store.setExplorerSort);
  const selectedId = useModelControlStore((store) => store.selectedExplorerId);
  const selectModel = useModelControlStore((store) => store.selectExplorerModel);
  const searchExplorer = useModelControlStore((store) => store.searchExplorer);
  const initDownloadProgress = useModelControlStore((store) => store.initDownloadProgress);
  const downloads = useModelControlStore((store) => store.downloads);
  const totalVramMb = useModelControlStore((store) => store.state?.hardware.totalVramMb ?? 0);
  const gpus = useModelControlStore((store) => store.state?.hardware.gpus ?? EMPTY_GPUS);
  const tensorSplit = useModelControlStore((store) =>
    Array.isArray(store.profile.tensorSplit) ? store.profile.tensorSplit : null,
  );
  const runtimeReserveMiB = useModelControlStore((store) =>
    isAdaptivePlacement(store.profile.gpuLayersMode) ? 0 :
      Math.max(2048, Number.isFinite(Number(store.profile.fitTarget))
        ? Number(store.profile.fitTarget)
        : 1024),
  );
  const [draft, setDraft] = useState(query);
  const [account, setAccount] = useState<HuggingFaceAccountState | null>(null);

  useEffect(() => {
    let active = true;
    void getHuggingFaceState().then(value => { if (active) setAccount(value); }).catch(() => undefined);
    return () => { active = false; };
  }, []);

  useEffect(() => {
    initDownloadProgress();
  }, [initDownloadProgress]);

  useEffect(() => {
    void searchExplorer(query, fitVramOnly);
  }, [fitVramOnly, query, searchExplorer]);

  const ordered = useMemo(() => sortResults(results, sort), [results, sort]);
  const selected = ordered.find((model) => model.id === selectedId) ?? null;

  const activeDownloads = Object.values(downloads).filter(
    (download) =>
      download.status === "downloading" ||
      download.status === "resolving" ||
      download.status === "paused" ||
      download.status === "error",
  );

  return (
    <section
      className="grid min-h-0 flex-1 grid-rows-[auto_minmax(0,1fr)] overflow-hidden px-6 py-4"
      data-model-control-explorer
    >
      <div className="mb-4 flex items-center gap-3">
        <label className="flex h-10 min-w-0 flex-1 items-center gap-2 rounded-surface border border-[var(--border)] bg-[rgba(22,22,25,0.6)] px-3">
          <Search size={13} className="shrink-0 text-[var(--text-muted)]" />
          <input
            value={draft}
            onChange={(event) => setDraft(event.currentTarget.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter") void searchExplorer(draft, fitVramOnly);
            }}
            placeholder="Search HuggingFace for GGUF models…"
            className="min-w-0 flex-1 border-0 bg-transparent text-body text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
          />
        </label>
        <Dropdown<ExplorerSort>
          className="w-[190px]"
          value={sort}
          onChange={setSort}
          triggerClassName="h-10 rounded-surface px-3 text-ui"
          options={(Object.keys(EXPLORER_SORT_LABELS) as ExplorerSort[]).map((value) => ({
            value,
            label: EXPLORER_SORT_LABELS[value],
          }))}
        />
        <button
          type="button"
          data-fit-vram-filter={fitVramOnly}
          onClick={() => void searchExplorer(draft, !fitVramOnly)}
          title={`Approximate model-size filter. Per-file, per-GPU weight estimates appear after opening a repository. Detected total VRAM: ${formatMb(totalVramMb)}.`}
          className={`h-10 rounded-surface border px-3 text-body font-semibold transition ${
            fitVramOnly
              ? "border-[rgba(var(--mode-accent-rgb),0.4)] bg-[rgba(231,229,224,0.12)] text-[var(--mode-accent)]"
              : "border-[var(--border)] bg-[rgba(22,22,25,0.6)] text-[var(--text-secondary)]"
          }`}
        >
          Estimate ≤ {formatMb(totalVramMb)}
        </button>
        <SmallButton tone={account?.connected ? "green" : "muted"} onClick={openHuggingFaceIntegration} title="Manage Hugging Face account in Integrations">
          {account?.connected ? `Hugging Face · @${account.username}` : account?.stored ? "Hugging Face · Check token" : "Connect Hugging Face"}
        </SmallButton>
      </div>

      <div className="grid min-h-0 grid-cols-[minmax(280px,360px)_minmax(0,1fr)] gap-4">
        <div className="flex min-h-0 flex-col gap-2">
          <div className="flex items-baseline justify-between px-1">
            <SectionLabel tone="muted">
              {query.trim() ? `Results for "${query.trim()}"` : "Our picks"}
            </SectionLabel>
            <span data-hf-result-count={ordered.length} className="mono text-label text-[var(--text-muted)]">
              {ordered.length}{nextCursor ? "+" : ""}
            </span>
          </div>
          <div className="min-h-0 flex-1 overflow-y-auto pr-1" data-hf-result-list>
            <div className="flex flex-col gap-1">
              {ordered.map((model) => (
                <ResultRow
                  key={model.id}
                  model={model}
                  selected={model.id === selectedId}
                  onSelect={() => selectModel(model.id)}
                />
              ))}
              {ordered.length === 0 && searchLoading && (
                <p className="m-0 px-2 py-6 text-center text-ui text-[var(--text-muted)]">Searching Hugging Face…</p>
              )}
              {ordered.length === 0 && !searchLoading && !searchError && (
                <p className="m-0 px-2 py-6 text-center text-ui text-[var(--text-muted)]">
                  No GGUF repositories matched.
                </p>
              )}
              {searchError && (
                <div className="flex flex-col items-center gap-2 px-2 py-4 text-center text-ui text-[var(--status-red)]" role="alert">
                  <span>{searchError}</span>
                  <SmallButton tone="amber" onClick={() => void searchExplorer(query, fitVramOnly, Boolean(nextCursor))}>
                    Retry
                  </SmallButton>
                </div>
              )}
              {nextCursor && !searchError && (
                <SmallButton
                  tone="amber"
                  disabled={searchLoading}
                  onClick={() => void searchExplorer(query, fitVramOnly, true)}
                >
                  {searchLoading ? "Loading more…" : "Load more results"}
                </SmallButton>
              )}
            </div>
          </div>
          <DownloadTray downloads={activeDownloads} />
        </div>

        <div className="min-h-0 overflow-y-auto rounded-surface border border-[var(--border)] bg-[rgba(22,22,25,0.5)]">
          {selected ? (
            <ModelDetail
              key={selected.id}
              model={selected}
              gpus={gpus}
              tensorSplit={tensorSplit}
              runtimeReserveMiB={runtimeReserveMiB}
            />
          ) : (
            <div className="flex h-full flex-col items-center justify-center gap-2 p-8 text-center">
              <SectionLabel tone="muted">Nothing selected</SectionLabel>
              <p className="m-0 max-w-[420px] text-ui text-[var(--text-muted)]">
                Pick a repository to see what it is, what it needs, and the per-GPU estimate
                for each quantisation.
              </p>
            </div>
          )}
        </div>
      </div>
    </section>
  );
}

/**
 * The repository/uploader mark: the hub avatar of whoever published this
 * GGUF. This is repository identity, not model brand — `unsloth/Qwen3.8-GGUF`
 * shows Unsloth here, next to the repository metadata where that belongs.
 */
function RepoLogo({ model, size = 28, showFallback = true }: { model: HuggingFaceExplorerResult; size?: number; showFallback?: boolean }) {
  // This icon belongs to the repository uploader. Passing model family or
  // provider would override ggml-org's avatar with Xiaomi's MiMo brand,
  // making the repository attribution visually misleading.
  const logoKey = `repo:${model.hfOrg || model.provider}`;
  const logo = useModelControlStore((store) => store.logos[logoKey]);
  const loadLogo = useModelControlStore((store) => store.loadLogo);
  const [failed, setFailed] = useState(false);

  useEffect(() => {
    void loadLogo(logoKey, model.hfOrg || model.provider);
  }, [loadLogo, logoKey, model.hfOrg, model.provider]);

  const style = { width: size, height: size };
  return logo && !failed ? (
    <img
      src={logo}
      alt=""
      style={style}
      onError={() => setFailed(true)}
      className="shrink-0 rounded-control border border-[var(--border)] bg-[rgba(16,16,18,0.4)] object-contain p-0.5"
    />
  ) : showFallback ? (
    <span
      style={style}
      className="flex shrink-0 items-center justify-center rounded-control border border-[rgba(var(--mode-accent-rgb),0.26)] bg-[rgba(var(--mode-accent-rgb),0.1)] text-label font-bold text-[var(--mode-accent)]"
    >
      {(model.hfOrg || model.provider || model.family).slice(0, 1).toUpperCase()}
    </span>
  ) : null;
}

/**
 * The model-brand mark for an Explorer result.
 *
 * An Explorer row is a HuggingFace repository, not yet a canonical catalog
 * entry, so the brand comes from the same provenance resolver the catalog
 * uses (`localLogoKey`) applied to the repo's model name and publisher — no
 * second brand table lives here. When no brand can be resolved the
 * repository avatar stands in rather than a lettered placeholder.
 */
function ModelBrandLogo({ model, large = false }: { model: HuggingFaceExplorerResult; large?: boolean }) {
  // The uploader folder is not evidence of who made the model, so it only
  // counts when it itself names a known creator (the resolver handles that).
  const brandKey = localLogoKey({
    name: model.name,
    displayName: model.name,
    organization: model.hfOrg || null,
  });
  if (brandKey !== "local") {
    return <ProviderLogo logoKey={brandKey} providerLabel={model.name} size={large ? "md" : "sm"} />;
  }
  return <RepoLogo model={model} size={large ? 38 : 28} />;
}

function CapabilityIcons({ model }: { model: HuggingFaceExplorerResult }) {
  const shown = [
    { active: model.vision, icon: Eye, label: "Vision" },
    { active: model.tools, icon: Wrench, label: "Tools" },
    { active: model.reasoning, icon: Brain, label: "Reasoning" },
  ].filter((entry) => entry.active);
  if (shown.length === 0) return null;
  return (
    <span className="flex items-center gap-1" data-capability-row>
      {shown.map(({ icon: Icon, label }) => (
        <span
          key={label}
          title={label}
          data-capability={label.toLowerCase()}
          data-capability-active="true"
          className="flex h-4 w-4 items-center justify-center rounded-control"
          style={{ background: toneAlpha("gold", 0.12), color: toneVar.gold }}
        >
          <Icon size={10} />
        </span>
      ))}
    </span>
  );
}

function ResultRow({
  model,
  selected,
  onSelect,
}: {
  model: HuggingFaceExplorerResult;
  selected: boolean;
  onSelect: () => void;
}) {
  const updated = relativeTime(model.updatedAt);
  // A curated pick has a description we wrote; a stranger's repo has its id.
  const subtitle = model.description || model.hfRepo;
  return (
    <button
      type="button"
      onClick={onSelect}
      data-hf-result-row={model.id}
      data-hf-result-selected={selected}
      className={`flex w-full items-start gap-2.5 rounded-panel border px-2.5 py-2 text-left transition ${
        selected
          ? "border-[rgba(var(--mode-accent-rgb),0.4)] bg-[rgba(var(--mode-accent-rgb),0.12)]"
          : "border-transparent bg-[rgba(22,22,25,0.42)] hover:border-[var(--border)]"
      }`}
    >
      <ModelBrandLogo model={model} />
      <span className="flex min-w-0 flex-1 flex-col gap-0.5">
        <span className="min-w-0 truncate text-ui font-semibold text-[var(--text-primary)]">
          {model.name}
        </span>
        <span className="line-clamp-2 text-meta leading-4 text-[var(--text-secondary)]">
          {subtitle}
        </span>
        <span className="mono flex items-center gap-2 text-label text-[var(--text-muted)]">
          <CapabilityIcons model={model} />
          {model.downloads > 0 && (
            <span className="inline-flex items-center gap-1">
              <Download size={9} />
              {formatCompact(model.downloads)}
            </span>
          )}
          {model.likes > 0 && (
            <span className="inline-flex items-center gap-1">
              <Heart size={9} />
              {formatCompact(model.likes)}
            </span>
          )}
          {updated && <span>{updated}</span>}
        </span>
      </span>
    </button>
  );
}

function ModelDetail({
  model,
  gpus,
  tensorSplit,
  runtimeReserveMiB,
}: {
  model: HuggingFaceExplorerResult;
  gpus: ModelGpuInfo[];
  tensorSplit: number[] | null;
  runtimeReserveMiB: number;
}) {
  const rawFiles = useModelControlStore((store) => store.explorerFiles[model.id]);
  const filesLoading = useModelControlStore((store) => Boolean(store.explorerFileLoading[model.id]));
  const filesError = useModelControlStore((store) => store.explorerFileErrors[model.id]);
  const loadGgufFiles = useModelControlStore((store) => store.loadGgufFiles);
  const card = useModelControlStore((store) => store.explorerCards[model.hfRepo]);
  const cardLoading = useModelControlStore((store) => Boolean(store.explorerCardLoading[model.hfRepo]));
  const loadModelCard = useModelControlStore((store) => store.loadModelCard);
  const startDownloads = useModelControlStore((store) => store.startDownloads);
  const downloads = useModelControlStore((store) => store.downloads);
  const [selectedPath, setSelectedPath] = useState("");
  const [copied, setCopied] = useState(false);
  const [readmeOpen, setReadmeOpen] = useState(false);
  const [access, setAccess] = useState<HuggingFaceRepoAccess | null>(null);
  const [accessError, setAccessError] = useState<string | null>(null);
  const [accessRefresh, setAccessRefresh] = useState(0);
  const invalidateExplorerAccess = useModelControlStore(store => store.invalidateExplorerAccess);

  const recheckAccess = () => {
    setAccess(null);
    setAccessError(null);
    invalidateExplorerAccess();
    setAccessRefresh(value => value + 1);
  };

  useEffect(() => {
    let active = true;
    void loadModelCard(model.hfRepo);
    void checkHuggingFaceRepoAccess(model.hfRepo).then(result => {
      if (!active) return;
      setAccess(result);
      if (result === "public" || result === "authorized") void loadGgufFiles(model.id, model.hfRepo);
    }).catch(() => {
      if (active) setAccessError("Could not verify repository access. Check your connection and try again.");
    });
    return () => { active = false; };
  }, [loadGgufFiles, loadModelCard, model.id, model.hfRepo, accessRefresh]);

  const files = useMemo(() => groupRepoFiles(rawFiles ?? []), [rawFiles]);
  const projector = useMemo(() => projectorFor(files), [files]);
  const choices = useMemo(
    () => downloadChoices(
      files,
      gpus,
      tensorSplit,
      model.vision ? projector?.sizeBytes ?? 0 : 0,
      runtimeReserveMiB,
    ),
    [files, gpus, model.vision, projector, runtimeReserveMiB, tensorSplit],
  );

  // Default to the best quant this machine can hold, not the first file listed.
  useEffect(() => {
    if (choices.length === 0 || choices.some((entry) => entry.file.path === selectedPath)) return;
    const recommended = choices.find((choice) => choice.recommended)
      ?? choices.find((choice) => choice.file.role === "weights" && choice.file.quantization !== "GGUF" && choice.verdict === "partial")
      ?? choices.find((choice) => choice.file.role === "weights" && choice.file.quantization !== "GGUF")
      ?? choices.find((choice) => choice.file.role === "weights")
      ?? choices[0];
    setSelectedPath(recommended.file.path);
  }, [choices, selectedPath]);

  const choice = choices.find((entry) => entry.file.path === selectedPath) ?? null;
  const bundledProjector = choice?.file.role === "weights" && model.vision ? projector : null;
  const bundleBytes = (choice?.file.sizeBytes ?? 0) + (bundledProjector?.sizeBytes ?? 0);
  const jobs = choice ? downloadJobsFor(model, choice.file, bundledProjector) : [];
  const inFlight = jobs.some((job) => {
    const status = downloads[job.downloadId]?.status;
    return status === "downloading" || status === "resolving" || status === "paused";
  });

  const params = formatParams(card?.parameters);
  const context = formatContext(card?.contextLength ?? model.contextWindow);
  const updated = relativeTime(card?.lastModified ?? model.updatedAt);

  return (
    <div className="flex flex-col gap-4 p-5" data-hf-detail={model.id}>
      <div className="flex items-start gap-3">
        <ModelBrandLogo model={model} large />
        <div className="min-w-0 flex-1">
          <h2 className="m-0 truncate text-title font-semibold text-[var(--text-primary)]">{model.name}</h2>
          {/* Repository identity lives beside the repository id, separate from
              the model brand above it. */}
          <div className="mt-1 flex min-w-0 items-center gap-1.5">
            <RepoLogo model={model} size={16} showFallback={!/^(?:Ternary[-_ ]+Bonsai|Cyber[-_ ]?Tiel[-_ ]?Coder)\b/i.test(model.name)} />
            <span className="mono min-w-0 truncate text-meta text-[var(--text-muted)]">{model.hfRepo}</span>
            <IconButton
              title={copied ? "Copied" : "Copy repository id"}
              onClick={() => {
                void navigator.clipboard?.writeText(model.hfRepo).catch(() => undefined);
                setCopied(true);
                window.setTimeout(() => setCopied(false), 1200);
              }}
            >
              {copied ? <Check size={10} /> : <Copy size={10} />}
            </IconButton>
          </div>
        </div>
        <SmallButton
          tone="blue"
          onClick={() => void openUrl(`https://huggingface.co/${model.hfRepo}`).catch(() => undefined)}
        >
          <span className="inline-flex items-center gap-1.5">
            <ExternalLink size={10} /> HuggingFace
          </span>
        </SmallButton>
      </div>

      {model.description && (
        <p className="m-0 text-body leading-5 text-[var(--text-secondary)]">{model.description}</p>
      )}

      <div className="flex flex-wrap items-center gap-2" data-hf-detail-facts>
        {params && <Badge tone="blue">{params}</Badge>}
        {card?.architecture && <Badge tone="muted">{card.architecture}</Badge>}
        {context && <Badge tone="muted">{context} ctx</Badge>}
        <Badge tone="gold">{files.length > 0 ? "GGUF" : "Repository"}</Badge>
        {card?.license && !UNSAID_LICENSES.has(card.license.toLowerCase()) && (
          <Badge tone="muted">{card.license}</Badge>
        )}
        {model.vision && <Badge tone="green">Vision</Badge>}
        {model.tools && <Badge tone="green">Tools</Badge>}
        {model.reasoning && <Badge tone="green">Reasoning</Badge>}
      </div>

      {(card || model.downloads > 0) && (
        <div className="mono flex flex-wrap items-center gap-4 text-meta text-[var(--text-muted)]">
          <span className="inline-flex items-center gap-1.5">
            <Download size={11} /> {formatCompact(card?.downloads ?? model.downloads)}
          </span>
          <span className="inline-flex items-center gap-1.5">
            <Heart size={11} /> {formatCompact(card?.likes ?? model.likes)}
          </span>
          {updated && <span>Updated {updated}</span>}
        </div>
      )}

      <div
        className="rounded-panel border border-[rgba(201,168,76,0.2)] bg-[rgba(201,168,76,0.05)] p-3"
        data-download-panel
      >
        <SectionLabel tone="gold">Download options</SectionLabel>
        {accessError ? (
          <div className="mt-3 flex flex-wrap items-center gap-2" role="alert">
            <p className="m-0 text-body text-[var(--status-amber)]">{accessError}</p>
            <SmallButton tone="amber" onClick={recheckAccess}>Recheck access</SmallButton>
          </div>
        ) : access === null ? (
          <p className="mono m-0 mt-3 text-meta text-[var(--text-muted)]">Checking repository access…</p>
        ) : access === "connect_required" || access === "approval_required" ? (
          <div className="mt-3 flex flex-col gap-2" data-hf-access={access}>
            <p className="m-0 text-body font-semibold text-[var(--status-amber)]">Repository access required</p>
            <p className="m-0 text-body text-[var(--text-secondary)]">Hugging Face requires authorization for this repository. Review and accept its conditions on Hugging Face; the author may require approval or additional information. Your connected token must have permission to read this repository.</p>
            <div className="flex flex-wrap items-center gap-2">
              <SmallButton tone="amber" onClick={openHuggingFaceIntegration}>{access === "connect_required" ? "Connect Hugging Face" : "Manage connection"}</SmallButton>
              <SmallButton tone="blue" onClick={() => void openUrl(`https://huggingface.co/${model.hfRepo}`).catch(() => setAccessError("Could not open the repository agreement page."))}><span className="inline-flex items-center gap-1"><ExternalLink size={11}/> Review and agree on Hugging Face</span></SmallButton>
              <SmallButton tone="gold" onClick={recheckAccess}>Recheck access</SmallButton>
            </div>
            <p className="m-0 text-meta text-[var(--text-muted)]">After accepting, return here and recheck access. Access is confirmed by Hugging Face, not by the button click.</p>
          </div>
        ) : filesLoading && !rawFiles ? (
          <p className="mono m-0 mt-3 text-meta text-[var(--text-muted)]">Reading the repository…</p>
        ) : filesError ? (
          <p className="mono m-0 mt-3 text-meta text-[var(--status-red)]">{filesError}</p>
        ) : choices.length === 0 ? (
          <p className="mono m-0 mt-3 text-meta text-[var(--text-muted)]">
            No GGUF files in this repository.
          </p>
        ) : (
          <>
            <div className="mt-3 flex items-center gap-2">
              <Dropdown
                className="min-w-0 flex-1"
                value={selectedPath}
                onChange={setSelectedPath}
                triggerClassName="h-9 rounded-panel px-2.5 text-ui"
                options={choices.map(({ file, verdict, recommended }) => ({
                  value: file.path,
                  label: `${quantLabel(file, model.hfRepo)} · ${formatBytes(file.sizeBytes)}${
                    recommended ? " · best estimate" : verdict === "over" ? " · too large" : ""
                  }`,
                }))}
              />
              <SmallButton
                tone="gold"
                filled
                disabled={!choice || inFlight || (access !== "public" && access !== "authorized")}
                onClick={() => void startDownloads(jobs)}
                data-download-start
              >
                <span className="inline-flex items-center gap-1.5">
                  <Download size={10} />
                  {inFlight ? "Downloading…" : `Download ${formatBytes(bundleBytes)}`}
                </span>
              </SmallButton>
            </div>
            {choice && (
              <div className="mt-2.5 flex flex-wrap items-center gap-2">
                {choice.file.role === "weights" ? <span
                  data-fit-verdict={choice.verdict}
                  className="mono inline-flex h-5 items-center rounded-control border px-2 text-label font-semibold uppercase tracking-[0.8px]"
                  style={{
                    borderColor: toneAlpha(FIT_TONE[choice.verdict], 0.34),
                    color: toneVar[FIT_TONE[choice.verdict]],
                    background: toneAlpha(FIT_TONE[choice.verdict], 0.1),
                  }}
                >
                  {FIT_LABEL[choice.verdict]}
                </span> : <span className="mono text-label text-[var(--text-muted)]" data-gguf-companion={choice.file.role}>
                  {companionLabel(choice.file)} — not a standalone chat model. Compatibility and combined runtime fit are unverified.
                </span>}
                {choice.file.parts.length > 1 && (
                  <span className="mono text-label text-[var(--text-muted)]">
                    {choice.file.parts.length} parts
                  </span>
                )}
                {bundledProjector && (
                  <span className="mono text-label text-[var(--text-muted)]">
                    + {bundledProjector.name} ({formatBytes(bundledProjector.sizeBytes)}) — the vision encoder,
                    without which the model cannot see
                  </span>
                )}
                {choice.file.role === "weights" && choice.verdict !== "over" && choice.verdict !== "unverified" && (
                  <span className="mono text-label text-[var(--text-muted)]">
                    {runtimeReserveMiB === 0
                      ? "Adaptive estimate adds no reserve; context and runtime allocations remain unverified."
                      : `Estimate reserves ${formatMb(runtimeReserveMiB)} per GPU; context and runtime allocations can still change fit.`}
                  </span>
                )}
              </div>
            )}
          </>
        )}
      </div>

      <div className="min-w-0">
        <SectionLabel tone="muted">Model card</SectionLabel>
        {cardLoading && !card ? (
          <p className="mono m-0 mt-2 text-meta text-[var(--text-muted)]">Reading the model card…</p>
        ) : card?.readme ? (
          <div className="relative mt-2">
            <div
              data-hf-readme
              className={`min-w-0 overflow-hidden ${readmeOpen ? "" : "max-h-[320px]"}`}
            >
              <MarkdownView markdown={card.readme} huggingFaceRepo={model.hfRepo} />
            </div>
            {!readmeOpen && (
              <div className="pointer-events-none absolute inset-x-0 bottom-0 h-16 bg-gradient-to-t from-[rgba(22,22,25,0.95)] to-transparent" />
            )}
            <button
              type="button"
              onClick={() => setReadmeOpen((open) => !open)}
              className="relative mt-1 text-ui font-semibold text-[var(--mode-accent)] hover:underline"
            >
              {readmeOpen ? "Show less" : "Show more"}
            </button>
          </div>
        ) : (
          <p className="m-0 mt-2 text-ui text-[var(--text-muted)]">
            This repository has no model card.
          </p>
        )}
      </div>
    </div>
  );
}

/** A licence field that says "other" has told you nothing. */
const UNSAID_LICENSES = new Set(["other", "unknown", "unlicense-unknown"]);

/** `UD-IQ2_M` and `IQ2_M` sit side by side in the same repo at the same size. */
function quantLabel(file: ExplorerGgufFile, repo: string): string {
  if (file.role !== "weights") return `${companionLabel(file)} · ${file.name}`;
  const quant = file.quantization === "GGUF" ? `Unclassified GGUF · ${file.name}` : file.quantization;
  const dynamic = file.dynamic ? `${quant} (dynamic)` : quant;
  return /(?:^|[-_.])mtp(?:[-_.]|$)/i.test(`${repo}/${file.name}`)
    ? `${dynamic} · includes MTP`
    : dynamic;
}

const EMPTY_GPUS: ModelGpuInfo[] = [];

function formatEta(seconds?: number | null) {
  if (seconds == null || !Number.isFinite(seconds) || seconds <= 0) return null;
  const total = Math.round(seconds);
  const minutes = Math.floor(total / 60);
  const secs = total % 60;
  if (minutes >= 60) {
    const hours = Math.floor(minutes / 60);
    return `${hours}h ${minutes % 60}m left`;
  }
  return minutes > 0 ? `${minutes}m ${secs}s left` : `${secs}s left`;
}

/**
 * Downloads, always in view.
 *
 * This was once a 320px column reserved permanently to say "No active
 * downloads" — a third of the pane spent on the absence of an event — and the
 * correction hid the tray entirely whenever the list was empty. That went too
 * far in the other direction: a download interrupted by a restart came back
 * paused with nowhere to appear, so the only way to reach 20 GB of half a file
 * was to already know it was there. The tray now always has a place, and costs
 * one line when there is nothing in it.
 */
function DownloadTray({ downloads }: { downloads: ModelDownloadProgress[] }) {
  const pauseDownload = useModelControlStore((store) => store.pauseDownload);
  const resumeDownload = useModelControlStore((store) => store.resumeDownload);
  const cancelDownload = useModelControlStore((store) => store.cancelDownload);

  if (downloads.length === 0) {
    return (
      <aside
        className="shrink-0 rounded-surface border border-[var(--border)] bg-[rgba(22,22,25,0.5)] px-3 py-2"
        data-download-queue
      >
        <span className="mono text-label text-[var(--text-muted)]">No downloads</span>
      </aside>
    );
  }

  return (
    <aside
      className="max-h-[40%] shrink-0 overflow-y-auto rounded-surface border border-[rgba(201,168,76,0.22)] bg-[rgba(201,168,76,0.05)] p-3"
      data-download-queue
    >
      <SectionLabel tone="gold">
        {downloads.length === 1 ? "Downloading" : `Downloading · ${downloads.length}`}
      </SectionLabel>
      <div className="mt-2 flex flex-col gap-2">
        {downloads.map((download) => {
          const downloading = download.status === "downloading" || download.status === "resolving";
          const eta = formatEta(download.etaSeconds);
          // A stray `.part` with no repo behind it can be cleared but not
          // continued: nothing recorded where its bytes were coming from.
          const resumable = Boolean(download.hfRepo);
          return (
            <div key={download.downloadId} data-download-row={download.downloadId}>
              <div className="flex items-center justify-between gap-2">
                <span
                  className="mono min-w-0 flex-1 truncate text-meta font-semibold text-[var(--text-primary)]"
                  title={download.filename}
                >
                  {download.filename || download.modelName}
                </span>
                <span className="flex items-center gap-1">
                  {downloading ? (
                    <IconButton title="Pause" onClick={() => void pauseDownload(download.downloadId)}>
                      <Pause size={10} />
                    </IconButton>
                  ) : resumable ? (
                    <IconButton
                      title={download.status === "error" ? "Retry" : "Resume"}
                      onClick={() => void resumeDownload(download.downloadId)}
                    >
                      <Play size={10} />
                    </IconButton>
                  ) : null}
                  <IconButton title="Cancel" onClick={() => void cancelDownload(download.downloadId)}>
                    <X size={10} />
                  </IconButton>
                </span>
              </div>
              <Meter
                label={download.status}
                value={`${Math.round(download.percent)}%`}
                pct={download.percent}
                tone={download.status === "error" ? "red" : "gold"}
              />
              <div className="mono mt-1 text-label text-[var(--text-muted)]">
                {formatBytes(download.downloadedBytes)} /{" "}
                {download.totalBytes > 0 ? formatBytes(download.totalBytes) : "—"}
                {downloading && eta ? ` · ${eta}` : ""}
                {download.status === "paused" ? " · paused" : ""}
              </div>
              {download.status === "error" && download.error && (
                <div className="mono mt-1 text-label text-[var(--status-red)]">{download.error}</div>
              )}
            </div>
          );
        })}
      </div>
    </aside>
  );
}

