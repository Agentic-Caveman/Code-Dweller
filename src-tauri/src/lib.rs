mod agentic_types;
mod autonomous;
mod boot;
mod browser_controller;
mod code_mode;
mod commands;
mod compact;
mod console;
mod data_portability;
mod embeddings;
mod execution_stream;
mod external_read_grants;
mod frontier;
mod hints;
mod incognito;
mod inference;
mod knowledge;
mod messaging;
mod model_control;
mod model_profiles;
mod paths;
mod permissions;
mod pulse;
mod runtime_lanes;
mod secure_keyring;
mod sessions;
mod sidecar;
mod slash;
mod snapshot;
mod soul_capability_matrix;
mod soul_defaults;
mod sub_agents;
mod subscription;
mod task_board;
mod task_executor;
mod tool_input_repair;
mod tools;
mod tts;
mod viewport;

use tauri::Manager;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_store::Builder::new().build())
        .plugin(tauri_plugin_opener::init())
        .manage(sidecar::LlamaSidecarState::default())
        .manage(sidecar::EmbeddingSidecarState::default())
        .manage(inference::InferenceState::default())
        .manage(task_board::TaskBoardState::default())
        .manage(external_read_grants::GrantRegistry::default())
        .manage(task_executor::TaskExecutorState::default())
        .manage(pulse::PulseState::default())
        .manage(tools::ToolRuntimeState::default())
        .manage(tts::TtsRuntimeState::default())
        .manage(messaging::MessagingRuntimeState::default())
        .manage(browser_controller::BrowserControllerState::default())
        .manage(console::ConsoleState::default())
        .manage(code_mode::CodeModeState::default())
        .invoke_handler(tauri::generate_handler![
            commands::ping,
            commands::ping_fail_for_verification,
            commands::execution_emit_renderer_event,
            commands::execution_emit_test_error,
            commands::execution_emit_rapid_test_errors,
            commands::execution_record_renderer_probe,
            commands::panel_get_runtime_paths,
            commands::panel_record_probe,
            commands::error_record_probe,
            boot::boot_get_context,
            boot::boot_run_probe,
            boot::preferences_get,
            boot::preferences_set,
            commands::chat_read_caveman,
            commands::chat_record_probe,
            commands::chat_record_completion_probe,
            commands::interaction_mode_record_probe,
            commands::smart_paste_record_probe,
            commands::smart_paste_rag_record_probe,
            snapshot::snapshot_create,
            snapshot::snapshot_restore,
            snapshot::snapshot_list,
            snapshot::snapshot_run_probe,
            sidecar::load_model,
            sidecar::unload_model,
            sidecar::sidecar_get_status,
            sidecar::load_embedding_model,
            sidecar::unload_embedding_model,
            sidecar::embedding_sidecar_get_status,
            sidecar::smart_paste_rag_sidecar_probe,
            sidecar::sidecar_run_probe,
            embeddings::embedding_embed_texts,
            inference::inference_generate,
            inference::inference_cancel,
            inference::inference_get_status,
            inference::inference_set_context_used,
            inference::inference_rebase_token_counter,
            inference::guard_inference_generate,
            inference::inference_prepare_probe_model,
            inference::inference_unload_probe_model,
            inference::inference_run_frontier_probe,
            inference::inference_prepare_frontier_probe_route,
            inference::inference_clear_frontier_probe_route,
            inference::inference_run_subscription_responses_probe,
            inference::inference_record_probe_summary,
            inference::inference_record_token_counter_probe,
            model_control::model_control_get_state,
            model_control::model_control_search_huggingface,
            model_control::model_control_download_huggingface,
            model_control::model_control_run_huggingface_probe,
            model_control::model_control_run_probe,
            runtime_lanes::runtime_lane_get_state,
            runtime_lanes::runtime_lane_run_probe,
            tts::tts_get_state,
            tts::tts_set_toggles,
            tts::tts_select_engine,
            tts::tts_connect_cloud_provider,
            tts::tts_disconnect_cloud_provider,
            tts::tts_run_voice_clone_check,
            tts::tts_generate_preview,
            tts::tts_save_voice_profile,
            tts::tts_speak,
            tts::tts_transcribe,
            tts::tts_run_probe,
            messaging::messaging_get_state,
            messaging::messaging_connect_bridge,
            messaging::messaging_disconnect_bridge,
            messaging::messaging_update_allowlist,
            messaging::messaging_receive_message,
            messaging::messaging_send_message,
            messaging::messaging_assign_task,
            messaging::messaging_check_task_status,
            messaging::messaging_review_task,
            messaging::messaging_send_proactive_notification,
            messaging::messaging_run_probe,
            frontier::frontier_list_providers,
            frontier::frontier_connect_provider,
            frontier::frontier_disconnect_provider,
            frontier::frontier_set_provider_enabled,
            frontier::frontier_run_probe,
            hints::hints_get_state,
            hints::hints_mark_fired,
            hints::hints_dismiss,
            hints::hints_disable_all,
            hints::hints_set_global_enabled,
            hints::hints_reset_all,
            hints::hints_emit_probe_event,
            hints::hints_run_probe,
            subscription::subscription_get_status,
            subscription::subscription_list_models,
            subscription::subscription_start_device_flow,
            subscription::subscription_cancel_device_flow,
            subscription::subscription_disconnect,
            subscription::subscription_run_probe,
            permissions::permission_get_state,
            permissions::permission_request,
            permissions::permission_respond,
            permissions::permission_revoke_standing,
            permissions::permission_run_probe,
            permissions::autonomous_get_pre_approval,
            permissions::autonomous_set_pre_approval,
            autonomous::autonomous_get_state,
            autonomous::autonomous_set_state,
            autonomous::autonomous_evaluate_action,
            autonomous::autonomous_read_action_log,
            autonomous::autonomous_get_security_state,
            autonomous::autonomous_acknowledge_tamper,
            tools::tools_registry_list,
            tools::tools_collect_calls,
            tools::tools_execute_call,
            tools::tools_run_probe,
            model_profiles::load_model_profile,
            model_profiles::save_model_profile,
            model_profiles::model_profile_run_probe,
            sessions::create_session,
            sessions::load_session,
            sessions::save_session,
            sessions::list_sessions,
            sessions::delete_session,
            sessions::delete_all_sessions,
            sessions::list_trashed_sessions,
            sessions::restore_trashed_session,
            sessions::permanently_delete_trashed_session,
            sessions::empty_session_trash,
            sessions::get_session_trash_settings,
            sessions::set_session_trash_settings,
            sessions::run_session_trash_auto_purge,
            sessions::session_record_probe,
            sessions::session_trash_run_probe,
            data_portability::data_portability_export,
            data_portability::data_portability_import,
            data_portability::data_portability_selective_defaults,
            data_portability::data_portability_run_probe,
            incognito::incognito_attempt_knowledge_write,
            incognito::incognito_complete_task_probe,
            incognito::incognito_record_probe,
            knowledge::knowledge_snapshot,
            knowledge::knowledge_query,
            knowledge::knowledge_search,
            knowledge::knowledge_write,
            knowledge::knowledge_get_node,
            knowledge::knowledge_get_user_model,
            knowledge::knowledge_get_registry,
            knowledge::knowledge_register_type,
            knowledge::knowledge_register_edge_type,
            knowledge::knowledge_set_bookmark,
            knowledge::knowledge_correct,
            knowledge::knowledge_delete_node,
            knowledge::knowledge_run_probe,
            slash::slash_compact,
            slash::slash_record_probe,
            compact::compact_run,
            compact::compact_run_probe,
            compact::compact_run_redesign_probe,
            task_board::task_board_snapshot,
            task_board::task_board_get_observations,
            task_board::task_board_create_task,
            task_board::task_board_set_status,
            task_board::task_board_verify_task,
            task_board::task_board_reject_task,
            task_board::task_board_grant_external_read,
            task_board::task_board_deny_external_read,
            task_board::task_board_external_read_grant_history,
            task_board::task_board_issue_binding,
            task_board::task_board_remove_task,
            task_board::task_board_run_probe,
            task_board::task_board_run_patch_probe,
            task_executor::task_executor_wake,
            task_executor::task_executor_run_probe,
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
            pulse::pulse_run_probe,
            browser_controller::browser_state_snapshot,
            browser_controller::browser_run_probe,
            browser_controller::debug_bridge_run_probe,
            console::console_get_preferences,
            console::console_set_preferences,
            console::console_state_snapshot,
            console::console_start,
            console::console_write,
            console::console_submit_command,
            console::console_resize,
            console::console_stop,
            console::console_run_probe,
            code_mode::set_workspace_root,
            code_mode::get_workspace_root,
            code_mode::workspace_tree,
            code_mode::pending_diffs,
            code_mode::read_workspace_file,
            code_mode::register_pending_diff,
            code_mode::accept_diff,
            code_mode::accept_all_diffs,
            code_mode::reject_diff,
            code_mode::code_mode_run_probe,
            sub_agents::sub_agent_snapshot,
            sub_agents::sub_agent_run_probe,
            viewport::viewport_run_probe
        ])
        .setup(|app| {
            let paths = paths::CodeDwellerPaths::resolve(app.handle())?;
            paths.bootstrap()?;
            runtime_lanes::initialize_runtime_lane(app.handle(), &paths).map_err(|error| {
                std::io::Error::other(format!("initialize runtime lane: {error:?}"))
            })?;
            let subscription_state = subscription::SubscriptionState::initialize(&paths);
            app.manage(subscription_state);
            let permission_broker = permissions::PermissionBrokerState::initialize(&paths);
            app.manage(permission_broker);
            let autonomous_state = autonomous::AutonomousState::initialize(app.handle(), &paths);
            app.manage(autonomous_state);
            app.manage(paths);
            pulse::start_scheduler(app.handle());
            browser_controller::start_verification_probe_if_requested(app.handle());
            console::start_verification_probe_if_requested(app.handle());
            viewport::start_verification_probe_if_requested(app.handle());
            data_portability::start_verification_probe_if_requested(app.handle());
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
