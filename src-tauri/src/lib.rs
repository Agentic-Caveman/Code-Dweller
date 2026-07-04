mod agent_subprocess;
mod agentic_evidence;
mod agentic_plan;
mod agentic_planner;
mod agentic_runtime;
mod agentic_types;
mod assistant_output_markup;
mod autonomous;
mod boot;
mod bootstrap;
mod brave_search;
mod browser_controller;
mod code_mode;
mod commands;
mod compact;
mod console;
mod data_portability;
mod duckduckgo_search;
mod embeddings;
mod execution_stream;
mod external_read_grants;
mod frontier;
mod generation_config;
mod gguf;
mod hints;
mod host_persistence;
mod http_client;
mod image_tokens;
mod logs_index;
mod reasoning_template;

mod assistant_finalizer;
mod inference;
mod knowledge;
mod messaging;
mod model_control;
mod model_profiles;
mod paintings;
mod paintings_capture;
mod parser_profiles;
mod path_resolution;
mod path_safety;
mod paths;
mod permissions;
mod protected_boundary;
mod protected_policy;
mod pulse;
mod reviewer_lane;
mod router_redirect;
mod runtime_lanes;
mod secret_egress;
mod secret_sanitizer;
mod secret_session;
mod secret_vault;
mod secure_keyring;
mod sessions;
mod sidecar;
mod slash;
mod snapshot;
mod soul_capability_matrix;
mod soul_defaults;
mod stream_normalizer;
mod sub_agents;
mod subscription;
mod task_board;
mod task_executor;
mod task_intake;
mod tavily;
mod tool_call_pipeline;
mod tool_input_repair;
mod tool_permission_gate;
mod tool_retrieval_redundancy;
mod tool_segment_anchors;
mod tool_timeline;
mod tools;
mod tts;

use tauri::{Listener, Manager};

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
        .manage(agentic_runtime::AgenticRuntimeState::default())
        .manage(task_board::TaskBoardState::default())
        .manage(external_read_grants::GrantRegistry::default())
        .manage(task_executor::TaskExecutorState::default())
        .manage(pulse::PulseState::default())
        .manage(tools::ToolRuntimeState::default())
        .manage(host_persistence::HostPersistenceState::default())
        .manage(tool_permission_gate::PendingToolPermissions::default())
        .manage(tts::TtsRuntimeState::default())
        .manage(messaging::MessagingRuntimeState::default())
        .manage(browser_controller::BrowserControllerState::default())
        .manage(console::ConsoleState::default())
        .manage(code_mode::CodeModeState::default())
        .manage(model_control::ModelDownloadManager::default())
        .invoke_handler(tauri::generate_handler![
            commands::ping,
            commands::panel_get_runtime_paths,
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
            boot::preferences_get,
            boot::preferences_set,
            commands::chat_read_caveman,
            logs_index::logs_list_files,
            logs_index::logs_rebuild_index,
            logs_index::logs_query_events,
            logs_index::logs_list_facets,
            logs_index::logs_get_event_detail,
            logs_index::logs_query_related,
            logs_index::logs_list_session_activity,
            logs_index::logs_get_activity_detail,
            parser_profiles::parser_profiles_list,
            parser_profiles::parser_profiles_get,
            parser_profiles::parser_profiles_set_enabled,
            parser_profiles::parser_profiles_reset,
            snapshot::snapshot_create,
            snapshot::snapshot_restore,
            snapshot::snapshot_list,
            sidecar::load_model,
            sidecar::unload_model,
            sidecar::sidecar_get_status,
            sidecar::plan_fit_print,
            sidecar::load_embedding_model,
            sidecar::unload_embedding_model,
            sidecar::embedding_sidecar_get_status,
            embeddings::embedding_embed_texts,
            inference::inference_generate,
            inference::inference_cancel,
            inference::inference_get_status,
            inference::inference_activate_subscription_model,
            inference::inference_activate_frontier_model,
            inference::inference_clear_route,
            inference::inference_set_context_used,
            inference::inference_rebase_token_counter,
            inference::guard_inference_generate,
            model_control::model_control_get_state,
            model_control::model_control_search_huggingface,
            model_control::model_control_get_recommended,
            model_control::model_control_list_gguf_files,
            model_control::model_control_get_logo,
            model_control::model_download_start,
            model_control::model_download_pause,
            model_control::model_download_resume,
            model_control::model_download_cancel,
            runtime_lanes::runtime_lane_get_state,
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
            brave_search::brave_get_state,
            brave_search::brave_connect,
            brave_search::brave_disconnect,
            duckduckgo_search::duckduckgo_get_state,
            duckduckgo_search::duckduckgo_install,
            frontier::frontier_list_providers,
            frontier::frontier_connect_provider,
            frontier::frontier_disconnect_provider,
            frontier::frontier_set_provider_enabled,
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
            subscription::subscription_disconnect,
            permissions::permission_get_state,
            permissions::permission_request,
            permissions::permission_respond,
            permissions::permission_revoke_standing,
            permissions::permission_acknowledge_tamper,
            permissions::autonomous_get_pre_approval,
            permissions::autonomous_set_pre_approval,
            protected_policy::protected_policy_get_state,
            protected_policy::protected_policy_set_builtin,
            protected_policy::protected_policy_set_custom_entries,
            host_persistence::host_persistence_request,
            host_persistence::host_persistence_list_pending,
            host_persistence::host_persistence_resolve,
            autonomous::autonomous_get_state,
            autonomous::autonomous_set_state,
            autonomous::autonomous_evaluate_action,
            autonomous::autonomous_read_action_log,
            autonomous::autonomous_get_security_state,
            autonomous::autonomous_acknowledge_tamper,
            secret_session::secret_detect_text,
            secret_session::secret_session_get_state,
            secret_session::secret_request_plaintext_grant,
            secret_session::secret_confirm_plaintext_grant,
            secret_session::secret_revault_handle,
            secret_session::secret_discard_handle,
            tools::tools_registry_list,
            tools::tools_collect_calls,
            tools::tools_execute_call,
            tools::search_large_file,
            tools::read_large_file_range,
            model_profiles::load_model_profile,
            model_profiles::save_model_profile,
            model_profiles::migrate_profile_defaults_v1,
            model_profiles::migrate_profile_defaults_v2,
            generation_config::load_generation_config,
            generation_config::save_generation_config,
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
            data_portability::data_portability_export,
            data_portability::data_portability_import,
            data_portability::data_portability_selective_defaults,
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
            slash::slash_compact,
            compact::compact_run,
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
            task_executor::task_executor_wake,
            agentic_planner::agentic_plan_request,
            agentic_planner::agentic_plan_intake,
            reviewer_lane::task_board_failure_decision,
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
            code_mode::workspace_tree,
            code_mode::get_edit_policy,
            code_mode::set_edit_policy,
            code_mode::pending_diffs,
            code_mode::applied_diffs,
            code_mode::read_workspace_file,
            code_mode::register_pending_diff,
            code_mode::accept_diff,
            code_mode::accept_all_diffs,
            code_mode::reject_diff,
            code_mode::applied_diff_preview,
            code_mode::undo_applied_diff,
            code_mode::undo_all_applied_diffs,
            code_mode::workspace_git_diff,
            code_mode::workspace_git_status,
            code_mode::workspace_git_branches,
            code_mode::workspace_git_checkout_branch,
            code_mode::workspace_git_create_and_checkout_branch,
            code_mode::workspace_absolute_path,
            code_mode::reveal_workspace_path,
            sub_agents::sub_agent_snapshot,
        ])
        .setup(|app| {
            let paths = paths::CodeDwellerPaths::resolve(app.handle())?;
            paths.bootstrap()?;
            bootstrap::run_first_run_bootstrap(app.handle(), &paths).map_err(|error| {
                std::io::Error::other(format!("first-run bootstrap: {error:?}"))
            })?;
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
            let secret_vault = std::sync::Arc::new(secret_vault::SecretVault::new(
                paths.config.join("secret-vault-index.json"),
            ));
            let egress_state = secret_egress::EgressProxyState::default();
            let egress_shared = egress_state.shared.clone();
            // Initialize the tainted-session allowlist from configuration when
            // present, falling back to the default loopback-only allowlist.
            egress_shared.set_allowlist(secret_egress::configured_allowlist(&paths.config));
            secret_egress::start(secret_vault.clone(), egress_shared.clone());
            let secret_session_state = secret_session::SecretSessionState::new(
                paths.logs.join("secret-session-state.json"),
                egress_shared,
            );
            app.manage(secret_vault);
            app.manage(egress_state);
            app.manage(secret_session_state);
            app.manage(paths);
            let review_wake_handle = app.handle().clone();
            app.listen(execution_stream::EXECUTION_EVENT_NAME, move |event| {
                let is_model_loaded = serde_json::from_str::<serde_json::Value>(event.payload())
                    .ok()
                    .and_then(|value| {
                        value
                            .get("type")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_string)
                    })
                    .as_deref()
                    == Some("modelLoaded");
                if is_model_loaded {
                    reviewer_lane::start_reviewer_recovery_sweep(&review_wake_handle);
                }
            });
            pulse::start_scheduler(app.handle());
            reviewer_lane::start_reviewer_recovery_sweep(app.handle());
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app_handle, event| match event {
            tauri::RunEvent::ExitRequested { .. } | tauri::RunEvent::Exit => {
                // Kill every child we spawned so closing the app never leaves an
                // orphan holding VRAM (llama-server), a shell (console PTY), or a
                // headless browser. The debug-bridge connection to the user's own
                // Chrome is intentionally left alone.
                sidecar::terminate_sidecars_on_exit(app_handle);
                console::terminate_console_on_exit(app_handle);
                browser_controller::terminate_browser_on_exit(app_handle);
            }
            _ => {}
        });
}
