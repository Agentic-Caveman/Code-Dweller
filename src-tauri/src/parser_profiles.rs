use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use crate::parser_replay::{self, ReplayCorpus, ReplayReport, REPLAY_VERSION};
#[cfg(test)]
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
};
#[cfg(test)]
use std::{
    fs::File,
    io::{BufRead, BufReader},
};
use tauri::State;
use uuid::Uuid;

pub const PARSER_PROFILE_SCHEMA_VERSION: u32 = 1;
pub const PARSER_PROFILE_PREVIEW_CAP_CHARS: usize = 512;
const PROMOTION_OBSERVATION_THRESHOLD: u32 = 3;
const PROMOTION_REQUEST_THRESHOLD: usize = 2;
static STORE_WRITE_GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParserProfileIdentity {
    pub provider: String,
    pub model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_family: Option<String>,
    pub parser_version: u32,
}

impl ParserProfileIdentity {
    pub fn normalized(&self) -> Self {
        Self {
            provider: normalize_identity_part(&self.provider, "unknown_provider"),
            model_id: normalize_identity_part(&self.model_id, "unknown_model"),
            model_name: self.model_name.clone(),
            endpoint_family: self.endpoint_family.clone(),
            parser_version: self.parser_version,
        }
    }

    pub fn profile_key(&self) -> String {
        let normalized = self.normalized();
        let exact = serde_json::to_vec(&(
            &normalized.provider,
            &normalized.model_id,
            &normalized.endpoint_family,
            normalized.parser_version,
        )).expect("serializable parser identity");
        format!(
            "{}::{}::v{}::{:x}",
            profile_key_part(&normalized.provider),
            profile_key_part(&normalized.model_id),
            normalized.parser_version,
            Sha256::digest(exact)
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParserObservationType {
    ReasoningTagSeen,
    QualifiedReasoningApplied,
    ProviderReasoningFieldSeen,
    UnterminatedReasoningTag,
    ToolCallShapeSeen,
    ToolCallRepairApplied,
    MalformedToolCallSeen,
    StructuredCorrectionRequested,
    StructuredCorrectionSucceeded,
    StructuredCorrectionExhausted,
    RuntimeNormalized,
}

impl ParserObservationType {
    fn as_key(&self) -> &'static str {
        match self {
            Self::ReasoningTagSeen => "reasoning_tag_seen",
            Self::QualifiedReasoningApplied => "qualified_reasoning_applied",
            Self::ProviderReasoningFieldSeen => "provider_reasoning_field_seen",
            Self::UnterminatedReasoningTag => "unterminated_reasoning_tag",
            Self::ToolCallShapeSeen => "tool_call_shape_seen",
            Self::ToolCallRepairApplied => "tool_call_repair_applied",
            Self::MalformedToolCallSeen => "malformed_tool_call_seen",
            Self::StructuredCorrectionRequested => "structured_correction_requested",
            Self::StructuredCorrectionSucceeded => "structured_correction_succeeded",
            Self::StructuredCorrectionExhausted => "structured_correction_exhausted",
            Self::RuntimeNormalized => "runtime_normalized",
        }
    }

    fn is_contradiction(&self) -> bool {
        matches!(
            self,
            Self::StructuredCorrectionExhausted
                | Self::MalformedToolCallSeen
                | Self::UnterminatedReasoningTag
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind", content = "value")]
pub enum ParserHintKind {
    ReasoningTag { open: String, close: String },
    ProviderReasoningField(String),
    ToolCallShape(String),
    RepairPattern(String),
    MalformedPattern(String),
}

impl ParserHintKind {
    fn hint_key(&self) -> String {
        match self {
            Self::ReasoningTag { open, close } => format!("reasoning_tag:{open}:{close}"),
            Self::ProviderReasoningField(field) => format!("provider_reasoning_field:{field}"),
            Self::ToolCallShape(shape) => format!("tool_call_shape:{shape}"),
            Self::RepairPattern(pattern) => format!("repair_pattern:{pattern}"),
            Self::MalformedPattern(pattern) => format!("malformed_pattern:{pattern}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParserHintState {
    Observed,
    Candidate,
    Promoted,
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParserReasoningTagHint {
    pub open: String,
    pub close: String,
    pub state: ParserHintState,
    pub count: u32,
    pub distinct_request_count: usize,
    pub confidence: f64,
    pub contradiction_count: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParserNamedHint {
    pub value: String,
    pub state: ParserHintState,
    pub count: u32,
    pub distinct_request_count: usize,
    pub confidence: f64,
    pub contradiction_count: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParserObservationRecord {
    pub observation_id: String,
    pub profile_key: String,
    pub timestamp: String,
    pub request_id: String,
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance_id: Option<String>,
    pub observation_type: ParserObservationType,
    pub evidence_preview: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_ref: Option<String>,
    pub confidence_delta: f64,
    pub count: u32,
    pub source_component: String,
    pub redaction_state: String,
    pub hint: ParserHintKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParserObservationInput {
    pub identity: ParserProfileIdentity,
    pub request_id: String,
    pub run_id: String,
    #[serde(default)]
    pub event_id: Option<String>,
    #[serde(default)]
    pub provenance_id: Option<String>,
    pub observation_type: ParserObservationType,
    pub hint: ParserHintKind,
    pub evidence_preview: String,
    #[serde(default)]
    pub evidence_ref: Option<String>,
    pub confidence_delta: f64,
    pub source_component: String,
    pub redaction_state: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParserProfileDiagnostic {
    pub diagnostic_id: String,
    pub timestamp: String,
    pub profile_key: String,
    pub event: String,
    pub hint_key: String,
    pub source_component: String,
    pub redaction_state: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParserProfile {
    pub profile_key: String,
    pub provider: String,
    pub model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_name: Option<String>,
    pub schema_version: u32,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
    pub observation_counts: BTreeMap<String, u32>,
    pub preferred_reasoning_tags: Vec<ParserReasoningTagHint>,
    pub provider_reasoning_fields: Vec<ParserNamedHint>,
    pub tool_call_shape_hints: Vec<ParserNamedHint>,
    pub repair_pattern_counts: BTreeMap<String, u32>,
    pub malformed_pattern_counts: BTreeMap<String, u32>,
    pub confidence_by_hint: BTreeMap<String, f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_promoted_at: Option<String>,
    #[serde(default)]
    pub(crate) replay: Option<ReplayReport>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParserProfileStore {
    pub schema_version: u32,
    pub updated_at: String,
    pub profiles: BTreeMap<String, ParserProfile>,
    pub observations: Vec<ParserObservationRecord>,
    pub diagnostics: Vec<ParserProfileDiagnostic>,
}

impl Default for ParserProfileStore {
    fn default() -> Self {
        Self {
            schema_version: PARSER_PROFILE_SCHEMA_VERSION,
            updated_at: Local::now().to_rfc3339(),
            profiles: BTreeMap::new(),
            observations: Vec::new(),
            diagnostics: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParserObservationRecordResult {
    pub profile: ParserProfile,
    pub observation: ParserObservationRecord,
    pub diagnostics: Vec<ParserProfileDiagnostic>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParserProfilesList {
    pub profiles: Vec<ParserProfile>,
    pub store_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParserProfileHints {
    pub profile_key: String,
    pub enabled: bool,
    pub reasoning_tags: Vec<ParserReasoningTagHint>,
    pub provider_reasoning_fields: Vec<String>,
    pub tool_call_shape_hints: Vec<String>,
    pub executes_tool_calls: bool,
    pub requires_ws3_repair: bool,
    pub bypasses_permission: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParserProfileSetEnabledRequest {
    pub profile_key: String,
    pub enabled: bool,
}

#[tauri::command]
pub fn parser_profiles_list(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<ParserProfilesList> {
    list_parser_profiles_for_paths(&paths)
}

#[tauri::command]
pub fn parser_profiles_get(
    paths: State<'_, CodeDwellerPaths>,
    profile_key: String,
) -> CommandResult<Option<ParserProfile>> {
    get_parser_profile_for_paths(&paths, profile_key)
}

#[tauri::command]
pub fn parser_profiles_set_enabled(
    paths: State<'_, CodeDwellerPaths>,
    request: ParserProfileSetEnabledRequest,
) -> CommandResult<Option<ParserProfile>> {
    set_parser_profile_enabled_for_paths(&paths, request.profile_key, request.enabled)
}

#[tauri::command]
pub fn parser_profiles_reset(
    paths: State<'_, CodeDwellerPaths>,
    profile_key: String,
) -> CommandResult<bool> {
    reset_parser_profile_for_paths(&paths, profile_key)
}

/// Deliberate local review boundary: the renderer supplies only a profile ID,
/// never labels, a filesystem path, a promotion decision, or arbitrary hints.
#[tauri::command]
pub fn parser_profiles_qualify_replay(
    paths: State<'_, CodeDwellerPaths>,
    profile_key: String,
) -> CommandResult<ParserProfile> {
    qualify_reviewed_replay(&paths, &profile_key)
}

fn replay_path(paths: &CodeDwellerPaths, profile_key: &str) -> PathBuf {
    let name = format!("{:x}.json", Sha256::digest(profile_key.as_bytes()));
    paths.config.join("parser-replays").join(name)
}

fn qualify_reviewed_replay(paths: &CodeDwellerPaths, profile_key: &str) -> CommandResult<ParserProfile> {
    let _guard = STORE_WRITE_GATE.lock().unwrap_or_else(|e| e.into_inner());
    let mut store = read_store(paths)?;
    let err = |s: String| CommandError::ParserProfileFailed(s);
    let profile = store.profiles.get_mut(profile_key).ok_or_else(|| err("Unknown parser profile".into()))?;
    if !profile.enabled {
        return Err(err("Enable the selected parser profile before qualification.".into()));
    }
    let path = replay_path(paths, profile_key);
    let metadata = fs::symlink_metadata(&path).map_err(|_| err(format!("No reviewed replay corpus at {}", path.display())))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > 4 * 1024 * 1024 {
        return Err(err("Replay corpus must be a regular JSON file no larger than 4 MiB.".into()));
    }
    let corpus: ReplayCorpus = serde_json::from_slice(&fs::read(&path).map_err(|e| err(e.to_string()))?)
        .map_err(|e| err(format!("Invalid replay corpus: {e}")))?;
    if corpus.profile_key != profile_key {
        return Err(err("Replay corpus identity does not match the selected profile.".into()));
    }
    // A historical sanitized key is not an exact endpoint/model identity.
    if !profile_key.rsplit("::").next().is_some_and(|k| k.len() == 64 && k.bytes().all(|b| b.is_ascii_hexdigit())) {
        return Err(err("Legacy profile identity cannot qualify; collect fresh observations first.".into()));
    }
    for pair in &corpus.pairs {
        if !profile.preferred_reasoning_tags.iter().any(|h| h.open == pair.0 && h.close == pair.1
            && h.count >= PROMOTION_OBSERVATION_THRESHOLD && h.distinct_request_count >= PROMOTION_REQUEST_THRESHOLD
            && h.contradiction_count == 0) {
            return Err(err("Every replay candidate must have repeated, uncontradicted observations for this exact profile.".into()));
        }
    }
    let discovery_ids: BTreeSet<_> = store.observations.iter()
        .filter(|o| o.profile_key == profile_key).map(|o| o.request_id.as_str()).collect();
    if corpus.cases.iter().any(|c| discovery_ids.contains(c.request_id.as_str())) {
        return Err(err("Replay requests overlap the discovery observations; use held-out reviewed requests.".into()));
    }
    let report = parser_replay::qualify(&corpus).map_err(err)?;
    profile.replay = Some(report);
    profile.updated_at = Local::now().to_rfc3339();
    profile.last_promoted_at = profile.replay.as_ref().filter(|r| r.active).map(|_| profile.updated_at.clone());
    apply_replay_authority(profile);
    let result = profile.clone();
    write_store(paths, &store)?;
    Ok(result)
}

fn apply_replay_authority(profile: &mut ParserProfile) {
    let receipt = profile.replay.as_ref().filter(|r| r.active && r.qualified
        && r.version == REPLAY_VERSION && r.profile_key == profile.profile_key
        && r.case_count >= 4 && r.candidate_passed == r.case_count
        && r.improvements >= 2 && r.regressions == 0 && r.tool_changes == 0
        && r.pairs.iter().all(|(o,c)| parser_replay::valid_pair(o,c)
            && profile.preferred_reasoning_tags.iter().any(|h| &h.open == o && &h.close == c && h.contradiction_count == 0)));
    for hint in &mut profile.preferred_reasoning_tags {
        let qualified = receipt.is_some_and(|r| r.pairs.contains(&(hint.open.clone(), hint.close.clone())));
        if qualified {
            hint.state = ParserHintState::Promoted;
        } else if hint.state == ParserHintState::Promoted {
            hint.state = ParserHintState::Candidate;
        }
        hint.confidence = 0.0; // no claim of probabilistic certainty
    }
    if receipt.is_none() {
        if let Some(r) = &mut profile.replay { r.active = false; }
        profile.last_promoted_at = None;
    }
}

pub fn parser_profile_store_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join("parser-profiles.json")
}

pub fn record_parser_observation_for_paths(
    paths: &CodeDwellerPaths,
    input: ParserObservationInput,
) -> CommandResult<ParserObservationRecordResult> {
    let _guard = STORE_WRITE_GATE.lock().unwrap_or_else(|e| e.into_inner());
    let mut store = read_store(paths)?;
    let identity = input.identity.normalized();
    let profile_key = identity.profile_key();
    let now = Local::now().to_rfc3339();
    let redacted = redact_preview(&input.evidence_preview);
    let redaction_state = if redacted.redacted {
        "redacted".to_string()
    } else {
        input.redaction_state.clone()
    };
    let count = store
        .observations
        .iter()
        .filter(|observation| {
            observation.profile_key == profile_key && observation.hint == input.hint
        })
        .count() as u32
        + 1;
    let observation = ParserObservationRecord {
        observation_id: format!("parser-observation-{}", Uuid::new_v4()),
        profile_key: profile_key.clone(),
        timestamp: now.clone(),
        request_id: input.request_id.clone(),
        run_id: input.run_id.clone(),
        event_id: input.event_id.clone(),
        provenance_id: input.provenance_id.clone(),
        observation_type: input.observation_type.clone(),
        evidence_preview: redacted.preview,
        evidence_ref: input.evidence_ref.clone(),
        confidence_delta: input.confidence_delta,
        count,
        source_component: input.source_component.clone(),
        redaction_state,
        hint: input.hint.clone(),
    };
    store.observations.push(observation.clone());

    let profile = store
        .profiles
        .entry(profile_key.clone())
        .or_insert_with(|| ParserProfile::new(&identity, &profile_key, &now));
    profile.updated_at = now.clone();
    *profile
        .observation_counts
        .entry(input.observation_type.as_key().to_string())
        .or_insert(0) += 1;
    apply_hint_observation(
        profile,
        &store.observations,
        &observation,
        &mut store.diagnostics,
    );
    if observation.observation_type.is_contradiction() {
        if let Some(report) = &mut profile.replay {
            if let ParserHintKind::ReasoningTag { open, close } = &observation.hint {
                if report.pairs.contains(&(open.clone(), close.clone())) {
                    report.active = false;
                    report.reason = "Demoted after a contradictory live parser observation.".into();
                }
            }
        }
    }
    if observation.observation_type == ParserObservationType::QualifiedReasoningApplied {
        if let (Some(report), ParserHintKind::ReasoningTag { open, close }) = (&mut profile.replay, &observation.hint) {
            if report.active && report.pairs.contains(&(open.clone(), close.clone())) {
                report.live_applications = report.live_applications.saturating_add(1);
            }
        }
    }
    apply_replay_authority(profile);
    store.updated_at = now;
    let profile = store
        .profiles
        .get(&profile_key)
        .cloned()
        .expect("profile present after observation");
    let diagnostics = store
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.profile_key == profile_key)
        .cloned()
        .collect::<Vec<_>>();
    write_store(paths, &store)?;
    Ok(ParserObservationRecordResult {
        profile,
        observation,
        diagnostics,
    })
}

pub fn list_parser_profiles_for_paths(
    paths: &CodeDwellerPaths,
) -> CommandResult<ParserProfilesList> {
    let store = read_store(paths)?;
    Ok(ParserProfilesList {
        profiles: store.profiles.into_values().collect(),
        store_path: parser_profile_store_path(paths)
            .to_string_lossy()
            .to_string(),
    })
}

pub fn get_parser_profile_for_paths(
    paths: &CodeDwellerPaths,
    profile_key: String,
) -> CommandResult<Option<ParserProfile>> {
    Ok(read_store(paths)?.profiles.remove(&profile_key))
}

pub fn reset_parser_profile_for_paths(
    paths: &CodeDwellerPaths,
    profile_key: String,
) -> CommandResult<bool> {
    let _guard = STORE_WRITE_GATE.lock().unwrap_or_else(|e| e.into_inner());
    let mut store = read_store(paths)?;
    let removed = store.profiles.remove(&profile_key).is_some();
    store
        .observations
        .retain(|observation| observation.profile_key != profile_key);
    store.diagnostics.push(diagnostic(
        &profile_key,
        "profile_reset",
        "profile",
        "parser_profiles",
        "not_needed",
    ));
    write_store(paths, &store)?;
    Ok(removed)
}

pub fn set_parser_profile_enabled_for_paths(
    paths: &CodeDwellerPaths,
    profile_key: String,
    enabled: bool,
) -> CommandResult<Option<ParserProfile>> {
    let _guard = STORE_WRITE_GATE.lock().unwrap_or_else(|e| e.into_inner());
    let mut store = read_store(paths)?;
    let next = if let Some(profile) = store.profiles.get_mut(&profile_key) {
        profile.enabled = enabled;
        profile.updated_at = Local::now().to_rfc3339();
        Some(profile.clone())
    } else {
        None
    };
    store.diagnostics.push(diagnostic(
        &profile_key,
        if enabled {
            "profile_enabled"
        } else {
            "profile_disabled"
        },
        "profile",
        "parser_profiles",
        "not_needed",
    ));
    write_store(paths, &store)?;
    Ok(next)
}

pub fn parser_hints_for_paths(
    paths: &CodeDwellerPaths,
    identity: &ParserProfileIdentity,
) -> CommandResult<ParserProfileHints> {
    let profile_key = identity.profile_key();
    let Some(profile) = read_store(paths)?.profiles.remove(&profile_key) else {
        return Ok(ParserProfileHints::empty(profile_key));
    };
    if !profile.enabled {
        return Ok(ParserProfileHints::empty(profile.profile_key));
    }
    Ok(ParserProfileHints {
        profile_key: profile.profile_key,
        enabled: true,
        reasoning_tags: profile
            .preferred_reasoning_tags
            .into_iter()
            .filter(|hint| hint.state == ParserHintState::Promoted)
            .collect(),
        provider_reasoning_fields: profile
            .provider_reasoning_fields
            .into_iter()
            .filter(|hint| hint.state == ParserHintState::Promoted)
            .map(|hint| hint.value)
            .collect(),
        tool_call_shape_hints: profile
            .tool_call_shape_hints
            .into_iter()
            .filter(|hint| hint.state == ParserHintState::Promoted)
            .map(|hint| hint.value)
            .collect(),
        executes_tool_calls: false,
        requires_ws3_repair: true,
        bypasses_permission: false,
    })
}

#[cfg(test)]
pub fn learn_parser_profiles_from_logs_for_paths(
    paths: &CodeDwellerPaths,
    identity: &ParserProfileIdentity,
) -> CommandResult<ParserProfilesList> {
    if paths.logs.exists() {
        for entry in fs::read_dir(&paths.logs)
            .map_err(|error| CommandError::ParserProfileFailed(format!("read logs dir: {error}")))?
        {
            let entry = entry.map_err(|error| {
                CommandError::ParserProfileFailed(format!("read logs entry: {error}"))
            })?;
            let path = entry.path();
            if path.is_file()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("execution-") && name.ends_with(".log"))
            {
                scan_log_file_for_observations(paths, identity, path)?;
            }
        }
    }
    list_parser_profiles_for_paths(paths)
}

impl ParserProfile {
    fn new(identity: &ParserProfileIdentity, profile_key: &str, now: &str) -> Self {
        Self {
            profile_key: profile_key.to_string(),
            provider: identity.provider.clone(),
            model_id: identity.model_id.clone(),
            model_name: identity.model_name.clone(),
            schema_version: PARSER_PROFILE_SCHEMA_VERSION,
            enabled: true,
            created_at: now.to_string(),
            updated_at: now.to_string(),
            observation_counts: BTreeMap::new(),
            preferred_reasoning_tags: Vec::new(),
            provider_reasoning_fields: Vec::new(),
            tool_call_shape_hints: Vec::new(),
            repair_pattern_counts: BTreeMap::new(),
            malformed_pattern_counts: BTreeMap::new(),
            confidence_by_hint: BTreeMap::new(),
            last_promoted_at: None,
            replay: None,
        }
    }
}

impl ParserProfileHints {
    pub fn empty(profile_key: String) -> Self {
        Self {
            profile_key,
            enabled: false,
            reasoning_tags: Vec::new(),
            provider_reasoning_fields: Vec::new(),
            tool_call_shape_hints: Vec::new(),
            executes_tool_calls: false,
            requires_ws3_repair: true,
            bypasses_permission: false,
        }
    }
}

fn apply_hint_observation(
    profile: &mut ParserProfile,
    observations: &[ParserObservationRecord],
    observation: &ParserObservationRecord,
    diagnostics: &mut Vec<ParserProfileDiagnostic>,
) {
    let hint_key = observation.hint.hint_key();
    let (count, request_count, contradiction_count) =
        hint_stats(observations, &profile.profile_key, &observation.hint);
    let state = hint_state(count, request_count, contradiction_count);
    // Repetition is evidence of a pattern, not of parsing correctness.
    let confidence = 0.0;
    profile
        .confidence_by_hint
        .insert(hint_key.clone(), confidence);
    if state == ParserHintState::Candidate {
        diagnostics.push(diagnostic(
            &profile.profile_key,
            "profile_hint_candidate_created",
            &hint_key,
            &observation.source_component,
            &observation.redaction_state,
        ));
    }
    match &observation.hint {
        ParserHintKind::ReasoningTag { open, close } => {
            upsert_reasoning_hint(
                &mut profile.preferred_reasoning_tags,
                open,
                close,
                state,
                count,
                request_count,
                confidence,
                contradiction_count,
            );
        }
        ParserHintKind::ProviderReasoningField(field) => upsert_named_hint(
            &mut profile.provider_reasoning_fields,
            field,
            state,
            count,
            request_count,
            confidence,
            contradiction_count,
        ),
        ParserHintKind::ToolCallShape(shape) => upsert_named_hint(
            &mut profile.tool_call_shape_hints,
            shape,
            state,
            count,
            request_count,
            confidence,
            contradiction_count,
        ),
        ParserHintKind::RepairPattern(pattern) => {
            *profile
                .repair_pattern_counts
                .entry(pattern.clone())
                .or_insert(0) += 1;
        }
        ParserHintKind::MalformedPattern(pattern) => {
            *profile
                .malformed_pattern_counts
                .entry(pattern.clone())
                .or_insert(0) += 1;
        }
    }
}

fn hint_stats(
    observations: &[ParserObservationRecord],
    profile_key: &str,
    hint: &ParserHintKind,
) -> (u32, usize, u32) {
    let mut requests = BTreeSet::new();
    let mut count = 0_u32;
    let mut contradictions = 0_u32;
    for observation in observations
        .iter()
        .filter(|observation| observation.profile_key == profile_key && &observation.hint == hint)
    {
        count += 1;
        requests.insert(observation.request_id.clone());
        if observation.observation_type.is_contradiction() {
            contradictions += 1;
        }
    }
    (count, requests.len(), contradictions)
}

fn hint_state(count: u32, request_count: usize, contradiction_count: u32) -> ParserHintState {
    if contradiction_count > 0 {
        return ParserHintState::Observed;
    }
    if count >= PROMOTION_OBSERVATION_THRESHOLD && request_count >= PROMOTION_REQUEST_THRESHOLD {
        ParserHintState::Candidate
    } else if count >= 2 {
        ParserHintState::Candidate
    } else {
        ParserHintState::Observed
    }
}

#[allow(clippy::too_many_arguments)]
fn upsert_reasoning_hint(
    hints: &mut Vec<ParserReasoningTagHint>,
    open: &str,
    close: &str,
    state: ParserHintState,
    count: u32,
    distinct_request_count: usize,
    confidence: f64,
    contradiction_count: u32,
) {
    if let Some(hint) = hints
        .iter_mut()
        .find(|hint| hint.open == open && hint.close == close)
    {
        hint.state = state;
        hint.count = count;
        hint.distinct_request_count = distinct_request_count;
        hint.confidence = confidence;
        hint.contradiction_count = contradiction_count;
    } else {
        hints.push(ParserReasoningTagHint {
            open: open.to_string(),
            close: close.to_string(),
            state,
            count,
            distinct_request_count,
            confidence,
            contradiction_count,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn upsert_named_hint(
    hints: &mut Vec<ParserNamedHint>,
    value: &str,
    state: ParserHintState,
    count: u32,
    distinct_request_count: usize,
    confidence: f64,
    contradiction_count: u32,
) {
    if let Some(hint) = hints.iter_mut().find(|hint| hint.value == value) {
        hint.state = state;
        hint.count = count;
        hint.distinct_request_count = distinct_request_count;
        hint.confidence = confidence;
        hint.contradiction_count = contradiction_count;
    } else {
        hints.push(ParserNamedHint {
            value: value.to_string(),
            state,
            count,
            distinct_request_count,
            confidence,
            contradiction_count,
        });
    }
}

fn diagnostic(
    profile_key: &str,
    event: &str,
    hint_key: &str,
    source_component: &str,
    redaction_state: &str,
) -> ParserProfileDiagnostic {
    ParserProfileDiagnostic {
        diagnostic_id: format!("parser-profile-diagnostic-{}", Uuid::new_v4()),
        timestamp: Local::now().to_rfc3339(),
        profile_key: profile_key.to_string(),
        event: event.to_string(),
        hint_key: hint_key.to_string(),
        source_component: source_component.to_string(),
        redaction_state: redaction_state.to_string(),
    }
}

struct RedactedPreview {
    preview: String,
    redacted: bool,
}

fn redact_preview(value: &str) -> RedactedPreview {
    let lower = value.to_ascii_lowercase();
    let redacted = lower.contains("secret")
        || lower.contains("token=")
        || lower.contains("api_key")
        || lower.contains("authorization");
    let raw = if redacted { "[redacted]" } else { value };
    RedactedPreview {
        preview: raw.chars().take(PARSER_PROFILE_PREVIEW_CAP_CHARS).collect(),
        redacted,
    }
}

#[cfg(test)]
fn scan_log_file_for_observations(
    paths: &CodeDwellerPaths,
    identity: &ParserProfileIdentity,
    path: PathBuf,
) -> CommandResult<()> {
    let file = File::open(&path)
        .map_err(|error| CommandError::ParserProfileFailed(format!("open log: {error}")))?;
    let reader = BufReader::new(file);
    for line in reader.lines() {
        let Ok(line) = line else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if value.get("eventType").and_then(Value::as_str) == Some("RuntimeNormalized") {
            let _ = record_parser_observation_for_paths(
                paths,
                ParserObservationInput {
                    identity: identity.clone(),
                    request_id: value
                        .get("requestId")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown_request")
                        .to_string(),
                    run_id: value
                        .get("runId")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown_run")
                        .to_string(),
                    event_id: value
                        .get("eventId")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    provenance_id: value
                        .get("provenance")
                        .and_then(|provenance| provenance.get("provenanceId"))
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    observation_type: ParserObservationType::RuntimeNormalized,
                    hint: ParserHintKind::ProviderReasoningField("runtime_normalized".to_string()),
                    evidence_preview: line,
                    evidence_ref: Some(path.to_string_lossy().to_string()),
                    confidence_delta: 0.1,
                    source_component: "logs_index_evidence".to_string(),
                    redaction_state: "unknown".to_string(),
                },
            )?;
        }
    }
    Ok(())
}

fn read_store(paths: &CodeDwellerPaths) -> CommandResult<ParserProfileStore> {
    let path = parser_profile_store_path(paths);
    if !path.exists() {
        return Ok(ParserProfileStore::default());
    }
    let bytes = fs::read(&path).map_err(|error| {
        CommandError::ParserProfileFailed(format!("read parser profiles: {error}"))
    })?;
    let mut store: ParserProfileStore = serde_json::from_slice(&bytes).map_err(|error| {
        CommandError::ParserProfileFailed(format!("parse parser profiles: {error}"))
    })?;
    // Historical promotions were frequency-only. Keep observations but do
    // not let those promotions influence live parsing or claim verified gain.
    for profile in store.profiles.values_mut() {
        apply_replay_authority(profile);
        for hint in profile.provider_reasoning_fields.iter_mut().chain(profile.tool_call_shape_hints.iter_mut()) {
            if hint.state == ParserHintState::Promoted {
                hint.state = ParserHintState::Candidate;
            }
            hint.confidence = 0.0;
        }
        profile.confidence_by_hint.values_mut().for_each(|v| *v = 0.0);
    }
    Ok(store)
}

fn write_store(paths: &CodeDwellerPaths, store: &ParserProfileStore) -> CommandResult<()> {
    let path = parser_profile_store_path(paths);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            CommandError::ParserProfileFailed(format!("create parser profile dir: {error}"))
        })?;
    }
    let parent = path.parent().ok_or_else(|| CommandError::ParserProfileFailed("missing parser profile directory".into()))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|e| CommandError::ParserProfileFailed(format!("create temporary parser profiles: {e}")))?;
    serde_json::to_writer_pretty(temp.as_file_mut(), store)
        .map_err(|e| CommandError::SerializationFailed(e.to_string()))?;
    temp.as_file().sync_all()
        .map_err(|e| CommandError::ParserProfileFailed(format!("sync parser profiles: {e}")))?;
    temp.persist(path)
        .map_err(|e| CommandError::ParserProfileFailed(format!("publish parser profiles: {e}")))?;
    Ok(())
}

fn normalize_identity_part(value: &str, fallback: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

fn profile_key_part(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::CodeDwellerPaths;
    use std::{
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };

    fn temp_paths(label: &str) -> CodeDwellerPaths {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("cd-parser-profiles-{label}-{unique}"));
        fs::create_dir_all(root.join("config")).unwrap();
        fs::create_dir_all(root.join("logs")).unwrap();
        CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.join("project"))
    }

    fn identity(model: &str) -> ParserProfileIdentity {
        ParserProfileIdentity {
            provider: "openrouter".to_string(),
            model_id: model.to_string(),
            model_name: Some(model.to_string()),
            endpoint_family: Some("chat_completions".to_string()),
            parser_version: PARSER_PROFILE_SCHEMA_VERSION,
        }
    }

    fn observation(
        model: &str,
        request_id: &str,
        observation_type: ParserObservationType,
        hint: ParserHintKind,
        evidence: &str,
    ) -> ParserObservationInput {
        ParserObservationInput {
            identity: identity(model),
            request_id: request_id.to_string(),
            run_id: format!("run-{request_id}"),
            event_id: Some(format!("event-{request_id}")),
            provenance_id: Some(format!("prov-{request_id}")),
            observation_type,
            hint,
            evidence_preview: evidence.to_string(),
            evidence_ref: Some("logs/execution-2026-06-26.log:1".to_string()),
            confidence_delta: 1.0,
            source_component: "parser".to_string(),
            redaction_state: "not_needed".to_string(),
        }
    }

    #[test]
    fn parser_profile_key_uses_provider_and_model_id() {
        let key = identity("qwen/qwen3-coder").profile_key();

        assert!(key.contains("openrouter"));
        assert!(key.contains("qwen_qwen3-coder"));
        assert_ne!(key, identity("qwen_qwen3-coder").profile_key());
        let mut other_endpoint = identity("qwen/qwen3-coder");
        other_endpoint.endpoint_family = Some("responses".into());
        assert_ne!(key, other_endpoint.profile_key());
    }

    #[test]
    fn unknown_model_profile_does_not_gain_high_confidence_from_single_observation() {
        let paths = temp_paths("unknown");
        let mut unknown = identity("");
        unknown.provider.clear();
        let input = ParserObservationInput {
            identity: unknown,
            ..observation(
                "",
                "request-a",
                ParserObservationType::ReasoningTagSeen,
                ParserHintKind::ReasoningTag {
                    open: "<analysis>".to_string(),
                    close: "</analysis>".to_string(),
                },
                "<analysis>hidden</analysis>",
            )
        };

        let profile = record_parser_observation_for_paths(&paths, input)
            .unwrap()
            .profile;

        assert_eq!(profile.provider, "unknown_provider");
        assert_eq!(profile.model_id, "unknown_model");
        assert!(profile
            .preferred_reasoning_tags
            .iter()
            .all(|hint| hint.state != ParserHintState::Promoted));
    }

    #[test]
    fn parser_profile_observation_is_recorded_with_capped_preview() {
        let paths = temp_paths("preview");
        let long = "secret-token=abc123 ".repeat(100);

        let result = record_parser_observation_for_paths(
            &paths,
            observation(
                "model-a",
                "request-a",
                ParserObservationType::ReasoningTagSeen,
                ParserHintKind::ReasoningTag {
                    open: "<analysis>".to_string(),
                    close: "</analysis>".to_string(),
                },
                &long,
            ),
        )
        .unwrap();

        assert!(result.observation.evidence_preview.len() <= PARSER_PROFILE_PREVIEW_CAP_CHARS);
        assert_eq!(result.observation.redaction_state, "redacted");
        assert!(result.observation.evidence_preview.contains("[redacted]"));
    }

    #[test]
    fn parser_profile_store_is_local_and_repeatable() {
        let paths = temp_paths("store");
        record_parser_observation_for_paths(
            &paths,
            observation(
                "model-a",
                "request-a",
                ParserObservationType::ProviderReasoningFieldSeen,
                ParserHintKind::ProviderReasoningField("reasoning_content".to_string()),
                "reasoning field",
            ),
        )
        .unwrap();

        let profiles = list_parser_profiles_for_paths(&paths).unwrap();
        let profiles_again = list_parser_profiles_for_paths(&paths).unwrap();

        assert_eq!(profiles.profiles.len(), 1);
        assert_eq!(profiles_again.profiles.len(), 1);
        assert!(parser_profile_store_path(&paths).starts_with(&paths.config));
    }

    #[test]
    fn parser_profile_reset_removes_profile_state() {
        let paths = temp_paths("reset");
        let profile = record_parser_observation_for_paths(
            &paths,
            observation(
                "model-a",
                "request-a",
                ParserObservationType::ReasoningTagSeen,
                ParserHintKind::ReasoningTag {
                    open: "<analysis>".to_string(),
                    close: "</analysis>".to_string(),
                },
                "analysis",
            ),
        )
        .unwrap()
        .profile;

        reset_parser_profile_for_paths(&paths, profile.profile_key.clone()).unwrap();

        assert!(get_parser_profile_for_paths(&paths, profile.profile_key)
            .unwrap()
            .is_none());
    }

    #[test]
    fn parser_profile_disable_prevents_hint_application() {
        let paths = temp_paths("disable");
        promote_reasoning_hint(&paths, "model-a");
        let key = identity("model-a").profile_key();

        set_parser_profile_enabled_for_paths(&paths, key, false).unwrap();
        let hints = parser_hints_for_paths(&paths, &identity("model-a")).unwrap();

        assert!(hints.reasoning_tags.is_empty());
    }

    #[test]
    fn parser_profile_enable_does_not_apply_unqualified_hints() {
        let paths = temp_paths("enable");
        promote_reasoning_hint(&paths, "model-a");
        let key = identity("model-a").profile_key();

        set_parser_profile_enabled_for_paths(&paths, key.clone(), false).unwrap();
        set_parser_profile_enabled_for_paths(&paths, key, true).unwrap();
        let hints = parser_hints_for_paths(&paths, &identity("model-a")).unwrap();

        assert!(hints.enabled);
        assert!(hints.reasoning_tags.is_empty());
    }

    #[test]
    fn single_observation_does_not_promote_hint() {
        let paths = temp_paths("single");

        let profile = record_parser_observation_for_paths(
            &paths,
            observation(
                "model-a",
                "request-a",
                ParserObservationType::ReasoningTagSeen,
                ParserHintKind::ReasoningTag {
                    open: "<analysis>".to_string(),
                    close: "</analysis>".to_string(),
                },
                "analysis",
            ),
        )
        .unwrap()
        .profile;

        assert_eq!(
            profile.preferred_reasoning_tags[0].state,
            ParserHintState::Observed
        );
    }

    #[test]
    fn three_observations_across_two_requests_create_candidate_not_promotion() {
        let paths = temp_paths("promote");

        let profile = promote_reasoning_hint(&paths, "model-a");

        assert_eq!(
            profile.preferred_reasoning_tags[0].state,
            ParserHintState::Candidate
        );
        assert!(profile.last_promoted_at.is_none());
    }

    #[test]
    fn repeated_same_request_observations_do_not_promote_alone() {
        let paths = temp_paths("same-request");
        for _ in 0..3 {
            record_parser_observation_for_paths(
                &paths,
                observation(
                    "model-a",
                    "request-a",
                    ParserObservationType::ReasoningTagSeen,
                    ParserHintKind::ReasoningTag {
                        open: "<analysis>".to_string(),
                        close: "</analysis>".to_string(),
                    },
                    "analysis",
                ),
            )
            .unwrap();
        }

        let profile = get_parser_profile_for_paths(&paths, identity("model-a").profile_key())
            .unwrap()
            .unwrap();

        assert_ne!(
            profile.preferred_reasoning_tags[0].state,
            ParserHintState::Promoted
        );
    }

    #[test]
    fn contradictory_failures_prevent_promotion() {
        let paths = temp_paths("contradiction");
        record_parser_observation_for_paths(
            &paths,
            observation(
                "model-a",
                "request-a",
                ParserObservationType::StructuredCorrectionExhausted,
                ParserHintKind::ReasoningTag {
                    open: "<analysis>".to_string(),
                    close: "</analysis>".to_string(),
                },
                "failed after hint",
            ),
        )
        .unwrap();
        for request in ["request-a", "request-b", "request-c"] {
            record_parser_observation_for_paths(
                &paths,
                observation(
                    "model-a",
                    request,
                    ParserObservationType::ReasoningTagSeen,
                    ParserHintKind::ReasoningTag {
                        open: "<analysis>".to_string(),
                        close: "</analysis>".to_string(),
                    },
                    "analysis",
                ),
            )
            .unwrap();
        }

        let profile = get_parser_profile_for_paths(&paths, identity("model-a").profile_key())
            .unwrap()
            .unwrap();

        assert_ne!(
            profile.preferred_reasoning_tags[0].state,
            ParserHintState::Promoted
        );
    }

    #[test]
    fn candidate_hint_records_provenance() {
        let paths = temp_paths("provenance");

        let result = promote_reasoning_hint_with_result(&paths, "model-a");

        assert!(result
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.event == "profile_hint_candidate_created"));
    }

    #[test]
    fn candidate_reasoning_tag_hint_is_not_applied_even_for_matching_profile() {
        let paths = temp_paths("apply");
        promote_reasoning_hint(&paths, "model-a");

        let hints = parser_hints_for_paths(&paths, &identity("model-a")).unwrap();

        assert!(hints.reasoning_tags.is_empty());
    }

    #[test]
    fn promoted_hint_not_applied_to_different_model() {
        let paths = temp_paths("different");
        promote_reasoning_hint(&paths, "model-a");

        let hints = parser_hints_for_paths(&paths, &identity("model-b")).unwrap();

        assert!(hints.reasoning_tags.is_empty());
    }

    #[test]
    fn disabled_profile_hint_not_applied() {
        let paths = temp_paths("disabled-apply");
        promote_reasoning_hint(&paths, "model-a");
        set_parser_profile_enabled_for_paths(&paths, identity("model-a").profile_key(), false)
            .unwrap();

        assert!(parser_hints_for_paths(&paths, &identity("model-a"))
            .unwrap()
            .reasoning_tags
            .is_empty());
    }

    #[test]
    fn profile_hint_does_not_execute_ambiguous_tool_prose() {
        let paths = temp_paths("tool-prose");
        promote_tool_shape_hint(&paths, "model-a");

        let hints = parser_hints_for_paths(&paths, &identity("model-a")).unwrap();

        assert!(hints.tool_call_shape_hints.is_empty());
        assert!(!hints.executes_tool_calls);
    }

    #[test]
    fn profile_hint_does_not_bypass_ws3_repair_rules() {
        let paths = temp_paths("repair-rules");
        promote_tool_shape_hint(&paths, "model-a");
        let hints = parser_hints_for_paths(&paths, &identity("model-a")).unwrap();

        assert!(hints.requires_ws3_repair);
    }

    #[test]
    fn profile_hint_does_not_bypass_permission() {
        let paths = temp_paths("permission");
        promote_tool_shape_hint(&paths, "model-a");
        let hints = parser_hints_for_paths(&paths, &identity("model-a")).unwrap();

        assert!(!hints.bypasses_permission);
    }

    #[test]
    fn profile_observation_can_reference_runtime_event() {
        let paths = temp_paths("runtime-ref");
        let result = record_parser_observation_for_paths(
            &paths,
            observation(
                "model-a",
                "request-a",
                ParserObservationType::RuntimeNormalized,
                ParserHintKind::ProviderReasoningField("thinking".to_string()),
                "runtime normalized",
            ),
        )
        .unwrap();

        assert_eq!(
            result.observation.event_id.as_deref(),
            Some("event-request-a")
        );
    }

    #[test]
    fn profile_observation_can_reference_provenance_event() {
        let paths = temp_paths("prov-ref");
        let result = record_parser_observation_for_paths(
            &paths,
            observation(
                "model-a",
                "request-a",
                ParserObservationType::ToolCallRepairApplied,
                ParserHintKind::RepairPattern("stringified_arguments_json_object".to_string()),
                "repair applied",
            ),
        )
        .unwrap();

        assert_eq!(
            result.observation.provenance_id.as_deref(),
            Some("prov-request-a")
        );
    }

    #[test]
    fn malformed_log_evidence_does_not_crash_learning() {
        let paths = temp_paths("bad-log");
        fs::write(paths.logs.join("execution-2026-06-26.log"), "{bad json}\n").unwrap();

        let result = learn_parser_profiles_from_logs_for_paths(&paths, &identity("model-a"));

        assert!(result.is_ok());
    }

    #[test]
    fn source_logs_are_not_modified_by_profile_learning() {
        let paths = temp_paths("log-readonly");
        let log_path = paths.logs.join("execution-2026-06-26.log");
        fs::write(&log_path, "{bad json}\n").unwrap();
        let before = fs::read(&log_path).unwrap();

        let _ = learn_parser_profiles_from_logs_for_paths(&paths, &identity("model-a")).unwrap();

        assert_eq!(fs::read(&log_path).unwrap(), before);
    }

    fn promote_reasoning_hint(paths: &CodeDwellerPaths, model: &str) -> ParserProfile {
        promote_reasoning_hint_with_result(paths, model).profile
    }

    fn promote_reasoning_hint_with_result(
        paths: &CodeDwellerPaths,
        model: &str,
    ) -> ParserObservationRecordResult {
        let mut result = None;
        for request in ["request-a", "request-b", "request-a"] {
            result = Some(
                record_parser_observation_for_paths(
                    paths,
                    observation(
                        model,
                        request,
                        ParserObservationType::ReasoningTagSeen,
                        ParserHintKind::ReasoningTag {
                            open: "<analysis>".to_string(),
                            close: "</analysis>".to_string(),
                        },
                        "analysis",
                    ),
                )
                .unwrap(),
            );
        }
        result.unwrap()
    }

    fn promote_tool_shape_hint(paths: &CodeDwellerPaths, model: &str) -> ParserProfile {
        let mut profile = None;
        for request in ["request-a", "request-b", "request-a"] {
            profile = Some(
                record_parser_observation_for_paths(
                    paths,
                    observation(
                        model,
                        request,
                        ParserObservationType::ToolCallShapeSeen,
                        ParserHintKind::ToolCallShape("tool_key".to_string()),
                        r#"{"tool":"read_file","path":"Cargo.toml"}"#,
                    ),
                )
                .unwrap()
                .profile,
            );
        }
        profile.unwrap()
    }
}
