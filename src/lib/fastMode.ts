// Fast mode — the provider's premium speed tier — as the model pickers see it.
// The frontend mirror of `src-tauri/src/fast_mode.rs`, which is the authority
// for what actually goes on the wire. Keep the two in sync.
//
// The ChatGPT subscription is not in this table: its account catalog reports
// fast support per model (`supports_fast`), and that row is the authority.
// Everything here only decides what the UI offers; the backend resolves the
// session's choice against the route again at send time, so a model outside
// this list runs at standard speed rather than failing.

/** OpenAI API models with Fast-mode pricing (checked 2026-09-29). */
const OPENAI_FAST_MODELS = new Set([
  "gpt-6.1-sol",
  "gpt-6-astra",
  "gpt-6-sol",
  "gpt-6-luna",
  "gpt-5.6-sol",
  "gpt-5.6-terra",
  "gpt-5.6-luna",
  "gpt-5.5",
  "gpt-5.4",
  "gpt-5.4-mini",
  "gpt-5.3-codex",
  "gpt-5.2",
  "gpt-5.1",
  "gpt-5",
  "gpt-5-mini",
  "gpt-4.1",
  "gpt-4.1-mini",
  "gpt-4.1-nano",
  "gpt-4o",
  "gpt-4o-2024-05-13",
  "gpt-4o-mini",
  "o3",
  "o4-mini",
]);

/** Anthropic models that accept `speed: "fast"`. Opus 4.7's was withdrawn. */
const ANTHROPIC_FAST_MODEL_PREFIXES = ["claude-opus-5", "claude-opus-4-8"];

/** An exact id, or a dated snapshot of one (`gpt-4.1-2025-04-14`). */
function isOpenAiFastModel(modelId: string): boolean {
  const id = modelId.toLowerCase();
  if (OPENAI_FAST_MODELS.has(id)) return true;
  const dated = /^(.*)-(20\d{2}-\d{2}-\d{2})$/.exec(id);
  return dated !== null && OPENAI_FAST_MODELS.has(dated[1]);
}

/** Whether `modelId` offers fast mode over `providerId`'s API, including the
 *  Claude subscription, which shares the API's per-model support. */
export function apiModelSupportsFast(providerId: string, modelId: string): boolean {
  if (providerId === "openai") return isOpenAiFastModel(modelId);
  if (providerId === "anthropic" || providerId === "claude-subscription") {
    const id = modelId.toLowerCase();
    return ANTHROPIC_FAST_MODEL_PREFIXES.some((prefix) => id.startsWith(prefix));
  }
  return false;
}
