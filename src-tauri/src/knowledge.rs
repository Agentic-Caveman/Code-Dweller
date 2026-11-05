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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instruction: Option<String>,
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

#[derive(Debug, Clone, Deserialize, Serialize)]
struct IndexFile {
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
}

#[tauri::command]
pub fn knowledge_snapshot(paths: State<'_, CodeDwellerPaths>) -> CommandResult<KnowledgeSnapshot> {
    snapshot_for_paths(paths.inner())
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
// First-run bootstrap helpers â€” invoked by `bootstrap.rs` at startup. The typed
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
            "The agent's display name is \"{agent_name}\". This is the name shown in the sidebar, dashboard greeting, and chat header. The user can change the name in Settings â†’ Personalization."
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
            "The user prefers to be called \"{user_name}\". This is how the agent addresses them in conversation. The user can change this in Settings â†’ Personalization."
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

    let agent = write_inner(
        app,
        paths,
        agent_input,
        seed_options(),
        SnapshotMode::Normal,
    )?;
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
    write_inner_with_callbacks(
        paths,
        input,
        options,
        snapshot_mode,
        |paths, mode| create_knowledge_snapshot(app, paths, mode),
        |paths, kind, payload| emit_graph_event(app, paths, kind, payload),
    )
}

fn write_inner_with_callbacks(
    paths: &CodeDwellerPaths,
    input: KnowledgeWriteInput,
    options: KnowledgeWriteOptions,
    snapshot_mode: SnapshotMode,
    create_snapshot: impl FnOnce(&CodeDwellerPaths, SnapshotMode) -> CommandResult<String>,
    emit_event: impl FnOnce(&CodeDwellerPaths, &str, Value) -> CommandResult<()>,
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
    let snapshot_id = with_index_lock(|| {
        let mut index = read_index(paths)?;
        let snapshot_id = create_snapshot(paths, snapshot_mode)?;
        atomic_write_json(&node_file_path(paths, &node.node_id), &node)?;
        index.entries.retain(|entry| entry.node_id != node.node_id);
        index.entries.push(index_entry_from_node(&node));
        atomic_write_json(&index_path(paths), &index)?;
        Ok(snapshot_id)
    })?;

    emit_event(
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
        instruction: None,
        snapshot_id: Some(snapshot_id),
    })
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
    set_bookmark_with_callbacks(
        paths,
        node_id,
        bookmarked,
        |paths, mode| create_knowledge_snapshot(app, paths, mode),
        |paths, kind, payload| emit_graph_event(app, paths, kind, payload),
    )
}

fn set_bookmark_with_callbacks(
    paths: &CodeDwellerPaths,
    node_id: &str,
    bookmarked: bool,
    create_snapshot: impl FnOnce(&CodeDwellerPaths, SnapshotMode) -> CommandResult<String>,
    emit_event: impl FnOnce(&CodeDwellerPaths, &str, Value) -> CommandResult<()>,
) -> CommandResult<bool> {
    let Some(mut node) = read_node_file_raw(paths, node_id)? else {
        return Ok(false);
    };
    if node.bookmarked == bookmarked {
        return Ok(true);
    }
    with_index_lock(|| {
        let mut index = read_index(paths)?;
        create_snapshot(paths, SnapshotMode::Normal)?;
        node.bookmarked = bookmarked;
        node.updated_at = Local::now().to_rfc3339();
        atomic_write_json(&node_file_path(paths, node_id), &node)?;
        for entry in &mut index.entries {
            if entry.node_id == node_id {
                entry.bookmarked = bookmarked;
                entry.updated_at = node.updated_at.clone();
            }
        }
        atomic_write_json(&index_path(paths), &index)
    })?;
    emit_event(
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
    correct_node_with_callbacks(
        paths,
        node_id,
        patch,
        |paths, mode| create_knowledge_snapshot(app, paths, mode),
        |paths, kind, payload| emit_graph_event(app, paths, kind, payload),
    )
}

fn correct_node_with_callbacks(
    paths: &CodeDwellerPaths,
    node_id: &str,
    patch: KnowledgeCorrectionPatch,
    create_snapshot: impl FnOnce(&CodeDwellerPaths, SnapshotMode) -> CommandResult<String>,
    emit_event: impl FnOnce(&CodeDwellerPaths, &str, Value) -> CommandResult<()>,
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
    with_index_lock(|| {
        let mut index = read_index(paths)?;
        create_snapshot(paths, SnapshotMode::Normal)?;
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
        for entry in &mut index.entries {
            if entry.node_id == node_id {
                *entry = index_entry_from_node(&node);
            }
        }
        atomic_write_json(&index_path(paths), &index)
    })?;
    emit_event(paths, "nodeCorrected", json!({ "nodeId": node_id }))?;
    Ok(true)
}

fn delete_node_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    node_id: &str,
) -> CommandResult<bool> {
    delete_node_with_callbacks(
        paths,
        node_id,
        |paths, mode| create_knowledge_snapshot(app, paths, mode),
        |paths, kind, payload| emit_graph_event(app, paths, kind, payload),
    )
}

fn delete_node_with_callbacks(
    paths: &CodeDwellerPaths,
    node_id: &str,
    create_snapshot: impl FnOnce(&CodeDwellerPaths, SnapshotMode) -> CommandResult<String>,
    emit_event: impl FnOnce(&CodeDwellerPaths, &str, Value) -> CommandResult<()>,
) -> CommandResult<bool> {
    if !safe_node_id(node_id) {
        return Ok(false);
    }
    let file_path = node_file_path(paths, node_id);
    if !file_path.is_file() {
        return Ok(false);
    }
    with_index_lock(|| {
        let mut index = read_index(paths)?;
        create_snapshot(paths, SnapshotMode::Normal)?;
        fs::remove_file(&file_path)
            .map_err(|error| CommandError::KnowledgeFailed(format!("delete node: {error}")))?;
        index.entries.retain(|entry| entry.node_id != node_id);
        atomic_write_json(&index_path(paths), &index)
    })?;
    emit_event(paths, "nodeDeleted", json!({ "nodeId": node_id }))?;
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
    if flipped {
        with_index_lock(|| {
            let mut index = read_index(paths)?;
            atomic_write_json(&node_file_path(paths, node_id), &node)?;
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
    } else {
        atomic_write_json(&node_file_path(paths, node_id), &node)?;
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
    let instruction = if reason == "search_before_write_required" {
        Some(format!(
            "Run knowledge_search for related memory first, then retry knowledge_write with nodeId '{node_id}' if the write is still appropriate. Do not use write_file for knowledge graph files."
        ))
    } else {
        None
    };
    KnowledgeWriteResult {
        ok: false,
        node_id: node_id.to_string(),
        created: false,
        reason: Some(reason.to_string()),
        instruction,
        snapshot_id: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempKnowledge {
        root: std::path::PathBuf,
        paths: CodeDwellerPaths,
    }

    impl TempKnowledge {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("knowledge-corruption-{}", Uuid::new_v4()));
            let paths = CodeDwellerPaths::from_roots(
                root.clone(),
                "knowledge-test".to_string(),
                root.join("source"),
            );
            Self { root, paths }
        }

        fn registry_path(&self) -> std::path::PathBuf {
            registry_path(&self.paths)
        }

        fn index_path(&self) -> std::path::PathBuf {
            index_path(&self.paths)
        }
    }

    impl Drop for TempKnowledge {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn expect_knowledge_failed<T>(result: CommandResult<T>) -> String {
        match result {
            Err(CommandError::KnowledgeFailed(message)) => message,
            Err(_) => panic!("expected KnowledgeFailed"),
            Ok(_) => panic!("expected operation to reject corrupted knowledge data"),
        }
    }

    fn assert_malformed_index_is_preserved(raw: &[u8]) {
        let fixture = TempKnowledge::new();
        fs::create_dir_all(&fixture.paths.knowledge).unwrap();
        let path = fixture.index_path();
        fs::write(&path, raw).unwrap();

        let message = expect_knowledge_failed(read_index(&fixture.paths));
        assert!(message.contains(&path.display().to_string()));
        assert!(message.contains("current format:"));
        assert!(message.contains("legacy format:"));
        assert_eq!(fs::read(path).unwrap().as_slice(), raw);
    }

    #[test]
    fn search_before_write_rejection_guides_model_back_to_knowledge_write() {
        let result = write_rejected(
            "fact_security-audit-guidance",
            "search_before_write_required",
        );

        assert!(!result.ok);
        assert_eq!(
            result.reason.as_deref(),
            Some("search_before_write_required")
        );
        let instruction = result.instruction.expect("recovery instruction");
        assert!(instruction.contains("knowledge_search"));
        assert!(instruction.contains("knowledge_write"));
        assert!(instruction.contains("fact_security-audit-guidance"));
        assert!(instruction.contains("Do not use write_file"));
    }

    #[test]
    fn missing_registry_creates_default_registry() {
        let fixture = TempKnowledge::new();
        let path = fixture.registry_path();
        assert!(!path.exists());

        let registry = read_registry(&fixture.paths).unwrap();

        assert_eq!(
            serde_json::to_value(registry).unwrap(),
            serde_json::to_value(default_registry()).unwrap()
        );
        assert!(path.is_file());
    }

    #[test]
    fn valid_registry_is_loaded_without_replacement() {
        let fixture = TempKnowledge::new();
        fs::create_dir_all(&fixture.paths.knowledge).unwrap();
        let path = fixture.registry_path();
        let raw = br#"{"nodeTypes":[],"edgeTypes":[],"nodeShape":{"custom":"value"},"metadata":true}"#;
        fs::write(&path, raw).unwrap();

        let registry = read_registry(&fixture.paths).unwrap();

        assert_eq!(registry.node_types.len(), 0);
        assert_eq!(registry.edge_types.len(), 0);
        assert_eq!(registry.node_shape.get("custom").map(String::as_str), Some("value"));
        assert_eq!(fs::read(path).unwrap().as_slice(), raw);
    }

    #[test]
    fn malformed_registry_fails_with_context_and_preserves_bytes() {
        let fixture = TempKnowledge::new();
        fs::create_dir_all(&fixture.paths.knowledge).unwrap();
        let path = fixture.registry_path();
        let raw = br#"{"nodeTypes":["not a type definition"]}"#;
        fs::write(&path, raw).unwrap();

        let message = expect_knowledge_failed(read_registry(&fixture.paths));

        assert!(message.contains("parse registry"));
        assert!(message.contains(&path.display().to_string()));
        assert_eq!(fs::read(path).unwrap().as_slice(), raw);
    }

    #[test]
    fn missing_index_is_empty_without_creating_file() {
        let fixture = TempKnowledge::new();
        let path = fixture.index_path();
        assert!(!path.exists());

        assert!(read_index(&fixture.paths).unwrap().entries.is_empty());

        assert!(!path.exists());
    }

    #[test]
    fn valid_current_index_object_loads_and_allows_extra_metadata() {
        let fixture = TempKnowledge::new();
        fs::create_dir_all(&fixture.paths.knowledge).unwrap();
        let path = fixture.index_path();
        let raw = br#"{"entries":[{"nodeId":"fact_current","type":"fact","title":"Current","summary":"current format","bookmarked":false,"updatedAt":"2026-01-01T00:00:00Z","relatedTo":[]}],"metadata":{"schemaVersion":1}}"#;
        fs::write(&path, raw).unwrap();

        let index = read_index(&fixture.paths).unwrap();

        assert_eq!(index.entries.len(), 1);
        assert_eq!(index.entries[0].node_id, "fact_current");
        assert_eq!(index.entries[0].title, "Current");
        assert_eq!(fs::read(path).unwrap().as_slice(), raw);
    }

    #[test]
    fn valid_legacy_index_array_loads_without_forced_rewrite() {
        let fixture = TempKnowledge::new();
        fs::create_dir_all(&fixture.paths.knowledge).unwrap();
        let path = fixture.index_path();
        let raw = br#"[{"nodeId":"fact_legacy","type":"fact","title":"Legacy","summary":"legacy format","bookmarked":true,"updatedAt":"2026-01-02T00:00:00Z","relatedTo":[]}]"#;
        fs::write(&path, raw).unwrap();

        let index = read_index(&fixture.paths).unwrap();

        assert_eq!(index.entries.len(), 1);
        assert_eq!(index.entries[0].node_id, "fact_legacy");
        assert_eq!(index.entries[0].title, "Legacy");
        assert_eq!(fs::read(path).unwrap().as_slice(), raw);
    }

    #[test]
    fn malformed_current_index_shapes_fail_without_replacing_bytes() {
        for raw in [
            b"{".as_slice(),
            b"{}",
            b"null",
            br#"{"entries":{}}"#,
            br#"{"entries":[{}]}"#,
            br#"{"entries":[],"entries":[]}"#,
        ] {
            assert_malformed_index_is_preserved(raw);
        }
    }

    #[test]
    fn malformed_legacy_index_shapes_fail_without_replacing_bytes() {
        for raw in [b"[[]]".as_slice(), br#"[{"nodeId":false}]"#] {
            assert_malformed_index_is_preserved(raw);
        }
    }

    #[test]
    fn corrupt_data_propagates_through_snapshot_query_and_tools() {
        let index_fixture = TempKnowledge::new();
        fs::create_dir_all(&index_fixture.paths.knowledge).unwrap();
        fs::write(index_fixture.index_path(), b"{}").unwrap();

        let snapshot_message = expect_knowledge_failed(snapshot_for_paths(&index_fixture.paths));
        assert!(snapshot_message.contains("parse index"));
        let query_message = expect_knowledge_failed(query_inner(
            &index_fixture.paths,
            KnowledgeQueryOptions {
                increment_access: Some(false),
                ..KnowledgeQueryOptions::default()
            },
        ));
        assert!(query_message.contains("parse index"));

        let tool_query_error = tool_query(
            &index_fixture.paths,
            &BTreeMap::new(),
            "test-session".to_string(),
        )
        .unwrap_err();
        assert!(tool_query_error.contains("KnowledgeFailed"));
        assert!(tool_query_error.contains("parse index"));

        let registry_fixture = TempKnowledge::new();
        fs::create_dir_all(&registry_fixture.paths.knowledge).unwrap();
        fs::write(registry_fixture.registry_path(), b"null").unwrap();
        let tool_registry_error = tool_get_registry(&registry_fixture.paths).unwrap_err();
        assert!(tool_registry_error.contains("KnowledgeFailed"));
        assert!(tool_registry_error.contains("parse registry"));
    }

    #[test]
    fn knowledge_failed_keeps_the_existing_serialized_wire_code() {
        let serialized = serde_json::to_value(CommandError::KnowledgeFailed(
            "parse registry failed".to_string(),
        ))
        .unwrap();

        assert_eq!(
            serialized,
            json!({
                "code": "KNOWLEDGE_FAILED",
                "message": "parse registry failed"
            })
        );
    }

    #[test]
    fn malformed_node_propagates_and_preserves_original_bytes() {
        let fixture = TempKnowledge::new();
        fs::create_dir_all(&fixture.paths.knowledge).unwrap();
        fs::create_dir_all(nodes_dir(&fixture.paths)).unwrap();
        let entry = KnowledgeIndexEntry {
            node_id: "fact_bad_node".to_string(),
            node_type: "fact".to_string(),
            title: "Bad node".to_string(),
            summary: "malformed node test".to_string(),
            bookmarked: false,
            updated_at: "2026-01-01T00:00:00Z".to_string(),
            related_to: Vec::new(),
        };
        fs::write(
            fixture.index_path(),
            serde_json::to_vec(&IndexFile {
                entries: vec![entry],
            })
            .unwrap(),
        )
        .unwrap();
        let node_path = node_file_path(&fixture.paths, "fact_bad_node");
        let raw = b"{ malformed node json";
        fs::write(&node_path, raw).unwrap();

        let message = expect_knowledge_failed(snapshot_for_paths(&fixture.paths));

        assert!(message.contains("parse node fact_bad_node"));
        assert_eq!(fs::read(node_path).unwrap().as_slice(), raw);
    }

    const CORRUPT_INDEX_BYTES: &[u8] = b"{ corrupt index bytes";

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum TestIndexFormat {
        Missing,
        Current,
        Legacy,
    }

    #[derive(Clone, Copy, Debug)]
    enum TestMutation {
        WriteCreate,
        WriteUpdate,
        Bookmark,
        Correct,
        Delete,
    }

    fn test_node(node_id: &str) -> KnowledgeNode {
        KnowledgeNode {
            node_id: node_id.to_string(),
            node_type: "fact".to_string(),
            title: format!("Original {node_id}"),
            summary: "fixture summary".to_string(),
            content: "fixture content".to_string(),
            confidence: 0.5,
            access_count: 0,
            bookmarked: false,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
            edges: Vec::new(),
        }
    }

    fn test_write_input(node_id: &str, title: &str) -> KnowledgeWriteInput {
        KnowledgeWriteInput {
            node_id: node_id.to_string(),
            node_type: "fact".to_string(),
            title: title.to_string(),
            summary: "updated summary".to_string(),
            content: "updated content".to_string(),
            edges: Vec::new(),
            confidence: None,
            bookmarked: None,
        }
    }

    fn test_snapshot_callback(
        _paths: &CodeDwellerPaths,
        _mode: SnapshotMode,
    ) -> CommandResult<String> {
        Ok("test-snapshot".to_string())
    }

    fn test_event_callback(
        _paths: &CodeDwellerPaths,
        _kind: &str,
        _payload: Value,
    ) -> CommandResult<()> {
        Ok(())
    }

    fn unexpected_snapshot_callback(
        _paths: &CodeDwellerPaths,
        _mode: SnapshotMode,
    ) -> CommandResult<String> {
        panic!("corrupt index must be rejected before snapshot creation")
    }

    fn unexpected_event_callback(
        _paths: &CodeDwellerPaths,
        _kind: &str,
        _payload: Value,
    ) -> CommandResult<()> {
        panic!("corrupt index must be rejected before event emission")
    }

    fn install_test_index(
        fixture: &TempKnowledge,
        format: TestIndexFormat,
        entries: Vec<KnowledgeIndexEntry>,
    ) {
        match format {
            TestIndexFormat::Missing => {}
            TestIndexFormat::Current => atomic_write_json(
                &fixture.index_path(),
                &IndexFile { entries },
            )
            .unwrap(),
            TestIndexFormat::Legacy => {
                atomic_write_json(&fixture.index_path(), &entries).unwrap()
            }
        }
    }

    fn corrupt_index_fixture(node_id: &str, with_node: bool) -> TempKnowledge {
        let fixture = TempKnowledge::new();
        fs::create_dir_all(nodes_dir(&fixture.paths)).unwrap();
        if with_node {
            atomic_write_json(&node_file_path(&fixture.paths, node_id), &test_node(node_id))
                .unwrap();
        }
        fs::write(fixture.index_path(), CORRUPT_INDEX_BYTES).unwrap();
        fixture
    }

    fn assert_parse_index<T>(result: CommandResult<T>) {
        let message = expect_knowledge_failed(result);
        assert!(message.contains("parse index"), "{message}");
    }

    #[test]
    fn corrupt_index_rejects_write_update_without_changing_node_or_index_bytes() {
        let node_id = "fact_corrupt_write_update";
        let fixture = corrupt_index_fixture(node_id, true);
        let node_path = node_file_path(&fixture.paths, node_id);
        let original_node = fs::read(&node_path).unwrap();
        let original_index = fs::read(fixture.index_path()).unwrap();

        assert_parse_index(write_inner_with_callbacks(
            &fixture.paths,
            test_write_input(node_id, "Updated title"),
            KnowledgeWriteOptions {
                bypass_reason: Some(KnowledgeBypassReason::Import),
                ..KnowledgeWriteOptions::default()
            },
            SnapshotMode::Normal,
            unexpected_snapshot_callback,
            unexpected_event_callback,
        ));

        assert_eq!(fs::read(node_path).unwrap(), original_node);
        assert_eq!(fs::read(fixture.index_path()).unwrap(), original_index);
    }

    #[test]
    fn corrupt_index_rejects_write_create_without_creating_node_or_changing_index_bytes() {
        let node_id = "fact_corrupt_write_create";
        let fixture = corrupt_index_fixture(node_id, false);
        let node_path = node_file_path(&fixture.paths, node_id);
        let original_index = fs::read(fixture.index_path()).unwrap();

        assert_parse_index(write_inner_with_callbacks(
            &fixture.paths,
            test_write_input(node_id, "Created title"),
            KnowledgeWriteOptions {
                bypass_reason: Some(KnowledgeBypassReason::Import),
                ..KnowledgeWriteOptions::default()
            },
            SnapshotMode::Normal,
            unexpected_snapshot_callback,
            unexpected_event_callback,
        ));

        assert!(!node_path.exists());
        assert_eq!(fs::read(fixture.index_path()).unwrap(), original_index);
    }

    #[test]
    fn corrupt_index_rejects_bookmark_without_changing_node_or_index_bytes() {
        let node_id = "fact_corrupt_bookmark";
        let fixture = corrupt_index_fixture(node_id, true);
        let node_path = node_file_path(&fixture.paths, node_id);
        let original_node = fs::read(&node_path).unwrap();
        let original_index = fs::read(fixture.index_path()).unwrap();

        assert_parse_index(set_bookmark_with_callbacks(
            &fixture.paths,
            node_id,
            true,
            unexpected_snapshot_callback,
            unexpected_event_callback,
        ));

        assert_eq!(fs::read(node_path).unwrap(), original_node);
        assert_eq!(fs::read(fixture.index_path()).unwrap(), original_index);
    }

    #[test]
    fn corrupt_index_rejects_correction_without_changing_node_or_index_bytes() {
        let node_id = "fact_corrupt_correction";
        let fixture = corrupt_index_fixture(node_id, true);
        let node_path = node_file_path(&fixture.paths, node_id);
        let original_node = fs::read(&node_path).unwrap();
        let original_index = fs::read(fixture.index_path()).unwrap();

        assert_parse_index(correct_node_with_callbacks(
            &fixture.paths,
            node_id,
            KnowledgeCorrectionPatch {
                title: Some("Corrected title".to_string()),
                summary: None,
                content: None,
                confidence: None,
            },
            unexpected_snapshot_callback,
            unexpected_event_callback,
        ));

        assert_eq!(fs::read(node_path).unwrap(), original_node);
        assert_eq!(fs::read(fixture.index_path()).unwrap(), original_index);
    }

    #[test]
    fn corrupt_index_rejects_delete_without_removing_node_or_changing_index_bytes() {
        let node_id = "fact_corrupt_delete";
        let fixture = corrupt_index_fixture(node_id, true);
        let node_path = node_file_path(&fixture.paths, node_id);
        let original_node = fs::read(&node_path).unwrap();
        let original_index = fs::read(fixture.index_path()).unwrap();

        assert_parse_index(delete_node_with_callbacks(
            &fixture.paths,
            node_id,
            unexpected_snapshot_callback,
            unexpected_event_callback,
        ));

        assert!(node_path.is_file());
        assert_eq!(fs::read(node_path).unwrap(), original_node);
        assert_eq!(fs::read(fixture.index_path()).unwrap(), original_index);
    }

    #[test]
    fn corrupt_second_index_read_rejects_auto_flip_before_node_write() {
        let node_id = "fact_corrupt_auto_flip";
        let fixture = TempKnowledge::new();
        fs::create_dir_all(nodes_dir(&fixture.paths)).unwrap();
        let mut node = test_node(node_id);
        node.access_count = DEFAULT_BOOKMARK_THRESHOLD - 1;
        let node_path = node_file_path(&fixture.paths, node_id);
        atomic_write_json(&node_path, &node).unwrap();
        install_test_index(
            &fixture,
            TestIndexFormat::Current,
            vec![index_entry_from_node(&node)],
        );

        // Model an index becoming corrupt after query_inner's successful initial read;
        // increment_access_count's flip-only read is the unsafe second-read boundary.
        assert_eq!(read_index(&fixture.paths).unwrap().entries.len(), 1);
        fs::write(fixture.index_path(), CORRUPT_INDEX_BYTES).unwrap();
        let original_node = fs::read(&node_path).unwrap();

        assert_parse_index(increment_access_count(&fixture.paths, node_id, None));

        assert_eq!(fs::read(node_path).unwrap(), original_node);
        assert_eq!(fs::read(fixture.index_path()).unwrap().as_slice(), CORRUPT_INDEX_BYTES);
    }

    #[test]
    fn successful_mutations_preserve_missing_current_and_legacy_index_reading() {
        let formats = [
            TestIndexFormat::Missing,
            TestIndexFormat::Current,
            TestIndexFormat::Legacy,
        ];
        let mutations = [
            TestMutation::WriteCreate,
            TestMutation::WriteUpdate,
            TestMutation::Bookmark,
            TestMutation::Correct,
            TestMutation::Delete,
        ];

        for format in formats {
            for mutation in mutations {
                let node_id = format!("fact_success_{format:?}_{mutation:?}").to_ascii_lowercase();
                let fixture = TempKnowledge::new();
                fs::create_dir_all(nodes_dir(&fixture.paths)).unwrap();
                let starts_with_node = !matches!(mutation, TestMutation::WriteCreate);
                let node = test_node(&node_id);
                if starts_with_node {
                    atomic_write_json(&node_file_path(&fixture.paths, &node_id), &node).unwrap();
                }
                let entries = if starts_with_node && format != TestIndexFormat::Missing {
                    vec![index_entry_from_node(&node)]
                } else {
                    Vec::new()
                };
                install_test_index(&fixture, format, entries);

                match mutation {
                    TestMutation::WriteCreate => {
                        let result = write_inner_with_callbacks(
                            &fixture.paths,
                            test_write_input(&node_id, "Created title"),
                            KnowledgeWriteOptions {
                                bypass_reason: Some(KnowledgeBypassReason::Import),
                                ..KnowledgeWriteOptions::default()
                            },
                            SnapshotMode::Normal,
                            test_snapshot_callback,
                            test_event_callback,
                        )
                        .unwrap();
                        assert!(result.ok && result.created);
                    }
                    TestMutation::WriteUpdate => {
                        let result = write_inner_with_callbacks(
                            &fixture.paths,
                            test_write_input(&node_id, "Updated title"),
                            KnowledgeWriteOptions {
                                bypass_reason: Some(KnowledgeBypassReason::Import),
                                ..KnowledgeWriteOptions::default()
                            },
                            SnapshotMode::Normal,
                            test_snapshot_callback,
                            test_event_callback,
                        )
                        .unwrap();
                        assert!(result.ok && !result.created);
                    }
                    TestMutation::Bookmark => assert!(set_bookmark_with_callbacks(
                        &fixture.paths,
                        &node_id,
                        true,
                        test_snapshot_callback,
                        test_event_callback,
                    )
                    .unwrap()),
                    TestMutation::Correct => assert!(correct_node_with_callbacks(
                        &fixture.paths,
                        &node_id,
                        KnowledgeCorrectionPatch {
                            title: Some("Corrected title".to_string()),
                            summary: None,
                            content: None,
                            confidence: None,
                        },
                        test_snapshot_callback,
                        test_event_callback,
                    )
                    .unwrap()),
                    TestMutation::Delete => assert!(delete_node_with_callbacks(
                        &fixture.paths,
                        &node_id,
                        test_snapshot_callback,
                        test_event_callback,
                    )
                    .unwrap()),
                }

                let index = read_index(&fixture.paths).unwrap();
                let entry = index.entries.iter().find(|entry| entry.node_id == node_id);
                let expected_entry = match mutation {
                    TestMutation::WriteCreate | TestMutation::WriteUpdate => true,
                    TestMutation::Bookmark | TestMutation::Correct => {
                        format != TestIndexFormat::Missing
                    }
                    TestMutation::Delete => false,
                };
                assert_eq!(entry.is_some(), expected_entry, "{format:?} / {mutation:?}");
                if let Some(entry) = entry {
                    match mutation {
                        TestMutation::WriteCreate => assert_eq!(entry.title, "Created title"),
                        TestMutation::WriteUpdate => assert_eq!(entry.title, "Updated title"),
                        TestMutation::Bookmark => assert!(entry.bookmarked),
                        TestMutation::Correct => assert_eq!(entry.title, "Corrected title"),
                        TestMutation::Delete => unreachable!(),
                    }
                }
                assert_eq!(
                    node_file_path(&fixture.paths, &node_id).is_file(),
                    !matches!(mutation, TestMutation::Delete),
                    "{format:?} / {mutation:?} node state",
                );
            }
        }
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
    };
    Ok(metadata.id)
}

fn read_registry(paths: &CodeDwellerPaths) -> CommandResult<KnowledgeRegistry> {
    ensure_dirs(paths)?;
    let path = registry_path(paths);
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let registry = default_registry();
            atomic_write_json(&path, &registry)?;
            return Ok(registry);
        }
        Err(error) => {
            return Err(CommandError::KnowledgeFailed(format!(
                "read registry {}: {error}",
                path.display()
            )));
        }
    };
    serde_json::from_str::<KnowledgeRegistry>(&raw).map_err(|error| {
        CommandError::KnowledgeFailed(format!("parse registry {}: {error}", path.display()))
    })
}

fn read_index(paths: &CodeDwellerPaths) -> CommandResult<IndexFile> {
    ensure_dirs(paths)?;
    let path = index_path(paths);
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(IndexFile {
                entries: Vec::new(),
            });
        }
        Err(error) => {
            return Err(CommandError::KnowledgeFailed(format!(
                "read index {}: {error}",
                path.display()
            )));
        }
    };

    // Keep typed parsing on the original bytes so duplicate fields are rejected.
    // Serde also accepts positional arrays for structs; those are not our current format.
    let current_parse = if raw.trim_start().starts_with('{') {
        serde_json::from_str::<IndexFile>(&raw).map_err(|error| error.to_string())
    } else {
        Err("expected a JSON object for the current index format".to_string())
    };
    let current_error = match current_parse {
        Ok(index) => return Ok(index),
        Err(error) => error,
    };

    match serde_json::from_str::<Vec<KnowledgeIndexEntry>>(&raw) {
        Ok(entries) => Ok(IndexFile { entries }),
        Err(legacy_error) => Err(CommandError::KnowledgeFailed(format!(
            "parse index {}: current format: {}; legacy format: {}",
            path.display(),
            current_error,
            legacy_error
        ))),
    }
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

fn string_arg(args: &BTreeMap<String, Value>, key: &str) -> Result<String, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .ok_or_else(|| format!("missing string argument '{key}'"))
}

fn command_error_to_string(error: CommandError) -> String {
    format!("{error:?}")
}
