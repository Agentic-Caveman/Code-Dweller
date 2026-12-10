//! Messaging bridges: WhatsApp (Baileys), Telegram (grammY), Discord
//! (discord.js) behind one Rust-orchestrated Node gateway sidecar.
//!
//! The sidecar (resources/bridge) does platform I/O only. All policy —
//! allowlist, pairing, task routing — lives here, fed by the sidecar's SSE
//! event stream. Tokens live in the OS keyring and travel to the sidecar
//! only inside start-request bodies over localhost; the renderer never sees
//! them. The WhatsApp credential is the Baileys auth directory itself.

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
    sessions::RunStatus,
    voice_runtime::VoiceRuntime,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager, State};

const CONFIG_FILE: &str = "messaging-bridges.json";
const WHATSAPP_TARGET: &str = "CodeDweller_MESSAGING_WHATSAPP_SESSION";
const TELEGRAM_TARGET: &str = "CodeDweller_MESSAGING_TELEGRAM";
const DISCORD_TARGET: &str = "CodeDweller_MESSAGING_DISCORD";
pub const MESSAGING_UPDATED_EVENT: &str = "messaging-bridge-updated";
/// Accepted plain inbound message handed to the renderer, which injects it
/// into the live caveman chat session and replies via
/// `messaging_send_bridge_reply` when the turn finishes.
pub const MESSAGING_AGENT_INBOUND_EVENT: &str = "messaging-bridge-agent-inbound";

const PAIRING_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const PAIRING_TTL_SECS: i64 = 3600;
const MAX_PENDING_PAIRINGS: usize = 3;
const SIDECAR_HEALTH_TIMEOUT: Duration = Duration::from_secs(30);

struct BridgeWorker {
    child: Child,
    port: u16,
    secret: String,
}

#[derive(Default)]
pub struct MessagingRuntimeState {
    worker: Mutex<Option<BridgeWorker>>,
    managed_spawn_count: AtomicU64,
    sidecar_started: AtomicBool,
    maintenance: AtomicBool,
    delivery_shutdown: AtomicBool,
}

struct BridgeMaintenanceGuard<'a>(&'a MessagingRuntimeState);
impl Drop for BridgeMaintenanceGuard<'_> {
    fn drop(&mut self) {
        self.0.maintenance.store(false, Ordering::Release);
    }
}

impl MessagingRuntimeState {
    fn begin_upgrade(&self) -> CommandResult<BridgeMaintenanceGuard<'_>> {
        self.maintenance.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| CommandError::MessagingFailed("Messaging Bridge upgrade is already in progress".into()))?;
        Ok(BridgeMaintenanceGuard(self))
    }
}

static BRIDGE_INSTALL_LOCK: Mutex<()> = Mutex::new(());

impl MessagingRuntimeState {
    fn spawn_count(&self) -> u64 {
        self.managed_spawn_count.load(Ordering::Relaxed)
    }

    pub(crate) fn started(&self) -> bool {
        self.sidecar_started.load(Ordering::Relaxed)
    }

    /// Suspend only the Node gateway for a managed package upgrade. Unlike
    /// app shutdown this does not disable delivery or clear saved connections:
    /// ensure_sidecar reconnects them after a successful replacement.
    fn stop_worker_for_upgrade(&self) -> CommandResult<()> {
        let mut worker = self.worker.lock().map_err(|_| {
            CommandError::MessagingFailed("bridge worker slot poisoned".into())
        })?;
        if let Some(mut current) = worker.take() {
            let _ = current.child.kill();
            current.child.wait().map_err(|error| {
                CommandError::MessagingFailed(format!("stop bridge worker for upgrade: {error}"))
            })?;
        }
        self.sidecar_started.store(false, Ordering::Relaxed);
        Ok(())
    }

    fn current_port(&self) -> Option<u16> {
        self.worker
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(|worker| worker.port))
    }

    /// Kill the sidecar (app exit).
    pub fn shutdown(&self) {
        self.delivery_shutdown.store(true, Ordering::Relaxed);
        if let Ok(mut guard) = self.worker.lock() {
            if let Some(mut worker) = guard.take() {
                let _ = worker.child.kill();
                let _ = worker.child.wait();
            }
        }
        self.sidecar_started.store(false, Ordering::Relaxed);
    }

    pub(crate) fn delivery_stopped(&self) -> bool { self.delivery_shutdown.load(Ordering::Relaxed) }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum MessagingBridgeId {
    Whatsapp,
    Telegram,
    Discord,
}

impl MessagingBridgeId {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Whatsapp => "whatsapp",
            Self::Telegram => "telegram",
            Self::Discord => "discord",
        }
    }

    fn from_str(value: &str) -> Option<Self> {
        match value {
            "whatsapp" => Some(Self::Whatsapp),
            "telegram" => Some(Self::Telegram),
            "discord" => Some(Self::Discord),
            _ => None,
        }
    }

    pub(crate) fn label(self) -> &'static str {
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

    fn requires_token(self) -> bool {
        matches!(self, Self::Telegram | Self::Discord)
    }
}

fn bridge_home_session_id(bridge: MessagingBridgeId) -> String {
    format!("sess-bridge-{}", bridge.as_str())
}

pub(crate) fn owns_session_id(session_id: &str) -> bool {
    [
        MessagingBridgeId::Whatsapp,
        MessagingBridgeId::Telegram,
        MessagingBridgeId::Discord,
    ]
    .into_iter()
    .any(|bridge| bridge_home_session_id(bridge) == session_id)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingPairing {
    pub code: String,
    pub sender_id: String,
    pub sender_display: String,
    pub chat_id: String,
    pub requested_at: String,
    pub expires_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MessagingBridgeConfig {
    bridge: MessagingBridgeId,
    connected: bool,
    status: String,
    registered_account: String,
    allowlist: Vec<String>,
    #[serde(default)]
    allowlist_names: BTreeMap<String, String>,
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
    #[serde(default = "default_dm_policy")]
    dm_policy: String,
    #[serde(default)]
    pending_pairings: Vec<PendingPairing>,
    /// Chat the next outbound message goes to; captured from the most recent
    /// accepted inbound message (and the own-number chat for WhatsApp).
    #[serde(default)]
    last_chat_id: Option<String>,
}

fn default_dm_policy() -> String {
    "allowlist".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MessagingConfig {
    bridges: Vec<MessagingBridgeConfig>,
    proactive_notifications: Vec<MessagingNotification>,
    last_run_id: Option<String>,
    updated_at: String,
    /// When set, the renderer rewrites voice-note replies into conversational
    /// speech (no markdown, code summarized) before synthesis. Falls back to
    /// the deterministic sanitizer when off, unsupported, or no model is loaded.
    #[serde(default = "default_conversational_voice")]
    conversational_voice_replies: bool,
}

fn default_conversational_voice() -> bool {
    true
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
    pub allowlist_names: BTreeMap<String, String>,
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
    pub dm_policy: String,
    pub pending_pairings: Vec<PendingPairing>,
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
    pub conversational_voice_replies: bool,
    pub timestamp: String,
    pub operators: Vec<crate::messaging_control::OperatorGrant>,
    pub session_bindings: Vec<crate::messaging_control::SessionBinding>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingConnectRequest {
    pub bridge: MessagingBridgeId,
    pub token: Option<String>,
    #[allow(dead_code)] // accepted for API compatibility; real identity comes from the platform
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
    #[serde(default)]
    pub names: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingDmPolicyRequest {
    pub bridge: MessagingBridgeId,
    pub policy: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingPairingResponseRequest {
    pub bridge: MessagingBridgeId,
    pub code: String,
    pub approve: bool,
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
    pub run_id: String,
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
    pub run_id: String,
    pub decision: MessagingReviewDecision,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingTaskResult {
    pub bridge: MessagingBridgeId,
    pub account: String,
    pub run_id: String,
    pub status: RunStatus,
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

/// Normalized inbound envelope pushed by the sidecar (matches the adapter
/// interface: sidecar does platform I/O only, policy happens here).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InboundEnvelope {
    bridge: String,
    sender_id: String,
    sender_display: String,
    chat_id: String,
    text: Option<String>,
    voice_note_path: Option<String>,
    attachment_kind: Option<String>,
    #[serde(default)]
    provider_message_id: Option<String>,
}

#[tauri::command]
pub async fn messaging_get_state(
    app: AppHandle,
) -> CommandResult<MessagingState> {
    // The state query includes a scan of every persisted session; it can be
    // expensive for established installations and must not hold the UI thread.
    tauri::async_runtime::spawn_blocking(move || {
        let paths = app.state::<CodeDwellerPaths>();
        let runtime = app.state::<MessagingRuntimeState>();
        messaging_state(paths.inner(), runtime.inner())
    }).await.map_err(|e| CommandError::MessagingFailed(format!("messaging state task failed: {e}")))?
}

#[tauri::command]
pub fn messaging_connect_bridge(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    runtime: State<'_, MessagingRuntimeState>,
    request: MessagingConnectRequest,
) -> CommandResult<MessagingBridgeCard> {
    connect_bridge_inner(&app, paths.inner(), runtime.inner(), request)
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
pub fn messaging_set_dm_policy(
    paths: State<'_, CodeDwellerPaths>,
    runtime: State<'_, MessagingRuntimeState>,
    request: MessagingDmPolicyRequest,
) -> CommandResult<MessagingBridgeCard> {
    if request.policy != "allowlist" && request.policy != "pairing" {
        return Err(CommandError::MessagingFailed(format!(
            "unsupported dm policy: {} (allowlist | pairing)",
            request.policy
        )));
    }
    let mut config = load_config(paths.inner())?;
    let bridge = config_bridge_mut(&mut config, request.bridge)?;
    bridge.dm_policy = request.policy;
    save_config(paths.inner(), &mut config)?;
    let bridge = config_bridge(&config, request.bridge)?;
    bridge_card(paths.inner(), runtime.inner(), bridge)
}

#[tauri::command]
pub fn messaging_respond_pairing(
    paths: State<'_, CodeDwellerPaths>,
    runtime: State<'_, MessagingRuntimeState>,
    request: MessagingPairingResponseRequest,
) -> CommandResult<MessagingBridgeCard> {
    let mut config = load_config(paths.inner())?;
    let bridge = config_bridge_mut(&mut config, request.bridge)?;
    prune_expired_pairings(bridge);
    let position = bridge
        .pending_pairings
        .iter()
        .position(|pending| pending.code.eq_ignore_ascii_case(&request.code))
        .ok_or_else(|| {
            CommandError::MessagingFailed(format!("pairing code not pending: {}", request.code))
        })?;
    let pending = bridge.pending_pairings.remove(position);
    let mut approved_sender: Option<PendingPairing> = None;
    if request.approve {
        if !bridge
            .allowlist
            .iter()
            .any(|entry| entry == &pending.sender_id)
        {
            bridge.allowlist.push(pending.sender_id.clone());
        }
        bridge.allowlist_expanded = bridge.allowlist.len() > 1;
        approved_sender = Some(pending);
    }
    save_config(paths.inner(), &mut config)?;

    // Tell the sender the outcome if the sidecar is up; best-effort.
    if let (Some(pending), Some(port)) = (&approved_sender, runtime.inner().current_port()) {
        if let Ok(guard) = runtime.inner().worker.lock() {
            if let Some(worker) = guard.as_ref() {
                let _ = sidecar_post(
                    port,
                    &worker.secret,
                    &format!("/bridges/{}/send", request.bridge.as_str()),
                    &json!({
                        "chatId": pending.chat_id,
                        "text": "You're approved. Messages will be processed from now on.",
                    }),
                );
            }
        }
    }

    let bridge = config_bridge(&config, request.bridge)?;
    bridge_card(paths.inner(), runtime.inner(), bridge)
}

#[tauri::command]
pub fn messaging_receive_message(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    request: MessagingReceiveMessageRequest,
) -> CommandResult<MessagingMessageResult> {
    // Test/dev ingress: same policy pipeline as real sidecar events, without
    // reply delivery.
    let envelope = InboundEnvelope {
        provider_message_id: None,
        bridge: request.bridge.as_str().to_string(),
        sender_id: request.account.clone(),
        sender_display: request.account.clone(),
        chat_id: request.account.clone(),
        text: Some(request.text),
        voice_note_path: None,
        attachment_kind: if request.voice_note.unwrap_or(false) {
            Some("voice-note".to_string())
        } else {
            request.attachment_kind
        },
    };
    process_inbound(&app, paths.inner(), None, envelope)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingConversationalVoiceRequest {
    pub enabled: bool,
}

/// Toggle the renderer-side conversational rewrite of voice-note replies. The
/// deterministic sanitizer stays on regardless; this only controls the extra
/// model pass that turns a verbose answer into natural speech.
#[tauri::command]
pub fn messaging_set_conversational_voice(
    paths: State<'_, CodeDwellerPaths>,
    request: MessagingConversationalVoiceRequest,
) -> CommandResult<bool> {
    let mut config = load_config(paths.inner())?;
    config.conversational_voice_replies = request.enabled;
    save_config(paths.inner(), &mut config)?;
    Ok(request.enabled)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingBridgeReplyRequest {
    pub bridge: MessagingBridgeId,
    pub chat_id: String,
    pub text: String,
    /// Speak the reply as a voice note (Kokoro TTS → Opus). The renderer sets
    /// this when the inbound message was itself a voice note (voice in → voice
    /// out). Falls back to text if TTS/ffmpeg is unavailable.
    pub voice_note: Option<bool>,
    pub ingress_receipt: Option<String>,
}

/// Voice replies are attempted immediately; failed transport/synthesis falls
/// back to durable text delivery to the admitted conversation.
#[tauri::command]
pub fn messaging_send_bridge_reply(
    app: AppHandle, paths: State<'_, CodeDwellerPaths>,
    runtime: State<'_, MessagingRuntimeState>, request: MessagingBridgeReplyRequest,
) -> CommandResult<MessagingSendResult> {
    let receipt = request.ingress_receipt.as_deref().ok_or_else(|| CommandError::MessagingFailed("Platform receipt required for bridge replies".into()))?;
    let origin = crate::messaging_control::verified_route(paths.inner(), receipt)?;
    if origin.principal.bridge != request.bridge || origin.principal.chat_id != request.chat_id {
        return Err(CommandError::MessagingFailed("Reply destination does not match admitted message".into()));
    }
    if request.voice_note.unwrap_or(false) {
        let voice = render_voice_note(paths.inner(), &request.text).ok().and_then(|path| {
            let (port, secret) = ensure_sidecar(&app, paths.inner(), runtime.inner()).ok()?;
            sidecar_post(port, &secret, &format!("/bridges/{}/send", request.bridge.as_str()),
                &json!({ "chatId": request.chat_id, "voiceNotePath": path.to_string_lossy() })).ok()
        });
        if voice.is_some() {
            return Ok(MessagingSendResult { bridge: request.bridge, sent: true, voice_note: true,
                text: request.text, voice_note_format: Some(MessagingVoiceNoteFormat {
                    ptt: true, codec: "opus".into(), sample_rate_hz: 48_000, channels: 1, ffmpeg_available: true,
                }) });
        }
    }
    crate::messaging_delivery::enqueue(paths.inner(), origin, format!("reply:{receipt}"), request.text.clone(), None, None)?;
    Ok(MessagingSendResult { bridge: request.bridge, sent: false, voice_note: false,
        text: request.text, voice_note_format: None })
}

#[tauri::command]
pub fn messaging_send_message(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    runtime: State<'_, MessagingRuntimeState>,
    request: MessagingSendMessageRequest,
) -> CommandResult<MessagingSendResult> {
    send_message_inner(&app, paths.inner(), runtime.inner(), request)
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
pub async fn messaging_review_task(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    permission_broker: State<'_, PermissionBrokerState>,
    autonomous_state: State<'_, AutonomousState>,
    request: MessagingReviewTaskRequest,
) -> CommandResult<MessagingTaskResult> {
    review_task_inner(
        &app,
        paths.inner(),
        permission_broker.inner(),
        autonomous_state.inner(),
        request,
    )
    .await
}

#[tauri::command]
pub fn messaging_send_proactive_notification(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    runtime: State<'_, MessagingRuntimeState>,
    request: MessagingNotificationRequest,
) -> CommandResult<MessagingNotificationResult> {
    send_proactive_notification_inner(&app, paths.inner(), runtime.inner(), request)
}

// ---------------------------------------------------------------------------
// Sidecar lifecycle (mirrors omnivoice_sidecar.rs: free_port → spawn hidden →
// /health poll → WorkerHandle slot → try_wait respawn → kill on exit).
// ---------------------------------------------------------------------------

/// Shared dependency-manager component id for the bridge sidecar deps.
pub(crate) const BRIDGE_COMPONENT_ID: &str = crate::deps_install::MESSAGING_BRIDGE_ID;

/// Locate the *runnable* bridge sidecar dir — needs `server.mjs` **and**
/// `node_modules`. Prefers the on-demand install under `data_root/deps`
/// (the real production path), then dev-tree layouts (where `node_modules`
/// exists because a dev ran the install). In a packaged app only the installed
/// location has deps, so a missing install produces the "use Install" error.
fn bridge_dir(app: &AppHandle, paths: &CodeDwellerPaths) -> CommandResult<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(dir) = std::env::var("CODE_DWELLER_BRIDGE_DIR") {
        candidates.push(PathBuf::from(dir));
    }
    // The opt-in install target — where `messaging_install_bridge` places the
    // sidecar + its npm deps.
    candidates.push(crate::deps_install::component_dir(
        paths,
        BRIDGE_COMPONENT_ID,
    ));
    if let Ok(resource_dir) = app.path().resource_dir() {
        candidates.push(resource_dir.join("resources").join("bridge"));
        candidates.push(resource_dir.join("bridge"));
    }
    candidates.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join("bridge"),
    );
    candidates
        .into_iter()
        .find(|candidate| {
            candidate.join("server.mjs").is_file() && candidate.join("node_modules").is_dir()
        })
        .ok_or_else(|| {
            CommandError::MessagingFailed(
                "messaging bridge is not installed — use Install on the Messaging bridge card first".to_string(),
            )
        })
}

/// Locate the bundled bridge **source** (server.mjs, adapters, package files) —
/// no `node_modules` required. This is what the installer copies into
/// `data_root/deps/messaging-bridge` before running the package install.
pub(crate) fn bridge_source_dir(app: &AppHandle) -> CommandResult<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(resource_dir) = app.path().resource_dir() {
        candidates.push(resource_dir.join("resources").join("bridge"));
        candidates.push(resource_dir.join("bridge"));
    }
    candidates.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join("bridge"),
    );
    candidates
        .into_iter()
        .find(|candidate| candidate.join("server.mjs").is_file())
        .ok_or_else(|| {
            CommandError::MessagingFailed(
                "bundled bridge source not found (resources/bridge/server.mjs)".to_string(),
            )
        })
}

/// Opt-in install for the messaging-bridge sidecar dependencies. Copies the
/// bundled source into `data_root/deps/messaging-bridge`, then pulls the pinned
/// npm deps (Baileys / grammY / discord.js / pino) from the npm registry — so
/// the authors get the download counts, and Code Dweller never redistributes
/// their (incl. GPL `libsignal`) work. Returns immediately; progress streams on
/// `deps-install:progress`. Steady-state remains Connect/Disconnect.
#[tauri::command]
pub fn messaging_install_bridge(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<()> {
    let paths = paths.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _ = install_bridge(&app, &paths);
    });
    Ok(())
}

pub(crate) fn install_bridge(app: &AppHandle, paths: &CodeDwellerPaths) -> CommandResult<()> {
    let _install_lock = BRIDGE_INSTALL_LOCK.lock().map_err(|_| {
        CommandError::MessagingFailed("bridge installation lock is poisoned".into())
    })?;
    // Downloads are prepared while the old bridge is still serving messages.
    // install_bridge_inner stops/restarts it only for the final verified swap.
    let result = install_bridge_inner(app, paths);
    if let Err(error) = &result {
        let mut progress =
            crate::deps_install::DepInstallProgress::new(BRIDGE_COMPONENT_ID, "failed");
        progress.message = Some(format!("{error:?}"));
        crate::deps_install::emit_progress(app, &progress);
    }
    result
}

/// The managed Remove action shares the same lock and maintenance gate as
/// Install/Upgrade. Checking only a running flag in the generic command would
/// race an in-flight bridge restart or staged upgrade.
pub(crate) fn uninstall_bridge(app: &AppHandle, paths: &CodeDwellerPaths) -> CommandResult<()> {
    let _install_lock = BRIDGE_INSTALL_LOCK.lock().map_err(|_| {
        CommandError::MessagingFailed("bridge installation lock is poisoned".into())
    })?;
    let runtime = app.try_state::<MessagingRuntimeState>();
    let _maintenance = runtime.as_ref().map(|runtime| runtime.begin_upgrade()).transpose()?;
    if runtime.as_ref().is_some_and(|runtime| runtime.started()) {
        return Err(CommandError::MessagingFailed(
            "Messaging Bridge is running. Disconnect or stop it before removal.".into(),
        ));
    }
    crate::deps_install::remove_component(paths, BRIDGE_COMPONENT_ID)?;
    let mut completed = crate::deps_install::DepInstallProgress::new(BRIDGE_COMPONENT_ID, "ready");
    completed.message = Some("Messaging Bridge removed".into());
    crate::deps_install::emit_progress(app, &completed);
    Ok(())
}

fn install_bridge_inner(app: &AppHandle, paths: &CodeDwellerPaths) -> CommandResult<()> {
    use crate::deps_install::DepInstallProgress;

    crate::deps_install::emit_progress(
        app,
        &DepInstallProgress::new(BRIDGE_COMPONENT_ID, "resolving"),
    );

    // Node's package manager must be on PATH — the bridge already requires
    // system Node to *run* the sidecar, so requiring it to *install* is no new
    // imposition. Same detect-and-guide shape as OmniVoice's Python probe.
    let npm = detect_npm().map_err(CommandError::MessagingFailed)?;

    let source = bridge_source_dir(app)?;
    let target = crate::deps_install::component_dir(paths, BRIDGE_COMPONENT_ID);
    let deps_root = crate::deps_install::deps_root(paths);
    fs::create_dir_all(&deps_root)
        .map_err(|error| CommandError::MessagingFailed(format!("bridge install dir: {error}")))?;
    // npm installs into a separate staging directory. The existing bridge
    // remains usable until the replacement is complete and verified.
    let staging = tempfile::Builder::new()
        .prefix("messaging-bridge-staging-")
        .tempdir_in(&deps_root)
        .map_err(|error| CommandError::MessagingFailed(format!("stage bridge upgrade: {error}")))?;
    let staged = staging.path();

    {
        let mut progress = DepInstallProgress::new(BRIDGE_COMPONENT_ID, "unpacking");
        progress.message = Some("Copying bridge sidecar…".to_string());
        crate::deps_install::emit_progress(app, &progress);
    }
    for file in ["server.mjs", "package.json", "package-lock.json"] {
        let from = source.join(file);
        if from.is_file() {
            fs::copy(&from, staged.join(file)).map_err(|error| {
                CommandError::MessagingFailed(format!("copy bridge {file}: {error}"))
            })?;
        }
    }
    copy_bridge_source(&source, staged)?;

    // Managed upgrades are pinned. A missing bundled lockfile is a broken
    // release, never permission to pull unconstrained latest npm packages.
    if !staged.join("package-lock.json").is_file() {
        return Err(CommandError::MessagingFailed(
            "bundled Messaging Bridge is missing package-lock.json".into(),
        ));
    }
    let args = ["ci", "--omit=dev", "--no-audit", "--no-fund"];
    {
        let mut progress = DepInstallProgress::new(BRIDGE_COMPONENT_ID, "downloading");
        progress.message = Some("Installing bridge dependencies from npm…".to_string());
        crate::deps_install::emit_progress(app, &progress);
    }
    run_npm_streaming(app, &npm, staged, &args)?;

    if !staged.join("node_modules").is_dir() {
        return Err(CommandError::MessagingFailed(
            "bridge dependency install finished but node_modules is missing".to_string(),
        ));
    }

    // Files are now ready. Stop the live Node process only for the swap, then
    // resume its saved connections. A failed download never causes downtime.
    let backup = deps_root.join(".messaging-bridge-previous");
    if backup.exists() {
        return Err(CommandError::MessagingFailed(format!(
            "previous bridge upgrade backup exists at {}; resolve it before upgrading",
            backup.display()
        )));
    }
    let runtime = app.try_state::<MessagingRuntimeState>();
    let _maintenance = runtime.as_ref().map(|runtime| runtime.begin_upgrade()).transpose()?;
    let was_running = runtime.as_ref().is_some_and(|runtime| runtime.started());
    // A killed worker can emit a final disconnected status. Preserve the
    // operator's intended connected bridges BEFORE stopping it, so Telegram
    // and Discord still reconnect even if that status updates the config.
    let reconnect_ids: Vec<MessagingBridgeId> = if was_running {
        load_config(paths).map(|config| config.bridges.into_iter()
            .filter(|bridge| bridge.connected)
            .map(|bridge| bridge.bridge)
            .collect()).unwrap_or_default()
    } else {
        Vec::new()
    };
    if was_running {
        runtime.as_ref().expect("checked runtime").stop_worker_for_upgrade()?;
    }
    let had_previous = target.exists();
    if had_previous {
        if let Err(error) = fs::rename(&target, &backup) {
            if was_running {
                let _ = ensure_sidecar_inner(app, paths, runtime.as_ref().expect("checked runtime"), true, &reconnect_ids);
            }
            return Err(CommandError::MessagingFailed(format!("back up installed bridge: {error}")));
        }
    }
    if let Err(error) = fs::rename(staged, &target) {
        if had_previous {
            if let Err(restore) = fs::rename(&backup, &target) {
                return Err(CommandError::MessagingFailed(format!(
                    "bridge activation failed ({error}) and rollback failed ({restore}); previous installation retained at {}",
                    backup.display()
                )));
            }
        }
        if was_running {
            let _ = ensure_sidecar_inner(app, paths, runtime.as_ref().expect("checked runtime"), true, &reconnect_ids);
        }
        return Err(CommandError::MessagingFailed(format!("activate upgraded bridge: {error}")));
    }

    let version = read_bridge_version(&target).unwrap_or_else(|| "0.0.0".to_string());
    let activation = crate::deps_install::write_installed_marker(paths, BRIDGE_COMPONENT_ID, &version, None)
        .and_then(|()| {
            if was_running {
                ensure_sidecar_inner(app, paths, runtime.as_ref().expect("checked runtime"), true, &reconnect_ids).map(|_| ())
            } else {
                Ok(())
            }
        });
    if let Err(error) = activation {
        // Never leave an installed marker that claims a failed activation.
        let _ = fs::remove_dir_all(&target);
        if had_previous {
            fs::rename(&backup, &target).map_err(|restore| CommandError::MessagingFailed(
                format!("bridge upgrade failed ({error:?}) and rollback failed: {restore}; backup at {}", backup.display())
            ))?;
        }
        if was_running {
            let _ = ensure_sidecar_inner(app, paths, runtime.as_ref().expect("checked runtime"), true, &reconnect_ids);
        }
        return Err(error);
    }
    let cleanup_warning = if had_previous {
        fs::remove_dir_all(&backup).err().map(|error|
            format!("Previous bridge backup could not be removed at {}: {error}", backup.display()))
    } else { None };

    let mut ready = DepInstallProgress::new(BRIDGE_COMPONENT_ID, "ready");
    ready.message = Some(cleanup_warning.unwrap_or_else(||
        "Messaging Bridge upgraded; reconnecting saved accounts.".to_string()));
    crate::deps_install::emit_progress(app, &ready);
    Ok(())
}

/// Windows ships npm as `npm.cmd`; probe both so `Command::new` resolves it.
fn detect_npm() -> Result<String, String> {
    for candidate in ["npm", "npm.cmd"] {
        let ok = hidden_command(candidate)
            .arg("--version")
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false);
        if ok {
            return Ok(candidate.to_string());
        }
    }
    Err("npm (Node.js) was not found on PATH. Install Node.js 18+ and try again.".to_string())
}

fn run_npm_streaming(
    app: &AppHandle,
    npm: &str,
    cwd: &std::path::Path,
    args: &[&str],
) -> CommandResult<()> {
    use crate::deps_install::DepInstallProgress;
    let mut child = hidden_command(npm)
        .args(args)
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| CommandError::MessagingFailed(format!("start npm: {error}")))?;

    // Drain stderr on its own thread so a full stderr pipe can't deadlock npm
    // while we're reading stdout (same class of bug as the pip installer).
    let stderr_handle = child.stderr.take().map(|mut stderr| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            text
        })
    });

    if let Some(stdout) = child.stdout.take() {
        let reader = BufReader::new(stdout);
        let mut last_emit = Instant::now();
        for line in reader.lines().map_while(Result::ok) {
            let trimmed = line.trim().to_string();
            if trimmed.is_empty() {
                continue;
            }
            if last_emit.elapsed() >= Duration::from_millis(300) {
                last_emit = Instant::now();
                let mut progress = DepInstallProgress::new(BRIDGE_COMPONENT_ID, "downloading");
                progress.message = Some(trimmed);
                crate::deps_install::emit_progress(app, &progress);
            }
        }
    }
    let stderr_text = stderr_handle
        .map(|handle| handle.join().unwrap_or_default())
        .unwrap_or_default();
    let status = child
        .wait()
        .map_err(|error| CommandError::MessagingFailed(format!("npm wait: {error}")))?;
    if !status.success() {
        let detail = stderr_text
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("npm failed without output");
        return Err(CommandError::MessagingFailed(format!(
            "bridge dependency install failed: {detail}"
        )));
    }
    Ok(())
}

pub(crate) fn read_bridge_version(dir: &std::path::Path) -> Option<String> {
    let raw = fs::read_to_string(dir.join("package.json")).ok()?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    value
        .get("version")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Refresh code only: preserve installed dependencies and linked accounts.
fn copy_bridge_source(source: &std::path::Path, target: &std::path::Path) -> CommandResult<()> {
    fs::create_dir_all(target).map_err(|error| CommandError::MessagingFailed(format!("Create bridge directory: {error}")))?;
    for entry in fs::read_dir(source).map_err(|error| CommandError::MessagingFailed(format!("Read bundled bridge: {error}")))? {
        let entry = entry.map_err(|error| CommandError::MessagingFailed(error.to_string()))?;
        let path = entry.path();
        if path.is_file() && path.extension().is_some_and(|extension| extension == "mjs") {
            fs::copy(&path, target.join(entry.file_name())).map_err(|error| CommandError::MessagingFailed(format!("Update bridge source: {error}")))?;
        }
    }
    copy_dir_recursive(&source.join("adapters"), &target.join("adapters"))?;
    // Commit the version marker last, so a failed/crashed copy is retried.
    fs::copy(source.join("package.json"), target.join("package.json"))
        .map_err(|error| CommandError::MessagingFailed(format!("Commit bridge source version: {error}")))?;
    Ok(())
}

fn copy_dir_recursive(from: &std::path::Path, to: &std::path::Path) -> CommandResult<()> {
    if !from.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(to)
        .map_err(|error| CommandError::MessagingFailed(format!("bridge copy dir: {error}")))?;
    for entry in fs::read_dir(from)
        .map_err(|error| CommandError::MessagingFailed(format!("bridge read dir: {error}")))?
    {
        let entry = entry
            .map_err(|error| CommandError::MessagingFailed(format!("bridge dir entry: {error}")))?;
        let dest = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir_recursive(&entry.path(), &dest)?;
        } else {
            fs::copy(entry.path(), &dest).map_err(|error| {
                CommandError::MessagingFailed(format!("bridge copy file: {error}"))
            })?;
        }
    }
    Ok(())
}

fn hidden_command(program: &str) -> Command {
    let mut command = Command::new(program);
    crate::windows_spawn::mark_no_window(&mut command);
    command
}

fn free_port() -> CommandResult<u16> {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .map(|addr| addr.port())
        .map_err(|error| CommandError::MessagingFailed(format!("allocate bridge port: {error}")))
}

fn new_secret() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

fn http_client(timeout: Duration) -> CommandResult<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .timeout(timeout)
        .build()
        .map_err(|error| CommandError::MessagingFailed(format!("bridge http client: {error}")))
}

fn sidecar_post(port: u16, secret: &str, path: &str, body: &Value) -> CommandResult<Value> {
    let client = http_client(Duration::from_secs(60))?;
    let response = client
        .post(format!("http://127.0.0.1:{port}{path}"))
        .header("x-bridge-secret", secret)
        .json(body)
        .send()
        .map_err(|error| {
            CommandError::MessagingFailed(format!("bridge request {path}: {error}"))
        })?;
    let value: Value = response.json().map_err(|error| {
        CommandError::MessagingFailed(format!("bridge response {path}: {error}"))
    })?;
    if value.get("ok").and_then(Value::as_bool) != Some(true) {
        let message = value
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("bridge sidecar rejected the request")
            .to_string();
        return Err(CommandError::MessagingFailed(message));
    }
    Ok(value)
}

/// Ensure the Node gateway is running and its event stream is being consumed.
/// Returns (port, secret) for follow-up commands. Respawns a dead child and
/// restarts previously-connected bridges after every (re)spawn.
fn ensure_sidecar(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    runtime: &MessagingRuntimeState,
) -> CommandResult<(u16, String)> {
    ensure_sidecar_inner(app, paths, runtime, false, &[])
}

fn ensure_sidecar_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    runtime: &MessagingRuntimeState,
    during_upgrade: bool,
    reconnect_ids: &[MessagingBridgeId],
) -> CommandResult<(u16, String)> {
    let mut guard = runtime
        .worker
        .lock()
        .map_err(|_| CommandError::MessagingFailed("bridge worker slot poisoned".to_string()))?;
    if !during_upgrade && runtime.maintenance.load(Ordering::Acquire) {
        return Err(CommandError::MessagingFailed(
            "Messaging Bridge upgrade is in progress; retry after it completes".into(),
        ));
    }
    if let Some(worker) = guard.as_mut() {
        match worker.child.try_wait() {
            Ok(None) => return Ok((worker.port, worker.secret.clone())),
            _ => {
                *guard = None; // exited — respawn below
            }
        }
    }

    // The managed dependency install is the ONLY path that replaces sidecar
    // source/dependencies. An app restart must not partly upgrade JavaScript
    // behind the installed marker or without matching npm dependencies.
    let dir = bridge_dir(app, paths)?;
    let port = free_port()?;
    let secret = new_secret();
    // Sidecar stdout/stderr carry the adapters' inbound-drop diagnostics —
    // append them to logs/bridge-sidecar.log instead of discarding them.
    let (sidecar_stdout, sidecar_stderr) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(paths.logs.join("bridge-sidecar.log"))
        .ok()
        .and_then(|file| file.try_clone().ok().map(|clone| (file, clone)))
        .map(|(out, err)| (Stdio::from(out), Stdio::from(err)))
        .unwrap_or_else(|| (Stdio::null(), Stdio::null()));
    let mut child = hidden_command("node")
        .arg(dir.join("server.mjs"))
        .current_dir(&dir)
        .env("BRIDGE_PORT", port.to_string())
        .env("BRIDGE_SECRET", &secret)
        .stdout(sidecar_stdout)
        .stderr(sidecar_stderr)
        .spawn()
        .map_err(|error| {
            CommandError::MessagingFailed(format!(
                "start bridge sidecar (is Node.js installed?): {error}"
            ))
        })?;

    let client = http_client(Duration::from_secs(3))?;
    let health_url = format!("http://127.0.0.1:{port}/health");
    let deadline = Instant::now() + SIDECAR_HEALTH_TIMEOUT;
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Err(CommandError::MessagingFailed(format!(
                "bridge sidecar exited during startup ({status})"
            )));
        }
        if let Ok(response) = client
            .get(&health_url)
            .header("x-bridge-secret", &secret)
            .send()
        {
            if response.status().is_success() {
                break;
            }
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            return Err(CommandError::MessagingFailed(
                "bridge sidecar did not become healthy in time".to_string(),
            ));
        }
        std::thread::sleep(Duration::from_millis(250));
    }

    runtime.managed_spawn_count.fetch_add(1, Ordering::Relaxed);
    runtime.sidecar_started.store(true, Ordering::Relaxed);
    *guard = Some(BridgeWorker {
        child,
        port,
        secret: secret.clone(),
    });
    drop(guard);

    spawn_event_listener(app.clone(), paths.clone(), port, secret.clone());
    reconnect_saved_bridges(paths, port, &secret, reconnect_ids);
    Ok((port, secret))
}

/// After a (re)spawn, bring previously-connected bridges back up so a manual
/// sidecar kill or app relaunch reconnects without user action.
fn reconnect_saved_bridges(paths: &CodeDwellerPaths, port: u16, secret: &str, reconnect_ids: &[MessagingBridgeId]) {
    let Ok(config) = load_config(paths) else {
        return;
    };
    for bridge in &config.bridges {
        match bridge.bridge {
            MessagingBridgeId::Whatsapp => {
                let auth_dir = whatsapp_auth_path(paths);
                if !whatsapp_auth_expired(bridge)
                    && (bridge.connected || reconnect_ids.contains(&MessagingBridgeId::Whatsapp) || auth_dir.join("creds.json").is_file())
                {
                    let _ = sidecar_post(
                        port,
                        secret,
                        "/bridges/whatsapp/start",
                        &json!({ "authDir": auth_dir.to_string_lossy() }),
                    );
                }
            }
            id if bridge.connected || reconnect_ids.contains(&id) => {
                if let Ok(Some(token)) = secure_keyring::get(id.keyring_target()) {
                    let _ = sidecar_post(
                        port,
                        secret,
                        &format!("/bridges/{}/start", id.as_str()),
                        &json!({ "token": token }),
                    );
                }
            }
            _ => {}
        }
    }
}

/// Called once from app setup: if any bridge was connected last session,
/// bring the sidecar up in the background so WhatsApp auto-reconnects with
/// no QR and token bridges resume polling.
pub fn resume_on_boot(app: &AppHandle) {
    let app = app.clone();
    std::thread::Builder::new()
        .name("messaging-resume".into())
        .spawn(move || {
            let paths = app.state::<CodeDwellerPaths>().inner().clone();
            let Ok(config) = load_config(&paths) else {
                return;
            };
            let any_connected = config.bridges.iter().any(|bridge| bridge.connected)
                || whatsapp_auth_path(&paths).join("creds.json").is_file();
            if !any_connected {
                return;
            }
            let runtime = app.state::<MessagingRuntimeState>();
            let _ = ensure_sidecar(&app, &paths, runtime.inner());
        })
        .ok();
}

/// One long-lived SSE stream: the sidecar pushes bridge.status / whatsapp.qr /
/// message.inbound events; this thread applies policy and persists state.
/// When the stream drops (sidecar death), the thread exits — the next
/// ensure_sidecar respawns both.
fn spawn_event_listener(app: AppHandle, paths: CodeDwellerPaths, port: u16, secret: String) {
    std::thread::Builder::new()
        .name("messaging-events".into())
        .spawn(move || {
            let client = match reqwest::blocking::Client::builder().build() {
                Ok(client) => client,
                Err(_) => return,
            };
            let response = match client
                .get(format!("http://127.0.0.1:{port}/events"))
                .header("x-bridge-secret", &secret)
                .send()
            {
                Ok(response) if response.status().is_success() => response,
                _ => return,
            };
            let reader = BufReader::new(response);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                let Some(payload) = line.strip_prefix("data: ") else {
                    continue;
                };
                let Ok(event) = serde_json::from_str::<Value>(payload) else {
                    continue;
                };
                handle_sidecar_event(&app, &paths, port, &secret, event);
            }
        })
        .ok();
}

fn emit_updated(app: &AppHandle) {
    let _ = app.emit(MESSAGING_UPDATED_EVENT, json!({ "timestamp": now() }));
}

fn handle_sidecar_event(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    port: u16,
    secret: &str,
    event: Value,
) {
    match event.get("type").and_then(Value::as_str) {
        Some("whatsapp.qr") => {
            let Some(qr) = event.get("qr").and_then(Value::as_str) else {
                return;
            };
            if let Ok(mut config) = load_config(paths) {
                if let Ok(bridge) = config_bridge_mut(&mut config, MessagingBridgeId::Whatsapp) {
                    bridge.whatsapp_qr = Some(qr.to_string());
                    bridge.status = "pairing".to_string();
                    let _ = save_config(paths, &mut config);
                }
            }
            emit_updated(app);
        }
        Some("bridge.status") => {
            let Some(bridge_id) = event
                .get("bridge")
                .and_then(Value::as_str)
                .and_then(MessagingBridgeId::from_str)
            else {
                return;
            };
            let status = event
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("disconnected")
                .to_string();
            if let Ok(mut config) = load_config(paths) {
                if let Ok(bridge) = config_bridge_mut(&mut config, bridge_id) {
                    bridge.status = status.clone();
                    match status.as_str() {
                        "connected" => {
                            bridge.connected = true;
                            bridge.whatsapp_qr = None;
                            if let Some(account) = event.get("account").and_then(Value::as_str) {
                                let previous = bridge.registered_account.clone();
                                bridge.registered_account = account.to_string();
                                // Seed the allowlist with the real owner account,
                                // dropping the placeholder default if present.
                                bridge.allowlist.retain(|entry| {
                                    entry != &previous || entry.as_str() == account
                                });
                                if !bridge
                                    .allowlist
                                    .iter()
                                    .any(|entry| entry.as_str() == account)
                                {
                                    bridge.allowlist.insert(0, account.to_string());
                                }
                                if bridge_id == MessagingBridgeId::Whatsapp {
                                    // Own-number chat so proactive sends have a target
                                    // before any inbound arrives.
                                    if let Some(number) = account.strip_prefix("whatsapp:+") {
                                        bridge
                                            .last_chat_id
                                            .get_or_insert(format!("{number}@s.whatsapp.net"));
                                    }
                                    bridge.whatsapp_session_expires_at = None;
                                }
                            }
                        }
                        "logged_out" => {
                            bridge.connected = false;
                            bridge.whatsapp_qr = None;
                            if bridge_id == MessagingBridgeId::Whatsapp {
                                bridge.whatsapp_session_expires_at = Some(now());
                            }
                        }
                        "disconnected" | "error" => {
                            bridge.connected = false;
                            bridge.whatsapp_qr = None;
                        }
                        _ => {}
                    }
                    let _ = save_config(paths, &mut config);
                }
            }
            emit_updated(app);
        }
        Some("message.inbound") => {
            let Some(envelope) = event
                .get("envelope")
                .cloned()
                .and_then(|value| serde_json::from_value::<InboundEnvelope>(value).ok())
            else {
                return;
            };
            let _ = process_inbound(app, paths, Some((port, secret)), envelope);
            emit_updated(app);
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Inbound policy pipeline: allowlist → pairing → transcription → task verbs.
// ---------------------------------------------------------------------------

fn allowlist_matches(allowlist: &[String], bridge: MessagingBridgeId, sender_id: &str) -> bool {
    let prefixed = format!("{}:{}", bridge.as_str(), sender_id);
    let prefixed_plus = format!("{}:+{}", bridge.as_str(), sender_id);
    allowlist.iter().any(|entry| {
        entry == sender_id
            || entry == &prefixed
            || entry == &prefixed_plus
            || entry.trim_start_matches('+') == sender_id
            || entry
                .rsplit(':')
                .next()
                .map(|tail| tail.trim_start_matches('+') == sender_id.trim_start_matches('+'))
                .unwrap_or(false)
    })
}

pub(crate) fn require_admitted_sender(paths: &CodeDwellerPaths, id: MessagingBridgeId, sender: &str) -> CommandResult<()> {
    let config = load_config(paths)?;
    let bridge = config_bridge(&config, id)?;
    if !bridge.connected || !allowlist_matches(&bridge.allowlist, id, sender) {
        return Err(CommandError::MessagingFailed("Sender access was revoked or the bridge disconnected".into()));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn seed_bridge_sender_for_test(paths: &CodeDwellerPaths, sender: &str, allowed: bool) {
    let mut config = default_config();
    let bridge = config_bridge_mut(&mut config, MessagingBridgeId::Telegram).unwrap();
    bridge.connected = true;
    if allowed { bridge.allowlist.push(sender.into()); }
    save_config(paths, &mut config).unwrap();
}

pub(crate) fn send_bridge_text(app: &AppHandle, paths: &CodeDwellerPaths, id: MessagingBridgeId, chat: &str, text: &str, delivery_id: &str) -> CommandResult<()> {
    let config = load_config(paths)?;
    if !config_bridge(&config, id)?.connected { return Err(CommandError::MessagingFailed("Bridge disconnected; reply retained for retry".into())); }
    let runtime = app.state::<MessagingRuntimeState>();
    let (port, secret) = ensure_sidecar(app, paths, runtime.inner())?;
    sidecar_post(port, &secret, &format!("/bridges/{}/send", id.as_str()),
        &json!({ "chatId": chat, "text": text, "deliveryId": delivery_id }))?;
    Ok(())
}

fn pairing_code() -> String {
    uuid::Uuid::new_v4()
        .as_bytes()
        .iter()
        .take(8)
        .map(|byte| PAIRING_ALPHABET[(*byte as usize) % PAIRING_ALPHABET.len()] as char)
        .collect()
}

fn prune_expired_pairings(bridge: &mut MessagingBridgeConfig) {
    let now = Local::now();
    bridge.pending_pairings.retain(|pending| {
        chrono::DateTime::parse_from_rfc3339(&pending.expires_at)
            .map(|expires| expires > now)
            .unwrap_or(false)
    });
}

fn deliver_reply(
    sidecar: Option<(u16, &str)>,
    bridge: MessagingBridgeId,
    chat_id: &str,
    text: &str,
) {
    if let Some((port, secret)) = sidecar {
        let _ = sidecar_post(
            port,
            secret,
            &format!("/bridges/{}/send", bridge.as_str()),
            &json!({ "chatId": chat_id, "text": text }),
        );
    }
}

fn process_inbound(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    sidecar: Option<(u16, &str)>,
    envelope: InboundEnvelope,
) -> CommandResult<MessagingMessageResult> {
    let Some(bridge_id) = MessagingBridgeId::from_str(&envelope.bridge) else {
        return Err(CommandError::MessagingFailed(format!(
            "unknown bridge in envelope: {}",
            envelope.bridge
        )));
    };
    let mut config = load_config(paths)?;
    let bridge = config_bridge_mut(&mut config, bridge_id)?;
    if !bridge.connected {
        return Ok(rejected_message(
            bridge_id,
            envelope.sender_id,
            "bridge is disconnected",
        ));
    }

    // Deny-by-default: unknown senders never reach processing. With the
    // pairing policy they get a one-hour code the owner can approve in MCC.
    if !allowlist_matches(&bridge.allowlist, bridge_id, &envelope.sender_id) {
        if bridge.dm_policy == "pairing" {
            prune_expired_pairings(bridge);
            let already_pending = bridge
                .pending_pairings
                .iter()
                .any(|pending| pending.sender_id == envelope.sender_id);
            if !already_pending && bridge.pending_pairings.len() < MAX_PENDING_PAIRINGS {
                let code = pairing_code();
                let requested = Local::now();
                bridge.pending_pairings.push(PendingPairing {
                    code: code.clone(),
                    sender_id: envelope.sender_id.clone(),
                    sender_display: envelope.sender_display.clone(),
                    chat_id: envelope.chat_id.clone(),
                    requested_at: requested.to_rfc3339(),
                    expires_at: (requested + chrono::Duration::seconds(PAIRING_TTL_SECS))
                        .to_rfc3339(),
                });
                save_config(paths, &mut config)?;
                deliver_reply(
                    sidecar,
                    bridge_id,
                    &envelope.chat_id,
                    &format!(
                        "Code Dweller pairing code: {code}. Ask the owner to approve it in the app (valid 1 hour). Your messages are not processed until then."
                    ),
                );
                emit_updated(app);
            }
            return Ok(rejected_message(
                bridge_id,
                envelope.sender_id,
                "sender is pending pairing approval",
            ));
        }
        return Ok(rejected_message(
            bridge_id,
            envelope.sender_id,
            "sender is outside the bridge allowlist",
        ));
    }

    if envelope
        .attachment_kind
        .as_deref()
        .is_some_and(|kind| kind != "voice-note")
    {
        return Ok(rejected_message(
            bridge_id,
            envelope.sender_id,
            "file uploads to the knowledge graph are disabled for messaging bridges",
        ));
    }

    // Voice note → Parakeet transcript (sherpa-onnx, CPU route).
    let mut transcript: Option<String> = None;
    if let Some(voice_path) = envelope.voice_note_path.as_deref() {
        match transcribe_voice_note(app, paths, voice_path) {
            Ok(text) => {
                bridge.last_voice_transcript = Some(text.clone());
                bridge.last_voice_note_path = Some(voice_path.to_string());
                transcript = Some(text);
            }
            Err(error) => {
                save_config(paths, &mut config)?;
                deliver_reply(
                    sidecar,
                    bridge_id,
                    &envelope.chat_id,
                    &format!("Could not transcribe that voice note: {error}"),
                );
                return Ok(rejected_message(bridge_id, envelope.sender_id, &error));
            }
        }
    }

    let body = transcript
        .clone()
        .or(envelope.text.clone())
        .unwrap_or_default()
        .trim()
        .to_string();
    if body.is_empty() {
        return Ok(rejected_message(
            bridge_id,
            envelope.sender_id,
            "message had no text content",
        ));
    }
    let slash_command = body.starts_with('/');

    bridge.last_inbound_message = Some(body.clone());
    bridge.last_chat_id = Some(envelope.chat_id.clone());
    save_config(paths, &mut config)?;

    // Only real authenticated sidecar admission creates remote authority.
    // The manual receive IPC is a diagnostics surface, not a way to forge it.
    if sidecar.is_none() {
        return Ok(rejected_message(bridge_id, envelope.sender_id, "Manual ingress cannot start or authorize remote work"));
    }
    let principal = crate::messaging_control::BridgePrincipal {
        bridge: bridge_id, sender_id: envelope.sender_id.clone(), chat_id: envelope.chat_id.clone(),
    };
    let admitted = match crate::messaging_control::admit(paths, principal, envelope.provider_message_id.as_deref()) {
        Ok(admitted) => admitted,
        Err(error) => {
            let detail = format!("{error:?}");
            deliver_reply(sidecar, bridge_id, &envelope.chat_id, &detail);
            return Ok(rejected_message(bridge_id, envelope.sender_id, &detail));
        }
    };
    let Some((receipt, route)) = admitted else {
        return Ok(rejected_message(bridge_id, envelope.sender_id, "Duplicate platform message"));
    };
    let command_result = crate::messaging_control::handle_command(app, paths, &receipt, &body);
    if let Some(reply) = match command_result {
        Ok(reply) => reply,
        Err(error) => Some(format!("Could not process that command: {error:?}")),
    } {
        let command = body.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
        let mut reply_origin = route.clone();
        if command == "/status" {
            if let Some(target) = body.split_whitespace().nth(1) { reply_origin.session_id = target.into(); }
        }
        if crate::messaging_delivery::enqueue(paths, reply_origin, format!("command:{receipt}"), reply.clone(), None,
            Some(body.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase())).is_err() {
            let _ = crate::messaging_control::messaging_report_ingress_error(app.clone(), app.state(), receipt.clone());
        }
        return Ok(MessagingMessageResult { bridge: bridge_id, account: envelope.sender_id,
            accepted: true, response_text: Some(reply), transcript, rejected_reason: None });
    }
    if let Err(error) = crate::messaging_control::verified_route(paths, &receipt) {
        let detail = format!("{error:?}");
        deliver_reply(sidecar, bridge_id, &envelope.chat_id, &detail);
        return Ok(rejected_message(bridge_id, envelope.sender_id, &detail));
    }
    if crate::sessions::read_agent_run(paths, &route.session_id)?.is_some() {
        let reply = if slash_command {
            "Worker controls: /status, /requests, /interrupt, /steer <human follow-up>. Select its parent session for main-chat slash commands.".to_string()
        } else {
            crate::messaging_control::worker_input(app, paths, &receipt, &body, false)?
        };
        crate::messaging_delivery::enqueue(paths, route, format!("worker-ack:{receipt}"), reply.clone(), None, None)?;
        return Ok(MessagingMessageResult { bridge: bridge_id, account: envelope.sender_id,
            accepted: true, response_text: Some(reply), transcript, rejected_reason: None });
    }

    // Task-board verbs answer directly; everything else routes into the live
    // caveman chat session via the renderer (the chat pipeline — system
    // prompt, tools, agentic gating — is renderer-orchestrated).
    let lower = body.to_lowercase();
    let direct_reply = if let Some(description) = lower
        .strip_prefix("assign ")
        .map(|_| body["assign ".len()..].trim().to_string())
        .filter(|description| !description.is_empty())
    {
        let run_id = create_bridge_run(app, paths, bridge_id, &description, Some(&route.session_id))?;
        crate::messaging_control::register_delegation(paths, &receipt, &run_id)?;
        let mut config = load_config(paths)?;
        config.last_run_id = Some(run_id.clone());
        save_config(paths, &mut config)?;
        format!("Delegated {run_id}: {description}")
    } else if let Some(run_id) = lower
        .strip_prefix("status ")
        .map(|_| body["status ".len()..].trim().to_string())
        .filter(|run_id| !run_id.is_empty())
    {
        if !crate::messaging_control::can_access_session(paths, &route, &run_id)? {
            deliver_reply(sidecar, bridge_id, &envelope.chat_id, "Run access is not granted. Use /status for the selected session.");
            return Ok(rejected_message(bridge_id, envelope.sender_id, "Run access is not granted"));
        }
        match crate::sessions::read_agent_run(paths, &run_id)? {
            Some(run) => format!(
                "{}: {:?} — {}",
                run.display_name, run.status, run.objective
            ),
            None => format!("Run not found: {run_id}"),
        }
    } else {
        if let Err(error) = app.emit(
            MESSAGING_AGENT_INBOUND_EVENT,
            json!({
                "bridge": bridge_id.as_str(),
                "senderId": envelope.sender_id,
                "senderDisplay": envelope.sender_display,
                "chatId": envelope.chat_id,
                "text": body,
                "isVoiceTranscript": transcript.is_some(),
                "timestamp": now(),
                "ingressReceipt": receipt,
                "sessionId": route.session_id,
            }),
        ) {
            eprintln!("[messaging] inbound dispatch failed: {error}");
            let detail = "Code Dweller couldn't start this chat turn. Try again.";
            deliver_reply(sidecar, bridge_id, &envelope.chat_id, detail);
            return Ok(rejected_message(bridge_id, envelope.sender_id, detail));
        }
        return Ok(MessagingMessageResult {
            bridge: bridge_id,
            account: envelope.sender_id,
            accepted: true,
            response_text: None, // final response arrives via the agent turn
            transcript,
            rejected_reason: None,
        });
    };

    crate::messaging_delivery::enqueue(paths, route.clone(), format!("task:{receipt}"), direct_reply.clone(), None, None)?;
    if let Ok(mut config) = load_config(paths) {
        if let Ok(bridge) = config_bridge_mut(&mut config, bridge_id) {
            bridge.last_outbound_message = Some(direct_reply.clone());
            let _ = save_config(paths, &mut config);
        }
    }

    Ok(MessagingMessageResult {
        bridge: bridge_id,
        account: envelope.sender_id,
        accepted: true,
        response_text: Some(direct_reply),
        transcript,
        rejected_reason: None,
    })
}

// ---------------------------------------------------------------------------
// Voice notes: OGG/Opus ⇄ ffmpeg ⇄ Parakeet STT / Kokoro TTS.
// ---------------------------------------------------------------------------

fn transcribe_voice_note(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    ogg_path: &str,
) -> Result<String, String> {
    if !crate::tts::ffmpeg_available() {
        return Err("ffmpeg is not installed (needed to decode voice notes)".to_string());
    }
    let output = hidden_command("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-i",
            ogg_path,
            "-f",
            "f32le",
            "-ac",
            "1",
            "-ar",
            "16000",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|error| format!("run ffmpeg: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "ffmpeg decode failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let samples: Vec<f32> = output
        .stdout
        .chunks_exact(4)
        .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect();
    if samples.is_empty() {
        return Err("voice note decoded to zero samples".to_string());
    }
    let voice = app.state::<VoiceRuntime>();
    crate::tts::parakeet_transcribe(voice.inner(), paths, 16_000, &samples)
}

fn write_wav_pcm16(path: &PathBuf, sample_rate: u32, samples: &[f32]) -> Result<(), String> {
    let mut data = Vec::with_capacity(44 + samples.len() * 2);
    let byte_rate = sample_rate * 2;
    let data_len = (samples.len() * 2) as u32;
    data.extend_from_slice(b"RIFF");
    data.extend_from_slice(&(36 + data_len).to_le_bytes());
    data.extend_from_slice(b"WAVEfmt ");
    data.extend_from_slice(&16u32.to_le_bytes());
    data.extend_from_slice(&1u16.to_le_bytes()); // PCM
    data.extend_from_slice(&1u16.to_le_bytes()); // mono
    data.extend_from_slice(&sample_rate.to_le_bytes());
    data.extend_from_slice(&byte_rate.to_le_bytes());
    data.extend_from_slice(&2u16.to_le_bytes()); // block align
    data.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    data.extend_from_slice(b"data");
    data.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        let clamped = (sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
        data.extend_from_slice(&clamped.to_le_bytes());
    }
    let mut file = fs::File::create(path).map_err(|error| format!("create wav: {error}"))?;
    file.write_all(&data)
        .map_err(|error| format!("write wav: {error}"))
}

/// Kokoro → WAV → ffmpeg → OGG/Opus mono 48 kHz push-to-talk voice note.
fn render_voice_note(paths: &CodeDwellerPaths, text: &str) -> Result<PathBuf, String> {
    if !crate::tts::ffmpeg_available() {
        return Err("ffmpeg is not installed (needed to encode Opus voice notes)".to_string());
    }
    let settings = crate::tts::load_settings(paths).map_err(|error| format!("{error:?}"))?;
    // Deterministic floor: even when the renderer already rewrote the reply for
    // speech, strip any residual markdown so Kokoro never voices raw symbols.
    let spoken = crate::voice_runtime::sanitize_for_speech(text);
    if spoken.trim().is_empty() {
        return Err("nothing to speak after formatting was removed".to_string());
    }
    let (sample_rate, samples) = crate::voice_runtime::kokoro_synthesize(
        paths,
        &spoken,
        &settings.selected_voice,
        settings.speed,
    )?;
    let out_dir = paths.data_root.join("messaging").join("outbound");
    fs::create_dir_all(&out_dir).map_err(|error| format!("create outbound dir: {error}"))?;
    let stamp = Local::now().format("%Y%m%d%H%M%S%3f");
    let wav_path = out_dir.join(format!("voice-{stamp}.wav"));
    let ogg_path = out_dir.join(format!("voice-{stamp}.ogg"));
    write_wav_pcm16(&wav_path, sample_rate, &samples)?;
    let output = hidden_command("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-i",
            &wav_path.to_string_lossy(),
            "-c:a",
            "libopus",
            "-ac",
            "1",
            "-ar",
            "48000",
            &ogg_path.to_string_lossy(),
        ])
        .output()
        .map_err(|error| format!("run ffmpeg: {error}"))?;
    let _ = fs::remove_file(&wav_path);
    if !output.status.success() {
        return Err(format!(
            "ffmpeg opus encode failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(ogg_path)
}

// ---------------------------------------------------------------------------
// Commands: state / connect / disconnect / allowlist / send / tasks.
// ---------------------------------------------------------------------------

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
        operators: crate::messaging_control::operator_grants(paths)?,
        session_bindings: crate::messaging_control::session_bindings(paths)?,
        chunk: "T-30",
        data_root: paths.data_root.to_string_lossy().to_string(),
        config_path: config_path(paths).to_string_lossy().to_string(),
        whatsapp_auth_path: whatsapp_auth_path(paths).to_string_lossy().to_string(),
        sidecar: sidecar_snapshot(runtime),
        bridges,
        proactive_notifications: config.proactive_notifications,
        task_count: crate::sessions::live_agent_run_count(paths)?,
        conversational_voice_replies: config.conversational_voice_replies,
        timestamp: now(),
    })
}

fn whatsapp_auth_expired(bridge: &MessagingBridgeConfig) -> bool {
    !bridge.connected && (bridge.status == "logged_out" || bridge.whatsapp_session_expires_at.is_some())
}

fn start_whatsapp_pairing(
    paths: &CodeDwellerPaths,
    mut post: impl FnMut(&str, &Value) -> CommandResult<Value>,
) -> CommandResult<MessagingConfig> {
    let auth_dir = whatsapp_auth_path(paths);
    let id = MessagingBridgeId::Whatsapp;
    let mut config = load_config(paths)?;
    let expired = whatsapp_auth_expired(config_bridge(&config, id)?);
    if expired {
        post("/bridges/whatsapp/stop", &json!({}))?;
        match fs::remove_dir_all(&auth_dir) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(CommandError::MessagingFailed(format!("Clear expired WhatsApp login: {error}"))),
        }
        config = load_config(paths)?;
    }
    fs::create_dir_all(&auth_dir).map_err(|error| {
        CommandError::MessagingFailed(format!("Create WhatsApp auth directory: {error}"))
    })?;
    let bridge = config_bridge_mut(&mut config, id)?;
    if expired {
        bridge.whatsapp_qr = None;
        bridge.whatsapp_session_expires_at = None;
    }
    if !bridge.connected {
        bridge.status = "pairing".to_string();
    }
    bridge.unofficial_disclaimer_shown = true;
    bridge.dedicated_number_recommended = true;
    // Save before starting so an early QR or logout event remains authoritative.
    save_config(paths, &mut config)?;
    let started = post("/bridges/whatsapp/start", &json!({ "authDir": auth_dir.to_string_lossy() }));
    let mut config = load_config(paths)?;
    if let Err(error) = started {
        let bridge = config_bridge_mut(&mut config, id)?;
        if bridge.status == "pairing" && bridge.whatsapp_qr.is_none() {
            bridge.status = "disconnected".to_string();
            save_config(paths, &mut config)?;
        }
        return Err(error);
    }
    Ok(config)
}

fn connect_bridge_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    runtime: &MessagingRuntimeState,
    request: MessagingConnectRequest,
) -> CommandResult<MessagingBridgeCard> {
    let (port, secret) = ensure_sidecar(app, paths, runtime)?;

    if request.bridge == MessagingBridgeId::Whatsapp {
        let config = start_whatsapp_pairing(paths, |endpoint, body| sidecar_post(port, &secret, endpoint, body))?;
        let bridge = config_bridge(&config, request.bridge)?;
        return bridge_card(paths, runtime, bridge);
    }

    // Telegram / Discord: validate the token against the platform before
    // anything is persisted — a bad token stores nothing.
    let token = request
        .token
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            CommandError::MessagingFailed(format!("{} token is required", request.bridge.label()))
        })?;
    let response = sidecar_post(
        port,
        &secret,
        &format!("/bridges/{}/start", request.bridge.as_str()),
        &json!({ "token": token }),
    )?;
    let account = response
        .get("account")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    secure_keyring::set(request.bridge.keyring_target(), &token).map_err(|error| {
        CommandError::MessagingFailed(format!("store {} token: {error}", request.bridge.label()))
    })?;
    let mut config = load_config(paths)?;
    let bridge = config_bridge_mut(&mut config, request.bridge)?;
    bridge.connected = true;
    bridge.status = "connected".to_string();
    set_registered_account_on_connect(bridge, &account);
    bridge.allowlist_expansion_warning = allowlist_warning();
    bridge.last_inbound_message = None;
    bridge.last_outbound_message = None;
    save_config(paths, &mut config)?;
    let bridge = config_bridge(&config, request.bridge)?;
    bridge_card(paths, runtime, bridge)
}

fn disconnect_bridge_inner(
    paths: &CodeDwellerPaths,
    runtime: &MessagingRuntimeState,
    bridge_id: MessagingBridgeId,
) -> CommandResult<MessagingBridgeCard> {
    // Unlink/stop on the sidecar if it is running; disconnect works offline too.
    if let Ok(guard) = runtime.worker.lock() {
        if let Some(worker) = guard.as_ref() {
            let _ = sidecar_post(
                worker.port,
                &worker.secret,
                &format!("/bridges/{}/logout", bridge_id.as_str()),
                &json!({}),
            );
        }
    }
    if bridge_id == MessagingBridgeId::Whatsapp {
        // The auth directory is the credential — remove it entirely.
        let _ = fs::remove_dir_all(whatsapp_auth_path(paths));
    }
    secure_keyring::delete(bridge_id.keyring_target()).ok();

    let mut config = load_config(paths)?;
    let bridge = config_bridge_mut(&mut config, bridge_id)?;
    bridge.connected = false;
    bridge.status = "disconnected".to_string();
    bridge.whatsapp_qr = None;
    bridge.pending_pairings.clear();
    bridge.last_chat_id = None;
    save_config(paths, &mut config)?;
    let bridge = config_bridge(&config, bridge_id)?;
    bridge_card(paths, runtime, bridge)
}

fn set_registered_account_on_connect(bridge: &mut MessagingBridgeConfig, account: &str) {
    if !account.is_empty() {
        if bridge.registered_account != account {
            bridge.allowlist = vec![account.to_string()];
        } else if !bridge.allowlist.iter().any(|entry| entry == account) {
            bridge.allowlist.push(account.to_string());
        }
        bridge.registered_account = account.to_string();
    }
    bridge.allowlist_expanded = bridge.allowlist.len() > 1;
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
    if let Some(names) = request.names {
        bridge.allowlist_names = names;
    }
    bridge.allowlist_expanded = bridge.allowlist.len() > 1;
    bridge.allowlist_expansion_warning = allowlist_warning();
    save_config(paths, &mut config)?;
    let bridge = config_bridge(&config, request.bridge)?;
    bridge_card(paths, runtime, bridge)
}

fn send_message_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    runtime: &MessagingRuntimeState,
    request: MessagingSendMessageRequest,
) -> CommandResult<MessagingSendResult> {
    let (port, secret) = ensure_sidecar(app, paths, runtime)?;
    let mut config = load_config(paths)?;
    let bridge = config_bridge_mut(&mut config, request.bridge)?;
    if !bridge.connected {
        return Err(CommandError::MessagingFailed(format!(
            "{} bridge is disconnected",
            request.bridge.label()
        )));
    }
    let chat_id = bridge.last_chat_id.clone().ok_or_else(|| {
        CommandError::MessagingFailed(format!(
            "no chat established on {} yet — message the bridge once first",
            request.bridge.label()
        ))
    })?;

    let voice_note = request.voice_note.unwrap_or(false);
    let mut voice_note_format = None;
    let body = if voice_note {
        let ogg_path =
            render_voice_note(paths, &request.text).map_err(CommandError::MessagingFailed)?;
        voice_note_format = Some(MessagingVoiceNoteFormat {
            ptt: true,
            codec: "opus".to_string(),
            sample_rate_hz: 48_000,
            channels: 1,
            ffmpeg_available: true,
        });
        json!({ "chatId": chat_id, "voiceNotePath": ogg_path.to_string_lossy() })
    } else {
        json!({ "chatId": chat_id, "text": request.text })
    };
    sidecar_post(
        port,
        &secret,
        &format!("/bridges/{}/send", request.bridge.as_str()),
        &body,
    )?;

    bridge.last_outbound_message = Some(request.text.clone());
    save_config(paths, &mut config)?;
    Ok(MessagingSendResult {
        bridge: request.bridge,
        sent: true,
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
    let run_id = create_bridge_run(app, paths, request.bridge, &request.description, None)?;
    let mut config = load_config(paths)?;
    config.last_run_id = Some(run_id.clone());
    save_config(paths, &mut config)?;
    Ok(MessagingTaskResult {
        bridge: request.bridge,
        account: request.account,
        run_id,
        status: RunStatus::Working,
        description: request.description,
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
    let run = crate::sessions::read_agent_run(paths, &request.run_id)?.ok_or_else(|| {
        CommandError::MessagingFailed(format!("run not found: {}", request.run_id))
    })?;
    Ok(MessagingTaskResult {
        bridge: request.bridge,
        account: request.account,
        run_id: request.run_id,
        status: run.status,
        description: run.objective,
        permission_gate_prompted: false,
        autonomous_gate_prompted: false,
        accepted: true,
    })
}

async fn review_task_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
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
                request.account, request.decision, request.run_id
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
            session_id: None,
        },
    )?;
    let autonomous = autonomous_state.evaluate_action(
        app,
        paths,
        AutonomousEvaluationInput {
            action_type: crate::permission_registry::WRITE.to_string(),
            description: format!("Phone review for task {}", request.run_id),
            target: Some(request.run_id.clone()),
            mode: Some(AutonomousMode::Manual),
            // Mode is pinned to Manual here, so this only names the owner.
            session_id: None,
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

    {
        let run = crate::sessions::read_agent_run(paths, &request.run_id)?.ok_or_else(|| {
            CommandError::MessagingFailed(format!("run not found: {}", request.run_id))
        })?;
        if run.status != RunStatus::ReadyForReview {
            return Err(CommandError::MessagingFailed(format!(
                "run is not ready for review: {}",
                request.run_id
            )));
        }
    }
    // Same paths the run pane uses, so a phone verdict and an in-app verdict
    // produce identical behaviour: accept ends the run, reject sends it back
    // into its own conversation as the next correction round.
    let next = match request.decision {
        MessagingReviewDecision::Verify => {
            let next = crate::sessions::set_run_status(paths, &request.run_id, RunStatus::Completed)?;
            crate::agent_runs::emit_agent_runs_changed(app, &next.parent_session_id);
            next
        }
        MessagingReviewDecision::Reject => {
            let reason = request
                .reason
                .unwrap_or_else(|| "Rejected from phone bridge.".to_string());
            crate::agent_runs::message_run(
                app,
                &request.run_id,
                &reason,
                true,
                crate::session_inbox::InputKind::Human,
                None,
                None,
                None,
                None,
            ).await?;
            crate::sessions::read_agent_run(paths, &request.run_id)?.ok_or_else(|| {
                CommandError::MessagingFailed(format!("run not found: {}", request.run_id))
            })?
        }
    };
    Ok(MessagingTaskResult {
        bridge: request.bridge,
        account: request.account,
        run_id: request.run_id,
        status: next.status,
        description: next.objective,
        permission_gate_prompted: permission_prompted,
        autonomous_gate_prompted: autonomous.prompt_required,
        accepted: true,
    })
}

fn send_proactive_notification_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    runtime: &MessagingRuntimeState,
    request: MessagingNotificationRequest,
) -> CommandResult<MessagingNotificationResult> {
    let mut config = load_config(paths)?;
    let connected: Vec<(MessagingBridgeId, String, Option<String>)> = config
        .bridges
        .iter()
        .filter(|bridge| bridge.connected)
        .map(|bridge| {
            (
                bridge.bridge,
                bridge.registered_account.clone(),
                bridge.last_chat_id.clone(),
            )
        })
        .collect();
    if connected.is_empty() {
        return Ok(MessagingNotificationResult {
            sent_count: 0,
            notifications: config.proactive_notifications,
        });
    }

    let (port, secret) = ensure_sidecar(app, paths, runtime)?;
    let now = now();
    let mut sent_count = 0;
    for (bridge_id, account, chat_id) in connected {
        let Some(chat_id) = chat_id else { continue };
        if sidecar_post(
            port,
            &secret,
            &format!("/bridges/{}/send", bridge_id.as_str()),
            &json!({ "chatId": chat_id, "text": request.text }),
        )
        .is_ok()
        {
            sent_count += 1;
            config.proactive_notifications.push(MessagingNotification {
                bridge: bridge_id,
                account,
                text: request.text.clone(),
                sent_at: now.clone(),
            });
        }
    }
    save_config(paths, &mut config)?;
    Ok(MessagingNotificationResult {
        sent_count,
        notifications: config.proactive_notifications,
    })
}

/// A bridge message delegates a run rather than queueing a board task.
///
/// Each bridge owns one session so inbound work from a phone accumulates
/// somewhere readable instead of scattering across per-message sessions.
fn create_bridge_run(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    bridge: MessagingBridgeId,
    description: &str,
    owner_session: Option<&str>,
) -> CommandResult<String> {
    let session_id = owner_session.map(str::to_string).unwrap_or_else(|| bridge_home_session_id(bridge));
    crate::sessions::ensure_session(paths, &session_id, &format!("{} bridge", bridge.as_str()))?;
    let (soul_id, profile, requirements) = bridge_run_authority_policy();
    // A bridge delegation has no model-authored isolation field: it follows
    // the session's captured placement policy (omission, plan §4.5).
    let run_id = crate::agent_runs::spawn_run(
        app,
        &session_id,
        soul_id,
        description.trim(),
        profile,
        &requirements,
        None,
    )?;
    crate::execution_stream::emit_execution_event(
        app,
        paths,
        &crate::execution_stream::ExecutionEvent {
            event_type: ExecutionEventType::RunDelegated,
            payload: json!({ "runId": run_id, "source": bridge.as_str(), "sessionId": session_id }),
        },
    )?;
    Ok(run_id)
}

/// `assign` is a host-owned compatibility surface: unlike `delegate_agent`, it
/// has no model-authored profile/requirements fields to preflight. Keep its
/// authority explicit and stable instead of treating omission as `full`.
fn bridge_run_authority_policy() -> (&'static str, &'static str, Vec<String>) {
    (
        "GENERALIST",
        "execute",
        [
            "project_read",
            "project_search",
            "source_write",
            "command_execute",
            "validation_execute",
        ]
        .into_iter()
        .map(str::to_string)
        .collect(),
    )
}

fn bridge_card(
    paths: &CodeDwellerPaths,
    _runtime: &MessagingRuntimeState,
    bridge: &MessagingBridgeConfig,
) -> CommandResult<MessagingBridgeCard> {
    // WhatsApp's credential is the Baileys auth directory; token bridges need
    // their keyring entry to still exist.
    let credential_present = match bridge.bridge {
        MessagingBridgeId::Whatsapp => true,
        _ => secure_keyring::get(bridge.bridge.keyring_target())
            .ok()
            .flatten()
            .is_some(),
    };
    let connected = bridge.connected && credential_present;
    let mut pending = bridge.pending_pairings.clone();
    let now = Local::now();
    pending.retain(|item| {
        chrono::DateTime::parse_from_rfc3339(&item.expires_at)
            .map(|expires| expires > now)
            .unwrap_or(false)
    });
    Ok(MessagingBridgeCard {
        id: bridge.bridge,
        label: bridge.bridge.label().to_string(),
        connected,
        status: if connected || bridge.status == "pairing" || bridge.status == "logged_out" {
            bridge.status.clone()
        } else {
            "disconnected".to_string()
        },
        account: bridge.registered_account.clone(),
        allowlist: bridge.allowlist.clone(),
        allowlist_names: bridge.allowlist_names.clone(),
        allowlist_default_only: bridge.allowlist == vec![bridge.registered_account.clone()],
        allowlist_expansion_allowed: true,
        allowlist_expansion_warning: allowlist_warning_named(paths),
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
        session_expiry_flow_ready: true,
        managed_sidecar: true,
        sidecar_bound_to_localhost: true,
        sidecar_lifecycle: "backend-managed-node-sidecar".to_string(),
        last_inbound_message: bridge.last_inbound_message.clone(),
        last_outbound_message: bridge.last_outbound_message.clone(),
        last_voice_transcript: bridge.last_voice_transcript.clone(),
        last_voice_note_path: bridge.last_voice_note_path.clone(),
        secondary_state_signal: format!(
            "{} · {} allowed · {} pending",
            bridge.status,
            bridge.allowlist.len(),
            pending.len()
        ),
        dm_policy: bridge.dm_policy.clone(),
        pending_pairings: pending,
    })
}

fn sidecar_snapshot(runtime: &MessagingRuntimeState) -> MessagingSidecarSnapshot {
    let port = runtime.current_port();
    MessagingSidecarSnapshot {
        managed: true,
        runtime: "node".to_string(),
        local_channel: format!("127.0.0.1:{}", port.unwrap_or(0)),
        bound_to_localhost: true,
        lifecycle_tied_to_app: true,
        rust_orchestrator: true,
        started: runtime.started() && port.is_some(),
        managed_spawn_count: runtime.spawn_count(),
    }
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
    if !allowlist_matches(&bridge.allowlist, bridge_id, account) {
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
        last_run_id: None,
        updated_at: now(),
        conversational_voice_replies: default_conversational_voice(),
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
        // Remove identities seeded by the old demo setup without discarding
        // user-configured senders or identities reported by a live connection.
        if !bridge.connected {
            let legacy_account = match bridge.bridge {
                MessagingBridgeId::Whatsapp => "whatsapp:+15550100",
                MessagingBridgeId::Telegram => "telegram:@codedweller-user",
                MessagingBridgeId::Discord => "discord:LisaDM#0001",
            };
            bridge.allowlist.retain(|account| account != legacy_account);
            if bridge.registered_account == legacy_account
                || bridge.registered_account.ends_with(":unregistered")
            {
                bridge.registered_account.clear();
            }
        } else if bridge.allowlist.is_empty() && !bridge.registered_account.trim().is_empty() {
            bridge.allowlist = vec![bridge.registered_account.clone()];
        }
        bridge.allowlist.sort();
        bridge.allowlist.dedup();
        bridge.allowlist_names.retain(|account, name| {
            bridge.allowlist.contains(account) && !name.trim().is_empty()
        });
        for name in bridge.allowlist_names.values_mut() {
            *name = name.trim().to_string();
        }
        bridge.allowlist_expanded = bridge.allowlist.len() > 1;
        if bridge.allowlist_expansion_warning.trim().is_empty() {
            bridge.allowlist_expansion_warning = allowlist_warning();
        }
        if bridge.dm_policy != "allowlist" && bridge.dm_policy != "pairing" {
            bridge.dm_policy = default_dm_policy();
        }
    }
}

fn default_bridge(bridge: MessagingBridgeId) -> MessagingBridgeConfig {
    MessagingBridgeConfig {
        bridge,
        connected: false,
        status: "disconnected".to_string(),
        registered_account: String::new(),
        allowlist: Vec::new(),
        allowlist_names: BTreeMap::new(),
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
        dm_policy: default_dm_policy(),
        pending_pairings: Vec::new(),
        last_chat_id: None,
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

/// Stored default used where no `paths` is in scope (fresh config structs);
/// the state snapshot always re-renders the live-name variant over it.
fn allowlist_warning() -> String {
    "By default the agent will only respond to your account. Expanding access is possible but not recommended.".to_string()
}

/// The warning with the user-chosen agent display name, rendered at read time
/// so a rename never leaves a stale name in persisted config.
fn allowlist_warning_named(paths: &CodeDwellerPaths) -> String {
    let name = crate::bootstrap::read_preference_string(paths, "agentName", "the agent");
    format!("By default {name} will only respond to your account. Expanding access is possible but not recommended.")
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

#[cfg(test)]
mod tests {
    use super::bridge_run_authority_policy;
    use std::collections::BTreeMap;
    use crate::soul_capability_matrix::{
        all_permitted_tools, attenuate_tools_for_profile, derive_semantic_authority,
        DelegationProfile, SemanticAuthority,
    };

    #[test]
    fn whatsapp_repair_starts_with_fresh_auth_and_keeps_the_new_qr() {
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::paths::CodeDwellerPaths::from_roots(
            temp.path().join("data"), "fixture".into(), temp.path().join("source"),
        );
        let auth_dir = super::whatsapp_auth_path(&paths);
        std::fs::create_dir_all(&auth_dir).unwrap();
        let creds = auth_dir.join("creds.json");
        std::fs::write(&creds, r#"{"me":{"id":"expired"}}"#).unwrap();
        let mut config = super::load_config(&paths).unwrap();
        let bridge = super::config_bridge_mut(&mut config, super::MessagingBridgeId::Whatsapp).unwrap();
        bridge.status = "logged_out".into();
        bridge.whatsapp_session_expires_at = Some(super::now());
        bridge.allowlist = vec!["123456789".into()];
        super::save_config(&paths, &mut config).unwrap();

        let mut requests = Vec::new();
        super::start_whatsapp_pairing(&paths, |endpoint, _| {
            requests.push(endpoint.to_string());
            if endpoint.ends_with("/stop") {
                assert!(creds.is_file());
            } else {
                assert!(auth_dir.is_dir());
                assert!(!creds.exists());
                let mut config = super::load_config(&paths).unwrap();
                let bridge = super::config_bridge_mut(&mut config, super::MessagingBridgeId::Whatsapp).unwrap();
                assert_eq!(bridge.status, "pairing");
                assert!(bridge.whatsapp_session_expires_at.is_none());
                bridge.whatsapp_qr = Some("new-qr".into());
                super::save_config(&paths, &mut config).unwrap();
            }
            Ok(serde_json::json!({"ok": true}))
        }).unwrap();

        assert_eq!(requests, ["/bridges/whatsapp/stop", "/bridges/whatsapp/start"]);
        let config = super::load_config(&paths).unwrap();
        let bridge = super::config_bridge(&config, super::MessagingBridgeId::Whatsapp).unwrap();
        assert_eq!(bridge.whatsapp_qr.as_deref(), Some("new-qr"));
        assert_eq!(bridge.allowlist, ["123456789"]);
    }

    #[test]
    fn bridge_code_update_includes_helpers_and_preserves_dependencies() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source"); let target = temp.path().join("target");
        std::fs::create_dir_all(source.join("adapters")).unwrap();
        std::fs::create_dir_all(target.join("node_modules")).unwrap();
        std::fs::write(source.join("package.json"), r#"{"version":"0.2.0"}"#).unwrap();
        std::fs::write(source.join("server.mjs"), "import './message-parts.mjs'").unwrap();
        std::fs::write(source.join("message-parts.mjs"), "export const helper = true").unwrap();
        std::fs::write(source.join("adapters/fixture.mjs"), "adapter").unwrap();
        std::fs::write(target.join("node_modules/keep"), "installed").unwrap();
        super::copy_bridge_source(&source, &target).unwrap();
        assert!(target.join("message-parts.mjs").is_file());
        assert_eq!(std::fs::read_to_string(target.join("node_modules/keep")).unwrap(), "installed");
        assert_eq!(super::read_bridge_version(&target).as_deref(), Some("0.2.0"));
    }

    #[test]
    fn normalization_removes_disconnected_legacy_demo_accounts_only() {
        let mut config = super::default_config();
        for (bridge, demo) in config.bridges.iter_mut().zip([
            "whatsapp:+15550100", "telegram:@codedweller-user", "discord:LisaDM#0001",
        ]) {
            bridge.registered_account = demo.to_string();
            bridge.allowlist = vec![demo.to_string(), "123456789".to_string()];
        }
        super::normalize_config(&mut config);
        for bridge in &config.bridges {
            assert!(bridge.registered_account.is_empty());
            assert_eq!(bridge.allowlist, vec!["123456789"]);
        }
        let bridge = &mut config.bridges[2];
        bridge.registered_account = "discord:real-bot".to_string();
        super::normalize_config(&mut config);
        assert_eq!(config.bridges[2].registered_account, "discord:real-bot");

        let bridge = &mut config.bridges[2];
        bridge.connected = true;
        bridge.registered_account = "discord:LisaDM#0001".to_string();
        bridge.allowlist = vec![bridge.registered_account.clone()];
        super::normalize_config(&mut config);
        assert_eq!(config.bridges[2].allowlist, vec!["discord:LisaDM#0001"]);
    }

    #[test]
    fn sender_names_are_backward_compatible_with_existing_config_and_requests() {
        let mut saved = serde_json::to_value(super::default_config()).unwrap();
        for bridge in saved["bridges"].as_array_mut().unwrap() {
            bridge.as_object_mut().unwrap().remove("allowlistNames");
        }
        let mut restored: super::MessagingConfig = serde_json::from_value(saved).unwrap();
        super::normalize_config(&mut restored);
        assert!(restored.bridges.iter().all(|bridge| bridge.allowlist_names.is_empty()));

        let request: super::MessagingAllowlistRequest = serde_json::from_value(
            serde_json::json!({"bridge":"telegram", "accounts":["telegram:123"]}),
        ).unwrap();
        assert!(request.names.is_none());
    }

    #[test]
    fn allowlist_names_are_trimmed_scoped_and_updated_independently_for_each_bridge() {
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::paths::CodeDwellerPaths::from_roots(
            temp.path().join("data"), "fixture".into(), temp.path().join("source"),
        );
        let runtime = super::MessagingRuntimeState::default();
        let mut config = super::default_config();

        for id in [super::MessagingBridgeId::Whatsapp, super::MessagingBridgeId::Telegram, super::MessagingBridgeId::Discord] {
            let bridge = super::config_bridge_mut(&mut config, id).unwrap();
            bridge.registered_account = format!("{}:owner", id.as_str());
            bridge.allowlist.push(bridge.registered_account.clone());
        }
        super::save_config(&paths, &mut config).unwrap();

        for id in [super::MessagingBridgeId::Whatsapp, super::MessagingBridgeId::Telegram, super::MessagingBridgeId::Discord] {
            let owner = format!("{}:owner", id.as_str());
            let alice = format!("{}:alice", id.as_str());
            let bob = format!("{}:bob", id.as_str());
            let mut names = BTreeMap::new();
            names.insert(owner.clone(), "  Owner  ".into());
            names.insert(alice.clone(), "  Alice  ".into());
            names.insert(bob.clone(), "  ".into());
            names.insert(format!("{}:unauthorized", id.as_str()), "Rejected".into());
            let card = super::update_allowlist_inner(&paths, &runtime, super::MessagingAllowlistRequest {
                bridge: id, accounts: vec![owner.clone(), alice.clone(), bob.clone()], names: Some(names),
            }).unwrap();
            assert_eq!(card.allowlist_names.len(), 2);
            assert_eq!(card.allowlist_names.get(&owner).map(String::as_str), Some("Owner"));
            assert_eq!(card.allowlist_names.get(&alice).map(String::as_str), Some("Alice"));
            assert_eq!(serde_json::to_value(&card).unwrap()["allowlistNames"][&owner], "Owner");

            // Older callers omit `names`: keep names for entries still allowed.
            let card = super::update_allowlist_inner(&paths, &runtime, super::MessagingAllowlistRequest {
                bridge: id, accounts: vec![owner.clone(), bob.clone()], names: None,
            }).unwrap();
            assert_eq!(card.allowlist_names, BTreeMap::from([(owner.clone(), "Owner".into())]));
            let persisted = super::load_config(&paths).unwrap();
            assert_eq!(super::config_bridge(&persisted, id).unwrap().allowlist_names, card.allowlist_names);

            // Sending names is authoritative even if the owner is still allowed.
            let card = super::update_allowlist_inner(&paths, &runtime, super::MessagingAllowlistRequest {
                bridge: id, accounts: vec![owner.clone(), bob.clone()],
                names: Some(BTreeMap::from([(bob.clone(), " Bob ".into())])),
            }).unwrap();
            assert_eq!(card.allowlist_names, BTreeMap::from([(bob, "Bob".into())]));
        }
    }

    #[test]
    fn reconnect_preserves_names_for_surviving_accounts_only() {
        let mut bridge = super::default_bridge(super::MessagingBridgeId::Discord);
        bridge.registered_account = "discord:bot".into();
        bridge.allowlist = vec!["discord:bot".into(), "discord:alice".into()];
        bridge.allowlist_names.insert("discord:alice".into(), "Alice".into());

        super::set_registered_account_on_connect(&mut bridge, "discord:bot");
        assert_eq!(bridge.allowlist.len(), 2);
        assert_eq!(bridge.allowlist_names.get("discord:alice").map(String::as_str), Some("Alice"));

        super::set_registered_account_on_connect(&mut bridge, "discord:new-bot");
        let mut config = super::default_config();
        config.bridges[2] = bridge;
        super::normalize_config(&mut config);
        assert_eq!(config.bridges[2].allowlist, vec!["discord:new-bot"]);
        assert!(config.bridges[2].allowlist_names.is_empty());
    }

    #[test]
    fn bridge_assignment_uses_explicit_supported_execution_authority() {
        let (soul_id, profile_name, requirements) = bridge_run_authority_policy();

        assert_eq!(soul_id, "GENERALIST");
        assert_eq!(profile_name, "execute");
        assert_ne!(profile_name, "full");
        assert!(!requirements.is_empty());

        let profile = DelegationProfile::parse(profile_name).expect("bridge profile is canonical");
        let matrix_tools = all_permitted_tools(soul_id)
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>();
        let granted = attenuate_tools_for_profile(soul_id, &matrix_tools, profile)
            .expect("bridge policy stays beneath the GENERALIST matrix");
        let authority = derive_semantic_authority(soul_id, &granted)
            .expect("bridge policy uses audited semantic effects");

        for requirement in requirements {
            let semantic = SemanticAuthority::parse(&requirement)
                .unwrap_or_else(|| panic!("unknown bridge requirement: {requirement}"));
            assert!(
                authority.contains(semantic),
                "bridge requirement {requirement} is not granted by {soul_id}/{profile_name}"
            );
        }
    }
}
