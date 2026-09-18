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
mod browser_controller;
mod browser_pane;
mod chatgpt_image_probe;
mod code_mode;
mod commands;
mod compact;
mod compaction_plan;
mod console;
mod data_portability;
mod deps_install;
mod duckduckgo_search;
mod embeddings;
mod execution_stream;
mod frontier;
mod frontier_usage;
mod flint;
mod flint_host;
mod generation_config;
mod gguf;
mod goalkeeper;
mod hints;
mod host_persistence;
mod http_client;
mod image_generation;
mod session_image_assets;
mod image_tokens;
mod local_probes;
mod local_server_pool;
mod logs_index;
mod reasoning_template;

mod assistant_finalizer;
mod background_commands;
#[cfg(windows)]
mod dpapi_vault_store;
mod inference;
mod knowledge;
mod mcp;
mod messaging;
mod model_control;
mod model_profiles;
mod model_releases;
mod model_windows;
mod omnivoice_sidecar;
mod orphaned_narration;
mod paintings;
mod paintings_capture;
mod parser_profiles;
mod path_safety;
mod paths;
mod permissions;
mod path_authority;
mod permission_registry;
mod plan_gate;
mod protected_boundary;
mod protected_policy;
mod pulse;
mod realtime_voice;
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
mod skills;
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
mod tools;
mod turn_performance;
mod tts;
mod voice_models;
mod voice_runtime;
/// Narrow maintenance surface for the F3 legacy-launch disposition CLI. Only
/// the two historical pre-invariant launching records can travel this path,
/// and only through the typed, evidence-preserving function it re-exports.
pub mod maintenance {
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

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_store::Builder::new().build())
        .plugin(tauri_plugin_opener::init())
        .manage(sidecar::LlamaSidecarState::default())
        .manage(sidecar::EmbeddingSidecarState::default())
        .manage(inference::InferenceState::default())
        .manage(background_commands::BackgroundCommandState::default())
        .manage(session_runtime::SessionRuntimeRegistry::default())
        .manage(pulse::PulseState::default())
        .manage(session_loops::SessionLoopState::default())
        .manage(tools::ToolRuntimeState::default())
        .manage(host_persistence::HostPersistenceState::default())
        .manage(tool_permission_gate::PendingToolPermissions::default())
        .manage(run_signals::RunSignalHub::default())
        .manage(plan_gate::PendingPlanDecisions::default())
        .manage(plan_gate::PlanTaskRegistry::default())
        .manage(tts::TtsRuntimeState::default())
        .manage(voice_runtime::VoiceRuntime::default())
        .manage(messaging::MessagingRuntimeState::default())
        .manage(browser_controller::BrowserControllerState::default())
        .manage(browser_pane::local_content::LocalContentState::default())
        .manage(browser_pane::agent::AgentRefs::default())
        .manage(console::ConsoleState::default())
        .manage(code_mode::CodeModeState::default())
        .manage(model_control::ModelDownloadManager::default())
        .manage(mcp::McpState::default())
        .register_uri_scheme_protocol(artifact_preview::PROTOCOL, |ctx, request| {
            artifact_preview::protocol_response(&ctx.app_handle().clone(), &request)
        })
        .invoke_handler(tauri::generate_handler![
            commands::ping,
            commands::additional_writable_locations_list,
            commands::additional_writable_locations_add,
            commands::additional_writable_locations_remove,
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
            sidecar::reload_model,
            sidecar::cancel_model_load,
            sidecar::unload_model,
            sidecar::eject_server,
            sidecar::sidecar_get_status,
            sidecar::plan_fit_print,
            sidecar::load_embedding_model,
            sidecar::unload_embedding_model,
            sidecar::embedding_sidecar_get_status,
            embeddings::embedding_embed_texts,
            inference::inference_generate,
            inference::inference_cancel,
            inference::inference_active_runs,
            inference::inference_cancel_all,
            inference::inference_get_status,
            inference::inference_resolve_context_pressure,
            chatgpt_image_probe::probe_chatgpt_subscription_image_generation,
            image_generation::generated_image_data,
            image_generation::image_generation_availability,
            session_image_assets::session_image_asset_save,
            session_image_assets::session_image_asset_read,
            session_image_assets::session_image_asset_delete,
            session_attention::session_attention_list,
            session_attention::session_attention_list_many,
            session_attention::session_attention_read,
            inference::inference_activate_subscription_model,
            inference::inference_activate_frontier_model,
            inference::inference_clear_route,
            inference::inference_unbind_session_model,
            inference::inference_set_session_reasoning_effort,
            inference::inference_restore_session_bindings,
            inference::inference_rebase_token_counter,
            inference::inference_model_change_preflight,
            inference::inference_forget_session_accounting,
            inference::infer_session_title,
            tool_segment_anchors::segment_anchors_for_session,
            frontier::frontier_refresh_provider_models,
            frontier::frontier_list_model_endpoints,
            frontier::frontier_set_model_routing,
            model_control::model_control_get_state,
            model_control::model_control_search_huggingface,
            model_control::model_control_list_gguf_files,
            model_control::model_control_model_card,
            model_control::model_control_get_logo,
            model_control::model_control_delete_model,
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
            plan_gate::plans_for_session,
            permissions::permission_revoke_standing,
            permissions::permission_revoke_session_standing,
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
            flint_host::flint_capability_scan,
            flint_host::flint_capability_initialize,
            flint_host::flint_capability_grant,
            flint_host::flint_capability_deny_always,
            flint_host::flint_capability_list,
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
            session_inbox::session_queue_human_input,
            session_inbox::session_unread_input,
            session_inbox::session_claim_human_input_for_request,
            session_inbox::session_release_input_lease_for_request,
            session_inbox::session_redrive_pending_delivery,
            session_inbox::session_interrupt_with_input,
            sessions::list_sessions,
            sessions::list_agent_runs,
            agent_runs::agent_run_message,
            agent_runs::agent_run_accept,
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
            browser_pane::browser_pane_open,
            browser_pane::browser_pane_set_bounds,
            browser_pane::browser_pane_state,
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
            sandbox_account::sandbox_execution_status,
            sandbox_account::sandbox_execution_provision,
            sandbox_account::sandbox_execution_refresh,
        ])
        .setup(|app| {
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
            // Additional writable locations: load the backend-owned store into
            // the in-memory mirror so the path gate honors user-added
            // locations from the first call of the session onward.
            path_authority::load_additional_roots(&paths);
            plan_gate::reconcile_stale_plan_runs(&paths, &paths.source_root).map_err(|error| {
                std::io::Error::other(format!("reconcile stale plan runs: {error}"))
            })?;
            tool_loop::recover_incomplete_transactions(&paths).map_err(|error| {
                std::io::Error::other(format!("recover staged file transactions: {error}"))
            })?;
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
            // Keep durable Code Mode snapshots that are still referenced by the
            // applied-diff ledger, and sweep only unreachable snapshot dirs.
            // Best-effort so stale app-data can never block startup.
            code_mode::purge_orphaned_snapshots(&paths);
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
            // Reconciliation runs off the setup thread so the window can draw,
            // but delegated turns must not race that scanner. Arm the run gate
            // synchronously before any post-setup caller can start a fresh
            // worker request; the boot-redrive thread clears it after all stale
            // run/capability lifecycles have been classified.
            agent_runs::begin_boot_run_reconciliation();
            mcp::startup(app.handle());
            messaging::resume_on_boot(app.handle());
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
                    .spawn(move || agent_runs::redrive_pending_deliveries(&handle))
                    .is_err()
                {
                    // A failed thread spawn must not leave delegated work
                    // permanently gated. No reconciliation ran, so callers
                    // will see the original durable states and ordinary
                    // backend guards still apply.
                    agent_runs::finish_boot_run_reconciliation();
                }
            }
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
                // orphan holding VRAM (llama-server) or a shell (console PTY).
                // Browser tools use the in-app pane; the debug bridge attaches to
                // an external CDP endpoint and never owns that browser process.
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
