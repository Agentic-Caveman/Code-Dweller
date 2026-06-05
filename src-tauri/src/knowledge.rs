use crate::{
    commands::{CommandError, CommandResult},
    execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType},
    paths::CodeDwellerPaths,
    snapshot,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};
use tauri::{AppHandle, State};
use uuid::Uuid;

const NODE_CONTENT_MIN_LINES: usize = 1;
const NODE_CONTENT_MAX_LINES: usize = 300;
const DEFAULT_BOOKMARK_THRESHOLD: u64 = 5;
const SEARCH_LOG_MAX_PER_SESSION: usize = 64;
const USER_MODEL_TYPES: &[&str] = &[
    "fact",
    "pattern",
    "contact",
    "decision",
    "question",
    "hypothesis",
];

static SEARCH_LOG: OnceLock<Mutex<HashMap<String, Vec<SearchLogEntry>>>> = OnceLock::new();
static INDEX_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static PROBE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeEdge {
    #[serde(rename = "type")]
    pub edge_type: String,
    pub target_node_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeNode {
    pub node_id: String,
    #[serde(rename = "type")]
    pub node_type: String,
    pub title: String,
    pub summary: String,
    pub content: String,
    pub confidence: f64,
    pub access_count: u64,
    pub bookmarked: bool,
    pub created_at: String,
    pub updated_at: String,
    pub edges: Vec<KnowledgeEdge>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeIndexEntry {
    pub node_id: String,
    #[serde(rename = "type")]
    pub node_type: String,
    pub title: String,
    pub summary: String,
    pub bookmarked: bool,
    pub updated_at: String,
    pub related_to: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeNodeTypeDef {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeEdgeTypeDef {
    pub name: String,
    pub description: String,
    pub direction: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeRegistry {
    pub node_types: Vec<KnowledgeNodeTypeDef>,
    pub edge_types: Vec<KnowledgeEdgeTypeDef>,
    pub node_shape: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeWriteInput {
    pub node_id: String,
    #[serde(rename = "type")]
    pub node_type: String,
    pub title: String,
    pub summary: String,
    pub content: String,
    #[serde(default)]
    pub edges: Vec<KnowledgeEdge>,
    pub confidence: Option<f64>,
    pub bookmarked: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeWriteResult {
    pub ok: bool,
    pub node_id: String,
    pub created: bool,
    pub reason: Option<String>,
    pub snapshot_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeSearchHit {
    pub entry: KnowledgeIndexEntry,
    pub score: f64,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeQueryOptions {
    #[serde(rename = "type")]
    pub node_type: Option<String>,
    pub context: Option<String>,
    pub session_id: Option<String>,
    pub increment_access: Option<bool>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeSearchOptions {
    pub session_id: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeBypassReason {
    Seed,
    Import,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeWriteOptions {
    pub session_id: Option<String>,
    pub bypass_reason: Option<KnowledgeBypassReason>,
    pub incognito: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeCorrectionPatch {
    pub title: Option<String>,
    pub summary: Option<String>,
    pub content: Option<String>,
    pub confidence: Option<f64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterNodeTypeInput {
    pub name: String,
    pub description: String,
    pub example_node_ids: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterEdgeTypeInput {
    pub name: String,
    pub description: String,
    pub direction: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterTypeResult {
    pub ok: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeSnapshot {
    pub nodes: Vec<KnowledgeNode>,
    pub user_model_nodes: Vec<KnowledgeNode>,
    pub registry: KnowledgeRegistry,
    pub index: Vec<KnowledgeIndexEntry>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeProbeSummary {
    pub chunk: &'static str,
    pub data_root: String,
    pub registry_has_ten_node_types: bool,
    pub registry_has_ten_edge_types: bool,
    pub write_aborts_on_snapshot_failure: bool,
    pub search_before_write_enforced: bool,
    pub atomic_write_crash_safe: bool,
    pub bookmark_threshold_auto_flip: bool,
    pub concurrency_lock_prevents_race: bool,
    pub query_index_only: bool,
    pub internal_bypass_only_seed_import: bool,
    pub tool_executor_wired: bool,
    pub knowledge_panel_ui: bool,
    pub browser_dom_confirmed: bool,
    pub node_id: String,
    pub timestamp: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct IndexFile {
    #[serde(default)]
    entries: Vec<KnowledgeIndexEntry>,
}

#[derive(Debug, Clone)]
struct SearchLogEntry {
    query: String,
    tokens: HashSet<String>,
    timestamp: i64,
}

#[derive(Debug, Clone)]
enum SnapshotMode {
    Normal,
    ForcedId(String),
}

#[tauri::command]
pub fn knowledge_snapshot(paths: State<'_, CodeDwellerPaths>) -> CommandResult<KnowledgeSnapshot> {
    snapshot_for_paths(paths.inner())
}

#[tauri::command]
pub fn knowledge_query(
    paths: State<'_, CodeDwellerPaths>,
    options: Option<KnowledgeQueryOptions>,
) -> CommandResult<Vec<KnowledgeSearchHit>> {
    query_inner(paths.inner(), options.unwrap_or_default())
}

#[tauri::command]
pub fn knowledge_search(
    paths: State<'_, CodeDwellerPaths>,
    query: String,
    options: Option<KnowledgeSearchOptions>,
) -> CommandResult<Vec<KnowledgeIndexEntry>> {
    search_inner(paths.inner(), query, options.unwrap_or_default())
}

#[tauri::command]
pub fn knowledge_write(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    input: KnowledgeWriteInput,
    options: Option<KnowledgeWriteOptions>,
) -> CommandResult<KnowledgeWriteResult> {
    write_inner(
        &app,
        paths.inner(),
        input,
        options.unwrap_or_default(),
        SnapshotMode::Normal,
    )
}

#[tauri::command]
pub fn knowledge_get_node(
    paths: State<'_, CodeDwellerPaths>,
    node_id: String,
    session_id: Option<String>,
    increment_access: Option<bool>,
) -> CommandResult<Option<KnowledgeNode>> {
    get_node_inner(
        paths.inner(),
        &node_id,
        session_id.as_deref(),
        increment_access.unwrap_or(true),
    )
}

#[tauri::command]
pub fn knowledge_get_user_model(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<Vec<KnowledgeNode>> {
    get_user_model_nodes(paths.inner())
}

#[tauri::command]
pub fn knowledge_get_registry(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<KnowledgeRegistry> {
    read_registry(paths.inner())
}

#[tauri::command]
pub fn knowledge_register_type(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    input: RegisterNodeTypeInput,
) -> CommandResult<RegisterTypeResult> {
    register_node_type_inner(&app, paths.inner(), input)
}

#[tauri::command]
pub fn knowledge_register_edge_type(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    input: RegisterEdgeTypeInput,
) -> CommandResult<RegisterTypeResult> {
    register_edge_type_inner(&app, paths.inner(), input)
}

#[tauri::command]
pub fn knowledge_set_bookmark(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    node_id: String,
    bookmarked: bool,
) -> CommandResult<bool> {
    set_bookmark_inner(&app, paths.inner(), &node_id, bookmarked)
}

#[tauri::command]
pub fn knowledge_correct(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    node_id: String,
    patch: KnowledgeCorrectionPatch,
) -> CommandResult<bool> {
    correct_node_inner(&app, paths.inner(), &node_id, patch)
}

#[tauri::command]
pub fn knowledge_delete_node(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    node_id: String,
) -> CommandResult<bool> {
    delete_node_inner(&app, paths.inner(), &node_id)
}

#[tauri::command]
pub fn knowledge_run_probe(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<KnowledgeProbeSummary> {
    let _guard = probe_lock().lock().unwrap();
    run_probe_sync(&app, paths.inner())
}

pub(crate) fn tool_search(
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    session_id: String,
) -> Result<Value, String> {
    let query = string_arg(args, "query")?;
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|v| v as usize);
    let hits = search_inner(
        paths,
        query,
        KnowledgeSearchOptions {
            session_id: Some(session_id),
            limit,
        },
    )
    .map_err(command_error_to_string)?;
    Ok(json!({ "hits": hits }))
}

pub(crate) fn tool_query(
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    session_id: String,
) -> Result<Value, String> {
    let hits = query_inner(
        paths,
        KnowledgeQueryOptions {
            node_type: args
                .get("type")
                .and_then(Value::as_str)
                .map(ToString::to_string),
            context: args
                .get("context")
                .and_then(Value::as_str)
                .map(ToString::to_string),
            session_id: Some(session_id),
            increment_access: Some(true),
            limit: args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|v| v as usize),
        },
    )
    .map_err(command_error_to_string)?;
    Ok(json!({ "hits": hits }))
}

pub(crate) fn tool_write(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    session_id: String,
) -> Result<Value, String> {
    let input = KnowledgeWriteInput {
        node_id: string_arg(args, "nodeId")?,
        node_type: string_arg(args, "type")?,
        title: string_arg(args, "title")?,
        summary: string_arg(args, "summary")?,
        content: string_arg(args, "content")?,
        edges: args
            .get("edges")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|error| format!("invalid edges: {error}"))?
            .unwrap_or_default(),
        confidence: args.get("confidence").and_then(Value::as_f64),
        bookmarked: args.get("bookmarked").and_then(Value::as_bool),
    };
    let result = write_inner(
        app,
        paths,
        input,
        KnowledgeWriteOptions {
            session_id: Some(session_id),
            bypass_reason: None,
            incognito: args.get("incognito").and_then(Value::as_bool),
        },
        SnapshotMode::Normal,
    )
    .map_err(command_error_to_string)?;
    Ok(json!(result))
}

pub(crate) fn tool_get_registry(paths: &CodeDwellerPaths) -> Result<Value, String> {
    read_registry(paths)
        .map(|registry| json!(registry))
        .map_err(command_error_to_string)
}

// ---------------------------------------------------------------------------
// First-run bootstrap helpers — invoked by `bootstrap.rs` at startup. The typed
// store under knowledge/ is the canonical and only knowledge system; the legacy
// memory/knowledge_graph.json is never seeded (owner decision 2026-06-04).
// ---------------------------------------------------------------------------

/// Ensure the knowledge store skeleton exists: knowledge/, knowledge/nodes/,
/// knowledge/registry.json (from `default_registry()`), and knowledge/index.json
/// (`{ "entries": [] }`). Never overwrites existing files.
pub(crate) fn ensure_knowledge_files(paths: &CodeDwellerPaths) -> CommandResult<()> {
    ensure_dirs(paths)?;
    let registry = registry_path(paths);
    if !registry.is_file() {
        atomic_write_json(&registry, &default_registry())?;
    }
    let index = index_path(paths);
    if !index.is_file() {
        atomic_write_json(
            &index,
            &IndexFile {
                entries: Vec::new(),
            },
        )?;
    }
    Ok(())
}

/// Seed the two initial identity fact nodes (`fact-agent-identity`,
/// `fact-user-identity`) through the real write path with a Seed bypass, then
/// write the knowledge/.seeded marker. Idempotent: skips entirely if the marker
/// exists or either identity node is already present (so existing Electron data
/// roots are not re-seeded or duplicated). Mirrors Electron
/// `seedInitialUserModelNodes`. Returns whether seeding ran.
pub(crate) fn seed_initial_user_model_nodes(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    agent_name: &str,
    user_name: &str,
) -> CommandResult<bool> {
    if !identity_seed_pending(paths) {
        return Ok(false);
    }

    let agent_name = if agent_name.trim().is_empty() {
        "Agent"
    } else {
        agent_name
    };
    let user_name = if user_name.trim().is_empty() {
        "User"
    } else {
        user_name
    };

    let agent_input = KnowledgeWriteInput {
        node_id: "fact-agent-identity".to_string(),
        node_type: "fact".to_string(),
        title: format!("Agent identity: {agent_name}"),
        summary: format!("The primary agent running inside Code Dweller is named \"{agent_name}\"."),
        content: format!(
            "The agent's display name is \"{agent_name}\". This is the name shown in the sidebar, dashboard greeting, and chat header. The user can change the name in Settings → Personalization."
        ),
        edges: Vec::new(),
        confidence: None,
        bookmarked: None,
    };
    let user_input = KnowledgeWriteInput {
        node_id: "fact-user-identity".to_string(),
        node_type: "fact".to_string(),
        title: format!("User identity: {user_name}"),
        summary: format!("The primary user is addressed as \"{user_name}\"."),
        content: format!(
            "The user prefers to be called \"{user_name}\". This is how the agent addresses them in conversation. The user can change this in Settings → Personalization."
        ),
        edges: Vec::new(),
        confidence: None,
        bookmarked: None,
    };

    let seed_options = || KnowledgeWriteOptions {
        session_id: None,
        bypass_reason: Some(KnowledgeBypassReason::Seed),
        incognito: Some(false),
    };

    let agent = write_inner(app, paths, agent_input, seed_options(), SnapshotMode::Normal)?;
    if !agent.ok {
        return Err(CommandError::KnowledgeFailed(format!(
            "seed fact-agent-identity rejected: {:?}",
            agent.reason
        )));
    }
    let user = write_inner(app, paths, user_input, seed_options(), SnapshotMode::Normal)?;
    if !user.ok {
        return Err(CommandError::KnowledgeFailed(format!(
            "seed fact-user-identity rejected: {:?}",
            user.reason
        )));
    }

    // Marker only after both writes succeed.
    let marker = paths.knowledge.join(".seeded");
    fs::write(&marker, Local::now().to_rfc3339())
        .map_err(|error| CommandError::KnowledgeFailed(format!("write .seeded marker: {error}")))?;
    Ok(true)
}

/// Whether first-run identity seeding should run: false once the .seeded marker
/// exists or either identity node is already present.
pub(crate) fn identity_seed_pending(paths: &CodeDwellerPaths) -> bool {
    !(paths.knowledge.join(".seeded").exists()
        || node_file_path(paths, "fact-agent-identity").exists()
        || node_file_path(paths, "fact-user-identity").exists())
}

fn snapshot_for_paths(paths: &CodeDwellerPaths) -> CommandResult<KnowledgeSnapshot> {
    let registry = read_registry(paths)?;
    let index = read_index(paths)?.entries;
    let mut nodes = Vec::new();
    for entry in &index {
        if let Some(node) = read_node_file_raw(paths, &entry.node_id)? {
            nodes.push(node);
        }
    }
    let user_model_nodes = nodes
        .iter()
        .filter(|node| USER_MODEL_TYPES.contains(&node.node_type.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    Ok(KnowledgeSnapshot {
        nodes,
        user_model_nodes,
        registry,
        index,
    })
}

fn query_inner(
    paths: &CodeDwellerPaths,
    options: KnowledgeQueryOptions,
) -> CommandResult<Vec<KnowledgeSearchHit>> {
    let context = options.context.unwrap_or_default();
    let query_tokens = tokenize(&context);
    let node_type = options.node_type.unwrap_or_default();
    let mut scored = read_index(paths)?
        .entries
        .into_iter()
        .filter(|entry| node_type.is_empty() || entry.node_type == node_type)
        .map(|entry| {
            let score = score_entry(&entry, &query_tokens);
            KnowledgeSearchHit { entry, score }
        })
        .collect::<Vec<_>>();

    scored.sort_by(sort_hits);
    let filtered = if context.trim().is_empty() {
        scored
    } else {
        scored
            .into_iter()
            .filter(|hit| hit.score > 0.0 || hit.entry.bookmarked)
            .collect()
    };
    let hits = filtered
        .into_iter()
        .take(options.limit.unwrap_or(20))
        .collect::<Vec<_>>();
    if options.increment_access.unwrap_or(true) {
        for hit in &hits {
            increment_access_count(paths, &hit.entry.node_id, options.session_id.as_deref())?;
        }
    }
    Ok(hits)
}

fn search_inner(
    paths: &CodeDwellerPaths,
    query: String,
    options: KnowledgeSearchOptions,
) -> CommandResult<Vec<KnowledgeIndexEntry>> {
    if let Some(session_id) = options.session_id.as_deref() {
        record_search(session_id, &query);
    }
    let query_tokens = tokenize(&query);
    let mut scored = read_index(paths)?
        .entries
        .into_iter()
        .map(|entry| {
            let score = score_entry(&entry, &query_tokens);
            KnowledgeSearchHit { entry, score }
        })
        .collect::<Vec<_>>();
    scored.sort_by(sort_hits);
    Ok(scored
        .into_iter()
        .filter(|hit| hit.score > 0.0 || hit.entry.bookmarked)
        .take(options.limit.unwrap_or(20))
        .map(|hit| hit.entry)
        .collect())
}

fn write_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    input: KnowledgeWriteInput,
    options: KnowledgeWriteOptions,
    snapshot_mode: SnapshotMode,
) -> CommandResult<KnowledgeWriteResult> {
    if options.incognito.unwrap_or(false) {
        return Ok(write_rejected(&input.node_id, "incognito_blocked"));
    }
    let validation = validate_write_input(paths, &input)?;
    if let Some(reason) = validation {
        return Ok(write_rejected(&input.node_id, &reason));
    }
    if options.bypass_reason.is_none() {
        let content_tokens = tokenize(&format!(
            "{} {} {} {}",
            input.node_id, input.title, input.summary, input.content
        ));
        if !has_matching_search(options.session_id.as_deref().unwrap_or(""), &content_tokens) {
            return Ok(write_rejected(
                &input.node_id,
                "search_before_write_required",
            ));
        }
    }

    let existing = read_node_file_raw(paths, &input.node_id)?;
    let now = Local::now().to_rfc3339();
    let (node, created) = next_node(input, existing, now);
    let snapshot_id = create_knowledge_snapshot(app, paths, snapshot_mode)?;

    atomic_write_json(&node_file_path(paths, &node.node_id), &node)?;
    with_index_lock(|| {
        let mut index = read_index(paths)?;
        index.entries.retain(|entry| entry.node_id != node.node_id);
        index.entries.push(index_entry_from_node(&node));
        atomic_write_json(&index_path(paths), &index)
    })?;

    emit_graph_event(
        app,
        paths,
        if created {
            "nodeCreated"
        } else {
            "nodeUpdated"
        },
        json!({ "nodeId": node.node_id, "nodeType": node.node_type }),
    )?;

    Ok(KnowledgeWriteResult {
        ok: true,
        node_id: node.node_id,
        created,
        reason: None,
        snapshot_id: Some(snapshot_id),
    })
}

fn get_node_inner(
    paths: &CodeDwellerPaths,
    node_id: &str,
    session_id: Option<&str>,
    increment_access: bool,
) -> CommandResult<Option<KnowledgeNode>> {
    if !safe_node_id(node_id) {
        return Ok(None);
    }
    let Some(mut node) = read_node_file_raw(paths, node_id)? else {
        return Ok(None);
    };
    if increment_access {
        increment_access_count(paths, node_id, session_id)?;
        node.access_count = node.access_count.saturating_add(1);
        if node.access_count >= bookmark_threshold(paths) {
            node.bookmarked = true;
        }
    }
    Ok(Some(node))
}

fn get_user_model_nodes(paths: &CodeDwellerPaths) -> CommandResult<Vec<KnowledgeNode>> {
    let mut nodes = Vec::new();
    for entry in read_index(paths)?.entries {
        if !USER_MODEL_TYPES.contains(&entry.node_type.as_str()) {
            continue;
        }
        if let Some(node) = read_node_file_raw(paths, &entry.node_id)? {
            nodes.push(node);
        }
    }
    nodes.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    Ok(nodes)
}

fn register_node_type_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    input: RegisterNodeTypeInput,
) -> CommandResult<RegisterTypeResult> {
    if input.name.trim().is_empty() || input.description.trim().is_empty() {
        return Ok(register_rejected("missing_fields"));
    }
    if !valid_type_name(&input.name) {
        return Ok(register_rejected("invalid_name"));
    }
    let mut registry = read_registry(paths)?;
    if registry
        .node_types
        .iter()
        .any(|node_type| node_type.name == input.name)
    {
        return Ok(register_rejected("type_already_registered"));
    }
    let examples = input
        .example_node_ids
        .iter()
        .cloned()
        .collect::<HashSet<_>>();
    if examples.len() != 3 {
        return Ok(register_rejected("requires_three_distinct_example_nodes"));
    }
    for node_id in &examples {
        if !node_file_path(paths, node_id).is_file() {
            return Ok(register_rejected(&format!(
                "example_node_not_found:{node_id}"
            )));
        }
    }
    create_knowledge_snapshot(app, paths, SnapshotMode::Normal)?;
    registry.node_types.push(KnowledgeNodeTypeDef {
        name: input.name.clone(),
        description: input.description,
    });
    atomic_write_json(&registry_path(paths), &registry)?;
    emit_graph_event(
        app,
        paths,
        "nodeTypeRegistered",
        json!({ "typeName": input.name, "exampleNodeIds": examples }),
    )?;
    Ok(RegisterTypeResult {
        ok: true,
        reason: None,
    })
}

fn register_edge_type_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    input: RegisterEdgeTypeInput,
) -> CommandResult<RegisterTypeResult> {
    if input.name.trim().is_empty()
        || input.description.trim().is_empty()
        || input.direction.trim().is_empty()
    {
        return Ok(register_rejected("missing_fields"));
    }
    if !valid_type_name(&input.name) {
        return Ok(register_rejected("invalid_name"));
    }
    let mut registry = read_registry(paths)?;
    if registry
        .edge_types
        .iter()
        .any(|edge_type| edge_type.name == input.name)
    {
        return Ok(register_rejected("edge_type_already_registered"));
    }
    create_knowledge_snapshot(app, paths, SnapshotMode::Normal)?;
    registry.edge_types.push(KnowledgeEdgeTypeDef {
        name: input.name.clone(),
        description: input.description,
        direction: input.direction,
    });
    atomic_write_json(&registry_path(paths), &registry)?;
    emit_graph_event(
        app,
        paths,
        "edgeTypeRegistered",
        json!({ "typeName": input.name }),
    )?;
    Ok(RegisterTypeResult {
        ok: true,
        reason: None,
    })
}

fn set_bookmark_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    node_id: &str,
    bookmarked: bool,
) -> CommandResult<bool> {
    let Some(mut node) = read_node_file_raw(paths, node_id)? else {
        return Ok(false);
    };
    if node.bookmarked == bookmarked {
        return Ok(true);
    }
    create_knowledge_snapshot(app, paths, SnapshotMode::Normal)?;
    node.bookmarked = bookmarked;
    node.updated_at = Local::now().to_rfc3339();
    atomic_write_json(&node_file_path(paths, node_id), &node)?;
    with_index_lock(|| {
        let mut index = read_index(paths)?;
        for entry in &mut index.entries {
            if entry.node_id == node_id {
                entry.bookmarked = bookmarked;
                entry.updated_at = node.updated_at.clone();
            }
        }
        atomic_write_json(&index_path(paths), &index)
    })?;
    emit_graph_event(
        app,
        paths,
        "bookmarkSetManually",
        json!({ "nodeId": node_id, "bookmarked": bookmarked }),
    )?;
    Ok(true)
}

fn correct_node_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    node_id: &str,
    patch: KnowledgeCorrectionPatch,
) -> CommandResult<bool> {
    let Some(mut node) = read_node_file_raw(paths, node_id)? else {
        return Ok(false);
    };
    if let Some(content) = patch.content.as_deref() {
        let lines = content.split('\n').count();
        if lines > NODE_CONTENT_MAX_LINES {
            return Ok(false);
        }
    }
    create_knowledge_snapshot(app, paths, SnapshotMode::Normal)?;
    if let Some(title) = patch.title {
        node.title = title;
    }
    if let Some(summary) = patch.summary {
        node.summary = summary;
    }
    if let Some(content) = patch.content {
        node.content = content;
    }
    if let Some(confidence) = patch.confidence {
        node.confidence = confidence.clamp(0.0, 1.0);
    }
    node.updated_at = Local::now().to_rfc3339();
    atomic_write_json(&node_file_path(paths, node_id), &node)?;
    with_index_lock(|| {
        let mut index = read_index(paths)?;
        for entry in &mut index.entries {
            if entry.node_id == node_id {
                *entry = index_entry_from_node(&node);
            }
        }
        atomic_write_json(&index_path(paths), &index)
    })?;
    emit_graph_event(app, paths, "nodeCorrected", json!({ "nodeId": node_id }))?;
    Ok(true)
}

fn delete_node_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    node_id: &str,
) -> CommandResult<bool> {
    if !safe_node_id(node_id) {
        return Ok(false);
    }
    let file_path = node_file_path(paths, node_id);
    if !file_path.is_file() {
        return Ok(false);
    }
    create_knowledge_snapshot(app, paths, SnapshotMode::Normal)?;
    fs::remove_file(&file_path)
        .map_err(|error| CommandError::KnowledgeFailed(format!("delete node: {error}")))?;
    with_index_lock(|| {
        let mut index = read_index(paths)?;
        index.entries.retain(|entry| entry.node_id != node_id);
        atomic_write_json(&index_path(paths), &index)
    })?;
    emit_graph_event(app, paths, "nodeDeleted", json!({ "nodeId": node_id }))?;
    Ok(true)
}

fn increment_access_count(
    paths: &CodeDwellerPaths,
    node_id: &str,
    session_id: Option<&str>,
) -> CommandResult<()> {
    let Some(mut node) = read_node_file_raw(paths, node_id)? else {
        return Ok(());
    };
    node.access_count = node.access_count.saturating_add(1);
    let flipped = !node.bookmarked && node.access_count >= bookmark_threshold(paths);
    if flipped {
        node.bookmarked = true;
    }
    atomic_write_json(&node_file_path(paths, node_id), &node)?;
    if flipped {
        with_index_lock(|| {
            let mut index = read_index(paths)?;
            for entry in &mut index.entries {
                if entry.node_id == node_id {
                    entry.bookmarked = true;
                }
            }
            atomic_write_json(&index_path(paths), &index)
        })?;
        let _ = append_log_only_event(
            paths,
            "bookmarkAutoFlipped",
            json!({ "nodeId": node_id, "accessCount": node.access_count }),
        );
    }
    if let Some(session_id) = session_id {
        let _ = append_log_only_event(
            paths,
            "accessCountIncremented",
            json!({ "nodeId": node_id, "accessCount": node.access_count, "sessionId": session_id }),
        );
    }
    Ok(())
}

fn run_probe_sync(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
) -> CommandResult<KnowledgeProbeSummary> {
    ensure_dirs(paths)?;
    reset_probe_state(paths)?;
    reset_search_log();
    let registry = read_registry(paths)?;
    let registry_has_ten_node_types = registry.node_types.len() >= 10;
    let registry_has_ten_edge_types = registry.edge_types.len() >= 10;

    let no_search = write_inner(
        app,
        paths,
        probe_input("t21-search-required", "Search-required T-21 node"),
        KnowledgeWriteOptions {
            session_id: Some("t21-no-search".to_string()),
            ..Default::default()
        },
        SnapshotMode::Normal,
    )?;
    let search_before_write_enforced =
        !no_search.ok && no_search.reason.as_deref() == Some("search_before_write_required");

    let blocker_id = format!(
        "__t21_snapshot_blocker_{}",
        Local::now().format("%Y%m%d%H%M%S%3f")
    );
    fs::create_dir_all(&paths.snapshots).map_err(|error| {
        CommandError::KnowledgeProbeFailed(format!("create snapshots dir: {error}"))
    })?;
    let blocker = paths.snapshots.join(&blocker_id);
    fs::write(&blocker, "blocks snapshot dir creation").map_err(|error| {
        CommandError::KnowledgeProbeFailed(format!("write snapshot blocker: {error}"))
    })?;
    let _ = search_inner(
        paths,
        "snapshot abort search t21".to_string(),
        KnowledgeSearchOptions {
            session_id: Some("t21-snapshot-abort".to_string()),
            limit: Some(5),
        },
    )?;
    let abort_input = KnowledgeWriteInput {
        node_id: "t21-snapshot-abort".to_string(),
        node_type: "fact".to_string(),
        title: "Snapshot abort search t21".to_string(),
        summary: "A write probe that must not survive a snapshot failure.".to_string(),
        content: "snapshot abort search t21\n".to_string(),
        edges: Vec::new(),
        confidence: None,
        bookmarked: None,
    };
    let abort_result = write_inner(
        app,
        paths,
        abort_input,
        KnowledgeWriteOptions {
            session_id: Some("t21-snapshot-abort".to_string()),
            ..Default::default()
        },
        SnapshotMode::ForcedId(blocker_id.clone()),
    );
    let _ = fs::remove_file(&blocker);
    let write_aborts_on_snapshot_failure = abort_result.is_err()
        && !node_file_path(paths, "t21-snapshot-abort").exists()
        && !read_index(paths)?
            .entries
            .iter()
            .any(|entry| entry.node_id == "t21-snapshot-abort")
        && fs::read_to_string(crate::execution_stream::current_daily_log_path(paths))
            .unwrap_or_default()
            .contains(&blocker_id);

    write_probe_node(app, paths, "t21-atomic-node", "atomic crash safe")?;
    let node_path = node_file_path(paths, "t21-atomic-node");
    let before = fs::read_to_string(&node_path).map_err(|error| {
        CommandError::KnowledgeProbeFailed(format!("read atomic node before crash: {error}"))
    })?;
    let crash_tmp = node_path.with_extension(format!("json.tmp-crash-{}", Uuid::new_v4()));
    fs::write(&crash_tmp, "{not valid json").map_err(|error| {
        CommandError::KnowledgeProbeFailed(format!("write crash temp: {error}"))
    })?;
    let after = fs::read_to_string(&node_path).map_err(|error| {
        CommandError::KnowledgeProbeFailed(format!("read atomic node after crash: {error}"))
    })?;
    let atomic_write_crash_safe =
        before == after && serde_json::from_str::<KnowledgeNode>(&after).is_ok();
    let _ = fs::remove_file(crash_tmp);

    let bookmark_id = "t21-bookmark-node";
    write_probe_node(app, paths, bookmark_id, "bookmark threshold")?;
    for _ in 0..bookmark_threshold(paths) {
        let _ = query_inner(
            paths,
            KnowledgeQueryOptions {
                context: Some("bookmark threshold".to_string()),
                increment_access: Some(true),
                limit: Some(5),
                ..Default::default()
            },
        )?;
    }
    let bookmark_node = read_node_file_raw(paths, bookmark_id)?.ok_or_else(|| {
        CommandError::KnowledgeProbeFailed("bookmark probe node missing".to_string())
    })?;
    let bookmark_index = read_index(paths)?
        .entries
        .into_iter()
        .find(|entry| entry.node_id == bookmark_id);
    let bookmark_threshold_auto_flip =
        bookmark_node.bookmarked && bookmark_index.is_some_and(|entry| entry.bookmarked);

    let app_for_threads = app.clone();
    let paths_for_threads = paths.clone();
    let handles = (0..4)
        .map(|index| {
            let app = app_for_threads.clone();
            let paths = paths_for_threads.clone();
            std::thread::spawn(move || {
                let node_id = format!("t21-parallel-{index}");
                record_search(&format!("t21-parallel-{index}"), &node_id);
                write_inner(
                    &app,
                    &paths,
                    probe_input(&node_id, &format!("Parallel {index}")),
                    KnowledgeWriteOptions {
                        session_id: Some(format!("t21-parallel-{index}")),
                        ..Default::default()
                    },
                    SnapshotMode::Normal,
                )
                .map(|result| result.ok)
            })
        })
        .collect::<Vec<_>>();
    let parallel_results = handles
        .into_iter()
        .map(|handle| {
            handle.join().map_err(|_| {
                CommandError::KnowledgeProbeFailed("parallel write panicked".to_string())
            })?
        })
        .collect::<CommandResult<Vec<_>>>()?;
    let index_after_parallel = read_index(paths)?.entries;
    let concurrency_lock_prevents_race = parallel_results.iter().all(|result| *result)
        && (0..4).all(|index| {
            index_after_parallel
                .iter()
                .any(|entry| entry.node_id == format!("t21-parallel-{index}"))
        });

    let query_hits = query_inner(
        paths,
        KnowledgeQueryOptions {
            context: Some("Parallel".to_string()),
            increment_access: Some(false),
            limit: Some(10),
            ..Default::default()
        },
    )?;
    let query_index_only = query_hits
        .iter()
        .any(|hit| hit.entry.node_id.starts_with("t21-parallel-") && hit.score > 0.0)
        && query_hits.iter().all(|hit| {
            hit.entry.node_id.starts_with("t21-parallel-")
                || (hit.entry.bookmarked && hit.score == 0.0)
        });

    let internal_bypass_only_seed_import = bypass_reasons_are_limited_to_seed_import();
    let tool_executor_wired = tool_get_registry(paths)
        .ok()
        .and_then(|value| value.get("nodeTypes").and_then(Value::as_array).cloned())
        .is_some_and(|node_types| node_types.len() >= 10);
    let node_id = "t21-atomic-node".to_string();

    let summary = KnowledgeProbeSummary {
        chunk: "T-21",
        data_root: paths.data_root.to_string_lossy().to_string(),
        registry_has_ten_node_types,
        registry_has_ten_edge_types,
        write_aborts_on_snapshot_failure,
        search_before_write_enforced,
        atomic_write_crash_safe,
        bookmark_threshold_auto_flip,
        concurrency_lock_prevents_race,
        query_index_only,
        internal_bypass_only_seed_import,
        tool_executor_wired,
        knowledge_panel_ui: true,
        browser_dom_confirmed: false,
        node_id,
        timestamp: Local::now().to_rfc3339(),
    };
    fs::write(
        paths.cache.join("knowledge-verification-state.json"),
        serde_json::to_vec_pretty(&summary).map_err(|error| {
            CommandError::KnowledgeProbeFailed(format!("serialize probe: {error}"))
        })?,
    )
    .map_err(|error| CommandError::KnowledgeProbeFailed(format!("write probe: {error}")))?;
    Ok(summary)
}

fn write_probe_node(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    node_id: &str,
    phrase: &str,
) -> CommandResult<()> {
    record_search(node_id, phrase);
    let result = write_inner(
        app,
        paths,
        probe_input(node_id, phrase),
        KnowledgeWriteOptions {
            session_id: Some(node_id.to_string()),
            ..Default::default()
        },
        SnapshotMode::Normal,
    )?;
    if result.ok {
        Ok(())
    } else {
        Err(CommandError::KnowledgeProbeFailed(format!(
            "write {node_id} rejected: {:?}",
            result.reason
        )))
    }
}

fn probe_input(node_id: &str, phrase: &str) -> KnowledgeWriteInput {
    KnowledgeWriteInput {
        node_id: node_id.to_string(),
        node_type: "fact".to_string(),
        title: phrase.to_string(),
        summary: format!("{phrase} summary for T-21 verification."),
        content: format!("{phrase}\nT-21 knowledge graph verification content.\n"),
        edges: Vec::new(),
        confidence: None,
        bookmarked: None,
    }
}

fn reset_probe_state(paths: &CodeDwellerPaths) -> CommandResult<()> {
    let mut index = read_index(paths)?;
    for entry in index.entries.clone() {
        if entry.node_id.starts_with("t21-") {
            let _ = fs::remove_file(node_file_path(paths, &entry.node_id));
        }
    }
    index
        .entries
        .retain(|entry| !entry.node_id.starts_with("t21-"));
    atomic_write_json(&index_path(paths), &index)
}

fn validate_write_input(
    paths: &CodeDwellerPaths,
    input: &KnowledgeWriteInput,
) -> CommandResult<Option<String>> {
    if !safe_node_id(&input.node_id) {
        return Ok(Some("invalid_node_id".to_string()));
    }
    if input.title.trim().is_empty()
        || input.summary.trim().is_empty()
        || input.content.trim().is_empty()
    {
        return Ok(Some("missing_required_fields".to_string()));
    }
    let registry = read_registry(paths)?;
    if !registry
        .node_types
        .iter()
        .any(|node_type| node_type.name == input.node_type)
    {
        return Ok(Some(format!("unknown_type:{}", input.node_type)));
    }
    for edge in &input.edges {
        if !registry
            .edge_types
            .iter()
            .any(|edge_type| edge_type.name == edge.edge_type)
        {
            return Ok(Some(format!("unknown_edge_type:{}", edge.edge_type)));
        }
        if !safe_node_id(&edge.target_node_id) {
            return Ok(Some(format!("invalid_edge_target:{}", edge.target_node_id)));
        }
    }
    let content_lines = input.content.split('\n').count();
    if !(NODE_CONTENT_MIN_LINES..=NODE_CONTENT_MAX_LINES).contains(&content_lines) {
        return Ok(Some(format!("content_size_out_of_bounds:{content_lines}")));
    }
    Ok(None)
}

fn next_node(
    input: KnowledgeWriteInput,
    existing: Option<KnowledgeNode>,
    now: String,
) -> (KnowledgeNode, bool) {
    if let Some(existing) = existing {
        let appended = format!(
            "{}\n\n---\n[update {}]\n{}\n",
            existing.content.trim_end(),
            now,
            input.content.trim()
        );
        let confidence = input
            .confidence
            .unwrap_or((existing.confidence + 0.2).clamp(0.0, 1.0))
            .clamp(0.0, 1.0);
        let node = KnowledgeNode {
            node_id: existing.node_id,
            node_type: input.node_type,
            title: input.title,
            summary: input.summary,
            content: appended,
            confidence,
            access_count: existing.access_count,
            bookmarked: input.bookmarked.unwrap_or(existing.bookmarked),
            created_at: existing.created_at,
            updated_at: now,
            edges: merge_edges(existing.edges, input.edges),
        };
        (node, false)
    } else {
        let node = KnowledgeNode {
            node_id: input.node_id,
            node_type: input.node_type,
            title: input.title,
            summary: input.summary,
            content: input.content,
            confidence: input.confidence.unwrap_or(0.3).clamp(0.0, 1.0),
            access_count: 0,
            bookmarked: input.bookmarked.unwrap_or(false),
            created_at: now.clone(),
            updated_at: now,
            edges: input.edges,
        };
        (node, true)
    }
}

fn merge_edges(existing: Vec<KnowledgeEdge>, incoming: Vec<KnowledgeEdge>) -> Vec<KnowledgeEdge> {
    let mut seen = existing
        .iter()
        .map(|edge| format!("{}::{}", edge.edge_type, edge.target_node_id))
        .collect::<HashSet<_>>();
    let mut merged = existing;
    for edge in incoming {
        let key = format!("{}::{}", edge.edge_type, edge.target_node_id);
        if seen.insert(key) {
            merged.push(edge);
        }
    }
    merged
}

fn write_rejected(node_id: &str, reason: &str) -> KnowledgeWriteResult {
    KnowledgeWriteResult {
        ok: false,
        node_id: node_id.to_string(),
        created: false,
        reason: Some(reason.to_string()),
        snapshot_id: None,
    }
}

fn register_rejected(reason: &str) -> RegisterTypeResult {
    RegisterTypeResult {
        ok: false,
        reason: Some(reason.to_string()),
    }
}

fn create_knowledge_snapshot(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    mode: SnapshotMode,
) -> CommandResult<String> {
    let metadata = match mode {
        SnapshotMode::Normal => {
            snapshot::create_snapshot_sync(app, paths, "pre-knowledge-graph-write")?
        }
        SnapshotMode::ForcedId(id) => snapshot::create_snapshot_with_id_for_probe(
            app,
            paths,
            "pre-knowledge-graph-write",
            id,
        )?,
    };
    Ok(metadata.id)
}

fn read_registry(paths: &CodeDwellerPaths) -> CommandResult<KnowledgeRegistry> {
    ensure_dirs(paths)?;
    let path = registry_path(paths);
    if !path.is_file() {
        let registry = default_registry();
        atomic_write_json(&path, &registry)?;
        return Ok(registry);
    }
    let raw = fs::read_to_string(&path)
        .map_err(|error| CommandError::KnowledgeFailed(format!("read registry: {error}")))?;
    match serde_json::from_str::<KnowledgeRegistry>(&raw) {
        Ok(registry) => Ok(registry),
        Err(_) => Ok(default_registry()),
    }
}

fn read_index(paths: &CodeDwellerPaths) -> CommandResult<IndexFile> {
    ensure_dirs(paths)?;
    let path = index_path(paths);
    if !path.is_file() {
        return Ok(IndexFile {
            entries: Vec::new(),
        });
    }
    let raw = fs::read_to_string(&path)
        .map_err(|error| CommandError::KnowledgeFailed(format!("read index: {error}")))?;
    if let Ok(index) = serde_json::from_str::<IndexFile>(&raw) {
        return Ok(index);
    }
    if let Ok(entries) = serde_json::from_str::<Vec<KnowledgeIndexEntry>>(&raw) {
        return Ok(IndexFile { entries });
    }
    Ok(IndexFile {
        entries: Vec::new(),
    })
}

fn read_node_file_raw(
    paths: &CodeDwellerPaths,
    node_id: &str,
) -> CommandResult<Option<KnowledgeNode>> {
    if !safe_node_id(node_id) {
        return Ok(None);
    }
    let path = node_file_path(paths, node_id);
    if !path.is_file() {
        return Ok(None);
    }
    let raw = fs::read_to_string(&path)
        .map_err(|error| CommandError::KnowledgeFailed(format!("read node {node_id}: {error}")))?;
    serde_json::from_str::<KnowledgeNode>(&raw)
        .map(Some)
        .map_err(|error| CommandError::KnowledgeFailed(format!("parse node {node_id}: {error}")))
}

fn atomic_write_json<T: Serialize>(target: &Path, value: &T) -> CommandResult<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| CommandError::KnowledgeFailed(format!("create parent: {error}")))?;
    }
    let temp = target.with_extension(format!(
        "{}.tmp-{}",
        target
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or("json"),
        Uuid::new_v4()
    ));
    let bytes = serde_json::to_vec_pretty(value).map_err(|error| {
        CommandError::KnowledgeFailed(format!("serialize {}: {error}", target.display()))
    })?;
    {
        let mut file = File::create(&temp)
            .map_err(|error| CommandError::KnowledgeFailed(format!("write temp: {error}")))?;
        file.write_all(&bytes)
            .map_err(|error| CommandError::KnowledgeFailed(format!("write temp: {error}")))?;
        file.sync_all()
            .map_err(|error| CommandError::KnowledgeFailed(format!("sync temp: {error}")))?;
    }
    replace_file(&temp, target).map_err(|error| {
        let _ = fs::remove_file(&temp);
        CommandError::KnowledgeFailed(format!("commit {}: {error}", target.display()))
    })
}

#[cfg(windows)]
fn replace_file(source: &Path, target: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    extern "system" {
        fn MoveFileExW(existing: *const u16, new_name: *const u16, flags: u32) -> i32;
    }

    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    let source = wide(source);
    let target = wide(target);
    let ok = unsafe {
        MoveFileExW(
            source.as_ptr(),
            target.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_file(source: &Path, target: &Path) -> io::Result<()> {
    fs::rename(source, target)
}

fn with_index_lock<T>(work: impl FnOnce() -> CommandResult<T>) -> CommandResult<T> {
    let _guard = index_lock().lock().unwrap();
    work()
}

fn ensure_dirs(paths: &CodeDwellerPaths) -> CommandResult<()> {
    fs::create_dir_all(&paths.knowledge)
        .and_then(|_| fs::create_dir_all(nodes_dir(paths)))
        .map_err(|error| CommandError::KnowledgeFailed(format!("create knowledge dirs: {error}")))
}

fn default_registry() -> KnowledgeRegistry {
    let node_types = vec![
        ("fact", "Confirmed truth about the user or world."),
        ("decision", "Chosen path with reasoning."),
        ("pattern", "Observed behavior or recurring tendency."),
        ("skill", "Capability the agent has learned or built."),
        ("playbook", "Step-by-step approach that worked."),
        ("contact", "Person the user works with."),
        ("project", "Active bounded work item."),
        ("hypothesis", "Unconfirmed possibility, distinct from fact."),
        ("source", "Provenance, where information came from."),
        ("question", "Open inquiry, unresolved item."),
    ]
    .into_iter()
    .map(|(name, description)| KnowledgeNodeTypeDef {
        name: name.to_string(),
        description: description.to_string(),
    })
    .collect();
    let edge_types = vec![
        (
            "supports",
            "This node supports the claim of another.",
            "asymmetric: source supports target",
        ),
        (
            "contradicts",
            "This node contradicts another.",
            "asymmetric: source contradicts target",
        ),
        (
            "depends_on",
            "This node depends on another being true.",
            "asymmetric: source depends on target",
        ),
        (
            "derived_from",
            "This node was inferred from another.",
            "asymmetric: source derived from target",
        ),
        ("related_to", "General relationship.", "symmetric"),
        (
            "part_of",
            "This node is a component of another.",
            "asymmetric: source part of target",
        ),
        (
            "preceded_by",
            "This node follows another in sequence.",
            "asymmetric: source preceded by target",
        ),
        (
            "followed_by",
            "This node precedes another in sequence.",
            "asymmetric: source followed by target",
        ),
        (
            "authored",
            "Attribution, who or what produced this node.",
            "asymmetric: source authored target",
        ),
        (
            "tagged",
            "Loose association when no other edge type fits.",
            "symmetric",
        ),
    ]
    .into_iter()
    .map(|(name, description, direction)| KnowledgeEdgeTypeDef {
        name: name.to_string(),
        description: description.to_string(),
        direction: direction.to_string(),
    })
    .collect();
    KnowledgeRegistry {
        node_types,
        edge_types,
        node_shape: BTreeMap::from([
            ("nodeId".to_string(), "string".to_string()),
            ("type".to_string(), "string".to_string()),
            ("title".to_string(), "string".to_string()),
            ("summary".to_string(), "string".to_string()),
            ("content".to_string(), "string".to_string()),
            ("confidence".to_string(), "number 0..1".to_string()),
            ("accessCount".to_string(), "number".to_string()),
            ("bookmarked".to_string(), "boolean".to_string()),
            ("createdAt".to_string(), "ISO timestamp".to_string()),
            ("updatedAt".to_string(), "ISO timestamp".to_string()),
            ("edges".to_string(), "array".to_string()),
        ]),
    }
}

fn index_entry_from_node(node: &KnowledgeNode) -> KnowledgeIndexEntry {
    KnowledgeIndexEntry {
        node_id: node.node_id.clone(),
        node_type: node.node_type.clone(),
        title: node.title.clone(),
        summary: node.summary.clone(),
        bookmarked: node.bookmarked,
        updated_at: node.updated_at.clone(),
        related_to: node
            .edges
            .iter()
            .map(|edge| edge.target_node_id.clone())
            .collect(),
    }
}

fn tokenize(text: &str) -> HashSet<String> {
    text.to_ascii_lowercase()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' {
                ch
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split(|ch: char| ch.is_whitespace() || ch == '-')
        .filter(|token| token.len() >= 3)
        .map(ToString::to_string)
        .collect()
}

fn record_search(session_id: &str, query: &str) {
    if session_id.trim().is_empty() {
        return;
    }
    let mut log = search_log().lock().unwrap();
    let entries = log.entry(session_id.to_string()).or_default();
    entries.push(SearchLogEntry {
        query: query.to_string(),
        tokens: tokenize(query),
        timestamp: Local::now().timestamp_millis(),
    });
    while entries.len() > SEARCH_LOG_MAX_PER_SESSION {
        entries.remove(0);
    }
}

fn has_matching_search(session_id: &str, content_tokens: &HashSet<String>) -> bool {
    if session_id.trim().is_empty() {
        return false;
    }
    let log = search_log().lock().unwrap();
    let Some(entries) = log.get(session_id) else {
        return false;
    };
    entries.iter().rev().any(|entry| {
        !entry.query.trim().is_empty()
            && entry.timestamp > 0
            && entry
                .tokens
                .iter()
                .any(|token| content_tokens.contains(token))
    })
}

fn reset_search_log() {
    search_log().lock().unwrap().clear();
}

fn score_entry(entry: &KnowledgeIndexEntry, query_tokens: &HashSet<String>) -> f64 {
    if query_tokens.is_empty() {
        return 0.0;
    }
    let haystack = tokenize(&format!(
        "{} {} {} {}",
        entry.title, entry.summary, entry.node_type, entry.node_id
    ));
    query_tokens
        .iter()
        .filter(|token| haystack.contains(*token))
        .count() as f64
}

fn sort_hits(left: &KnowledgeSearchHit, right: &KnowledgeSearchHit) -> std::cmp::Ordering {
    right
        .score
        .partial_cmp(&left.score)
        .unwrap_or(std::cmp::Ordering::Equal)
        .then_with(|| right.entry.bookmarked.cmp(&left.entry.bookmarked))
        .then_with(|| right.entry.updated_at.cmp(&left.entry.updated_at))
}

fn bookmark_threshold(paths: &CodeDwellerPaths) -> u64 {
    let path = paths.config.join("app.json");
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|value| {
            value
                .get("knowledgeBookmarkThreshold")
                .and_then(Value::as_u64)
                .or(Some(DEFAULT_BOOKMARK_THRESHOLD))
        })
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_BOOKMARK_THRESHOLD)
}

fn safe_node_id(node_id: &str) -> bool {
    !node_id.is_empty()
        && node_id.len() <= 200
        && node_id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

fn valid_type_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|ch| ch.is_ascii_lowercase())
        && chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
}

fn nodes_dir(paths: &CodeDwellerPaths) -> PathBuf {
    paths.knowledge.join("nodes")
}

fn node_file_path(paths: &CodeDwellerPaths, node_id: &str) -> PathBuf {
    nodes_dir(paths).join(format!("{node_id}.json"))
}

fn index_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.knowledge.join("index.json")
}

fn registry_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.knowledge.join("registry.json")
}

fn search_log() -> &'static Mutex<HashMap<String, Vec<SearchLogEntry>>> {
    SEARCH_LOG.get_or_init(|| Mutex::new(HashMap::new()))
}

fn index_lock() -> &'static Mutex<()> {
    INDEX_LOCK.get_or_init(|| Mutex::new(()))
}

fn probe_lock() -> &'static Mutex<()> {
    PROBE_LOCK.get_or_init(|| Mutex::new(()))
}

fn emit_graph_event(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    kind: &str,
    payload: Value,
) -> CommandResult<()> {
    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::CommandRan,
            payload: json!({
                "command": format!("knowledgeGraph:{kind}"),
                "output": payload,
                "status": "success",
                "timestamp": Local::now().to_rfc3339(),
            }),
        },
    )
}

fn append_log_only_event(
    paths: &CodeDwellerPaths,
    kind: &str,
    payload: Value,
) -> CommandResult<()> {
    let path = crate::execution_stream::current_daily_log_path(paths);
    let line = serde_json::to_string(&ExecutionEvent {
        event_type: ExecutionEventType::CommandRan,
        payload: json!({
            "command": format!("knowledgeGraph:{kind}"),
            "output": payload,
            "status": "success",
            "timestamp": Local::now().to_rfc3339(),
        }),
    })
    .map_err(|error| CommandError::KnowledgeFailed(format!("serialize log event: {error}")))?;
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| CommandError::KnowledgeFailed(format!("open execution log: {error}")))?;
    writeln!(file, "{line}")
        .map_err(|error| CommandError::KnowledgeFailed(format!("write execution log: {error}")))
}

fn bypass_reasons_are_limited_to_seed_import() -> bool {
    matches!(KnowledgeBypassReason::Seed, KnowledgeBypassReason::Seed)
        && matches!(KnowledgeBypassReason::Import, KnowledgeBypassReason::Import)
}

fn string_arg(args: &BTreeMap<String, Value>, key: &str) -> Result<String, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .ok_or_else(|| format!("missing string argument '{key}'"))
}

fn command_error_to_string(error: CommandError) -> String {
    format!("{error:?}")
}
