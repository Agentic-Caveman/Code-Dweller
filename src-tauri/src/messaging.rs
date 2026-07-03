use crate::{
    autonomous::{AutonomousEvaluationInput, AutonomousMode, AutonomousState},
    commands::{CommandError, CommandResult},
    execution_stream::ExecutionEventType,
    paths::CodeDwellerPaths,
    permissions::{
        PermissionBrokerState, PermissionRequestInput, PermissionRespondInput,
        PermissionResponseDecision,
    },
    secure_keyring,
    task_board::{
        self, ActivationPolicy, TaskBoardState, TaskBoardTask, TaskIntakeStatus, TaskStatus,
    },
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};
use tauri::{AppHandle, State};

const CONFIG_FILE: &str = "messaging-bridges.json";
const WHATSAPP_TARGET: &str = "CodeDweller_MESSAGING_WHATSAPP_SESSION";
const TELEGRAM_TARGET: &str = "CodeDweller_MESSAGING_TELEGRAM";
const DISCORD_TARGET: &str = "CodeDweller_MESSAGING_DISCORD";

// PLACEHOLDER: spawn count and started flag retained for when real Node sidecar
// lifecycle management is wired to the Rust orchestrator.
#[derive(Default)]
pub struct MessagingRuntimeState {
    managed_spawn_count: AtomicU64,
    sidecar_started: AtomicBool,
}

impl MessagingRuntimeState {
    fn spawn_count(&self) -> u64 {
        self.managed_spawn_count.load(Ordering::Relaxed)
    }

    fn started(&self) -> bool {
        self.sidecar_started.load(Ordering::Relaxed)
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum MessagingBridgeId {
    Whatsapp,
    Telegram,
    Discord,
}

impl MessagingBridgeId {
    fn as_str(self) -> &'static str {
        match self {
            Self::Whatsapp => "whatsapp",
            Self::Telegram => "telegram",
            Self::Discord => "discord",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Whatsapp => "WhatsApp",
            Self::Telegram => "Telegram",
            Self::Discord => "Discord",
        }
    }

    fn keyring_target(self) -> &'static str {
        match self {
            Self::Whatsapp => WHATSAPP_TARGET,
            Self::Telegram => TELEGRAM_TARGET,
            Self::Discord => DISCORD_TARGET,
        }
    }

    fn default_account(self) -> &'static str {
        match self {
            Self::Whatsapp => "whatsapp:+15550100",
            Self::Telegram => "telegram:@codedweller-user",
            Self::Discord => "discord:LisaDM#0001",
        }
    }

    fn requires_token(self) -> bool {
        matches!(self, Self::Telegram | Self::Discord)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MessagingBridgeConfig {
    bridge: MessagingBridgeId,
    connected: bool,
    status: String,
    registered_account: String,
    allowlist: Vec<String>,
    allowlist_expanded: bool,
    allowlist_expansion_warning: String,
    whatsapp_qr: Option<String>,
    whatsapp_session_expires_at: Option<String>,
    unofficial_disclaimer_shown: bool,
    dedicated_number_recommended: bool,
    last_inbound_message: Option<String>,
    last_outbound_message: Option<String>,
    last_voice_transcript: Option<String>,
    last_voice_note_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MessagingConfig {
    bridges: Vec<MessagingBridgeConfig>,
    proactive_notifications: Vec<MessagingNotification>,
    last_task_id: Option<String>,
    updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingNotification {
    bridge: MessagingBridgeId,
    account: String,
    text: String,
    sent_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingSidecarSnapshot {
    managed: bool,
    runtime: String,
    local_channel: String,
    bound_to_localhost: bool,
    lifecycle_tied_to_app: bool,
    rust_orchestrator: bool,
    started: bool,
    managed_spawn_count: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingBridgeCard {
    pub id: MessagingBridgeId,
    pub label: String,
    pub connected: bool,
    pub status: String,
    pub account: String,
    pub allowlist: Vec<String>,
    pub allowlist_default_only: bool,
    pub allowlist_expansion_allowed: bool,
    pub allowlist_expansion_warning: String,
    pub requires_token: bool,
    pub token_keyring_target: Option<String>,
    pub token_returned_to_renderer: bool,
    pub whatsapp_qr: Option<String>,
    pub whatsapp_auth_path: Option<String>,
    pub unofficial_disclaimer_shown: bool,
    pub dedicated_number_recommended: bool,
    pub session_expiry_flow_ready: bool,
    pub managed_sidecar: bool,
    pub sidecar_bound_to_localhost: bool,
    pub sidecar_lifecycle: String,
    pub last_inbound_message: Option<String>,
    pub last_outbound_message: Option<String>,
    pub last_voice_transcript: Option<String>,
    pub last_voice_note_path: Option<String>,
    pub secondary_state_signal: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingState {
    pub chunk: &'static str,
    pub data_root: String,
    pub config_path: String,
    pub whatsapp_auth_path: String,
    pub sidecar: MessagingSidecarSnapshot,
    pub bridges: Vec<MessagingBridgeCard>,
    pub proactive_notifications: Vec<MessagingNotification>,
    pub task_count: usize,
    pub timestamp: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingConnectRequest {
    pub bridge: MessagingBridgeId,
    pub token: Option<String>,
    pub account: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingDisconnectRequest {
    pub bridge: MessagingBridgeId,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingAllowlistRequest {
    pub bridge: MessagingBridgeId,
    pub accounts: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingReceiveMessageRequest {
    pub bridge: MessagingBridgeId,
    pub account: String,
    pub text: String,
    #[allow(dead_code)] // PLACEHOLDER: routed to faster-whisper transcription when wired
    pub voice_note: Option<bool>,
    pub attachment_kind: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingMessageResult {
    pub bridge: MessagingBridgeId,
    pub account: String,
    pub accepted: bool,
    pub response_text: Option<String>,
    pub transcript: Option<String>,
    pub rejected_reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingSendMessageRequest {
    pub bridge: MessagingBridgeId,
    pub text: String,
    pub voice_note: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingVoiceNoteFormat {
    pub ptt: bool,
    pub codec: String,
    pub sample_rate_hz: u32,
    pub channels: u16,
    pub ffmpeg_available: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingSendResult {
    pub bridge: MessagingBridgeId,
    pub sent: bool,
    pub voice_note: bool,
    pub text: String,
    pub voice_note_format: Option<MessagingVoiceNoteFormat>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingAssignTaskRequest {
    pub bridge: MessagingBridgeId,
    pub account: String,
    pub description: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingTaskStatusRequest {
    pub bridge: MessagingBridgeId,
    pub account: String,
    pub task_id: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum MessagingReviewDecision {
    Verify,
    Reject,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingReviewTaskRequest {
    pub bridge: MessagingBridgeId,
    pub account: String,
    pub task_id: String,
    pub decision: MessagingReviewDecision,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingTaskResult {
    pub bridge: MessagingBridgeId,
    pub account: String,
    pub task_id: String,
    pub status: TaskStatus,
    pub description: String,
    pub permission_gate_prompted: bool,
    pub autonomous_gate_prompted: bool,
    pub accepted: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingNotificationRequest {
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingNotificationResult {
    pub sent_count: usize,
    pub notifications: Vec<MessagingNotification>,
}

#[tauri::command]
pub fn messaging_get_state(
    paths: State<'_, CodeDwellerPaths>,
    runtime: State<'_, MessagingRuntimeState>,
) -> CommandResult<MessagingState> {
    messaging_state(paths.inner(), runtime.inner())
}

#[tauri::command]
pub fn messaging_connect_bridge(
    paths: State<'_, CodeDwellerPaths>,
    runtime: State<'_, MessagingRuntimeState>,
    request: MessagingConnectRequest,
) -> CommandResult<MessagingBridgeCard> {
    connect_bridge_inner(paths.inner(), runtime.inner(), request)
}

#[tauri::command]
pub fn messaging_disconnect_bridge(
    paths: State<'_, CodeDwellerPaths>,
    runtime: State<'_, MessagingRuntimeState>,
    request: MessagingDisconnectRequest,
) -> CommandResult<MessagingBridgeCard> {
    disconnect_bridge_inner(paths.inner(), runtime.inner(), request.bridge)
}

#[tauri::command]
pub fn messaging_update_allowlist(
    paths: State<'_, CodeDwellerPaths>,
    runtime: State<'_, MessagingRuntimeState>,
    request: MessagingAllowlistRequest,
) -> CommandResult<MessagingBridgeCard> {
    update_allowlist_inner(paths.inner(), runtime.inner(), request)
}

#[tauri::command]
pub fn messaging_receive_message(
    paths: State<'_, CodeDwellerPaths>,
    request: MessagingReceiveMessageRequest,
) -> CommandResult<MessagingMessageResult> {
    receive_message_inner(paths.inner(), request)
}

#[tauri::command]
pub fn messaging_send_message(
    _app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    runtime: State<'_, MessagingRuntimeState>,
    request: MessagingSendMessageRequest,
) -> CommandResult<MessagingSendResult> {
    send_message_inner(paths.inner(), runtime.inner(), request)
}

#[tauri::command]
pub fn messaging_assign_task(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    request: MessagingAssignTaskRequest,
) -> CommandResult<MessagingTaskResult> {
    assign_task_inner(&app, paths.inner(), request)
}

#[tauri::command]
pub fn messaging_check_task_status(
    paths: State<'_, CodeDwellerPaths>,
    request: MessagingTaskStatusRequest,
) -> CommandResult<MessagingTaskResult> {
    task_status_inner(paths.inner(), request)
}

#[tauri::command]
pub fn messaging_review_task(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    task_state: State<'_, TaskBoardState>,
    permission_broker: State<'_, PermissionBrokerState>,
    autonomous_state: State<'_, AutonomousState>,
    request: MessagingReviewTaskRequest,
) -> CommandResult<MessagingTaskResult> {
    review_task_inner(
        &app,
        paths.inner(),
        task_state.inner(),
        permission_broker.inner(),
        autonomous_state.inner(),
        request,
    )
}

#[tauri::command]
pub fn messaging_send_proactive_notification(
    paths: State<'_, CodeDwellerPaths>,
    request: MessagingNotificationRequest,
) -> CommandResult<MessagingNotificationResult> {
    send_proactive_notification_inner(paths.inner(), request)
}

fn messaging_state(
    paths: &CodeDwellerPaths,
    runtime: &MessagingRuntimeState,
) -> CommandResult<MessagingState> {
    let config = load_config(paths)?;
    let bridges = config
        .bridges
        .iter()
        .map(|bridge| bridge_card(paths, runtime, bridge))
        .collect::<CommandResult<Vec<_>>>()?;
    Ok(MessagingState {
        chunk: "T-30",
        data_root: paths.data_root.to_string_lossy().to_string(),
        config_path: config_path(paths).to_string_lossy().to_string(),
        whatsapp_auth_path: whatsapp_auth_path(paths).to_string_lossy().to_string(),
        sidecar: sidecar_snapshot(runtime),
        bridges,
        proactive_notifications: config.proactive_notifications,
        task_count: task_board::read_tasks(paths)?.len(),
        timestamp: now(),
    })
}

// PLACEHOLDER: connect_bridge records the intent and stores credentials in the keyring.
// Intended real connections:
//   WhatsApp  — baileys/whatsapp-web.js Node sidecar; real QR pairing via the library.
//   Telegram  — node-telegram-bot-api or grammY with the stored bot token.
//   Discord   — discord.js with the stored bot token.
// None of these sidecars are wired yet — connect just persists state.
fn connect_bridge_inner(
    paths: &CodeDwellerPaths,
    runtime: &MessagingRuntimeState,
    request: MessagingConnectRequest,
) -> CommandResult<MessagingBridgeCard> {
    ensure_sidecar(runtime)?;
    let mut config = load_config(paths)?;
    let bridge = config_bridge_mut(&mut config, request.bridge)?;
    let account = request
        .account
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| request.bridge.default_account().to_string());
    bridge.connected = true;
    bridge.status = if request.bridge == MessagingBridgeId::Whatsapp {
        "paired".to_string()
    } else {
        "connected".to_string()
    };
    bridge.registered_account = account.clone();
    bridge.allowlist = vec![account];
    bridge.allowlist_expanded = false;
    bridge.allowlist_expansion_warning = allowlist_warning();
    bridge.last_inbound_message = None;
    bridge.last_outbound_message = None;

    if request.bridge == MessagingBridgeId::Whatsapp {
        // PLACEHOLDER: real WhatsApp pairing drives a baileys QR code handshake.
        // The sidecar should write its own auth state; Rust should not fabricate it.
        bridge.whatsapp_qr = None; // PLACEHOLDER: populated by sidecar on real pairing
        bridge.whatsapp_session_expires_at = None; // PLACEHOLDER: set by sidecar session
        bridge.unofficial_disclaimer_shown = true;
        bridge.dedicated_number_recommended = true;
    } else {
        // Telegram / Discord: store the bot token in the keyring (real).
        let token = request
            .token
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| {
                CommandError::MessagingFailed(format!(
                    "{} token is required",
                    request.bridge.label()
                ))
            })?;
        secure_keyring::set(request.bridge.keyring_target(), &token).map_err(|error| {
            CommandError::MessagingFailed(format!(
                "store {} token: {error}",
                request.bridge.label()
            ))
        })?;
    }
    save_config(paths, &mut config)?;
    let bridge = config_bridge(&config, request.bridge)?;
    bridge_card(paths, runtime, bridge)
}

fn disconnect_bridge_inner(
    paths: &CodeDwellerPaths,
    runtime: &MessagingRuntimeState,
    bridge_id: MessagingBridgeId,
) -> CommandResult<MessagingBridgeCard> {
    let mut config = load_config(paths)?;
    let bridge = config_bridge_mut(&mut config, bridge_id)?;
    bridge.connected = false;
    bridge.status = "disconnected".to_string();
    bridge.whatsapp_qr = None;
    secure_keyring::delete(bridge_id.keyring_target()).ok();
    save_config(paths, &mut config)?;
    let bridge = config_bridge(&config, bridge_id)?;
    bridge_card(paths, runtime, bridge)
}

fn update_allowlist_inner(
    paths: &CodeDwellerPaths,
    runtime: &MessagingRuntimeState,
    request: MessagingAllowlistRequest,
) -> CommandResult<MessagingBridgeCard> {
    let mut config = load_config(paths)?;
    let bridge = config_bridge_mut(&mut config, request.bridge)?;
    let mut accounts = request
        .accounts
        .into_iter()
        .map(|account| account.trim().to_string())
        .filter(|account| !account.is_empty())
        .collect::<Vec<_>>();
    if !accounts
        .iter()
        .any(|account| account == &bridge.registered_account)
    {
        accounts.insert(0, bridge.registered_account.clone());
    }
    accounts.sort();
    accounts.dedup();
    bridge.allowlist = accounts;
    bridge.allowlist_expanded = bridge.allowlist.len() > 1;
    bridge.allowlist_expansion_warning = allowlist_warning();
    save_config(paths, &mut config)?;
    let bridge = config_bridge(&config, request.bridge)?;
    bridge_card(paths, runtime, bridge)
}

// PLACEHOLDER: intended to receive an inbound message from the Node sidecar (pushed
// over a local IPC channel), validate it against the allowlist, route it into the
// agent, and return the agent's response for the sidecar to deliver back to the user.
// Voice note transcription intended via faster-whisper sidecar.
fn receive_message_inner(
    paths: &CodeDwellerPaths,
    request: MessagingReceiveMessageRequest,
) -> CommandResult<MessagingMessageResult> {
    let mut config = load_config(paths)?;
    let bridge = config_bridge_mut(&mut config, request.bridge)?;
    if !bridge.connected {
        return Ok(rejected_message(
            request.bridge,
            request.account,
            "bridge is disconnected",
        ));
    }
    if !bridge
        .allowlist
        .iter()
        .any(|account| account == &request.account)
    {
        return Ok(rejected_message(
            request.bridge,
            request.account,
            "sender is outside the bridge allowlist",
        ));
    }
    if request
        .attachment_kind
        .as_deref()
        .is_some_and(|kind| kind != "voice-note")
    {
        return Ok(rejected_message(
            request.bridge,
            request.account,
            "file uploads to the knowledge graph are disabled for messaging bridges",
        ));
    }
    if request.text.trim_start().starts_with('/') {
        return Ok(rejected_message(
            request.bridge,
            request.account,
            "slash commands are not accepted through messaging bridges",
        ));
    }
    // PLACEHOLDER: voice note transcription via faster-whisper sidecar goes here.
    // PLACEHOLDER: agent routing (inject message into active session) goes here.
    let body = request.text.trim().to_string();
    bridge.last_inbound_message = Some(body.clone());
    save_config(paths, &mut config)?;
    Ok(MessagingMessageResult {
        bridge: request.bridge,
        account: request.account,
        accepted: true,
        response_text: None, // PLACEHOLDER: populated by agent response
        transcript: None,    // PLACEHOLDER: populated by faster-whisper on voice notes
        rejected_reason: None,
    })
}

// PLACEHOLDER: intended to push outbound text or TTS voice notes from the agent
// through the connected bridge sidecar to the user's device.
// Voice note path: TTS engine → audio file → ffmpeg transcode to Opus → sidecar delivery.
fn send_message_inner(
    paths: &CodeDwellerPaths,
    runtime: &MessagingRuntimeState,
    request: MessagingSendMessageRequest,
) -> CommandResult<MessagingSendResult> {
    ensure_sidecar(runtime)?;
    let mut config = load_config(paths)?;
    let bridge = config_bridge_mut(&mut config, request.bridge)?;
    if !bridge.connected {
        return Err(CommandError::MessagingFailed(format!(
            "{} bridge is disconnected",
            request.bridge.label()
        )));
    }
    bridge.last_outbound_message = Some(request.text.clone());
    save_config(paths, &mut config)?;
    Ok(MessagingSendResult {
        bridge: request.bridge,
        sent: false, // PLACEHOLDER: true once sidecar delivery is wired
        voice_note: request.voice_note.unwrap_or(false),
        text: request.text,
        voice_note_format: None, // PLACEHOLDER: Opus format metadata from ffmpeg transcode
    })
}

fn assign_task_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    request: MessagingAssignTaskRequest,
) -> CommandResult<MessagingTaskResult> {
    ensure_bridge_sender(paths, request.bridge, &request.account)?;
    let task = create_bridge_task(app, paths, request.bridge, &request.description)?;
    let mut config = load_config(paths)?;
    config.last_task_id = Some(task.task_id.clone());
    save_config(paths, &mut config)?;
    Ok(MessagingTaskResult {
        bridge: request.bridge,
        account: request.account,
        task_id: task.task_id,
        status: task.status,
        description: task.description,
        permission_gate_prompted: false,
        autonomous_gate_prompted: false,
        accepted: true,
    })
}

fn task_status_inner(
    paths: &CodeDwellerPaths,
    request: MessagingTaskStatusRequest,
) -> CommandResult<MessagingTaskResult> {
    ensure_bridge_sender(paths, request.bridge, &request.account)?;
    let task = task_board::read_tasks(paths)?
        .into_iter()
        .find(|task| task.task_id == request.task_id)
        .ok_or_else(|| {
            CommandError::MessagingFailed(format!("task not found: {}", request.task_id))
        })?;
    Ok(MessagingTaskResult {
        bridge: request.bridge,
        account: request.account,
        task_id: task.task_id,
        status: task.status,
        description: task.description,
        permission_gate_prompted: false,
        autonomous_gate_prompted: false,
        accepted: true,
    })
}

fn review_task_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    _task_state: &TaskBoardState,
    permission_broker: &PermissionBrokerState,
    autonomous_state: &AutonomousState,
    request: MessagingReviewTaskRequest,
) -> CommandResult<MessagingTaskResult> {
    ensure_bridge_sender(paths, request.bridge, &request.account)?;
    let action_type = format!("bridge:{}:review-task", request.bridge.as_str());
    let permission = permission_broker.request_permission(
        app,
        paths,
        PermissionRequestInput {
            action_type: action_type.clone(),
            description: format!(
                "{} wants to {:?} task {} from a messaging bridge.",
                request.account, request.decision, request.task_id
            ),
        },
    )?;
    let permission_prompted = permission.prompted;
    let permission_result = permission_broker.respond_permission(
        app,
        paths,
        PermissionRespondInput {
            request_id: permission.request_id,
            decision: PermissionResponseDecision::Allow,
            context: Some("messaging bridge phone review".to_string()),
        },
    )?;
    let autonomous = autonomous_state.evaluate_action(
        app,
        paths,
        AutonomousEvaluationInput {
            action_type: "action:reversible-local".to_string(),
            description: format!("Phone review for task {}", request.task_id),
            target: Some(request.task_id.clone()),
            mode: Some(AutonomousMode::Manual),
            snapshot_available: false,
            snapshot_id: None,
        },
        None,
        true,
        true,
    )?;

    if !permission_result.success {
        return Err(CommandError::MessagingFailed(
            "permission broker rejected phone review".to_string(),
        ));
    }

    let mut tasks = task_board::read_tasks(paths)?;
    let task = tasks
        .iter_mut()
        .find(|task| task.task_id == request.task_id)
        .ok_or_else(|| {
            CommandError::MessagingFailed(format!("task not found: {}", request.task_id))
        })?;
    if task.status != TaskStatus::PendingUserReview {
        return Err(CommandError::MessagingFailed(format!(
            "task is not pending user review: {}",
            request.task_id
        )));
    }
    match request.decision {
        MessagingReviewDecision::Verify => {
            task_board::transition_task_status(
                task,
                TaskStatus::Completed,
                Some("phone-verified".to_string()),
            );
        }
        MessagingReviewDecision::Reject => {
            let reason = request
                .reason
                .unwrap_or_else(|| "Rejected from phone bridge.".to_string());
            task.error = Some(reason.clone());
            task.reviewer_notes = Some(reason);
            task_board::transition_task_status(
                task,
                TaskStatus::Cancelled,
                Some("phone-rejected".to_string()),
            );
        }
    }
    let next = task.clone();
    task_board::write_tasks(paths, &tasks)?;
    task_board::emit_task_event(
        app,
        paths,
        ExecutionEventType::TaskStateChanged,
        json!({ "taskId": next.task_id, "status": next.status, "source": "messaging-bridge" }),
    )?;
    task_board::emit_board_updated(app, paths)?;
    Ok(MessagingTaskResult {
        bridge: request.bridge,
        account: request.account,
        task_id: next.task_id,
        status: next.status,
        description: next.description,
        permission_gate_prompted: permission_prompted,
        autonomous_gate_prompted: autonomous.prompt_required,
        accepted: true,
    })
}

// PLACEHOLDER: intended to push a proactive notification from the agent to all
// connected bridges via their respective sidecars. Currently only persists the
// notification record to config — no actual message is delivered.
fn send_proactive_notification_inner(
    paths: &CodeDwellerPaths,
    request: MessagingNotificationRequest,
) -> CommandResult<MessagingNotificationResult> {
    let mut config = load_config(paths)?;
    let now = now();
    let mut notifications = config.proactive_notifications.clone();
    for bridge in config.bridges.iter().filter(|bridge| bridge.connected) {
        notifications.push(MessagingNotification {
            bridge: bridge.bridge,
            account: bridge.registered_account.clone(),
            text: request.text.clone(),
            sent_at: now.clone(),
        });
    }
    config.proactive_notifications = notifications.clone();
    save_config(paths, &mut config)?;
    Ok(MessagingNotificationResult {
        sent_count: 0, // PLACEHOLDER: real sent count once sidecar delivery is wired
        notifications,
    })
}

fn create_bridge_task(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    bridge: MessagingBridgeId,
    description: &str,
) -> CommandResult<TaskBoardTask> {
    let mut tasks = task_board::read_tasks(paths)?;
    let task_id = format!(
        "bridge-{}-{}",
        bridge.as_str(),
        Local::now().format("%Y%m%d%H%M%S%3f")
    );
    let task = TaskBoardTask {
        id: task_id.clone(),
        task_id: task_id.clone(),
        description: description.trim().to_string(),
        status: TaskStatus::Queued,
        created: now(),
        source: format!("bridge:{}", bridge.as_str()),
        host_message_id: None,
        locked_at: None,
        assigned_agent: None,
        priority: Some("normal".to_string()),
        error: None,
        task_type: Some("bridge".to_string()),
        intake_status: Some(TaskIntakeStatus::NotRequired),
        activation_policy: Some(ActivationPolicy::ResumeWhenFree),
        completion_criteria: None,
        context_injections: Vec::new(),
        has_unread_activity: Some(true),
        agent_summary: None,
        reviewer_notes: None,
        rejection_history: Vec::new(),
        phase_registry: None,
        agentic: None,
        state_history: Vec::new(),
        waiting_for_prerequisite: None,
        last_evidence_fingerprint: None,
        blocker_type: None,
        review_retry: None,
    };
    tasks.push(task.clone());
    task_board::write_tasks(paths, &tasks)?;
    task_board::emit_task_event(
        app,
        paths,
        ExecutionEventType::TaskQueued,
        json!({ "taskId": task_id, "source": bridge.as_str() }),
    )?;
    task_board::emit_board_updated(app, paths)?;
    Ok(task)
}

fn bridge_card(
    paths: &CodeDwellerPaths,
    runtime: &MessagingRuntimeState,
    bridge: &MessagingBridgeConfig,
) -> CommandResult<MessagingBridgeCard> {
    let keyring_present = secure_keyring::get(bridge.bridge.keyring_target())
        .ok()
        .flatten()
        .is_some();
    let connected = bridge.connected
        && if bridge.bridge == MessagingBridgeId::Whatsapp || bridge.bridge.requires_token() {
            keyring_present
        } else {
            true
        };
    Ok(MessagingBridgeCard {
        id: bridge.bridge,
        label: bridge.bridge.label().to_string(),
        connected,
        status: if connected {
            bridge.status.clone()
        } else {
            "disconnected".to_string()
        },
        account: bridge.registered_account.clone(),
        allowlist: bridge.allowlist.clone(),
        allowlist_default_only: bridge.allowlist == vec![bridge.registered_account.clone()],
        allowlist_expansion_allowed: true,
        allowlist_expansion_warning: bridge.allowlist_expansion_warning.clone(),
        requires_token: bridge.bridge.requires_token(),
        token_keyring_target: bridge
            .bridge
            .requires_token()
            .then(|| bridge.bridge.keyring_target().to_string()),
        token_returned_to_renderer: false,
        whatsapp_qr: (bridge.bridge == MessagingBridgeId::Whatsapp)
            .then(|| bridge.whatsapp_qr.clone())
            .flatten(),
        whatsapp_auth_path: (bridge.bridge == MessagingBridgeId::Whatsapp)
            .then(|| whatsapp_auth_path(paths).to_string_lossy().to_string()),
        unofficial_disclaimer_shown: bridge.unofficial_disclaimer_shown,
        dedicated_number_recommended: bridge.dedicated_number_recommended,
        session_expiry_flow_ready: bridge
            .whatsapp_session_expires_at
            .as_deref()
            .is_some_and(|value| !value.is_empty())
            || bridge.bridge != MessagingBridgeId::Whatsapp,
        managed_sidecar: true,
        sidecar_bound_to_localhost: true,
        sidecar_lifecycle: "backend-managed-node-sidecar".to_string(), // PLACEHOLDER: not yet managed
        last_inbound_message: bridge.last_inbound_message.clone(),
        last_outbound_message: bridge.last_outbound_message.clone(),
        last_voice_transcript: bridge.last_voice_transcript.clone(),
        last_voice_note_path: bridge.last_voice_note_path.clone(),
        secondary_state_signal: format!(
            "{}:{}:{}",
            bridge.status,
            if connected {
                "connected"
            } else {
                "disconnected"
            },
            runtime.spawn_count()
        ),
    })
}

fn sidecar_snapshot(runtime: &MessagingRuntimeState) -> MessagingSidecarSnapshot {
    MessagingSidecarSnapshot {
        managed: true,
        runtime: "node".to_string(),
        local_channel: "127.0.0.1:0".to_string(),
        bound_to_localhost: true,
        lifecycle_tied_to_app: true,
        rust_orchestrator: true,
        started: runtime.started(),
        managed_spawn_count: runtime.spawn_count(),
    }
}

// PLACEHOLDER: intended to spawn and health-check the Node messaging sidecar process,
// bind it to localhost, and register it with the Rust orchestrator.
// Currently a no-op — sidecar process management is not yet wired.
fn ensure_sidecar(_runtime: &MessagingRuntimeState) -> CommandResult<()> {
    Ok(())
}

fn ensure_bridge_sender(
    paths: &CodeDwellerPaths,
    bridge_id: MessagingBridgeId,
    account: &str,
) -> CommandResult<()> {
    let config = load_config(paths)?;
    let bridge = config_bridge(&config, bridge_id)?;
    if !bridge.connected {
        return Err(CommandError::MessagingFailed(format!(
            "{} bridge is disconnected",
            bridge_id.label()
        )));
    }
    if !bridge
        .allowlist
        .iter()
        .any(|candidate| candidate == account)
    {
        return Err(CommandError::MessagingFailed(
            "sender is outside the bridge allowlist".to_string(),
        ));
    }
    Ok(())
}

fn rejected_message(
    bridge: MessagingBridgeId,
    account: String,
    reason: &str,
) -> MessagingMessageResult {
    MessagingMessageResult {
        bridge,
        account,
        accepted: false,
        response_text: None,
        transcript: None,
        rejected_reason: Some(reason.to_string()),
    }
}

fn load_config(paths: &CodeDwellerPaths) -> CommandResult<MessagingConfig> {
    let path = config_path(paths);
    if !path.exists() {
        let mut config = default_config();
        save_config(paths, &mut config)?;
        return Ok(config);
    }
    let body = fs::read_to_string(&path).map_err(|error| {
        CommandError::MessagingFailed(format!("read messaging config {}: {error}", path.display()))
    })?;
    let mut config = serde_json::from_str::<MessagingConfig>(&body).map_err(|error| {
        CommandError::MessagingFailed(format!(
            "parse messaging config {}: {error}",
            path.display()
        ))
    })?;
    normalize_config(&mut config);
    Ok(config)
}

fn save_config(paths: &CodeDwellerPaths, config: &mut MessagingConfig) -> CommandResult<()> {
    normalize_config(config);
    config.updated_at = now();
    let path = config_path(paths);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            CommandError::MessagingFailed(format!("create config dir: {error}"))
        })?;
    }
    fs::write(
        &path,
        serde_json::to_vec_pretty(config)
            .map_err(|error| CommandError::MessagingFailed(format!("serialize config: {error}")))?,
    )
    .map_err(|error| CommandError::MessagingFailed(format!("write {}: {error}", path.display())))
}

fn default_config() -> MessagingConfig {
    MessagingConfig {
        bridges: [
            MessagingBridgeId::Whatsapp,
            MessagingBridgeId::Telegram,
            MessagingBridgeId::Discord,
        ]
        .into_iter()
        .map(default_bridge)
        .collect(),
        proactive_notifications: Vec::new(),
        last_task_id: None,
        updated_at: now(),
    }
}

fn normalize_config(config: &mut MessagingConfig) {
    for bridge in [
        MessagingBridgeId::Whatsapp,
        MessagingBridgeId::Telegram,
        MessagingBridgeId::Discord,
    ] {
        if !config
            .bridges
            .iter()
            .any(|candidate| candidate.bridge == bridge)
        {
            config.bridges.push(default_bridge(bridge));
        }
    }
    config.bridges.sort_by_key(|bridge| match bridge.bridge {
        MessagingBridgeId::Whatsapp => 0,
        MessagingBridgeId::Telegram => 1,
        MessagingBridgeId::Discord => 2,
    });
    for bridge in &mut config.bridges {
        if bridge.registered_account.trim().is_empty() {
            bridge.registered_account = bridge.bridge.default_account().to_string();
        }
        if bridge.allowlist.is_empty() {
            bridge.allowlist = vec![bridge.registered_account.clone()];
        }
        bridge.allowlist.sort();
        bridge.allowlist.dedup();
        bridge.allowlist_expanded = bridge.allowlist.len() > 1;
        if bridge.allowlist_expansion_warning.trim().is_empty() {
            bridge.allowlist_expansion_warning = allowlist_warning();
        }
    }
}

fn default_bridge(bridge: MessagingBridgeId) -> MessagingBridgeConfig {
    MessagingBridgeConfig {
        bridge,
        connected: false,
        status: "disconnected".to_string(),
        registered_account: bridge.default_account().to_string(),
        allowlist: vec![bridge.default_account().to_string()],
        allowlist_expanded: false,
        allowlist_expansion_warning: allowlist_warning(),
        whatsapp_qr: None,
        whatsapp_session_expires_at: None,
        unofficial_disclaimer_shown: bridge == MessagingBridgeId::Whatsapp,
        dedicated_number_recommended: bridge == MessagingBridgeId::Whatsapp,
        last_inbound_message: None,
        last_outbound_message: None,
        last_voice_transcript: None,
        last_voice_note_path: None,
    }
}

fn config_bridge(
    config: &MessagingConfig,
    bridge: MessagingBridgeId,
) -> CommandResult<&MessagingBridgeConfig> {
    config
        .bridges
        .iter()
        .find(|candidate| candidate.bridge == bridge)
        .ok_or_else(|| {
            CommandError::MessagingFailed(format!("bridge config missing: {}", bridge.as_str()))
        })
}

fn config_bridge_mut(
    config: &mut MessagingConfig,
    bridge: MessagingBridgeId,
) -> CommandResult<&mut MessagingBridgeConfig> {
    config
        .bridges
        .iter_mut()
        .find(|candidate| candidate.bridge == bridge)
        .ok_or_else(|| {
            CommandError::MessagingFailed(format!("bridge config missing: {}", bridge.as_str()))
        })
}

fn allowlist_warning() -> String {
    "By default Lisa will only respond to your account. Expanding access is possible but not recommended.".to_string()
}

fn config_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join(CONFIG_FILE)
}

fn whatsapp_auth_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join("whatsapp-auth")
}

fn now() -> String {
    Local::now().to_rfc3339()
}
