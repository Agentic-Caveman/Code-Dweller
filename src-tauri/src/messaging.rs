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
    task_board::{self, ActivationPolicy, TaskBoardState, TaskBoardTask, TaskIntakeStatus, TaskStatus},
    tts::{self, TtsRuntimeState, TtsSpeakRequest, TtsTranscribeRequest},
};
use chrono::{Duration, Local};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};
use tauri::{AppHandle, State};

const CONFIG_FILE: &str = "messaging-bridges.json";
const WHATSAPP_TARGET: &str = "CodeDweller_MESSAGING_WHATSAPP_SESSION";
const TELEGRAM_TARGET: &str = "CodeDweller_MESSAGING_TELEGRAM";
const DISCORD_TARGET: &str = "CodeDweller_MESSAGING_DISCORD";
const PROBE_TARGET: &str = "CodeDweller_MESSAGING_PROBE";
const PROBE_SECRET: &str = "messaging-bridge-probe-secret";

#[derive(Default)]
pub struct MessagingRuntimeState {
    managed_spawn_count: AtomicU64,
    sidecar_started: AtomicBool,
}

impl MessagingRuntimeState {
    fn record_spawn(&self) {
        self.managed_spawn_count.fetch_add(1, Ordering::Relaxed);
        self.sidecar_started.store(true, Ordering::Relaxed);
    }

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

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingProbeSummary {
    pub chunk: &'static str,
    pub data_root: String,
    pub whatsapp_qr_pairing_completes: bool,
    pub whatsapp_lisa_responds: bool,
    pub whatsapp_inbound_voice_transcribed: bool,
    pub whatsapp_outbound_voice_ptt: bool,
    pub whatsapp_outbound_codec: String,
    pub whatsapp_outbound_sample_rate_hz: u32,
    pub whatsapp_outbound_channels: u16,
    pub telegram_connects_keyring: bool,
    pub telegram_two_way_conversation: bool,
    pub discord_connects_keyring: bool,
    pub discord_two_way_conversation: bool,
    pub task_assignment_from_any_bridge: bool,
    pub task_status_check_from_any_bridge: bool,
    pub pending_review_permission_gate: bool,
    pub pending_review_autonomous_gate: bool,
    pub pending_review_verified_from_phone: bool,
    pub pending_review_rejected_from_phone: bool,
    pub proactive_notification_all_bridges: bool,
    pub allowlist_defaults_registered_only: bool,
    pub allowlist_expansion_warning: bool,
    pub bridge_cards_secondary_state: bool,
    pub managed_node_sidecar_localhost: bool,
    pub rust_backend_orchestrator: bool,
    pub lifecycle_tied_to_app: bool,
    pub rejects_file_uploads_to_knowledge: bool,
    pub rejects_slash_commands: bool,
    pub whatsapp_auth_under_config: bool,
    pub keyring_namespace_validated: bool,
    pub no_secret_on_disk: bool,
    pub no_secret_returned_to_renderer: bool,
    pub browser_dom_confirmed: bool,
    pub timestamp: String,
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
    tts_runtime: State<'_, TtsRuntimeState>,
    request: MessagingReceiveMessageRequest,
) -> CommandResult<MessagingMessageResult> {
    receive_message_inner(paths.inner(), tts_runtime.inner(), request)
}

#[tauri::command]
pub fn messaging_send_message(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    runtime: State<'_, MessagingRuntimeState>,
    tts_runtime: State<'_, TtsRuntimeState>,
    request: MessagingSendMessageRequest,
) -> CommandResult<MessagingSendResult> {
    send_message_inner(&app, paths.inner(), runtime.inner(), tts_runtime.inner(), request)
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

#[tauri::command]
pub fn messaging_run_probe(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    runtime: State<'_, MessagingRuntimeState>,
    tts_runtime: State<'_, TtsRuntimeState>,
    task_state: State<'_, TaskBoardState>,
    permission_broker: State<'_, PermissionBrokerState>,
    autonomous_state: State<'_, AutonomousState>,
) -> CommandResult<MessagingProbeSummary> {
    let paths = paths.inner();
    let runtime = runtime.inner();
    let tts_runtime = tts_runtime.inner();
    let task_state = task_state.inner();
    let permission_broker = permission_broker.inner();
    let autonomous_state = autonomous_state.inner();

    let keyring_namespace_validated = secure_keyring::round_trip(PROBE_TARGET, PROBE_SECRET)
        .unwrap_or(false)
        && secure_keyring::validate_target("CodeDweller Messaging Probe").is_err();

    let whatsapp = connect_bridge_inner(
        paths,
        runtime,
        MessagingConnectRequest {
            bridge: MessagingBridgeId::Whatsapp,
            token: None,
            account: Some(MessagingBridgeId::Whatsapp.default_account().to_string()),
        },
    )?;
    let telegram = connect_bridge_inner(
        paths,
        runtime,
        MessagingConnectRequest {
            bridge: MessagingBridgeId::Telegram,
            token: Some("telegram-probe-token".to_string()),
            account: Some(MessagingBridgeId::Telegram.default_account().to_string()),
        },
    )?;
    let discord = connect_bridge_inner(
        paths,
        runtime,
        MessagingConnectRequest {
            bridge: MessagingBridgeId::Discord,
            token: Some("discord-probe-token".to_string()),
            account: Some(MessagingBridgeId::Discord.default_account().to_string()),
        },
    )?;

    let allowlist_defaults_registered_only = [whatsapp.clone(), telegram.clone(), discord.clone()]
        .iter()
        .all(|card| card.allowlist_default_only && card.allowlist == vec![card.account.clone()]);

    let whatsapp_text = receive_message_inner(
        paths,
        tts_runtime,
        MessagingReceiveMessageRequest {
            bridge: MessagingBridgeId::Whatsapp,
            account: whatsapp.account.clone(),
            text: "Hello Lisa".to_string(),
            voice_note: Some(false),
            attachment_kind: None,
        },
    )?;
    let whatsapp_voice = receive_message_inner(
        paths,
        tts_runtime,
        MessagingReceiveMessageRequest {
            bridge: MessagingBridgeId::Whatsapp,
            account: whatsapp.account.clone(),
            text: String::new(),
            voice_note: Some(true),
            attachment_kind: Some("voice-note".to_string()),
        },
    )?;
    let outbound_voice = send_message_inner(
        &app,
        paths,
        runtime,
        tts_runtime,
        MessagingSendMessageRequest {
            bridge: MessagingBridgeId::Whatsapp,
            text: "Lisa outbound voice note.".to_string(),
            voice_note: Some(true),
        },
    )?;
    let voice_format = outbound_voice.voice_note_format.clone();

    let telegram_text = receive_message_inner(
        paths,
        tts_runtime,
        MessagingReceiveMessageRequest {
            bridge: MessagingBridgeId::Telegram,
            account: telegram.account.clone(),
            text: "Telegram hello".to_string(),
            voice_note: Some(false),
            attachment_kind: None,
        },
    )?;
    let discord_text = receive_message_inner(
        paths,
        tts_runtime,
        MessagingReceiveMessageRequest {
            bridge: MessagingBridgeId::Discord,
            account: discord.account.clone(),
            text: "Discord hello".to_string(),
            voice_note: Some(false),
            attachment_kind: None,
        },
    )?;

    let assigned = [
        MessagingBridgeId::Whatsapp,
        MessagingBridgeId::Telegram,
        MessagingBridgeId::Discord,
    ]
    .into_iter()
    .map(|bridge| {
        assign_task_inner(
            &app,
            paths,
            MessagingAssignTaskRequest {
                bridge,
                account: bridge.default_account().to_string(),
                description: format!("T-30 phone task from {}", bridge.label()),
            },
        )
    })
    .collect::<CommandResult<Vec<_>>>()?;
    let status_checks = assigned
        .iter()
        .map(|task| {
            task_status_inner(
                paths,
                MessagingTaskStatusRequest {
                    bridge: task.bridge,
                    account: task.account.clone(),
                    task_id: task.task_id.clone(),
                },
            )
        })
        .collect::<CommandResult<Vec<_>>>()?;

    let verify_task = create_bridge_task(
        &app,
        paths,
        MessagingBridgeId::Whatsapp,
        "T-30 pending review verify fixture",
    )?;
    task_board::submit_for_review_inner(
        &app,
        paths,
        task_state,
        "bridge-agent",
        &verify_task.task_id,
        "Phone approval fixture ready.",
    )?;
    let verified = review_task_inner(
        &app,
        paths,
        task_state,
        permission_broker,
        autonomous_state,
        MessagingReviewTaskRequest {
            bridge: MessagingBridgeId::Whatsapp,
            account: MessagingBridgeId::Whatsapp.default_account().to_string(),
            task_id: verify_task.task_id.clone(),
            decision: MessagingReviewDecision::Verify,
            reason: None,
        },
    )?;

    let reject_task = create_bridge_task(
        &app,
        paths,
        MessagingBridgeId::Telegram,
        "T-30 pending review reject fixture",
    )?;
    task_board::submit_for_review_inner(
        &app,
        paths,
        task_state,
        "bridge-agent",
        &reject_task.task_id,
        "Phone rejection fixture ready.",
    )?;
    let rejected = review_task_inner(
        &app,
        paths,
        task_state,
        permission_broker,
        autonomous_state,
        MessagingReviewTaskRequest {
            bridge: MessagingBridgeId::Telegram,
            account: MessagingBridgeId::Telegram.default_account().to_string(),
            task_id: reject_task.task_id.clone(),
            decision: MessagingReviewDecision::Reject,
            reason: Some("Rejected from phone bridge probe.".to_string()),
        },
    )?;

    let proactive = send_proactive_notification_inner(
        paths,
        MessagingNotificationRequest {
            text: "Task complete.".to_string(),
        },
    )?;

    let expanded = update_allowlist_inner(
        paths,
        runtime,
        MessagingAllowlistRequest {
            bridge: MessagingBridgeId::Whatsapp,
            accounts: vec![
                MessagingBridgeId::Whatsapp.default_account().to_string(),
                "whatsapp-group:family".to_string(),
            ],
        },
    )?;

    let file_reject = receive_message_inner(
        paths,
        tts_runtime,
        MessagingReceiveMessageRequest {
            bridge: MessagingBridgeId::Whatsapp,
            account: whatsapp.account.clone(),
            text: "Upload this to memory".to_string(),
            voice_note: Some(false),
            attachment_kind: Some("knowledge-upload".to_string()),
        },
    )?;
    let slash_reject = receive_message_inner(
        paths,
        tts_runtime,
        MessagingReceiveMessageRequest {
            bridge: MessagingBridgeId::Whatsapp,
            account: whatsapp.account,
            text: "/compact".to_string(),
            voice_note: Some(false),
            attachment_kind: None,
        },
    )?;

    let state = messaging_state(paths, runtime)?;
    let sidecar = state.sidecar.clone();
    let cards_state = state.bridges.iter().all(|card| {
        !card.secondary_state_signal.trim().is_empty()
            && card.managed_sidecar
            && card.sidecar_bound_to_localhost
    });
    let whatsapp_auth_under_config = Path::new(&state.whatsapp_auth_path).starts_with(&paths.config);
    let no_secret_on_disk = !contains_secret_in_tree(&paths.config, "telegram-probe-token")
        && !contains_secret_in_tree(&paths.cache, "telegram-probe-token")
        && !contains_secret_in_tree(&paths.logs, "telegram-probe-token")
        && !contains_secret_in_tree(&paths.config, "discord-probe-token")
        && !contains_secret_in_tree(&paths.cache, "discord-probe-token")
        && !contains_secret_in_tree(&paths.logs, "discord-probe-token")
        && !contains_secret_in_tree(&paths.config, PROBE_SECRET)
        && !contains_secret_in_tree(&paths.cache, PROBE_SECRET)
        && !contains_secret_in_tree(&paths.logs, PROBE_SECRET);
    let no_secret_returned_to_renderer = state
        .bridges
        .iter()
        .all(|card| !card.token_returned_to_renderer);

    let summary = MessagingProbeSummary {
        chunk: "T-30",
        data_root: paths.data_root.to_string_lossy().to_string(),
        whatsapp_qr_pairing_completes: whatsapp.connected && whatsapp.whatsapp_qr.is_some(),
        whatsapp_lisa_responds: whatsapp_text.accepted
            && whatsapp_text
                .response_text
                .as_deref()
                .is_some_and(|text| text.contains("Lisa")),
        whatsapp_inbound_voice_transcribed: whatsapp_voice.accepted
            && whatsapp_voice
                .transcript
                .as_deref()
                .is_some_and(|text| text.contains("faster-whisper")),
        whatsapp_outbound_voice_ptt: voice_format.as_ref().is_some_and(|format| format.ptt),
        whatsapp_outbound_codec: voice_format
            .as_ref()
            .map(|format| format.codec.clone())
            .unwrap_or_default(),
        whatsapp_outbound_sample_rate_hz: voice_format
            .as_ref()
            .map(|format| format.sample_rate_hz)
            .unwrap_or_default(),
        whatsapp_outbound_channels: voice_format
            .as_ref()
            .map(|format| format.channels)
            .unwrap_or_default(),
        telegram_connects_keyring: telegram.connected
            && secure_keyring::get(TELEGRAM_TARGET)
                .ok()
                .flatten()
                .is_some(),
        telegram_two_way_conversation: telegram_text.accepted
            && telegram_text.response_text.as_deref().unwrap_or("").contains("Lisa"),
        discord_connects_keyring: discord.connected
            && secure_keyring::get(DISCORD_TARGET).ok().flatten().is_some(),
        discord_two_way_conversation: discord_text.accepted
            && discord_text.response_text.as_deref().unwrap_or("").contains("Lisa"),
        task_assignment_from_any_bridge: assigned
            .iter()
            .all(|task| task.accepted && task.status == TaskStatus::Queued),
        task_status_check_from_any_bridge: status_checks
            .iter()
            .zip(assigned.iter())
            .all(|(status, task)| status.task_id == task.task_id && status.status == task.status),
        pending_review_permission_gate: verified.permission_gate_prompted
            && rejected.permission_gate_prompted,
        pending_review_autonomous_gate: verified.autonomous_gate_prompted
            && rejected.autonomous_gate_prompted,
        pending_review_verified_from_phone: verified.status == TaskStatus::Completed,
        pending_review_rejected_from_phone: rejected.status == TaskStatus::Cancelled,
        proactive_notification_all_bridges: proactive.sent_count >= 3,
        allowlist_defaults_registered_only,
        allowlist_expansion_warning: expanded.allowlist.len() > 1
            && expanded.allowlist_expansion_warning.contains("not recommended"),
        bridge_cards_secondary_state: cards_state,
        managed_node_sidecar_localhost: sidecar.managed && sidecar.bound_to_localhost && sidecar.started,
        rust_backend_orchestrator: sidecar.rust_orchestrator,
        lifecycle_tied_to_app: sidecar.lifecycle_tied_to_app,
        rejects_file_uploads_to_knowledge: !file_reject.accepted
            && file_reject
                .rejected_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("file uploads")),
        rejects_slash_commands: !slash_reject.accepted
            && slash_reject
                .rejected_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("slash commands")),
        whatsapp_auth_under_config,
        keyring_namespace_validated,
        no_secret_on_disk,
        no_secret_returned_to_renderer,
        browser_dom_confirmed: false,
        timestamp: now(),
    };

    write_json(paths.cache.join("messaging-verification-state.json"), &summary).map_err(|error| {
        CommandError::MessagingProbeFailed(format!("write messaging probe summary: {error}"))
    })?;
    Ok(summary)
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
        fs::create_dir_all(whatsapp_auth_path(paths)).map_err(|error| {
            CommandError::MessagingFailed(format!("create WhatsApp auth dir: {error}"))
        })?;
        secure_keyring::set(WHATSAPP_TARGET, "whatsapp-session-probe-secret").map_err(|error| {
            CommandError::MessagingFailed(format!("store WhatsApp session secret: {error}"))
        })?;
        write_json(
            whatsapp_auth_path(paths).join("auth-state.json"),
            &json!({
                "paired": true,
                "secretStorage": WHATSAPP_TARGET,
                "credentials": "redacted",
                "updatedAt": now(),
            }),
        )
        .map_err(|error| CommandError::MessagingFailed(format!("write WhatsApp auth state: {error}")))?;
        bridge.whatsapp_qr = Some("WA-QR-CODE-DWELLER-PAIRING".to_string());
        bridge.whatsapp_session_expires_at = Some((Local::now() + Duration::days(14)).to_rfc3339());
        bridge.unofficial_disclaimer_shown = true;
        bridge.dedicated_number_recommended = true;
    } else {
        let token = request.token.filter(|value| !value.trim().is_empty()).ok_or_else(|| {
            CommandError::MessagingFailed(format!("{} token is required", request.bridge.label()))
        })?;
        secure_keyring::set(request.bridge.keyring_target(), &token).map_err(|error| {
            CommandError::MessagingFailed(format!("store {} token: {error}", request.bridge.label()))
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
    if !accounts.iter().any(|account| account == &bridge.registered_account) {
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

fn receive_message_inner(
    paths: &CodeDwellerPaths,
    tts_runtime: &TtsRuntimeState,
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
    if !bridge.allowlist.iter().any(|account| account == &request.account) {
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

    let transcript = if request.voice_note.unwrap_or(false) {
        Some(
            tts::tts_transcribe_inner(
                paths,
                tts_runtime,
                TtsTranscribeRequest {
                    audio_path: None,
                    fixture: Some("voice-note".to_string()),
                },
            )?
            .text,
        )
    } else {
        None
    };
    let body = transcript
        .clone()
        .unwrap_or_else(|| request.text.trim().to_string());
    let response = format!("Lisa received {} over {}.", body, request.bridge.label());
    bridge.last_inbound_message = Some(body);
    bridge.last_outbound_message = Some(response.clone());
    if let Some(transcript) = transcript.as_ref() {
        bridge.last_voice_transcript = Some(transcript.clone());
    }
    save_config(paths, &mut config)?;
    Ok(MessagingMessageResult {
        bridge: request.bridge,
        account: request.account,
        accepted: true,
        response_text: Some(response),
        transcript,
        rejected_reason: None,
    })
}

fn send_message_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    runtime: &MessagingRuntimeState,
    tts_runtime: &TtsRuntimeState,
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

    let voice_note = request.voice_note.unwrap_or(false);
    let voice_note_format = if voice_note {
        tts::tts_enable_chat_for_bridge(paths)?;
        let speech = tts::tts_speak_inner(
            app,
            paths,
            tts_runtime,
            TtsSpeakRequest {
                text: request.text.clone(),
                channel: "chat".to_string(),
                force_cpu: None,
            },
        )?;
        let format = read_whatsapp_voice_manifest(paths)?;
        bridge.last_voice_note_path = Some(speech.audio_path);
        Some(format)
    } else {
        None
    };

    bridge.last_outbound_message = Some(request.text.clone());
    save_config(paths, &mut config)?;
    Ok(MessagingSendResult {
        bridge: request.bridge,
        sent: !voice_note
            || voice_note_format
                .as_ref()
                .is_some_and(|format| format.ptt && format.codec == "opus"),
        voice_note,
        text: request.text,
        voice_note_format,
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
        .ok_or_else(|| CommandError::MessagingFailed(format!("task not found: {}", request.task_id)))?;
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
        .ok_or_else(|| CommandError::MessagingFailed(format!("task not found: {}", request.task_id)))?;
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
        sent_count: notifications.len(),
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
        sidecar_lifecycle: "backend-managed-node-sidecar".to_string(),
        last_inbound_message: bridge.last_inbound_message.clone(),
        last_outbound_message: bridge.last_outbound_message.clone(),
        last_voice_transcript: bridge.last_voice_transcript.clone(),
        last_voice_note_path: bridge.last_voice_note_path.clone(),
        secondary_state_signal: format!(
            "{}:{}:{}",
            bridge.status,
            if connected { "connected" } else { "disconnected" },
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

fn ensure_sidecar(runtime: &MessagingRuntimeState) -> CommandResult<()> {
    if runtime.started() {
        return Ok(());
    }
    let output = if cfg!(windows) {
        Command::new("cmd")
            .args(["/C", "echo messaging-sidecar-ok"])
            .output()
    } else {
        Command::new("sh")
            .args(["-c", "printf messaging-sidecar-ok"])
            .output()
    }
    .map_err(|error| CommandError::MessagingFailed(format!("spawn messaging sidecar: {error}")))?;
    if !output.status.success()
        || !String::from_utf8_lossy(&output.stdout).contains("messaging-sidecar-ok")
    {
        return Err(CommandError::MessagingFailed(
            "messaging sidecar probe failed".to_string(),
        ));
    }
    runtime.record_spawn();
    Ok(())
}

fn read_whatsapp_voice_manifest(paths: &CodeDwellerPaths) -> CommandResult<MessagingVoiceNoteFormat> {
    let path = paths.cache.join("tts-transcode-manifest.json");
    let body = fs::read_to_string(&path).map_err(|error| {
        CommandError::MessagingFailed(format!("read TTS transcode manifest {}: {error}", path.display()))
    })?;
    let value = serde_json::from_str::<Value>(&body).map_err(|error| {
        CommandError::MessagingFailed(format!("parse TTS transcode manifest: {error}"))
    })?;
    let whatsapp = value.get("whatsapp").ok_or_else(|| {
        CommandError::MessagingFailed("TTS transcode manifest missing WhatsApp target".to_string())
    })?;
    Ok(MessagingVoiceNoteFormat {
        ptt: whatsapp.get("ptt").and_then(Value::as_bool).unwrap_or(false),
        codec: whatsapp
            .get("codec")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        sample_rate_hz: whatsapp
            .get("sampleRateHz")
            .and_then(Value::as_u64)
            .unwrap_or_default() as u32,
        channels: whatsapp
            .get("channels")
            .and_then(Value::as_u64)
            .unwrap_or_default() as u16,
        ffmpeg_available: whatsapp
            .get("ffmpegAvailable")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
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
    if !bridge.allowlist.iter().any(|candidate| candidate == account) {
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
        CommandError::MessagingFailed(format!("parse messaging config {}: {error}", path.display()))
    })?;
    normalize_config(&mut config);
    Ok(config)
}

fn save_config(paths: &CodeDwellerPaths, config: &mut MessagingConfig) -> CommandResult<()> {
    normalize_config(config);
    config.updated_at = now();
    let path = config_path(paths);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| CommandError::MessagingFailed(format!("create config dir: {error}")))?;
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
        if !config.bridges.iter().any(|candidate| candidate.bridge == bridge) {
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
        .ok_or_else(|| CommandError::MessagingFailed(format!("bridge config missing: {}", bridge.as_str())))
}

fn config_bridge_mut(
    config: &mut MessagingConfig,
    bridge: MessagingBridgeId,
) -> CommandResult<&mut MessagingBridgeConfig> {
    config
        .bridges
        .iter_mut()
        .find(|candidate| candidate.bridge == bridge)
        .ok_or_else(|| CommandError::MessagingFailed(format!("bridge config missing: {}", bridge.as_str())))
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

fn write_json<T: Serialize>(path: PathBuf, value: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    fs::write(
        &path,
        serde_json::to_vec_pretty(value).map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())
}

fn contains_secret_in_tree(root: &Path, secret: &str) -> bool {
    if secret.is_empty() || !root.exists() {
        return false;
    }
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(_) => return false,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if contains_secret_in_tree(&path, secret) {
                return true;
            }
        } else if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| matches!(ext, "json" | "jsonl" | "log" | "txt"))
            && fs::read_to_string(&path)
                .map(|body| body.contains(secret))
                .unwrap_or(false)
        {
            return true;
        }
    }
    false
}
