//! Frontier cache and token accounting — Phase 1 (core types + pass ledger).
//!
//! Implements the normalized usage record types and the crash-recoverable
//! per-session JSONL ledger described in
//! `CodeDweller_Frontier_Cache_and_Token_Accounting_Spec_v0.2.md` §7-9, §15.
//!
//! This module is intentionally self-contained: nothing in Phase 1 wires it
//! into `InferenceInner` or the UI yet (see the spec's Phase 1 scope note).

use crate::paths::CodeDwellerPaths;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Write},
    path::PathBuf,
    str::FromStr,
};

/// §7 — status of a single reported/derived/estimated metric. Never conflate
/// "unknown" with a reported zero (spec §2.4, §7.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetricStatus {
    Reported,
    Derived,
    Estimated,
    Legacy,
    Unsupported,
    Missing,
    Unknown,
    NotApplicable,
}

/// §7 — a single provenance-tagged token/quantity metric.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenMetric {
    pub value: Option<u64>,
    pub status: MetricStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl TokenMetric {
    pub fn reported(value: u64) -> Self {
        Self { value: Some(value), status: MetricStatus::Reported, provider_path: None, note: None }
    }

    pub fn derived(value: u64) -> Self {
        Self { value: Some(value), status: MetricStatus::Derived, provider_path: None, note: None }
    }

    pub fn estimated(value: u64, note: impl Into<String>) -> Self {
        Self {
            value: Some(value),
            status: MetricStatus::Estimated,
            provider_path: None,
            note: Some(note.into()),
        }
    }

    pub fn unknown() -> Self {
        Self { value: None, status: MetricStatus::Unknown, provider_path: None, note: None }
    }

    pub fn not_applicable() -> Self {
        Self { value: None, status: MetricStatus::NotApplicable, provider_path: None, note: None }
    }

    pub fn missing() -> Self {
        Self { value: None, status: MetricStatus::Missing, provider_path: None, note: None }
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }
}

/// §7.2 — overall quality classification for a finalized pass record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageRecordQuality {
    Provider,
    Mixed,
    Estimated,
    Missing,
    Inconsistent,
}

/// §8.1 — input token breakdown.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierInputUsage {
    pub total_input_tokens: TokenMetric,
    pub uncached_input_tokens: TokenMetric,
    pub cached_input_tokens: TokenMetric,
    pub cache_write_tokens: TokenMetric,
    pub unclassified_input_tokens: TokenMetric,
    pub tool_use_prompt_tokens: TokenMetric,
    #[serde(default)]
    pub cache_write_tokens_by_class: BTreeMap<String, TokenMetric>,
}

impl FrontierInputUsage {
    pub fn unknown() -> Self {
        Self {
            total_input_tokens: TokenMetric::unknown(),
            uncached_input_tokens: TokenMetric::unknown(),
            cached_input_tokens: TokenMetric::unknown(),
            cache_write_tokens: TokenMetric::unknown(),
            unclassified_input_tokens: TokenMetric::unknown(),
            tool_use_prompt_tokens: TokenMetric::unknown(),
            cache_write_tokens_by_class: BTreeMap::new(),
        }
    }
}

/// §8.2 — output token breakdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputComponentCoverage {
    Complete,
    Partial,
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierOutputUsage {
    pub total_output_tokens: TokenMetric,
    pub visible_output_tokens: TokenMetric,
    pub reasoning_output_tokens: TokenMetric,
    pub tool_call_output_tokens: TokenMetric,
    pub unclassified_output_tokens: TokenMetric,
    pub component_coverage: OutputComponentCoverage,
}

impl FrontierOutputUsage {
    pub fn unknown() -> Self {
        Self {
            total_output_tokens: TokenMetric::unknown(),
            visible_output_tokens: TokenMetric::unknown(),
            reasoning_output_tokens: TokenMetric::unknown(),
            tool_call_output_tokens: TokenMetric::unknown(),
            unclassified_output_tokens: TokenMetric::unknown(),
            component_coverage: OutputComponentCoverage::None,
        }
    }
}

/// §8.3 — normalized billable quantity emitted by a provider adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FrontierBillingClass {
    InputUncached,
    InputCacheRead,
    InputCacheWrite,
    Output,
    CacheStorage,
    ProviderTool,
    Grounding,
    Request,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FrontierBillingUnit {
    Token,
    TokenHour,
    Request,
    Second,
    ProviderUnit,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierBillingQuantity {
    pub billing_class: FrontierBillingClass,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtype: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modality: Option<String>,
    /// Decimal string per spec §8.3 — never a float.
    pub quantity: String,
    pub unit: FrontierBillingUnit,
    pub status: MetricStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// §17.3 — a single priced/unpriced line item on a finalized pass.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierCostLineItem {
    pub billing_class: FrontierBillingClass,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtype: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modality: Option<String>,
    pub quantity: String,
    pub unit: FrontierBillingUnit,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_usd_per_unit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount_usd: Option<String>,
    pub source: FrontierCostSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrontierCostSource {
    ProviderReported,
    Calculated,
    Unpriced,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrontierCostStatus {
    Complete,
    Partial,
    Unavailable,
    ProviderOnly,
    CalculatedOnly,
    CurrencyUnresolved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrontierCostSelectedSource {
    ProviderReported,
    Calculated,
    None,
}

/// §17.3 — per-pass cost record.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierPassCost {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_reported_cost_usd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_reported_cost_raw: Option<ProviderReportedCostRaw>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub calculated_inference_cost_usd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_cost_usd: Option<String>,
    pub selected_source: FrontierCostSelectedSource,
    pub status: FrontierCostStatus,
    #[serde(default)]
    pub line_items: Vec<FrontierCostLineItem>,
    #[serde(default)]
    pub unpriced_billing_items: Vec<FrontierBillingQuantity>,
    #[serde(default)]
    pub excluded_charges: Vec<String>,
}

impl FrontierPassCost {
    pub fn unavailable() -> Self {
        Self {
            provider_reported_cost_usd: None,
            provider_reported_cost_raw: None,
            calculated_inference_cost_usd: None,
            selected_cost_usd: None,
            selected_source: FrontierCostSelectedSource::None,
            status: FrontierCostStatus::Unavailable,
            line_items: Vec::new(),
            unpriced_billing_items: Vec::new(),
            excluded_charges: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderReportedCostRaw {
    pub amount: String,
    pub currency_or_unit: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrontierPassCompletionState {
    Completed,
    CancelledAfterUsage,
    FailedAfterUsage,
    CancelledWithoutUsage,
    FailedWithoutUsage,
    EstimatedWithoutUsage,
    MissingUsage,
}

/// §8.4 — one finalized frontier provider request. This is the ledger's unit
/// of record; `usageRecordId` is the sole dedup key (spec §15.3).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierPassUsage {
    pub schema_version: u32,

    pub usage_record_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub request_id: String,
    pub pass_index: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_request_id: Option<String>,

    pub provider_id: String,
    pub api_family: String,
    pub requested_model_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_provider_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_model_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_pricing_tier: Option<String>,

    pub input: FrontierInputUsage,
    pub output: FrontierOutputUsage,

    pub provider_total_tokens: TokenMetric,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_total_scope: Option<String>,
    pub total_processed_tokens: TokenMetric,
    pub reconciliation_delta_tokens: Option<i64>,
    pub unattributed_processed_tokens: TokenMetric,

    #[serde(default)]
    pub billing_quantities: Vec<FrontierBillingQuantity>,
    pub cost: FrontierPassCost,

    pub quality: UsageRecordQuality,
    pub completion_state: FrontierPassCompletionState,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_facing_payload_tokens: Option<TokenMetric>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retired_payload_tokens: Option<TokenMetric>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_usage: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pricing_snapshot_id: Option<String>,
    pub completed_at: String,
}

pub const FRONTIER_SCHEMA_VERSION: u32 = 2;

// ---------------------------------------------------------------------------
// §15 — pass ledger and crash consistency.
// ---------------------------------------------------------------------------

fn validate_session_id(session_id: &str) -> io::Result<()> {
    let safe = !session_id.is_empty()
        && session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if safe {
        Ok(())
    } else {
        Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid session id"))
    }
}

/// Ledger file lives beside `sessions/{sessionId}.json` as
/// `sessions/{sessionId}.frontier-usage-v2.jsonl`, matching this codebase's
/// existing flat-file session layout rather than the spec's illustrative
/// `sessions/[sessionId]/...` directory form.
pub fn ledger_path(paths: &CodeDwellerPaths, session_id: &str) -> io::Result<PathBuf> {
    validate_session_id(session_id)?;
    Ok(paths.sessions.join(format!("{session_id}.frontier-usage-v2.jsonl")))
}

/// Result of loading a ledger from disk: the deduplicated, ordered records
/// plus whether a truncated trailing line was quarantined (spec §15.4.2).
#[derive(Debug, Default)]
pub struct LedgerLoadResult {
    pub records: Vec<FrontierPassUsage>,
    pub recovered_truncated_line: bool,
}

/// §15.4 — parse complete JSONL lines, quarantine an incomplete trailing
/// line caused by a crash, and deduplicate by `usageRecordId`. Later records
/// with the same id replace earlier ones so an estimated/incomplete pass can
/// be superseded by provider-authoritative usage without double-counting.
/// Malformed interior lines are skipped (not fatal) so one bad record can't
/// block reconciliation of the rest of the ledger.
pub fn load_ledger(paths: &CodeDwellerPaths, session_id: &str) -> io::Result<LedgerLoadResult> {
    let path = ledger_path(paths, session_id)?;
    let file = match File::open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(LedgerLoadResult::default()),
        Err(e) => return Err(e),
    };

    let reader = BufReader::new(file);
    let mut lines: Vec<String> = Vec::new();
    for line in reader.lines() {
        lines.push(line?);
    }

    // The trailing line is "incomplete" if the file has content after the
    // last line but no records at all could still be legitimate (e.g. the
    // writer flushes a trailing newline). We treat a non-empty last line
    // that fails to parse as JSON as the crash-truncated case; a trailing
    // empty string from a final newline is not an error.
    let mut recovered_truncated_line = false;
    if let Some(last) = lines.last() {
        if !last.trim().is_empty() && serde_json::from_str::<FrontierPassUsage>(last).is_err() {
            recovered_truncated_line = true;
            lines.pop();
        }
    }

    let mut record_index: BTreeMap<String, usize> = BTreeMap::new();
    let mut records: Vec<FrontierPassUsage> = Vec::new();
    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<FrontierPassUsage>(trimmed) {
            Ok(record) => {
                if let Some(index) = record_index.get(&record.usage_record_id).copied() {
                    records[index] = record;
                } else {
                    record_index.insert(record.usage_record_id.clone(), records.len());
                    records.push(record);
                }
            }
            Err(_) => {
                // Malformed interior line: not the crash-recovery case (that's
                // only the trailing line), so this is quarantined silently by
                // omission rather than aborting the whole ledger load.
                continue;
            }
        }
    }

    Ok(LedgerLoadResult { records, recovered_truncated_line })
}

/// §15.2 — append one complete JSONL record and flush. Must be called before
/// any session-projection mutation (commit order: ledger first).
pub fn append_pass(
    paths: &CodeDwellerPaths,
    session_id: &str,
    record: &FrontierPassUsage,
) -> io::Result<()> {
    let path = ledger_path(paths, session_id)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut line = serde_json::to_string(record)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    line.push('\n');

    let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
    file.write_all(line.as_bytes())?;
    file.flush()?;
    file.sync_all()?;
    Ok(())
}

/// Build an honest record for a provider request that crossed the send
/// boundary but never returned terminal usage. Request/input and observed
/// output estimates are explicitly tagged as estimates; cache/billing fields
/// stay unknown/unavailable rather than being fabricated as zero or provider
/// data.
pub fn estimate_pass_without_usage(
    identity: &PassIdentity,
    estimated_input_tokens: u64,
    observed_output_tokens: u64,
    completion_state: FrontierPassCompletionState,
    note: &str,
) -> FrontierPassUsage {
    let mut input = FrontierInputUsage::unknown();
    input.total_input_tokens = TokenMetric::estimated(estimated_input_tokens, note);
    input.unclassified_input_tokens = TokenMetric::estimated(estimated_input_tokens, note);

    let mut output = FrontierOutputUsage::unknown();
    output.total_output_tokens = TokenMetric::estimated(observed_output_tokens, note);
    output.unclassified_output_tokens = TokenMetric::estimated(observed_output_tokens, note);
    output.component_coverage = OutputComponentCoverage::None;

    FrontierPassUsage {
        schema_version: FRONTIER_SCHEMA_VERSION,
        usage_record_id: identity.usage_record_id.clone(),
        session_id: identity.session_id.clone(),
        request_id: identity.request_id.clone(),
        pass_index: identity.pass_index,
        provider_request_id: None,
        provider_id: identity.provider_id.clone(),
        api_family: identity.api_family.clone(),
        requested_model_id: identity.requested_model_id.clone(),
        resolved_provider_id: None,
        resolved_model_id: None,
        service_tier: None,
        region: None,
        context_pricing_tier: None,
        input,
        output,
        provider_total_tokens: TokenMetric::unknown(),
        provider_total_scope: None,
        total_processed_tokens: TokenMetric::estimated(
            estimated_input_tokens.saturating_add(observed_output_tokens),
            note,
        ),
        reconciliation_delta_tokens: None,
        unattributed_processed_tokens: TokenMetric::not_applicable(),
        billing_quantities: Vec::new(),
        cost: FrontierPassCost::unavailable(),
        quality: UsageRecordQuality::Estimated,
        completion_state,
        model_facing_payload_tokens: Some(TokenMetric::estimated(estimated_input_tokens, note)),
        retired_payload_tokens: None,
        raw_usage: None,
        pricing_snapshot_id: None,
        completed_at: identity.completed_at.clone(),
    }
}

/// §8.5 — rebuild the frontier-only session aggregate from a set of
/// finalized pass records. Missing/unsupported metrics do not silently
/// contribute zero; only reported/derived/estimated/legacy values sum.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierSessionTokenUsage {
    pub total_input_tokens: u64,
    pub uncached_input_tokens: u64,
    pub cached_input_tokens: u64,
    pub cache_write_tokens: u64,
    pub unclassified_input_tokens: u64,
    pub tool_use_prompt_tokens: u64,

    #[serde(default)]
    pub cache_write_tokens_by_class: BTreeMap<String, u64>,

    pub total_output_tokens: u64,
    pub visible_output_tokens: u64,
    pub reasoning_output_tokens: u64,
    pub tool_call_output_tokens: u64,

    pub total_processed_tokens: u64,
    pub unattributed_processed_tokens: u64,

    pub provider_reported_processed_tokens: u64,
    pub estimated_processed_tokens: u64,

    pub provider_pass_count: u64,
    pub mixed_pass_count: u64,
    pub estimated_pass_count: u64,
    pub missing_pass_count: u64,
    pub inconsistent_pass_count: u64,
}

fn contributable(metric: &TokenMetric) -> Option<u64> {
    match metric.status {
        MetricStatus::Reported | MetricStatus::Derived | MetricStatus::Estimated | MetricStatus::Legacy => {
            metric.value
        }
        MetricStatus::Unsupported
        | MetricStatus::Missing
        | MetricStatus::Unknown
        | MetricStatus::NotApplicable => None,
    }
}

/// Rebuild the frontier session projection from ledger records (spec
/// §15.4.4). Pure function: callers own persisting the result.
pub fn rebuild_projection(records: &[FrontierPassUsage]) -> FrontierSessionTokenUsage {
    let mut agg = FrontierSessionTokenUsage::default();

    for record in records {
        if let Some(v) = contributable(&record.input.total_input_tokens) {
            agg.total_input_tokens = agg.total_input_tokens.saturating_add(v);
        }
        if let Some(v) = contributable(&record.input.uncached_input_tokens) {
            agg.uncached_input_tokens = agg.uncached_input_tokens.saturating_add(v);
        }
        if let Some(v) = contributable(&record.input.cached_input_tokens) {
            agg.cached_input_tokens = agg.cached_input_tokens.saturating_add(v);
        }
        if let Some(v) = contributable(&record.input.cache_write_tokens) {
            agg.cache_write_tokens = agg.cache_write_tokens.saturating_add(v);
        }
        if let Some(v) = contributable(&record.input.unclassified_input_tokens) {
            agg.unclassified_input_tokens = agg.unclassified_input_tokens.saturating_add(v);
        }
        if let Some(v) = contributable(&record.input.tool_use_prompt_tokens) {
            agg.tool_use_prompt_tokens = agg.tool_use_prompt_tokens.saturating_add(v);
        }
        for (class, metric) in &record.input.cache_write_tokens_by_class {
            if let Some(v) = contributable(metric) {
                *agg.cache_write_tokens_by_class.entry(class.clone()).or_insert(0) += v;
            }
        }

        if let Some(v) = contributable(&record.output.total_output_tokens) {
            agg.total_output_tokens = agg.total_output_tokens.saturating_add(v);
        }
        if let Some(v) = contributable(&record.output.visible_output_tokens) {
            agg.visible_output_tokens = agg.visible_output_tokens.saturating_add(v);
        }
        if let Some(v) = contributable(&record.output.reasoning_output_tokens) {
            agg.reasoning_output_tokens = agg.reasoning_output_tokens.saturating_add(v);
        }
        if let Some(v) = contributable(&record.output.tool_call_output_tokens) {
            agg.tool_call_output_tokens = agg.tool_call_output_tokens.saturating_add(v);
        }

        if let Some(v) = contributable(&record.total_processed_tokens) {
            agg.total_processed_tokens = agg.total_processed_tokens.saturating_add(v);
            match record.total_processed_tokens.status {
                MetricStatus::Reported | MetricStatus::Derived => {
                    agg.provider_reported_processed_tokens =
                        agg.provider_reported_processed_tokens.saturating_add(v);
                }
                MetricStatus::Estimated => {
                    agg.estimated_processed_tokens = agg.estimated_processed_tokens.saturating_add(v);
                }
                _ => {}
            }
        }
        if let Some(v) = contributable(&record.unattributed_processed_tokens) {
            agg.unattributed_processed_tokens = agg.unattributed_processed_tokens.saturating_add(v);
        }

        match record.quality {
            UsageRecordQuality::Provider => agg.provider_pass_count += 1,
            UsageRecordQuality::Mixed => agg.mixed_pass_count += 1,
            UsageRecordQuality::Estimated => agg.estimated_pass_count += 1,
            UsageRecordQuality::Missing => agg.missing_pass_count += 1,
            UsageRecordQuality::Inconsistent => agg.inconsistent_pass_count += 1,
        }
    }

    agg
}

/// §17.3 — session-level cost projection over finalized pass records.
/// `selected_source: mixed` means passes disagree on their cost source; the
/// session total must not imply one uniform source when they differ.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierSessionCost {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_cost_usd: Option<String>,
    pub selected_source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_reported_cost_usd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub calculated_inference_cost_usd: Option<String>,
    pub status: String,
    pub priced_pass_count: u64,
    pub partial_pass_count: u64,
    pub unavailable_pass_count: u64,
    #[serde(default)]
    pub excluded_charges: Vec<String>,
}

pub fn rebuild_cost_projection(records: &[FrontierPassUsage]) -> FrontierSessionCost {
    let mut selected_total = Decimal::ZERO;
    let mut any_selected = false;
    let mut provider_total = Decimal::ZERO;
    let mut any_provider = false;
    let mut calculated_total = Decimal::ZERO;
    let mut any_calculated = false;
    let mut priced = 0u64;
    let mut partial = 0u64;
    let mut unavailable = 0u64;
    let mut sources: BTreeSet<&'static str> = BTreeSet::new();
    let mut excluded: BTreeSet<String> = BTreeSet::new();

    let parse = |s: &str| Decimal::from_str(s).unwrap_or(Decimal::ZERO);
    for record in records {
        let cost = &record.cost;
        if let Some(v) = cost.selected_cost_usd.as_deref() {
            selected_total += parse(v);
            any_selected = true;
            sources.insert(match cost.selected_source {
                FrontierCostSelectedSource::ProviderReported => "provider_reported",
                FrontierCostSelectedSource::Calculated => "calculated",
                FrontierCostSelectedSource::None => "none",
            });
        }
        if let Some(v) = cost.provider_reported_cost_usd.as_deref() {
            provider_total += parse(v);
            any_provider = true;
        }
        if let Some(v) = cost.calculated_inference_cost_usd.as_deref() {
            calculated_total += parse(v);
            any_calculated = true;
        }
        match cost.status {
            FrontierCostStatus::Complete | FrontierCostStatus::ProviderOnly | FrontierCostStatus::CalculatedOnly => {
                priced += 1
            }
            FrontierCostStatus::Partial | FrontierCostStatus::CurrencyUnresolved => partial += 1,
            FrontierCostStatus::Unavailable => unavailable += 1,
        }
        for charge in &cost.excluded_charges {
            excluded.insert(charge.clone());
        }
    }

    FrontierSessionCost {
        selected_cost_usd: any_selected.then(|| selected_total.to_string()),
        selected_source: if !any_selected {
            "none".to_string()
        } else if sources.len() > 1 {
            "mixed".to_string()
        } else {
            sources.iter().next().copied().unwrap_or("none").to_string()
        },
        provider_reported_cost_usd: any_provider.then(|| provider_total.to_string()),
        calculated_inference_cost_usd: any_calculated.then(|| calculated_total.to_string()),
        status: if unavailable == 0 && partial == 0 && priced > 0 {
            "complete".to_string()
        } else if priced > 0 || partial > 0 {
            "partial".to_string()
        } else {
            "unavailable".to_string()
        },
        priced_pass_count: priced,
        partial_pass_count: partial,
        unavailable_pass_count: unavailable,
        excluded_charges: excluded.into_iter().collect(),
    }
}

// ---------------------------------------------------------------------------
// §11 — provider capability profiles.
//
// `missing`, `unsupported`, and `unknown` cannot be assigned correctly
// without knowing what a route is expected to expose. This table is the
// authority the normalizers consult when a field is ABSENT from a response:
// a route known to expose the field yields `missing`; a route known not to
// expose it yields `unsupported`; a category that does not apply to the
// operation yields `not_applicable`; no trustworthy determination yields
// `unknown`. Versioned independently from pricing (spec §11).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapabilitySupport {
    Supported,
    NotSupported,
    NotApplicable,
    Unknown,
}

impl CapabilitySupport {
    /// The `TokenMetric` a normalizer records when the response OMITTED a
    /// field this profile entry describes (spec §7.1).
    pub fn absent_metric(self) -> TokenMetric {
        match self {
            Self::Supported => TokenMetric::missing(),
            Self::NotSupported => TokenMetric {
                value: None,
                status: MetricStatus::Unsupported,
                provider_path: None,
                note: None,
            },
            Self::NotApplicable => TokenMetric::not_applicable(),
            Self::Unknown => TokenMetric::unknown(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CapabilityProfile {
    pub cache_read: CapabilitySupport,
    pub cache_write: CapabilitySupport,
    pub reasoning_output: CapabilitySupport,
    pub tool_use_prompt: CapabilitySupport,
    pub provider_total: CapabilitySupport,
    pub provider_cost: CapabilitySupport,
}

/// Static profiles for the routes Code Dweller actually drives. An unlisted
/// route gets the all-`Unknown` profile — omission is `unknown`, never
/// `unsupported`, when no determination exists (spec §11).
pub fn capability_profile(provider_id: &str) -> CapabilityProfile {
    use CapabilitySupport::*;
    match provider_id {
        // Anthropic Messages: usage always carries input/cache_read/
        // cache_creation/output; cache_creation TTL classes appear when the
        // API returns them; reasoning tokens are not exposed in usage;
        // tool-use-prompt is a Google-specific class; no request-level total
        // and no provider-reported cost.
        // `claude-subscription` is the same Messages protocol over OAuth, so it
        // reports the same usage fields and must classify identically. Falling
        // through to the unknown-provider default would mark its cache reads
        // unsupported and mis-grade every pass.
        "anthropic" | "claude-subscription" => CapabilityProfile {
            cache_read: Supported,
            cache_write: Supported,
            reasoning_output: NotSupported,
            tool_use_prompt: NotApplicable,
            provider_total: NotSupported,
            provider_cost: NotSupported,
        },
        // Google GenerateContent: cached content, tool-use prompt, thoughts
        // and totalTokenCount are documented usage fields; explicit cache
        // storage is not represented as a generation-pass cache write.
        "google" => CapabilityProfile {
            cache_read: Supported,
            cache_write: NotApplicable,
            reasoning_output: Supported,
            tool_use_prompt: Supported,
            provider_total: Supported,
            provider_cost: NotSupported,
        },
        // OpenAI Chat Completions: cached read details are documented;
        // cache-write and reasoning details are model-family dependent — no
        // global determination, so absence stays unknown.
        "openai" => CapabilityProfile {
            cache_read: Supported,
            cache_write: Unknown,
            reasoning_output: Unknown,
            tool_use_prompt: NotApplicable,
            provider_total: Supported,
            provider_cost: NotSupported,
        },
        // OpenRouter: OpenAI-compatible fields plus provider-reported cost;
        // cache/reasoning details depend on the routed upstream model.
        "openrouter" => CapabilityProfile {
            cache_read: Unknown,
            cache_write: Unknown,
            reasoning_output: Unknown,
            tool_use_prompt: NotApplicable,
            provider_total: Supported,
            provider_cost: Supported,
        },
        _ => CapabilityProfile {
            cache_read: Unknown,
            cache_write: Unknown,
            reasoning_output: Unknown,
            tool_use_prompt: Unknown,
            provider_total: Unknown,
            provider_cost: Unknown,
        },
    }
}

// ---------------------------------------------------------------------------
// Phase 2 — provider usage normalization (spec §12).
//
// Each `normalize_*` function takes the raw counters an adapter extracted
// from its provider's usage block and returns a finalized `FrontierPassUsage`
// (cost left `unavailable` — pricing is Phase 4). These are pure functions so
// they can be unit tested directly against the spec's worked examples without
// touching the network/streaming code that calls them.

/// Everything a provider adapter can plausibly have extracted from a raw
/// usage block by the time a pass finalizes. Fields the provider does not
/// expose are left `None`; `None` here always means "not present in the
/// response", not zero (spec §2.4).
#[derive(Debug, Clone, Default)]
pub struct RawFrontierCounts {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub provider_total_tokens: Option<u64>,
    pub cached_input_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub cache_write_5m: Option<u64>,
    pub cache_write_1h: Option<u64>,
    pub reasoning_output_tokens: Option<u64>,
    pub tool_use_prompt_tokens: Option<u64>,
}

/// Identity of the pass being normalized — everything `FrontierPassUsage`
/// needs that isn't a token count.
#[derive(Debug, Clone)]
pub struct PassIdentity {
    pub usage_record_id: String,
    pub session_id: Option<String>,
    pub request_id: String,
    pub pass_index: u32,
    pub provider_id: String,
    pub api_family: String,
    pub requested_model_id: String,
    pub completed_at: String,
}

fn base_record(identity: &PassIdentity, raw_usage: Option<serde_json::Value>) -> FrontierPassUsage {
    FrontierPassUsage {
        schema_version: FRONTIER_SCHEMA_VERSION,
        usage_record_id: identity.usage_record_id.clone(),
        session_id: identity.session_id.clone(),
        request_id: identity.request_id.clone(),
        pass_index: identity.pass_index,
        provider_request_id: None,
        provider_id: identity.provider_id.clone(),
        api_family: identity.api_family.clone(),
        requested_model_id: identity.requested_model_id.clone(),
        resolved_provider_id: None,
        resolved_model_id: None,
        service_tier: None,
        region: None,
        context_pricing_tier: None,
        input: FrontierInputUsage::unknown(),
        output: FrontierOutputUsage::unknown(),
        provider_total_tokens: TokenMetric::unknown(),
        provider_total_scope: None,
        total_processed_tokens: TokenMetric::unknown(),
        reconciliation_delta_tokens: None,
        unattributed_processed_tokens: TokenMetric::not_applicable(),
        billing_quantities: Vec::new(),
        cost: FrontierPassCost::unavailable(),
        quality: UsageRecordQuality::Missing,
        completion_state: FrontierPassCompletionState::Completed,
        model_facing_payload_tokens: None,
        retired_payload_tokens: None,
        raw_usage,
        pricing_snapshot_id: None,
        completed_at: identity.completed_at.clone(),
    }
}

/// §12.4 Anthropic Messages API. `input_tokens` is NOT total input — it is
/// the ordinary (non-cache) portion. Total input is the sum of ordinary +
/// cache-read + cache-creation.
pub fn normalize_anthropic(
    identity: &PassIdentity,
    counts: &RawFrontierCounts,
    raw_usage: Option<serde_json::Value>,
) -> FrontierPassUsage {
    let mut record = base_record(identity, raw_usage);
    let profile = capability_profile(&identity.provider_id);

    let uncached = counts.input_tokens.unwrap_or(0);
    let cached = counts.cached_input_tokens.unwrap_or(0);
    let cache_write = counts.cache_write_tokens.unwrap_or(0);
    let total_input = uncached + cached + cache_write;

    let mut by_class = BTreeMap::new();
    let mut class_mismatch = false;
    if counts.cache_write_5m.is_some() || counts.cache_write_1h.is_some() {
        let five_m = counts.cache_write_5m.unwrap_or(0);
        let one_h = counts.cache_write_1h.unwrap_or(0);
        by_class.insert("anthropic:5m".to_string(), TokenMetric::reported(five_m));
        by_class.insert("anthropic:1h".to_string(), TokenMetric::reported(one_h));
        if five_m + one_h != cache_write {
            class_mismatch = true;
        }
    }

    record.input = FrontierInputUsage {
        total_input_tokens: TokenMetric::derived(total_input),
        uncached_input_tokens: TokenMetric::reported(uncached),
        cached_input_tokens: counts
            .cached_input_tokens
            .map(TokenMetric::reported)
            .unwrap_or_else(|| profile.cache_read.absent_metric()),
        cache_write_tokens: counts
            .cache_write_tokens
            .map(TokenMetric::reported)
            .unwrap_or_else(|| profile.cache_write.absent_metric()),
        unclassified_input_tokens: TokenMetric::derived(0),
        tool_use_prompt_tokens: profile.tool_use_prompt.absent_metric(),
        cache_write_tokens_by_class: by_class,
    };

    let total_output = counts.output_tokens;
    record.output = FrontierOutputUsage {
        total_output_tokens: total_output
            .map(TokenMetric::reported)
            .unwrap_or_else(TokenMetric::unknown),
        visible_output_tokens: TokenMetric::unknown(),
        reasoning_output_tokens: profile.reasoning_output.absent_metric(),
        tool_call_output_tokens: TokenMetric::unknown(),
        unclassified_output_tokens: TokenMetric::unknown(),
        component_coverage: OutputComponentCoverage::None,
    };

    record.provider_total_tokens = profile.provider_total.absent_metric();
    match total_output {
        Some(output) => {
            record.total_processed_tokens = TokenMetric::derived(total_input + output);
            record.reconciliation_delta_tokens = Some(0);
        }
        None => {
            record.total_processed_tokens = TokenMetric::missing();
            record.completion_state = FrontierPassCompletionState::MissingUsage;
        }
    }

    record.quality = if class_mismatch {
        UsageRecordQuality::Inconsistent
    } else if total_output.is_some() {
        UsageRecordQuality::Provider
    } else {
        UsageRecordQuality::Missing
    };
    if class_mismatch {
        record.cost.excluded_charges.push(
            "cache-write class breakdown did not sum to cache_creation_input_tokens".to_string(),
        );
    }

    record
}

/// §12.1/§12.3 OpenAI Chat Completions and OpenRouter (same field shape).
/// Uncached input is only derived when every applicable cache class is
/// known; otherwise the unresolved portion goes to `unclassifiedInputTokens`,
/// never to `uncachedInputTokens` (spec §2.5, §10.2).
pub fn normalize_openai_compat(
    identity: &PassIdentity,
    counts: &RawFrontierCounts,
    raw_usage: Option<serde_json::Value>,
) -> FrontierPassUsage {
    let mut record = base_record(identity, raw_usage);
    let profile = capability_profile(&identity.provider_id);

    let total_input = counts.input_tokens;
    let cached = counts.cached_input_tokens;
    let cache_write = counts.cache_write_tokens;

    let (uncached_metric, unclassified_metric) = match total_input {
        Some(total) => {
            let known_sum = cached.unwrap_or(0) + cache_write.unwrap_or(0);
            if cached.is_some() && cache_write.is_some() {
                let uncached = total.saturating_sub(known_sum);
                (TokenMetric::derived(uncached), TokenMetric::derived(0))
            } else {
                let unclassified = total.saturating_sub(known_sum);
                (TokenMetric::unknown(), TokenMetric::derived(unclassified))
            }
        }
        None => (TokenMetric::unknown(), TokenMetric::unknown()),
    };

    record.input = FrontierInputUsage {
        total_input_tokens: total_input
            .map(TokenMetric::reported)
            .unwrap_or_else(TokenMetric::unknown),
        uncached_input_tokens: uncached_metric,
        cached_input_tokens: cached
            .map(TokenMetric::reported)
            .unwrap_or_else(|| profile.cache_read.absent_metric()),
        cache_write_tokens: cache_write
            .map(TokenMetric::reported)
            .unwrap_or_else(|| profile.cache_write.absent_metric()),
        unclassified_input_tokens: unclassified_metric,
        tool_use_prompt_tokens: profile.tool_use_prompt.absent_metric(),
        cache_write_tokens_by_class: BTreeMap::new(),
    };

    let reasoning = counts.reasoning_output_tokens;
    record.output = FrontierOutputUsage {
        total_output_tokens: counts
            .output_tokens
            .map(TokenMetric::reported)
            .unwrap_or_else(TokenMetric::unknown),
        visible_output_tokens: TokenMetric::unknown(),
        reasoning_output_tokens: reasoning
            .map(TokenMetric::reported)
            .unwrap_or_else(|| profile.reasoning_output.absent_metric()),
        tool_call_output_tokens: TokenMetric::unknown(),
        unclassified_output_tokens: TokenMetric::unknown(),
        component_coverage: if reasoning.is_some() {
            OutputComponentCoverage::Partial
        } else {
            OutputComponentCoverage::None
        },
    };

    record.provider_total_tokens = counts
        .provider_total_tokens
        .map(TokenMetric::reported)
        .unwrap_or_else(|| profile.provider_total.absent_metric());

    match (counts.provider_total_tokens, total_input, counts.output_tokens) {
        (Some(provider_total), Some(input), Some(output)) => {
            record.total_processed_tokens = TokenMetric::reported(provider_total);
            record.reconciliation_delta_tokens =
                Some(provider_total as i64 - (input as i64 + output as i64));
        }
        (None, Some(input), Some(output)) => {
            record.total_processed_tokens = TokenMetric::derived(input + output);
            record.reconciliation_delta_tokens = Some(0);
        }
        _ => {
            record.total_processed_tokens = TokenMetric::missing();
            record.completion_state = FrontierPassCompletionState::MissingUsage;
        }
    }

    let negative_delta = record.reconciliation_delta_tokens.is_some_and(|d| d < 0);
    record.quality = if negative_delta {
        UsageRecordQuality::Inconsistent
    } else if total_input.is_some() && counts.output_tokens.is_some() {
        if cached.is_some() && cache_write.is_some() {
            UsageRecordQuality::Provider
        } else {
            UsageRecordQuality::Mixed
        }
    } else {
        UsageRecordQuality::Missing
    };

    record
}

/// §12.5 Google GenerateContent. `promptTokenCount` already includes cached
/// content — never add cached content on top of it. Cache write has no
/// generation-pass representation for this API (`not_applicable`).
pub fn normalize_google(
    identity: &PassIdentity,
    counts: &RawFrontierCounts,
    raw_usage: Option<serde_json::Value>,
) -> FrontierPassUsage {
    let mut record = base_record(identity, raw_usage);
    let profile = capability_profile(&identity.provider_id);

    // Google omits zero-valued usage counters rather than reporting `0`
    // (documented GenerateContent behavior). When the prompt count IS
    // present, an absent optional counter is therefore a zero-by-omission,
    // recorded as `derived` with an explanatory note — not `missing`, which
    // would false-alarm on every pass without cached content or thinking.
    let omitted_zero = || TokenMetric::derived(0).with_note("omitted by provider; Google omits zero counters");

    let initial_prompt = counts.input_tokens;
    let usage_present = initial_prompt.is_some();
    let tool_use_prompt = counts.tool_use_prompt_tokens;
    let total_input = initial_prompt.map(|p| p + tool_use_prompt.unwrap_or(0));
    let cached = counts.cached_input_tokens;

    let (uncached_metric, unclassified_metric) = match total_input {
        Some(total) => {
            let c = cached.unwrap_or(0);
            (TokenMetric::derived(total.saturating_sub(c)), TokenMetric::derived(0))
        }
        None => (TokenMetric::unknown(), TokenMetric::unknown()),
    };

    record.input = FrontierInputUsage {
        total_input_tokens: total_input
            .map(TokenMetric::derived)
            .unwrap_or_else(TokenMetric::unknown),
        uncached_input_tokens: uncached_metric,
        cached_input_tokens: cached.map(TokenMetric::reported).unwrap_or_else(|| {
            if usage_present { omitted_zero() } else { profile.cache_read.absent_metric() }
        }),
        cache_write_tokens: profile.cache_write.absent_metric(),
        unclassified_input_tokens: unclassified_metric,
        tool_use_prompt_tokens: tool_use_prompt.map(TokenMetric::reported).unwrap_or_else(|| {
            if usage_present { omitted_zero() } else { profile.tool_use_prompt.absent_metric() }
        }),
        cache_write_tokens_by_class: BTreeMap::new(),
    };

    let candidates = counts.output_tokens;
    let thoughts = counts.reasoning_output_tokens;
    let total_output = candidates.map(|c| c + thoughts.unwrap_or(0));
    record.output = FrontierOutputUsage {
        total_output_tokens: total_output
            .map(TokenMetric::derived)
            .unwrap_or_else(TokenMetric::unknown),
        visible_output_tokens: candidates
            .map(TokenMetric::reported)
            .unwrap_or_else(TokenMetric::unknown),
        reasoning_output_tokens: thoughts.map(TokenMetric::reported).unwrap_or_else(|| {
            if candidates.is_some() { omitted_zero() } else { profile.reasoning_output.absent_metric() }
        }),
        tool_call_output_tokens: TokenMetric::unknown(),
        unclassified_output_tokens: TokenMetric::derived(0),
        component_coverage: if candidates.is_some() {
            OutputComponentCoverage::Complete
        } else {
            OutputComponentCoverage::None
        },
    };

    record.provider_total_tokens = counts
        .provider_total_tokens
        .map(TokenMetric::reported)
        .unwrap_or_else(|| profile.provider_total.absent_metric());

    match (counts.provider_total_tokens, total_input, total_output) {
        (Some(provider_total), Some(input), Some(output)) => {
            record.total_processed_tokens = TokenMetric::reported(provider_total);
            record.reconciliation_delta_tokens =
                Some(provider_total as i64 - (input as i64 + output as i64));
        }
        (None, Some(input), Some(output)) => {
            record.total_processed_tokens = TokenMetric::derived(input + output);
            record.reconciliation_delta_tokens = Some(0);
        }
        _ => {
            record.total_processed_tokens = TokenMetric::missing();
            record.completion_state = FrontierPassCompletionState::MissingUsage;
        }
    }

    let negative_delta = record.reconciliation_delta_tokens.is_some_and(|d| d < 0);
    record.quality = if negative_delta {
        UsageRecordQuality::Inconsistent
    } else if total_input.is_some() && total_output.is_some() {
        // Absent cached content is a zero-by-omission (see above), so the
        // input partition is always fully classified when usage arrived.
        UsageRecordQuality::Provider
    } else {
        UsageRecordQuality::Missing
    };

    record
}

/// §12.7 total-only providers: input becomes unclassified, never uncached.
pub fn normalize_total_only(
    identity: &PassIdentity,
    counts: &RawFrontierCounts,
    raw_usage: Option<serde_json::Value>,
) -> FrontierPassUsage {
    let mut record = base_record(identity, raw_usage);

    record.input = FrontierInputUsage {
        total_input_tokens: counts
            .input_tokens
            .map(TokenMetric::reported)
            .unwrap_or_else(TokenMetric::unknown),
        uncached_input_tokens: TokenMetric::unknown(),
        cached_input_tokens: TokenMetric::unknown(),
        cache_write_tokens: TokenMetric::unknown(),
        unclassified_input_tokens: counts
            .input_tokens
            .map(TokenMetric::derived)
            .unwrap_or_else(TokenMetric::unknown),
        tool_use_prompt_tokens: TokenMetric::unknown(),
        cache_write_tokens_by_class: BTreeMap::new(),
    };
    record.output = FrontierOutputUsage {
        total_output_tokens: counts
            .output_tokens
            .map(TokenMetric::reported)
            .unwrap_or_else(TokenMetric::unknown),
        visible_output_tokens: TokenMetric::unknown(),
        reasoning_output_tokens: TokenMetric::unknown(),
        tool_call_output_tokens: TokenMetric::unknown(),
        unclassified_output_tokens: TokenMetric::unknown(),
        component_coverage: OutputComponentCoverage::None,
    };

    match (counts.input_tokens, counts.output_tokens) {
        (Some(input), Some(output)) => {
            record.total_processed_tokens = TokenMetric::derived(input + output);
            record.reconciliation_delta_tokens = Some(0);
            record.quality = UsageRecordQuality::Mixed;
        }
        _ => {
            record.total_processed_tokens = TokenMetric::missing();
            record.completion_state = FrontierPassCompletionState::MissingUsage;
            record.quality = UsageRecordQuality::Missing;
        }
    }

    record
}

// ---------------------------------------------------------------------------
// Phase 4 — pricing (spec §17). Exact decimal, never f64, for persisted cost.
// ---------------------------------------------------------------------------

/// Per-million USD rates for one provider/model, as already stored in
/// `frontier-providers.json` (`FrontierPrice` in `frontier.rs`). This is
/// deliberately the same two-and-a-half-number shape the config already
/// has — a full multi-billing-class `FrontierPricingSnapshot` (§17.2) with
/// per-cache-write-class rates would require a config schema migration this
/// phase does not make. What's priced here uses exact `Decimal` arithmetic;
/// what the config doesn't carry a rate for is left unpriced, never
/// zero-filled (spec §17.4).
#[derive(Debug, Clone)]
pub struct ProviderRateCard {
    pub input_per_million: f64,
    pub cached_input_per_million: Option<f64>,
    pub output_per_million: f64,
    pub source: String,
    pub verified: bool,
}

fn rate_per_token(per_million: f64) -> Option<Decimal> {
    let per_million = Decimal::from_str(&format!("{per_million:.10}")).ok()?;
    Some(per_million / Decimal::from(1_000_000u32))
}

fn priced_line_item(
    billing_class: FrontierBillingClass,
    quantity: u64,
    rate_per_token: Decimal,
) -> FrontierCostLineItem {
    let quantity_decimal = Decimal::from(quantity);
    let amount = quantity_decimal * rate_per_token;
    FrontierCostLineItem {
        billing_class,
        subtype: None,
        modality: None,
        quantity: quantity_decimal.to_string(),
        unit: FrontierBillingUnit::Token,
        rate_usd_per_unit: Some(rate_per_token.to_string()),
        amount_usd: Some(amount.to_string()),
        source: FrontierCostSource::Calculated,
    }
}

fn unpriced_quantity(billing_class: FrontierBillingClass, quantity: u64) -> FrontierBillingQuantity {
    FrontierBillingQuantity {
        billing_class,
        subtype: None,
        modality: None,
        quantity: Decimal::from(quantity).to_string(),
        unit: FrontierBillingUnit::Token,
        status: MetricStatus::Unsupported,
        provider_path: None,
        note: Some("no rate available in frontier-providers.json for this billing class".to_string()),
    }
}

/// Price a finalized pass against a provider rate card. Never treats an
/// unknown rate as zero (spec §17.4): uncached/cached input and output are
/// priced when both a quantity and a rate are known; cache-write is always
/// listed as unpriced because the config carries no cache-write rate yet.
/// `selected_source` is always `calculated` here — provider-reported cost
/// (e.g. OpenRouter's `usage.cost`) is not captured by the Phase 2 adapters
/// and so is out of scope for this pass.
pub fn price_pass(record: &FrontierPassUsage, rates: &ProviderRateCard) -> FrontierPassCost {
    let mut line_items = Vec::new();
    let mut unpriced_billing_items = Vec::new();
    let mut total = Decimal::ZERO;
    let mut any_priced = false;
    let mut any_unpriced_applicable = false;

    if let (Some(uncached), Some(input_rate)) =
        (record.input.uncached_input_tokens.value, rate_per_token(rates.input_per_million))
    {
        let item = priced_line_item(FrontierBillingClass::InputUncached, uncached, input_rate);
        total += Decimal::from_str(item.amount_usd.as_deref().unwrap_or("0")).unwrap_or(Decimal::ZERO);
        line_items.push(item);
        any_priced = true;
    } else if let Some(uncached) = record.input.uncached_input_tokens.value {
        // A reported/derived zero with no rate is still exactly $0 of work —
        // it must not demote the pass to "partial" (live finding: OpenRouter
        // reports cached=0, and the zero-quantity unpriced item was wrongly
        // flagging every fully-priced pass as partial).
        if uncached > 0 {
            unpriced_billing_items.push(unpriced_quantity(FrontierBillingClass::InputUncached, uncached));
            any_unpriced_applicable = true;
        }
    }

    if let (Some(cached), Some(cached_per_million)) =
        (record.input.cached_input_tokens.value, rates.cached_input_per_million)
    {
        if let Some(cached_rate) = rate_per_token(cached_per_million) {
            let item = priced_line_item(FrontierBillingClass::InputCacheRead, cached, cached_rate);
            total +=
                Decimal::from_str(item.amount_usd.as_deref().unwrap_or("0")).unwrap_or(Decimal::ZERO);
            line_items.push(item);
            any_priced = true;
        }
    } else if let Some(cached) = record.input.cached_input_tokens.value {
        if cached > 0 {
            unpriced_billing_items.push(unpriced_quantity(FrontierBillingClass::InputCacheRead, cached));
            any_unpriced_applicable = true;
        }
    }

    // Cache-write has no rate in the current config schema (baseline gap:
    // `frontier-providers.json` carries input/cached-input/output only).
    if let Some(write) = record.input.cache_write_tokens.value {
        if write > 0 {
            unpriced_billing_items.push(unpriced_quantity(FrontierBillingClass::InputCacheWrite, write));
            any_unpriced_applicable = true;
        }
    }

    if let (Some(output), Some(output_rate)) =
        (record.output.total_output_tokens.value, rate_per_token(rates.output_per_million))
    {
        let item = priced_line_item(FrontierBillingClass::Output, output, output_rate);
        total += Decimal::from_str(item.amount_usd.as_deref().unwrap_or("0")).unwrap_or(Decimal::ZERO);
        line_items.push(item);
        any_priced = true;
    } else if let Some(output) = record.output.total_output_tokens.value {
        if output > 0 {
            unpriced_billing_items.push(unpriced_quantity(FrontierBillingClass::Output, output));
            any_unpriced_applicable = true;
        }
    }

    let status = if any_priced && !any_unpriced_applicable {
        FrontierCostStatus::Complete
    } else if any_priced {
        FrontierCostStatus::Partial
    } else {
        FrontierCostStatus::Unavailable
    };

    let calculated_cost_usd = if any_priced { Some(total.to_string()) } else { None };
    FrontierPassCost {
        provider_reported_cost_usd: None,
        provider_reported_cost_raw: None,
        calculated_inference_cost_usd: calculated_cost_usd.clone(),
        selected_cost_usd: calculated_cost_usd,
        selected_source: if any_priced {
            FrontierCostSelectedSource::Calculated
        } else {
            FrontierCostSelectedSource::None
        },
        status,
        line_items,
        unpriced_billing_items,
        excluded_charges: if !rates.verified {
            vec![format!("pricing source '{}' is unverified", rates.source)]
        } else {
            Vec::new()
        },
    }
}

// ---------------------------------------------------------------------------
// §17.2 — immutable pricing snapshots.
// ---------------------------------------------------------------------------

pub const PRICING_SNAPSHOT_SCHEMA_VERSION: u32 = 1;
const PRICING_SNAPSHOT_FILE: &str = "frontier-pricing-snapshots-v1.jsonl";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierPricingRate {
    pub billing_class: FrontierBillingClass,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtype: Option<String>,
    pub unit: FrontierBillingUnit,
    pub price_usd_per_unit: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierPricingSnapshot {
    pub schema_version: u32,
    pub pricing_snapshot_id: String,
    pub provider_id: String,
    pub api_family: String,
    pub requested_model_id: String,
    pub captured_at: String,
    pub source: String,
    pub verified: bool,
    pub rates: Vec<FrontierPricingRate>,
}

/// Build an immutable snapshot from the config rate card. The id is a
/// content hash over the PRICE-DETERMINING dimensions only (provider, model,
/// rates, source) — deliberately excluding `captured_at`, so the same rates
/// re-observed later dedup to the same snapshot instead of multiplying.
pub fn pricing_snapshot_from_rate_card(
    provider_id: &str,
    api_family: &str,
    requested_model_id: &str,
    rates: &ProviderRateCard,
    captured_at: &str,
) -> FrontierPricingSnapshot {
    let mut rate_rows = Vec::new();
    if let Some(rate) = rate_per_token(rates.input_per_million) {
        rate_rows.push(FrontierPricingRate {
            billing_class: FrontierBillingClass::InputUncached,
            subtype: None,
            unit: FrontierBillingUnit::Token,
            price_usd_per_unit: rate.to_string(),
        });
    }
    if let Some(rate) = rates.cached_input_per_million.and_then(rate_per_token) {
        rate_rows.push(FrontierPricingRate {
            billing_class: FrontierBillingClass::InputCacheRead,
            subtype: None,
            unit: FrontierBillingUnit::Token,
            price_usd_per_unit: rate.to_string(),
        });
    }
    if let Some(rate) = rate_per_token(rates.output_per_million) {
        rate_rows.push(FrontierPricingRate {
            billing_class: FrontierBillingClass::Output,
            subtype: None,
            unit: FrontierBillingUnit::Token,
            price_usd_per_unit: rate.to_string(),
        });
    }

    let mut hasher = <sha2::Sha256 as sha2::Digest>::new();
    sha2::Digest::update(&mut hasher, provider_id.as_bytes());
    sha2::Digest::update(&mut hasher, requested_model_id.as_bytes());
    sha2::Digest::update(&mut hasher, rates.source.as_bytes());
    for row in &rate_rows {
        sha2::Digest::update(&mut hasher, format!("{:?}:{}", row.billing_class, row.price_usd_per_unit).as_bytes());
    }
    let digest = sha2::Digest::finalize(hasher);
    let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();

    FrontierPricingSnapshot {
        schema_version: PRICING_SNAPSHOT_SCHEMA_VERSION,
        pricing_snapshot_id: format!("ps-{hex}"),
        provider_id: provider_id.to_string(),
        api_family: api_family.to_string(),
        requested_model_id: requested_model_id.to_string(),
        captured_at: captured_at.to_string(),
        source: rates.source.clone(),
        verified: rates.verified,
        rates: rate_rows,
    }
}

/// Append-only snapshot store under `config/`, deduplicated by snapshot id.
/// Historical stability (§17.7): existing lines are never rewritten.
pub fn persist_pricing_snapshot(
    paths: &CodeDwellerPaths,
    snapshot: &FrontierPricingSnapshot,
) -> io::Result<()> {
    let path = paths.config.join(PRICING_SNAPSHOT_FILE);
    if let Ok(existing) = fs::read_to_string(&path) {
        let already_stored = existing.lines().any(|line| {
            serde_json::from_str::<FrontierPricingSnapshot>(line)
                .map(|s| s.pricing_snapshot_id == snapshot.pricing_snapshot_id)
                .unwrap_or(false)
        });
        if already_stored {
            return Ok(());
        }
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut line = serde_json::to_string(snapshot)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    line.push('\n');
    let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
    file.write_all(line.as_bytes())?;
    file.flush()?;
    Ok(())
}

/// §2.8/§17.4 — apply a provider-reported finalized cost to an
/// already-priced pass cost. The provider figure becomes the selected cost;
/// Code Dweller's calculated figure is retained for audit comparison, never
/// overwritten. Callers gate on the route's capability profile
/// (`provider_cost: Supported`) before trusting the value as USD.
pub fn select_provider_reported_cost(cost: &mut FrontierPassCost, provider_cost_usd: f64) {
    // f64 arrives from provider JSON; render through Decimal at fixed
    // precision so the persisted value is a decimal string, not float bits.
    let decimal = Decimal::from_str(&format!("{provider_cost_usd:.10}")).unwrap_or(Decimal::ZERO);
    let rendered = decimal.to_string();
    cost.provider_reported_cost_usd = Some(rendered.clone());
    cost.provider_reported_cost_raw = Some(ProviderReportedCostRaw {
        amount: rendered.clone(),
        currency_or_unit: "usd-credits".to_string(),
    });
    cost.selected_cost_usd = Some(rendered);
    cost.selected_source = FrontierCostSelectedSource::ProviderReported;
    cost.status = if cost.calculated_inference_cost_usd.is_some() {
        FrontierCostStatus::Complete
    } else {
        FrontierCostStatus::ProviderOnly
    };
}

// ---------------------------------------------------------------------------
// §18.1 — cache effectiveness rates, surfaced per finalized pass in the
// Runtime Logs execution-stream summary. The §18.2/§18.3 savings-estimate and
// experiment-metrics helpers were removed unbuilt; re-derive them from the
// spec if a consumer ever lands. No automatic prompt-shaping decision is made
// anywhere in this module (spec §4 non-goal).
// ---------------------------------------------------------------------------

/// §18.1 — input cache rates, calculated only over classified input. All
/// three rates are `None` when `totalInputTokens` is unknown or zero so a
/// caller can't accidentally read a rate as "0% cached" when it actually
/// means "no denominator available".
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CacheEffectivenessRates {
    pub cache_read_rate_of_total: Option<f64>,
    pub cache_write_rate_of_total: Option<f64>,
    pub unclassified_input_rate: Option<f64>,
}

pub fn cache_effectiveness(record: &FrontierPassUsage) -> CacheEffectivenessRates {
    let Some(total) = record.input.total_input_tokens.value.filter(|t| *t > 0) else {
        return CacheEffectivenessRates::default();
    };
    let total_f = total as f64;
    let rate_of = |metric: &TokenMetric| metric.value.map(|v| v as f64 / total_f);
    CacheEffectivenessRates {
        cache_read_rate_of_total: rate_of(&record.input.cached_input_tokens),
        cache_write_rate_of_total: rate_of(&record.input.cache_write_tokens),
        unclassified_input_rate: rate_of(&record.input.unclassified_input_tokens),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_record(usage_record_id: &str, pass_index: u32, total: u64) -> FrontierPassUsage {
        FrontierPassUsage {
            schema_version: FRONTIER_SCHEMA_VERSION,
            usage_record_id: usage_record_id.to_string(),
            session_id: Some("sess-1".to_string()),
            request_id: "req-1".to_string(),
            pass_index,
            provider_request_id: None,
            provider_id: "anthropic".to_string(),
            api_family: "anthropic-messages".to_string(),
            requested_model_id: "claude-sonnet-5".to_string(),
            resolved_provider_id: None,
            resolved_model_id: None,
            service_tier: None,
            region: None,
            context_pricing_tier: None,
            input: FrontierInputUsage::unknown(),
            output: FrontierOutputUsage::unknown(),
            provider_total_tokens: TokenMetric::unknown(),
            provider_total_scope: None,
            total_processed_tokens: TokenMetric::reported(total),
            reconciliation_delta_tokens: None,
            unattributed_processed_tokens: TokenMetric::not_applicable(),
            billing_quantities: Vec::new(),
            cost: FrontierPassCost::unavailable(),
            quality: UsageRecordQuality::Provider,
            completion_state: FrontierPassCompletionState::Completed,
            model_facing_payload_tokens: None,
            retired_payload_tokens: None,
            raw_usage: None,
            pricing_snapshot_id: None,
            completed_at: "2026-07-19T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn ledger_idempotency_and_crash_recovery() {
        let dir = std::env::temp_dir().join(format!("cd-frontier-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let paths = CodeDwellerPaths {
            data_root: dir.clone(),
            source: "test".to_string(),
            source_root: dir.clone(),
            sessions: dir.clone(),
            models: dir.clone(),
            memory: dir.clone(),
            knowledge: dir.clone(),
            skills: dir.clone(),
            commands: dir.join("commands"),
            plugins: dir.join("plugins"),
            plugins_data: dir.join("plugins-data"),
            builtin_skills: Vec::new(),
            snapshots: dir.clone(),
            logs: dir.clone(),
            config: dir.clone(),
            boot: dir.clone(),
            cavemen: dir.clone(),
            cache: dir.clone(),
            pulse: dir.clone(),
            tasks: dir.clone(),
            souls: dir.clone(),
            the_cave: dir.clone(),
        };

        let session_id = "sess-1";
        let r1 = sample_record("usage-1", 0, 100);
        let r2 = sample_record("usage-2", 1, 200);
        append_pass(&paths, session_id, &r1).unwrap();
        append_pass(&paths, session_id, &r2).unwrap();
        // Duplicate append of the same usageRecordId must not double-count.
        append_pass(&paths, session_id, &r1).unwrap();

        let path = ledger_path(&paths, session_id).unwrap();
        let mut raw = fs::read_to_string(&path).unwrap();
        // Simulate a crash mid-write: truncate the file partway through the
        // final (duplicate) line, leaving an incomplete trailing JSON line.
        raw.truncate(raw.len() - 5);
        fs::write(&path, raw).unwrap();

        let loaded = load_ledger(&paths, session_id).unwrap();
        assert!(loaded.recovered_truncated_line);
        assert_eq!(loaded.records.len(), 2);

        let projection = rebuild_projection(&loaded.records);
        assert_eq!(projection.total_processed_tokens, 300);
        assert_eq!(projection.provider_pass_count, 2);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn later_authoritative_record_replaces_estimate_for_same_usage_id() {
        let dir = std::env::temp_dir().join(format!("cd-frontier-replace-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let paths = CodeDwellerPaths {
            data_root: dir.clone(),
            source: "test".to_string(),
            source_root: dir.clone(),
            sessions: dir.clone(),
            models: dir.clone(),
            memory: dir.clone(),
            knowledge: dir.clone(),
            skills: dir.clone(),
            commands: dir.join("commands"),
            plugins: dir.join("plugins"),
            plugins_data: dir.join("plugins-data"),
            builtin_skills: Vec::new(),
            snapshots: dir.clone(),
            logs: dir.clone(),
            config: dir.clone(),
            boot: dir.clone(),
            cavemen: dir.clone(),
            cache: dir.clone(),
            pulse: dir.clone(),
            tasks: dir.clone(),
            souls: dir.clone(),
            the_cave: dir.clone(),
        };

        let session_id = "sess-1";
        let mut estimate = sample_record("usage:req-1:0", 0, 75);
        estimate.total_processed_tokens = TokenMetric {
            value: Some(75),
            status: MetricStatus::Estimated,
            provider_path: None,
            note: Some("provider did not return terminal usage".to_string()),
        };
        estimate.quality = UsageRecordQuality::Estimated;
        estimate.completion_state = FrontierPassCompletionState::EstimatedWithoutUsage;

        let authoritative = sample_record("usage:req-1:0", 0, 120);
        append_pass(&paths, session_id, &estimate).unwrap();
        append_pass(&paths, session_id, &authoritative).unwrap();

        let loaded = load_ledger(&paths, session_id).unwrap();
        assert_eq!(loaded.records.len(), 1);
        assert_eq!(loaded.records[0].quality, UsageRecordQuality::Provider);
        assert_eq!(loaded.records[0].completion_state, FrontierPassCompletionState::Completed);
        assert_eq!(loaded.records[0].total_processed_tokens.value, Some(120));

        let projection = rebuild_projection(&loaded.records);
        assert_eq!(projection.total_processed_tokens, 120);
        assert_eq!(projection.estimated_processed_tokens, 0);
        assert_eq!(projection.provider_pass_count, 1);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn estimated_pass_without_usage_is_explicitly_non_authoritative() {
        let record = estimate_pass_without_usage(
            &identity("req-estimated"),
            1_200,
            75,
            FrontierPassCompletionState::FailedWithoutUsage,
            "transport ended after provider send",
        );

        assert_eq!(record.quality, UsageRecordQuality::Estimated);
        assert_eq!(record.completion_state, FrontierPassCompletionState::FailedWithoutUsage);
        assert_eq!(record.input.total_input_tokens.value, Some(1_200));
        assert_eq!(record.input.total_input_tokens.status, MetricStatus::Estimated);
        assert_eq!(record.output.total_output_tokens.value, Some(75));
        assert_eq!(record.output.total_output_tokens.status, MetricStatus::Estimated);
        assert_eq!(record.total_processed_tokens.value, Some(1_275));
        assert_eq!(record.total_processed_tokens.status, MetricStatus::Estimated);
        assert_eq!(record.cost.selected_source, FrontierCostSelectedSource::None);
        assert_eq!(record.cost.selected_cost_usd, None);
        assert!(record.raw_usage.is_none());
    }

    #[test]
    fn repeated_finalization_record_does_not_double_count_ledger_projection() {
        let dir = std::env::temp_dir().join(format!("cd-frontier-dedupe-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let paths = CodeDwellerPaths {
            data_root: dir.clone(),
            source: "test".to_string(),
            source_root: dir.clone(),
            sessions: dir.clone(),
            models: dir.clone(),
            memory: dir.clone(),
            knowledge: dir.clone(),
            skills: dir.clone(),
            commands: dir.join("commands"),
            plugins: dir.join("plugins"),
            plugins_data: dir.join("plugins-data"),
            builtin_skills: Vec::new(),
            snapshots: dir.clone(),
            logs: dir.clone(),
            config: dir.clone(),
            boot: dir.clone(),
            cavemen: dir.clone(),
            cache: dir.clone(),
            pulse: dir.clone(),
            tasks: dir.clone(),
            souls: dir.clone(),
            the_cave: dir.clone(),
        };
        let record = sample_record("usage:req-dedupe:0", 0, 123);
        append_pass(&paths, "sess-1", &record).unwrap();
        append_pass(&paths, "sess-1", &record).unwrap();

        let loaded = load_ledger(&paths, "sess-1").unwrap();
        assert_eq!(loaded.records.len(), 1);
        let projection = rebuild_projection(&loaded.records);
        assert_eq!(projection.total_processed_tokens, 123);
        assert_eq!(projection.provider_pass_count, 1);

        fs::remove_dir_all(&dir).ok();
    }

    fn identity(request_id: &str) -> PassIdentity {
        identity_for(request_id, "test-provider")
    }

    fn identity_for(request_id: &str, provider_id: &str) -> PassIdentity {
        PassIdentity {
            usage_record_id: format!("usage:{request_id}:0"),
            session_id: Some("sess-1".to_string()),
            request_id: request_id.to_string(),
            pass_index: 0,
            provider_id: provider_id.to_string(),
            api_family: "test-family".to_string(),
            requested_model_id: "test-model".to_string(),
            completed_at: "2026-07-19T00:00:00Z".to_string(),
        }
    }

    // Spec §23.6/§23.7 — Anthropic total input = ordinary + cache read + cache
    // creation, and 5m/1h cache writes become separate billing-adjacent classes.
    #[test]
    fn anthropic_total_input_and_cache_write_classes() {
        let counts = RawFrontierCounts {
            input_tokens: Some(1_000),
            output_tokens: Some(500),
            cached_input_tokens: Some(6_000),
            cache_write_tokens: Some(1_000),
            cache_write_5m: Some(800),
            cache_write_1h: Some(200),
            ..Default::default()
        };
        let record = normalize_anthropic(&identity("req-anthropic"), &counts, None);

        assert_eq!(record.input.total_input_tokens.value, Some(8_000));
        assert_eq!(record.input.total_input_tokens.status, MetricStatus::Derived);
        assert_eq!(record.input.uncached_input_tokens.value, Some(1_000));
        assert_eq!(record.input.cached_input_tokens.value, Some(6_000));
        assert_eq!(record.input.cache_write_tokens.value, Some(1_000));
        assert_eq!(
            record.input.cache_write_tokens_by_class.get("anthropic:5m").unwrap().value,
            Some(800)
        );
        assert_eq!(
            record.input.cache_write_tokens_by_class.get("anthropic:1h").unwrap().value,
            Some(200)
        );
        assert_eq!(record.quality, UsageRecordQuality::Provider);
        assert_eq!(record.total_processed_tokens.value, Some(8_500));
    }

    // A mismatched 5m/1h split against the top-level cache-write total must be
    // flagged inconsistent, not silently accepted (spec §12.4).
    #[test]
    fn anthropic_cache_write_class_mismatch_marks_inconsistent() {
        let counts = RawFrontierCounts {
            input_tokens: Some(1_000),
            output_tokens: Some(500),
            cached_input_tokens: Some(0),
            cache_write_tokens: Some(1_000),
            cache_write_5m: Some(400),
            cache_write_1h: Some(400),
            ..Default::default()
        };
        let record = normalize_anthropic(&identity("req-mismatch"), &counts, None);
        assert_eq!(record.quality, UsageRecordQuality::Inconsistent);
    }

    // Spec §23.2/§23.4 — OpenAI uncached input is derived only when every
    // applicable cache class is known; otherwise the remainder is
    // unclassified, never uncached.
    #[test]
    fn openai_partial_cache_info_goes_unclassified_not_uncached() {
        let counts = RawFrontierCounts {
            input_tokens: Some(10_000),
            output_tokens: Some(200),
            cached_input_tokens: Some(6_000),
            // cache_write_tokens deliberately omitted (unknown).
            ..Default::default()
        };
        let record = normalize_openai_compat(&identity("req-openai-partial"), &counts, None);

        assert_eq!(record.input.uncached_input_tokens.status, MetricStatus::Unknown);
        assert_eq!(record.input.uncached_input_tokens.value, None);
        assert_eq!(record.input.unclassified_input_tokens.value, Some(4_000));
        assert_eq!(record.quality, UsageRecordQuality::Mixed);
    }

    // Full cache knowledge -> exact derived partition, quality "provider".
    #[test]
    fn openai_full_cache_info_derives_uncached_exactly() {
        let counts = RawFrontierCounts {
            input_tokens: Some(10_000),
            output_tokens: Some(200),
            cached_input_tokens: Some(6_000),
            cache_write_tokens: Some(1_000),
            provider_total_tokens: Some(10_200),
            ..Default::default()
        };
        let record = normalize_openai_compat(&identity("req-openai-full"), &counts, None);

        assert_eq!(record.input.uncached_input_tokens.value, Some(3_000));
        assert_eq!(record.input.unclassified_input_tokens.value, Some(0));
        assert_eq!(record.quality, UsageRecordQuality::Provider);
        assert_eq!(record.total_processed_tokens.value, Some(10_200));
        assert_eq!(record.reconciliation_delta_tokens, Some(0));
    }

    // Spec §23.8/§23.9 — Google never adds cached content on top of
    // promptTokenCount, and toolUsePromptTokenCount is accounted separately.
    #[test]
    fn google_does_not_double_count_cached_content_and_keeps_tool_use_prompt() {
        let counts = RawFrontierCounts {
            input_tokens: Some(5_000), // promptTokenCount (already includes cached)
            output_tokens: Some(300),  // candidatesTokenCount
            cached_input_tokens: Some(4_500),
            tool_use_prompt_tokens: Some(200),
            reasoning_output_tokens: Some(50), // thoughtsTokenCount
            provider_total_tokens: Some(5_550),
            ..Default::default()
        };
        let record = normalize_google(&identity_for("req-google", "google"), &counts, None);

        // totalInput = promptTokenCount + toolUsePromptTokenCount, cached NOT added again.
        assert_eq!(record.input.total_input_tokens.value, Some(5_200));
        assert_eq!(record.input.uncached_input_tokens.value, Some(700));
        assert_eq!(record.input.tool_use_prompt_tokens.value, Some(200));
        assert_eq!(record.input.cache_write_tokens.status, MetricStatus::NotApplicable);

        // totalOutput = candidatesTokenCount + thoughtsTokenCount.
        assert_eq!(record.output.total_output_tokens.value, Some(350));

        // Spec §23.10 — totalTokenCount owns total processed tokens; mismatch retained as delta.
        assert_eq!(record.total_processed_tokens.value, Some(5_550));
        assert_eq!(record.reconciliation_delta_tokens, Some(5_550 - (5_200 + 350)));
    }

    // Spec §23.2 — a total-only provider must classify input as unclassified,
    // never as uncached.
    #[test]
    fn total_only_provider_input_becomes_unclassified() {
        let counts = RawFrontierCounts {
            input_tokens: Some(2_000),
            output_tokens: Some(100),
            ..Default::default()
        };
        let record = normalize_total_only(&identity("req-total-only"), &counts, None);

        assert_eq!(record.input.uncached_input_tokens.status, MetricStatus::Unknown);
        assert_eq!(record.input.unclassified_input_tokens.value, Some(2_000));
        assert_eq!(record.total_processed_tokens.value, Some(2_100));
    }

    // §17.2/§17.7 — snapshot ids are content-addressed over the rates (not
    // capture time), so re-observing identical rates dedups to one stored
    // snapshot, while a rate change mints a new id.
    #[test]
    fn pricing_snapshot_id_is_stable_and_persist_dedups() {
        let rates = ProviderRateCard {
            input_per_million: 3.0,
            cached_input_per_million: Some(0.3),
            output_per_million: 15.0,
            source: "config".to_string(),
            verified: true,
        };
        let a = pricing_snapshot_from_rate_card("openrouter", "openrouter-chat-completions", "kimi-k3", &rates, "t0");
        let b = pricing_snapshot_from_rate_card("openrouter", "openrouter-chat-completions", "kimi-k3", &rates, "t1-later");
        assert_eq!(a.pricing_snapshot_id, b.pricing_snapshot_id);

        let changed = ProviderRateCard { output_per_million: 16.0, ..rates.clone() };
        let c = pricing_snapshot_from_rate_card("openrouter", "openrouter-chat-completions", "kimi-k3", &changed, "t0");
        assert_ne!(a.pricing_snapshot_id, c.pricing_snapshot_id);

        let dir = std::env::temp_dir().join(format!("cd-snapshot-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let paths = CodeDwellerPaths {
            data_root: dir.clone(),
            source: "test".to_string(),
            source_root: dir.clone(),
            sessions: dir.clone(),
            models: dir.clone(),
            memory: dir.clone(),
            knowledge: dir.clone(),
            skills: dir.clone(),
            commands: dir.join("commands"),
            plugins: dir.join("plugins"),
            plugins_data: dir.join("plugins-data"),
            builtin_skills: Vec::new(),
            snapshots: dir.clone(),
            logs: dir.clone(),
            config: dir.clone(),
            boot: dir.clone(),
            cavemen: dir.clone(),
            cache: dir.clone(),
            pulse: dir.clone(),
            tasks: dir.clone(),
            souls: dir.clone(),
            the_cave: dir.clone(),
        };
        persist_pricing_snapshot(&paths, &a).unwrap();
        persist_pricing_snapshot(&paths, &b).unwrap(); // same id — dedup
        persist_pricing_snapshot(&paths, &c).unwrap();
        let stored = fs::read_to_string(dir.join(PRICING_SNAPSHOT_FILE)).unwrap();
        assert_eq!(stored.lines().count(), 2);
        fs::remove_dir_all(&dir).ok();
    }

    // §2.8/§23.5 — provider-reported cost becomes the selected cost while
    // the calculated figure is retained for audit comparison.
    #[test]
    fn provider_reported_cost_outranks_calculated_but_keeps_comparison() {
        let counts = RawFrontierCounts {
            input_tokens: Some(1_000_000),
            output_tokens: Some(1_000_000),
            cached_input_tokens: Some(0),
            cache_write_tokens: Some(0),
            ..Default::default()
        };
        let record = normalize_openai_compat(&identity_for("req-orc", "openrouter"), &counts, None);
        let rates = ProviderRateCard {
            input_per_million: 3.0,
            cached_input_per_million: Some(0.3),
            output_per_million: 15.0,
            source: "config".to_string(),
            verified: true,
        };
        let mut cost = price_pass(&record, &rates);
        assert_eq!(cost.selected_source, FrontierCostSelectedSource::Calculated);

        select_provider_reported_cost(&mut cost, 0.0286650000);
        assert_eq!(cost.selected_source, FrontierCostSelectedSource::ProviderReported);
        assert_eq!(cost.selected_cost_usd.as_deref(), Some("0.0286650000"));
        // Calculated comparison figure survives, un-overwritten.
        assert!(cost.calculated_inference_cost_usd.is_some());
        assert_eq!(cost.status, FrontierCostStatus::Complete);

        // With no calculated figure at all, status is provider_only.
        let mut bare = FrontierPassCost::unavailable();
        select_provider_reported_cost(&mut bare, 0.01);
        assert_eq!(bare.status, FrontierCostStatus::ProviderOnly);
    }

    // §11 — capability profiles decide what an ABSENT field means per route:
    // Anthropic omitting cache fields is `missing` (route exposes them);
    // OpenRouter omitting cache-read is `unknown` (upstream-model dependent);
    // an unlisted provider is `unknown` across the board.
    #[test]
    fn claude_subscription_classifies_as_anthropic() {
        // Subscription passes are the same Messages protocol; classifying them
        // through the unknown-provider default would mark real cache reads
        // unsupported and grade every pass as missing data.
        let subscription = capability_profile("claude-subscription");
        let api_key = capability_profile("anthropic");
        assert_eq!(subscription.cache_read, api_key.cache_read);
        assert_eq!(subscription.cache_write, api_key.cache_write);
        assert_eq!(subscription.provider_total, api_key.provider_total);
        assert_eq!(subscription.provider_cost, api_key.provider_cost);
    }

    #[test]
    fn capability_profiles_classify_absent_fields_per_route() {
        let counts = RawFrontierCounts {
            input_tokens: Some(100),
            output_tokens: Some(10),
            ..Default::default()
        };

        let anthropic = normalize_anthropic(&identity_for("req-a", "anthropic"), &counts, None);
        assert_eq!(anthropic.input.cached_input_tokens.status, MetricStatus::Missing);
        assert_eq!(anthropic.output.reasoning_output_tokens.status, MetricStatus::Unsupported);
        assert_eq!(anthropic.provider_total_tokens.status, MetricStatus::Unsupported);

        let openrouter = normalize_openai_compat(&identity_for("req-o", "openrouter"), &counts, None);
        assert_eq!(openrouter.input.cached_input_tokens.status, MetricStatus::Unknown);
        // OpenRouter's request-level total is documented — absent means missing.
        assert_eq!(openrouter.provider_total_tokens.status, MetricStatus::Missing);

        let unlisted = normalize_openai_compat(&identity_for("req-x", "someone-new"), &counts, None);
        assert_eq!(unlisted.input.cached_input_tokens.status, MetricStatus::Unknown);
        assert_eq!(unlisted.provider_total_tokens.status, MetricStatus::Unknown);

        // Google zero-by-omission: absent cached/thoughts with usage present
        // become derived zeros, keeping the partition classified.
        let google = normalize_google(&identity_for("req-g", "google"), &counts, None);
        assert_eq!(google.input.cached_input_tokens.value, Some(0));
        assert_eq!(google.input.cached_input_tokens.status, MetricStatus::Derived);
        assert_eq!(google.quality, UsageRecordQuality::Provider);
    }

    // Spec §23.1/§21.7-8 — no usage at all finalizes a missing record with
    // null totals rather than fabricating a zero.
    #[test]
    fn missing_usage_does_not_fabricate_zero() {
        let counts = RawFrontierCounts::default();
        let record = normalize_openai_compat(&identity("req-missing"), &counts, None);

        assert_eq!(record.total_processed_tokens.status, MetricStatus::Missing);
        assert_eq!(record.total_processed_tokens.value, None);
        assert_eq!(record.completion_state, FrontierPassCompletionState::MissingUsage);
        assert_eq!(record.quality, UsageRecordQuality::Missing);
    }

    // Spec §17.4/§23.18 — provider-reported cost preference and partial
    // calculated cost when only some billing items are priced.
    #[test]
    fn pricing_full_rate_card_prices_uncached_cached_and_output_exactly() {
        let counts = RawFrontierCounts {
            input_tokens: Some(1_000_000),
            output_tokens: Some(1_000_000),
            cached_input_tokens: Some(500_000),
            cache_write_tokens: Some(0),
            ..Default::default()
        };
        let record = normalize_anthropic(&identity("req-price"), &counts, None);
        let rates = ProviderRateCard {
            input_per_million: 3.0,
            cached_input_per_million: Some(0.3),
            output_per_million: 15.0,
            source: "verified-config".to_string(),
            verified: true,
        };
        let cost = price_pass(&record, &rates);

        // uncached 1,000,000 * $3/M + cached 500,000 * $0.3/M + output 1,000,000 * $15/M
        // = 3.00 + 0.15 + 15.00 = 18.15
        assert_eq!(cost.status, FrontierCostStatus::Complete);
        assert_eq!(cost.selected_source, FrontierCostSelectedSource::Calculated);
        assert_eq!(cost.calculated_inference_cost_usd.as_deref(), Some("18.1500000000"));
        assert!(cost.unpriced_billing_items.is_empty());
        assert!(cost.excluded_charges.is_empty());
    }

    // No cached-input rate in the config -> cache-read quantity stays
    // unpriced, status becomes partial, and the priced portion is exact.
    #[test]
    fn pricing_missing_cached_rate_yields_partial_status_not_zero() {
        let counts = RawFrontierCounts {
            input_tokens: Some(1_000_000),
            output_tokens: Some(1_000_000),
            cached_input_tokens: Some(500_000),
            cache_write_tokens: Some(0),
            ..Default::default()
        };
        let record = normalize_anthropic(&identity("req-partial-price"), &counts, None);
        let rates = ProviderRateCard {
            input_per_million: 3.0,
            cached_input_per_million: None,
            output_per_million: 15.0,
            source: "unverified-config".to_string(),
            verified: false,
        };
        let cost = price_pass(&record, &rates);

        assert_eq!(cost.status, FrontierCostStatus::Partial);
        assert_eq!(cost.calculated_inference_cost_usd.as_deref(), Some("18.0000000000"));
        assert_eq!(cost.unpriced_billing_items.len(), 1);
        assert_eq!(
            cost.unpriced_billing_items[0].billing_class,
            FrontierBillingClass::InputCacheRead
        );
        assert!(!cost.excluded_charges.is_empty());
    }

    // No rate card at all -> unavailable, never a fabricated zero cost.
    #[test]
    fn pricing_unavailable_when_no_priced_items() {
        let counts = RawFrontierCounts::default();
        // normalize_total_only leaves every metric genuinely `unknown` when no
        // counts are present; normalize_anthropic instead treats an absent
        // `input_tokens` as a reported 0 (matching Anthropic's API, which
        // always includes it), so it isn't the right fixture for "no usage
        // arrived at all".
        let record = normalize_total_only(&identity("req-no-usage"), &counts, None);
        let rates = ProviderRateCard {
            input_per_million: 3.0,
            cached_input_per_million: None,
            output_per_million: 15.0,
            source: "config".to_string(),
            verified: true,
        };
        let cost = price_pass(&record, &rates);

        assert_eq!(cost.status, FrontierCostStatus::Unavailable);
        assert_eq!(cost.selected_cost_usd, None);
        assert_eq!(cost.selected_source, FrontierCostSelectedSource::None);
    }

    // Regression from the first live run (kimi-k3 via OpenRouter,
    // 2026-07-20): provider reports cached=0/cache_write=0, config has no
    // cached rate. Every billable quantity IS priced, so status must be
    // Complete — the zero-quantity cache-read line must not demote it.
    #[test]
    fn pricing_zero_cache_quantities_do_not_demote_complete_status() {
        let counts = RawFrontierCounts {
            input_tokens: Some(7_093),
            output_tokens: Some(314),
            cached_input_tokens: Some(0),
            cache_write_tokens: Some(0),
            reasoning_output_tokens: Some(20),
            provider_total_tokens: Some(7_407),
            ..Default::default()
        };
        let record = normalize_openai_compat(&identity("req-live-shape"), &counts, None);
        let rates = ProviderRateCard {
            input_per_million: 3.0,
            cached_input_per_million: None,
            output_per_million: 15.0,
            source: "config".to_string(),
            verified: true,
        };
        let cost = price_pass(&record, &rates);
        assert_eq!(cost.status, FrontierCostStatus::Complete);
        assert!(cost.unpriced_billing_items.is_empty());
    }

    // Spec §18.1 — rates are computed only over classified input and must
    // not be reported at all when there's no trustworthy denominator.
    #[test]
    fn cache_effectiveness_rates_and_missing_denominator() {
        let counts = RawFrontierCounts {
            input_tokens: Some(1_000),
            output_tokens: Some(100),
            cached_input_tokens: Some(600),
            cache_write_tokens: Some(100),
            ..Default::default()
        };
        let record = normalize_anthropic(&identity("req-rates"), &counts, None);
        // Anthropic's `input_tokens` is only the uncached portion, so total
        // input is 1,000 (uncached) + 600 (cached) + 100 (cache write) = 1,700.
        let rates = cache_effectiveness(&record);
        assert_eq!(rates.cache_read_rate_of_total, Some(600.0 / 1_700.0));
        assert_eq!(rates.cache_write_rate_of_total, Some(100.0 / 1_700.0));

        let no_usage = normalize_total_only(&identity("req-no-total"), &RawFrontierCounts::default(), None);
        let empty_rates = cache_effectiveness(&no_usage);
        assert_eq!(empty_rates, CacheEffectivenessRates::default());
    }

}
