import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";

// Worker-surface authority contracts — the delegated-run surface must represent
// the authority ACTUALLY controlling execution, never a child-session setting
// that the backend ignores.
//
// Live acceptance failure this pins: the worker composer showed "Ask
// Permission" while agent_runs::run_turn derived Autonomous from the PARENT
// session and stamped it into the run's tool metadata. The pill read the run
// session's own (never-configured) autonomous state.

const appSource = readFileSync(join(import.meta.dir, "../src/App.tsx"), "utf8");
const chipSource = readFileSync(
  join(import.meta.dir, "../src/components/chat/PermissionsChip.tsx"),
  "utf8",
);
const contextSource = readFileSync(
  join(import.meta.dir, "../src/stores/workerAuthorityContext.ts"),
  "utf8",
);

describe("worker surface authority", () => {
  test("the subagent chat surface provides the parent session as the permission authority", () => {
    expect(appSource).toContain("WorkerAuthorityProvider");
    expect(appSource).toContain("parentSessionId: run.parentSessionId");
    expect(appSource).toContain("runLabel: run.displayName");
  });

  test("the permissions chip renders read-only (inherited) on a worker surface", () => {
    expect(chipSource).toContain("data-permissions-inherited=\"true\"");
    expect(chipSource).toContain("InheritedPermissionsChip");
    // The inherited branch never offers the editable mode options.
    expect(chipSource).toContain("SessionPermissionsChip");
  });

  test("the worker's reasoning is inherited at creation and owned by the run after it", () => {
    // Reasoning and permission posture are different contracts and this test
    // used to conflate them. Posture is derived from the PARENT on every turn,
    // so the chip must stay read-only (asserted above). Reasoning is seeded
    // onto the run's own session at spawn and read from that session
    // afterwards, so locking the control left the user unable to change a
    // value that is already stored on, and honored by, the run alone.
    expect(appSource).not.toContain("const inherited = useWorkerAuthority() !== null;");
    expect(appSource).not.toContain('data-reasoning-inherited="true"');
    // The reasoning picker is the ordinary editable control on every surface.
    expect(appSource).toContain("function ReasoningPicker(");
    expect(appSource).toContain('data-composer-reasoning-picker={role}');
    // Permission authority is still consumed — by the chip, not the picker.
    expect(chipSource).toContain("useWorkerAuthority");
  });

  test("the authority context names the parent session as the only authority", () => {
    expect(contextSource).toContain("parentSessionId");
    expect(contextSource).toContain("useWorkerAuthority");
  });
});
