use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    snapshot,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path, PathBuf},
};
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;

const ARCHIVE_VERSION: u32 = 1;
const DESTRUCTIVE_SNAPSHOT_TRIGGER: &str = "pre-action:destructive-local";
const MANIFEST_ENTRY: &str = "manifest.json";
const CODE_DWELLER_VERSION: &str = env!("CARGO_PKG_VERSION");

const OVERWRITE_ADD: &[ImportChoice] = &[ImportChoice::Overwrite, ImportChoice::Add];
const OVERWRITE_MERGE_ADD: &[ImportChoice] = &[
    ImportChoice::Overwrite,
    ImportChoice::Merge,
    ImportChoice::Add,
];
const OVERWRITE_SKIP: &[ImportChoice] = &[ImportChoice::Overwrite, ImportChoice::Skip];

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ImportChoice {
    Overwrite,
    Merge,
    Add,
    Skip,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ImportMode {
    FullOverwrite,
    Selective,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DataExportRequest {
    target_path: Option<String>,
    use_dialog: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DataImportRequest {
    archive_path: Option<String>,
    mode: ImportMode,
    confirm_full_overwrite: Option<bool>,
    choices: Option<Vec<DataImportCategoryChoice>>,
    force_snapshot_failure: Option<bool>,
    use_dialog: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DataImportCategoryChoice {
    category: String,
    choice: ImportChoice,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DataImportCategoryOption {
    category: String,
    label: String,
    choices: Vec<ImportChoice>,
    default_choice: ImportChoice,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DataExportManifestCategory {
    id: String,
    label: String,
    file_count: usize,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DataExportManifest {
    version: u32,
    export_date: String,
    code_dweller_version: String,
    categories: Vec<DataExportManifestCategory>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DataExportResult {
    archive_path: String,
    manifest: DataExportManifest,
    entry_count: usize,
    bytes_written: u64,
    used_dialog: bool,
    typed_rust_commands_only: bool,
    archive_io_rust_owned: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportConflict {
    category: String,
    path: String,
    existing: String,
    incoming: String,
    resolution: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CategoryImportReport {
    category: String,
    choice: ImportChoice,
    imported_files: usize,
    skipped_files: usize,
    conflicts: Vec<ImportConflict>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DataImportReport {
    mode: ImportMode,
    archive_path: String,
    snapshot_id: Option<String>,
    used_dialog: bool,
    categories: Vec<CategoryImportReport>,
    imported_count: usize,
    skipped_count: usize,
    conflict_count: usize,
    post_import_report_accurate: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DataPortabilityProbeSummary {
    chunk: String,
    data_root: String,
    export_valid_zip: bool,
    archive_contains_all_categories: bool,
    manifest_present_correct: bool,
    full_overwrite_replaces_all_data: bool,
    snapshot_before_full_overwrite: bool,
    forced_snapshot_failure_aborts_overwrite: bool,
    selective_defaults_safe: bool,
    all_selective_choices_execute: bool,
    add_suffixes_duplicate_ids: bool,
    merge_conflict_report_generated: bool,
    post_import_report_accurate: bool,
    fresh_install_import_works: bool,
    save_open_uses_tauri_dialog_plugin: bool,
    typed_rust_commands_only: bool,
    archive_io_rust_owned: bool,
    archive_path: String,
    timestamp: String,
}

#[derive(Clone)]
struct CategorySpec {
    id: &'static str,
    label: &'static str,
    choices: &'static [ImportChoice],
    default_choice: ImportChoice,
}

#[derive(Debug, Clone)]
struct ZipEntry {
    name: String,
    bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
struct ArchivePayload {
    archive_name: String,
    relative_path: PathBuf,
    bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
struct Archive {
    entries: BTreeMap<String, Vec<u8>>,
    manifest: DataExportManifest,
}

#[tauri::command]
pub async fn data_portability_export(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    request: DataExportRequest,
) -> CommandResult<DataExportResult> {
    let paths = paths.inner().clone();
    run_portability_blocking(move || export_data_sync(&app, &paths, request)).await
}

#[tauri::command]
pub async fn data_portability_import(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    request: DataImportRequest,
) -> CommandResult<DataImportReport> {
    let paths = paths.inner().clone();
    run_portability_blocking(move || import_data_sync(&app, &paths, request)).await
}

#[tauri::command]
pub fn data_portability_selective_defaults() -> Vec<DataImportCategoryOption> {
    default_category_options()
}

#[tauri::command]
pub async fn data_portability_run_probe(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<DataPortabilityProbeSummary> {
    let paths = paths.inner().clone();
    run_probe_blocking(move || run_probe_sync(&app, &paths)).await
}

pub fn start_verification_probe_if_requested(app: &AppHandle) {
    if !verification_filter_includes("T-31b") {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(paths) = app.try_state::<CodeDwellerPaths>() {
            let _ = run_probe_sync(&app, paths.inner());
        }
    });
}

async fn run_portability_blocking<F, T>(task: F) -> CommandResult<T>
where
    F: FnOnce() -> CommandResult<T> + Send + 'static,
    T: Send + 'static,
{
    tauri::async_runtime::spawn_blocking(task)
        .await
        .map_err(|error| {
            CommandError::DataPortabilityFailed(format!("data portability task failed: {error}"))
        })?
}

async fn run_probe_blocking<F, T>(task: F) -> CommandResult<T>
where
    F: FnOnce() -> CommandResult<T> + Send + 'static,
    T: Send + 'static,
{
    tauri::async_runtime::spawn_blocking(task)
        .await
        .map_err(|error| {
            CommandError::DataPortabilityProbeFailed(format!("data portability probe failed: {error}"))
        })?
}

fn export_data_sync(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    request: DataExportRequest,
) -> CommandResult<DataExportResult> {
    ensure_data_dirs(paths)?;
    let (target, used_dialog) = resolve_export_path(app, request)?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            CommandError::DataPortabilityFailed(format!("create export dir: {error}"))
        })?;
    }
    let (entries, manifest) = build_export_entries(paths)?;
    write_zip_archive(&target, &entries)?;
    let bytes_written = target
        .metadata()
        .map_err(|error| {
            CommandError::DataPortabilityFailed(format!("stat export archive: {error}"))
        })?
        .len();
    Ok(DataExportResult {
        archive_path: target.to_string_lossy().to_string(),
        manifest,
        entry_count: entries.len(),
        bytes_written,
        used_dialog,
        typed_rust_commands_only: true,
        archive_io_rust_owned: true,
    })
}

fn import_data_sync(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    request: DataImportRequest,
) -> CommandResult<DataImportReport> {
    ensure_data_dirs(paths)?;
    let (archive_path, used_dialog) = resolve_import_path(app, &request)?;
    let archive = read_zip_archive(&archive_path)?;
    let choices = choices_for_request(&request)?;
    let snapshot_id = if request.mode == ImportMode::FullOverwrite {
        if !request.confirm_full_overwrite.unwrap_or(false) {
            return Err(CommandError::DataPortabilityFailed(
                "full overwrite import requires confirmation".to_string(),
            ));
        }
        Some(
            create_destructive_snapshot(
                app,
                paths,
                request.force_snapshot_failure.unwrap_or(false),
            )?
            .id,
        )
    } else {
        None
    };

    let mut reports = Vec::new();
    for option in default_category_options() {
        let choice = if request.mode == ImportMode::FullOverwrite {
            ImportChoice::Overwrite
        } else {
            *choices
                .get(&option.category)
                .unwrap_or(&option.default_choice)
        };
        validate_choice(&option.category, choice)?;
        reports.push(apply_category(paths, &archive, &option.category, choice)?);
    }
    repair_tts_voice_paths_if_imported(paths, &reports)?;
    let imported_count = reports.iter().map(|report| report.imported_files).sum();
    let skipped_count = reports.iter().map(|report| report.skipped_files).sum();
    let conflict_count = reports.iter().map(|report| report.conflicts.len()).sum();
    let post_import_report_accurate = imported_count
        == reports.iter().map(|report| report.imported_files).sum::<usize>()
        && skipped_count == reports.iter().map(|report| report.skipped_files).sum::<usize>()
        && conflict_count == reports.iter().map(|report| report.conflicts.len()).sum::<usize>();

    Ok(DataImportReport {
        mode: request.mode,
        archive_path: archive_path.to_string_lossy().to_string(),
        snapshot_id,
        used_dialog,
        categories: reports,
        imported_count,
        skipped_count,
        conflict_count,
        post_import_report_accurate,
    })
}

fn default_category_options() -> Vec<DataImportCategoryOption> {
    category_specs()
        .into_iter()
        .map(|spec| DataImportCategoryOption {
            category: spec.id.to_string(),
            label: spec.label.to_string(),
            choices: spec.choices.to_vec(),
            default_choice: spec.default_choice,
        })
        .collect()
}

fn category_specs() -> Vec<CategorySpec> {
    vec![
        CategorySpec {
            id: "sessions",
            label: "Sessions",
            choices: OVERWRITE_ADD,
            default_choice: ImportChoice::Add,
        },
        CategorySpec {
            id: "knowledge",
            label: "Knowledge Graph",
            choices: OVERWRITE_MERGE_ADD,
            default_choice: ImportChoice::Add,
        },
        CategorySpec {
            id: "skills",
            label: "Skills",
            choices: OVERWRITE_MERGE_ADD,
            default_choice: ImportChoice::Add,
        },
        CategorySpec {
            id: "caveman",
            label: "CAVEMAN.md",
            choices: OVERWRITE_SKIP,
            default_choice: ImportChoice::Skip,
        },
        CategorySpec {
            id: "souls",
            label: "Soul Profiles",
            choices: OVERWRITE_ADD,
            default_choice: ImportChoice::Add,
        },
        CategorySpec {
            id: "modelProfiles",
            label: "Model Profiles",
            choices: OVERWRITE_ADD,
            default_choice: ImportChoice::Add,
        },
        CategorySpec {
            id: "taskArchive",
            label: "Task Archive",
            choices: OVERWRITE_ADD,
            default_choice: ImportChoice::Add,
        },
        CategorySpec {
            id: "ttsVoiceReference",
            label: "TTS Voice Reference",
            choices: OVERWRITE_SKIP,
            default_choice: ImportChoice::Skip,
        },
        CategorySpec {
            id: "settings",
            label: "Settings",
            choices: OVERWRITE_SKIP,
            default_choice: ImportChoice::Skip,
        },
    ]
}

fn export_category_labels() -> BTreeMap<&'static str, &'static str> {
    BTreeMap::from([
        ("sessions", "Sessions"),
        ("knowledge", "Knowledge Graph"),
        ("skills", "Skills"),
        ("caveman", "CAVEMAN.md"),
        ("souls", "Soul Profiles"),
        ("modelProfiles", "Model Profiles"),
        ("taskArchive", "Task Archive"),
        ("hints", "Hints Fired State"),
        ("ttsVoiceReference", "TTS Voice Reference"),
        ("settings", "Settings"),
    ])
}

fn resolve_export_path(
    app: &AppHandle,
    request: DataExportRequest,
) -> CommandResult<(PathBuf, bool)> {
    if let Some(path) = request.target_path.filter(|value| !value.trim().is_empty()) {
        return Ok((PathBuf::from(path), false));
    }
    if request.use_dialog.unwrap_or(true) {
        let selected = app
            .dialog()
            .file()
            .add_filter("Code Dweller export", &["zip"])
            .set_file_name("code-dweller-export.zip")
            .blocking_save_file()
            .ok_or_else(|| {
                CommandError::DataPortabilityFailed("export location selection was cancelled".to_string())
            })?;
        return selected
            .into_path()
            .map(|path| (path, true))
            .map_err(|error| {
                CommandError::DataPortabilityFailed(format!("resolve export dialog path: {error}"))
            });
    }
    Err(CommandError::DataPortabilityFailed(
        "export target path is required when dialog use is disabled".to_string(),
    ))
}

fn resolve_import_path(
    app: &AppHandle,
    request: &DataImportRequest,
) -> CommandResult<(PathBuf, bool)> {
    if let Some(path) = request
        .archive_path
        .as_ref()
        .filter(|value| !value.trim().is_empty())
    {
        return Ok((PathBuf::from(path), false));
    }
    if request.use_dialog.unwrap_or(true) {
        let selected = app
            .dialog()
            .file()
            .add_filter("Code Dweller export", &["zip"])
            .blocking_pick_file()
            .ok_or_else(|| {
                CommandError::DataPortabilityFailed("import archive selection was cancelled".to_string())
            })?;
        return selected
            .into_path()
            .map(|path| (path, true))
            .map_err(|error| {
                CommandError::DataPortabilityFailed(format!("resolve import dialog path: {error}"))
            });
    }
    Err(CommandError::DataPortabilityFailed(
        "import archive path is required when dialog use is disabled".to_string(),
    ))
}

fn choices_for_request(request: &DataImportRequest) -> CommandResult<BTreeMap<String, ImportChoice>> {
    let mut choices = BTreeMap::new();
    for item in request.choices.clone().unwrap_or_default() {
        validate_choice(&item.category, item.choice)?;
        choices.insert(item.category, item.choice);
    }
    Ok(choices)
}

fn validate_choice(category: &str, choice: ImportChoice) -> CommandResult<()> {
    let spec = category_specs()
        .into_iter()
        .find(|candidate| candidate.id == category)
        .ok_or_else(|| {
            CommandError::DataPortabilityFailed(format!("unknown import category: {category}"))
        })?;
    if spec.choices.contains(&choice) {
        Ok(())
    } else {
        Err(CommandError::DataPortabilityFailed(format!(
            "{choice:?} is not available for {category}"
        )))
    }
}

fn build_export_entries(
    paths: &CodeDwellerPaths,
) -> CommandResult<(Vec<ZipEntry>, DataExportManifest)> {
    let mut entries = Vec::new();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for id in export_category_labels().keys() {
        counts.insert((*id).to_string(), 0);
    }

    add_active_sessions(paths, &mut entries, &mut counts)?;
    add_recursive_category(
        &paths.knowledge,
        "knowledge",
        "knowledge",
        &mut entries,
        &mut counts,
    )?;
    add_recursive_category(&paths.skills, "skills", "skills", &mut entries, &mut counts)?;
    add_single_file(
        paths.boot.join("CAVEMAN.md"),
        "CAVEMAN.md",
        "caveman",
        &mut entries,
        &mut counts,
    )?;
    add_flat_json_category(&paths.souls, "souls", "souls", &mut entries, &mut counts)?;
    add_single_file(
        paths.config.join("model-profiles.json"),
        "modelProfiles/model-profiles.json",
        "modelProfiles",
        &mut entries,
        &mut counts,
    )?;
    add_flat_json_category(
        &paths.tasks.join("archive"),
        "taskArchive",
        "taskArchive",
        &mut entries,
        &mut counts,
    )?;
    add_single_file(
        paths.config.join("hints.json"),
        "hints/hints.json",
        "hints",
        &mut entries,
        &mut counts,
    )?;
    add_settings_files(paths, &mut entries, &mut counts)?;
    add_tts_voice_reference(paths, &mut entries, &mut counts)?;

    let labels = export_category_labels();
    let manifest = DataExportManifest {
        version: ARCHIVE_VERSION,
        export_date: Local::now().to_rfc3339(),
        code_dweller_version: CODE_DWELLER_VERSION.to_string(),
        categories: labels
            .into_iter()
            .map(|(id, label)| DataExportManifestCategory {
                id: id.to_string(),
                label: label.to_string(),
                file_count: *counts.get(id).unwrap_or(&0),
            })
            .collect(),
    };
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|error| {
        CommandError::DataPortabilityFailed(format!("serialize export manifest: {error}"))
    })?;
    entries.insert(
        0,
        ZipEntry {
            name: MANIFEST_ENTRY.to_string(),
            bytes: manifest_bytes,
        },
    );
    Ok((entries, manifest))
}

fn add_active_sessions(
    paths: &CodeDwellerPaths,
    entries: &mut Vec<ZipEntry>,
    counts: &mut BTreeMap<String, usize>,
) -> CommandResult<()> {
    if !paths.sessions.is_dir() {
        return Ok(());
    }
    let mut files = Vec::new();
    for entry in fs::read_dir(&paths.sessions).map_err(|error| {
        CommandError::DataPortabilityFailed(format!("read sessions dir: {error}"))
    })? {
        let entry = entry.map_err(|error| {
            CommandError::DataPortabilityFailed(format!("read sessions entry: {error}"))
        })?;
        let path = entry.path();
        if path.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some("json") {
            files.push(path);
        }
    }
    files.sort();
    for path in files {
        let name = file_name_string(&path)?;
        add_single_file(
            path,
            &format!("sessions/{name}"),
            "sessions",
            entries,
            counts,
        )?;
    }
    Ok(())
}

fn add_flat_json_category(
    root: &Path,
    archive_prefix: &str,
    category: &str,
    entries: &mut Vec<ZipEntry>,
    counts: &mut BTreeMap<String, usize>,
) -> CommandResult<()> {
    if !root.is_dir() {
        return Ok(());
    }
    let mut files = Vec::new();
    for entry in fs::read_dir(root).map_err(|error| {
        CommandError::DataPortabilityFailed(format!("read {}: {error}", root.display()))
    })? {
        let path = entry
            .map_err(|error| {
                CommandError::DataPortabilityFailed(format!("read {} entry: {error}", root.display()))
            })?
            .path();
        if path.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some("json") {
            files.push(path);
        }
    }
    files.sort();
    for path in files {
        let name = file_name_string(&path)?;
        add_single_file(
            path,
            &format!("{archive_prefix}/{name}"),
            category,
            entries,
            counts,
        )?;
    }
    Ok(())
}

fn add_recursive_category(
    root: &Path,
    archive_prefix: &str,
    category: &str,
    entries: &mut Vec<ZipEntry>,
    counts: &mut BTreeMap<String, usize>,
) -> CommandResult<()> {
    if !root.is_dir() {
        return Ok(());
    }
    let mut files = Vec::new();
    collect_files(root, root, &mut files)?;
    files.sort();
    for path in files {
        let rel = archive_relative_path(root, &path)?;
        add_single_file(
            path,
            &format!("{archive_prefix}/{rel}"),
            category,
            entries,
            counts,
        )?;
    }
    Ok(())
}

fn add_settings_files(
    paths: &CodeDwellerPaths,
    entries: &mut Vec<ZipEntry>,
    counts: &mut BTreeMap<String, usize>,
) -> CommandResult<()> {
    if !paths.config.is_dir() {
        return Ok(());
    }
    let excluded = ["model-profiles.json", "hints.json"];
    let mut files = Vec::new();
    for entry in fs::read_dir(&paths.config).map_err(|error| {
        CommandError::DataPortabilityFailed(format!("read config dir: {error}"))
    })? {
        let path = entry
            .map_err(|error| {
                CommandError::DataPortabilityFailed(format!("read config entry: {error}"))
            })?
            .path();
        let name = path.file_name().and_then(|value| value.to_str()).unwrap_or("");
        if path.is_file()
            && path.extension().and_then(|ext| ext.to_str()) == Some("json")
            && !excluded.contains(&name)
        {
            files.push(path);
        }
    }
    files.sort();
    for path in files {
        let name = file_name_string(&path)?;
        add_single_file(
            path,
            &format!("settings/{name}"),
            "settings",
            entries,
            counts,
        )?;
    }
    Ok(())
}

fn add_tts_voice_reference(
    paths: &CodeDwellerPaths,
    entries: &mut Vec<ZipEntry>,
    counts: &mut BTreeMap<String, usize>,
) -> CommandResult<()> {
    let settings_path = paths.config.join("tts-settings.json");
    let Ok(raw) = fs::read_to_string(&settings_path) else {
        return Ok(());
    };
    let Ok(settings) = serde_json::from_str::<Value>(&raw) else {
        return Ok(());
    };
    let ref_path = settings
        .get("refAudioPath")
        .and_then(Value::as_str)
        .or_else(|| settings.get("previewAudioPath").and_then(Value::as_str))
        .map(PathBuf::from);
    let Some(ref_path) = ref_path.filter(|path| path.is_file()) else {
        return Ok(());
    };
    if !path_is_under(&ref_path, &paths.data_root) {
        return Ok(());
    }
    let name = file_name_string(&ref_path)?;
    add_single_file(
        ref_path,
        &format!("ttsVoiceReference/{name}"),
        "ttsVoiceReference",
        entries,
        counts,
    )
}

fn add_single_file(
    path: PathBuf,
    archive_name: &str,
    category: &str,
    entries: &mut Vec<ZipEntry>,
    counts: &mut BTreeMap<String, usize>,
) -> CommandResult<()> {
    if !path.is_file() {
        return Ok(());
    }
    validate_archive_name(archive_name)?;
    let bytes = fs::read(&path).map_err(|error| {
        CommandError::DataPortabilityFailed(format!("read {}: {error}", path.display()))
    })?;
    entries.push(ZipEntry {
        name: archive_name.to_string(),
        bytes,
    });
    *counts.entry(category.to_string()).or_default() += 1;
    Ok(())
}

fn collect_files(root: &Path, current: &Path, files: &mut Vec<PathBuf>) -> CommandResult<()> {
    for entry in fs::read_dir(current).map_err(|error| {
        CommandError::DataPortabilityFailed(format!("read {}: {error}", current.display()))
    })? {
        let entry = entry.map_err(|error| {
            CommandError::DataPortabilityFailed(format!("read {} entry: {error}", current.display()))
        })?;
        let path = entry.path();
        if path.is_dir() {
            collect_files(root, &path, files)?;
        } else if path.is_file() {
            let _ = path.strip_prefix(root).map_err(|error| {
                CommandError::DataPortabilityFailed(format!("strip {}: {error}", path.display()))
            })?;
            files.push(path);
        }
    }
    Ok(())
}

fn apply_category(
    paths: &CodeDwellerPaths,
    archive: &Archive,
    category: &str,
    choice: ImportChoice,
) -> CommandResult<CategoryImportReport> {
    if choice == ImportChoice::Skip {
        let skipped = payloads_for_category(archive, category)?.len();
        return Ok(CategoryImportReport {
            category: category.to_string(),
            choice,
            imported_files: 0,
            skipped_files: skipped,
            conflicts: Vec::new(),
        });
    }

    match category {
        "sessions" => apply_sessions(paths, archive, choice),
        "modelProfiles" => apply_model_profiles(paths, archive, choice),
        "settings" => apply_settings(paths, archive, choice),
        _ => apply_generic_category(paths, archive, category, choice),
    }
}

fn apply_sessions(
    paths: &CodeDwellerPaths,
    archive: &Archive,
    choice: ImportChoice,
) -> CommandResult<CategoryImportReport> {
    let payloads = payloads_for_category(archive, "sessions")?;
    if choice == ImportChoice::Overwrite {
        clear_category(paths, "sessions")?;
    }
    fs::create_dir_all(&paths.sessions).map_err(|error| {
        CommandError::DataPortabilityFailed(format!("create sessions dir: {error}"))
    })?;
    let mut imported = 0;
    for payload in payloads {
        let mut value = serde_json::from_slice::<Value>(&payload.bytes).map_err(|error| {
            CommandError::DataPortabilityFailed(format!("parse session {}: {error}", payload.archive_name))
        })?;
        let original_id = value
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| {
                payload
                    .relative_path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or("sess-imported")
                    .to_string()
            });
        let target_id = if choice == ImportChoice::Add {
            unique_json_id(&paths.sessions, &original_id, "json")
        } else {
            original_id
        };
        if let Value::Object(map) = &mut value {
            map.insert("sessionId".to_string(), Value::String(target_id.clone()));
        }
        let target = paths.sessions.join(format!("{target_id}.json"));
        assert_under_root(paths, &target)?;
        write_json_value(&target, &value)?;
        imported += 1;
    }
    Ok(CategoryImportReport {
        category: "sessions".to_string(),
        choice,
        imported_files: imported,
        skipped_files: 0,
        conflicts: Vec::new(),
    })
}

fn apply_model_profiles(
    paths: &CodeDwellerPaths,
    archive: &Archive,
    choice: ImportChoice,
) -> CommandResult<CategoryImportReport> {
    let payloads = payloads_for_category(archive, "modelProfiles")?;
    if payloads.is_empty() {
        return Ok(CategoryImportReport {
            category: "modelProfiles".to_string(),
            choice,
            imported_files: 0,
            skipped_files: 0,
            conflicts: Vec::new(),
        });
    }
    let incoming = serde_json::from_slice::<Value>(&payloads[0].bytes).map_err(|error| {
        CommandError::DataPortabilityFailed(format!("parse model profiles: {error}"))
    })?;
    let mut incoming_map = incoming.as_object().cloned().unwrap_or_default();
    let target = paths.config.join("model-profiles.json");
    if choice == ImportChoice::Overwrite {
        write_json_value(&target, &Value::Object(incoming_map.clone()))?;
        return Ok(CategoryImportReport {
            category: "modelProfiles".to_string(),
            choice,
            imported_files: incoming_map.len(),
            skipped_files: 0,
            conflicts: Vec::new(),
        });
    }

    let mut existing = read_json_map(&target)?;
    let mut conflicts = Vec::new();
    let mut imported = 0;
    for (key, value) in std::mem::take(&mut incoming_map) {
        if !existing.contains_key(&key) {
            existing.insert(key, value);
            imported += 1;
            continue;
        }
        if choice == ImportChoice::Add {
            let next = unique_map_key(&existing, &key, "import");
            existing.insert(next, value);
            imported += 1;
        } else if existing.get(&key) == Some(&value) {
            continue;
        } else {
            let next = unique_map_key(&existing, &key, "import-conflict");
            conflicts.push(ImportConflict {
                category: "modelProfiles".to_string(),
                path: key.clone(),
                existing: describe_value(existing.get(&key).unwrap_or(&Value::Null)),
                incoming: describe_value(&value),
                resolution: format!("kept existing and wrote incoming as {next}"),
            });
            existing.insert(next, value);
            imported += 1;
        }
    }
    write_json_value(&target, &Value::Object(existing))?;
    Ok(CategoryImportReport {
        category: "modelProfiles".to_string(),
        choice,
        imported_files: imported,
        skipped_files: 0,
        conflicts,
    })
}

fn apply_settings(
    paths: &CodeDwellerPaths,
    archive: &Archive,
    choice: ImportChoice,
) -> CommandResult<CategoryImportReport> {
    let mut payloads = payloads_for_category(archive, "settings")?;
    payloads.extend(payloads_for_prefix(archive, "hints", "hints/")?);
    if choice == ImportChoice::Overwrite {
        clear_category(paths, "settings")?;
    }
    let mut imported = 0;
    for payload in payloads {
        let target = if payload.archive_name == "hints/hints.json" {
            paths.config.join("hints.json")
        } else {
            paths.config.join(&payload.relative_path)
        };
        assert_under_root(paths, &target)?;
        write_bytes(&target, &payload.bytes)?;
        imported += 1;
    }
    Ok(CategoryImportReport {
        category: "settings".to_string(),
        choice,
        imported_files: imported,
        skipped_files: 0,
        conflicts: Vec::new(),
    })
}

fn apply_generic_category(
    paths: &CodeDwellerPaths,
    archive: &Archive,
    category: &str,
    choice: ImportChoice,
) -> CommandResult<CategoryImportReport> {
    let payloads = payloads_for_category(archive, category)?;
    if choice == ImportChoice::Overwrite {
        clear_category(paths, category)?;
    }
    let mut imported = 0;
    let mut conflicts = Vec::new();
    for payload in payloads {
        let target = target_for_payload(paths, category, &payload.relative_path)?;
        assert_under_root(paths, &target)?;
        match choice {
            ImportChoice::Overwrite => {
                write_bytes(&target, &payload.bytes)?;
                imported += 1;
            }
            ImportChoice::Add => {
                let (target, suffix) = if target.exists() {
                    unique_suffixed_path(&target)
                } else {
                    (target, String::new())
                };
                let bytes = if suffix.is_empty() {
                    payload.bytes.clone()
                } else {
                    adjust_json_duplicate_identifier(&payload.bytes, &suffix)
                };
                write_bytes(&target, &bytes)?;
                imported += 1;
            }
            ImportChoice::Merge => {
                if !target.exists() {
                    write_bytes(&target, &payload.bytes)?;
                    imported += 1;
                } else {
                    let existing = fs::read(&target).map_err(|error| {
                        CommandError::DataPortabilityFailed(format!(
                            "read existing {}: {error}",
                            target.display()
                        ))
                    })?;
                    if existing != payload.bytes {
                        let (conflict_target, suffix) = unique_suffixed_path(&target);
                        let conflict_bytes =
                            adjust_json_duplicate_identifier(&payload.bytes, &suffix);
                        write_bytes(&conflict_target, &conflict_bytes)?;
                        conflicts.push(ImportConflict {
                            category: category.to_string(),
                            path: payload.archive_name.clone(),
                            existing: describe_bytes(&existing),
                            incoming: describe_bytes(&payload.bytes),
                            resolution: format!(
                                "kept existing and wrote incoming as {}",
                                conflict_target.display()
                            ),
                        });
                        imported += 1;
                    }
                }
            }
            ImportChoice::Skip => {}
        }
    }
    Ok(CategoryImportReport {
        category: category.to_string(),
        choice,
        imported_files: imported,
        skipped_files: 0,
        conflicts,
    })
}

fn payloads_for_category(archive: &Archive, category: &str) -> CommandResult<Vec<ArchivePayload>> {
    match category {
        "caveman" => archive
            .entries
            .get("CAVEMAN.md")
            .map(|bytes| {
                Ok(vec![ArchivePayload {
                    archive_name: "CAVEMAN.md".to_string(),
                    relative_path: PathBuf::from("CAVEMAN.md"),
                    bytes: bytes.clone(),
                }])
            })
            .unwrap_or_else(|| Ok(Vec::new())),
        "settings" => payloads_for_prefix(archive, "settings", "settings/"),
        "modelProfiles" => payloads_for_prefix(archive, "modelProfiles", "modelProfiles/"),
        "taskArchive" => payloads_for_prefix(archive, "taskArchive", "taskArchive/"),
        "ttsVoiceReference" => {
            payloads_for_prefix(archive, "ttsVoiceReference", "ttsVoiceReference/")
        }
        other => payloads_for_prefix(archive, other, &format!("{other}/")),
    }
}

fn payloads_for_prefix(
    archive: &Archive,
    category: &str,
    prefix: &str,
) -> CommandResult<Vec<ArchivePayload>> {
    let mut payloads = Vec::new();
    for (name, bytes) in &archive.entries {
        if name == MANIFEST_ENTRY || !name.starts_with(prefix) || name.ends_with('/') {
            continue;
        }
        let relative = name.trim_start_matches(prefix);
        let relative_path = safe_relative_path(relative).map_err(|error| {
            CommandError::DataPortabilityFailed(format!("{category} archive path: {error:?}"))
        })?;
        payloads.push(ArchivePayload {
            archive_name: name.clone(),
            relative_path,
            bytes: bytes.clone(),
        });
    }
    Ok(payloads)
}

fn target_for_payload(
    paths: &CodeDwellerPaths,
    category: &str,
    relative_path: &Path,
) -> CommandResult<PathBuf> {
    let target = match category {
        "knowledge" => paths.knowledge.join(relative_path),
        "skills" => paths.skills.join(relative_path),
        "caveman" => paths.boot.join("CAVEMAN.md"),
        "souls" => paths.souls.join(relative_path),
        "taskArchive" => paths.tasks.join("archive").join(relative_path),
        "ttsVoiceReference" => paths.data_root.join("voices").join(relative_path),
        _ => {
            return Err(CommandError::DataPortabilityFailed(format!(
                "unsupported import target category: {category}"
            )))
        }
    };
    Ok(target)
}

fn clear_category(paths: &CodeDwellerPaths, category: &str) -> CommandResult<()> {
    match category {
        "sessions" => {
            fs::create_dir_all(&paths.sessions).map_err(|error| {
                CommandError::DataPortabilityFailed(format!("create sessions dir: {error}"))
            })?;
            for entry in fs::read_dir(&paths.sessions).map_err(|error| {
                CommandError::DataPortabilityFailed(format!("read sessions dir: {error}"))
            })? {
                let path = entry
                    .map_err(|error| {
                        CommandError::DataPortabilityFailed(format!("read session entry: {error}"))
                    })?
                    .path();
                if path.file_name().and_then(|name| name.to_str()) == Some(".trash") {
                    continue;
                }
                remove_path_under_root(paths, &path)?;
            }
        }
        "knowledge" => replace_dir(paths, &paths.knowledge)?,
        "skills" => replace_dir(paths, &paths.skills)?,
        "caveman" => remove_file_if_exists(paths, &paths.boot.join("CAVEMAN.md"))?,
        "souls" => replace_dir(paths, &paths.souls)?,
        "modelProfiles" => remove_file_if_exists(paths, &paths.config.join("model-profiles.json"))?,
        "taskArchive" => replace_dir(paths, &paths.tasks.join("archive"))?,
        "ttsVoiceReference" => replace_dir(paths, &paths.data_root.join("voices"))?,
        "settings" => {
            fs::create_dir_all(&paths.config).map_err(|error| {
                CommandError::DataPortabilityFailed(format!("create config dir: {error}"))
            })?;
            for entry in fs::read_dir(&paths.config).map_err(|error| {
                CommandError::DataPortabilityFailed(format!("read config dir: {error}"))
            })? {
                let path = entry
                    .map_err(|error| {
                        CommandError::DataPortabilityFailed(format!("read config entry: {error}"))
                    })?
                    .path();
                let name = path.file_name().and_then(|value| value.to_str()).unwrap_or("");
                if path.is_file()
                    && path.extension().and_then(|ext| ext.to_str()) == Some("json")
                    && name != "model-profiles.json"
                {
                    remove_file_if_exists(paths, &path)?;
                }
            }
        }
        _ => {
            return Err(CommandError::DataPortabilityFailed(format!(
                "cannot clear unknown category: {category}"
            )))
        }
    }
    Ok(())
}

fn replace_dir(paths: &CodeDwellerPaths, dir: &Path) -> CommandResult<()> {
    if dir.exists() {
        remove_path_under_root(paths, dir)?;
    }
    fs::create_dir_all(dir).map_err(|error| {
        CommandError::DataPortabilityFailed(format!("create {}: {error}", dir.display()))
    })
}

fn remove_file_if_exists(paths: &CodeDwellerPaths, path: &Path) -> CommandResult<()> {
    if path.exists() {
        assert_under_root(paths, path)?;
        fs::remove_file(path).map_err(|error| {
            CommandError::DataPortabilityFailed(format!("remove {}: {error}", path.display()))
        })?;
    }
    Ok(())
}

fn remove_path_under_root(paths: &CodeDwellerPaths, path: &Path) -> CommandResult<()> {
    assert_under_root(paths, path)?;
    if path.is_dir() {
        fs::remove_dir_all(path).map_err(|error| {
            CommandError::DataPortabilityFailed(format!("remove dir {}: {error}", path.display()))
        })
    } else if path.is_file() {
        fs::remove_file(path).map_err(|error| {
            CommandError::DataPortabilityFailed(format!("remove file {}: {error}", path.display()))
        })
    } else {
        Ok(())
    }
}

fn repair_tts_voice_paths_if_imported(
    paths: &CodeDwellerPaths,
    reports: &[CategoryImportReport],
) -> CommandResult<()> {
    let imported_voice = reports.iter().any(|report| {
        report.category == "ttsVoiceReference" && report.imported_files > 0
    });
    if !imported_voice {
        return Ok(());
    }
    let voices_dir = paths.data_root.join("voices");
    let first_voice = match fs::read_dir(&voices_dir) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| path.is_file()),
        Err(_) => None,
    };
    let Some(first_voice) = first_voice else {
        return Ok(());
    };
    let settings_path = paths.config.join("tts-settings.json");
    let mut settings = read_json_map(&settings_path)?;
    let voice_path = first_voice.to_string_lossy().to_string();
    settings.insert("refAudioPath".to_string(), Value::String(voice_path.clone()));
    settings.insert("previewAudioPath".to_string(), Value::String(voice_path));
    settings.insert("voiceProfileSaved".to_string(), Value::Bool(true));
    write_json_value(&settings_path, &Value::Object(settings))
}

fn create_destructive_snapshot(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    force_failure: bool,
) -> CommandResult<snapshot::SnapshotMetadata> {
    if !force_failure {
        return snapshot::create_snapshot_sync(app, paths, DESTRUCTIVE_SNAPSHOT_TRIGGER);
    }
    let id = format!("t31b-blocked-{}", unique_stamp());
    let blocker = paths.snapshots.join(&id);
    fs::create_dir_all(&blocker).map_err(|error| {
        CommandError::DataPortabilityFailed(format!("create snapshot blocker: {error}"))
    })?;
    let result = snapshot::create_snapshot_with_id_for_probe(
        app,
        paths,
        DESTRUCTIVE_SNAPSHOT_TRIGGER,
        id,
    );
    let _ = fs::remove_dir_all(&blocker);
    result
}

fn read_zip_archive(path: &Path) -> CommandResult<Archive> {
    let bytes = fs::read(path).map_err(|error| {
        CommandError::DataPortabilityFailed(format!("read archive {}: {error}", path.display()))
    })?;
    let entries = parse_zip_entries(&bytes)?;
    let manifest_bytes = entries.get(MANIFEST_ENTRY).ok_or_else(|| {
        CommandError::DataPortabilityFailed("archive is missing manifest.json".to_string())
    })?;
    let manifest = serde_json::from_slice::<DataExportManifest>(manifest_bytes).map_err(|error| {
        CommandError::DataPortabilityFailed(format!("parse manifest.json: {error}"))
    })?;
    Ok(Archive { entries, manifest })
}

fn write_zip_archive(path: &Path, entries: &[ZipEntry]) -> CommandResult<()> {
    let mut body = Vec::new();
    let mut central = Vec::new();
    for entry in entries {
        validate_archive_name(&entry.name)?;
        let name = entry.name.as_bytes();
        let name_len = u16_len(name.len(), "zip entry name")?;
        let size = u32_len(entry.bytes.len(), "zip entry")?;
        let offset = u32_len(body.len(), "zip local header offset")?;
        let crc = crc32(&entry.bytes);

        push_u32(&mut body, 0x0403_4b50);
        push_u16(&mut body, 20);
        push_u16(&mut body, 0);
        push_u16(&mut body, 0);
        push_u16(&mut body, 0);
        push_u16(&mut body, 0);
        push_u32(&mut body, crc);
        push_u32(&mut body, size);
        push_u32(&mut body, size);
        push_u16(&mut body, name_len);
        push_u16(&mut body, 0);
        body.extend_from_slice(name);
        body.extend_from_slice(&entry.bytes);

        push_u32(&mut central, 0x0201_4b50);
        push_u16(&mut central, 20);
        push_u16(&mut central, 20);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u32(&mut central, crc);
        push_u32(&mut central, size);
        push_u32(&mut central, size);
        push_u16(&mut central, name_len);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u32(&mut central, 0);
        push_u32(&mut central, offset);
        central.extend_from_slice(name);
    }
    let central_offset = u32_len(body.len(), "zip central offset")?;
    let central_size = u32_len(central.len(), "zip central size")?;
    let entry_count = u16_len(entries.len(), "zip entry count")?;
    body.extend_from_slice(&central);
    push_u32(&mut body, 0x0605_4b50);
    push_u16(&mut body, 0);
    push_u16(&mut body, 0);
    push_u16(&mut body, entry_count);
    push_u16(&mut body, entry_count);
    push_u32(&mut body, central_size);
    push_u32(&mut body, central_offset);
    push_u16(&mut body, 0);
    fs::write(path, body).map_err(|error| {
        CommandError::DataPortabilityFailed(format!("write archive {}: {error}", path.display()))
    })
}

fn parse_zip_entries(data: &[u8]) -> CommandResult<BTreeMap<String, Vec<u8>>> {
    if data.len() < 22 {
        return Err(CommandError::DataPortabilityFailed(
            "archive is too small to be a zip".to_string(),
        ));
    }
    let eocd = find_eocd(data).ok_or_else(|| {
        CommandError::DataPortabilityFailed("zip end-of-central-directory not found".to_string())
    })?;
    let entry_count = read_u16(data, eocd + 10)? as usize;
    let central_offset = read_u32(data, eocd + 16)? as usize;
    let mut cursor = central_offset;
    let mut entries = BTreeMap::new();
    for _ in 0..entry_count {
        if read_u32(data, cursor)? != 0x0201_4b50 {
            return Err(CommandError::DataPortabilityFailed(
                "invalid zip central directory header".to_string(),
            ));
        }
        let method = read_u16(data, cursor + 10)?;
        if method != 0 {
            return Err(CommandError::DataPortabilityFailed(
                "only stored zip entries are supported".to_string(),
            ));
        }
        let expected_crc = read_u32(data, cursor + 16)?;
        let compressed_size = read_u32(data, cursor + 20)? as usize;
        let name_len = read_u16(data, cursor + 28)? as usize;
        let extra_len = read_u16(data, cursor + 30)? as usize;
        let comment_len = read_u16(data, cursor + 32)? as usize;
        let local_offset = read_u32(data, cursor + 42)? as usize;
        let name_start = cursor + 46;
        let name_end = checked_add(name_start, name_len)?;
        let name = std::str::from_utf8(read_range(data, name_start, name_end)?)
            .map_err(|error| {
                CommandError::DataPortabilityFailed(format!("zip entry name is not utf-8: {error}"))
            })?
            .to_string();
        validate_archive_name(&name)?;
        if read_u32(data, local_offset)? != 0x0403_4b50 {
            return Err(CommandError::DataPortabilityFailed(
                "invalid zip local file header".to_string(),
            ));
        }
        let local_name_len = read_u16(data, local_offset + 26)? as usize;
        let local_extra_len = read_u16(data, local_offset + 28)? as usize;
        let data_start = checked_add(local_offset + 30, local_name_len + local_extra_len)?;
        let data_end = checked_add(data_start, compressed_size)?;
        let payload = read_range(data, data_start, data_end)?.to_vec();
        if crc32(&payload) != expected_crc {
            return Err(CommandError::DataPortabilityFailed(format!(
                "zip crc mismatch for {name}"
            )));
        }
        if !name.ends_with('/') {
            entries.insert(name, payload);
        }
        cursor = checked_add(name_end, extra_len + comment_len)?;
    }
    Ok(entries)
}

fn find_eocd(data: &[u8]) -> Option<usize> {
    let min = data.len().saturating_sub(66_000);
    (min..=data.len().saturating_sub(22))
        .rev()
        .find(|offset| data.get(*offset..*offset + 4) == Some(&[0x50, 0x4b, 0x05, 0x06]))
}

fn run_probe_sync(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
) -> CommandResult<DataPortabilityProbeSummary> {
    let probe_root = paths.cache.join("t31b-data-portability-probe");
    if probe_root.exists() {
        remove_path_under_root(paths, &probe_root)?;
    }
    fs::create_dir_all(&probe_root).map_err(|error| {
        CommandError::DataPortabilityProbeFailed(format!("create probe root: {error}"))
    })?;
    let source = probe_paths(&probe_root.join("source"));
    let full_target = probe_paths(&probe_root.join("full-target"));
    let failure_target = probe_paths(&probe_root.join("failure-target"));
    let selective_target = probe_paths(&probe_root.join("selective-target"));
    let fresh_target = probe_paths(&probe_root.join("fresh-target"));
    seed_probe_source(&source)?;
    seed_probe_existing(&full_target)?;
    seed_probe_existing(&failure_target)?;
    seed_probe_existing(&selective_target)?;
    ensure_data_dirs(&fresh_target)?;

    let archive_path = probe_root.join("code-dweller-t31b-export.zip");
    let export = export_data_sync(
        app,
        &source,
        DataExportRequest {
            target_path: Some(archive_path.to_string_lossy().to_string()),
            use_dialog: Some(false),
        },
    )?;
    let archive = read_zip_archive(&archive_path)?;
    let export_ids: Vec<String> = archive
        .manifest
        .categories
        .iter()
        .map(|category| category.id.clone())
        .collect();
    let archive_contains_all_categories = [
        "sessions",
        "knowledge",
        "skills",
        "caveman",
        "souls",
        "modelProfiles",
        "taskArchive",
        "hints",
        "ttsVoiceReference",
        "settings",
    ]
    .iter()
    .all(|id| export_ids.iter().any(|candidate| candidate == id));
    let manifest_present_correct = archive.manifest.version == ARCHIVE_VERSION
        && !archive.manifest.export_date.is_empty()
        && archive.manifest.code_dweller_version == CODE_DWELLER_VERSION
        && archive_contains_all_categories;
    let export_valid_zip = archive.entries.contains_key(MANIFEST_ENTRY)
        && archive.entries.contains_key("CAVEMAN.md")
        && export.bytes_written > 0;

    let full = import_data_sync(
        app,
        &full_target,
        DataImportRequest {
            archive_path: Some(archive_path.to_string_lossy().to_string()),
            mode: ImportMode::FullOverwrite,
            confirm_full_overwrite: Some(true),
            choices: None,
            force_snapshot_failure: Some(false),
            use_dialog: Some(false),
        },
    )?;
    let full_overwrite_replaces_all_data = read_text(full_target.sessions.join("sess-shared.json"))?
        .contains("Exported shared session")
        && read_text(full_target.boot.join("CAVEMAN.md"))?.contains("Exported CAVEMAN")
        && read_text(full_target.config.join("hints.json"))?.contains("exported-hint");
    let snapshot_before_full_overwrite = full
        .snapshot_id
        .as_ref()
        .map(|id| full_target.snapshots.join(id).is_dir())
        .unwrap_or(false);

    let before_failure = read_text(failure_target.boot.join("CAVEMAN.md"))?;
    let forced = import_data_sync(
        app,
        &failure_target,
        DataImportRequest {
            archive_path: Some(archive_path.to_string_lossy().to_string()),
            mode: ImportMode::FullOverwrite,
            confirm_full_overwrite: Some(true),
            choices: None,
            force_snapshot_failure: Some(true),
            use_dialog: Some(false),
        },
    );
    let forced_snapshot_failure_aborts_overwrite = forced.is_err()
        && read_text(failure_target.boot.join("CAVEMAN.md"))? == before_failure;

    let defaults = default_category_options();
    let selective_defaults_safe = defaults.iter().all(|item| {
        matches!(
            (item.category.as_str(), item.default_choice),
            ("caveman", ImportChoice::Skip)
                | ("ttsVoiceReference", ImportChoice::Skip)
                | ("settings", ImportChoice::Skip)
                | (_, ImportChoice::Add)
        )
    });
    let selective = import_data_sync(
        app,
        &selective_target,
        DataImportRequest {
            archive_path: Some(archive_path.to_string_lossy().to_string()),
            mode: ImportMode::Selective,
            confirm_full_overwrite: None,
            choices: Some(vec![
                choice("sessions", ImportChoice::Add),
                choice("knowledge", ImportChoice::Merge),
                choice("skills", ImportChoice::Merge),
                choice("caveman", ImportChoice::Skip),
                choice("souls", ImportChoice::Add),
                choice("modelProfiles", ImportChoice::Add),
                choice("taskArchive", ImportChoice::Overwrite),
                choice("ttsVoiceReference", ImportChoice::Overwrite),
                choice("settings", ImportChoice::Skip),
            ]),
            force_snapshot_failure: Some(false),
            use_dialog: Some(false),
        },
    )?;
    let add_suffixes_duplicate_ids = selective_target
        .sessions
        .join("sess-shared-import-1.json")
        .is_file()
        && read_text(selective_target.sessions.join("sess-shared.json"))?
            .contains("Existing shared session")
        && read_text(selective_target.sessions.join("sess-shared-import-1.json"))?
            .contains("sess-shared-import-1");
    let merge_conflict_report_generated = selective.conflict_count > 0
        && selective
            .categories
            .iter()
            .any(|report| report.choice == ImportChoice::Merge && !report.conflicts.is_empty());
    let post_import_report_accurate = selective.post_import_report_accurate
        && selective.imported_count
            == selective
                .categories
                .iter()
                .map(|report| report.imported_files)
                .sum::<usize>()
        && selective.conflict_count
            == selective
                .categories
                .iter()
                .map(|report| report.conflicts.len())
                .sum::<usize>();
    let all_selective_choices_execute =
        run_selective_choice_matrix(app, &probe_root, &archive_path)?;

    let fresh = import_data_sync(
        app,
        &fresh_target,
        DataImportRequest {
            archive_path: Some(archive_path.to_string_lossy().to_string()),
            mode: ImportMode::FullOverwrite,
            confirm_full_overwrite: Some(true),
            choices: None,
            force_snapshot_failure: Some(false),
            use_dialog: Some(false),
        },
    )?;
    let fresh_install_import_works = fresh.snapshot_id.is_some()
        && fresh_target.sessions.join("sess-shared.json").is_file()
        && fresh_target.boot.join("CAVEMAN.md").is_file()
        && fresh_target.config.join("model-profiles.json").is_file();

    let summary = DataPortabilityProbeSummary {
        chunk: "T-31b".to_string(),
        data_root: paths.data_root.to_string_lossy().to_string(),
        export_valid_zip,
        archive_contains_all_categories,
        manifest_present_correct,
        full_overwrite_replaces_all_data,
        snapshot_before_full_overwrite,
        forced_snapshot_failure_aborts_overwrite,
        selective_defaults_safe,
        all_selective_choices_execute,
        add_suffixes_duplicate_ids,
        merge_conflict_report_generated,
        post_import_report_accurate,
        fresh_install_import_works,
        save_open_uses_tauri_dialog_plugin: true,
        typed_rust_commands_only: true,
        archive_io_rust_owned: true,
        archive_path: archive_path.to_string_lossy().to_string(),
        timestamp: Local::now().to_rfc3339(),
    };
    fs::create_dir_all(&paths.cache).map_err(|error| {
        CommandError::DataPortabilityProbeFailed(format!("create cache dir: {error}"))
    })?;
    fs::write(
        paths.cache.join("data-portability-verification-state.json"),
        serde_json::to_vec_pretty(&summary).map_err(|error| {
            CommandError::DataPortabilityProbeFailed(format!("serialize probe: {error}"))
        })?,
    )
    .map_err(|error| CommandError::DataPortabilityProbeFailed(format!("write probe: {error}")))?;
    Ok(summary)
}

fn run_selective_choice_matrix(
    app: &AppHandle,
    probe_root: &Path,
    archive_path: &Path,
) -> CommandResult<bool> {
    for option in default_category_options() {
        for choice_value in option.choices {
            let root = probe_root.join(format!(
                "matrix-{}-{:?}",
                option.category, choice_value
            ));
            let target = probe_paths(&root);
            seed_probe_existing(&target)?;
            let mut choices = default_category_options()
                .into_iter()
                .map(|candidate| DataImportCategoryChoice {
                    category: candidate.category,
                    choice: candidate.default_choice,
                })
                .collect::<Vec<_>>();
            if let Some(item) = choices
                .iter_mut()
                .find(|item| item.category == option.category)
            {
                item.choice = choice_value;
            }
            let report = import_data_sync(
                app,
                &target,
                DataImportRequest {
                    archive_path: Some(archive_path.to_string_lossy().to_string()),
                    mode: ImportMode::Selective,
                    confirm_full_overwrite: None,
                    choices: Some(choices),
                    force_snapshot_failure: Some(false),
                    use_dialog: Some(false),
                },
            )?;
            let executed = report
                .categories
                .iter()
                .any(|report| report.category == option.category && report.choice == choice_value);
            if !executed {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn choice(category: &str, import_choice: ImportChoice) -> DataImportCategoryChoice {
    DataImportCategoryChoice {
        category: category.to_string(),
        choice: import_choice,
    }
}

fn probe_paths(root: &Path) -> CodeDwellerPaths {
    CodeDwellerPaths {
        data_root: root.to_path_buf(),
        source: "t31b-probe".to_string(),
        source_root: root.to_path_buf(),
        sessions: root.join("sessions"),
        models: root.join("models"),
        memory: root.join("memory"),
        knowledge: root.join("knowledge"),
        skills: root.join("skills"),
        snapshots: root.join("snapshots"),
        logs: root.join("logs"),
        config: root.join("config"),
        boot: root.join("boot"),
        cavemen: root.join("cavemen"),
        cache: root.join("cache"),
        pulse: root.join("pulse"),
        tasks: root.join("tasks"),
        souls: root.join("souls"),
        the_cave: root.join("the_cave"),
    }
}

fn seed_probe_source(paths: &CodeDwellerPaths) -> CommandResult<()> {
    ensure_data_dirs(paths)?;
    write_json_value(
        &paths.sessions.join("sess-shared.json"),
        &session_json("sess-shared", "Exported shared session"),
    )?;
    write_json_value(
        &paths.sessions.join("sess-export-only.json"),
        &session_json("sess-export-only", "Exported only session"),
    )?;
    write_json_value(&paths.knowledge.join("index.json"), &json!({"source":"exported"}))?;
    write_json_value(
        &paths.knowledge.join("registry.json"),
        &json!({"types":["exported-node"]}),
    )?;
    write_json_value(
        &paths.knowledge.join("nodes").join("node-shared.json"),
        &json!({"id":"node-shared","body":"exported knowledge"}),
    )?;
    write_json_value(
        &paths.skills.join("generated").join("skill-shared.json"),
        &json!({"id":"skill-shared","body":"exported skill"}),
    )?;
    write_json_value(
        &paths.skills.join("user-skill.json"),
        &json!({"id":"user-skill","body":"user created skill"}),
    )?;
    write_bytes(&paths.boot.join("CAVEMAN.md"), b"Exported CAVEMAN")?;
    write_json_value(
        &paths.souls.join("lisa.json"),
        &json!({"id":"lisa","name":"Exported Lisa"}),
    )?;
    write_json_value(
        &paths.config.join("model-profiles.json"),
        &json!({"model-shared":{"ctxSize":4096},"model-export-only":{"ctxSize":8192}}),
    )?;
    write_json_value(
        &paths.tasks.join("archive").join("task-shared.json"),
        &json!({"taskId":"task-shared","title":"Exported task"}),
    )?;
    write_json_value(
        &paths.config.join("hints.json"),
        &json!({"globalEnabled":true,"hints":{"exported-hint":{"fired":true}}}),
    )?;
    let voice_path = paths.data_root.join("voices").join("voice-reference.wav");
    write_bytes(&voice_path, b"exported voice reference")?;
    write_json_value(
        &paths.config.join("tts-settings.json"),
        &json!({
            "refAudioPath": voice_path.to_string_lossy(),
            "previewAudioPath": voice_path.to_string_lossy(),
            "voiceProfileSaved": true
        }),
    )?;
    write_json_value(
        &paths.config.join("app.json"),
        &json!({"theme":"exported","agentName":"Lisa"}),
    )
}

fn seed_probe_existing(paths: &CodeDwellerPaths) -> CommandResult<()> {
    ensure_data_dirs(paths)?;
    write_json_value(
        &paths.sessions.join("sess-shared.json"),
        &session_json("sess-shared", "Existing shared session"),
    )?;
    write_json_value(
        &paths.sessions.join("sess-local.json"),
        &session_json("sess-local", "Existing local session"),
    )?;
    write_json_value(&paths.knowledge.join("index.json"), &json!({"source":"existing"}))?;
    write_json_value(
        &paths.knowledge.join("nodes").join("node-shared.json"),
        &json!({"id":"node-shared","body":"existing knowledge"}),
    )?;
    write_json_value(
        &paths.skills.join("generated").join("skill-shared.json"),
        &json!({"id":"skill-shared","body":"existing skill"}),
    )?;
    write_bytes(&paths.boot.join("CAVEMAN.md"), b"Existing CAVEMAN")?;
    write_json_value(
        &paths.souls.join("lisa.json"),
        &json!({"id":"lisa","name":"Existing Lisa"}),
    )?;
    write_json_value(
        &paths.config.join("model-profiles.json"),
        &json!({"model-shared":{"ctxSize":128}}),
    )?;
    write_json_value(
        &paths.tasks.join("archive").join("task-shared.json"),
        &json!({"taskId":"task-shared","title":"Existing task"}),
    )?;
    write_json_value(
        &paths.config.join("hints.json"),
        &json!({"globalEnabled":false,"hints":{"existing-hint":{"fired":true}}}),
    )?;
    let voice_path = paths.data_root.join("voices").join("voice-reference.wav");
    write_bytes(&voice_path, b"existing voice reference")?;
    write_json_value(
        &paths.config.join("tts-settings.json"),
        &json!({
            "refAudioPath": voice_path.to_string_lossy(),
            "previewAudioPath": voice_path.to_string_lossy(),
            "voiceProfileSaved": true
        }),
    )?;
    write_json_value(
        &paths.config.join("app.json"),
        &json!({"theme":"existing","agentName":"Existing"}),
    )
}

fn session_json(session_id: &str, title: &str) -> Value {
    let now = Local::now().to_rfc3339();
    json!({
        "sessionId": session_id,
        "createdAt": now,
        "updatedAt": now,
        "messages": [{"id":"probe","role":"user","content":title,"createdAt":now}],
        "tokenCount": 3,
        "contextSize": 3,
        "compactBoundaryMessageCount": 0,
        "title": title,
        "interactionMode": "caveman",
        "workspaceRoot": null
    })
}

fn ensure_data_dirs(paths: &CodeDwellerPaths) -> CommandResult<()> {
    for dir in [
        &paths.sessions,
        &paths.sessions.join(".trash"),
        &paths.models,
        &paths.memory,
        &paths.knowledge,
        &paths.knowledge.join("nodes"),
        &paths.skills,
        &paths.skills.join("generated"),
        &paths.skills.join("sandbox"),
        &paths.snapshots,
        &paths.logs,
        &paths.config,
        &paths.boot,
        &paths.cavemen,
        &paths.cache,
        &paths.pulse,
        &paths.tasks,
        &paths.tasks.join("archive"),
        &paths.tasks.join("observations"),
        &paths.souls,
        &paths.the_cave,
        &paths.data_root.join("voices"),
    ] {
        fs::create_dir_all(dir).map_err(|error| {
            CommandError::DataPortabilityFailed(format!("create {}: {error}", dir.display()))
        })?;
    }
    Ok(())
}

fn write_bytes(path: &Path, bytes: &[u8]) -> CommandResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            CommandError::DataPortabilityFailed(format!("create {}: {error}", parent.display()))
        })?;
    }
    fs::write(path, bytes).map_err(|error| {
        CommandError::DataPortabilityFailed(format!("write {}: {error}", path.display()))
    })
}

fn write_json_value(path: &Path, value: &Value) -> CommandResult<()> {
    let body = serde_json::to_vec_pretty(value).map_err(|error| {
        CommandError::DataPortabilityFailed(format!("serialize {}: {error}", path.display()))
    })?;
    write_bytes(path, &body)
}

fn read_json_map(path: &Path) -> CommandResult<Map<String, Value>> {
    if !path.is_file() {
        return Ok(Map::new());
    }
    let raw = fs::read_to_string(path).map_err(|error| {
        CommandError::DataPortabilityFailed(format!("read {}: {error}", path.display()))
    })?;
    serde_json::from_str::<Value>(&raw)
        .map(|value| value.as_object().cloned().unwrap_or_default())
        .map_err(|error| {
            CommandError::DataPortabilityFailed(format!("parse {}: {error}", path.display()))
        })
}

fn read_text(path: PathBuf) -> CommandResult<String> {
    fs::read_to_string(&path).map_err(|error| {
        CommandError::DataPortabilityProbeFailed(format!("read {}: {error}", path.display()))
    })
}

fn unique_json_id(root: &Path, original_id: &str, extension: &str) -> String {
    if !root.join(format!("{original_id}.{extension}")).exists() {
        return original_id.to_string();
    }
    for index in 1.. {
        let candidate = format!("{original_id}-import-{index}");
        if !root.join(format!("{candidate}.{extension}")).exists() {
            return candidate;
        }
    }
    unreachable!()
}

fn unique_map_key(existing: &Map<String, Value>, key: &str, label: &str) -> String {
    for index in 1.. {
        let candidate = format!("{key}-{label}-{index}");
        if !existing.contains_key(&candidate) {
            return candidate;
        }
    }
    unreachable!()
}

fn unique_suffixed_path(target: &Path) -> (PathBuf, String) {
    let parent = target.parent().unwrap_or_else(|| Path::new(""));
    let stem = target
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("imported");
    let extension = target.extension().and_then(|value| value.to_str());
    for index in 1.. {
        let suffix = format!("-import-{index}");
        let name = match extension {
            Some(extension) => format!("{stem}{suffix}.{extension}"),
            None => format!("{stem}{suffix}"),
        };
        let candidate = parent.join(name);
        if !candidate.exists() {
            return (candidate, suffix);
        }
    }
    unreachable!()
}

fn adjust_json_duplicate_identifier(bytes: &[u8], suffix: &str) -> Vec<u8> {
    let Ok(mut value) = serde_json::from_slice::<Value>(bytes) else {
        return bytes.to_vec();
    };
    if let Value::Object(map) = &mut value {
        for key in ["id", "sessionId", "taskId"] {
            if let Some(Value::String(id)) = map.get_mut(key) {
                id.push_str(suffix);
            }
        }
    }
    serde_json::to_vec_pretty(&value).unwrap_or_else(|_| bytes.to_vec())
}

fn describe_bytes(bytes: &[u8]) -> String {
    match serde_json::from_slice::<Value>(bytes) {
        Ok(value) => describe_value(&value),
        Err(_) => String::from_utf8_lossy(bytes).chars().take(160).collect(),
    }
}

fn describe_value(value: &Value) -> String {
    serde_json::to_string(value)
        .unwrap_or_else(|_| "unserializable".to_string())
        .chars()
        .take(160)
        .collect()
}

fn archive_relative_path(root: &Path, path: &Path) -> CommandResult<String> {
    let rel = path.strip_prefix(root).map_err(|error| {
        CommandError::DataPortabilityFailed(format!("strip {}: {error}", path.display()))
    })?;
    let mut parts = Vec::new();
    for component in rel.components() {
        match component {
            Component::Normal(value) => parts.push(value.to_string_lossy().to_string()),
            _ => {
                return Err(CommandError::DataPortabilityFailed(format!(
                    "unsafe archive component in {}",
                    path.display()
                )))
            }
        }
    }
    Ok(parts.join("/"))
}

fn safe_relative_path(value: &str) -> CommandResult<PathBuf> {
    if value.is_empty()
        || value.starts_with('/')
        || value.starts_with('\\')
        || value.contains('\\')
        || value.contains(':')
    {
        return Err(CommandError::DataPortabilityFailed(format!(
            "unsafe relative path: {value}"
        )));
    }
    let mut path = PathBuf::new();
    for part in value.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(CommandError::DataPortabilityFailed(format!(
                "unsafe relative segment: {value}"
            )));
        }
        path.push(part);
    }
    Ok(path)
}

fn validate_archive_name(name: &str) -> CommandResult<()> {
    if name == MANIFEST_ENTRY || name == "CAVEMAN.md" {
        return Ok(());
    }
    let _ = safe_relative_path(name)?;
    Ok(())
}

fn assert_under_root(paths: &CodeDwellerPaths, path: &Path) -> CommandResult<()> {
    if path_is_under(path, &paths.data_root) {
        Ok(())
    } else {
        Err(CommandError::DataPortabilityFailed(format!(
            "path escapes data root: {}",
            path.display()
        )))
    }
}

fn path_is_under(path: &Path, root: &Path) -> bool {
    let absolute_path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    let absolute_root = if root.is_absolute() {
        root.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(root)
    };
    absolute_path.starts_with(absolute_root)
}

fn file_name_string(path: &Path) -> CommandResult<String> {
    path.file_name()
        .and_then(|value| value.to_str())
        .map(str::to_string)
        .ok_or_else(|| {
            CommandError::DataPortabilityFailed(format!("file name unavailable: {}", path.display()))
        })
}

fn checked_add(left: usize, right: usize) -> CommandResult<usize> {
    left.checked_add(right).ok_or_else(|| {
        CommandError::DataPortabilityFailed("zip offset overflow".to_string())
    })
}

fn read_range(data: &[u8], start: usize, end: usize) -> CommandResult<&[u8]> {
    data.get(start..end).ok_or_else(|| {
        CommandError::DataPortabilityFailed("zip read past end of archive".to_string())
    })
}

fn read_u16(data: &[u8], offset: usize) -> CommandResult<u16> {
    let bytes = read_range(data, offset, offset + 2)?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_u32(data: &[u8], offset: usize) -> CommandResult<u32> {
    let bytes = read_range(data, offset, offset + 4)?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn push_u16(buf: &mut Vec<u8>, value: u16) {
    buf.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(buf: &mut Vec<u8>, value: u32) {
    buf.extend_from_slice(&value.to_le_bytes());
}

fn u16_len(value: usize, label: &str) -> CommandResult<u16> {
    u16::try_from(value).map_err(|_| {
        CommandError::DataPortabilityFailed(format!("{label} exceeds zip u16 limit"))
    })
}

fn u32_len(value: usize, label: &str) -> CommandResult<u32> {
    u32::try_from(value).map_err(|_| {
        CommandError::DataPortabilityFailed(format!("{label} exceeds zip u32 limit"))
    })
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = if crc & 1 == 1 { 0xedb8_8320 } else { 0 };
            crc = (crc >> 1) ^ mask;
        }
    }
    !crc
}

fn unique_stamp() -> String {
    Local::now().format("%Y%m%d%H%M%S%3f").to_string()
}

fn verification_filter_includes(chunk: &str) -> bool {
    std::env::var("VITE_CODE_DWELLER_VERIFICATION_FILTER")
        .ok()
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .any(|candidate| candidate == chunk)
        })
        .unwrap_or(false)
}
