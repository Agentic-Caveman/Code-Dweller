use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    secure_keyring,
};
use chrono::Local;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, fs, path::Path, time::Duration};
use tauri::State;

const FRONTIER_CONFIG_FILE: &str = "frontier-providers.json";
const OAUTH_CONFIG_FILE: &str = "oauth-providers.json";
const BUNDLED_OAUTH_PROVIDERS: &str = include_str!("../../config/oauth-providers.json");

/// Bumped to 1 when `hosted_at` was added: OpenRouter's list sorts by its
/// catalog's `created`, which no pre-existing cache row carries.
///
/// Bumped to 2 when the cache-read rate began being read from the key
/// OpenRouter actually publishes it under. Every existing row cached a null
/// rate — the old key matched nothing — and a null is indistinguishable from
/// "this model has no cache pricing", so nothing would ever refetch it.
// v8 refetches OpenRouter rows because older caches dropped the provider's
// architecture.input_modalities; absence cannot be interpreted as text-only.
pub(crate) const FRONTIER_CACHE_VERSION: u32 = 8;
// v2 corrects provider-advertised toggle/effort distinction; old subscription
// caches must not retain v1's incorrect "no control" results.
const REASONING_CAPABILITY_SCHEMA_VERSION: u32 = 2;

/// NVIDIA Build's hosted API-key connection is internal-only for now.
/// It is hidden by default even in Dev; release builds cannot enable it.
///
/// To opt in for a debug run:
///   $env:CODE_DWELLER_DEV_NVIDIA_PROVIDER = "1"
///   bun run tauri dev
const NVIDIA_DEV_PROVIDER_FLAG: &str = "CODE_DWELLER_DEV_NVIDIA_PROVIDER";

fn nvidia_provider_allowed_for_build(debug_build: bool, flag: Option<&str>) -> bool {
    debug_build && flag == Some("1")
}

pub(crate) fn nvidia_provider_available() -> bool {
    nvidia_provider_allowed_for_build(
        cfg!(debug_assertions),
        std::env::var(NVIDIA_DEV_PROVIDER_FLAG).ok().as_deref(),
    )
}

pub(crate) fn provider_ref_available(provider_ref: &str) -> bool {
    provider_ref != "nvidia" || nvidia_provider_available()
}

fn ensure_builtin_provider_available(provider: FrontierProviderId) -> CommandResult<()> {
    if provider == FrontierProviderId::Nvidia && !nvidia_provider_available() {
        return Err(CommandError::FrontierProviderFailed(
            "NVIDIA Build is only available in development with CODE_DWELLER_DEV_NVIDIA_PROVIDER=1."
                .to_string(),
        ));
    }
    Ok(())
}

fn builtin_provider_visible(provider: FrontierProviderId) -> bool {
    provider != FrontierProviderId::Nvidia || nvidia_provider_available()
}

const CARD_ORDER: [FrontierProviderId; 9] = [
    FrontierProviderId::Openai,
    FrontierProviderId::Chatgpt,
    FrontierProviderId::ClinePass,
    FrontierProviderId::Xai,
    FrontierProviderId::ClaudeSubscription,
    FrontierProviderId::Anthropic,
    FrontierProviderId::Google,
    FrontierProviderId::Openrouter,
    FrontierProviderId::Nvidia,
];

#[derive(Debug, Clone, Copy, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FrontierProviderId {
    Openai,
    Chatgpt,
    #[serde(rename = "cline-pass")]
    ClinePass,
    Xai,
    #[serde(rename = "claude-subscription")]
    ClaudeSubscription,
    Anthropic,
    Google,
    Openrouter,
    Nvidia,
}

impl FrontierProviderId {
    fn as_str(self) -> &'static str {
        match self {
            Self::Openai => "openai",
            Self::Chatgpt => "chatgpt",
            Self::ClinePass => "cline-pass",
            Self::Xai => "xai",
            Self::ClaudeSubscription => "claude-subscription",
            Self::Anthropic => "anthropic",
            Self::Google => "google",
            Self::Openrouter => "openrouter",
            Self::Nvidia => "nvidia",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Openai => "OpenAI API",
            Self::Chatgpt => "ChatGPT Subscription",
            Self::ClinePass => "Cline Pass",
            Self::Xai => "Grok Subscription",
            Self::ClaudeSubscription => "Claude Pro/Max",
            Self::Anthropic => "Anthropic",
            Self::Google => "Google",
            Self::Openrouter => "OpenRouter",
            Self::Nvidia => "NVIDIA Build",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Openai => "GPT models through an OpenAI API key.",
            Self::Chatgpt => "Existing ChatGPT subscription through OAuth device flow.",
            Self::ClinePass => "Cline Pass models through your Cline account subscription.",
            Self::Xai => "Existing xAI/Grok subscription through configured OAuth session flow.",
            Self::ClaudeSubscription => "Model availability and usage treatment depend on your Anthropic plan and account settings.",
            Self::Anthropic => "Claude models through an Anthropic API key.",
            Self::Google => "Gemini models through a Google AI Studio API key.",
            Self::Openrouter => "Hosted frontier router with unified model access.",
            Self::Nvidia => "NVIDIA Build catalog through an NVIDIA API key.",
        }
    }

    fn kind(self) -> FrontierProviderKind {
        match self {
            Self::Chatgpt
            | Self::ClinePass
            | Self::Xai
            | Self::ClaudeSubscription => FrontierProviderKind::Subscription,
            _ => FrontierProviderKind::ApiKey,
        }
    }

    fn production_keyring_target(self) -> Option<String> {
        if self.kind() == FrontierProviderKind::ApiKey {
            Some(format!("CodeDweller_Frontier_{}", self.as_str()))
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FrontierProviderKind {
    ApiKey,
    Subscription,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierPrice {
    input_per_million: f64,
    cached_input_per_million: Option<f64>,
    output_per_million: f64,
    pricing_source: String,
    pricing_fetched_at: String,
    pricing_verified: bool,
    pricing_provider: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierModel {
    id: String,
    name: String,
    /// String provider reference — built-in short ids and `custom:<uuid>` both
    /// live here, so the catalog is not gated on the built-in-only enum.
    provider: String,
    context_window: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_output_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pricing: Option<FrontierPrice>,
    /// The reasoning-effort levels the provider told OpenRouter this model
    /// accepts (`reasoning.supported_efforts` on /api/v1/models). OpenRouter
    /// forwards `reasoning.effort` to the routed provider verbatim, and some
    /// providers answer an unsupported level with an opaque HTTP 400 instead
    /// of a negotiable message, so the wire path clamps against this set.
    /// `None` (older cache entries, providers without the field) means
    /// unknown — the effort passes through untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    supported_reasoning_efforts: Option<Vec<String>>,
    /// The default level for that same vocabulary when one is known. Carried
    /// alongside it so a stale composer selection resolves to a value the
    /// provider actually honors instead of the nearest generic guess.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_reasoning_effort: Option<String>,
    /// Best available timestamp for release ordering, as Unix seconds.
    ///
    /// Known releases come from `model_releases`; otherwise OpenAI's model
    /// creation time or Anthropic's release time is used. `None` sorts last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    declared_release_at: Option<i64>,
    /// When this provider's own catalog began listing the model.
    ///
    /// OpenRouter's `created` is the useful one: it maintains itself. A model
    /// OpenRouter adds tomorrow arrives at the top of the list with no table
    /// to update, and one it drops leaves the list entirely. That is what the
    /// OpenRouter list sorts by; the declared release date is offered beside
    /// it for when the question is "when did the lab ship this".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hosted_at: Option<i64>,
    /// Explicit runtime capability metadata the user configured for this row
    /// (custom providers and NVIDIA's manual entries). `None` means "not
    /// configured" — the route falls back to the built-in behavior for that
    /// provider instead of inventing a capability from the model name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    capabilities: Option<FrontierModelCapabilities>,
    /// Explicit reasoning configuration for the same rows. `None` keeps the
    /// existing name/catalog-driven reasoning inference for built-ins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reasoning: Option<FrontierModelReasoning>,
    /// The serialized contract §2 capability object: discovery + exact sets or
    /// budget bounds + provenance (`source`/`fetchedAt`/`cacheVersion`) + wire
    /// descriptor. Stamped wherever rows are produced; `None` only on rows
    /// that predate the stamping pass (they re-stamp on their next fetch).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reasoning_capability: Option<ReasoningCapability>,
}

/// One upstream host serving a model, from OpenRouter's per-model endpoint
/// listing.
///
/// `/api/v1/models` reports a single blended row per model, which hides that a
/// model is typically served by many companies at different prices, different
/// quantizations and different context ceilings. That difference is not
/// cosmetic: prompt caches are per-host, so a conversation spread across hosts
/// can never read its own cache, and a 4-bit host answers the same request as a
/// different model than an 8-bit one. Fetched per model on selection rather
/// than for the whole catalog — there is no bulk form of this endpoint, and a
/// user routes to a handful of models, not four hundred.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierModelEndpoint {
    /// The routing slug (`z-ai/fp8`, `cloudflare`). This is the value
    /// `provider.order` takes on a chat-completions request; the display name
    /// is not accepted there.
    tag: String,
    provider_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_length: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_completion_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    quantization: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    input_per_million: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cached_input_per_million: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_per_million: Option<f64>,
    /// Fraction off list, when the host is running a promotion (`0.5` = half
    /// price). The prices above are already discounted; this is what lets the
    /// row show that today's cheap host is cheap by promotion and not by rate.
    #[serde(skip_serializing_if = "Option::is_none")]
    discount: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    uptime_last_30m: Option<f64>,
    /// What the host claims about implicit caching. Reported as given and not
    /// used to filter or rank: it reads `false` on hosts that demonstrably do
    /// cache, so treating it as authoritative would hide working endpoints.
    #[serde(skip_serializing_if = "Option::is_none")]
    supports_implicit_caching: Option<bool>,
}

#[derive(Debug, Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FrontierProviderSource {
    Builtin,
    Custom,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierProviderCard {
    /// Public provider reference. Built-ins keep their stable short id
    /// (`openai`); custom profiles carry `custom:<uuid>`. The closed
    /// `FrontierProviderId` enum stays the built-in-only identity set — it is
    /// deliberately no longer the serialized type at this boundary.
    id: String,
    label: String,
    description: String,
    kind: FrontierProviderKind,
    source: FrontierProviderSource,
    /// Custom profiles only: the endpoint the profile points at, so the editor
    /// reopens with the profile's own values instead of an empty form. A
    /// built-in is `None` — its endpoint is not the user's to set.
    #[serde(skip_serializing_if = "Option::is_none")]
    base_url: Option<String>,
    /// Custom profiles only: the protocol this profile speaks, which is the
    /// choice the editor's format control reopens on.
    #[serde(skip_serializing_if = "Option::is_none")]
    api_format: Option<FrontierApiFormat>,
    /// Whether activation requires a stored API key. Custom profiles may opt
    /// out; every built-in API-key provider requires one.
    api_key_required: bool,
    enabled: bool,
    connected: bool,
    account: Option<String>,
    models: Vec<FrontierModel>,
    model_count: usize,
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    models_fetched_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierProviderList {
    chunk: &'static str,
    data_root: String,
    providers: Vec<FrontierProviderCard>,
    oauth_config_source: String,
    timestamp: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierConnectRequest {
    provider: FrontierProviderId,
    api_key: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PersistedConnection {
    account: Option<String>,
}

/// The wire protocol a frontier endpoint speaks. This is the dispatch key for
/// request encoding, endpoint joining, auth header and stream parsing — never
/// a provider or model name.
#[derive(Debug, Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FrontierApiFormat {
    OpenaiChatCompletions,
    OpenaiResponses,
    AnthropicMessages,
}

impl FrontierApiFormat {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::OpenaiChatCompletions => "openai-chat-completions",
            Self::OpenaiResponses => "openai-responses",
            Self::AnthropicMessages => "anthropic-messages",
        }
    }

    /// Human-readable protocol/endpoint shape, used by the editor UI.
    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            Self::OpenaiChatCompletions => "OpenAI Chat Completions — POST <base>/chat/completions",
            Self::OpenaiResponses => "OpenAI Responses — POST <base>/responses",
            Self::AnthropicMessages => "Anthropic Messages — POST <base>/v1/messages",
        }
    }

    /// Relative suffix appended to the provider API root. Kept relative so a
    /// base URL that already carries a path prefix (`https://host/openai/v1`)
    /// keeps it.
    fn endpoint_suffix(self) -> &'static str {
        match self {
            Self::OpenaiChatCompletions => "chat/completions",
            Self::OpenaiResponses => "responses",
            Self::AnthropicMessages => "v1/messages",
        }
    }

    pub(crate) fn is_anthropic(self) -> bool {
        matches!(self, Self::AnthropicMessages)
    }
}

fn default_true() -> bool {
    true
}

/// Runtime capabilities a custom/NVIDIA model explicitly declares.
#[derive(Debug, Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierModelCapabilities {
    #[serde(default)]
    pub vision: bool,
    #[serde(default = "default_true")]
    pub tools: bool,
}

impl Default for FrontierModelCapabilities {
    fn default() -> Self {
        Self {
            vision: false,
            tools: true,
        }
    }
}

/// How a custom model exposes reasoning control, and exactly what goes on the
/// wire. Arbitrary level strings are preserved verbatim: a provider that
/// accepts `"o3-mini-low"` is sent that value, not a normalized synonym.
#[derive(Debug, Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "mode", rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub enum FrontierModelReasoning {
    /// Offer/send no reasoning control.
    None,
    /// Off omits the field; On sends `on_value` verbatim.
    Toggle { on_value: String, #[serde(default)] off_value: Option<String> },
    /// Explicit boolean `chat_template_kwargs.enable_thinking`, including Off.
    ThinkingToggle,
    /// Ordered levels are displayed and sent exactly. The default is display-only;
    /// stale selections are never replaced by it.
    Levels { values: Vec<String>, #[serde(default)] default: Option<String> },
    /// OpenRouter `supported_efforts: null`: the gateway accepts every value
    /// in its published vocabulary (`max|xhigh|high|medium|low|minimal|none`).
    /// This is not an unknown set — the provider stated there is no allowlist
    /// — and not an omitted field, which means no effort selection at all.
    GatewayVocab,
    /// Gemini 2.5 `thinkingBudget`: a numeric token count, not effort levels.
    /// `disable` is the documented "thinking off" value (`0`) when the model
    /// has one; `dynamic` is the documented dynamic value (`-1`). A level
    /// string is never mapped onto a token count here.
    NativeBudget { min: i64, max: i64, #[serde(default)] dynamic: Option<i64>, #[serde(default)] disable: Option<i64> },
}

impl Default for FrontierModelReasoning {
    fn default() -> Self {
        Self::None
    }
}

impl FrontierModelReasoning {
    /// The levels the composer should offer. `None` means "no picker" for
    /// `None`, and the Off/On vocabulary for a toggle.
    pub(crate) fn offered_levels(&self) -> Option<Vec<String>> {
        match self {
            Self::None => None,
            Self::Toggle { off_value: Some(_), .. } | Self::ThinkingToggle => Some(vec!["off".to_string(), "on".to_string()]),
            Self::Toggle { off_value: None, .. } => Some(vec!["on".to_string()]),
            Self::Levels { values, .. } => Some(values.clone()),
            // The gateway vocabulary itself, provider order preserved — never
            // an inferred subset of it.
            Self::GatewayVocab => Some(openrouter_gateway_efforts()),
            // A numeric budget offers no level picker; the numeric control is
            // described by the capability object's `budget`.
            Self::NativeBudget { .. } => None,
        }
    }

    pub(crate) fn default_level(&self) -> Option<String> {
        match self {
            Self::None => None,
            Self::Toggle { .. } | Self::ThinkingToggle => None,
            Self::Levels { default, .. } => default.clone(),
            // Display-only defaults are never invented for gateway rows, and a
            // budget has no default *level*.
            Self::GatewayVocab | Self::NativeBudget { .. } => None,
        }
    }

    /// Resolve an explicit selection exactly; no selection omits provider fields.
    /// Unsupported values fail rather than being replaced by a default or nearby level.
    pub(crate) fn wire_value(&self, requested: Option<&str>) -> Result<Option<String>, String> {
        let Some(requested) = requested.filter(|value| !value.is_empty()) else { return Ok(None); };
        match self {
            // Contract §3: `no_control` transmits no reasoning field at all;
            // the UI shows no selector for this state.
            Self::None => Ok(None),
            Self::ThinkingToggle => match requested {
                "on" | "off" => Ok(None),
                _ => Err(format!("Reasoning value '{requested}' is not supported; choose on/off or clear the selection.")),
            },
            Self::Toggle { on_value, off_value } => match requested {
                "on" => Ok(Some(on_value.clone())),
                "off" => off_value.clone().map(Some).ok_or_else(|| "This provider cannot encode Off without enabling its default; choose On or clear the selection.".to_string()),
                _ => Err(format!("Reasoning value '{requested}' is not supported; choose on/off or clear the selection.")),
            },
            Self::Levels { values, .. } => {
                if values.iter().any(|value| value == requested) { Ok(Some(requested.to_string())) }
                else { Err(format!("Reasoning value '{requested}' is not supported; select an exact listed value or clear the selection.")) }
            }
            Self::GatewayVocab => {
                if openrouter_gateway_efforts().iter().any(|value| value == requested) {
                    Ok(Some(requested.to_string()))
                } else {
                    Err(format!("Reasoning value '{requested}' is not in the OpenRouter gateway vocabulary (max|xhigh|high|medium|low|minimal|none)."))
                }
            }
            Self::NativeBudget { min, max, dynamic, disable } => {
                let tokens = requested.parse::<i64>().map_err(|_| {
                    format!("Reasoning value '{requested}' is not a numeric thinkingBudget; this model takes a token count, not an effort level.")
                })?;
                let documented = (tokens >= *min && tokens <= *max)
                    || dynamic == &Some(tokens)
                    || disable == &Some(tokens);
                if documented {
                    Ok(Some(tokens.to_string()))
                } else {
                    Err(format!("thinkingBudget {tokens} is outside the documented range {min}-{max} for this model."))
                }
            }
        }
    }
}


// ---------------------------------------------------------------------------
// Contract §2 — the serialized capability object (discovery + provenance +
// wire descriptor). One object per (provider, model, route) crosses the IPC
// boundary verbatim.
// ---------------------------------------------------------------------------

/// The gateway effort vocabulary OpenRouter documents for
/// `supported_efforts: null` rows, in the provider's documented order.
pub(crate) const OPENROUTER_GATEWAY_EFFORTS: [&str; 7] =
    ["max", "xhigh", "high", "medium", "low", "minimal", "none"];

fn openrouter_gateway_efforts() -> Vec<String> {
    OPENROUTER_GATEWAY_EFFORTS.iter().map(|value| (*value).to_string()).collect()
}

fn documented_reasoning_verified_at() -> u64 {
    chrono::DateTime::parse_from_rfc3339("2026-10-14T00:00:00Z").expect("verified date").timestamp_millis() as u64
}

fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// Discovery state, serialized to the frontend verbatim (contract §1/§2).
#[derive(Debug, Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningDiscovery {
    Exact,
    GatewayVocab,
    NativeBudget,
    NoControl,
    Unknown,
}

/// Where a capability fact came from (contract §2 `source`).
#[derive(Debug, Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningSource {
    ModelPage,
    Catalog,
    Props,
    Doc,
    Cache,
    Unverified,
}

/// Numeric budget bounds for `native_budget` discovery (contract §2).
#[derive(Debug, Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReasoningBudget {
    pub min: i64,
    pub max: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dynamic: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disable: Option<i64>,
}

/// The request field an effort selection rides on (contract §2).
#[derive(Debug, Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
pub enum EffortWireField {
    #[serde(rename = "reasoning_effort")]
    ReasoningEffort,
    #[serde(rename = "reasoning.effort")]
    ReasoningDotEffort,
    #[serde(rename = "effort")]
    Effort,
}

/// Anthropic thinking mode paired with its effort field (contract §2).
#[derive(Debug, Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AnthropicThinkingMode {
    Adaptive,
    Enabled,
    BetweenTools,
}

/// OpenRouter effort form (contract §2); Code Dweller only ever sends `effort`.
#[derive(Debug, Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenrouterEffortForm {
    Effort,
    MaxTokens,
}

/// Wire descriptor for one capability (contract §2 `ReasoningWire`).
#[derive(Debug, Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReasoningWire {
    #[serde(rename_all = "camelCase")]
    EffortField { field: EffortWireField },
    ThinkingLevel,
    ThinkingBudget,
    #[serde(rename_all = "camelCase")]
    AnthropicEffort { thinking_mode: AnthropicThinkingMode },
    #[serde(rename_all = "camelCase")]
    Openrouter { effort_form: OpenrouterEffortForm, enabled_toggle: bool },
    XaiNested,
    #[serde(rename_all = "camelCase")]
    LocalProps { kwarg: String },
}

/// One serialized capability object per (provider, model, route) — the IPC
/// coordination shape fixed by contract §2.
#[derive(Debug, Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReasoningCapability {
    pub discovery: ReasoningDiscovery,
    /// `exact` | `gateway_vocab`: allowed effort strings, provider order kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub efforts: Option<Vec<String>>,
    /// `native_budget` only: the numeric control's documented bounds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget: Option<ReasoningBudget>,
    /// Provider default — DISPLAY ONLY. Never applied to a selection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_disable: Option<bool>,
    /// The wire value that turns reasoning off: `"none"` | `"off"` | 0.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub off_value: Option<Value>,
    /// OpenRouter `mandatory=true`: cannot disable, `none` is rejected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mandatory: Option<bool>,
    pub source: ReasoningSource,
    /// Epoch ms when this capability fact was fetched.
    pub fetched_at: u64,
    pub cache_version: u32,
    pub wire: ReasoningWire,
}

impl ReasoningCapability {
    /// The same object drives UI options and send validation. Defaults are
    /// informational; neither unknown nor stale choices authorize substitution.
    pub(crate) fn wire_value(&self, requested: Option<&str>) -> Result<Option<String>, String> {
        let Some(value) = requested.filter(|v| !v.is_empty()) else { return Ok(None); };
        if self.mandatory == Some(true) && matches!(value, "none" | "off") {
            return Err("This model requires reasoning and cannot encode the selected Off value. Clear or explicitly change the selection.".to_string());
        }
        match self.discovery {
            ReasoningDiscovery::NoControl => Ok(None),
            ReasoningDiscovery::Unknown => Ok(Some(value.to_string())),
            ReasoningDiscovery::NativeBudget => {
                let budget = self.budget.as_ref().ok_or_else(|| "Thinking budget discovery is incomplete; refresh capabilities.".to_string())?;
                FrontierModelReasoning::NativeBudget {
                    min: budget.min, max: budget.max, dynamic: budget.dynamic, disable: budget.disable,
                }.wire_value(Some(value))
            }
            ReasoningDiscovery::Exact | ReasoningDiscovery::GatewayVocab => {
                let efforts = self.efforts.as_ref().ok_or_else(|| "Reasoning options are missing; refresh capabilities.".to_string())?;
                if efforts.iter().any(|effort| effort == value) { Ok(Some(value.to_string())) }
                else { Err(format!("Reasoning value '{value}' is unavailable. Supported exact values: {}. Clear or explicitly change the selection.", efforts.join(", "))) }
            }
        }
    }
}

/// Which request field carries reasoning for this provider/reasoning kind.
fn reasoning_wire(provider: &str, reasoning: Option<&FrontierModelReasoning>) -> ReasoningWire {
    match reasoning {
        Some(FrontierModelReasoning::ThinkingToggle) => ReasoningWire::LocalProps {
            kwarg: "enable_thinking".to_string(),
        },
        Some(FrontierModelReasoning::NativeBudget { .. }) => ReasoningWire::ThinkingBudget,
        Some(FrontierModelReasoning::GatewayVocab) => ReasoningWire::Openrouter {
            effort_form: OpenrouterEffortForm::Effort,
            enabled_toggle: true,
        },
        _ => match provider {
            "google" => ReasoningWire::ThinkingLevel,
            "anthropic" | "claude-subscription" => ReasoningWire::AnthropicEffort {
                thinking_mode: AnthropicThinkingMode::Enabled,
            },
            "openrouter" => ReasoningWire::Openrouter {
                effort_form: OpenrouterEffortForm::Effort,
                enabled_toggle: true,
            },
            "cline-pass" => ReasoningWire::Openrouter { effort_form: OpenrouterEffortForm::Effort, enabled_toggle: true },
            "xai" => ReasoningWire::XaiNested,
            "chatgpt" => ReasoningWire::EffortField { field: EffortWireField::ReasoningDotEffort },
            _ => ReasoningWire::EffortField { field: EffortWireField::ReasoningEffort },
        },
    }
}

impl FrontierModel {
    /// The §2 capability object for this row, derived only from metadata the
    /// row actually carries. `mandatory` is the provider-stated OpenRouter
    /// flag (`None` when the provider did not state one).
    pub(crate) fn build_reasoning_capability(
        &self,
        source: ReasoningSource,
        fetched_at: u64,
        mandatory: Option<bool>,
    ) -> ReasoningCapability {
        let supported = self.supported_reasoning_efforts.as_deref();
        let mut discovery = ReasoningDiscovery::Unknown;
        let mut efforts: Option<Vec<String>> = None;
        let mut budget: Option<ReasoningBudget> = None;
        let mut can_disable: Option<bool> = None;
        let mut off_value: Option<Value> = None;
        match &self.reasoning {
            Some(FrontierModelReasoning::GatewayVocab) => {
                discovery = ReasoningDiscovery::GatewayVocab;
                efforts = Some(
                    supported
                        .map(|values| values.to_vec())
                        .unwrap_or_else(openrouter_gateway_efforts),
                );
            }
            Some(FrontierModelReasoning::NativeBudget { min, max, dynamic, disable }) => {
                discovery = ReasoningDiscovery::NativeBudget;
                budget = Some(ReasoningBudget {
                    min: *min,
                    max: *max,
                    dynamic: *dynamic,
                    disable: *disable,
                });
                can_disable = Some(disable.is_some());
                off_value = disable.map(Value::from);
            }
            Some(FrontierModelReasoning::None) => {
                discovery = ReasoningDiscovery::NoControl;
                can_disable = Some(false);
            }
            Some(FrontierModelReasoning::Levels { values, .. }) => {
                discovery = ReasoningDiscovery::Exact;
                efforts = Some(
                    supported
                        .filter(|values| !values.is_empty())
                        .map(|values| values.to_vec())
                        .unwrap_or_else(|| values.clone()),
                );
            }
            Some(FrontierModelReasoning::Toggle { .. })
            | Some(FrontierModelReasoning::ThinkingToggle)
            | None => {
                if supported.is_some_and(|values| values.is_empty()) {
                    discovery = ReasoningDiscovery::NoControl;
                    can_disable = Some(false);
                } else if let Some(values) = supported.map(|v| v.to_vec()).or_else(|| self.reasoning.as_ref().and_then(|r| r.offered_levels())) {
                    discovery = ReasoningDiscovery::Exact;
                    efforts = Some(values);
                }
            }
        }
        match &self.reasoning {
            Some(FrontierModelReasoning::ThinkingToggle) => {
                can_disable = Some(true); off_value = Some(Value::Bool(false));
            }
            Some(FrontierModelReasoning::Toggle { off_value: off, .. }) => {
                can_disable = Some(off.is_some()); off_value = off.clone().map(Value::String);
            }
            _ => {}
        }
        if let Some(mandatory) = mandatory {
            can_disable = Some(!mandatory);
            off_value = if mandatory { None } else { Some(Value::from("none")) };
        }
        ReasoningCapability {
            discovery,
            efforts,
            budget,
            default_effort: self.default_reasoning_effort.clone(),
            can_disable,
            off_value,
            mandatory,
            source,
            fetched_at,
            cache_version: REASONING_CAPABILITY_SCHEMA_VERSION,
            wire: reasoning_wire(&self.provider, self.reasoning.as_ref()),
        }
    }

    /// Stamp this row's serialized capability. Called wherever rows are
    /// produced, so every row crossing the IPC boundary carries provenance.
    pub(crate) fn stamp_reasoning_capability(
        &mut self,
        source: ReasoningSource,
        fetched_at: u64,
        mandatory: Option<bool>,
    ) {
        let capability = self.build_reasoning_capability(source, fetched_at, mandatory);
        self.reasoning_capability = Some(capability);
    }
}

/// Exact per-model reasoning capability from official provider documentation
/// (access date 2026-10-14; the_cave/reasoning-capability-contract.md §4).
/// ONLY exact model ids appear here — never a family prefix. A model absent
/// from these tables stays `unknown` and its selection passes through.
pub(crate) fn documented_reasoning(
    provider: &str,
    model_id: &str,
) -> Option<FrontierModelReasoning> {
    fn levels(values: &[&str], default: Option<&str>) -> FrontierModelReasoning {
        FrontierModelReasoning::Levels {
            values: values.iter().map(|value| (*value).to_string()).collect(),
            default: default.map(str::to_string),
        }
    }
    match provider {
        // Exact API model pages, verified 2026-10-14. Not subscription capabilities.
        // https://developers.openai.com/api/docs/models/gpt-6-astra
        // https://developers.openai.com/api/docs/models/gpt-6.1-sol
        "openai" => match model_id {
            "gpt-6-astra" => Some(levels(&["low", "medium", "high", "xhigh", "max"], None)),
            "gpt-6.1-sol" => Some(levels(&["low", "medium", "high", "xhigh", "max"], Some("medium"))),
            _ => None,
        },
        "google" => match model_id {
            // GenerateContent `thinkingLevel` rows (Gemini 3 guide; 3.8
            // latest-model page).
            "gemini-3.8-flash" => Some(levels(&["low", "medium", "high"], Some("medium"))),
            "gemini-3.1-pro-preview" => Some(levels(&["low", "medium", "high"], Some("high"))),
            "gemini-3-pro-preview" => Some(levels(&["low", "high"], None)),
            "gemini-3-flash" => Some(levels(&["minimal", "low", "medium", "high"], None)),
            // Gemini 2.5 numeric `thinkingBudget` rows (official thinking
            // page): levels are never offered or sent for these.
            "gemini-2.5-pro" => Some(FrontierModelReasoning::NativeBudget {
                min: 128,
                max: 32_768,
                dynamic: Some(-1),
                disable: None,
            }),
            "gemini-2.5-flash" => Some(FrontierModelReasoning::NativeBudget {
                min: 0,
                max: 24_576,
                dynamic: Some(-1),
                disable: Some(0),
            }),
            "gemini-2.5-flash-lite" => Some(FrontierModelReasoning::NativeBudget {
                min: 512,
                max: 24_576,
                dynamic: Some(-1),
                disable: Some(0),
            }),
            _ => None,
        },
        "anthropic" | "claude-subscription" => match model_id {
            // Effort guide: each of these models supports all five levels;
            // the listed value is the documented default (display only).
            "claude-opus-5-5" => {
                Some(levels(&["low", "medium", "high", "xhigh", "max"], Some("medium")))
            }
            "claude-sonnet-5-5" => {
                Some(levels(&["low", "medium", "high", "xhigh", "max"], Some("high")))
            }
            "claude-opus-5" => {
                Some(levels(&["low", "medium", "high", "xhigh", "max"], Some("high")))
            }
            "claude-haiku-5-5" => {
                Some(levels(&["low", "medium", "high", "xhigh", "max"], Some("medium")))
            }
            _ => None,
        },
        _ => None,
    }
}

/// Values a model's own guide documents as REJECTED (HTTP 400) even though a
/// complete accepted set is not proven. The accepted set itself stays
/// `unknown`; only these proven rejections are enforced.
pub(crate) fn documented_effort_rejections(model_id: &str) -> Option<&'static [&'static str]> {
    match model_id {
        "gpt-6-astra" => Some(&["none"]),
        "gpt-6.1-sol" => Some(&["none", "minimal"]),
        _ => None,
    }
}

/// Anthropic's model list carries `capabilities.effort` and
/// `capabilities.thinking.types` as SEPARATE facts; only the effort object
/// may fill the effort set. Thinking modes never become effort levels.
pub(crate) fn anthropic_catalog_efforts(raw: &Value) -> Option<Vec<String>> {
    let effort = raw.get("capabilities")?.get("effort")?;
    if let Some(values) = effort.as_array() { return exact_effort_array(values); }
    let entry = effort.as_object()?;
    for key in ["supported", "levels", "values", "efforts"] {
        if let Some(value) = entry.get(key) {
            if let Some(values) = value.as_array() { return exact_effort_array(values); }
        }
    }
    // Official per-level supported objects. A reasoning/thinking boolean alone
    // cannot establish an effort list. An explicit false object is no control.
    let mut values = Vec::new();
    let mut declared = false;
    for (level, capability) in entry {
        if let Some(supported) = capability.get("supported").and_then(Value::as_bool) {
            declared = true;
            if supported { values.push(level.clone()); }
        }
    }
    declared.then_some(values)
}

/// Reject the whole malformed enumeration rather than shrinking it into a
/// different set (including a false empty/no-control declaration).
pub(crate) fn exact_effort_array(values: &[Value]) -> Option<Vec<String>> {
    values.iter().map(|value| value.as_str().filter(|value| !value.is_empty()).map(str::to_string)).collect()
}

pub(crate) fn provider_reasoning_wire(provider: &str) -> ReasoningWire {
    reasoning_wire(provider, None)
}

pub(crate) fn capability_from_parts(
    provider: &str, model_id: &str, efforts: Option<Vec<String>>, default: Option<String>,
    reasoning: Option<FrontierModelReasoning>, source: ReasoningSource, fetched_at: u64,
    mandatory: Option<bool>,
) -> ReasoningCapability {
    let row = FrontierModel {
        id: model_id.to_string(), name: model_id.to_string(), provider: provider.to_string(),
        context_window: 0, max_output_tokens: None, pricing: None,
        supported_reasoning_efforts: efforts, default_reasoning_effort: default,
        declared_release_at: None, hosted_at: None, capabilities: None,
        reasoning, reasoning_capability: None,
    };
    row.build_reasoning_capability(source, fetched_at, mandatory)
}

pub(crate) fn lookup_model_reasoning_capability(
    paths: &CodeDwellerPaths, provider_id: &str, model_id: &str,
) -> Option<ReasoningCapability> {
    if let Some(resolution) = resolve_frontier_route(paths, provider_id, model_id) {
        return Some(capability_from_parts(provider_id, model_id,
            resolution.supported_reasoning_efforts, resolution.default_reasoning_effort,
            resolution.spec.reasoning, ReasoningSource::Props, now_epoch_ms(), None));
    }
    read_frontier_config(paths).model_cache.get(provider_id)?
        .iter().find(|row| row.id == model_id)?.reasoning_capability.clone()
}

/// Create a reasoning control only from metadata actually present on the row.
/// Missing metadata remains unknown; an explicit empty list is unsupported.
fn reasoning_from_model_metadata(model: &FrontierModel) -> Option<FrontierModelReasoning> {
    if let Some(reasoning) = model.reasoning.clone() { return Some(reasoning); }
    let values = model.supported_reasoning_efforts.as_ref()?;
    if values.is_empty() { return Some(FrontierModelReasoning::None); }
    Some(FrontierModelReasoning::Levels {
        values: values.clone(),
        default: model.default_reasoning_effort.clone().filter(|default| values.contains(default)),
    })
}

fn apply_nvidia_reasoning_metadata(model: &mut FrontierModel) {
    if let Some(reasoning) = reasoning_from_model_metadata(model) {
        model.supported_reasoning_efforts = Some(reasoning.offered_levels().unwrap_or_default());
        model.default_reasoning_effort = reasoning.default_level();
        model.reasoning = Some(reasoning);
    }
}

/// One user-authored model row. Persisted only with metadata Code Dweller
/// already consumes — there is no second model registry behind this.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomFrontierModel {
    pub id: String,
    /// Optional display label. Absent means the id is shown as-is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub context_window: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    #[serde(default)]
    pub capabilities: FrontierModelCapabilities,
    #[serde(default)]
    pub reasoning: FrontierModelReasoning,
}

/// A user-authored provider profile. `id` is generated once as
/// `custom:<uuid>` and never changes on rename.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomFrontierProvider {
    /// `custom:<uuid>`. Empty on create — the save command mints one.
    pub id: String,
    pub name: String,
    pub api_format: FrontierApiFormat,
    /// Provider API root. Endpoint joining preserves path prefixes.
    pub base_url: String,
    /// A key-required profile is not activatable without a stored key.
    #[serde(default = "default_true")]
    pub api_key_required: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub models: Vec<CustomFrontierModel>,
}

/// Save payload for a custom profile. A blank/absent key means "keep the
/// stored credential"; `clear_api_key` is the explicit clear action and is
/// only honored for optional-key profiles.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierSaveCustomProviderRequest {
    pub provider: CustomFrontierProvider,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub clear_api_key: bool,
}

/// Everything request construction needs beyond the identity already on the
/// route. Resolved from the provider profile once at activation and carried
/// on `ActiveRoute`/`GenerationRoute`, so dispatch never re-reads config or
/// guesses from a name.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierRouteSpec {
    pub api_format: FrontierApiFormat,
    pub api_key_required: bool,
    pub vision: bool,
    pub tools: bool,
    /// `None` = not configured (built-ins keep today's inference). `Some` is
    /// authoritative, including `Some(FrontierModelReasoning::None)`.
    pub reasoning: Option<FrontierModelReasoning>,
}

/// Endpoint + capability resolution for one provider/model pair.
#[derive(Debug, Clone)]
pub struct FrontierRouteResolution {
    pub endpoint: String,
    pub spec: FrontierRouteSpec,
    /// Explicit output ceiling from the profile/manual row; `None` leaves the
    /// provider's own catalog lookup in charge.
    pub max_output_tokens: Option<u32>,
    /// The reasoning vocabulary this route offers. `Some(empty)` is an
    /// explicit "no control", not "unknown".
    pub supported_reasoning_efforts: Option<Vec<String>>,
    pub default_reasoning_effort: Option<String>,
}

pub(crate) const CUSTOM_PROVIDER_PREFIX: &str = "custom:";
/// Same shape as every built-in API-key target, namespaced by the UUID half
/// of the stable custom id so renaming a profile can never move the key.
const CUSTOM_KEYRING_PREFIX: &str = "CodeDweller_Frontier_custom_";
/// NVIDIA Build is a thin OpenAI-compatible adapter: these two URLs are its
/// whole surface, kept here so no unrelated inference code special-cases it.
pub(crate) const NVIDIA_CHAT_ENDPOINT: &str = "https://integrate.api.nvidia.com/v1/chat/completions";
pub(crate) const NVIDIA_MODELS_ENDPOINT: &str = "https://integrate.api.nvidia.com/v1/models";
/// NVIDIA's listing states ids only — no per-model limits. Each id also
/// publishes a public model card at build.nvidia.com/<id>.md whose
/// Specifications block carries the real context window; discovery enriches
/// rows from there, so this fallback only covers cards that are missing or
/// silent.
const NVIDIA_CONTEXT_FALLBACK: u32 = 128_000;
const NVIDIA_MODEL_DOC_BASE: &str = "https://build.nvidia.com/";
const NVIDIA_SITEMAP_URL: &str = "https://build.nvidia.com/sitemap.xml";
/// One card, not the whole enrichment pass: with 10 concurrent fetches a slow
/// site costs seconds per batch, never minutes.
const NVIDIA_DOC_FETCH_TIMEOUT: Duration = Duration::from_secs(6);

pub(crate) fn is_custom_provider_ref(provider_ref: &str) -> bool {
    provider_ref.starts_with(CUSTOM_PROVIDER_PREFIX)
}

/// Keyring target for a custom profile: derived once from the immutable UUID
/// in the id, so a rename keeps the stored credential.
pub(crate) fn custom_keyring_target(provider_ref: &str) -> Result<String, String> {
    let uuid = provider_ref
        .strip_prefix(CUSTOM_PROVIDER_PREFIX)
        .ok_or_else(|| format!("'{provider_ref}' is not a custom provider id"))?;
    uuid::Uuid::parse_str(uuid)
        .map_err(|_| format!("custom provider id '{provider_ref}' is not a valid uuid"))?;
    // The keyring namespace only accepts [A-Za-z0-9_], so the dashes are
    // folded rather than dropped — two uuids must never collide.
    Ok(format!("{CUSTOM_KEYRING_PREFIX}{}", uuid.replace('-', "_")))
}

/// Join a provider API root with a protocol suffix.
///
/// Meaningful path prefixes survive, a trailing slash never doubles, and a
/// base that already ends in the suffix (or in `/v1` for the Anthropic
/// suffix) is not suffixed a second time.
pub(crate) fn join_frontier_endpoint(base_url: &str, api_format: FrontierApiFormat) -> String {
    let base = base_url.trim().trim_end_matches('/');
    let suffix = api_format.endpoint_suffix();
    if base.ends_with(suffix) {
        return base.to_string();
    }
    if let Some(rest) = suffix.strip_prefix("v1/") {
        if base.ends_with("/v1") {
            return format!("{base}/{rest}");
        }
    }
    format!("{base}/{suffix}")
}

/// Validate and normalize a user-managed endpoint root.
///
/// Accepts HTTP as well as HTTPS so localhost and private-network inference
/// servers work; rejects anything that would silently redirect or smuggle
/// credentials.
pub(crate) fn validate_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Base URL is required.".to_string());
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("Base URL must not contain whitespace.".to_string());
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|error| format!("Base URL is not a valid URL: {error}"))?;
    match parsed.scheme() {
        "http" | "https" => {}
        scheme => {
            return Err(format!(
                "Base URL scheme '{scheme}' is not supported. Use http:// or https://."
            ));
        }
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(
            "Base URL must not embed credentials — store the API key instead.".to_string(),
        );
    }
    if parsed.fragment().is_some() {
        return Err("Base URL must not contain a fragment (#...).".to_string());
    }
    if parsed.host_str().is_none() {
        return Err("Base URL must include a host.".to_string());
    }
    Ok(parsed.to_string())
}

pub(crate) fn validate_custom_model(model: &CustomFrontierModel) -> Result<(), String> {
    if model.id.trim().is_empty() {
        return Err("Model ID is required.".to_string());
    }
    if model.id.trim() != model.id {
        return Err(format!(
            "Model ID '{}' must not start or end with whitespace.",
            model.id
        ));
    }
    if model.context_window == 0 {
        return Err(format!(
            "Model '{}' needs a context window greater than zero.",
            model.id
        ));
    }
    if let Some(max_output) = model.max_output_tokens {
        if max_output == 0 {
            return Err(format!(
                "Model '{}' max output tokens must be greater than zero.",
                model.id
            ));
        }
        if max_output > model.context_window {
            return Err(format!(
                "Model '{}' max output tokens ({max_output}) cannot exceed its context window ({}).",
                model.id, model.context_window
            ));
        }
    }
    if let Some(name) = model.name.as_deref() {
        if name.trim() != name {
            return Err(format!(
                "Model '{}' label must not start or end with whitespace.",
                model.id
            ));
        }
    }
    validate_reasoning(&model.reasoning)
        .map_err(|error| format!("Model '{}' reasoning: {error}", model.id))
}

fn validate_reasoning(reasoning: &FrontierModelReasoning) -> Result<(), String> {
    match reasoning {
        FrontierModelReasoning::None
        | FrontierModelReasoning::ThinkingToggle
        | FrontierModelReasoning::GatewayVocab => Ok(()),
        FrontierModelReasoning::NativeBudget { min, max, .. } => {
            if min > max {
                return Err(format!("thinkingBudget minimum {min} exceeds maximum {max}."));
            }
            Ok(())
        }
        FrontierModelReasoning::Toggle { on_value, off_value } => {
            if on_value.trim().is_empty() || on_value.trim() != on_value {
                return Err("Toggle On wire value must be non-empty and have no surrounding whitespace.".to_string());
            }
            if off_value.as_ref().is_some_and(|value| value.trim().is_empty() || value.trim() != value) {
                return Err("Toggle Off wire value must be non-empty and have no surrounding whitespace.".to_string());
            }
            Ok(())
        }
        FrontierModelReasoning::Levels { values, default } => {
            if values.is_empty() { return Err("Reasoning levels must not be empty.".to_string()); }
            let mut seen = std::collections::BTreeSet::new();
            for value in values {
                if value.trim().is_empty() || value.trim() != value {
                    return Err(format!("Reasoning level '{value}' must be non-empty without surrounding whitespace."));
                }
                if !seen.insert(value.as_str()) { return Err(format!("Reasoning level '{value}' is listed twice.")); }
            }
            if let Some(default) = default {
                if !values.iter().any(|value| value == default) {
                    return Err(format!("Default reasoning level '{default}' must be one of the configured levels."));
                }
            }
            Ok(())
        }
    }
}

pub(crate) fn validate_custom_provider(
    provider: &CustomFrontierProvider,
) -> Result<(), String> {
    if provider.name.trim().is_empty() {
        return Err("Provider name is required.".to_string());
    }
    if provider.name.trim() != provider.name {
        return Err("Provider name must not start or end with whitespace.".to_string());
    }
    if provider.id.is_empty() {
        return Err("Provider id is missing — save again to mint one.".to_string());
    }
    // Validated structurally, not just for shape: the id is what the keyring
    // target and every model/favorite key are derived from.
    custom_keyring_target(&provider.id)?;
    validate_base_url(&provider.base_url)?;
    if provider.models.is_empty() {
        return Err("Add at least one model (its ID is enough to start).".to_string());
    }
    let mut seen = std::collections::BTreeSet::new();
    for model in &provider.models {
        validate_custom_model(model)?;
        if !seen.insert(model.id.as_str()) {
            return Err(format!("Model '{}' is listed twice.", model.id));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PersistedFrontierConfig {
    /// Shape of the cached model rows. Bumped whenever a field is added that
    /// only a provider fetch can populate, so the stale rows are dropped
    /// instead of persisting as silently-absent values.
    #[serde(default)]
    cache_version: u32,
    #[serde(default)]
    connected: BTreeMap<String, PersistedConnection>,
    #[serde(default)]
    model_cache: BTreeMap<String, Vec<FrontierModel>>,
    #[serde(default)]
    models_fetched_at: BTreeMap<String, String>,
    #[serde(default)]
    validation_errors: BTreeMap<String, Option<String>>,
    #[serde(default)]
    feature_flags: BTreeMap<String, bool>,
    /// Per-model upstream host preference, keyed `"<provider>/<model_id>"`.
    ///
    /// User configuration, not fetched data, so the cache-version migration
    /// above deliberately leaves it alone: a refetch replaces the catalog, and
    /// silently discarding a routing choice along with it would look like the
    /// setting had never been saved.
    #[serde(default)]
    model_routing: BTreeMap<String, PersistedModelRouting>,
    /// User-authored provider profiles, in the order the user created them.
    /// Serde-defaulted so a config written before this feature still loads
    /// (and a config written with it still loads in an older build).
    #[serde(default)]
    custom_providers: Vec<CustomFrontierProvider>,
    /// Editable model metadata for built-in providers whose catalog rows the
    /// user may extend or override, keyed by built-in provider id (`nvidia`).
    /// Kept apart from `model_cache` because a refetch replaces the cache and
    /// must never silently discard a manual row or its overrides.
    #[serde(default)]
    manual_models: BTreeMap<String, Vec<CustomFrontierModel>>,
}

/// Which upstream hosts a model should be routed to, in preference order.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedModelRouting {
    /// Routing slugs, most preferred first. The first entry is where a
    /// conversation should land; the rest are fallbacks tried in turn. Empty
    /// means no preference — the gateway load-balances, which is what leaves a
    /// conversation unable to read its own prompt cache.
    #[serde(default)]
    pub order: Vec<String>,
    /// Whether the gateway may route outside `order` when none of the ranked
    /// hosts can serve. On keeps the request alive at the cost of a cold
    /// cache; off fails the request rather than land somewhere unranked.
    #[serde(default = "default_allow_fallbacks")]
    pub allow_fallbacks: bool,
}

fn default_allow_fallbacks() -> bool {
    true
}

impl Default for PersistedModelRouting {
    fn default() -> Self {
        Self {
            order: Vec::new(),
            allow_fallbacks: true,
        }
    }
}

fn model_routing_key(provider_id: &str, model_id: &str) -> String {
    format!("{provider_id}/{model_id}")
}

/// The saved host preference for one model, if the user set one.
pub(crate) fn lookup_model_routing(
    paths: &CodeDwellerPaths,
    provider_id: &str,
    model_id: &str,
) -> Option<PersistedModelRouting> {
    read_frontier_config(paths)
        .model_routing
        .get(&model_routing_key(provider_id, model_id))
        .cloned()
        .filter(|routing| !routing.order.is_empty())
}

#[derive(Debug, Clone, Deserialize)]
struct OAuthProvidersFile {
    providers: OAuthProviderMap,
}

#[derive(Debug, Clone, Deserialize)]
struct OAuthProviderMap {
    chatgpt: Option<ChatGptProviderConfig>,
    #[serde(rename = "cline-pass")]
    cline_pass: Option<ChatGptProviderConfig>,
    xai: Option<ChatGptProviderConfig>,
    #[serde(rename = "claude-subscription")]
    claude_subscription: Option<ChatGptProviderConfig>,
}

#[derive(Debug, Clone, Deserialize)]
struct ChatGptProviderConfig {
    label: String,
    available_models: Vec<ChatGptSubscriptionModel>,
}

#[derive(Debug, Clone, Deserialize)]
struct ChatGptSubscriptionModel {
    id: String,
    label: String,
    context_window: u32,
    #[serde(default)]
    max_output_tokens: Option<u32>,
}

#[derive(Debug, Clone)]
struct OAuthConfigLoad {
    chatgpt: ChatGptProviderConfig,
    cline_pass: Option<ChatGptProviderConfig>,
    xai: Option<ChatGptProviderConfig>,
    claude_subscription: Option<ChatGptProviderConfig>,
    source: String,
}

// Async so the per-provider keyring + OAuth-config reads run on a worker thread
// instead of freezing the UI thread every time the Frontier tab is opened.
#[tauri::command]
pub async fn frontier_list_providers(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<FrontierProviderList> {
    let paths = paths.inner().clone();
    tauri::async_runtime::spawn_blocking(move || build_provider_list(&paths))
        .await
        .map_err(|error| {
            CommandError::FrontierProviderFailed(format!("list providers task: {error}"))
        })?
}

#[tauri::command]
pub async fn frontier_connect_provider(
    paths: State<'_, CodeDwellerPaths>,
    request: FrontierConnectRequest,
) -> CommandResult<FrontierProviderCard> {
    let paths = paths.inner().clone();
    let provider = request.provider;
    ensure_builtin_provider_available(provider)?;
    let target = provider.production_keyring_target().ok_or_else(|| {
        CommandError::FrontierProviderFailed(format!(
            "{} subscription uses OAuth, not API-key connect.",
            provider.label()
        ))
    })?;
    let api_key = request.api_key.trim().to_string();
    if api_key.is_empty() {
        return Err(CommandError::FrontierProviderFailed(
            "API key is required.".to_string(),
        ));
    }
    // Discovery happens before the credential is stored for every provider
    // except NVIDIA, where a listing that fails is a reported discovery
    // problem rather than a failed connection: the endpoint still works and
    // manual model entry is the documented fallback.
    let discovery = validate_frontier_provider(provider, &api_key).await;
    let (models, discovery_error) = match discovery {
        Ok(models) => (Some(models), None),
        Err(error) if provider == FrontierProviderId::Nvidia => {
            (None, Some(frontier_error_text(error)))
        }
        Err(error) => return Err(error),
    };
    secure_keyring::set(&target, &api_key).map_err(|error| {
        CommandError::FrontierProviderFailed(format!(
            "store {} API key: {error}",
            provider.as_str()
        ))
    })?;

    let mut config = read_frontier_config(&paths);
    let key = provider.as_str().to_string();
    config.connected.insert(
        key.clone(),
        PersistedConnection {
            account: Some("API key active".to_string()),
        },
    );
    // A failed listing keeps whatever catalog the last successful one cached
    // instead of blanking it.
    if let Some(models) = models {
        config.model_cache.insert(key.clone(), models);
    }
    config.models_fetched_at.insert(key.clone(), now());
    config.validation_errors.insert(key, discovery_error);
    write_frontier_config(&paths, &config)?;
    provider_card(&paths, &config, provider)
}

/// The message a `CommandError` carries, for callers that downgrade an error
/// into a card/`validation_errors` entry instead of failing the command.
fn frontier_error_text(error: CommandError) -> String {
    match error {
        CommandError::FrontierProviderFailed(message) => message,
        other => format!("{other:?}"),
    }
}

/// Re-fetch the live model list for a connected API-key provider using the
/// stored key, replacing the connect-time cache so newly released models show
/// up without a disconnect/reconnect cycle.
#[tauri::command]
pub async fn frontier_refresh_provider_models(
    paths: State<'_, CodeDwellerPaths>,
    provider: FrontierProviderId,
) -> CommandResult<FrontierProviderCard> {
    ensure_builtin_provider_available(provider)?;
    let paths = paths.inner().clone();
    let target = provider.production_keyring_target().ok_or_else(|| {
        CommandError::FrontierProviderFailed(format!(
            "{} subscription models come from oauth-providers.json, not a live model list.",
            provider.label()
        ))
    })?;
    let api_key = secure_keyring::get(&target)
        .map_err(|error| {
            CommandError::FrontierProviderFailed(format!(
                "read {} API key: {error}",
                provider.as_str()
            ))
        })?
        .filter(|key| !key.trim().is_empty())
        .ok_or_else(|| {
            CommandError::FrontierProviderFailed(format!(
                "{} is not connected. Add an API key before refreshing models.",
                provider.label()
            ))
        })?;
    let discovery = validate_frontier_provider(provider, &api_key).await;
    let mut config = read_frontier_config(&paths);
    let key = provider.as_str().to_string();
    match discovery {
        Ok(models) => {
            config.model_cache.insert(key.clone(), models);
            config.models_fetched_at.insert(key.clone(), now());
            config.validation_errors.insert(key, None);
        }
        // A failed NVIDIA listing reports itself on the card and leaves both
        // the stored credential and the previous catalog (manual rows
        // included) exactly as they were.
        Err(error) if provider == FrontierProviderId::Nvidia => {
            config.models_fetched_at.insert(key.clone(), now());
            config
                .validation_errors
                .insert(key, Some(frontier_error_text(error)));
        }
        Err(error) => return Err(error),
    }
    write_frontier_config(&paths, &config)?;
    provider_card(&paths, &config, provider)
}

/// Resolve the endpoint and runtime capabilities for one provider/model pair.
///
/// This is the single place custom and NVIDIA routes are turned into request
/// data. `None` means "built-in provider with existing behavior" — those keep
/// their unchanged endpoint/auth/reasoning paths.
pub(crate) fn resolve_frontier_route(
    paths: &CodeDwellerPaths,
    provider_ref: &str,
    model_id: &str,
) -> Option<FrontierRouteResolution> {
    if !provider_ref_available(provider_ref) {
        return None;
    }
    let config = read_frontier_config(paths);
    if is_custom_provider_ref(provider_ref) {
        let profile = find_custom_provider(&config, provider_ref)?;
        // A disabled profile resolves to nothing rather than to a route the
        // user turned off.
        if !profile.enabled {
            return None;
        }
        let model = profile.models.iter().find(|model| model.id == model_id)?;
        return Some(FrontierRouteResolution {
            endpoint: join_frontier_endpoint(&profile.base_url, profile.api_format),
            spec: FrontierRouteSpec {
                api_format: profile.api_format,
                api_key_required: profile.api_key_required,
                vision: model.capabilities.vision,
                tools: model.capabilities.tools,
                reasoning: Some(model.reasoning.clone()),
            },
            max_output_tokens: model.max_output_tokens,
            supported_reasoning_efforts: Some(
                model.reasoning.offered_levels().unwrap_or_default(),
            ),
            default_reasoning_effort: model.reasoning.default_level(),
        });
    }
    if provider_ref == FrontierProviderId::Nvidia.as_str() {
        let manual = config
            .manual_models
            .get(FrontierProviderId::Nvidia.as_str())
            .and_then(|rows| rows.iter().find(|model| model.id == model_id));
        let cached = config
            .model_cache
            .get(FrontierProviderId::Nvidia.as_str())
            .and_then(|rows| rows.iter().find(|model| model.id == model_id));
        let reasoning = manual.map(|model| model.reasoning.clone())
            .or_else(|| cached.and_then(reasoning_from_model_metadata));
        return Some(FrontierRouteResolution {
            endpoint: NVIDIA_CHAT_ENDPOINT.to_string(),
            spec: FrontierRouteSpec {
                api_format: FrontierApiFormat::OpenaiChatCompletions,
                api_key_required: true,
                vision: manual.map(|model| model.capabilities.vision).unwrap_or(false),
                tools: manual.map(|model| model.capabilities.tools).unwrap_or(true),
                reasoning: reasoning.clone(),
            },
            max_output_tokens: manual
                .and_then(|model| model.max_output_tokens)
                .or_else(|| cached.and_then(|model| model.max_output_tokens)),
            supported_reasoning_efforts: reasoning.as_ref().map(|value| value.offered_levels().unwrap_or_default()),
            default_reasoning_effort: reasoning.as_ref().and_then(|value| value.default_level()),
        });
    }
    None
}

/// Replace the manual model rows for a built-in provider.
///
/// This is the same metadata shape custom models use, so NVIDIA's fallback
/// entry and its capability overrides are edited in one place. Discovery is
/// never touched: a refetch merges around these rows, never over them.
#[tauri::command]
pub fn frontier_save_manual_models(
    paths: State<'_, CodeDwellerPaths>,
    provider: String,
    models: Vec<CustomFrontierModel>,
) -> CommandResult<FrontierProviderList> {
    if !provider_ref_available(&provider) {
        return Err(CommandError::FrontierProviderFailed(
            "NVIDIA Build is not available in this build.".to_string(),
        ));
    }
    if provider != FrontierProviderId::Nvidia.as_str() {
        return Err(CommandError::FrontierProviderFailed(format!(
            "Manual models are not editable for '{provider}'."
        )));
    }
    for model in &models {
        validate_custom_model(model).map_err(CommandError::FrontierProviderFailed)?;
    }
    let mut seen = std::collections::BTreeSet::new();
    for model in &models {
        if !seen.insert(model.id.as_str()) {
            return Err(CommandError::FrontierProviderFailed(format!(
                "Model '{}' is listed twice.",
                model.id
            )));
        }
    }
    let mut config = read_frontier_config(paths.inner());
    if models.is_empty() {
        config.manual_models.remove(&provider);
    } else {
        config.manual_models.insert(provider, models);
    }
    write_frontier_config(paths.inner(), &config)?;
    build_provider_list(paths.inner())
}

/// The hosts serving one model, plus the ranking the user saved for it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierModelRouting {
    endpoints: Vec<FrontierModelEndpoint>,
    /// Saved routing slugs, most preferred first. Empty means no preference.
    order: Vec<String>,
    allow_fallbacks: bool,
}

/// List the upstream hosts serving one OpenRouter model, with the saved
/// ranking for it.
///
/// Called when a model is selected, not during a catalog refresh: OpenRouter
/// publishes no bulk form of this, so covering all 430 models would be 430
/// requests for a list the user reads one row of.
#[tauri::command]
pub async fn frontier_list_model_endpoints(
    paths: State<'_, CodeDwellerPaths>,
    provider: FrontierProviderId,
    model_id: String,
) -> CommandResult<FrontierModelRouting> {
    ensure_builtin_provider_available(provider)?;
    let saved = read_frontier_config(paths.inner())
        .model_routing
        .get(&model_routing_key(provider.as_str(), &model_id))
        .cloned()
        .unwrap_or_default();
    if provider != FrontierProviderId::Openrouter {
        // Every other provider serves its own models, so "which host" is not a
        // question that has an answer there.
        return Ok(FrontierModelRouting {
            endpoints: Vec::new(),
            order: saved.order,
            allow_fallbacks: saved.allow_fallbacks,
        });
    }
    let slug = model_id.trim().trim_matches('/');
    if slug.is_empty() || slug.contains('?') || slug.contains('#') {
        return Err(CommandError::FrontierProviderFailed(format!(
            "'{model_id}' is not a routable OpenRouter model id."
        )));
    }
    let client = Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("CodeDweller/0.1")
        .build()
        .map_err(|error| {
            CommandError::FrontierProviderFailed(format!("build provider client: {error}"))
        })?;
    // Public listing — no key needed, and deliberately not sent: this is
    // catalog metadata, not account state.
    let response = client
        .get(format!(
            "https://openrouter.ai/api/v1/models/{slug}/endpoints"
        ))
        .header("HTTP-Referer", "https://codedweller.local")
        .header("X-Title", "Code Dweller")
        .send()
        .await
        .map_err(|error| {
            CommandError::FrontierProviderFailed(format!("list endpoints for {slug}: {error}"))
        })?;
    let status = response.status();
    if !status.is_success() {
        return Err(CommandError::FrontierProviderFailed(format!(
            "OpenRouter returned HTTP {} listing endpoints for {slug}.",
            status.as_u16()
        )));
    }
    let body: Value = response.json().await.map_err(|error| {
        CommandError::FrontierProviderFailed(format!("parse endpoints for {slug}: {error}"))
    })?;
    let endpoints: Vec<FrontierModelEndpoint> = body
        .get("data")
        .and_then(|data| data.get("endpoints"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(normalize_openrouter_endpoint)
        .collect();
    // A saved slug that no longer serves this model would be sent as a ranked
    // preference the gateway silently ignores, which reads as the ranking
    // being honoured when it is not. Drop it here rather than render it.
    let live: Vec<&str> = endpoints.iter().map(|e| e.tag.as_str()).collect();
    let order = saved
        .order
        .into_iter()
        .filter(|tag| live.contains(&tag.as_str()))
        .collect();
    Ok(FrontierModelRouting {
        endpoints,
        order,
        allow_fallbacks: saved.allow_fallbacks,
    })
}

/// Save (or clear) the ranked host preference for one model.
///
/// An empty `order` removes the preference, restoring gateway load-balancing.
#[tauri::command]
pub fn frontier_set_model_routing(
    paths: State<'_, CodeDwellerPaths>,
    provider: FrontierProviderId,
    model_id: String,
    order: Vec<String>,
    allow_fallbacks: bool,
) -> CommandResult<FrontierModelRouting> {
    ensure_builtin_provider_available(provider)?;
    let paths = paths.inner();
    let mut config = read_frontier_config(paths);
    let key = model_routing_key(provider.as_str(), &model_id);
    // Rank is the whole point of the list, so the order is preserved as given
    // and only exact repeats are dropped — a slug listed twice would push its
    // own fallbacks down the list for no reason.
    let mut seen = std::collections::BTreeSet::new();
    let order: Vec<String> = order
        .into_iter()
        .map(|tag| tag.trim().to_string())
        .filter(|tag| !tag.is_empty() && seen.insert(tag.clone()))
        .collect();
    if order.is_empty() {
        config.model_routing.remove(&key);
    } else {
        config.model_routing.insert(
            key,
            PersistedModelRouting {
                order: order.clone(),
                allow_fallbacks,
            },
        );
    }
    write_frontier_config(paths, &config)?;
    Ok(FrontierModelRouting {
        endpoints: Vec::new(),
        order,
        allow_fallbacks,
    })
}

fn normalize_openrouter_endpoint(raw: &Value) -> Option<FrontierModelEndpoint> {
    // No tag means nothing to route with, which is the only field this row
    // exists to carry — a row without one would render as an unselectable
    // entry claiming to be selectable.
    let tag = raw.get("tag").and_then(Value::as_str)?.to_string();
    let pricing = raw.get("pricing").unwrap_or(&Value::Null);
    let per_million = |key: &str| {
        pricing
            .get(key)
            .and_then(Value::as_str)
            .and_then(|value| value.parse::<f64>().ok())
            .map(|value| value * 1_000_000.0)
    };
    Some(FrontierModelEndpoint {
        provider_name: raw
            .get("provider_name")
            .and_then(Value::as_str)
            .unwrap_or(&tag)
            .to_string(),
        tag,
        context_length: raw
            .get("context_length")
            .and_then(Value::as_u64)
            .map(|value| value as u32),
        max_completion_tokens: raw
            .get("max_completion_tokens")
            .and_then(Value::as_u64)
            .map(|value| value as u32),
        quantization: raw
            .get("quantization")
            .and_then(Value::as_str)
            .map(str::to_string),
        input_per_million: per_million("prompt"),
        cached_input_per_million: per_million("input_cache_read"),
        output_per_million: per_million("completion"),
        discount: pricing
            .get("discount")
            .and_then(Value::as_f64)
            .filter(|value| *value > 0.0),
        uptime_last_30m: raw.get("uptime_last_30m").and_then(Value::as_f64),
        supports_implicit_caching: raw
            .get("supports_implicit_caching")
            .and_then(Value::as_bool),
    })
}

#[tauri::command]
pub fn frontier_disconnect_provider(
    paths: State<'_, CodeDwellerPaths>,
    provider: FrontierProviderId,
) -> CommandResult<FrontierProviderCard> {
    ensure_builtin_provider_available(provider)?;
    let target = provider.production_keyring_target().ok_or_else(|| {
        CommandError::FrontierProviderFailed(format!(
            "{} subscription disconnect is handled by subscription OAuth.",
            provider.label()
        ))
    })?;
    secure_keyring::delete(&target).map_err(|error| {
        CommandError::FrontierProviderFailed(format!(
            "delete {} API key: {error}",
            provider.as_str()
        ))
    })?;
    let mut config = read_frontier_config(paths.inner());
    let key = provider.as_str();
    config.connected.remove(key);
    config.model_cache.remove(key);
    config.models_fetched_at.remove(key);
    config.validation_errors.remove(key);
    write_frontier_config(paths.inner(), &config)?;
    provider_card(paths.inner(), &config, provider)
}

/// Enable/disable any provider by reference: built-in short ids keep the
/// existing feature-flag path, custom profiles flip their own `enabled`.
#[tauri::command]
pub fn frontier_set_provider_enabled(
    paths: State<'_, CodeDwellerPaths>,
    provider: String,
    enabled: bool,
) -> CommandResult<FrontierProviderCard> {
    let mut config = read_frontier_config(paths.inner());
    if is_custom_provider_ref(&provider) {
        let mut profile = find_custom_provider(&config, &provider).cloned().ok_or_else(|| {
            CommandError::FrontierProviderFailed(format!(
                "Custom provider '{provider}' no longer exists."
            ))
        })?;
        profile.enabled = enabled;
        validate_custom_provider(&profile).map_err(CommandError::FrontierProviderFailed)?;
        upsert_custom_provider(&mut config, profile.clone());
        write_frontier_config(paths.inner(), &config)?;
        return custom_provider_card(&profile);
    }
    let provider = parse_builtin_provider(&provider)?;
    config
        .feature_flags
        .insert(provider.as_str().to_string(), enabled);
    write_frontier_config(paths.inner(), &config)?;
    provider_card(paths.inner(), &config, provider)
}

/// Create or update a custom provider profile.
///
/// Validation runs first, credentials second, and the config write is rolled
/// back against the keyring if it fails — so no failure mode can leave a
/// profile whose stored credential no longer matches it.
#[tauri::command]
pub fn frontier_save_custom_provider(
    paths: State<'_, CodeDwellerPaths>,
    request: FrontierSaveCustomProviderRequest,
) -> CommandResult<FrontierProviderList> {
    let mut profile = request.provider;
    if profile.id.trim().is_empty() {
        profile.id = format!("{CUSTOM_PROVIDER_PREFIX}{}", uuid::Uuid::new_v4());
    }
    profile.base_url = validate_base_url(&profile.base_url)
        .map_err(CommandError::FrontierProviderFailed)?;
    validate_custom_provider(&profile).map_err(CommandError::FrontierProviderFailed)?;
    if request.clear_api_key && profile.api_key_required {
        return Err(CommandError::FrontierProviderFailed(
            "Only a provider with an optional API key can have its key cleared. Turn off \"API key required\" first."
                .to_string(),
        ));
    }
    let target =
        custom_keyring_target(&profile.id).map_err(CommandError::FrontierProviderFailed)?;
    let incoming_key = request
        .api_key
        .map(|key| key.trim().to_string())
        .filter(|key| !key.is_empty());
    let previous_key = secure_keyring::get(&target)
        .map_err(|error| {
            CommandError::FrontierProviderFailed(format!("read {} API key: {error}", profile.name))
        })?
        .filter(|key| !key.trim().is_empty());

    // Credential first: if this fails, the profile has not been touched.
    let mut key_changed = false;
    if let Some(key) = incoming_key.as_deref() {
        secure_keyring::set(&target, key).map_err(|error| {
            CommandError::FrontierProviderFailed(format!("store {} API key: {error}", profile.name))
        })?;
        key_changed = true;
    } else if request.clear_api_key {
        secure_keyring::delete(&target).map_err(|error| {
            CommandError::FrontierProviderFailed(format!("clear {} API key: {error}", profile.name))
        })?;
        key_changed = true;
    }

    let mut config = read_frontier_config(&paths);
    upsert_custom_provider(&mut config, profile);
    if let Err(error) = write_frontier_config(&paths, &config) {
        if key_changed {
            // Put the credential back exactly as it was, so the surviving
            // profile still matches the key it was saved with.
            let restore = match previous_key.as_deref() {
                Some(key) => secure_keyring::set(&target, key),
                None => secure_keyring::delete(&target),
            };
            if let Err(restore_error) = restore {
                eprintln!("[frontier] could not restore keyring after failed save: {restore_error}");
            }
        }
        return Err(error);
    }
    build_provider_list(&paths)
}

/// Remove a custom provider, its models and its stored credential.
#[tauri::command]
pub fn frontier_delete_custom_provider(
    paths: State<'_, CodeDwellerPaths>,
    provider: String,
) -> CommandResult<FrontierProviderList> {
    if !is_custom_provider_ref(&provider) {
        return Err(CommandError::FrontierProviderFailed(format!(
            "'{provider}' is not a custom provider."
        )));
    }
    let target = custom_keyring_target(&provider).map_err(CommandError::FrontierProviderFailed)?;
    let mut config = read_frontier_config(paths.inner());
    let before = config.custom_providers.len();
    config
        .custom_providers
        .retain(|profile| profile.id != provider);
    if config.custom_providers.len() == before {
        return Err(CommandError::FrontierProviderFailed(format!(
            "Custom provider '{provider}' no longer exists."
        )));
    }
    config.feature_flags.remove(&provider);
    // The profile goes first: a keyring failure must never resurrect a
    // provider the user just confirmed deleting.
    write_frontier_config(paths.inner(), &config)?;
    if let Err(error) = secure_keyring::delete(&target) {
        eprintln!("[frontier] could not delete keyring entry {target}: {error}");
    }
    build_provider_list(paths.inner())
}

fn parse_builtin_provider(provider_ref: &str) -> CommandResult<FrontierProviderId> {
    let provider =
        serde_json::from_value::<FrontierProviderId>(Value::String(provider_ref.to_string()))
            .map_err(|_| {
            CommandError::FrontierProviderFailed(format!(
                "Unknown frontier provider '{provider_ref}'."
            ))
        })?;
    ensure_builtin_provider_available(provider)?;
    Ok(provider)
}

fn upsert_custom_provider(config: &mut PersistedFrontierConfig, profile: CustomFrontierProvider) {
    if let Some(existing) = config
        .custom_providers
        .iter_mut()
        .find(|existing| existing.id == profile.id)
    {
        // The id is immutable, so an edit can never silently fork into a
        // second profile with a second keyring target.
        *existing = profile;
    } else {
        config.custom_providers.push(profile);
    }
}

fn build_provider_list(paths: &CodeDwellerPaths) -> CommandResult<FrontierProviderList> {
    let config = read_frontier_config(paths);
    let oauth = load_oauth_config(paths)?;
    let mut providers = CARD_ORDER
        .iter()
        .filter(|provider| builtin_provider_visible(**provider))
        .map(|provider| provider_card_with_oauth(paths, &config, Some(&oauth), *provider))
        .collect::<CommandResult<Vec<_>>>()?;
    // Custom profiles ride the same list as built-ins: one catalog source for
    // the picker, one card shape for the UI. Disabled profiles stay listed so
    // the card that re-enables them cannot disappear after a toggle.
    for profile in &config.custom_providers {
        providers.push(custom_provider_card(profile)?);
    }
    Ok(FrontierProviderList {
        chunk: "T-18",
        data_root: paths.data_root.to_string_lossy().to_string(),
        providers,
        oauth_config_source: oauth.source,
        timestamp: now(),
    })
}

fn provider_card(
    paths: &CodeDwellerPaths,
    config: &PersistedFrontierConfig,
    provider: FrontierProviderId,
) -> CommandResult<FrontierProviderCard> {
    provider_card_with_oauth(paths, config, None, provider)
}

fn provider_card_with_oauth(
    paths: &CodeDwellerPaths,
    config: &PersistedFrontierConfig,
    oauth: Option<&OAuthConfigLoad>,
    provider: FrontierProviderId,
) -> CommandResult<FrontierProviderCard> {
    let key = provider.as_str();
    let enabled = provider_enabled(config, provider);
    if provider.kind() == FrontierProviderKind::Subscription {
        let loaded;
        let oauth = match oauth {
            Some(oauth) => oauth,
            None => {
                loaded = load_oauth_config(paths)?;
                &loaded
            }
        };
        let provider_config = match provider {
            FrontierProviderId::Chatgpt => Some(&oauth.chatgpt),
            FrontierProviderId::ClinePass => oauth.cline_pass.as_ref(),
            FrontierProviderId::Xai => oauth.xai.as_ref(),
            FrontierProviderId::ClaudeSubscription => oauth.claude_subscription.as_ref(),
            _ => None,
        };
        let Some(provider_config) = provider_config else {
            return Ok(FrontierProviderCard {
                id: provider.as_str().to_string(),
                label: provider.label().to_string(),
                description: provider.description().to_string(),
                kind: provider.kind(),
                source: FrontierProviderSource::Builtin,
                api_key_required: true,
                enabled,
                connected: false,
                account: None,
                model_count: 0,
                models: Vec::new(),
                error: Some(format!(
                    "{} OAuth config is not configured yet.",
                    provider.label()
                )),
                base_url: None,
                api_format: None,
                models_fetched_at: None,
            });
        };
        let models = provider_config
            .available_models
            .iter()
            .map(|model| {
                let mut row = FrontierModel {
                    id: model.id.clone(),
                    name: model.label.clone(),
                    provider: provider.as_str().to_string(),
                    context_window: model.context_window,
                    max_output_tokens: model.max_output_tokens,
                    pricing: None,
                    supported_reasoning_efforts: None,
                    default_reasoning_effort: None,
                    declared_release_at: crate::model_releases::declared_release_date(&model.id),
                    hosted_at: None,
                    capabilities: None,
                    reasoning: None,
                    reasoning_capability: None,
                };
                // Static OAuth config publishes no reasoning metadata; the
                // honest discovery state is `unknown`, never a name guess.
                row.stamp_reasoning_capability(
                    ReasoningSource::Unverified,
                    now_epoch_ms(),
                    None,
                );
                row
            })
            .collect::<Vec<_>>();
        return Ok(FrontierProviderCard {
            id: provider.as_str().to_string(),
            label: provider_config.label.clone(),
            description: provider.description().to_string(),
            kind: provider.kind(),
            source: FrontierProviderSource::Builtin,
            api_key_required: true,
            enabled,
            connected: false,
            account: Some("OAuth config ready".to_string()),
            model_count: models.len(),
            models,
            error: None,
            base_url: None,
            api_format: None,
            models_fetched_at: None,
        });
    }

    let connected = keyring_has_provider_key(provider)?;
    let mut models = if connected {
        config.model_cache.get(key).cloned().unwrap_or_default()
    } else {
        Vec::new()
    };
    // Cached rows were serialized before this field existed and deserialize as
    // `None`, so stamp it on the way out rather than only at normalization.
    // The date is derived from the model id, so a cache written by any earlier
    // version still sorts correctly without waiting for a refetch.
    for model in &mut models {
        model.declared_release_at = crate::model_releases::declared_release_date(&model.id);
    }
    // NVIDIA's manual rows are user data, not catalog output: they survive a
    // refresh that succeeds, a refresh that fails, and a discovery response
    // that never listed them at all.
    if provider == FrontierProviderId::Nvidia {
        merge_manual_models(&mut models, config.manual_models.get(key));
    }
    Ok(FrontierProviderCard {
        id: provider.as_str().to_string(),
        label: provider.label().to_string(),
        description: provider.description().to_string(),
        kind: provider.kind(),
        source: FrontierProviderSource::Builtin,
        api_key_required: true,
        enabled,
        connected,
        account: if connected {
            config
                .connected
                .get(key)
                .and_then(|entry| entry.account.clone())
                .or_else(|| Some("API key active".to_string()))
        } else {
            None
        },
        model_count: models.len(),
        models,
        error: config.validation_errors.get(key).cloned().flatten(),
        base_url: None,
        api_format: None,
        models_fetched_at: if connected {
            config.models_fetched_at.get(key).cloned()
        } else {
            None
        },
    })
}

fn provider_enabled(config: &PersistedFrontierConfig, provider: FrontierProviderId) -> bool {
    if provider == FrontierProviderId::Nvidia && !nvidia_provider_available() {
        return false;
    }
    config
        .feature_flags
        .get(provider.as_str())
        .copied()
        .unwrap_or(true)
}

/// Overlay manual model rows onto a discovered catalog.
///
/// Discovery order is kept and manual-only rows are appended; where an id
/// appears in both, the manual metadata wins — it is the row the user edited,
/// and a later refresh must not be able to overwrite it.
fn merge_manual_models(models: &mut Vec<FrontierModel>, manual: Option<&Vec<CustomFrontierModel>>) {
    let Some(manual) = manual.filter(|manual| !manual.is_empty()) else {
        return;
    };
    for row in manual {
        let override_row = custom_frontier_model_for_builtin(&row);
        if let Some(existing) = models.iter_mut().find(|model| model.id == row.id) {
            existing.name = override_row.name.clone();
            existing.context_window = override_row.context_window;
            existing.max_output_tokens = override_row.max_output_tokens;
            existing.supported_reasoning_efforts = override_row.supported_reasoning_efforts.clone();
            existing.default_reasoning_effort = override_row.default_reasoning_effort.clone();
            existing.capabilities = override_row.capabilities;
            existing.reasoning = override_row.reasoning.clone();
            existing.declared_release_at =
                crate::model_releases::declared_release_date(&existing.id);
            existing.stamp_reasoning_capability(ReasoningSource::Props, now_epoch_ms(), None);
        } else {
            let mut row = override_row;
            row.stamp_reasoning_capability(ReasoningSource::Props, now_epoch_ms(), None);
            models.push(row);
        }
    }
}

/// A manual model row as it appears in a built-in provider card. The
/// provider reference is filled in by the caller's card.
fn custom_frontier_model_for_builtin(model: &CustomFrontierModel) -> FrontierModel {
    FrontierModel {
        id: model.id.clone(),
        name: model.name.clone().unwrap_or_else(|| model.id.clone()),
        provider: String::new(),
        context_window: model.context_window,
        max_output_tokens: model.max_output_tokens,
        pricing: None,
        supported_reasoning_efforts: Some(reasoning_levels(model)),
        default_reasoning_effort: model.reasoning.default_level(),
        declared_release_at: crate::model_releases::declared_release_date(&model.id),
        hosted_at: None,
        capabilities: Some(model.capabilities),
        reasoning: Some(model.reasoning.clone()),
        reasoning_capability: None,
    }
}

/// The explicit level set this model advertises. An empty set is deliberate
/// for `mode: none` — "known to have no control" is different from unknown.
fn reasoning_levels(model: &CustomFrontierModel) -> Vec<String> {
    model
        .reasoning
        .offered_levels()
        .unwrap_or_else(Vec::new)
}

fn custom_frontier_model(provider_ref: &str, model: &CustomFrontierModel) -> FrontierModel {
    let mut row = custom_frontier_model_for_builtin(model);
    row.provider = provider_ref.to_string();
    // Local configuration: provenance `props`, whatever the profile declares.
    row.stamp_reasoning_capability(ReasoningSource::Props, now_epoch_ms(), None);
    row
}

fn find_custom_provider<'a>(
    config: &'a PersistedFrontierConfig,
    provider_ref: &str,
) -> Option<&'a CustomFrontierProvider> {
    config
        .custom_providers
        .iter()
        .find(|profile| profile.id == provider_ref)
}
fn custom_provider_card(profile: &CustomFrontierProvider) -> CommandResult<FrontierProviderCard> {
    let target = custom_keyring_target(&profile.id)
        .map_err(CommandError::FrontierProviderFailed)?;
    let mut keyring_error = None;
    let stored_key = match secure_keyring::get(&target) {
        Ok(key) => key.filter(|key| !key.trim().is_empty()),
        Err(error) => {
            keyring_error = Some(format!("read {} keyring state: {error}", profile.name));
            None
        }
    };
    let connected = !profile.api_key_required || stored_key.is_some();
    let models = profile
        .models
        .iter()
        .map(|model| custom_frontier_model(&profile.id, model))
        .collect::<Vec<_>>();
    Ok(FrontierProviderCard {
        id: profile.id.clone(),
        label: profile.name.clone(),
        description: format!(
            "Custom {} provider at {}.",
            profile.api_format.as_str(),
            profile.base_url
        ),
        kind: FrontierProviderKind::ApiKey,
        source: FrontierProviderSource::Custom,
        api_key_required: profile.api_key_required,
        enabled: profile.enabled,
        connected,
        account: connected.then(|| {
            if profile.api_key_required {
                "API key active".to_string()
            } else {
                "No API key required".to_string()
            }
        }),
        model_count: models.len(),
        models,
        error: keyring_error,
        base_url: Some(profile.base_url.clone()),
        api_format: Some(profile.api_format),
        models_fetched_at: None,
    })
}

fn keyring_has_provider_key(provider: FrontierProviderId) -> CommandResult<bool> {
    let Some(target) = provider.production_keyring_target() else {
        return Ok(false);
    };
    secure_keyring::get(&target)
        .map(|key| key.is_some())
        .map_err(|error| {
            CommandError::FrontierProviderFailed(format!(
                "read {} keyring state: {error}",
                provider.as_str()
            ))
        })
}

async fn validate_frontier_provider(
    provider: FrontierProviderId,
    api_key: &str,
) -> CommandResult<Vec<FrontierModel>> {
    let client = Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("CodeDweller/0.1")
        .build()
        .map_err(|error| {
            CommandError::FrontierProviderFailed(format!("build provider client: {error}"))
        })?;
    let response = match provider {
        FrontierProviderId::Openrouter => {
            client
                .get("https://openrouter.ai/api/v1/models")
                .bearer_auth(api_key)
                .header("HTTP-Referer", "https://codedweller.local")
                .header("X-Title", "Code Dweller")
                .send()
                .await
        }
        FrontierProviderId::Openai => {
            client
                .get("https://api.openai.com/v1/models")
                .bearer_auth(api_key)
                .send()
                .await
        }
        FrontierProviderId::Anthropic => {
            client
                .get("https://api.anthropic.com/v1/models")
                .query(&[("limit", "1000")])
                .header("x-api-key", api_key)
                .header("anthropic-version", "2023-06-01")
                .send()
                .await
        }
        FrontierProviderId::Google => {
            client
                .get("https://generativelanguage.googleapis.com/v1beta/models")
                .header("x-goog-api-key", api_key)
                .send()
                .await
        }
        FrontierProviderId::Nvidia => {
            client
                .get(NVIDIA_MODELS_ENDPOINT)
                .bearer_auth(api_key)
                .send()
                .await
        }
        FrontierProviderId::Chatgpt => {
            return Err(CommandError::FrontierProviderFailed(
                "ChatGPT subscription validation is handled by subscription OAuth.".to_string(),
            ));
        }
        FrontierProviderId::Xai => {
            return Err(CommandError::FrontierProviderFailed(
                "xAI/Grok subscription validation is handled by subscription OAuth.".to_string(),
            ));
        }
        FrontierProviderId::ClaudeSubscription => {
            return Err(CommandError::FrontierProviderFailed(
                "Claude subscription validation is handled by subscription OAuth.".to_string(),
            ));
        }
        FrontierProviderId::ClinePass => {
            return Err(CommandError::FrontierProviderFailed(
                "Cline Pass validation is handled by subscription OAuth.".to_string(),
            ));
        }
    }
    .map_err(|error| {
        CommandError::FrontierProviderFailed(format!(
            "send {} validation request: {error}",
            provider.as_str()
        ))
    })?;

    if !response.status().is_success() {
        let error = read_provider_error(response).await;
        return Err(CommandError::FrontierProviderFailed(format!(
            "{} validation failed: {error}",
            provider.label()
        )));
    }
    let body = response.json::<Value>().await.map_err(|error| {
        CommandError::FrontierProviderFailed(format!(
            "parse {} model list: {error}",
            provider.as_str()
        ))
    })?;
    let mut models = normalize_provider_models(provider, &body);
    if provider == FrontierProviderId::Nvidia {
        enrich_nvidia_models(&client, &mut models).await;
    }
    if provider == FrontierProviderId::Openai {
        enrich_openai_reasoning_from_model_pages(&client, &mut models).await;
    }
    Ok(models)
}

/// Fill in NVIDIA metadata that `/v1/models` does not publish.
///
/// The `/v1/models` listing carries no limits, so every row would otherwise
/// sit at the shared fallback. Each id's public card at build.nvidia.com
/// states the real window and, for some models, the exact reasoning-effort
/// vocabulary. Fetches are concurrent, bounded, and best-effort.
async fn enrich_nvidia_models(client: &Client, models: &mut [FrontierModel]) {
    use futures_util::StreamExt;

    // NVIDIA's page slugs do not follow one rule from the API id: the
    // catalog's `z-ai/glm-5.3` lives at `z-ai/glm-5-3`, a nemotron at
    // `llama-3_1-...`, while deepseek keeps its dots. The sitemap is the
    // id-to-slug map; folding separators makes the join insensitive to which
    // character each slug chose.
    let slugs = fetch_nvidia_sitemap_paths(client)
        .await
        .map(|paths| {
            paths
                .into_iter()
                .map(|path| (nvidia_doc_key(&path), path))
                .collect::<BTreeMap<_, _>>()
        })
        .unwrap_or_default();
    let targets: Vec<(usize, String)> = models
        .iter()
        .enumerate()
        .filter_map(|(index, model)| {
            let slug = slugs
                .get(&nvidia_doc_key(&model.id))
                .cloned()
                .unwrap_or_else(|| model.id.clone());
            Some((index, nvidia_model_doc_url(&slug)?))
        })
        .collect();
    if targets.is_empty() {
        return;
    }
    let results = futures_util::stream::iter(targets)
        .map(|(index, url)| {
            let client = client.clone();
            async move { (index, fetch_nvidia_doc_metadata(&client, &url).await) }
        })
        .buffer_unordered(10)
        .collect::<Vec<_>>()
        .await;
    let mut enriched = 0usize;
    for (index, metadata) in results {
        let Some((window, reasoning)) = metadata else {
            continue;
        };
        if let Some(window) = window {
            models[index].context_window = window;
            enriched += 1;
        }
        if let Some((efforts, default)) = reasoning {
            models[index].supported_reasoning_efforts = Some(efforts);
            models[index].default_reasoning_effort = default;
        }
        apply_nvidia_reasoning_metadata(&mut models[index]);
        models[index].stamp_reasoning_capability(
            ReasoningSource::ModelPage,
            now_epoch_ms(),
            None,
        );
    }
    if enriched > 0 {
        eprintln!(
            "[frontier] nvidia catalog: real context windows for {enriched}/{} models from build.nvidia.com",
            models.len()
        );
    } else {
        eprintln!(
            "[frontier] nvidia catalog: no model card stated a context window (0/{}); keeping the shared fallback",
            models.len()
        );
    }
}

/// The public card URL for a slug, or `None` when it cannot form a safe
/// single-slash path (`publisher/model` of plain URL characters).
fn nvidia_model_doc_url(slug: &str) -> Option<String> {
    if slug.matches('/').count() != 1 {
        return None;
    }
    if !slug
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '.' | '_' | '/'))
    {
        return None;
    }
    Some(format!("{NVIDIA_MODEL_DOC_BASE}{slug}.md"))
}

/// The fold that joins a catalog id to its page slug: NVIDIA's slugs disagree
/// with the API ids about dots, dashes and underscores, so both sides are
/// reduced to `[publisher alnum]|[model alnum]` before matching.
fn nvidia_doc_key(reference: &str) -> String {
    reference
        .split('/')
        .map(|part| {
            part.chars()
                .filter(|character| character.is_ascii_alphanumeric())
                .collect::<String>()
                .to_ascii_lowercase()
        })
        .collect::<Vec<_>>()
        .join("|")
}

/// The model-page paths (`publisher/model`) in the sitemap — not `/modelcard`
/// variants, deeper routes, or site chrome.
fn nvidia_sitemap_model_paths(xml: &str) -> Vec<String> {
    let pattern = regex::Regex::new(r"<loc>https://build\.nvidia\.com/([^<]+)</loc>").ok();
    let Some(pattern) = pattern else {
        return Vec::new();
    };
    pattern
        .captures_iter(xml)
        .filter_map(|captures| {
            let path = captures[1].to_string();
            (path.matches('/').count() == 1).then_some(path)
        })
        .collect()
}

async fn fetch_nvidia_sitemap_paths(client: &Client) -> Option<Vec<String>> {
    let response = tokio::time::timeout(
        NVIDIA_DOC_FETCH_TIMEOUT,
        client.get(NVIDIA_SITEMAP_URL).send(),
    )
    .await
    .ok()?
    .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let xml = tokio::time::timeout(NVIDIA_DOC_FETCH_TIMEOUT, response.text())
        .await
        .ok()?
        .ok()?;
    if xml.len() > 2 * 1024 * 1024 {
        return None;
    }
    Some(nvidia_sitemap_model_paths(&xml))
}

async fn fetch_nvidia_doc_metadata(
    client: &Client,
    url: &str,
) -> Option<(Option<u32>, Option<(Vec<String>, Option<String>)>)> {
    let response = tokio::time::timeout(NVIDIA_DOC_FETCH_TIMEOUT, client.get(url).send())
        .await
        .ok()?
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let text = tokio::time::timeout(NVIDIA_DOC_FETCH_TIMEOUT, response.text())
        .await
        .ok()?
        .ok()?;
    // Cards are tens of KB; refuse to parse anything absurd.
    if text.len() > 512 * 1024 {
        return None;
    }
    Some((
        parse_nvidia_doc_context_window(&text),
        parse_nvidia_doc_reasoning_efforts(&text),
    ))
}

/// Parse the context window a model card states, preferring the value inside
/// its `## Specifications` block over prose elsewhere in the page — benchmark
/// notes quote smaller windows ("used a 512K-token context window"). Values
/// written out (`1,048,576`) are taken exactly; `k`/`M` shorthand scales by
/// 1,000 and 1,000,000, rounding down, since an overestimate sends requests
/// the endpoint would reject.
fn parse_nvidia_doc_context_window(markdown: &str) -> Option<u32> {
    let section = markdown.find("## Specifications").map(|start| {
        let rest = &markdown[start..];
        let end = rest["## Specifications".len()..]
            .find("\n## ")
            .map(|at| at + "## Specifications".len())
            .unwrap_or(rest.len());
        &rest[..end]
    });
    match section {
        Some(section) => parse_context_length_value(section),
        None => parse_context_length_value(markdown),
    }
}

fn parse_nvidia_doc_reasoning_efforts(markdown: &str) -> Option<(Vec<String>, Option<String>)> {
    // Read a complete explicit enum, preserving opaque provider values/order.
    // No vocabulary whitelist and no boolean reasoning flag may synthesize one.
    let values = parse_model_page_effort_enumeration(markdown).or_else(|| {
        let enumeration = regex::Regex::new(r"(?i)configurable\s+([A-Za-z0-9_, -]+?)\s+reasoning effort").ok()?;
        let split = regex::Regex::new(r"\s*,\s*(?:(?:or|and)\s+)?|\s+(?:or|and)\s+").ok()?;
        let value = regex::Regex::new(r"^[A-Za-z0-9_-]+$").ok()?;
        let capture = enumeration.captures(markdown)?;
        let values: Vec<String> = split.split(&capture[1]).map(str::trim).map(str::to_string).collect();
        (!values.is_empty() && values.iter().all(|v| value.is_match(v))).then_some(values)
    })?;
    let default = regex::Regex::new(r#"(?i)(?:defaults to|defaulting to|default is)\s*[`"']?([A-Za-z0-9_-]+)"#).ok()?
        .captures(markdown).map(|c| c[1].to_string()).filter(|v| values.contains(v));
    Some((values, default))
}

fn parse_context_length_value(text: &str) -> Option<u32> {
    let pattern = regex::Regex::new(
        r"(?i)context\s*length[^0-9]{0,120}?([0-9][0-9,]*(?:\.[0-9]+)?)\s*([kKmM])?(?:[^0-9a-zA-Z]|$)",
    )
    .ok()?;
    let matched = pattern.captures(text)?;
    let number: String = matched[1].chars().filter(|character| *character != ',').collect();
    let number: f64 = number.parse().ok()?;
    let scale = match matched.get(2).map(|suffix| suffix.as_str()) {
        Some("k") | Some("K") => 1_000.0,
        Some("m") | Some("M") => 1_000_000.0,
        _ => 1.0,
    };
    let value = number * scale;
    if !value.is_finite() {
        return None;
    }
    let window = value.floor();
    if !(1_024.0..=100_000_000.0).contains(&window) {
        return None;
    }
    Some(window as u32)
}

async fn read_provider_error(response: reqwest::Response) -> String {
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if text.trim().is_empty() {
        return format!("HTTP {status}");
    }
    if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
        if let Some(message) = parsed
            .get("error")
            .and_then(|error| error.get("message"))
            .and_then(Value::as_str)
            .or_else(|| parsed.get("message").and_then(Value::as_str))
            .or_else(|| parsed.get("detail").and_then(Value::as_str))
        {
            return format!("HTTP {status}: {message}");
        }
    }
    format!(
        "HTTP {status}: {}",
        text.chars().take(240).collect::<String>()
    )
}

fn normalize_provider_models(provider: FrontierProviderId, body: &Value) -> Vec<FrontierModel> {
    match provider {
        FrontierProviderId::Openrouter => body
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(normalize_openrouter_model)
            .collect(),
        FrontierProviderId::Openai => body
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(normalize_openai_model)
            .collect(),
        FrontierProviderId::Anthropic => body
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(normalize_anthropic_model)
            .collect(),
        FrontierProviderId::Google => body
            .get("models")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(normalize_google_model)
            .collect(),
        // NVIDIA serves an OpenAI-shaped `/v1/models`; rows carry an id and
        // little else, so limits come from the declared tables where they
        // exist and from the shared fallback where they do not.
        FrontierProviderId::Nvidia => body
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(normalize_nvidia_model)
            .collect(),
        FrontierProviderId::Chatgpt
        | FrontierProviderId::ClinePass
        | FrontierProviderId::Xai
        | FrontierProviderId::ClaudeSubscription => Vec::new(),
    }
}

fn normalize_openrouter_model(raw: &Value) -> Option<FrontierModel> {
    let id = raw.get("id").and_then(Value::as_str)?.to_string();
    let pricing = raw.get("pricing").unwrap_or(&Value::Null);
    let prompt = pricing
        .get("prompt")
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<f64>().ok());
    let completion = pricing
        .get("completion")
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<f64>().ok());
    // OpenRouter names this `input_cache_read`, not `prompt_cache_read`. The
    // wrong key matched nothing on any of the 430 catalog rows, so every model
    // cached a null cache-read rate — including the 261 that publish one — and
    // every cache hit was booked as an unpriced billing item instead of a
    // discount. The catalog is the only source for this rate: the usage ledger
    // reads it back through `lookup_model_pricing_full`.
    let prompt_cache_read = pricing
        .get("input_cache_read")
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<f64>().ok());
    let pricing = prompt
        .zip(completion)
        .map(|(prompt, completion)| FrontierPrice {
            input_per_million: prompt * 1_000_000.0,
            cached_input_per_million: prompt_cache_read.map(|value| value * 1_000_000.0),
            output_per_million: completion * 1_000_000.0,
            pricing_source: "https://openrouter.ai/api/v1/models".to_string(),
            pricing_fetched_at: now(),
            pricing_verified: true,
            pricing_provider: "openrouter-api".to_string(),
        });
    let reasoning_meta = raw.get("reasoning");
    let stated_mandatory = reasoning_meta
        .and_then(|metadata| metadata.get("mandatory"))
        .and_then(Value::as_bool);
    let is_mandatory = stated_mandatory == Some(true);
    let default_reasoning_effort = reasoning_meta
        .and_then(|metadata| metadata.get("default_effort"))
        .and_then(Value::as_str).map(str::to_string);
    // Three states survive parsing exactly (contract §3 / primary evidence):
    // an array is the model's exact allowed set, an explicit `null` means the
    // gateway accepts every documented value, and an omitted field means the
    // model exposes no effort selection at all. An array that yields no
    // strings is malformed — `unknown`, never a fabricated empty set.
    let mut supported_reasoning_efforts: Option<Vec<String>> = None;
    let mut reasoning: Option<FrontierModelReasoning> = None;
    match reasoning_meta.and_then(|metadata| metadata.get("supported_efforts")) {
        Some(Value::Null) => {
            let mut gateway = openrouter_gateway_efforts();
            if is_mandatory {
                gateway.retain(|value| value != "none");
            }
            supported_reasoning_efforts = Some(gateway);
            reasoning = Some(FrontierModelReasoning::GatewayVocab);
        }
        Some(Value::Array(values)) => {
            let efforts: Vec<String> = values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect();
            if values.iter().any(|value| value.as_str().is_none_or(|v| v.is_empty())) {
                // All-non-string payload: malformed, so the state is unknown.
            } else {
                let mut efforts = efforts;
                if is_mandatory { efforts.retain(|value| value != "none"); }
                supported_reasoning_efforts = Some(efforts.clone());
                reasoning = Some(if efforts.is_empty() {
                    FrontierModelReasoning::None
                } else {
                    FrontierModelReasoning::Levels {
                        values: efforts,
                        default: default_reasoning_effort
                            .clone()
                            .filter(|default| supported_reasoning_efforts
                                .as_ref()
                                .is_some_and(|values| values.contains(default))),
                    }
                });
            }
        }
        Some(_) => {
            // Malformed non-array, non-null payload: unknown, not invented.
        }
        None if reasoning_meta.is_some_and(|metadata| !metadata.is_object()) => {
            // A malformed reasoning object is not a declaration of no control.
        }
        None if reasoning_meta.is_none() => {
            // An older feed with no reasoning object is incomplete discovery.
        }
        None => {
            // An omitted effort list says there is no *effort scale*. It does
            // not say reasoning cannot be switched on/off. OpenRouter states
            // mandatory=false for models whose reasoning can be disabled,
            // including MiMo V2.6 Flash. Represent that separate provider
            // control as a toggle, not a fabricated low/high effort list.
            if stated_mandatory.is_some() {
                let off_value = (!is_mandatory).then(|| "off".to_string());
                reasoning = Some(FrontierModelReasoning::Toggle {
                    on_value: "on".to_string(),
                    off_value,
                });
                supported_reasoning_efforts = reasoning.as_ref().and_then(
                    FrontierModelReasoning::offered_levels
                );
            } else {
                // No provider evidence of even a toggle.
                supported_reasoning_efforts = Some(Vec::new());
                reasoning = Some(FrontierModelReasoning::None);
            }
        }
    }
    let mut model = FrontierModel {
        id: id.clone(),
        name: raw
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(&id)
            .to_string(),
        provider: FrontierProviderId::Openrouter.as_str().to_string(),
        context_window: raw
            .get("context_length")
            .and_then(Value::as_u64)
            .unwrap_or(128_000) as u32,
        max_output_tokens: raw
            .get("top_provider")
            .and_then(|provider| provider.get("max_completion_tokens"))
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok()),
        pricing,
        supported_reasoning_efforts,
        default_reasoning_effort,
        declared_release_at: crate::model_releases::declared_release_date(&id),
        // OpenRouter timestamps its own listings; this is what orders its list.
        hosted_at: raw
            .get("created")
            .and_then(Value::as_i64)
            .map(|seconds| if seconds > 100_000_000_000 { seconds / 1000 } else { seconds }),
        // An explicit, valid input modality array is direct evidence of image
        // support or its absence. Missing/malformed data stays unknown (None).
        capabilities: openrouter_input_capabilities(raw),
        reasoning,
        reasoning_capability: None,
    };
    model.stamp_reasoning_capability(ReasoningSource::Catalog, now_epoch_ms(), stated_mandatory);
    Some(model)
}

fn openrouter_input_capabilities(raw: &Value) -> Option<FrontierModelCapabilities> {
    let modalities = raw.get("architecture")?.get("input_modalities")?.as_array()?;
    if modalities.is_empty() || modalities.iter().any(|value| {
        value.as_str().is_none_or(|modality| modality.trim().is_empty())
    }) {
        return None;
    }
    Some(FrontierModelCapabilities {
        vision: modalities.iter().any(|value| {
            value.as_str().is_some_and(|modality| modality.eq_ignore_ascii_case("image"))
        }),
        tools: true,
    })
}

/// OpenAI is the one provider whose model list carries no context field —
/// `/v1/models` returns id/object/created/owned_by and nothing about limits —
/// so unlike OpenRouter, Anthropic and Google there is nothing here to read.
/// The window comes from the declared table instead of the flat 128,000 that
/// used to be applied to every model regardless of id.
fn normalize_openai_model(raw: &Value) -> Option<FrontierModel> {
    let id = raw.get("id").and_then(Value::as_str)?.to_string();
    let context_window = crate::model_windows::effective_window(
        crate::model_windows::AccessPath::ApiKey,
        "openai",
        &id,
        crate::model_windows::OPENAI_API_FALLBACK,
    );
    let declared_release_at = crate::model_releases::declared_release_date(&id).or_else(|| {
        raw.get("created")
            .and_then(Value::as_i64)
            .filter(|created| *created > 0)
    });
    let mut model = FrontierModel {
        name: format_model_name(&id),
        max_output_tokens: crate::model_windows::declared_max_output_tokens("openai", &id),
        id,
        provider: FrontierProviderId::Openai.as_str().to_string(),
        context_window,
        pricing: None,
        supported_reasoning_efforts: None,
        default_reasoning_effort: None,
        declared_release_at,
        // Only OpenRouter reports when it began listing a model.
        hosted_at: None,
        capabilities: None,
        reasoning: None,
        reasoning_capability: None,
    };
    // Catalog-first, exact-model documentation fallback; never family inference.
    if let Some(values) = raw.get("supported_reasoning_efforts").and_then(Value::as_array).and_then(|v| exact_effort_array(v)) {
        model.supported_reasoning_efforts = Some(values);
        model.stamp_reasoning_capability(ReasoningSource::Catalog, now_epoch_ms(), None);
    } else if let Some(reasoning) = documented_reasoning("openai", &model.id) {
        model.supported_reasoning_efforts = reasoning.offered_levels();
        model.default_reasoning_effort = reasoning.default_level();
        model.reasoning = Some(reasoning);
        model.stamp_reasoning_capability(ReasoningSource::Doc, documented_reasoning_verified_at(), None);
    } else {
        model.stamp_reasoning_capability(ReasoningSource::Unverified, now_epoch_ms(), None);
    }
    Some(model)
}

/// NVIDIA Build rows are OpenAI-shaped: id, object, owned_by. Limits fall
/// back to the shared undeclared-model window rather than being invented per
/// model; the card-enrichment pass that follows discovery fills model-card
/// context/reasoning metadata, and the user's manual row overrides both.
fn normalize_nvidia_model(raw: &Value) -> Option<FrontierModel> {
    let id = raw.get("id").and_then(Value::as_str)?.to_string();
    let context_window = crate::model_windows::effective_window(
        crate::model_windows::AccessPath::ApiKey,
        "nvidia",
        &id,
        NVIDIA_CONTEXT_FALLBACK,
    );
    let declared_release_at = crate::model_releases::declared_release_date(&id);
    let mut model = FrontierModel {
        name: raw
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format_model_name(&id)),
        context_window,
        max_output_tokens: crate::model_windows::declared_max_output_tokens("nvidia", &id),
        id,
        provider: FrontierProviderId::Nvidia.as_str().to_string(),
        pricing: None,
        supported_reasoning_efforts: None,
        default_reasoning_effort: None,
        declared_release_at,
        hosted_at: None,
        // Discovery reports no capabilities; capability metadata comes from
        // the user's manual row when one exists.
        capabilities: None,
        reasoning: None,
        reasoning_capability: None,
    };
    apply_nvidia_reasoning_metadata(&mut model);
    model.stamp_reasoning_capability(ReasoningSource::Catalog, now_epoch_ms(), None);
    Some(model)
}

fn normalize_anthropic_model(raw: &Value) -> Option<FrontierModel> {
    let id = raw.get("id").and_then(Value::as_str)?.to_string();
    let declared_release_at = crate::model_releases::declared_release_date(&id).or_else(|| {
        raw.get("created_at")
            .and_then(Value::as_str)
            .and_then(|created| chrono::DateTime::parse_from_rfc3339(created).ok())
            .map(|created| created.timestamp())
            .filter(|created| *created > 0)
    });
    let mut model = FrontierModel {
        name: raw
            .get("display_name")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format_model_name(&id)),
        id,
        provider: FrontierProviderId::Anthropic.as_str().to_string(),
        context_window: raw
            .get("max_input_tokens")
            .or_else(|| raw.get("context_window"))
            .and_then(Value::as_u64)
            .unwrap_or(200_000) as u32,
        max_output_tokens: raw
            .get("max_tokens")
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok()),
        pricing: None,
        supported_reasoning_efforts: None,
        default_reasoning_effort: None,
        declared_release_at,
        // Only OpenRouter reports when it began listing a model.
        hosted_at: None,
        capabilities: None,
        reasoning: None,
        reasoning_capability: None,
    };
    // `capabilities.effort` and `capabilities.thinking.types` are separate
    // facts: only the effort object may become the effort set, and thinking
    // modes never become levels. With no catalog effort, the exact documented
    // rows apply; with neither, the state stays `unknown`.
    if let Some(efforts) = anthropic_catalog_efforts(raw) {
        model.supported_reasoning_efforts = Some(efforts);
        model.stamp_reasoning_capability(ReasoningSource::Catalog, now_epoch_ms(), None);
    } else if let Some(reasoning) =
        documented_reasoning(FrontierProviderId::Anthropic.as_str(), &model.id)
    {
        if let FrontierModelReasoning::Levels { values, .. } = &reasoning {
            model.supported_reasoning_efforts = Some(values.clone());
        }
        model.default_reasoning_effort = reasoning.default_level();
        model.reasoning = Some(reasoning);
        model.stamp_reasoning_capability(ReasoningSource::Doc, documented_reasoning_verified_at(), None);
    } else {
        model.stamp_reasoning_capability(ReasoningSource::Unverified, now_epoch_ms(), None);
    }
    if raw.pointer("/capabilities/thinking/types/adaptive/supported").and_then(Value::as_bool) == Some(true) {
        if let Some(capability) = &mut model.reasoning_capability {
            capability.wire = ReasoningWire::AnthropicEffort { thinking_mode: AnthropicThinkingMode::Adaptive };
        }
    }
    Some(model)
}

fn normalize_google_model(raw: &Value) -> Option<FrontierModel> {
    let raw_name = raw.get("name").and_then(Value::as_str)?;
    let id = raw_name
        .strip_prefix("models/")
        .unwrap_or(raw_name)
        .to_string();
    let supports_generation = raw
        .get("supportedGenerationMethods")
        .and_then(Value::as_array)
        .map(|methods| {
            methods
                .iter()
                .any(|method| method.as_str() == Some("generateContent"))
        })
        .unwrap_or(false);
    if id.is_empty() || !supports_generation {
        return None;
    }
    let declared_release_at = crate::model_releases::declared_release_date(&id);
    let mut model = FrontierModel {
        name: raw
            .get("displayName")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format_model_name(&id)),
        id,
        provider: FrontierProviderId::Google.as_str().to_string(),
        context_window: raw
            .get("inputTokenLimit")
            .and_then(Value::as_u64)
            .unwrap_or(1_000_000) as u32,
        max_output_tokens: raw
            .get("outputTokenLimit")
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok()),
        pricing: None,
        supported_reasoning_efforts: None,
        default_reasoning_effort: None,
        declared_release_at,
        // Only OpenRouter timestamps its listings; nothing else needs it.
        hosted_at: None,
        capabilities: None,
        reasoning: None,
        reasoning_capability: None,
    };
    // Documented per-model thinking capability: 3.x rows are exact
    // `thinkingLevel` sets, 2.5 rows are a numeric `thinkingBudget` — the two
    // are never crossed, and models outside both stay `unknown`.
    if let Some(reasoning) = documented_reasoning(FrontierProviderId::Google.as_str(), &model.id)
    {
        if let FrontierModelReasoning::Levels { values, .. } = &reasoning {
            model.supported_reasoning_efforts = Some(values.clone());
        }
        model.default_reasoning_effort = reasoning.default_level();
        model.reasoning = Some(reasoning);
        model.stamp_reasoning_capability(ReasoningSource::Doc, documented_reasoning_verified_at(), None);
    } else {
        model.stamp_reasoning_capability(ReasoningSource::Unverified, now_epoch_ms(), None);
    }
    Some(model)
}

fn format_model_name(model_id: &str) -> String {
    model_id
        .split('-')
        .map(|part| match part {
            "gpt" => "GPT".to_string(),
            "oss" => "OSS".to_string(),
            "api" => "API".to_string(),
            "vl" => "VL".to_string(),
            part if part
                .chars()
                .next()
                .map(|ch| ch.is_ascii_digit())
                .unwrap_or(false) =>
            {
                part.to_ascii_uppercase()
            }
            part => {
                let mut chars = part.chars();
                match chars.next() {
                    Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                    None => String::new(),
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn load_oauth_config(paths: &CodeDwellerPaths) -> CommandResult<OAuthConfigLoad> {
    ensure_oauth_config_cache(paths)?;
    let cached = paths.config.join(OAUTH_CONFIG_FILE);
    if let Ok(raw) = fs::read_to_string(&cached) {
        if let Ok(config) = parse_oauth_config(&raw, "data-root") {
            return Ok(config);
        }
    }
    parse_oauth_config(BUNDLED_OAUTH_PROVIDERS, "bundled")
}

/// First-run bootstrap seeder for config/oauth-providers.json. Seeds the
/// repo-bundled config (which carries the ChatGPT subscription provider) only
/// when the file is missing â€” never overwrites an existing file, even if it is
/// invalid (data-loss rule). Returns whether a new file was written.
pub(crate) fn ensure_oauth_providers_file(paths: &CodeDwellerPaths) -> CommandResult<bool> {
    let path = paths.config.join(OAUTH_CONFIG_FILE);
    if path.exists() {
        return Ok(false);
    }
    // Validate the bundled config before writing it.
    parse_oauth_config(BUNDLED_OAUTH_PROVIDERS, "bundled")?;
    fs::create_dir_all(&paths.config).map_err(|error| {
        CommandError::FrontierProviderFailed(format!("create oauth config dir: {error}"))
    })?;
    fs::write(&path, BUNDLED_OAUTH_PROVIDERS).map_err(|error| {
        CommandError::FrontierProviderFailed(format!("seed oauth-providers.json: {error}"))
    })?;
    Ok(true)
}

fn ensure_oauth_config_cache(paths: &CodeDwellerPaths) -> CommandResult<()> {
    fs::create_dir_all(&paths.config).map_err(|error| {
        CommandError::FrontierProviderFailed(format!("create oauth config cache dir: {error}"))
    })?;
    let cache_path = paths.config.join(OAUTH_CONFIG_FILE);
    if let Ok(raw) = fs::read_to_string(&cache_path) {
        if parse_oauth_config(&raw, "data-root").is_ok() {
            // CATALOG-VERSION-001: shared with the subscription loader — both
            // reconcile the same data-root file against the bundled catalog.
            if let Some(merged) = crate::subscription::merge_bundled_oauth_providers(&raw)
                .map_err(CommandError::FrontierProviderFailed)?
            {
                fs::write(&cache_path, merged).map_err(|error| {
                    CommandError::FrontierProviderFailed(format!(
                        "update oauth config cache providers: {error}"
                    ))
                })?;
            }
            return Ok(());
        }
    }
    parse_oauth_config(BUNDLED_OAUTH_PROVIDERS, "bundled")?;
    fs::write(&cache_path, BUNDLED_OAUTH_PROVIDERS).map_err(|error| {
        CommandError::FrontierProviderFailed(format!("write oauth config cache: {error}"))
    })
}

fn parse_oauth_config(raw: &str, source: &str) -> CommandResult<OAuthConfigLoad> {
    let parsed = serde_json::from_str::<OAuthProvidersFile>(raw).map_err(|error| {
        CommandError::FrontierProviderFailed(format!("parse oauth-providers.json: {error}"))
    })?;
    let chatgpt = parsed.providers.chatgpt.ok_or_else(|| {
        CommandError::FrontierProviderFailed(
            "oauth-providers.json missing chatgpt provider".to_string(),
        )
    })?;
    if chatgpt.available_models.is_empty() {
        return Err(CommandError::FrontierProviderFailed(
            "oauth-providers.json chatgpt provider has no available models".to_string(),
        ));
    }
    Ok(OAuthConfigLoad {
        chatgpt,
        cline_pass: parsed.providers.cline_pass,
        xai: parsed.providers.xai,
        claude_subscription: parsed.providers.claude_subscription,
        source: source.to_string(),
    })
}

fn read_frontier_config(paths: &CodeDwellerPaths) -> PersistedFrontierConfig {
    let mut config = fs::read_to_string(paths.config.join(FRONTIER_CONFIG_FILE))
        .ok()
        .and_then(|raw| serde_json::from_str::<PersistedFrontierConfig>(&raw).ok())
        .unwrap_or_default();
    // A cache written before a field existed deserializes that field as absent
    // and looks perfectly valid, so nothing ever refetches it. Fields derived
    // from the model id can be recomputed on read; ones that only the provider
    // can answer -- OpenRouter's `created`, which is what its list sorts by --
    // cannot, and the rows stay silently unsorted until something forces a
    // fetch. Dropping a cache older than the current shape is that force.
    if config.cache_version < 6 {
        config.model_cache.clear();
        config.models_fetched_at.clear();
        config.cache_version = FRONTIER_CACHE_VERSION;
    } else if config.cache_version < FRONTIER_CACHE_VERSION {
        // Refetch only the affected provider. Existing v6 cached rows did not
        // retain whether the upstream supported_efforts key was absent or an
        // explicit empty array, so they cannot be safely reconstructed.
        config.model_cache.remove("openrouter");
        config.models_fetched_at.remove("openrouter");
        config.cache_version = FRONTIER_CACHE_VERSION;
    }
    if let Some(models) = config.model_cache.get_mut("nvidia") {
        for model in models {
            apply_nvidia_reasoning_metadata(model);
            if model.reasoning_capability.is_none() {
                model.stamp_reasoning_capability(ReasoningSource::Cache, now_epoch_ms(), None);
            }
        }
    }
    config
}

/// (input_per_million, output_per_million) USD pricing for a cached frontier
/// model, if the provider's model cache recorded verified pricing. Used by the
/// inference layer to accumulate `frontier_cost_usd`.
pub(crate) fn lookup_model_pricing(
    paths: &CodeDwellerPaths,
    provider_id: &str,
    model_id: &str,
) -> Option<(f64, f64)> {
    let config = read_frontier_config(paths);
    let models = config.model_cache.get(provider_id)?;
    let model = models.iter().find(|m| m.id == model_id)?;
    let pricing = model.pricing.as_ref()?;
    Some((pricing.input_per_million, pricing.output_per_million))
}

/// Exact model-level image capability from local provider metadata. `None`
/// means the catalog provided no trustworthy modality declaration; a caller
/// must not convert unknown into a provider-wide claim of image support.
pub(crate) fn lookup_model_vision(
    paths: &CodeDwellerPaths,
    provider_id: &str,
    model_id: &str,
) -> Option<bool> {
    if let Some(resolution) = resolve_frontier_route(paths, provider_id, model_id) {
        return Some(resolution.spec.vision);
    }
    let config = read_frontier_config(paths);
    config.model_cache.get(provider_id)?.iter()
        .find(|model| model.id == model_id)?
        .capabilities.map(|capabilities| capabilities.vision)
}

/// The reasoning-effort levels a cached frontier model explicitly declares.
/// Used by inference to validate exact selections without ever substituting a
/// different value. Missing information is not evidence of missing capability.
pub(crate) fn lookup_model_reasoning_efforts(
    paths: &CodeDwellerPaths,
    provider_id: &str,
    model_id: &str,
) -> Option<Vec<String>> {
    // Explicit profile/manual metadata wins over the discovered catalog.
    if let Some(resolution) = resolve_frontier_route(paths, provider_id, model_id) {
        if resolution.supported_reasoning_efforts.is_some() {
            return resolution.supported_reasoning_efforts;
        }
    }
    let config = read_frontier_config(paths);
    let models = config.model_cache.get(provider_id)?;
    let model = models.iter().find(|m| m.id == model_id)?;
    model.supported_reasoning_efforts.clone()
}

pub(crate) fn lookup_model_max_output_tokens(
    paths: &CodeDwellerPaths,
    provider_id: &str,
    model_id: &str,
) -> Option<u32> {
    if let Some(resolution) = resolve_frontier_route(paths, provider_id, model_id) {
        if resolution.max_output_tokens.is_some() {
            return resolution.max_output_tokens;
        }
    }
    let config = read_frontier_config(paths);
    let models = config.model_cache.get(provider_id)?;
    models
        .iter()
        .find(|model| model.id == model_id)
        .and_then(|model| model.max_output_tokens)
}

/// Frontier Cache and Token Accounting Spec v0.2, gap §5.5 — the full
/// per-million rate set including cached-input, which the config already
/// stores but the legacy two-number `lookup_model_pricing` above discards.
pub(crate) fn lookup_model_pricing_full(
    paths: &CodeDwellerPaths,
    provider_id: &str,
    model_id: &str,
) -> Option<crate::frontier_usage::ProviderRateCard> {
    let config = read_frontier_config(paths);
    let models = config.model_cache.get(provider_id)?;
    let model = models.iter().find(|m| m.id == model_id)?;
    let pricing = model.pricing.as_ref()?;
    Some(crate::frontier_usage::ProviderRateCard {
        input_per_million: pricing.input_per_million,
        cached_input_per_million: pricing.cached_input_per_million,
        output_per_million: pricing.output_per_million,
        source: pricing.pricing_source.clone(),
        verified: pricing.pricing_verified,
    })
}

fn write_frontier_config(
    paths: &CodeDwellerPaths,
    config: &PersistedFrontierConfig,
) -> CommandResult<()> {
    write_json(
        &paths.config.join(FRONTIER_CONFIG_FILE),
        config,
        CommandError::FrontierProviderFailed,
    )
}

fn write_json<T, F>(path: &Path, value: &T, error_builder: F) -> CommandResult<()>
where
    T: Serialize + ?Sized,
    F: Fn(String) -> CommandError,
{
    fs::create_dir_all(path.parent().unwrap_or_else(|| Path::new(".")))
        .map_err(|error| error_builder(format!("create {}: {error}", path.display())))?;
    let body = serde_json::to_vec_pretty(value)
        .map_err(|error| error_builder(format!("serialize {}: {error}", path.display())))?;
    fs::write(path, body)
        .map_err(|error| error_builder(format!("write {}: {error}", path.display())))
}

fn now() -> String {
    Local::now().to_rfc3339()
}

#[cfg(test)]
mod capability_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn openrouter_model_input_modalities_are_not_provider_wide() {
        let vision = normalize_openrouter_model(&json!({
            "id":"vendor/vision","architecture":{"input_modalities":["text","image"]}
        })).unwrap();
        let text_only = normalize_openrouter_model(&json!({
            "id":"baidu/ernie-5.5-flash","architecture":{"input_modalities":["text"]}
        })).unwrap();
        let unknown = normalize_openrouter_model(&json!({ "id":"vendor/unknown" })).unwrap();
        let malformed = normalize_openrouter_model(&json!({
            "id":"vendor/malformed","architecture":{"input_modalities":["text",42]}
        })).unwrap();
        assert_eq!(vision.capabilities.map(|value| value.vision), Some(true));
        assert_eq!(text_only.capabilities.map(|value| value.vision), Some(false));
        assert_eq!(unknown.capabilities.map(|value| value.vision), None);
        assert_eq!(malformed.capabilities.map(|value| value.vision), None);
    }

    #[test]
    fn model_vision_lookup_reads_exact_cached_row_and_invalidates_v7() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(temp.path().to_path_buf());
        paths.ensure_directories().unwrap();
        let mut config = PersistedFrontierConfig::default();
        config.cache_version = FRONTIER_CACHE_VERSION;
        config.model_cache.insert("openrouter".into(), vec![
            normalize_openrouter_model(&json!({"id":"image","architecture":{"input_modalities":["text","image"]}})).unwrap(),
            normalize_openrouter_model(&json!({"id":"text","architecture":{"input_modalities":["text"]}})).unwrap(),
            normalize_openrouter_model(&json!({"id":"unknown"})).unwrap(),
        ]);
        write_frontier_config(&paths, &config).unwrap();
        assert_eq!(lookup_model_vision(&paths, "openrouter", "image"), Some(true));
        assert_eq!(lookup_model_vision(&paths, "openrouter", "text"), Some(false));
        assert_eq!(lookup_model_vision(&paths, "openrouter", "unknown"), None);
        assert_eq!(lookup_model_vision(&paths, "openrouter", "missing"), None);
        config.cache_version = 7;
        write_frontier_config(&paths, &config).unwrap();
        assert_eq!(lookup_model_vision(&paths, "openrouter", "image"), None);
        assert!(!read_frontier_config(&paths).model_cache.contains_key("openrouter"));
    }

    #[test]
    fn release_dates_come_from_the_lab_not_from_the_catalog_row() {
        // The catalog's own `created` is when OpenRouter began listing the
        // model, which is not when the lab shipped it. It is ignored.
        let model = normalize_openrouter_model(&json!({
            "id": "anthropic/claude-opus-5",
            "name": "Anthropic: Claude Opus 5",
            "created": 1_735_689_600i64,
            "context_length": 128_000,
        }))
        .expect("OpenRouter row should normalize");
        assert_eq!(
            model.declared_release_at,
            crate::model_releases::declared_release_date("claude-opus-5"),
        );

        // A model the table does not know stays undated rather than borrowing
        // the listing date.
        let unknown = normalize_openrouter_model(&json!({
            "id": "vendor/unknown-model",
            "name": "Vendor: Unknown",
            "created": 1_735_689_600i64,
        }))
        .expect("OpenRouter row should normalize");
        assert_eq!(unknown.declared_release_at, None);
    }

    #[test]
    fn anthropic_catalog_keeps_input_and_output_capabilities_distinct() {
        let model = normalize_anthropic_model(&json!({
            "id": "claude-test",
            "display_name": "Claude Test",
            "max_input_tokens": 1_000_000,
            "max_tokens": 128_000,
        }))
        .expect("Anthropic catalog row should normalize");

        assert_eq!(model.context_window, 1_000_000);
        assert_eq!(model.max_output_tokens, Some(128_000));
    }

    #[test]
    fn google_catalog_keeps_input_and_output_capabilities_distinct() {
        let model = normalize_google_model(&json!({
            "name": "models/gemini-test",
            "displayName": "Gemini Test",
            "supportedGenerationMethods": ["generateContent"],
            "inputTokenLimit": 1_048_576,
            "outputTokenLimit": 65_536,
        }))
        .expect("Google catalog row should normalize");

        assert_eq!(model.context_window, 1_048_576);
        assert_eq!(model.max_output_tokens, Some(65_536));
    }

    #[test]
    fn openrouter_catalog_normalizes_top_provider_completion_ceiling() {
        let model = normalize_openrouter_model(&json!({
            "id": "vendor/model-test",
            "name": "Model Test",
            "context_length": 262_144,
            "top_provider": { "max_completion_tokens": 32_768 },
            "pricing": { "prompt": "0.000001", "completion": "0.000002" }
        }))
        .expect("OpenRouter catalog row should normalize");

        assert_eq!(model.context_window, 262_144);
        assert_eq!(model.max_output_tokens, Some(32_768));
    }

    #[test]
    fn openai_api_catalog_does_not_invent_an_output_ceiling() {
        let model = normalize_openai_model(&json!({ "id": "gpt-5.6-sol" }))
            .expect("OpenAI catalog row should normalize");

        assert_eq!(model.context_window, 1_050_000);
        assert_eq!(model.max_output_tokens, Some(128_000));
    }

    #[test]
    fn nvidia_rows_normalize_into_the_shared_model_shape() {
        let model = normalize_nvidia_model(&json!({
            "id": "meta/llama-3.3-70b-instruct",
            "object": "model",
            "owned_by": "meta"
        }))
        .expect("NVIDIA catalog row should normalize");

        assert_eq!(model.provider, "nvidia");
        assert_eq!(model.context_window, NVIDIA_CONTEXT_FALLBACK);
        assert_eq!(model.capabilities, None);
    }

    #[test]
    fn nvidia_card_context_window_prefers_the_specifications_block() {
        // Modeled on the deepseek-v4.1-flash card: the specs block states the
        // real window, evaluation notes elsewhere quote smaller ones.
        let card = "Some intro prose.\n\n## Specifications\n\n\
            - **Context Length:** 1,048,576 tokens\n\
            - **Parameters:** 552B\n\n\
            ## Evaluation\n\n\
            - Benchmarks used a 512K-token context window.\n";
        assert_eq!(parse_nvidia_doc_context_window(card), Some(1_048_576));
    }

    #[test]
    fn nvidia_card_context_window_parses_shorthand_and_plain_lines() {
        // yi-large-style card: no Specifications heading, lowercase shorthand.
        assert_eq!(
            parse_nvidia_doc_context_window("overview text\n-   Context length: 32k\nmore"),
            Some(32_000)
        );
        assert_eq!(
            parse_nvidia_doc_context_window("Context Length: 1M tokens"),
            Some(1_000_000)
        );
        // Fractional shorthand scales ("1.5M" = 1,500,000).
        assert_eq!(
            parse_nvidia_doc_context_window("context length: 1.5M"),
            Some(1_500_000)
        );
    }

    #[test]
    fn nvidia_card_context_window_absent_or_unparseable_is_none() {
        assert_eq!(parse_nvidia_doc_context_window("no numbers here at all"), None);
        assert_eq!(
            parse_nvidia_doc_context_window("## Specifications\n\n- **Parameters:** 552B\n"),
            None
        );
        // A stated window below 1,024 tokens is not a context window.
        assert_eq!(parse_nvidia_doc_context_window("context length: 512"), None);
    }

    #[test]
    fn nvidia_card_reasoning_efforts_parse_explicit_controls_without_guessing() {
        let glm = "Thinking budget is controlled by `reasoning_effort`, which accepts `low`, `high`, or `max` and defaults to `max`.";
        assert_eq!(
            parse_nvidia_doc_reasoning_efforts(glm),
            Some((
                vec!["low".to_string(), "high".to_string(), "max".to_string()],
                Some("max".to_string()),
            ))
        );

        let kimi = "Supports reasoning content, structured output, function and tool calls, and configurable low, high, or max reasoning effort. Thinking is always enabled.";
        assert_eq!(
            parse_nvidia_doc_reasoning_efforts(kimi),
            Some((
                vec!["low".to_string(), "high".to_string(), "max".to_string()],
                None,
            ))
        );

        assert_eq!(
            parse_nvidia_doc_reasoning_efforts("## Capabilities\n\n- **Reasoning:** Supported"),
            None
        );
    }

    #[test]
    fn nvidia_card_urls_come_from_single_slash_plain_ids() {
        assert_eq!(
            nvidia_model_doc_url("deepseek-ai/deepseek-v4.1-flash"),
            Some("https://build.nvidia.com/deepseek-ai/deepseek-v4.1-flash.md".to_string())
        );
        assert_eq!(nvidia_model_doc_url("openai/gpt/4"), None);
        assert_eq!(nvidia_model_doc_url("publisher/model extra"), None);
        assert_eq!(nvidia_model_doc_url("nopublisher"), None);
    }

    #[test]
    fn nvidia_doc_keys_fold_separators_so_page_slugs_join_api_ids() {
        assert_eq!(nvidia_doc_key("z-ai/glm-5.3"), nvidia_doc_key("z-ai/glm-5-3"));
        assert_eq!(
            nvidia_doc_key("nvidia/llama-3.1-nemotron-ultra-253b-v1"),
            nvidia_doc_key("nvidia/llama-3_1-nemotron-ultra-253b-v1")
        );
        assert_ne!(
            nvidia_doc_key("z-ai/glm-5.3"),
            nvidia_doc_key("z-ai/glm-5.3-flash")
        );
    }

    #[test]
    fn nvidia_sitemap_paths_keep_model_pages_only() {
        let xml = "<urlset>\
            <url><loc>https://build.nvidia.com/z-ai/glm-5-3</loc></url>\
            <url><loc>https://build.nvidia.com/z-ai/glm-5-3/modelcard</loc></url>\
            <url><loc>https://build.nvidia.com/akam/13/ae55cae</loc></url>\
            <url><loc>https://build.nvidia.com/explore</loc></url>\
            <url><loc>https://build.nvidia.com/deepseek-ai/deepseek-v4.1-flash</loc></url>\
            </urlset>";
        assert_eq!(
            nvidia_sitemap_model_paths(xml),
            vec![
                "z-ai/glm-5-3".to_string(),
                "deepseek-ai/deepseek-v4.1-flash".to_string()
            ]
        );
    }
}

#[cfg(test)]
mod custom_provider_tests {
    use super::*;
    use serde_json::json;

    fn model(id: &str) -> CustomFrontierModel {
        CustomFrontierModel {
            id: id.to_string(),
            name: None,
            context_window: 128_000,
            max_output_tokens: Some(8_192),
            capabilities: FrontierModelCapabilities::default(),
            reasoning: FrontierModelReasoning::None,
        }
    }

    fn profile() -> CustomFrontierProvider {
        CustomFrontierProvider {
            id: format!(
                "{CUSTOM_PROVIDER_PREFIX}550e8400-e29b-41d4-a716-446655440000"
            ),
            name: "My Gateway".to_string(),
            api_format: FrontierApiFormat::OpenaiChatCompletions,
            base_url: "https://gateway.example/v1".to_string(),
            api_key_required: true,
            enabled: true,
            models: vec![model("some-model")],
        }
    }

    /// Collects every object property name in a serialized value, so a
    /// credential can be searched for by name instead of by substring — a
    /// substring check is satisfied by the `apiKeyRequired` flag alone.
    fn property_names(value: &serde_json::Value, into: &mut Vec<String>) {
        match value {
            serde_json::Value::Object(entries) => {
                for (key, child) in entries {
                    into.push(key.clone());
                    property_names(child, into);
                }
            }
            serde_json::Value::Array(items) => {
                for child in items {
                    property_names(child, into);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn https_and_user_managed_http_endpoints_are_accepted() {
        assert!(validate_base_url("https://api.example.com/v1").is_ok());
        assert!(validate_base_url("http://localhost:8080").is_ok());
        assert!(validate_base_url("http://192.168.1.20:8000/v1").is_ok());
        assert!(validate_base_url("https://gateway.example/openai/v1/").is_ok());
    }

    #[test]
    fn malformed_unsupported_and_credentialed_urls_are_rejected() {
        assert!(validate_base_url("").is_err());
        assert!(validate_base_url("not a url").is_err());
        assert!(validate_base_url("ftp://api.example.com").is_err());
        assert!(validate_base_url("file:///etc/passwd").is_err());
        assert!(validate_base_url("https://user:pass@api.example.com").is_err());
        assert!(validate_base_url("https://api.example.com/#frag").is_err());
        assert!(validate_base_url("https://api.example.com/a b").is_err());
    }

    #[test]
    fn endpoint_join_preserves_path_prefixes_and_never_doubles_the_suffix() {
        assert_eq!(
            join_frontier_endpoint(
                "https://api.example.com/v1",
                FrontierApiFormat::OpenaiChatCompletions
            ),
            "https://api.example.com/v1/chat/completions"
        );
        assert_eq!(
            join_frontier_endpoint(
                "https://api.example.com/v1/",
                FrontierApiFormat::OpenaiChatCompletions
            ),
            "https://api.example.com/v1/chat/completions"
        );
        assert_eq!(
            join_frontier_endpoint(
                "https://host.example/openai",
                FrontierApiFormat::OpenaiResponses
            ),
            "https://host.example/openai/responses"
        );
        assert_eq!(
            join_frontier_endpoint(
                "https://api.anthropic.com",
                FrontierApiFormat::AnthropicMessages
            ),
            "https://api.anthropic.com/v1/messages"
        );
        // A base that already carries the version segment or the full suffix
        // must not be suffixed a second time.
        assert_eq!(
            join_frontier_endpoint(
                "https://api.anthropic.com/v1",
                FrontierApiFormat::AnthropicMessages
            ),
            "https://api.anthropic.com/v1/messages"
        );
        assert_eq!(
            join_frontier_endpoint(
                "https://api.example.com/v1/chat/completions",
                FrontierApiFormat::OpenaiChatCompletions
            ),
            "https://api.example.com/v1/chat/completions"
        );
    }

    #[test]
    fn model_limits_are_validated_before_anything_is_persisted() {
        let mut zero_window = model("m");
        zero_window.context_window = 0;
        assert!(validate_custom_model(&zero_window).is_err());

        let mut over_output = model("m");
        over_output.max_output_tokens = Some(200_000);
        assert!(validate_custom_model(&over_output).is_err());

        let mut zero_output = model("m");
        zero_output.max_output_tokens = Some(0);
        assert!(validate_custom_model(&zero_output).is_err());

        assert!(validate_custom_model(&model(" ")).is_err());
        assert!(validate_custom_model(&model("m")).is_ok());
    }

    #[test]
    fn every_reasoning_mode_validates_with_arbitrary_strings() {
        let mut row = model("m");
        row.reasoning = FrontierModelReasoning::None;
        assert!(validate_custom_model(&row).is_ok());

        row.reasoning = FrontierModelReasoning::Toggle {
            on_value: "thinking-on".to_string(),
            off_value: None,
        };
        assert!(validate_custom_model(&row).is_ok());

        row.reasoning = FrontierModelReasoning::Toggle {
            on_value: " ".to_string(),
            off_value: None,
        };
        assert!(validate_custom_model(&row).is_err());

        row.reasoning = FrontierModelReasoning::Levels {
            values: vec!["tiny".to_string(), "o3-mini-low".to_string()],
            default: Some("o3-mini-low".to_string()),
        };
        assert!(validate_custom_model(&row).is_ok());

        let mut wrong_default = row.clone();
        wrong_default.reasoning = FrontierModelReasoning::Levels {
            values: vec!["tiny".to_string()],
            default: Some("huge".to_string()),
        };
        assert!(validate_custom_model(&wrong_default).is_err());

        let mut duplicate = row.clone();
        duplicate.reasoning = FrontierModelReasoning::Levels {
            values: vec!["tiny".to_string(), "tiny".to_string()],
            default: Some("tiny".to_string()),
        };
        assert!(validate_custom_model(&duplicate).is_err());

        let mut empty = row;
        empty.reasoning = FrontierModelReasoning::Levels {
            values: Vec::new(),
            default: Some("tiny".to_string()),
        };
        assert!(validate_custom_model(&empty).is_err());

        let mut budget_row = model("m");
        budget_row.reasoning = FrontierModelReasoning::NativeBudget {
            min: 24_576,
            max: 128,
            dynamic: None,
            disable: None,
        };
        assert!(validate_custom_model(&budget_row).is_err());
    }

    #[test]
    fn reasoning_wire_values_are_sent_exactly() {
        let levels = FrontierModelReasoning::Levels {
            values: vec!["o3-mini-low".to_string(), "o3-mini-high".to_string()],
            default: Some("o3-mini-low".to_string()),
        };
        assert_eq!(
            levels.wire_value(Some("o3-mini-high")),
            Ok(Some("o3-mini-high".to_string()))
        );
        // Exact-selection contract: a value outside the configured set is a
        // visible reject — never a snap to the default or a nearby level.
        assert!(levels.wire_value(Some("medium")).is_err());

        let toggle = FrontierModelReasoning::Toggle {
            on_value: "thinking-on".to_string(),
            off_value: None,
        };
        assert_eq!(
            toggle.wire_value(Some("on")),
            Ok(Some("thinking-on".to_string()))
        );
        // This toggle cannot encode Off: a visible reject, never a silent On.
        assert!(toggle.wire_value(Some("off")).is_err());
        // No selection transmits no reasoning field.
        assert_eq!(toggle.wire_value(None), Ok(None));

        // `no_control` also transmits no reasoning field (contract §3).
        assert_eq!(
            FrontierModelReasoning::None.wire_value(Some("high")),
            Ok(None)
        );

        // Gateway vocabulary: any documented gateway value passes verbatim,
        // anything outside it is rejected.
        let gateway = FrontierModelReasoning::GatewayVocab;
        assert_eq!(
            gateway.wire_value(Some("medium")),
            Ok(Some("medium".to_string()))
        );
        assert_eq!(gateway.wire_value(Some("turbo")).is_err(), true);

        // Numeric budget: a documented in-range token count passes as a
        // number; a level string is never mapped onto tokens.
        let budget = FrontierModelReasoning::NativeBudget {
            min: 0,
            max: 24_576,
            dynamic: Some(-1),
            disable: Some(0),
        };
        assert_eq!(budget.wire_value(Some("8192")), Ok(Some("8192".to_string())));
        assert_eq!(budget.wire_value(Some("-1")), Ok(Some("-1".to_string())));
        assert_eq!(budget.wire_value(Some("0")), Ok(Some("0".to_string())));
        assert!(budget.wire_value(Some("medium")).is_err());
        assert!(budget.wire_value(Some("99999")).is_err());
    }

    #[test]
    fn nvidia_build_provider_requires_explicit_debug_only_opt_in() {
        // A release binary must not unlock NVIDIA even when the environment
        // variable is set. Neither an unset nor a loosely truthy value enables
        // the provider in a development binary.
        for flag in [None, Some(""), Some("0"), Some("true"), Some("yes")] {
            assert!(!nvidia_provider_allowed_for_build(true, flag));
        }
        assert!(nvidia_provider_allowed_for_build(true, Some("1")));
        assert!(!nvidia_provider_allowed_for_build(false, Some("1")));
        assert!(!nvidia_provider_allowed_for_build(false, None));
    }

    #[test]
    fn nvidia_provider_gate_covers_routing_and_card_visibility() {
        assert!(CARD_ORDER.contains(&FrontierProviderId::Nvidia));
        assert_eq!(
            builtin_provider_visible(FrontierProviderId::Nvidia),
            nvidia_provider_available(),
        );
        assert!(builtin_provider_visible(FrontierProviderId::Openrouter));
        assert!(provider_ref_available("openrouter"));
        assert!(provider_ref_available("openai"));
        assert_eq!(provider_ref_available("nvidia"), nvidia_provider_available());
        assert_eq!(
            ensure_builtin_provider_available(FrontierProviderId::Nvidia).is_ok(),
            nvidia_provider_available(),
        );
        // Stored feature flags may not override the development-only gate.
        let mut config = PersistedFrontierConfig::default();
        config.feature_flags.insert("nvidia".to_string(), true);
        assert_eq!(
            provider_enabled(&config, FrontierProviderId::Nvidia),
            nvidia_provider_available(),
        );
    }

    #[test]
    fn an_old_config_still_loads_and_new_config_carries_no_credential() {
        // Written before this feature existed: neither field is present.
        let old = r#"{"cacheVersion":2,"connected":{},"modelCache":{}}"#;
        let parsed = serde_json::from_str::<PersistedFrontierConfig>(old)
            .expect("pre-custom-provider config should still parse");
        assert!(parsed.custom_providers.is_empty());
        assert!(parsed.manual_models.is_empty());

        let mut config = PersistedFrontierConfig::default();
        upsert_custom_provider(&mut config, profile());
        let serialized = serde_json::to_value(&config).expect("config should serialize");
        // Matched by property name, not substring: the legitimate
        // `apiKeyRequired` boolean contains the word and would fail a naive
        // scan while carrying no credential.
        let mut names = Vec::new();
        property_names(&serialized, &mut names);
        assert!(
            !names.iter().any(|name| name.eq_ignore_ascii_case("apikey")),
            "credential property persisted: {names:?}"
        );
        assert_eq!(
            serialized["customProviders"][0]["id"],
            json!("custom:550e8400-e29b-41d4-a716-446655440000")
        );
        // Built-in serialized ids are untouched by the card/id refactor.
        assert_eq!(
            serde_json::to_value(FrontierProviderId::Openrouter).unwrap(),
            json!("openrouter")
        );
        assert_eq!(
            serde_json::to_value(FrontierProviderId::ClaudeSubscription).unwrap(),
            json!("claude-subscription")
        );
        assert_eq!(
            serde_json::to_value(FrontierProviderId::Nvidia).unwrap(),
            json!("nvidia")
        );
    }

    #[test]
    fn cache_v2_is_dropped_so_nvidia_card_reasoning_metadata_is_refetched() {
        let temp = tempfile::tempdir().unwrap();
        let source_root = temp.path().join("source");
        fs::create_dir_all(&source_root).unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            source_root,
        );
        paths.ensure_directories().unwrap();

        let mut old = PersistedFrontierConfig::default();
        old.cache_version = 2;
        old.model_cache.insert(
            FrontierProviderId::Nvidia.as_str().to_string(),
            vec![normalize_nvidia_model(&json!({ "id": "moonshotai/kimi-k3" })).unwrap()],
        );
        old.models_fetched_at.insert(
            FrontierProviderId::Nvidia.as_str().to_string(),
            "2026-09-26T00:00:00Z".to_string(),
        );
        fs::write(
            paths.config.join(FRONTIER_CONFIG_FILE),
            serde_json::to_vec(&old).unwrap(),
        )
        .unwrap();

        let loaded = read_frontier_config(&paths);

        assert!(loaded.model_cache.is_empty());
        assert!(loaded.models_fetched_at.is_empty());
    }

    #[test]
    fn nvidia_route_uses_cached_reasoning_metadata_without_a_manual_override() {
        let temp = tempfile::tempdir().unwrap();
        let source_root = temp.path().join("source");
        fs::create_dir_all(&source_root).unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            source_root,
        );
        paths.ensure_directories().unwrap();

        let mut model = normalize_nvidia_model(&json!({ "id": "z-ai/glm-5.3" })).unwrap();
        model.supported_reasoning_efforts = Some(vec![
            "low".to_string(),
            "high".to_string(),
            "max".to_string(),
        ]);
        model.default_reasoning_effort = Some("max".to_string());
        let mut config = PersistedFrontierConfig::default();
        config.cache_version = FRONTIER_CACHE_VERSION;
        config
            .model_cache
            .insert(FrontierProviderId::Nvidia.as_str().to_string(), vec![model]);
        fs::write(
            paths.config.join(FRONTIER_CONFIG_FILE),
            serde_json::to_vec(&config).unwrap(),
        )
        .unwrap();

        let route = resolve_frontier_route(&paths, "nvidia", "z-ai/glm-5.3");
        if !nvidia_provider_available() {
            assert!(route.is_none(), "hidden NVIDIA routes must not resolve");
            return;
        }
        let route = route.unwrap();
        assert_eq!(
            route.supported_reasoning_efforts,
            Some(vec!["low".to_string(), "high".to_string(), "max".to_string()])
        );
        assert_eq!(route.default_reasoning_effort.as_deref(), Some("max"));
    }

    #[test]
    fn cache_v6_refetches_only_openrouter_to_correct_reasoning_classification() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(temp.path().to_path_buf());
        paths.ensure_directories().unwrap();
        let mut config = PersistedFrontierConfig::default();
        config.cache_version = 6;
        let mut old = normalize_openrouter_model(&json!({
            "id": "xiaomi/mimo-v2.6-flash", "context_length": 1_048_576,
            "reasoning": {"mandatory": false},
        })).unwrap();
        old.reasoning = Some(FrontierModelReasoning::None);
        old.supported_reasoning_efforts = Some(Vec::new());
        old.stamp_reasoning_capability(ReasoningSource::Catalog, 1, Some(false));
        config.model_cache.insert("openrouter".into(), vec![old]);
        config.model_cache.insert("nvidia".into(), vec![
            normalize_nvidia_model(&json!({"id":"z-ai/glm-5.3"})).unwrap()
        ]);
        config.models_fetched_at.insert("openrouter".into(), "old-openrouter".into());
        config.models_fetched_at.insert("nvidia".into(), "preserved-nvidia".into());
        write_frontier_config(&paths, &config).unwrap();

        let upgraded = read_frontier_config(&paths);
        assert_eq!(upgraded.cache_version, FRONTIER_CACHE_VERSION);
        assert!(!upgraded.model_cache.contains_key("openrouter"));
        assert!(!upgraded.models_fetched_at.contains_key("openrouter"));
        assert_eq!(upgraded.model_cache["nvidia"].len(), 1);
        assert_eq!(upgraded.models_fetched_at.get("nvidia").map(String::as_str), Some("preserved-nvidia"));
    }

    #[test]
    fn nvidia_rows_without_metadata_stay_unknown_and_manual_rows_still_govern() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(temp.path().to_path_buf());
        paths.ensure_directories().unwrap();
        let mut config = PersistedFrontierConfig::default();
        config.cache_version = FRONTIER_CACHE_VERSION;
        config.model_cache.insert("nvidia".to_string(), vec![
            normalize_nvidia_model(&json!({"id":"google/diffusiongemma-26b-a4b-it"})).unwrap(),
            normalize_nvidia_model(&json!({"id":"nvidia/nemotron-3-super-120b-a12b"})).unwrap(),
            normalize_nvidia_model(&json!({"id":"meta/llama2-70b"})).unwrap(),
        ]);
        for row in config.model_cache.get_mut("nvidia").unwrap() {
            row.reasoning = None;
            row.supported_reasoning_efforts = None;
            row.default_reasoning_effort = None;
            row.stamp_reasoning_capability(ReasoningSource::Cache, now_epoch_ms(), None);
        }
        write_frontier_config(&paths, &config).unwrap();
        let loaded = read_frontier_config(&paths);
        let rows = &loaded.model_cache["nvidia"];
        // Cleared metadata stays honestly unknown: no static id table
        // backfills a guessed control onto a row that states nothing. The
        // real toggle/level metadata still arrives from the model card (see
        // enrich_nvidia_models) or a manual row.
        for row in rows {
            assert!(row.supported_reasoning_efforts.is_none());
            assert!(row.reasoning.is_none());
        }
        let route = resolve_frontier_route(&paths, "nvidia", "meta/llama2-70b");
        if !nvidia_provider_available() {
            assert!(route.is_none(), "hidden NVIDIA routes must not resolve");
        } else {
            let route = route.unwrap();
            assert!(route.spec.reasoning.is_none());
            assert!(route.supported_reasoning_efforts.is_none());
            assert!(route.default_reasoning_effort.is_none());
        }
        // A manual row remains the user's explicit control surface.
        config.manual_models.insert("nvidia".to_string(), vec![model("google/diffusiongemma-26b-a4b-it")]);
        write_frontier_config(&paths, &config).unwrap();
        let disabled = resolve_frontier_route(&paths, "nvidia", "google/diffusiongemma-26b-a4b-it");
        if !nvidia_provider_available() {
            assert!(disabled.is_none(), "manual rows must not bypass the NVIDIA gate");
        } else {
            let disabled = disabled.unwrap();
            assert_eq!(disabled.spec.reasoning, Some(FrontierModelReasoning::None));
            assert_eq!(disabled.supported_reasoning_efforts, Some(vec![]));
            assert_eq!(disabled.default_reasoning_effort, None);
        }
    }

    #[test]
    fn nvidia_rows_without_card_metadata_are_unknown_not_invented() {
        let model = normalize_nvidia_model(&json!({"id":"google/diffusiongemma-26b-a4b-it"})).unwrap();
        // The raw /v1/models listing states no reasoning and no card was
        // fetched: the honest discovery state is `unknown`, never a control
        // invented from the model id.
        assert!(model.supported_reasoning_efforts.is_none());
        assert!(model.reasoning.is_none());
    }

    #[test]
    fn a_rename_keeps_the_id_and_therefore_the_keyring_target() {
        let mut config = PersistedFrontierConfig::default();
        let original = profile();
        let original_target = custom_keyring_target(&original.id).expect("id should be valid");
        assert!(secure_keyring::validate_target(&original_target).is_ok());
        upsert_custom_provider(&mut config, original.clone());

        let mut renamed = original.clone();
        renamed.name = "Renamed Gateway".to_string();
        upsert_custom_provider(&mut config, renamed);

        assert_eq!(
            config.custom_providers.len(),
            1,
            "rename must not fork the profile"
        );
        assert_eq!(config.custom_providers[0].name, "Renamed Gateway");
        assert_eq!(config.custom_providers[0].id, original.id);
        assert_eq!(
            custom_keyring_target(&config.custom_providers[0].id)
                .expect("id should be valid"),
            original_target
        );
    }

    #[test]
    fn provider_validation_rejects_unknown_ids_and_missing_models() {
        let valid = profile();
        assert!(validate_custom_provider(&valid).is_ok());

        let mut wrong_id = valid.clone();
        wrong_id.id = "custom:not-a-uuid".to_string();
        assert!(validate_custom_provider(&wrong_id).is_err());

        let mut no_models = valid.clone();
        no_models.models.clear();
        assert!(validate_custom_provider(&no_models).is_err());

        let mut blank_name = valid.clone();
        blank_name.name = " ".to_string();
        assert!(validate_custom_provider(&blank_name).is_err());

        let mut credentialed_url = valid.clone();
        credentialed_url.base_url = "https://user:pass@gateway.example".to_string();
        assert!(validate_custom_provider(&credentialed_url).is_err());
    }

    #[test]
    fn keyring_targets_derive_from_the_uuid_and_stay_in_the_namespace() {
        let target = custom_keyring_target("custom:550e8400-e29b-41d4-a716-446655440000")
            .expect("valid id");
        assert_eq!(
            target,
            "CodeDweller_Frontier_custom_550e8400_e29b_41d4_a716_446655440000"
        );
        assert!(secure_keyring::validate_target(&target).is_ok());
        assert!(custom_keyring_target("openai").is_err());
        assert!(custom_keyring_target("custom:nope").is_err());
    }
}


#[cfg(test)]
mod reasoning_capability_contract_tests {
    use super::*;
    use serde_json::json;

    fn openrouter_row(reasoning: Value) -> FrontierModel {
        normalize_openrouter_model(&json!({
            "id": "vendor/model",
            "name": "Model",
            "context_length": 128000,
            "reasoning": reasoning,
        }))
        .expect("OpenRouter row parses")
    }

    /// Golden case (primary-evidence appendix): an array is the exact set, a
    /// `null` means every gateway value is accepted, and an omitted field
    /// means the model exposes no effort selection — three distinct states.
    #[test]
    fn openrouter_three_states_survive_parsing_exactly() {
        let exact = openrouter_row(json!({ "supported_efforts": ["max", "low"] }));
        assert_eq!(
            exact.supported_reasoning_efforts,
            Some(vec!["max".to_string(), "low".to_string()])
        );
        assert_eq!(
            exact.reasoning,
            Some(FrontierModelReasoning::Levels {
                values: vec!["max".to_string(), "low".to_string()],
                default: None,
            })
        );
        let capability = exact.reasoning_capability.expect("row is stamped");
        assert_eq!(capability.discovery, ReasoningDiscovery::Exact);
        assert_eq!(
            capability.efforts,
            Some(vec!["max".to_string(), "low".to_string()])
        );

        let gateway = openrouter_row(json!({ "supported_efforts": Value::Null }));
        assert_eq!(gateway.reasoning, Some(FrontierModelReasoning::GatewayVocab));
        let capability = gateway.reasoning_capability.expect("row is stamped");
        assert_eq!(capability.discovery, ReasoningDiscovery::GatewayVocab);
        assert_eq!(capability.efforts, Some(openrouter_gateway_efforts()));
        assert_eq!(capability.source, ReasoningSource::Catalog);

        let omitted = openrouter_row(json!({}));
        assert_eq!(omitted.supported_reasoning_efforts, Some(Vec::new()));
        assert_eq!(omitted.reasoning, Some(FrontierModelReasoning::None));
        let capability = omitted.reasoning_capability.expect("row is stamped");
        assert_eq!(capability.discovery, ReasoningDiscovery::NoControl);
    }

    #[test]
    fn openrouter_mimo_reasoning_without_effort_scale_exposes_the_provider_toggle() {
        let row = openrouter_row(json!({ "mandatory": false }));
        let capability = row.reasoning_capability.expect("reasoning object is a provider fact");
        assert_eq!(capability.discovery, ReasoningDiscovery::Exact);
        assert_eq!(capability.efforts, Some(vec!["off".into(), "on".into()]));
        assert_eq!(capability.can_disable, Some(true));
        assert_eq!(capability.wire_value(Some("on")), Ok(Some("on".into())));
        assert_eq!(capability.wire_value(Some("off")), Ok(Some("off".into())));
        assert!(capability.wire_value(Some("high")).is_err(),
            "no level list was advertised, so do not invent one");

        let mandatory = openrouter_row(json!({ "mandatory": true }));
        let capability = mandatory.reasoning_capability.unwrap();
        assert_eq!(capability.efforts, Some(vec!["on".into()]));
        assert_eq!(capability.can_disable, Some(false));
        assert!(capability.wire_value(Some("off")).is_err());
    }

    /// `mandatory=true` forbids disabling: `none` leaves the wire set and the
    /// capability reports the flag.
    #[test]
    fn openrouter_mandatory_removes_none_from_the_wire_set() {
        let row = openrouter_row(json!({
            "mandatory": true,
            "supported_efforts": Value::Null,
            "default_effort": "high",
        }));
        let capability = row.reasoning_capability.expect("row is stamped");
        assert_eq!(capability.discovery, ReasoningDiscovery::GatewayVocab);
        assert_eq!(capability.mandatory, Some(true));
        assert_eq!(capability.can_disable, Some(false));
        let efforts = capability.efforts.expect("gateway efforts");
        assert!(!efforts.iter().any(|value| value == "none"));
        assert_eq!(capability.default_effort.as_deref(), Some("high"));
        // And `none` has left the route's wire set: membership rejects it.
        let wire_set = row.supported_reasoning_efforts.expect("wire set");
        assert!(!wire_set.iter().any(|value| value == "none"));
    }

    /// An all-non-string `supported_efforts` array is malformed: the honest
    /// state is `unknown`, never a fabricated empty/unsupported set.
    #[test]
    fn openrouter_all_non_string_array_is_unknown_not_empty() {
        let row = openrouter_row(json!({ "supported_efforts": [1, 2] }));
        assert!(row.supported_reasoning_efforts.is_none());
        assert!(row.reasoning.is_none());
        let capability = row.reasoning_capability.expect("row is stamped");
        assert_eq!(capability.discovery, ReasoningDiscovery::Unknown);
        assert!(capability.efforts.is_none());
    }

    /// Golden cases (primary-evidence appendix): Gemini 3.x rows are exact
    /// `thinkingLevel` sets; Gemini 2.5 rows are numeric `thinkingBudget`
    /// bounds; never crossed, and unknown ids stay unknown.
    #[test]
    fn documented_gemini_rows_split_levels_from_numeric_budget() {
        let levels = |values: &[&str], default: Option<&str>| {
            Some(FrontierModelReasoning::Levels {
                values: values.iter().map(|value| (*value).to_string()).collect(),
                default: default.map(str::to_string),
            })
        };
        assert_eq!(
            documented_reasoning("google", "gemini-3.8-flash"),
            levels(&["low", "medium", "high"], Some("medium"))
        );
        assert_eq!(
            documented_reasoning("google", "gemini-3.1-pro-preview"),
            levels(&["low", "medium", "high"], Some("high"))
        );
        assert_eq!(
            documented_reasoning("google", "gemini-3-pro-preview"),
            levels(&["low", "high"], None)
        );
        assert_eq!(
            documented_reasoning("google", "gemini-3-flash"),
            levels(&["minimal", "low", "medium", "high"], None)
        );
        assert_eq!(
            documented_reasoning("google", "gemini-2.5-pro"),
            Some(FrontierModelReasoning::NativeBudget {
                min: 128,
                max: 32_768,
                dynamic: Some(-1),
                disable: None,
            })
        );
        assert_eq!(
            documented_reasoning("google", "gemini-2.5-flash"),
            Some(FrontierModelReasoning::NativeBudget {
                min: 0,
                max: 24_576,
                dynamic: Some(-1),
                disable: Some(0),
            })
        );
        assert_eq!(
            documented_reasoning("google", "gemini-2.5-flash-lite"),
            Some(FrontierModelReasoning::NativeBudget {
                min: 512,
                max: 24_576,
                dynamic: Some(-1),
                disable: Some(0),
            })
        );
        // No family-prefix guesses: unlisted ids and other providers stay unknown.
        assert_eq!(documented_reasoning("google", "gemini-4.0-flash"), None);
        assert_eq!(documented_reasoning("chatgpt", "gpt-6-astra"), None);
        assert_eq!(documented_reasoning("anthropic", "claude-unlisted-5"), None);
    }

    /// Golden case: Anthropic `capabilities.effort` fills the effort set;
    /// `capabilities.thinking.types` is a separate fact and never becomes
    /// effort levels. Models without either state stay unknown.
    #[test]
    fn anthropic_catalog_effort_is_separate_from_thinking_types() {
        let row = normalize_anthropic_model(&json!({
            "id": "claude-catalog-row",
            "capabilities": {
                "effort": { "supported": ["low", "high"] },
                "thinking": {
                    "supported": true,
                    "types": {
                        "adaptive": { "supported": true },
                        "disabled": { "supported": false },
                        "enabled": { "supported": true }
                    }
                }
            }
        }))
        .expect("anthropic row parses");
        assert_eq!(
            row.supported_reasoning_efforts,
            Some(vec!["low".to_string(), "high".to_string()])
        );
        let capability = row.reasoning_capability.expect("row is stamped");
        assert_eq!(capability.discovery, ReasoningDiscovery::Exact);
        assert_eq!(capability.source, ReasoningSource::Catalog);
        assert!(
            !capability
                .efforts
                .expect("efforts")
                .iter()
                .any(|value| ["adaptive", "disabled", "enabled"].contains(&value.as_str())),
            "thinking modes must never leak into the effort set"
        );

        // No catalog effort: the exact documented rows apply, source `doc`.
        let documented = normalize_anthropic_model(&json!({ "id": "claude-opus-5-5" }))
            .expect("anthropic row parses");
        assert_eq!(
            documented.supported_reasoning_efforts,
            Some(vec![
                "low".to_string(),
                "medium".to_string(),
                "high".to_string(),
                "xhigh".to_string(),
                "max".to_string()
            ])
        );
        assert_eq!(
            documented.default_reasoning_effort.as_deref(),
            Some("medium")
        );

        // Neither: honest `unknown`, never a family-prefix set.
        let unknown = normalize_anthropic_model(&json!({ "id": "claude-unlisted-5" }))
            .expect("anthropic row parses");
        assert!(unknown.supported_reasoning_efforts.is_none());
        let capability = unknown.reasoning_capability.expect("row is stamped");
        assert_eq!(capability.discovery, ReasoningDiscovery::Unknown);
        assert_eq!(capability.source, ReasoningSource::Unverified);
    }

    /// The serialized capability carries the contract §2 provenance and wire
    /// descriptor: source, fetchedAt, cacheVersion, wire.
    #[test]
    fn capability_serialization_carries_provenance_and_wire() {
        let exact = openrouter_row(json!({ "supported_efforts": ["high"] }));
        let value =
            serde_json::to_value(exact.reasoning_capability.expect("stamped")).expect("serializes");
        assert_eq!(value["discovery"], json!("exact"));
        assert_eq!(value["source"], json!("catalog"));
        assert_eq!(value["cacheVersion"], json!(REASONING_CAPABILITY_SCHEMA_VERSION));
        assert!(value["fetchedAt"].as_u64().expect("epoch ms") > 0);
        assert_eq!(value["wire"]["kind"], json!("openrouter"));
        assert_eq!(value["wire"]["effortForm"], json!("effort"));
        assert_eq!(value["wire"]["enabledToggle"], json!(true));

        let flash =
            normalize_google_model(&json!({
                "name": "models/gemini-2.5-flash",
                "supportedGenerationMethods": ["generateContent"]
            }))
            .expect("google row parses");
        let value =
            serde_json::to_value(flash.reasoning_capability.expect("stamped")).expect("serializes");
        assert_eq!(value["discovery"], json!("native_budget"));
        assert_eq!(value["source"], json!("doc"));
        assert_eq!(value["wire"]["kind"], json!("thinking_budget"));
        assert_eq!(
            value["budget"],
            json!({ "min": 0, "max": 24576, "dynamic": -1, "disable": 0 })
        );

        let gemini38 =
            normalize_google_model(&json!({
                "name": "models/gemini-3.8-flash",
                "supportedGenerationMethods": ["generateContent"]
            }))
            .expect("google row parses");
        assert_eq!(
            gemini38.supported_reasoning_efforts,
            Some(vec!["low".to_string(), "medium".to_string(), "high".to_string()])
        );
        let value = serde_json::to_value(gemini38.reasoning_capability.expect("stamped"))
            .expect("serializes");
        assert_eq!(value["discovery"], json!("exact"));
        assert_eq!(value["wire"]["kind"], json!("thinking_level"));

        let unlisted =
            normalize_google_model(&json!({
                "name": "models/gemini-9.9-experimental",
                "supportedGenerationMethods": ["generateContent"]
            }))
            .expect("google row parses");
        assert!(unlisted.supported_reasoning_efforts.is_none());
        let value = serde_json::to_value(unlisted.reasoning_capability.expect("stamped"))
            .expect("serializes");
        assert_eq!(value["discovery"], json!("unknown"));
        assert_eq!(value["source"], json!("unverified"));
    }
}

#[cfg(test)]
mod reasoning_contract_regressions {
    use super::*;

    #[test]
    fn reasoning_capability_validates_without_defaults_or_translation() {
        let cap = capability_from_parts("openai", "catalog-model",
            Some(vec!["max".into(), "xhigh".into(), "high".into()]), Some("high".into()),
            None, ReasoningSource::Catalog, 10, None);
        assert_eq!(cap.wire_value(Some("max")).unwrap().as_deref(), Some("max"));
        assert!(cap.wire_value(Some("medium")).is_err());
        assert_eq!(cap.wire_value(None).unwrap(), None);
        assert_eq!(cap.wire_value(Some("")).unwrap(), None);
        let empty = capability_from_parts("openai", "no-control", Some(vec![]), None, None, ReasoningSource::Catalog, 10, None);
        assert_eq!(empty.discovery, ReasoningDiscovery::NoControl);
        assert_eq!(empty.wire_value(Some("max")).unwrap(), None);
        let unknown = capability_from_parts("chatgpt", "same-name", None, None, None, ReasoningSource::Unverified, 0, None);
        assert_eq!(unknown.wire_value(Some("ProviderSpecific")).unwrap().as_deref(), Some("ProviderSpecific"));
    }

    #[test]
    fn reasoning_gateway_mandatory_and_numeric_contracts_are_distinct() {
        let mut cap = capability_from_parts("openrouter", "model", None, None, Some(FrontierModelReasoning::GatewayVocab), ReasoningSource::Catalog, 10, Some(true));
        assert!(cap.wire_value(Some("none")).is_err());
        cap.mandatory = Some(false);
        assert_eq!(cap.wire_value(Some("none")).unwrap().as_deref(), Some("none"));
        let numeric = capability_from_parts("google", "gemini-2.5-pro", None, None, documented_reasoning("google", "gemini-2.5-pro"), ReasoningSource::Doc, 10, None);
        assert!(numeric.wire_value(Some("high")).is_err());
        assert!(numeric.wire_value(Some("0")).is_err());
        assert_eq!(numeric.wire_value(Some("-1")).unwrap().as_deref(), Some("-1"));
        assert_eq!(numeric.wire_value(Some("16384")).unwrap().as_deref(), Some("16384"));
    }
}


/// OpenAI's list-models API often omits effort metadata. Follow up on the
/// exact model's official documentation instead of inventing a route-wide scale.
/// Requests carry no API credentials. Bound concurrency, bytes and total time;
/// any unresolved row remains honestly unknown (or dated documented evidence).
async fn enrich_openai_reasoning_from_model_pages(client: &Client, models: &mut [FrontierModel]) {
    use futures_util::{stream, StreamExt};
    let pending: Vec<(usize, String)> = models.iter().enumerate()
        .filter(|(_, model)| model.reasoning_capability.as_ref().is_none_or(|c| c.source != ReasoningSource::Catalog))
        .filter(|(_, model)| !model.id.is_empty() && model.id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_')))
        .map(|(index, model)| (index, model.id.clone())).collect();
    let requests = stream::iter(pending.into_iter().map(|(index, id)| async move {
        let url = format!("https://developers.openai.com/api/docs/models/{id}");
        let mut response = client.get(url).timeout(Duration::from_secs(5)).send().await.ok()?;
        if !response.status().is_success() || response.url().host_str() != Some("developers.openai.com") { return None; }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if bytes.len() + chunk.len() > 2 * 1024 * 1024 { return None; }
            bytes.extend_from_slice(&chunk);
        }
        let text = String::from_utf8(bytes).ok()?;
        let values = parse_model_page_effort_enumeration(&text)?;
        Some((index, values))
    })).buffer_unordered(6);
    tokio::pin!(requests);
    let _ = tokio::time::timeout(Duration::from_secs(20), async {
        while let Some(result) = requests.next().await {
            if let Some((index, values)) = result {
                models[index].supported_reasoning_efforts = Some(values.clone());
                models[index].reasoning = Some(FrontierModelReasoning::Levels { values, default: None });
                models[index].stamp_reasoning_capability(ReasoningSource::ModelPage, now_epoch_ms(), None);
            }
        }
    }).await;
}

fn parse_model_page_effort_enumeration(document: &str) -> Option<Vec<String>> {
    // Ignore scripts/styles and navigation: a different model's link label is
    // not capability evidence for this model.
    let scripts = regex::Regex::new(r"(?is)<(?:script|style)\b[^>]*>.*?</(?:script|style)>").ok()?;
    let clean = scripts.replace_all(document, " ");
    let main = regex::Regex::new(r"(?is)<main\b[^>]*>(.*?)</main>").ok()?;
    let scope = main.captures(&clean).and_then(|c| c.get(1)).map(|m| m.as_str()).unwrap_or(&clean);
    let codes = regex::Regex::new(r"(?is)</?code\b[^>]*>").ok()?;
    let scope = codes.replace_all(scope, "`");
    let tags = regex::Regex::new(r"(?s)<[^>]*>").ok()?;
    let text = tags.replace_all(&scope, " ").replace("&quot;", "\"").replace("&#x27;", "'").replace("&nbsp;", " ");
    let enumeration = regex::Regex::new(r"(?is)reasoning(?:\.|_|\s+)effort`?(?:\s*,\s*which)?\s+(?:supports|accepts)\s+([^.;]+)").ok()?;
    let quoted = regex::Regex::new(r#"[`"']([A-Za-z0-9_-]+)[`"']"#).ok()?;
    let residue = regex::Regex::new(r"(?i)\(default\)|\band\b|\bor\b|[\s,]").ok()?;
    for capture in enumeration.captures_iter(&text) {
        let declared = &capture[1];
        let list = declared.split(" and defaults to ").next().unwrap_or(declared);
        let values: Vec<String> = quoted.captures_iter(list).map(|c| c[1].to_string()).collect();
        let leftover = quoted.replace_all(list, "");
        if !values.is_empty() && residue.replace_all(&leftover, "").is_empty() { return Some(values); }
    }
    None
}

#[cfg(test)]
mod model_page_reasoning_tests {
    use super::*;
    #[test]
    fn reasoning_model_page_parser_requires_a_complete_model_scoped_enum() {
        assert_eq!(parse_nvidia_doc_reasoning_efforts("`reasoning_effort`, which accepts `Turbo_v2`, `Economy`, or `MAX_NATIVE` and defaults to `Economy`."), Some((vec!["Turbo_v2".into(), "Economy".into(), "MAX_NATIVE".into()], Some("Economy".into()))));

        assert_eq!(parse_model_page_effort_enumeration("<main><code>reasoning.effort</code> supports <code>low</code>, <code>turbo-v2</code> (default), and <code>max</code>.</main>"), Some(vec!["low".into(), "turbo-v2".into(), "max".into()]));
        assert_eq!(parse_model_page_effort_enumeration("Reasoning supported; example: high."), None);
        assert_eq!(parse_model_page_effort_enumeration("reasoning.effort supports `high` for some models and not others."), None);
        assert_eq!(parse_model_page_effort_enumeration("<script>reasoning.effort supports `low`, `high`.</script><main>No effort metadata</main>"), None);
        let unknown = normalize_openrouter_model(&serde_json::json!({"id":"legacy-feed"})).unwrap();
        assert_eq!(unknown.reasoning_capability.unwrap().discovery, ReasoningDiscovery::Unknown);
    }
}
