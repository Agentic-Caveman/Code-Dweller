import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";

const pulse = readFileSync("src-tauri/src/pulse.rs", "utf8");
const turn = readFileSync("src-tauri/src/automation_turn.rs", "utf8");
const inference = readFileSync("src-tauri/src/inference.rs", "utf8");
const pool = readFileSync("src-tauri/src/local_server_pool.rs", "utf8");
const sidecar = readFileSync("src-tauri/src/sidecar.rs", "utf8");
const loops = readFileSync("src-tauri/src/session_loops.rs", "utf8");
const sessions = readFileSync("src-tauri/src/sessions.rs", "utf8");
const portability = readFileSync("src-tauri/src/data_portability.rs", "utf8");
const app = readFileSync("src/App.tsx", "utf8");
const bridge = readFileSync("src/lib/bridgeChatRouter.ts", "utf8");
const panel = readFileSync("src/components/PulsePanel.tsx", "utf8");

describe("bounded Pulse revamp contracts", () => {
  test("Workshop Pulse form shows Task without a redundant Behavior selector", () => {
    const form = app.slice(app.indexOf("function PulseForm({"), app.indexOf("const NEW_PULSE_FORM:"));
    expect(form).not.toContain('>behavior</span>');
    expect(form).not.toContain("needsDescription");
    expect(form).toContain('>Task</span>');
    expect(form).toContain("!form.taskDescription.trim()");
    expect(app).toContain('behavior: "custom_task"');
    expect(app).not.toContain("createForm.behavior");
    expect(app).not.toContain("form.behavior");
  });

  test("Pulse owns an explicit stable session and never delegates fake CAVEMAN", () => {
    expect(pulse).toContain("pub session_id: String");
    expect(pulse).toContain("create_automation_session");
    expect(pulse).toContain("run_session_turn");
    expect(pulse).not.toContain("spawn_run(");
    expect(pulse).not.toContain("any_route_available");
  });

  test("creation requires a durable model binding and Autonomous or FAFO", () => {
    expect(pulse).toContain("model_required");
    expect(pulse).toContain("ask_not_allowed");
    expect(panel).toContain("data-pulse-model-selector");
    expect(panel).not.toContain("ModelChangeGateModal");
    expect(app).toContain("Ask — unavailable for Pulse");
  });

  test("Pulse role, reasoning, interval and permission menus use the shared app dropdown", () => {
    expect(panel).toContain('import { Dropdown } from "./ui/Dropdown"');
    expect(panel).not.toMatch(/<select\b/);
    expect(panel).toContain('ariaLabel={`Model ${index + 1} role`}');
    expect(panel).toContain('ariaLabel={`Model ${index + 1} reasoning`}');
    expect(panel).toContain('ariaLabel="Pulse interval unit"');
    expect(panel).toContain('ariaLabel="Pulse permission mode"');
    expect(panel).toContain('label: "Ask — unavailable for Pulse", disabled: true');
  });

  test("Workshop saves a Pulse-specific interaction mode without changing the user's chat mode", () => {
    expect(app).toContain("PulseInteractionModePicker");
    expect(app).toContain('interactionMode: pulse.interactionMode ?? "caveman"');
    expect(app).toContain('interactionMode: "caveman"');
    expect(app).toContain("interactionMode: createForm.interactionMode");
    expect(app).toContain("interactionMode: form.interactionMode");
    expect(pulse).toContain("set_automation_interaction_mode");
    expect(turn).toContain("session_interaction_mode");
  });

  test("Run Now and scheduled ticks converge on one execution path", () => {
    expect(pulse).toMatch(/pulse_run_now[\s\S]*run_one_pulse/);
    expect(pulse).toMatch(/run_due_inner[\s\S]*fire_tick/);
    expect(pulse).toMatch(/run_one_pulse[\s\S]*fire_tick/);
  });

  test("scheduled Pulse and loop turns share foreground admission before transcript persistence", () => {
    expect(turn).toContain("generate_scheduled_session_turn");
    expect(turn).not.toContain("append_run_message(");

    expect(turn).toContain("ScheduledForegroundGuard");
    expect(turn).toContain("register_foreground");
    expect(turn).toContain("foreground.finish()");

    const innerStart = inference.indexOf("async fn generate_inner_with_options");
    const innerEnd = inference.indexOf("fn apply_subagent_background_policy", innerStart);
    const inner = inference.slice(innerStart, innerEnd);
    const guard = inner.indexOf("if !guard.allowed");
    const staged = inner.indexOf("let mut scheduled_admission", guard);
    expect(guard).toBeGreaterThanOrEqual(0);
    expect(staged).toBeGreaterThan(guard);
    expect(inner).not.toContain("append_run_message(paths");
  });

  test("scheduled ownership precedes session snapshots and durability waits until the actual first provider send", () => {
    const turnStart = turn.indexOf("pub(crate) async fn run_session_turn");
    const turnEnd = turn.indexOf("#[cfg(test)]", turnStart);
    const scheduledTurn = turn.slice(turnStart, turnEnd);
    const ownership = scheduledTurn.indexOf("ScheduledForegroundGuard::acquire");
    expect(ownership).toBeGreaterThanOrEqual(0);
    expect(ownership).toBeLessThan(scheduledTurn.indexOf("session_interaction_mode"));
    expect(ownership).toBeLessThan(scheduledTurn.indexOf("session_permission_mode"));
    expect(ownership).toBeLessThan(scheduledTurn.indexOf("session_model_messages"));

    const innerStart = inference.indexOf("async fn generate_inner_with_options");
    const innerEnd = inference.indexOf("fn apply_subagent_background_policy", innerStart);
    const inner = inference.slice(innerStart, innerEnd);
    expect(inner).not.toContain("append_run_message(paths");
    expect(inner).toContain("ensure_started_before_success(&outcome)");

    const chatStart = inference.indexOf("async fn send_chat_completion_request");
    const chatEnd = inference.indexOf("/// Fold every system message", chatStart);
    const chatSend = inference.slice(chatStart, chatEnd);
    const chatBuild = chatSend.indexOf("request.build()");
    const chatDurable = chatSend.indexOf("persist_before_first_send(paths)");
    const chatNetwork = chatSend.indexOf("cancel_aware_provider_send_with_start(cancel, client.execute(request)");
    expect(chatBuild).toBeGreaterThanOrEqual(0);
    expect(chatDurable).toBeGreaterThan(chatBuild);
    expect(chatNetwork).toBeGreaterThan(chatDurable);

    const responsesStart = inference.indexOf("async fn send_subscription_responses_request");
    const responsesEnd = inference.indexOf("struct SubscriptionRequestSend", responsesStart);
    const responsesSend = inference.slice(responsesStart, responsesEnd);
    const responsesBuild = responsesSend.indexOf("request.build()");
    const responsesDurable = responsesSend.indexOf("persist_before_first_send(paths)");
    const responsesNetwork = responsesSend.indexOf("execute_subscription_request(");
    expect(responsesBuild).toBeGreaterThanOrEqual(0);
    expect(responsesDurable).toBeGreaterThan(responsesBuild);
    expect(responsesNetwork).toBeGreaterThan(responsesDurable);
  });

  test("discarding an empty ordinary session retires its exact loop records", () => {
    const start = sessions.indexOf("fn discard_empty_session_core");
    const end = sessions.indexOf("#[tauri::command]", start + 1);
    const discard = sessions.slice(start, end);
    expect(discard).toContain("retire_session_loops");
    expect(discard).toContain("unlink_session_file_with_composition");
    expect(discard.indexOf("retire_session_loops")).toBeLessThan(
      discard.indexOf("unlink_session_file_with_composition"),
    );
  });

  test("loop running marker is published only after durable interval advance", () => {
    const runDueStart = loops.indexOf("fn run_due(");
    const runDueEnd = loops.indexOf("fn interval_seconds", runDueStart);
    const runDue = loops.slice(runDueStart, runDueEnd);
    expect(runDue.indexOf("write_store(paths, &store)?")).toBeLessThan(
      runDue.indexOf("state.running.lock().unwrap().insert"),
    );
  });

  test("portability overwrite removes the session before retiring its loop ownership", () => {
    const clearStart = portability.indexOf('"sessions" => {');
    const clearEnd = portability.indexOf('"knowledge" =>', clearStart);
    const clearSessions = portability.slice(clearStart, clearEnd);
    expect(clearSessions.indexOf("remove_path_under_root(paths, &path)?")).toBeLessThan(
      clearSessions.indexOf("retire_session_loops(paths, session_id)?"),
    );
  });

  test("cancelled scheduled inference never becomes a fabricated successful assistant turn", () => {
    const turnStart = turn.indexOf("pub(crate) async fn run_session_turn");
    const turnEnd = turn.indexOf("#[cfg(test)]", turnStart);
    const scheduledTurn = turn.slice(turnStart, turnEnd);
    const abortCheck = scheduledTurn.indexOf('finish_reason.as_deref() == Some("abort")');
    const summaryFallback = scheduledTurn.indexOf("Turn finished without textual output.");
    expect(abortCheck).toBeGreaterThanOrEqual(0);
    expect(abortCheck).toBeLessThan(summaryFallback);
  });

  test("temporary local residency uses exact generation identity and terminal cleanup", () => {
    expect(sidecar).toContain("LocalRuntimeIdentity");
    expect(sidecar).toContain("load_generation");
    expect(sidecar).toContain("finalize_pulse_execution");
    expect(pool).toContain("mark_runtime_unhealthy_if_ownerless");
    expect(turn).toContain("release_session_slot(session_id)");
    expect(turn).toContain("release_scheduled_session_local_residency");
  });

  test("/loop uses session-local records instead of Pulse", () => {
    const desktopLoop = app.slice(app.indexOf("createLoop:"), app.indexOf("armPlanFirst:", app.indexOf("createLoop:")));
    const bridgeLoop = bridge.slice(bridge.indexOf("createLoop:"), bridge.indexOf("armPlanFirst:", bridge.indexOf("createLoop:")));
    expect(desktopLoop).toContain("sessionLoopCreate");
    expect(desktopLoop).toContain("sessionLoopList");
    expect(desktopLoop).not.toContain("createPulse");
    expect(bridgeLoop).toContain("sessionLoopCreate");
    expect(bridgeLoop).not.toContain("createPulse");
  });
});
