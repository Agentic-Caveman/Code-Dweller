import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

function source(path: string): string {
  return readFileSync(resolve(import.meta.dir, "..", path), "utf8");
}

describe("Containment is a real setting, separate from workspace isolation", () => {
  const app = source("App.tsx");
  const containment = source("components/ContainmentSetting.tsx");
  const shell = source("components/IntegratedShellSetting.tsx");
  const isolation = source("components/WorkspaceIsolationControls.tsx");

  test("the Settings surface exposes Containment as its own section", () => {
    expect(app).toContain('  | "containment"');
    expect(app).toContain('{ id: "containment", label: "Containment", icon: Lock }');
    expect(app).toContain('{activeSection === "containment" && <ContainmentSettingsCard />}');
  });

  test("containment never renames or replaces workspace isolation", () => {
    // Isolation still owns its two placement controls.
    expect(isolation).toContain("isolateMainAgent");
    expect(isolation).toContain("isolateMutatingSubagents");
    // Containment is a distinct control with its own durable setting.
    expect(containment).toContain('data-containment-control="restricted-execution"');
    expect(containment).toContain("not the workspace isolation setting");
    // The rendered control itself never reads or writes isolation state.
    const body = containment.slice(containment.indexOf("export function ContainmentSetting"));
    expect(body).not.toContain("isolateMainAgent");
    expect(body).not.toContain("isolateMutatingSubagents");
    expect(body).not.toContain("isolate-main");
    expect(body).not.toContain("isolate-subagents");
  });

  test("all four isolation/containment combinations stay independently selectable", () => {
    // Isolation: main direct vs managed Main worktree.
    expect(app).toContain("isolateMainAgent");
    // Containment: on/off, its own toggle and its own IPC.
    expect(app).toContain("containmentGetState");
    expect(app).toContain("containmentSetEnabled");
    expect(containment).toContain("onChange(event.currentTarget.checked)");
  });

  test("shell dropdowns stay compact and stale-record maintenance has no manual control", () => {
    expect(shell).toContain('className="w-[200px] max-w-full self-start"');
    expect(shell).toContain('className="mt-2 w-[280px] max-w-full"');
    expect(app).not.toContain("Recheck stale command records");
    expect(app).not.toContain("executionRecoveryRecheck");
  });

  test("the backend keeps the two settings in separate durable records", () => {
    const backend = readFileSync(
      resolve(import.meta.dir, "..", "..", "src-tauri", "src", "execution_containment.rs"),
      "utf8",
    );
    expect(backend).toContain('const CONTAINMENT_SETTINGS_FILE: &str = "execution-containment-settings.json"');
    expect(backend).toContain("pub const CONTAINMENT_UNAVAILABLE: &str = \"containment_unavailable\"");
    expect(backend).not.toContain("isolate_main_agent");
  });
});
