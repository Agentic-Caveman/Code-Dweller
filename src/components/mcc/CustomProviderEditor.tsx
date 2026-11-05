import { useState, type ReactNode } from "react";
import { Plus, Trash2, X } from "lucide-react";
import { SectionLabel, SmallButton } from "./primitives";
import type {
  CustomFrontierModel,
  CustomFrontierProvider,
  FrontierApiFormat,
  FrontierModel,
  FrontierProviderCard,
} from "../../ipc/frontier";
import { useFrontierStore } from "../../stores/frontierStore";
import { useDismissableOverlay } from "../../lib/useDismissableOverlay";

/**
 * The editor for everything the user authors by hand in the Frontier tab:
 * custom provider profiles (any OpenAI- or Anthropic-compatible endpoint) and
 * the manual model rows that ride on a built-in provider whose own listing
 * lacks metadata — NVIDIA, whose `/v1/models` answers with ids only.
 *
 * Both share one model-row editor because both end up as `CustomFrontierModel`
 * rows on the backend: a row typed into one place must produce the same request
 * body as the same row typed into the other.
 *
 * Numbers are kept as strings until save. A number input that rewrites itself
 * while you type makes "128000" impossible to enter — it passes through 1, 12,
 * 128, each round-tripped through a clamp — so parsing happens once, on save,
 * where a bad value can be reported instead of fought over.
 */

/** The three protocols the router knows how to speak. The hint is the request
 *  shape, so choosing one is not a guess. */
const API_FORMAT_OPTIONS: Array<{ value: FrontierApiFormat; label: string; hint: string }> = [
  { value: "openai-chat-completions", label: "OpenAI Chat Completions", hint: "POST {base}/chat/completions · Authorization: Bearer" },
  { value: "openai-responses", label: "OpenAI Responses", hint: "POST {base}/responses · Authorization: Bearer" },
  { value: "anthropic-messages", label: "Anthropic Messages", hint: "POST {base}/v1/messages · x-api-key" },
];

const DEFAULT_CONTEXT_WINDOW = 128_000;
const DEFAULT_MAX_OUTPUT = 8_192;

/** How the app steers one model's thinking, mirrored from the backend enum:
 *  no known control, a boolean, or an ordered set of wire values. */
type ReasoningMode = "none" | "toggle" | "levels";

interface ModelDraft {
  /** Stable React key only — never persisted. */
  key: number;
  id: string;
  name: string;
  contextWindow: string;
  maxOutputTokens: string;
  vision: boolean;
  tools: boolean;
  reasoningMode: ReasoningMode;
  /** Ordered, comma-separated as typed. Parsed on save. */
  levels: string;
  defaultLevel: string;
  /** The value `reasoning` carries when reasoning is on (toggle mode). */
  toggleValue: string;
}

const parseLevels = (text: string): string[] =>
  text
    .split(",")
    .map((entry) => entry.trim())
    .filter((entry) => entry.length > 0);

const parseInteger = (text: string): number | null => {
  const trimmed = text.replace(/[,\s]/g, "");
  if (trimmed.length === 0) return null;
  const parsed = Number.parseInt(trimmed, 10);
  return Number.isFinite(parsed) ? parsed : Number.NaN;
};

/** React keys for rows added in this session. Existing rows key themselves by
 *  position; a new row starts past every position it could collide with. */
let rowKeyCounter = 1_000_000;
const nextRowKey = (): number => {
  rowKeyCounter += 1;
  return rowKeyCounter;
};

const emptyDraft = (): ModelDraft => ({
  key: nextRowKey(),
  id: "",
  name: "",
  contextWindow: String(DEFAULT_CONTEXT_WINDOW),
  maxOutputTokens: String(DEFAULT_MAX_OUTPUT),
  vision: false,
  tools: false,
  reasoningMode: "none",
  levels: "",
  defaultLevel: "",
  toggleValue: "",
});

/** A stored row back into an editable draft. Anything the backend leaves
 *  absent — a discovered row with no declared control — reads as "None". */
function draftFromRow(row: FrontierModel, index: number): ModelDraft {
  const reasoning = row.reasoning;
  const mode: ReasoningMode =
    reasoning?.mode === "toggle" ? "toggle" : reasoning?.mode === "levels" ? "levels" : "none";
  const levels = reasoning?.mode === "levels" ? reasoning.values : [];
  const declaredDefault = reasoning?.mode === "levels" ? reasoning.default ?? "" : "";
  return {
    key: index,
    id: row.id,
    name: row.name === row.id ? "" : row.name,
    contextWindow: row.contextWindow ? String(row.contextWindow) : "",
    maxOutputTokens: row.maxOutputTokens ? String(row.maxOutputTokens) : "",
    vision: row.capabilities?.vision ?? false,
    tools: row.capabilities?.tools ?? false,
    reasoningMode: mode,
    // The default is part of the ordered list on the way in; showing it outside
    // the list would let a save silently drop it.
    levels: declaredDefault && !levels.includes(declaredDefault) ? [...levels, declaredDefault].join(", ") : levels.join(", "),
    defaultLevel: declaredDefault || levels[0] || "",
    toggleValue: reasoning?.mode === "toggle" ? reasoning.onValue : "",
  };
}

/** Manual rows always declare capabilities. Reasoning metadata may also be
 *  discovered, and must not promote catalog rows into editable overrides. */
export function manualRowsOf(card: FrontierProviderCard): FrontierModel[] {
  return card.models.filter((model) => model.capabilities != null);
}

/** One draft row → the backend's row shape, or the reason it cannot be sent.
 *  These checks mirror `frontier::validate_custom_model` so a row is refused
 *  here with the words the command would use, before anything is written. */
function draftToModel(draft: ModelDraft, rowNumber: number): { model?: CustomFrontierModel; error?: string } {
  const id = draft.id.trim();
  if (!id) return { error: `Model row ${rowNumber}: Model ID is required.` };
  const contextWindow = parseInteger(draft.contextWindow);
  if (contextWindow === null || Number.isNaN(contextWindow) || contextWindow <= 0) {
    return { error: `Model '${id}' needs a context window greater than zero.` };
  }
  let maxOutputTokens: number | null = null;
  if (draft.maxOutputTokens.trim().length > 0) {
    const parsed = parseInteger(draft.maxOutputTokens);
    if (parsed === null || Number.isNaN(parsed) || parsed <= 0) {
      return { error: `Model '${id}' max output tokens must be greater than zero.` };
    }
    if (parsed > contextWindow) {
      return { error: `Model '${id}' max output tokens (${parsed}) cannot exceed its context window (${contextWindow}).` };
    }
    maxOutputTokens = parsed;
  }
  let reasoning: CustomFrontierModel["reasoning"] = { mode: "none" };
  if (draft.reasoningMode === "toggle") {
    const onValue = draft.toggleValue.trim();
    if (!onValue) return { error: `Model '${id}': toggle reasoning needs a wire value.` };
    reasoning = { mode: "toggle", onValue };
  } else if (draft.reasoningMode === "levels") {
    const values = parseLevels(draft.levels);
    if (values.length === 0) return { error: `Model '${id}': reasoning levels must not be empty.` };
    if (new Set(values).size !== values.length) return { error: `Model '${id}': a reasoning level is listed twice.` };
    const wanted = draft.defaultLevel.trim();
    if (!values.includes(wanted)) {
      return { error: `Model '${id}': default reasoning level '${wanted || "(none)"}' must be one of the configured levels.` };
    }
    reasoning = { mode: "levels", values, default: wanted };
  }
  const label = draft.name.trim();
  return {
    model: {
      id,
      name: label || null,
      contextWindow,
      maxOutputTokens,
      capabilities: { vision: draft.vision, tools: draft.tools },
      reasoning,
    },
  };
}

const inputClass =
  "h-8 w-full rounded-control border border-[var(--border)] bg-[rgba(28,28,32,0.72)] px-2.5 text-ui text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]";

function Field({ label, children }: { label: string; children: ReactNode }) {
  return (
    <label className="flex min-w-0 flex-col gap-1">
      <span className="mono text-label uppercase tracking-[1px] text-[var(--text-muted)]">{label}</span>
      {children}
    </label>
  );
}

function Check({ label, checked, onChange }: { label: string; checked: boolean; onChange: (checked: boolean) => void }) {
  return (
    <label className="flex cursor-pointer select-none items-center gap-1.5 text-ui text-[var(--text-secondary)]">
      <input
        type="checkbox"
        checked={checked}
        onChange={(event) => onChange(event.currentTarget.checked)}
        className="h-3.5 w-3.5 accent-[var(--mode-accent)]"
      />
      {label}
    </label>
  );
}

/** The reasoning control for one row. The mode decides which fields exist:
 *  "None" must not leave a level list behind that a later save would resurrect,
 *  and the default is chosen from the levels rather than typed freely — a
 *  default the backend rejects would otherwise look like a save bug. */
function ReasoningFields({ draft, onChange }: { draft: ModelDraft; onChange: (patch: Partial<ModelDraft>) => void }) {
  const levels = parseLevels(draft.levels);
  return (
    <div className="flex flex-col gap-2 rounded-control border border-[rgba(255,255,255,0.06)] bg-[rgba(16,16,18,0.34)] p-2">
      <div className="flex flex-wrap items-center gap-1.5">
        <span className="mono text-label uppercase tracking-[1px] text-[var(--text-muted)]">Reasoning</span>
        {(["none", "toggle", "levels"] as const).map((mode) => (
          <button
            key={mode}
            type="button"
            data-reasoning-mode={mode}
            onClick={() => onChange({ reasoningMode: mode })}
            className="mono rounded-control border px-2 py-0.5 text-label uppercase tracking-[1px] transition"
            style={
              draft.reasoningMode === mode
                ? { borderColor: "var(--mode-accent)", color: "var(--mode-accent)", background: "rgba(var(--mode-accent-rgb),0.12)" }
                : { borderColor: "var(--border)", color: "var(--text-muted)", background: "transparent" }
            }
          >
            {mode === "none" ? "None" : mode === "toggle" ? "On/Off" : "Levels"}
          </button>
        ))}
        <span className="mono ml-auto text-label text-[var(--text-muted)]">
          {draft.reasoningMode === "none"
            ? "no reasoning control sent"
            : draft.reasoningMode === "toggle"
              ? '"reasoning": true / false'
              : '"reasoning": {"effort": …}'}
        </span>
      </div>
      {draft.reasoningMode === "toggle" && (
        <Field label="Wire value while on">
          <input
            className={inputClass}
            value={draft.toggleValue}
            onChange={(event) => onChange({ toggleValue: event.currentTarget.value })}
            placeholder="true"
          />
        </Field>
      )}
      {draft.reasoningMode === "levels" && (
        <div className="flex flex-wrap items-end gap-2">
          <div className="min-w-[240px] flex-1">
            <Field label="Levels, most capable last">
              <input
                className={inputClass}
                value={draft.levels}
                spellCheck={false}
                onChange={(event) => onChange({ levels: event.currentTarget.value })}
                placeholder="minimal, low, medium, high"
              />
            </Field>
          </div>
          <div className="w-[150px]">
            <Field label="Default">
              <select
                className={inputClass}
                value={levels.includes(draft.defaultLevel) ? draft.defaultLevel : ""}
                onChange={(event) => onChange({ defaultLevel: event.currentTarget.value })}
              >
                <option value="">choose…</option>
                {levels.map((level) => (
                  <option key={level} value={level}>
                    {level}
                  </option>
                ))}
              </select>
            </Field>
          </div>
        </div>
      )}
    </div>
  );
}

function ModelRowEditor({
  draft,
  rowNumber,
  onChange,
  onRemove,
}: {
  draft: ModelDraft;
  rowNumber: number;
  onChange: (patch: Partial<ModelDraft>) => void;
  onRemove: () => void;
}) {
  return (
    <div
      data-model-row={draft.id || `row-${rowNumber}`}
      className="flex flex-col gap-2 rounded-panel border border-[var(--border)] bg-[rgba(22,22,25,0.45)] p-2.5"
    >
      <div className="flex flex-wrap items-end gap-2">
        <div className="min-w-[220px] flex-[2]">
          <Field label="Model ID (as the endpoint expects it)">
            <input
              className={inputClass}
              value={draft.id}
              spellCheck={false}
              autoComplete="off"
              placeholder="vendor/model-name"
              onChange={(event) => onChange({ id: event.currentTarget.value })}
            />
          </Field>
        </div>
        <div className="min-w-[150px] flex-1">
          <Field label="Label">
            <input
              className={inputClass}
              value={draft.name}
              placeholder={draft.id || "shown as the ID"}
              onChange={(event) => onChange({ name: event.currentTarget.value })}
            />
          </Field>
        </div>
        <SmallButton tone="red" onClick={onRemove} title="Remove this model">
          <Trash2 size={12} />
        </SmallButton>
      </div>
      <div className="flex flex-wrap items-end gap-2">
        <div className="w-[140px]">
          <Field label="Context">
            <input className={inputClass} inputMode="numeric" value={draft.contextWindow} onChange={(event) => onChange({ contextWindow: event.currentTarget.value })} />
          </Field>
        </div>
        <div className="w-[140px]">
          <Field label="Max output">
            <input
              className={inputClass}
              inputMode="numeric"
              value={draft.maxOutputTokens}
              placeholder="unset"
              onChange={(event) => onChange({ maxOutputTokens: event.currentTarget.value })}
            />
          </Field>
        </div>
        <div className="flex items-center gap-3 pb-1.5">
          <Check label="Vision" checked={draft.vision} onChange={(vision) => onChange({ vision })} />
          <Check label="Tools" checked={draft.tools} onChange={(tools) => onChange({ tools })} />
        </div>
      </div>
      <ReasoningFields draft={draft} onChange={onChange} />
    </div>
  );
}

const formatError = (error: unknown, fallback: string): string => {
  if (error instanceof Error && error.message) return error.message;
  if (typeof error === "string" && error.trim()) return error;
  if (typeof error === "object" && error && "message" in error) return String((error as { message?: unknown }).message);
  return fallback;
};

/**
 * The custom-provider / manual-model form, opened from a provider card.
 *
 * `mode === "custom"` edits a whole profile — name, protocol, endpoint, key and
 * models. `mode === "models"` edits only the manual rows that overlay a
 * built-in catalog, so the endpoint and credential of a provider Code Dweller
 * already knows how to reach stay out of reach here.
 *
 * The API key is write-only in both directions: it is never read back from the
 * keyring to fill this form, and an empty field means "keep what is stored".
 * Clearing is a separate, explicit action, and the backend refuses it while the
 * profile still requires a key.
 */
export function CustomProviderEditor({
  card,
  mode,
  onClose,
}: {
  /** The card being edited. Null when creating a new custom profile. */
  card: FrontierProviderCard | null;
  mode: "custom" | "models";
  onClose: () => void;
}) {
  const isCustom = mode === "custom";
  const seedRows = card ? (isCustom ? card.models : manualRowsOf(card)) : [];
  const [drafts, setDrafts] = useState<ModelDraft[]>(() =>
    seedRows.length > 0 ? seedRows.map(draftFromRow) : [emptyDraft()],
  );
  const [name, setName] = useState(card?.label ?? "");
  const [baseUrl, setBaseUrl] = useState(card?.baseUrl ?? "");
  const [apiFormat, setApiFormat] = useState<FrontierApiFormat>(card?.apiFormat ?? "openai-chat-completions");
  const [apiKeyRequired, setApiKeyRequired] = useState(card?.apiKeyRequired ?? true);
  const [apiKey, setApiKey] = useState("");
  const [clearKey, setClearKey] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const saveCustomProvider = useFrontierStore((state) => state.saveCustomProvider);
  const deleteCustomProvider = useFrontierStore((state) => state.deleteCustomProvider);
  const saveManualModels = useFrontierStore((state) => state.saveManualModels);

  const updateDraft = (index: number, patch: Partial<ModelDraft>) =>
    setDrafts((current) => current.map((draft, at) => (at === index ? { ...draft, ...patch } : draft)));

  const addDraft = () => setDrafts((current) => [...current, emptyDraft()]);

  const removeDraft = (index: number) =>
    setDrafts((current) => current.filter((_, at) => at !== index));

  const handleSave = async () => {
    setError(null);
    if (drafts.length === 0) {
      setError("Add at least one model — its ID is enough to start.");
      return;
    }
    const models: CustomFrontierModel[] = [];
    for (const [index, draft] of drafts.entries()) {
      const parsed = draftToModel(draft, index + 1);
      if (parsed.error || !parsed.model) {
        setError(parsed.error ?? "A model row could not be read.");
        return;
      }
      models.push(parsed.model);
    }
    const ids = models.map((model) => model.id);
    if (new Set(ids).size !== ids.length) {
      setError("Two models share the same ID. Every model must be listed once.");
      return;
    }
    const profile: CustomFrontierProvider | null = isCustom
      ? (() => {
          const trimmedName = name.trim();
          if (!trimmedName) {
            setError("Provider name is required.");
            return null;
          }
          const trimmedUrl = baseUrl.trim();
          if (!trimmedUrl) {
            setError("Base URL is required — for example https://api.example.com/v1");
            return null;
          }
          return {
            id: card?.id ?? "",
            name: trimmedName,
            baseUrl: trimmedUrl,
            apiFormat,
            apiKeyRequired,
            enabled: card?.enabled ?? true,
            models,
          } satisfies CustomFrontierProvider;
        })()
      : null;
    if (isCustom && !profile) return;
    setBusy(true);
    try {
      if (profile) {
        const typedKey = apiKey.trim();
        await saveCustomProvider({
          provider: profile,
          apiKey: typedKey || null,
          clearApiKey: clearKey && !apiKeyRequired && !typedKey,
        });
      } else if (card) {
        await saveManualModels(card.id, models);
      }
      onClose();
    } catch (caught) {
      setError(formatError(caught, "Could not save this provider."));
    } finally {
      setBusy(false);
    }
  };

  const handleDelete = async () => {
    if (!card) return;
    setBusy(true);
    try {
      await deleteCustomProvider(card.id);
      onClose();
    } catch (caught) {
      setError(formatError(caught, "Could not delete this provider."));
      setBusy(false);
      setConfirmDelete(false);
    }
  };

  const title = !card ? "Add a provider" : isCustom ? `Edit ${card.label}` : `${card.label} · models`;

  const overlayRef = useDismissableOverlay<HTMLDivElement>(true, onClose);

  return (
    <div
      ref={overlayRef}
      className="fixed inset-0 z-[120] flex items-start justify-center overflow-auto bg-[rgba(0,0,0,0.55)] p-4 backdrop-blur-[2px]"
      data-custom-provider-editor={card?.id ?? "new"}
      data-editor-mode={mode}
    >
      <div
        role="dialog"
        aria-modal="true"
        style={{ width: 780, maxWidth: "100%" }}
        className="my-6 rounded-surface border border-[var(--glass-border-hi)] bg-[var(--bg-base)] p-5 shadow-[0_24px_80px_rgba(0,0,0,0.45)]"
      >
        <div className="flex items-center gap-2">
          <div className="text-title font-bold text-[var(--text-primary)]">{title}</div>
          <button
            type="button"
            aria-label="Close"
            onClick={onClose}
            className="ml-auto flex h-6 w-6 items-center justify-center rounded-control border border-[var(--border)] text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
          >
            <X size={13} />
          </button>
        </div>
        <p className="m-0 mt-1 text-ui leading-5 text-[var(--text-muted)]">
          {isCustom
            ? "Point Code Dweller at any endpoint that speaks one of these protocols. The key goes to the system keyring, never into the config file."
            : "This provider's own listing states model ids only. Rows added here carry the context window, capabilities and reasoning control it does not publish, and survive every refresh."}
        </p>

        {isCustom && (
          <div className="mt-4 flex flex-col gap-3 rounded-panel border border-[var(--border)] bg-[rgba(22,22,25,0.45)] p-3">
            <div className="flex flex-wrap items-end gap-2">
              <div className="min-w-[170px] flex-1">
                <Field label="Display name">
                  <input className={inputClass} value={name} placeholder="My vLLM box" onChange={(event) => setName(event.currentTarget.value)} />
                </Field>
              </div>
              <div className="min-w-[280px] flex-[2]">
                <Field label="Base URL">
                  <input
                    className={inputClass}
                    value={baseUrl}
                    spellCheck={false}
                    autoComplete="off"
                    placeholder="https://api.example.com/v1"
                    onChange={(event) => setBaseUrl(event.currentTarget.value)}
                  />
                </Field>
              </div>
            </div>
            <div className="flex flex-col gap-1.5">
              <span className="mono text-label uppercase tracking-[1px] text-[var(--text-muted)]">Protocol</span>
              <div className="flex flex-wrap gap-2">
                {API_FORMAT_OPTIONS.map((option) => {
                  const selected = apiFormat === option.value;
                  return (
                    <button
                      key={option.value}
                      type="button"
                      data-api-format={option.value}
                      onClick={() => setApiFormat(option.value)}
                      className="min-w-[210px] flex-1 rounded-control border px-2.5 py-1.5 text-left transition"
                      style={{
                        borderColor: selected ? "var(--mode-accent)" : "var(--border)",
                        background: selected ? "rgba(var(--mode-accent-rgb),0.12)" : "transparent",
                      }}
                    >
                      <span className="block text-ui font-semibold" style={{ color: selected ? "var(--mode-accent)" : "var(--text-secondary)" }}>
                        {option.label}
                      </span>
                      <span className="mono mt-0.5 block text-label text-[var(--text-muted)]">{option.hint}</span>
                    </button>
                  );
                })}
              </div>
            </div>
            <div className="min-w-[260px] flex-1">
              <Field label="API key">
                <input
                  className={inputClass}
                  type="password"
                  value={apiKey}
                  autoComplete="off"
                  spellCheck={false}
                  data-custom-key-input
                  placeholder={card?.connected ? "unchanged — type to replace" : apiKeyRequired ? "paste the key" : "optional — leave empty to connect without one"}
                  onChange={(event) => {
                    setApiKey(event.currentTarget.value);
                    setClearKey(false);
                  }}
                />
              </Field>
            </div>
            <div className="flex flex-wrap items-center gap-3">
              <Check
                label="API key required to activate"
                checked={apiKeyRequired}
                onChange={(value) => {
                  setApiKeyRequired(value);
                  if (value) setClearKey(false);
                }}
              />
              {!apiKeyRequired && card?.connected && !apiKey.trim() ? (
                <SmallButton tone={clearKey ? "amber" : "muted"} disabled={busy} onClick={() => setClearKey(true)} data-clear-key>
                  Clear stored key
                </SmallButton>
              ) : null}
              {clearKey ? (
                <span className="mono text-label uppercase tracking-[1px] text-[var(--status-amber)]">stored key is removed on save</span>
              ) : null}
            </div>
          </div>
        )}

        <div className="mb-2 mt-4 flex items-center gap-2">
          <SectionLabel>Models</SectionLabel>
          <span className="mono text-label text-[var(--text-muted)]">{drafts.length}</span>
        </div>
        <div className="flex flex-col gap-2">
          {drafts.map((draft, index) => (
            <ModelRowEditor
              key={draft.key}
              draft={draft}
              rowNumber={index + 1}
              onChange={(patch) => updateDraft(index, patch)}
              onRemove={() => removeDraft(index)}
            />
          ))}
        </div>
        <div className="mt-2">
          <SmallButton tone="accent" onClick={addDraft} data-add-model>
            <span className="inline-flex items-center gap-1.5">
              <Plus size={11} /> Add model
            </span>
          </SmallButton>
        </div>

        {error && (
          <div className="mt-3 text-ui font-semibold text-[var(--status-red)]" data-editor-error>
            {error}
          </div>
        )}

        <div className="mt-5 flex flex-wrap items-center gap-2">
          {isCustom && card ? (
            confirmDelete ? (
              <>
                <span className="text-ui text-[var(--text-secondary)]">
                  Delete {card.label}, its {card.modelCount} model{card.modelCount === 1 ? "" : "s"} and its stored key?
                </span>
                <SmallButton tone="red" filled disabled={busy} onClick={handleDelete} data-confirm-delete>
                  Yes, delete
                </SmallButton>
                <SmallButton tone="muted" disabled={busy} onClick={() => setConfirmDelete(false)}>
                  Keep it
                </SmallButton>
              </>
            ) : (
              <SmallButton tone="red" disabled={busy} onClick={() => setConfirmDelete(true)} data-delete-provider>
                <span className="inline-flex items-center gap-1.5">
                  <Trash2 size={11} /> Delete provider
                </span>
              </SmallButton>
            )
          ) : null}
          <span className="ml-auto flex items-center gap-2">
            <SmallButton tone="muted" disabled={busy} onClick={onClose}>
              Cancel
            </SmallButton>
            <SmallButton tone="accent" filled disabled={busy} onClick={handleSave} data-save-provider>
              {busy ? "Saving…" : card ? "Save changes" : "Add provider"}
            </SmallButton>
          </span>
        </div>
      </div>
    </div>
  );
}
