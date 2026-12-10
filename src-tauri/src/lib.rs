pub mod agent_subprocess;
mod artifact_preview;
mod ask_user;
mod agent_runs;
mod sanitize;
pub mod sandbox_account;
pub mod runner_ipc;
mod runtime_facade;
mod worker_workspace;
mod worker_results;
mod worker_filesystem;
mod worker_execution;
mod worker_environment;
mod workspace_assignment;
mod windows_spawn;
mod assistant_output_markup;
mod autonomous;
mod automation_turn;
mod boot;
mod bootstrap;
mod brave_search;
mod huggingface;
mod browser_controller;
#[cfg(windows)]
mod cdp_launch_guard;
// The browser pane is WebView2 + DirectComposition, so it is Windows-only today
// (`browser_pane.rs` is `#![cfg(windows)]`). TEMPORARY LINUX PORT PROBE: gated so a
// non-Windows build compiles. The agent browser tools are already `#[cfg(windows)]`-only
// in `tools.rs`, so nothing claims to offer browser automation where it does not exist.
// The eventual Linux pane host (spec §4.1) replaces this; do not treat the gate as the
// final design.
#[cfg(windows)]
mod browser_pane;
mod chatgpt_image_probe;
mod code_mode;
mod commands;
mod writable_folder_inspection;
#[cfg(windows)]
mod context_menu_clipboard;
#[cfg(windows)]
mod context_menu_native;
mod compact;
mod compaction_plan;
mod console;
mod credential_spend;
mod data_portability;
mod deps_install;
mod embeddings;
mod execution_stream;
mod execution_capacity;
mod execution_containment;
mod execution_shell;
mod fast_mode;
mod model_reasoning_memory;
mod frontier;
mod frontier_usage;
mod local_usage;
mod flint;
mod flint_host;
mod native_broker;
mod generation_config;
mod gguf;
mod goalkeeper;
mod hints;
mod host_persistence;
mod host_git;
mod http_client;
mod image_generation;
mod session_image_assets;
mod viewer_image_save;
mod image_tokens;
mod local_probes;
mod local_server_pool;
mod placement_management;
mod logs_index;
mod reasoning_template;
mod reasoning_loop_guard;

mod assistant_finalizer;
mod background_commands;
#[cfg(windows)]
mod dpapi_vault_store;
mod inference;
mod knowledge;
mod mcp;
mod mcp_oauth;
mod messaging;
mod msys_compat;
mod messaging_control;
mod messaging_decisions;
mod messaging_delivery;
mod model_control;
mod model_storage;
mod model_profiles;
mod model_releases;
mod model_windows;
mod omnivoice_sidecar;
mod orphaned_narration;
mod paintings;
mod paintings_capture;
mod place_media;
mod parser_profiles;
mod parser_replay;
mod path_safety;
mod paths;
mod project_lsp;
mod flint_language_sources;
mod project_lsp_tools;
mod project_lsp_paths;
mod project_lsp_lifecycle;
mod project_lsp_service;
mod project_lsp_runtime;
mod project_lsp_components;
mod project_lsp_setup;
mod project_lsp_rename;
mod flint_lsp_host;
mod flint_lsp_io;
mod flint_lsp_workspace;
mod permissions;
mod path_authority;
mod permission_registry;
mod plan_gate;
mod protected_boundary;
mod protected_policy;
mod pulse;
mod realtime_voice;
mod request_capture;
mod router_redirect;
mod runtime_lanes;
mod secret_egress;
mod secret_sanitizer;
mod secret_session;
mod secret_vault;
mod secure_keyring;
mod session_identity;
mod session_attention;
mod run_evidence;
mod run_signals;
mod session_runtime;
mod session_migrations;
#[allow(dead_code)]
mod inter_session_protocol;
mod sessions;
mod session_inbox;
mod session_loops;
mod sidecar;
mod server_monitor;
mod skills;
mod command_templates;
mod plugin_packages;
mod hooks_engine;
mod extension_registry;
mod extension_lifecycle;
mod slash;
mod snapshot;
mod soul_capability_matrix;
mod soul_defaults;
mod soul_registry;
mod stream_normalizer;
#[cfg(test)]
mod structured_output;
mod subscription;
mod tavily;
#[cfg(test)]
mod git_test_fixture;
#[cfg(test)]
mod test_discipline;
mod unified_ledger;
mod tool_call_pipeline;
mod tool_input_repair;
mod tool_loop;
mod tool_permission_gate;
mod tool_retrieval_redundancy;
mod tool_segment_anchors;
mod tool_evidence;
mod tool_semantics;
mod tool_timeline;
mod turn_edits;
mod tracked_folders;
mod tools;
mod turn_performance;
mod ui_lag_diagnostics;
mod tts;
mod voice_models;
mod voice_sidecar;
mod voice_runtime;
/// Evidence-preserving maintenance for legacy execution records and verified
/// action-log data-root relocation. These helpers never initialize the GUI.
pub mod maintenance {
    pub use crate::autonomous::repair_action_log_data_root;
    pub use crate::paths::CodeDwellerPaths;
    pub use crate::worker_execution::probe_legacy_launch;
    pub use crate::worker_execution::recover_all_execution_owners_after_restart;
    pub use crate::worker_execution::RestartOwnershipDecision;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct LegacyDispositionResult {
        pub revision: u32,
        pub state: String,
    }

    pub fn disposition_legacy_pre_invariant_launch(
        paths: &CodeDwellerPaths,
        owner_id: &str,
        expected_revision: u32,
        evidence: &str,
    ) -> Result<LegacyDispositionResult, String> {
        let finalized = crate::worker_execution::disposition_legacy_pre_invariant_launch(
            paths,
            owner_id,
            expected_revision,
            evidence,
        )?;
        Ok(LegacyDispositionResult {
            revision: finalized.revision,
            state: crate::worker_execution::state_label(&finalized.state),
        })
    }
}
#[allow(dead_code)]
#[allow(dead_code)]
#[allow(dead_code)]
#[allow(dead_code)]

use tauri::Manager;

#[cfg(windows)]
fn set_windows_main_window_icon(window: &tauri::WebviewWindow) -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HINSTANCE, LPARAM, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, LoadImageW, SendMessageW, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_SHARED,
        SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON, WM_SETICON,
    };

    const APP_ICON_RESOURCE_ID: usize = 32512;
    let hwnd = window.hwnd().map_err(|error| format!("main window handle: {error}"))?;
    let module = unsafe { GetModuleHandleW(PCWSTR::null()) }
        .map_err(|error| format!("current module handle: {error}"))?;
    let instance = HINSTANCE(module.0);
    let resource = PCWSTR(APP_ICON_RESOURCE_ID as *const u16);

    let small = unsafe {
        LoadImageW(
            Some(instance),
            resource,
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_SHARED,
        )
    }
    .map_err(|error| format!("load small app icon: {error}"))?;
    let big = unsafe {
        LoadImageW(
            Some(instance),
            resource,
            IMAGE_ICON,
            GetSystemMetrics(SM_CXICON),
            GetSystemMetrics(SM_CYICON),
            LR_SHARED,
        )
    }
    .map_err(|error| format!("load taskbar app icon: {error}"))?;

    unsafe {
        SendMessageW(
            hwnd,
            WM_SETICON,
            Some(WPARAM(ICON_SMALL as usize)),
            Some(LPARAM(small.0 as isize)),
        );
        SendMessageW(
            hwnd,
            WM_SETICON,
            Some(WPARAM(ICON_BIG as usize)),
            Some(LPARAM(big.0 as isize)),
        );
    }
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
/// TEMPORARY LINUX PORT PROBE. Registers managed state that only exists on Windows.
///
/// The browser pane is WebView2 + DirectComposition (`browser_pane.rs` is
/// `#![cfg(windows)]`), so its state cannot be registered unconditionally —
/// `Builder::manage` has no `cfg` variant in Tauri 2, hence this helper. Replace
/// this with the §4.1 platform-native pane host; do not treat the cfg split as
/// the final design.
#[cfg(windows)]
fn register_platform_state(app: &tauri::AppHandle) {
    app.manage(browser_pane::local_content::LocalContentState::default());
    app.manage(browser_pane::agent::AgentRefs::default());
}

#[cfg(not(windows))]
fn register_platform_state(_app: &tauri::AppHandle) {}

/// TEMPORARY LINUX PORT PROBE. Dispatches the browser-pane IPC commands.
///
/// `generate_handler!` replaces rather than appends, and does not accept a nested
/// macro invocation, so the Windows-only pane commands are dispatched by a second
/// `generate_handler!` composed behind one cfg-selected function.
///
/// Like `generate_handler!` itself, this takes `Invoke` by value and moves the
/// `InvokeResolver` out of it — which is why the caller re-homes the value through
/// an `Option` rather than offering it to both dispatchers.
#[cfg(windows)]
fn browser_pane_invoke_handler(invoke: tauri::ipc::Invoke<tauri::Wry>) -> bool {
    let handler: fn(tauri::ipc::Invoke<tauri::Wry>) -> bool = tauri::generate_handler![
        browser_pane::browser_pane_open,
        browser_pane::browser_pane_set_transfer_target,
        browser_pane::browser_pane_set_bounds,
        browser_pane::browser_pane_state,
        browser_pane::browser_pane_set_default_viewport,
        browser_pane::activity::browser_activity_snapshot,
        browser_pane::browser_pane_navigate,
        browser_pane::browser_pane_new_tab,
        browser_pane::browser_pane_select_tab,
        browser_pane::browser_pane_close_tab,
        browser_pane::browser_pane_history,
        browser_pane::browser_pane_mouse,
        browser_pane::browser_pane_focus,
        browser_pane::browser_pane_snapshot,
        browser_pane::browser_pane_capture,
        browser_pane::browser_pane_set_visible,
        browser_pane::browser_pane_eval,
        browser_pane::browser_pane_close,
        browser_pane::picker::browser_pane_set_picker,
        browser_pane::browser_pane_open_local,
        browser_pane::ink::browser_pane_set_ink,
        browser_pane::menu::browser_pane_context_menu,
    ];
    handler(invoke)
}

/// TEMPORARY LINUX PORT PROBE — no pane exists off-Windows, so nothing dispatches.
#[cfg(not(windows))]
fn browser_pane_invoke_handler(_invoke: tauri::ipc::Invoke<tauri::Wry>) -> bool {
    false
}

/// TEMPORARY LINUX PORT PROBE — see the composed `invoke_handler` closure in `run`.
///
/// `generate_handler!` consumes the `Invoke` (it moves the `InvokeResolver`), so the
/// composed dispatcher cannot offer one value to two command tables. `Invoke` does not
/// derive `Clone`, but both of its owned fields do: `InvokeMessage` and
/// `InvokeResolver` each implement `Clone` (the resolver shares its `Arc` responder,
/// so a clone routes its reply the same way).
fn clone_invoke(invoke: &tauri::ipc::Invoke<tauri::Wry>) -> tauri::ipc::Invoke<tauri::Wry> {
    tauri::ipc::Invoke {
        message: invoke.message.clone(),
        resolver: invoke.resolver.clone(),
        acl: invoke.acl.clone(),
    }
}

pub fn run() {
    let context = tauri::generate_context!();
    // This runs before the Tauri/WebView2 window is created. A normal packaged
    // release refuses both inherited and baked-in remote-debugging switches.
    #[cfg(windows)]
    if let Err(error) = cdp_launch_guard::check(context.config()) {
        eprintln!("{error}");
        std::process::exit(61);
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_store::Builder::new().build())
        .plugin(tauri_plugin_opener::init())
        .manage(sidecar::LlamaSidecarState::default())
        .manage(server_monitor::ServerMonitorState::default())
        .manage(sidecar::EmbeddingSidecarState::default())
        .manage(inference::InferenceState::default())
        .manage(background_commands::BackgroundCommandState::default())
        .manage(session_runtime::SessionRuntimeRegistry::default())
        .manage(pulse::PulseState::default())
        .manage(session_loops::SessionLoopState::default())
        .manage(tools::ToolRuntimeState::default())
        .manage(host_persistence::HostPersistenceState::default())
        .manage(tool_permission_gate::PendingToolPermissions::default())
        .manage(credential_spend::CredentialSpendGrants::default())
        .manage(run_signals::RunSignalHub::default())
        .manage(plan_gate::PendingPlanDecisions::default())
        .manage(plan_gate::PlanTaskRegistry::default())
        .manage(tts::TtsRuntimeState::default())
        .manage(voice_runtime::VoiceRuntime::default())
        .manage(messaging::MessagingRuntimeState::default())
        .manage(browser_controller::BrowserControllerState::default())
        .manage(console::ConsoleState::default())
        .manage(code_mode::CodeModeState::default())
        .manage(execution_capacity::ExecutionCapacityRuntimeState::default())
        .manage(model_control::ModelDownloadManager::default())
        .manage(mcp::McpState::default())
        .manage(extension_registry::ExtensionRegistry::default())
        .register_uri_scheme_protocol(artifact_preview::PROTOCOL, |ctx, request| {
            artifact_preview::protocol_response(&ctx.app_handle().clone(), &request)
        })
        // TEMPORARY LINUX PORT PROBE. The generated handler is captured so it can be
        // composed with the cfg-selected browser-pane dispatcher — `generate_handler!`
        // replaces rather than appends, and cannot be nested.
        //
        // `generate_handler!` consumes the `Invoke` (it moves the `InvokeResolver`),
        // so the value may be offered to exactly ONE dispatcher. `InvokeMessage` is
        // `Clone`, so the pane dispatcher takes a clone and leaves the original for
        // `base`; the pane table reports `false` for any non-pane command, which is
        // what makes the fallthrough safe.
        .invoke_handler({
            let base: fn(tauri::ipc::Invoke<tauri::Wry>) -> bool = tauri::generate_handler![
            commands::ping,
            bootstrap::app_update_mode,
            extension_lifecycle::extensions_inspect_installed,
            extension_registry::extensions_plugin_skill_set_included,
            #[cfg(windows)]
            context_menu_clipboard::context_menu_read_clipboard_text,
            #[cfg(windows)]
            context_menu_native::context_menu_native_reply,
            #[cfg(windows)]
            context_menu_native::context_menu_native_ready,
            project_lsp::project_lsp_get,
            project_lsp::project_lsp_global_get,
            project_lsp::project_lsp_global_set,
            project_lsp::project_lsp_setup_status,
            project_lsp::project_lsp_detect,
            flint_language_sources::project_lsp_source_modes,
            flint_language_sources::project_lsp_source_mode_pick_explicit,
            flint_language_sources::project_lsp_source_mode_set,
            project_lsp_components::project_lsp_components_status,
            project_lsp_components::project_lsp_components_plan,
            project_lsp_components::project_lsp_components_apply,
            commands::additional_writable_locations_list,
            commands::additional_writable_locations_add,
            commands::additional_writable_locations_remove,
            writable_folder_inspection::writable_folder_directory,
            writable_folder_inspection::writable_folder_file_content,
            writable_folder_inspection::writable_folder_git_diff,
            writable_folder_inspection::writable_folder_path_action,
            ask_user::list_pending_ask_user,
            ask_user::respond_ask_user,
            commands::panel_get_runtime_paths,
            artifact_preview::artifact_preview_open,
            artifact_preview::artifact_open_external,
            paintings_capture::capture_app_frame,
            paintings_capture::save_capture_spike,
            paintings_capture::reveal_capture_spike,
            paintings::painting_save,
            paintings::painting_open,
            paintings::painting_list,
            paintings::painting_delete,
            paintings::painting_save_asset,
            paintings::painting_read_asset,
            boot::boot_get_context,
            place_media::place_media_lookup,
            boot::preferences_get,
            boot::preferences_set,
            execution_stream::execution_tool_call_detail,
            execution_stream::execution_record_autonomous_model_switch,
            execution_stream::execution_model_switch_history,
            execution_stream::execution_tool_call_output_page,
            background_commands::read_managed_tool_call_output,
            execution_capacity::execution_capacity_get,
            execution_capacity::execution_capacity_use_default,
            execution_capacity::execution_capacity_use_custom,
            execution_capacity::execution_capacity_calibrate,
            execution_capacity::execution_capacity_apply_auto,
            logs_index::logs_list_files,
            logs_index::logs_rebuild_index,
            logs_index::logs_query_events,
            logs_index::logs_list_facets,
            logs_index::logs_get_event_detail,
            logs_index::logs_query_related,
            logs_index::logs_list_session_activity,
            logs_index::logs_get_activity_detail,
            ui_lag_diagnostics::ui_lag_diagnostics_ping,
            ui_lag_diagnostics::ui_lag_diagnostics_record,
            ui_lag_diagnostics::frontend_error_diagnostics_record,
            tool_loop::tool_loop_runtime_doctor,
            tool_loop::tool_loop_transaction_incidents,
            parser_profiles::parser_profiles_list,
            parser_profiles::parser_profiles_get,
            parser_profiles::parser_profiles_set_enabled,
            parser_profiles::parser_profiles_reset,
            parser_profiles::parser_profiles_qualify_replay,
            sidecar::placement_optimization_evidence,
            sidecar::placement_optimization_recalibrate,
            sidecar::load_model,
            sidecar::reload_model,
            sidecar::cancel_model_load,
            sidecar::unload_model,
            sidecar::eject_server,
            sidecar::sidecar_get_status,
            server_monitor::llama_monitor_snapshot,
            sidecar::plan_fit_print,
            sidecar::load_embedding_model,
            sidecar::unload_embedding_model,
            sidecar::embedding_sidecar_get_status,
            embeddings::embedding_embed_texts,
            inference::inference_generate,
            inference::inference_generate_detached_start,
            inference::inference_generate_detached_status,
            inference::inference_generate_detached_snapshot,
            inference::inference_generate_detached_retire,
            inference::inference_cancel,
            inference::inference_active_runs,
            inference::inference_cancel_all,
            sessions::session_execution_stop,
            sessions::session_auto_resume_allowed,
            sessions::session_execution_resume,
            inference::inference_get_status,
            chatgpt_image_probe::probe_chatgpt_subscription_image_generation,
            image_generation::generated_image_data,
            image_generation::image_generation_availability,
            session_image_assets::session_image_asset_save,
            session_image_assets::session_image_asset_read,
            session_image_assets::session_image_asset_delete,
            viewer_image_save::save_viewer_image,
            session_attention::session_attention_list,
            session_attention::session_attention_list_many,
            session_attention::session_attention_read,
            background_commands::list_background_command_jobs,
            background_commands::get_background_command_job_snapshot,
            background_commands::read_background_command_output,
            background_commands::cancel_background_command_job,
            inference::inference_activate_subscription_model,
            inference::inference_activate_frontier_model,
            inference::inference_clear_route,
            inference::inference_unbind_session_model,
            inference::inference_set_session_reasoning_effort,
            inference::inference_get_session_reasoning_effort,
            fast_mode::fast_mode_list_models,
            fast_mode::fast_mode_set_model,
            inference::inference_restore_session_bindings,
            inference::inference_rebase_token_counter,
            inference::inference_model_change_preflight,
            inference::inference_forget_session_accounting,
            inference::infer_session_title,
            inference::infer_git_commit_message,
            inference::infer_git_commit_prep,
            tool_segment_anchors::segment_anchors_for_session,
            frontier::frontier_refresh_provider_models,
            frontier::frontier_list_model_endpoints,
            frontier::frontier_set_model_routing,
            model_control::model_control_get_state,
            model_storage::model_storage_get_state,
            model_storage::model_storage_set_download_directory,
            model_storage::model_storage_add_directory,
            model_storage::model_storage_remove_directory,
            model_control::model_control_search_huggingface,
            model_control::model_control_list_gguf_files,
            huggingface::huggingface_get_state,
            huggingface::huggingface_connect,
            huggingface::huggingface_disconnect,
            huggingface::huggingface_repo_access,
            model_control::model_control_model_card,
            model_control::model_control_get_logo,
            model_control::model_control_delete_model,
            model_control::model_control_reveal_model,
            model_control::model_download_start,
            model_control::model_download_list,
            model_control::model_download_pause,
            model_control::model_download_resume,
            model_control::model_download_cancel,
            tts::tts_get_state,
            tts::tts_set_toggles,
            tts::tts_select_engine,
            tts::tts_connect_cloud_provider,
            tts::tts_disconnect_cloud_provider,
            tts::tts_run_voice_clone_check,
            tts::tts_import_voice_reference,
            tts::tts_generate_preview,
            tts::tts_save_voice_profile,
            tts::tts_speak,
            tts::tts_transcribe,
            tts::tts_install_engine,
            deps_install::dependency_state,
            deps_install::check_dependency_update,
            deps_install::runtime_download_terms,
            deps_install::install_dependency,
            deps_install::uninstall_dependency,
            deps_install::dependency_attributions,
            tts::tts_stream_begin,
            tts::tts_stream_feed,
            tts::tts_stream_end,
            tts::tts_stop,
            messaging::messaging_get_state,
            messaging_control::messaging_set_operator,
            messaging_control::messaging_bind_session,
            messaging_control::messaging_unbind_session,
            messaging_delivery::messaging_publish_session_reply,
            messaging_control::messaging_validate_ingress,
            messaging_control::messaging_report_ingress_error,
            flint_host::flint_capability_resolve_reviewed,
            messaging::messaging_install_bridge,
            messaging::messaging_connect_bridge,
            messaging::messaging_disconnect_bridge,
            messaging::messaging_update_allowlist,
            messaging::messaging_set_dm_policy,
            messaging::messaging_respond_pairing,
            messaging::messaging_send_bridge_reply,
            messaging::messaging_set_conversational_voice,
            messaging::messaging_receive_message,
            messaging::messaging_send_message,
            messaging::messaging_assign_task,
            messaging::messaging_check_task_status,
            messaging::messaging_review_task,
            messaging::messaging_send_proactive_notification,
            brave_search::brave_get_state,
            brave_search::brave_connect,
            brave_search::brave_disconnect,
            frontier::frontier_list_providers,
            frontier::frontier_connect_provider,
            frontier::frontier_disconnect_provider,
            frontier::frontier_set_provider_enabled,
            frontier::frontier_save_custom_provider,
            frontier::frontier_delete_custom_provider,
            frontier::frontier_save_manual_models,
            tavily::tavily_get_state,
            tavily::tavily_connect,
            tavily::tavily_disconnect,
            hints::hints_get_state,
            hints::hints_mark_fired,
            hints::hints_dismiss,
            hints::hints_disable_all,
            hints::hints_set_global_enabled,
            hints::hints_reset_all,
            subscription::subscription_get_status,
            subscription::subscription_list_models,
            subscription::subscription_start_device_flow,
            subscription::subscription_cancel_device_flow,
            subscription::subscription_complete_manual_code,
            subscription::subscription_disconnect,
            permissions::permission_get_state,
            permissions::permission_respond,
            plan_gate::plan_respond,
            plan_gate::plan_pending,
            plan_gate::plans_for_session,
            permissions::permission_revoke_standing,
            permissions::permission_revoke_session_standing,
            permissions::permission_acknowledge_tamper,
            permissions::autonomous_get_pre_approval,
            permissions::autonomous_set_pre_approval,
            protected_policy::protected_policy_get_state,
            protected_policy::protected_policy_set_builtin,
            protected_policy::protected_policy_set_custom_entries,
            execution_containment::containment_get_state,
            execution_containment::containment_set_enabled,
            execution_containment::integrated_shell_set,
            execution_shell::integrated_shell_distributions,
            host_persistence::host_persistence_request,
            host_persistence::host_persistence_list_pending,
            host_persistence::host_persistence_resolve,
            autonomous::autonomous_get_state,
            autonomous::autonomous_set_state,
            autonomous::autonomous_get_security_state,
            autonomous::autonomous_acknowledge_tamper,
            autonomous::autonomous_get_action_log_recovery_options,
            autonomous::autonomous_resolve_action_log_incident,
            secret_vault::secret_vault_recovery_status,
            secret_vault::secret_vault_recover_index,
            secret_session::secret_detect_text,
            secret_session::secret_session_get_state,
            secret_session::secret_request_plaintext_grant,
            secret_session::secret_confirm_plaintext_grant,
            secret_session::secret_confirm_nonsecret_review,
            secret_session::secret_revault_handle,
            secret_session::secret_discard_handle,
            flint_host::flint_capability_scan,
            flint_host::flint_capability_preview,
            flint_host::flint_capability_initialize,
            flint_host::flint_capability_grant,
            flint_host::flint_capability_deny_always,
            flint_host::flint_capability_dismiss,
            flint_host::flint_capability_list,
            tools::tools_registry_list,
            tools::tools_collect_calls,
            tools::tools_execute_call,
            tools::dev_verify_tracked_folder_tool_call,
            model_profiles::load_model_profile,
            model_profiles::save_model_profile,
            model_profiles::get_local_model_prepick_statuses,
            generation_config::load_generation_config,
            generation_config::save_generation_config,
            sessions::create_session,
            sessions::load_session,
            sessions::load_session_transcript_delta,
            sessions::workspace_authority_recovery_preview,
            sessions::workspace_authority_recover_session,
            sessions::save_session,
            session_inbox::session_queue_human_input,
            session_inbox::session_mutate_pending_human_input,
            session_inbox::session_unread_input,
            session_inbox::session_claim_human_input_for_request,
            session_inbox::session_claim_non_human_input_for_request,
            session_inbox::session_release_input_lease_for_request,
            session_inbox::session_redrive_pending_delivery,
            session_inbox::session_interrupt_with_input,
            sessions::list_sessions,
            sessions::list_agent_runs,
            agent_runs::agent_run_message,
            agent_runs::agent_run_report_evidence,
            agent_runs::agent_run_accept,
            agent_runs::agent_run_discard,
            agent_runs::agent_run_discard_stopped,
            agent_runs::agent_run_takeover_blockers,
            agent_runs::agent_run_settle_takeover_failed_child,
            agent_runs::agent_run_stop,
            agent_runs::agent_run_takeover,
            agent_runs::agent_run_complete_takeover,
            agent_runs::agent_run_discard_takeover,
            agent_runs::agent_run_context,
            agent_runs::session_workspace_context,
            agent_runs::agent_run_detail,
            agent_runs::agent_run_retry_cleanup,
            agent_runs::agent_run_disposition_fallout,
            agent_runs::agent_run_materialize_retained,
            agent_runs::agent_run_validate,
            worker_environment::worker_environment_plan,
            worker_environment::worker_environment_prepare,
            worker_environment::worker_environment_cancel,
            sessions::list_projects,
            sessions::add_project,
            sessions::remove_project,
            sessions::reorder_projects,
            sessions::update_session_organization,
            workspace_assignment::session_workspace_status,
            workspace_assignment::set_session_workspace_policy,
            workspace_assignment::integrate_main_changes,
            workspace_assignment::discard_main_worktree,
            tracked_folders::tracked_folders_list,
            tracked_folders::tracked_folders_add,
            tracked_folders::tracked_folders_remove,
            tracked_folders::tracked_folder_list_directory,
            tracked_folders::tracked_folder_read_file,
            tracked_folders::tracked_folder_search,
            code_mode::read_additional_citation_file,
            code_mode::read_user_citation_file,
            code_mode::open_user_citation,
            code_mode::resolve_user_citation_path,
            code_mode::act_on_user_citation_file,
            code_mode::act_on_additional_citation_file,
            sessions::discard_empty_session,
            sessions::delete_session,
            sessions::delete_all_sessions,
            sessions::list_trashed_sessions,
            sessions::restore_trashed_session,
            sessions::permanently_delete_trashed_session,
            sessions::empty_session_trash,
            sessions::get_session_trash_settings,
            sessions::set_session_trash_settings,
            sessions::run_session_trash_auto_purge,
            request_capture::request_capture_get_state,
            request_capture::request_capture_update_settings,
            request_capture::request_capture_clear,
            data_portability::data_portability_export,
            data_portability::data_portability_import,
            data_portability::data_portability_selective_defaults,
            knowledge::knowledge_snapshot,
            knowledge::knowledge_register_type,
            knowledge::knowledge_register_edge_type,
            knowledge::knowledge_set_bookmark,
            knowledge::knowledge_correct,
            knowledge::knowledge_delete_node,
            slash::slash_compact,
            slash::slash_record_runtime_event,
            compact::compact_run,
            pulse::pulse_snapshot,
            pulse::pulse_list_behaviors,
            pulse::pulse_list,
            pulse::pulse_list_runs,
            pulse::pulse_create,
            pulse::pulse_update,
            pulse::pulse_set_enabled,
            pulse::pulse_delete,
            pulse::pulse_run_now,
            pulse::pulse_run_due,
            session_loops::session_loop_create,
            session_loops::session_loop_list,
            session_loops::session_loop_stop,
            browser_controller::browser_state_snapshot,
            console::console_get_preferences,
            console::console_set_preferences,
            console::console_state_snapshot,
            console::console_start,
            console::console_write,
            console::console_submit_command,
            console::console_resize,
            console::console_stop,
            code_mode::set_workspace_root,
            code_mode::get_workspace_root,
            code_mode::clear_workspace_root,
            code_mode::select_just_chatting,
            code_mode::workspace_tree,
            code_mode::acquire_workspace_watch,
            code_mode::release_workspace_watch,
            code_mode::workspace_directory,
            code_mode::workspace_file_search,
            code_mode::get_edit_policy,
            code_mode::set_edit_policy,
            code_mode::pending_diffs,
            code_mode::applied_diffs,
            code_mode::acknowledge_applied_diff,
            code_mode::read_workspace_file,
            code_mode::read_output_artifact,
            code_mode::register_pending_diff,
            code_mode::accept_diff,
            code_mode::accept_all_diffs,
            code_mode::reject_diff,
            code_mode::applied_diff_preview,
            code_mode::undo_applied_diff,
            code_mode::undo_all_applied_diffs,
            turn_edits::undo_assistant_turn,
            turn_edits::turn_edit_diff_page,
            code_mode::workspace_git_diff,
            code_mode::workspace_git_recent_commits,
            code_mode::workspace_git_action_state,
            code_mode::workspace_git_review_file,
            code_mode::workspace_git_commit,
            code_mode::workspace_git_push,
            code_mode::workspace_git_create_pr,
            code_mode::github_create_issue,
            code_mode::workspace_git_status,
            code_mode::workspace_git_branches,
            code_mode::workspace_git_checkout_branch,
            code_mode::workspace_git_create_and_checkout_branch,
            code_mode::workspace_absolute_path,
            code_mode::reveal_workspace_path,
            code_mode::open_workspace_file_default,
            soul_registry::soul_registry_list,
            soul_registry::soul_registry_read_prompt,
            soul_registry::soul_registry_save_prompt,
            soul_registry::soul_registry_list_versions,
            soul_registry::soul_registry_read_version,
            soul_registry::soul_registry_save_version,
            soul_registry::soul_registry_create_version,
            soul_registry::soul_registry_activate_version,
            soul_registry::soul_registry_set_model_preference,
            soul_registry::soul_registry_set_model_preferences,
            soul_registry::soul_registry_save_manifest,
            soul_registry::soul_registry_set_enabled,
            soul_registry::soul_registry_create,
            mcp::mcp_get_state,
            mcp_oauth::mcp_oauth_start,
            mcp_oauth::mcp_oauth_status,
            mcp_oauth::mcp_oauth_disconnect,
            mcp::mcp_upsert_server,
            mcp::mcp_remove_server,
            mcp::mcp_set_enabled,
            mcp::mcp_connect,
            mcp::mcp_disconnect,
            mcp::mcp_preflight,
            skills::skills_list,
            skills::skills_read,
            skills::skills_read_for_edit,
            skills::skills_create,
            skills::skills_update,
            skills::skills_delete,
            extension_registry::extensions_snapshot,
            extension_registry::extensions_set_enabled,
            extension_registry::extensions_review_hooks,
            extension_registry::extensions_set_hook_approval,
            extension_registry::extensions_set_always_on,
            extension_registry::extensions_skill_invoke,
            extension_registry::extensions_expand_command,
            extension_lifecycle::extensions_inspect,
            extension_lifecycle::extensions_install,
            extension_lifecycle::extensions_update,
            extension_lifecycle::extensions_plugin_set_enabled,
            extension_lifecycle::extensions_uninstall,
            extension_lifecycle::extensions_verify,
            sandbox_account::sandbox_execution_status,
            sandbox_account::sandbox_execution_provision,
            sandbox_account::sandbox_execution_refresh,
            ];
            move |invoke: tauri::ipc::Invoke<tauri::Wry>| {
    // A clone goes to the pane table; the original is still owned here for `base`.
    let pane_handled = browser_pane_invoke_handler(clone_invoke(&invoke));
    if pane_handled {
        return true;
    }
    base(invoke)
}
        })
        .setup(|app| {
            // TEMPORARY LINUX PORT PROBE — see the `mod browser_pane` gate above.
            // `Builder::manage` has no `cfg` variant in Tauri 2, so the Windows-only
            // browser-pane state is registered from the single existing `setup` hook.
            register_platform_state(app.handle());
            #[cfg(windows)]
            if let Some(window) = app.get_webview_window("main") {
                // Platform-specific and local debug configs can replace the
                // app.windows array. Enforce frameless main-window chrome after
                // all configuration merges, before the hidden window is shown.
                // Detached panel windows retain their native decorations.
                window.set_decorations(false).map_err(|error| {
                    std::io::Error::other(format!("configure main window title bar: {error}"))
                })?;
                if let Err(error) = context_menu_native::install(&window) {
                    eprintln!("failed to install native composer menu bridge: {error}");
                }
                if let Err(error) = set_windows_main_window_icon(&window) {
                    eprintln!("failed to set Windows app icon: {error}");
                }
            }
            // The main window starts hidden so the webview's white default page
            // never reaches the screen. The frontend shows it after its first
            // paint; this is the fallback for a frontend that never gets there.
            {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(6)).await;
                    if let Some(window) = handle.get_webview_window("main") {
                        if !window.is_visible().unwrap_or(true) {
                            let _ = window.show();
                        }
                    }
                });
            }
            let paths = paths::CodeDwellerPaths::resolve(app.handle())?;
            paths.bootstrap()?;
            // Request capture is opt-in, but retention still applies to captures
            // from an earlier run even when the setting is currently disabled.
            // Best-effort here: stale diagnostics must never prevent the app
            // from starting; the Settings surface reports any persistent error.
            if let Err(error) = request_capture::purge_expired(&paths) {
                eprintln!("[request-capture] startup retention cleanup deferred: {error}");
            }
            app.state::<background_commands::BackgroundCommandState>()
                .initialize(paths.logs.join("background-commands"))
                .map_err(|error| std::io::Error::other(format!("restore background command history: {error}")))?;
            // Additional writable locations: load the backend-owned store into
            // the in-memory mirror so the path gate honors user-added
            // locations from the first call of the session onward.
            path_authority::load_additional_roots(&paths);
            plan_gate::reconcile_stale_plan_runs(&paths, &paths.source_root).map_err(|error| {
                std::io::Error::other(format!("reconcile stale plan runs: {error}"))
            })?;
            // Unresolved transaction evidence may suspend that *mutation*, but
            // it must never prevent the UI from starting to report the incident.
            if let Err(error) = tool_loop::recover_incomplete_transactions(&paths) {
                eprintln!("[transaction-recovery] startup recovery deferred: {error}");
            }
            // Worker subsystem reconciliation, in contract order: durable
            // execution-owner evidence is reconciled FIRST (finalized exited,
            // quarantined ambiguous, converged never-launched) — before any
            // destructive workspace cleanup/recovery. If owner reconciliation
            // fails, the workspace pass is deferred entirely to the next
            // successful boot pass: unsettled ownership evidence never
            // authorizes destruction. Otherwise lost worker checkouts are
            // rebuilt from their durable internal refs, misassociated metadata
            // is quarantined, and workspaces whose run session is gone are
            // released. Startup is never blocked either way.
            worker_workspace::recover_all_workers(&paths);
            // F3 startup reconciliation (design §12): validate the durable
            // sandbox-account record against the live account WITHOUT
            // mutating anything, then reap stale runtime facades. The result
            // is stored as managed state for the Repair Execution Setup UX:
            // healthy → backend available; repairable/blocked → execution
            // refuses with a typed repair state. Normal read-only startup is
            // NEVER blocked: every outcome here is best-effort and the
            // launch gate re-proves authority per launch regardless.
            let sandbox_state = crate::sandbox_account::SandboxStartupState::reconcile(&paths);
            app.manage(sandbox_state);
            // Unread-input reconciliation: leases naming request ids from the
            // process that just died are returned to the pool, so a message
            // parked at the instant of a crash is delivered rather than
            // stranded. Best-effort, like every other boot recovery here.
            session_inbox::recover_all(&paths);
            // Reconcile durable turn-edit operations and prepared Undo journals
            // before any snapshot cleanup can mistake an uncertain transaction
            // for an orphan.
            if let Err(error) = turn_edits::reconcile_startup(&paths) {
                eprintln!("[turn-edits] startup reconciliation deferred: {error}");
            }
            sessions::recover_delegated_run_deletions_after_restart(&paths);
            // Do not relocate legacy stores while durable execution owners
            // are unsettled. A failed migration leaves the original layout
            // available for both accounting and recovery on the next boot.
            match worker_execution::has_unresolved_quarantined_owner_evidence(&paths) {
                Ok(false) => match worker_results::migrate_empty_legacy_result_storage(&paths) {
                    Ok(count) if count > 0 => eprintln!("[worker-results] migrated {count} empty legacy result stores"),
                    Ok(_) => {},
                    Err(error) => eprintln!("[worker-results] legacy history migration deferred: {error}"),
                },
                Ok(true) => {},
                Err(error) => eprintln!("[worker-results] legacy history migration ownership check deferred: {error}"),
            }
            // Keep durable Code Mode snapshots that are still referenced by the
            // applied-diff ledger, and sweep only unreachable snapshot dirs.
            // Best-effort so stale app-data can never block startup.
            code_mode::purge_orphaned_snapshots(&paths);
            bootstrap::run_first_run_bootstrap(app.handle(), &paths).map_err(|error| {
                std::io::Error::other(format!("first-run bootstrap: {error:?}"))
            })?;
            // The installed runtime resolver reads CodeDwellerPaths from managed state.
            // Register the resolved paths before the startup capability probe, not after it.
            app.manage(paths.clone());
            runtime_lanes::initialize_runtime_lane(app.handle(), &paths).map_err(|error| {
                std::io::Error::other(format!("initialize runtime lane: {error:?}"))
            })?;
            let subscription_state = subscription::SubscriptionState::initialize(&paths);
            app.manage(subscription_state);
            let permission_broker = permissions::PermissionBrokerState::initialize(&paths);
            app.manage(permission_broker);
            let autonomous_state = autonomous::AutonomousState::initialize(app.handle(), &paths);
            app.manage(autonomous_state);
            // F3 secret handling: keyring-backed vault, loopback egress checkpoint,
            // and backend-owned tainted-session state. The vault is shared (Arc) so
            // the detached egress proxy task and the typed commands reference the
            // same store.
            let configured_allowlist = secret_egress::configured_allowlist(&paths.config)?;
            let secret_vault = std::sync::Arc::new(secret_vault::SecretVault::new(
                paths.config.join("secret-vault-index.json"),
            ));
            let egress_state = secret_egress::EgressProxyState::default();
            let egress_shared = egress_state.shared.clone();
            // Missing configuration and a valid empty array retain the default
            // loopback-only policy; existing corrupt state aborts setup above.
            egress_shared.set_allowlist(configured_allowlist);
            secret_egress::start(secret_vault.clone(), egress_shared.clone());
            let secret_session_state = secret_session::SecretSessionState::new(
                paths.logs.join("secret-session-state.json"),
                egress_shared,
            );
            app.manage(secret_vault);
            app.manage(egress_state);
            app.manage(secret_session_state);
            ui_lag_diagnostics::start_native_window_watchdog(app.handle(), &paths);
            project_lsp_runtime::start(app.handle(), &paths);
            extension_registry::start(app.handle())
                .map_err(|error| std::io::Error::other(format!("extension registry startup: {error:?}")))?;
            // Reconciliation runs off the setup thread so the window can draw,
            // but delegated turns must not race that scanner. Arm the run gate
            // synchronously before any post-setup caller can start a fresh
            // worker request; the boot-redrive thread clears it after all stale
            // run/capability lifecycles have been classified.
            agent_runs::begin_boot_run_reconciliation();
            mcp::startup(app.handle());
            messaging::resume_on_boot(app.handle());
            messaging_delivery::start(app.handle());
            pulse::start_scheduler(app.handle());
            session_loops::start_scheduler(app.handle());
            // Delivery re-drive runs HERE, not up with the other recoveries.
            //
            // Releasing a lease only makes an item deliverable; something has
            // to create the turn that delivers it. But the wake it schedules
            // resolves `CodeDwellerPaths`, `SubscriptionState` and
            // `AutonomousState` from managed state, and none of those exist
            // that early in setup — the spawned task simply found nothing and
            // returned, and nothing rescheduled it. Running it after every
            // dependency is managed is what makes the re-drive real.
            //
            // It runs on its own thread rather than inline, because it reads
            // every session file and `setup()` is the thread that draws the
            // window. Recovering a parked message is not a prerequisite for
            // showing the app, and holding the window hostage to a disk scan
            // that grows with the session corpus is how a full directory read
            // became minutes of blank screen. The spawn point still satisfies
            // the ordering above: every `manage` call it depends on has
            // already run by the time the thread starts.
            {
                let handle = app.handle().clone();
                if std::thread::Builder::new()
                    .name("boot-redrive".into())
                    .spawn(move || {
                        if let Some(paths) = handle.try_state::<paths::CodeDwellerPaths>() {
                            if let Err(error) = tools::reconcile_background_command_notifications(&handle, paths.inner()) {
                                eprintln!("[background-command] terminal delivery recovery failed: {error}");
                            }
                        }
                        agent_runs::redrive_pending_deliveries(&handle);
                        // Auto-purge is a real policy, not merely a saved UI
                        // preference. Run it after boot redrive, off the setup/UI
                        // thread, so expired trash is actually retired without
                        // making window startup wait for trash cleanup I/O.
                        if let Some(paths) = handle.try_state::<paths::CodeDwellerPaths>() {
                            if let Err(error) =
                                sessions::run_session_trash_auto_purge_sync(paths.inner())
                            {
                                eprintln!(
                                    "[session-trash] automatic purge after startup failed: {error:?}"
                                );
                            }
                        }
                    })
                    .is_err()
                {
                    // A failed thread spawn must not leave delegated work
                    // permanently gated. No reconciliation ran, so callers
                    // will see the original durable states and ordinary
                    // backend guards still apply.
                    agent_runs::finish_boot_run_reconciliation();
                }
            }
            tools::start_background_command_notification_redrive(app.handle());
            // Wire the voice runtime so its playback watcher can emit
            // `tts-playback-finished` when the speaker actually falls silent.
            app.state::<voice_runtime::VoiceRuntime>()
                .set_app_handle(app.handle().clone());
            Ok(())
        })
        .build(context)
        .expect("error while building tauri application")
        .run(|app_handle, event| match event {
            #[cfg(windows)]
            tauri::RunEvent::WindowEvent { label, event, .. } => match event {
                tauri::WindowEvent::CloseRequested { .. } => {
                    browser_pane::close_window_host(&label);
                }
                tauri::WindowEvent::Destroyed => {
                    browser_pane::forget_destroyed_window(&label);
                }
                _ => {}
            },
            tauri::RunEvent::ExitRequested { .. } | tauri::RunEvent::Exit => {
                // Kill every child we spawned so closing the app never leaves an
                // orphan holding VRAM (llama-server) or a shell (console PTY).
                // Browser tools use the in-app pane; the debug bridge attaches to
                // an external CDP endpoint and never owns that browser process.
                project_lsp_runtime::shutdown(app_handle);
                sidecar::terminate_sidecars_on_exit(app_handle);
                console::terminate_console_on_exit(app_handle);
                browser_controller::terminate_browser_on_exit(app_handle);
                app_handle
                    .state::<background_commands::BackgroundCommandState>()
                    .cancel_all();
                omnivoice_sidecar::shutdown();
                app_handle
                    .state::<messaging::MessagingRuntimeState>()
                    .shutdown();
                mcp::shutdown_all(app_handle);
            }
            _ => {}
        });
}
