import { describe, expect, test } from "bun:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createNativeQualification, HEAVY_CASES } from "../scripts/lib/native-qualification.mjs";
import { quickNames, assertQuickInventory, assertQuickResult } from "../scripts/lib/development-verification.mjs";

const read = (path: string) => readFileSync(new URL(`../${path}`, import.meta.url), "utf8");
const manifest = JSON.parse(read("scripts/verification-dev-rust.json"));
const packageJson = JSON.parse(read("package.json"));
const summary = (passed: number, ignored = 0) => `test result: ok. ${passed} passed; 0 failed; ${ignored} ignored; 0 measured; 0 filtered out`;
const smoke = ["host::windows_release_smoke_assignment_based_execution_admission", "host::windows_release_smoke_git_https_tls"];
const unit = ["tampered_source_shim_is_rejected_before_staging", "missing_source_shim_is_rejected_before_staging", "staged_shim_tampering_is_detected_before_injection", "native_process_passes_architecture_check", "wow64_target_is_rejected_before_injection", "shared_id_parser_accepts_other_runtime_identities", "shared_id_parser_rejects_unverifiable_blobs", "installed_git_runtime_namespace_matches_the_runtime_blob", "multiple_installed_runtimes_get_distinct_roots", "shim_artifact_does_not_embed_a_fixed_namespace"].map(name => `msys_compat::tests::${name}`);
const production = ["same_workspace_workflow", "same_workspace_workflow_without_trace", "bash_git_environment", "cross_workspace_user_shared_denial", "cancellation_reaps_process_tree", "concurrent_workspaces"].map(name => `host::contained_production_msys_shim_${name}`);
const list = (names: string[]) => names.map(name => `${name}: test`).join("\n");
const requiredHeavy = ["differential_oracle_language_semantics_meet_frozen_floors", "generalization_certificates_are_earned_by_differential", "shell_transformation_certificates_are_earned_by_differential"];
function mockQualification(fault?: (label: string, stdout: string) => string, failedBuild = false) {
  const calls: { label: string; command: string; args: string[]; options: any }[] = [];
  const run = async (label: string, command: string, args: string[], options: any = {}) => {
    calls.push({ label, command, args, options });
    if (failedBuild && label === "MSYS section ACL probe build") throw Error("probe build failed");
    let stdout = "";
    if (label === "compile/list Windows host smoke") stdout = list(smoke);
    else if (label === "real Windows host smoke") stdout = summary(smoke.length);
    else if (label === "privileged package file symlink rejection") stdout = summary(1);
    else if (label === "discover MSYS compatibility unit tests") stdout = list(unit);
    else if (label === "MSYS compatibility unit tests") stdout = summary(unit.length);
    else if (label === "discover production MSYS shim tests") stdout = list(production);
    else if (label === "production MSYS shim integration tests") stdout = summary(production.length);
    else if (label === "discover contained child stdio capture") stdout = list(["host::contained_child_stdio_capture_v1_gate"]);
    else if (label === "contained child stdio capture") stdout = summary(1);
    else if (label.startsWith("discover heavyweight Flint ")) stdout = list([`flint::tests::${label.split(" ").at(-1)}`]);
    else if (label.startsWith("heavyweight Flint acceptance ")) stdout = summary(1);
    else if (!["pinned MSYS compatibility shim build", "debug app runner build", "standard Rust suite", "MSYS section ACL probe build"].includes(label)) throw Error(`unrecognized native phase ${label}`);
    return { stdout: fault ? fault(label, stdout) : stdout, stderr: "" };
  };
  return { calls, ...createNativeQualification({ run, assert, TAURI: "native-root" }) };
}

describe("verification tiers remain separate and fail closed", () => {
  test("development manifest is exact and excludes ignored entries", () => {
    const names = quickNames(manifest);
    expect(names.length).toBeGreaterThan(0);
    expect(() => assertQuickInventory(names, list(names), "")).not.toThrow();
    expect(() => assertQuickInventory(names, list(names.slice(1)), "")).toThrow();
    expect(() => assertQuickInventory(names, list([...names, names[0]]), "")).toThrow();
    expect(() => assertQuickInventory(names, list(names), list([names[0]]))).toThrow();
    expect(() => quickNames({ schemaVersion: 1, groups: [{ name: "bad", tests: [names[0], names[0]] }] })).toThrow();
    expect(() => quickNames({ schemaVersion: 1, groups: [{ name: "bad", tests: ["prefix"] }] })).toThrow();
  });
  test("development success must account for every execution by name", () => {
    const names = ["module::one", "module::two"];
    const output = `test module::one ... ok\ntest module::two ... ok\n${summary(2)}`;
    expect(() => assertQuickResult(names, output)).not.toThrow();
    expect(() => assertQuickResult(names, output.replace("module::two", "module::one"))).toThrow();
    expect(() => assertQuickResult(names, output.replace(summary(2), summary(1, 1)))).toThrow();
    expect(() => assertQuickResult(names, summary(2))).toThrow();
    expect(() => assertQuickResult(names, output + "\n" + summary(0))).toThrow();
  });
  test("public alias and CI retain the full public gate; release uses independent native qualification", () => {
    expect(packageJson.scripts["verify:pr"]).toBe(packageJson.scripts["verify:public"]);
    expect(packageJson.scripts["release:gate"]).toBe("bun scripts/release-gate.mjs");
    expect(read(".github/workflows/public-verification.yml")).toContain("run: bun run verify:public");
    const publicGate = read("scripts/verify-public.mjs");
    expect(publicGate).toContain('["test", "--locked", "--all-targets"]');
    expect(publicGate).toContain("rejects_package_file_symlink_escape");
    expect(publicGate).toContain("public_flint_differential_fixtures");
    const release = read("scripts/release-gate.mjs");
    const extended = read("scripts/verify-extended.mjs");
    for (const source of [release, extended]) {
      expect(source).toContain("await runNativeQualification(smoke)");
      expect(source).not.toContain("verification-dev-rust.json");
    }
    expect(release.indexOf("await runNativeQualification(smoke)")).toBeLessThan(release.indexOf('await run("release installer build"'));
    expect(extended).not.toContain("release-gate.json");
    expect(extended).not.toContain("build:installer");
  });
  test("shared qualification executes the complete preserved native sequence", async () => {
    const q = mockQualification();
    expect(HEAVY_CASES).toEqual(requiredHeavy);
    const names = await q.discoverSmoke();
    expect(await q.runNativeQualification(names)).toEqual({ executed: 2, msys: { unitTests: 10, productionShimTests: 6, stdioCapture: 1 } });
    expect(q.calls.map(c => c.label)).toEqual([
      "compile/list Windows host smoke", "pinned MSYS compatibility shim build", "debug app runner build", "standard Rust suite", "privileged package file symlink rejection", "real Windows host smoke", "MSYS section ACL probe build", "discover MSYS compatibility unit tests", "MSYS compatibility unit tests", "discover production MSYS shim tests", "production MSYS shim integration tests", "discover contained child stdio capture", "contained child stdio capture", ...requiredHeavy.flatMap(name => [`discover heavyweight Flint ${name}`, `heavyweight Flint acceptance ${name}`]),
    ]);
    expect(q.calls.find(c => c.label === "standard Rust suite")?.args).toEqual(["test", "--locked", "--all-targets"]);
    expect(q.calls.find(c => c.label === "real Windows host smoke")?.options.env.CODE_DWELLER_RELEASE_REAL_HOST).toBe("1");
    expect(q.calls.find(c => c.label === "privileged package file symlink rejection")?.args).toContain("--ignored");
    expect(q.calls.find(c => c.label === "production MSYS shim integration tests")?.args).toContain("msys-compat-shim");
    expect(q.calls.find(c => c.label === "MSYS section ACL probe build")?.args).toEqual(["run", "src-tauri/msys-shim/section-probe/build.ts"]);
    for (const name of requiredHeavy) expect(q.calls.find(c => c.label === `heavyweight Flint acceptance ${name}`)?.args).toContain("flint-heavy");
    for (const call of q.calls.filter(c => c.command === "cargo")) {
      expect(call.options.env.CODE_DWELLER_INTERNAL_FLINT_ORACLE).toBe("1");
    }
    for (const call of q.calls.filter(c => c.command !== "cargo")) {
      expect(call.options.env?.CODE_DWELLER_INTERNAL_FLINT_ORACLE).toBeUndefined();
    }
  });
  test("private Flint discovery and execution explicitly opt in even without local Cargo configuration", async () => {
    const original = process.env.CODE_DWELLER_INTERNAL_FLINT_ORACLE;
    try {
      for (const value of [undefined, "0"]) {
        if (value === undefined) delete process.env.CODE_DWELLER_INTERNAL_FLINT_ORACLE;
        else process.env.CODE_DWELLER_INTERNAL_FLINT_ORACLE = value;
        const q = mockQualification();
        await q.verifyHeavyCases();
        expect(q.calls.length).toBe(requiredHeavy.length * 2);
        for (const call of q.calls) {
          expect(call.options.env.CODE_DWELLER_INTERNAL_FLINT_ORACLE).toBe("1");
          expect(call.args).toContain("flint-heavy");
        }
        expect(process.env.CODE_DWELLER_INTERNAL_FLINT_ORACLE).toBe(value);
      }
      expect(read("scripts/verify-public.mjs")).toContain('CODE_DWELLER_INTERNAL_FLINT_ORACLE: "0"');
      expect(read("scripts/release-gate.mjs")).toContain('CODE_DWELLER_INTERNAL_FLINT_ORACLE: "0"');
    } finally {
      if (original === undefined) delete process.env.CODE_DWELLER_INTERNAL_FLINT_ORACLE;
      else process.env.CODE_DWELLER_INTERNAL_FLINT_ORACLE = original;
    }
  });
  test("a failed native section ACL probe build blocks qualification before MSYS tests", async () => {
    const q = mockQualification(undefined, true);
    await expect(q.runNativeQualification(await q.discoverSmoke())).rejects.toThrow("probe build failed");
    expect(q.calls.some(c => c.label === "production MSYS shim integration tests")).toBe(false);
  });
  test("missing or ignored mandatory native witnesses reject qualification", async () => {
    for (const target of ["privileged package file symlink rejection", "real Windows host smoke", "MSYS compatibility unit tests", "production MSYS shim integration tests", "contained child stdio capture", ...requiredHeavy.map(name => `heavyweight Flint acceptance ${name}`)]) {
      const q = mockQualification((label, stdout) => label === target ? summary(0, 1) : stdout);
      await expect(q.runNativeQualification(await q.discoverSmoke())).rejects.toThrow();
    }
    for (const target of ["compile/list Windows host smoke", "discover MSYS compatibility unit tests", "discover production MSYS shim tests", "discover contained child stdio capture", ...requiredHeavy.map(name => `discover heavyweight Flint ${name}`)]) {
      const q = mockQualification((label, stdout) => label === target ? "" : stdout);
      await expect((async () => q.runNativeQualification(await q.discoverSmoke()))()).rejects.toThrow();
    }
  });
});
