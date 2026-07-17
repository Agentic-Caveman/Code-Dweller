mod agent_subprocess;
mod agentic_evidence;
mod artifact_preview;
mod agentic_plan;
mod agentic_planner;
mod agentic_runtime;
mod agentic_types;
mod plan_review;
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
mod deps_install;
mod duckduckgo_search;
mod embeddings;
mod execution_stream;
mod external_read_grants;
mod frontier;
mod flint;
mod generation_config;
mod gguf;
mod hints;
mod host_persistence;
mod http_client;
mod image_tokens;
mod logs_index;
mod reasoning_template;

mod assistant_finalizer;
#[cfg(windows)]
mod dpapi_vault_store;
mod inference;
mod knowledge;
mod mcp;
mod messaging;
mod model_control;
mod model_profiles;
mod omnivoice_sidecar;
mod paintings;
mod paintings_capture;
mod parser_profiles;
mod path_resolution;
mod path_safety;
mod paths;
mod permissions;
mod plan_gate;
mod protected_boundary;
mod protected_policy;
mod pulse;
mod realtime_voice;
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
mod skills;
mod slash;
mod snapshot;
mod soul_capability_matrix;
mod soul_defaults;
mod soul_registry;
mod stream_normalizer;
mod sub_agents;
mod subscription;
mod task_board;
mod task_board_store;
mod task_watchdog;
mod task_executor;
mod task_intake;
mod tavily;
mod tool_call_pipeline;
mod tool_input_repair;
mod tool_loop;
mod tool_permission_gate;
mod tool_retrieval_redundancy;
mod tool_segment_anchors;
mod tool_semantics;
mod tool_timeline;
mod tools;
mod tts;
mod voice_models;
mod voice_runtime;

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
        .manage(agentic_runtime::AgenticRuntimeState::default())
        .manage(task_board::TaskBoardState::default())
        .manage(external_read_grants::GrantRegistry::default())
        .manage(task_executor::TaskExecutorState::default())
        .manage(pulse::PulseState::default())
        .manage(tools::ToolRuntimeState::default())
        .manage(host_persistence::HostPersistenceState::default())
        .manage(tool_permission_gate::PendingToolPermissions::default())
        .manage(plan_gate::PendingPlanDecisions::default())
        .manage(plan_gate::PlanTaskRegistry::default())
        .manage(tts::TtsRuntimeState::default())
        .manage(voice_runtime::VoiceRuntime::default())
        .manage(messaging::MessagingRuntimeState::default())
        .manage(browser_controller::BrowserControllerState::default())
        .manage(console::ConsoleState::default())
        .manage(code_mode::CodeModeState::default())
        .manage(model_control::ModelDownloadManager::default())
        .manage(mcp::McpState::default())
        .register_uri_scheme_protocol(artifact_preview::PROTOCOL, |ctx, request| {
            artifact_preview::protocol_response(&ctx.app_handle().clone(), &request)
        })
        .invoke_handler(tauri::generate_handler![
            commands::ping,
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
            boot::preferences_get,
            boot::preferences_set,
            execution_stream::execution_tool_call_detail,
            logs_index::logs_list_files,
            logs_index::logs_rebuild_index,
            logs_index::logs_query_events,
            logs_index::logs_list_facets,
            logs_index::logs_get_event_detail,
            logs_index::logs_query_related,
            logs_index::logs_list_session_activity,
            logs_index::logs_get_activity_detail,
            tool_loop::tool_loop_runtime_doctor,
            parser_profiles::parser_profiles_list,
            parser_profiles::parser_profiles_get,
            parser_profiles::parser_profiles_set_enabled,
            parser_profiles::parser_profiles_reset,
            sidecar::load_model,
            sidecar::cancel_model_load,
            sidecar::unload_model,
            sidecar::sidecar_get_status,
            sidecar::plan_fit_print,
            sidecar::load_embedding_model,
            sidecar::unload_embedding_model,
            sidecar::embedding_sidecar_get_status,
            embeddings::embedding_embed_texts,
            inference::inference_generate,
            inference::inference_cancel,
            inference::inference_steer,
            inference::inference_get_status,
            inference::inference_activate_subscription_model,
            inference::inference_activate_frontier_model,
            inference::inference_clear_route,
            inference::inference_rebase_token_counter,
            inference::infer_session_title,
            frontier::frontier_refresh_provider_models,
            model_control::model_control_get_state,
            model_control::model_control_search_huggingface,
            model_control::model_control_list_gguf_files,
            model_control::model_control_get_logo,
            model_control::model_control_delete_model,
            model_control::model_download_start,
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
            deps_install::install_dependency,
            deps_install::uninstall_dependency,
            deps_install::dependency_attributions,
            tts::tts_stream_begin,
            tts::tts_stream_feed,
            tts::tts_stream_end,
            tts::tts_stop,
            messaging::messaging_get_state,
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
            subscription::subscription_complete_manual_code,
            subscription::subscription_disconnect,
            permissions::permission_get_state,
            permissions::permission_respond,
            plan_gate::plan_respond,
            plan_gate::plan_pending,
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
            model_profiles::load_model_profile,
            model_profiles::save_model_profile,
            generation_config::load_generation_config,
            generation_config::save_generation_config,
            sessions::create_session,
            sessions::load_session,
            sessions::save_session,
            sessions::list_sessions,
            sessions::list_projects,
            sessions::add_project,
            sessions::update_session_organization,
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
            task_board::task_board_snapshot,
            task_board::task_board_get_observations,
            task_board::task_board_create_task,
            task_board::task_board_start_task,
            task_board::task_board_set_status,
            task_board::task_board_cancel,
            task_board::task_board_retry_interrupted,
            task_board::task_board_submit_interrupted_result,
            task_board::task_board_verify_task,
            task_board::task_board_reject_task,
            task_board::task_board_grant_external_read,
            task_board::task_board_deny_external_read,
            task_board::task_board_external_read_grant_history,
            task_board::task_board_issue_binding,
            task_board::task_board_remove_task,
            agentic_planner::agentic_plan_request,
            agentic_planner::agentic_plan_intake,
            plan_review::plan_review_list,
            plan_review::plan_review_save_draft,
            plan_review::plan_review_revert,
            plan_review::plan_review_cancel,
            plan_review::plan_review_accept,
            agentic_planner::plan_review_request_changes,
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
            code_mode::read_output_artifact,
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
            soul_registry::soul_registry_list,
            soul_registry::soul_registry_read_prompt,
            soul_registry::soul_registry_save_prompt,
            soul_registry::soul_registry_save_manifest,
            soul_registry::soul_registry_set_enabled,
            soul_registry::soul_registry_create,
            mcp::mcp_get_state,
            mcp::mcp_upsert_server,
            mcp::mcp_remove_server,
            mcp::mcp_set_enabled,
            mcp::mcp_connect,
            mcp::mcp_disconnect,
            mcp::mcp_preflight,
            skills::skills_list,
            skills::skills_read,
            skills::skills_create,
        ])
        .setup(|app| {
            let paths = paths::CodeDwellerPaths::resolve(app.handle())?;
            paths.bootstrap()?;
            tool_loop::recover_incomplete_transactions(&paths).map_err(|error| {
                std::io::Error::other(format!("recover staged file transactions: {error}"))
            })?;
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
            task_board_store::TaskBoardStore::open(&paths)
                .and_then(|store| {
                    store.mark_interrupted_runs()?;
                    store.repair_orphaned_children().map(|_| ())
                })
                .map_err(|error| {
                    std::io::Error::other(format!("recover interrupted task attempts: {error:?}"))
                })?;
            app.manage(paths);
            task_watchdog::start(app.handle());
            mcp::startup(app.handle());
            messaging::resume_on_boot(app.handle());
            pulse::start_scheduler(app.handle());
            reviewer_lane::start_reviewer_recovery_sweep(app.handle());
            // Wire the voice runtime so its playback watcher can emit
            // `tts-playback-finished` when the speaker actually falls silent.
            app.state::<voice_runtime::VoiceRuntime>()
                .set_app_handle(app.handle().clone());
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
                omnivoice_sidecar::shutdown();
                app_handle
                    .state::<messaging::MessagingRuntimeState>()
                    .shutdown();
                mcp::shutdown_all(app_handle);
            }
            _ => {}
        });
}
