// Shared native qualification, used by the full release gate and the non-packaging
// extended tier. Keep the release tests, discovery, arguments and fail-closed
// count checks here; no reduced development inventory is allowed in this path.
export const HEAVY_CASES = [
  "differential_oracle_language_semantics_meet_frozen_floors",
  "generalization_certificates_are_earned_by_differential",
  "shell_transformation_certificates_are_earned_by_differential",
];
const MSYS_UNIT_REQUIRED = [
  "tampered_source_shim_is_rejected_before_staging",
  "missing_source_shim_is_rejected_before_staging",
  "staged_shim_tampering_is_detected_before_injection",
  "native_process_passes_architecture_check",
  "wow64_target_is_rejected_before_injection",
  "shared_id_parser_accepts_other_runtime_identities",
  "shared_id_parser_rejects_unverifiable_blobs",
  "installed_git_runtime_namespace_matches_the_runtime_blob",
  "multiple_installed_runtimes_get_distinct_roots",
  "shim_artifact_does_not_embed_a_fixed_namespace",
];
const MSYS_PRODUCTION_REQUIRED = [
  "contained_production_msys_shim_same_workspace_workflow",
  "contained_production_msys_shim_same_workspace_workflow_without_trace",
  "contained_production_msys_shim_bash_git_environment",
  "contained_production_msys_shim_cross_workspace_user_shared_denial",
  "contained_production_msys_shim_cancellation_reaps_process_tree",
  "contained_production_msys_shim_concurrent_workspaces",
];
export function createNativeQualification({ run: runChild, assert, TAURI }) {
// Internal qualification must not depend on the developer-only Cargo config.
// Scope the opt-in to these native commands, including discovery and real-host
// runs. Do not mutate process.env or leak private-oracle mode into packaging.
const run = (label, command, args, options = {}) => runChild(label, command, args,
  command === "cargo"
    ? { ...options, env: { ...process.env, ...options.env, CODE_DWELLER_INTERNAL_FLINT_ORACLE: "1" } }
    : options);

async function discoverSmoke() {
  const result = await run(
    "compile/list Windows host smoke",
    "cargo",
    ["test", "--locked", "--lib", "windows_release_smoke_", "--", "--list"],
    { cwd: TAURI, capture: true },
  );
  const names = result.stdout.split(/\r?\n/)
    .map((line) => line.match(/^\s*([\w:]+windows_release_smoke_[\w]+): test\s*$/)?.[1])
    .filter(Boolean);
  assert(names.length >= 2, `only ${names.length} Windows host release smoke test(s) were discovered; at least 2 independent paths required`);
  assert(new Set(names).size === names.length, "duplicate Windows smoke test identities");
  // The previously broken windows permit path must be represented; a suite
  // composed only of easy generic tests is insufficient for this release.
  assert(names.some((name) => name.includes("assignment_based_execution_admission")),
    "missing main/worker assignment-based execution admission regression smoke");
  assert(names.some((name) => /(?:git|tls|credential|remote)/i.test(name)),
    "missing real Windows Git/remote/credential smoke test");
  console.log(`[release-gate] discovered ${names.length} host smoke cases:\n  ${names.join("\n  ")}`);
  return names;
}

async function executeSmoke(names) {
  const output = await run(
    "real Windows host smoke",
    "cargo",
    ["test", "--locked", "--lib", "windows_release_smoke_", "--", "--nocapture", "--test-threads=1"],
    {
      cwd: TAURI,
      capture: true,
      env: { ...process.env, CODE_DWELLER_RELEASE_REAL_HOST: "1" },
    },
  );
  const summary = [...output.stdout.matchAll(/test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored; (\d+) measured; (\d+) filtered out/g)].at(-1);
  assert(summary, "Rust smoke harness printed no test-result summary");
  const [, result, passed, failed, ignored] = summary;
  assert(result === "ok" && Number(passed) === names.length && Number(failed) === 0 && Number(ignored) === 0,
    `host smoke incomplete: discovered=${names.length}, passed=${passed}, failed=${failed}, ignored=${ignored}`);
  console.log(`[release-gate] Windows host smoke PASS: ${passed} run, 0 skipped/ignored`);
  return Number(passed);
}

function listedTests(output) {
  return output.split(/\r?\n/)
    .map((line) => line.match(/^\s*([\w:]+): test\s*$/)?.[1])
    .filter(Boolean);
}

function testSummary(output, label) {
  const summary = [...output.matchAll(
    /test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored; (\d+) measured; (\d+) filtered out/g,
  )].at(-1);
  assert(summary, `${label} harness printed no test-result summary`);
  return {
    result: summary[1],
    passed: Number(summary[2]),
    failed: Number(summary[3]),
    ignored: Number(summary[4]),
    filtered: Number(summary[6]),
  };
}

async function verifyMsys() {
  // The cross-workspace denial witness stages a native ACL probe. Build it
  // from source on every qualification, rather than relying on a developer cache.
  await run("MSYS section ACL probe build", "bun", ["run", "src-tauri/msys-shim/section-probe/build.ts"]);
  const unitListing = listedTests((await run(
    "discover MSYS compatibility unit tests",
    "cargo", ["test", "--locked", "--lib", "msys_compat", "--", "--list"],
    { cwd: TAURI, capture: true },
  )).stdout);
  assert(unitListing.length >= MSYS_UNIT_REQUIRED.length,
    `only ${unitListing.length} MSYS unit test(s) discovered; ${MSYS_UNIT_REQUIRED.length} required`);
  for (const name of MSYS_UNIT_REQUIRED) {
    assert(unitListing.some((test) => test.endsWith(`::${name}`)),
      `required MSYS unit test is absent: ${name}`);
  }
  const unit = testSummary((await run(
    "MSYS compatibility unit tests",
    "cargo", ["test", "--locked", "--lib", "msys_compat", "--", "--test-threads=1"],
    { cwd: TAURI, capture: true },
  )).stdout, "MSYS unit");
  assert(unit.result === "ok" && unit.passed === unitListing.length
    && unit.failed === 0 && unit.ignored === 0,
  `MSYS unit tests incomplete: discovered=${unitListing.length}, passed=${unit.passed}, ` +
    `failed=${unit.failed}, ignored=${unit.ignored}`);

  const productionListing = listedTests((await run(
    "discover production MSYS shim tests",
    "cargo", ["test", "--locked", "--features", "msys-compat-shim", "--lib",
      "contained_production_msys_shim_", "--", "--list"],
    { cwd: TAURI, capture: true },
  )).stdout);
  assert(productionListing.length === MSYS_PRODUCTION_REQUIRED.length,
    `production MSYS shim suite must expose exactly ${MSYS_PRODUCTION_REQUIRED.length} tests; ` +
      `discovered ${productionListing.length}`);
  for (const name of MSYS_PRODUCTION_REQUIRED) {
    assert(productionListing.some((test) => test.endsWith(`::${name}`)),
      `required production MSYS shim test is absent: ${name}`);
  }
  const production = testSummary((await run(
    "production MSYS shim integration tests",
    "cargo", ["test", "--locked", "--features", "msys-compat-shim", "--lib",
      "contained_production_msys_shim_", "--", "--ignored", "--nocapture", "--test-threads=1"],
    { cwd: TAURI, capture: true },
  )).stdout, "production MSYS shim");
  assert(production.result === "ok" && production.passed === MSYS_PRODUCTION_REQUIRED.length
    && production.failed === 0 && production.ignored === 0,
  `production MSYS shim tests incomplete: passed=${production.passed}, ` +
    `failed=${production.failed}, ignored=${production.ignored}`);

  const stdioFilter = "contained_child_stdio_capture_v1_gate";
  const stdioListing = listedTests((await run(
    "discover contained child stdio capture",
    "cargo", ["test", "--locked", "--features", "msys-compat-shim", "--lib",
      stdioFilter, "--", "--list"],
    { cwd: TAURI, capture: true },
  )).stdout);
  assert(stdioListing.length === 1 && stdioListing[0].endsWith(`::${stdioFilter}`),
    `contained child stdio capture test is absent or ambiguous: ${stdioListing.join(", ")}`);
  const stdio = testSummary((await run(
    "contained child stdio capture",
    "cargo", ["test", "--locked", "--features", "msys-compat-shim", "--lib",
      stdioFilter, "--", "--ignored", "--nocapture", "--test-threads=1"],
    { cwd: TAURI, capture: true },
  )).stdout, "contained child stdio capture");
  assert(stdio.result === "ok" && stdio.passed === 1 && stdio.failed === 0 && stdio.ignored === 0,
    `contained child stdio capture incomplete: passed=${stdio.passed}, ` +
      `failed=${stdio.failed}, ignored=${stdio.ignored}`);

  console.log(`[release-gate] MSYS compatibility PASS: ${unit.passed} unit, ` +
    `${production.passed} production shim, ${stdio.passed} stdio capture`);
  return {
    unitTests: unit.passed,
    productionShimTests: production.passed,
    stdioCapture: stdio.passed,
  };
}

async function verifyHeavyCases() {
  for (const name of HEAVY_CASES) {
    const listing = await run(`discover heavyweight Flint ${name}`, "cargo",
      ["test", "--locked", "--lib", "--features", "flint-heavy", name, "--", "--list"],
      { cwd: TAURI, capture: true });
    const matches = listing.stdout.split(/\r?\n/)
      .filter((line) => line.trim().endsWith(`::${name}: test`));
    assert(matches.length === 1,
      `heavy Flint acceptance ${name} is absent, disabled, or ambiguous (matches: ${matches.length})`);
    const result = await run(`heavyweight Flint acceptance ${name}`, "cargo",
      ["test", "--locked", "--lib", "--features", "flint-heavy", name, "--", "--nocapture", "--test-threads=1"],
      { cwd: TAURI, capture: true });
    const summary = [...result.stdout.matchAll(/test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored; (\d+) measured; (\d+) filtered out/g)].at(-1);
    assert(summary && summary[1] === "ok" && summary[2] === "1"
      && summary[3] === "0" && summary[4] === "0",
    `heavy acceptance skipped, ignored or failed: ${name}; summary: ${summary?.[0] ?? "missing"}`);
    console.log(`[release-gate] PASS heavy Flint: ${name}`);
  }
}

async function runNativeQualification(smoke) {
  // The all-targets suite includes msys_compat tests. Build the exact
  // reproducible DLL before compiling that suite so its debug pin and the
  // dedicated MSYS phase below use the same bytes.
  await run("pinned MSYS compatibility shim build", "bun", ["run", "build:msys-shim"]);
  // Strict Windows tests launch the app alongside the test harness with
  // --cdw-runner. Cargo's binary test harness is not that executable.
  await run("debug app runner build", "cargo", ["build", "--locked", "--bin", "code-dweller"], { cwd: TAURI });
  await run("standard Rust suite", "cargo", ["test", "--locked", "--all-targets"], { cwd: TAURI });
  const packageLink = testSummary((await run("privileged package file symlink rejection", "cargo",
    ["test", "--locked", "--lib", "--", "--ignored", "--exact", "plugin_packages::tests::rejects_package_file_symlink_escape", "--nocapture"],
    { cwd: TAURI, capture: true })).stdout, "package file symlink");
  assert(packageLink.result === "ok" && packageLink.passed === 1 && packageLink.failed === 0 && packageLink.ignored === 0,
    "mandatory Windows package file symlink witness did not execute");
  const executed = await executeSmoke(smoke);
  const msys = await verifyMsys();
  await verifyHeavyCases();
  return { executed, msys };
}
return { discoverSmoke, runNativeQualification, verifyHeavyCases, listedTests, testSummary };
}
