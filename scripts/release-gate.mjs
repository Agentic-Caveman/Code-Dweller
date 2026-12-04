// Windows public-release gate. Every required phase is fail-closed: no cached
// test pass, missing executable, zero-match filter, ignored smoke, or stale
// installer can turn into a green release.
//
// bun run release:gate                       complete gate
// The expensive Flint corpus is optional for normal development; it is always
// required for the public release gate.
// bun run release:gate -- --list             show phases without executing
// bun run release:gate -- --dry-run          check prerequisites, print commands
// bun run release:gate -- --check            preflight plus compile/list smoke
import { spawn, spawnSync } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import {
  copyFileSync,
  existsSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { homedir, tmpdir } from "node:os";
import { basename, dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { checkUpdaterSignatureEnvelope } from "./lib/updater-release.mjs";

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const TAURI = join(ROOT, "src-tauri");
const BUILD_DIR = join(TAURI, "target", "release");
const BUNDLE_DIR = join(BUILD_DIR, "bundle");
const EXE = join(BUILD_DIR, "code-dweller.exe");
const CDP_SMOKE_EXE = join(BUILD_DIR, "code-dweller-cdp-smoke.exe");
const UI_SMOKE = join(ROOT, "scripts", "windows-release-ui-smoke.mjs");
const MSYS_SMOKE = join(ROOT, "scripts", "windows-release-msys-smoke.mjs");
const MSYS_SHIM_BUILD = join(ROOT, "scripts", "build-msys-shim.mjs");
const CURATED_GGUF_VERIFY = join(ROOT, "scripts", "verify-curated-gguf.mjs");
const PUBLISHED_LLAMA_VERIFY = join(ROOT, "scripts", "verify-published-llama-runtime.mjs");
const CURATED_INFERENCE_CERTIFY = join(ROOT, "scripts", "certify-curated-inference.mjs");
const REPORT = join(BUNDLE_DIR, "release-gate.json");
const args = new Set(process.argv.slice(2).filter((arg) => arg !== "--"));
const supported = new Set(["--help", "--list", "--dry-run", "--check"]);
const unknown = [...args].filter((arg) => !supported.has(arg));
if (unknown.length) {
  console.error(`Unrecognized release gate flag(s): ${unknown.join(", ")}`);
  process.exit(2);
}

const HEAVY_CASES = [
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
const phases = [
  ["preflight", "native Windows x64, clean Git revision, Bun/Rust prerequisites, release UI harness"],
  ["gguf", "Hugging Face live verification: 20 curated Explorer picks each have complete GGUF weight files"],
  ["llama", "match all five published runtime manifests against the verified release lock"],
  ["inference", "OPTIONAL full 20-model execution certification on a provisioned test host (not a release requirement)"],
  ["frontend", "bun run test (all bun:test and Vitest files)"],
  ["rust", "build pinned x64 MSYS shim and debug app runner; cargo test --locked --all-targets"],
  ["host", "discover then RUN Windows release smoke tests, reject zero/ignored/skipped"],
  ["msys", "run msys_compat unit, all six production shim, and stdio-capture tests"],
  ["heavy", "run all three heavyweight Flint differential acceptance banks against Git Bash"],
  ["installer", "bun run build:installer (includes release voice helper, frontend and Tauri packaging)"],
  ["binary", "launch compiled release EXE --cdw-build-info and verify baked commit/build id"],
  ["msys-smoke", "unbundled test-feature EXE: shim pin, containment enablement, fail-closed ad-hoc IPC refusal"],
  ["UI", "shipped EXE CDP refusal + unbundled test-feature EXE real WebView2/IPC smoke"],
  ["artifacts", "validate fresh Windows installer(s), hash EXE and installers, write provenance report"],
];
if (args.has("--help") || args.has("--list")) {
  console.log("Windows public-release gate; required stages:");
  for (const [key, explanation] of phases) console.log(`  ${key.padEnd(11)} ${explanation}`);
  console.log("Options: --list, --dry-run, --check, --help");
  console.log("Flint heavyweight corpus: optional for daily development, REQUIRED for a public-release PASS.");
  process.exit(0);
}

const truncate = (value, max = 96 * 1024) =>
  value.length > max ? value.slice(-max) : value;

async function run(label, command, commandArgs, options = {}) {
  const {
    capture = false, env = process.env, cwd = ROOT, announce = true,
    timeoutMs = 45 * 60_000,
  } = options;
  if (announce) console.log(`\n[release-gate] ${label}: ${command} ${commandArgs.join(" ")}`);
  let stdout = "";
  let stderr = "";
  const started = Date.now();
  const heartbeat = setInterval(() => {
    console.log(`[release-gate] ${label} still running (${Math.round((Date.now() - started) / 1000)}s)`);
  }, 30_000);
  let status;
  try {
    status = await new Promise((done, reject) => {
      const child = spawn(command, commandArgs, {
        cwd,
        env,
        stdio: ["ignore", "pipe", "pipe"],
        windowsHide: true,
        shell: false,
      });
      let timedOut = false;
      let forceTimer;
      const watchdog = setTimeout(() => {
        timedOut = true;
        // Never kill other users' Git/Cargo processes; only the subtree we
        // actually started for this release-gate phase.
        if (child.pid && process.platform === "win32") {
          spawnSync("taskkill", ["/PID", String(child.pid), "/T", "/F"], {
            windowsHide: true,
            timeout: 10_000,
            stdio: "ignore",
          });
        } else {
          child.kill("SIGKILL");
        }
        forceTimer = setTimeout(() => {
          // Even a failed Windows process-tree kill must not strand the
          // release gate forever. Close owned pipes, detach and report NO-GO.
          child.stdout.destroy();
          child.stderr.destroy();
          child.unref();
          reject(new Error(
            `${label} exceeded its ${timeoutMs}ms budget and did not exit after process-tree termination`,
          ));
        }, 15_000);
      }, timeoutMs);
      child.once("error", (error) => {
        clearTimeout(watchdog);
        clearTimeout(forceTimer);
        reject(error);
      });
      child.stdout.on("data", (chunk) => {
        const value = chunk.toString("utf8");
        stdout = truncate(stdout + value);
        if (!capture) process.stdout.write(value);
      });
      child.stderr.on("data", (chunk) => {
        const value = chunk.toString("utf8");
        stderr = truncate(stderr + value);
        if (!capture) process.stderr.write(value);
      });
      child.once("close", (code, signal) => {
        clearTimeout(watchdog);
        clearTimeout(forceTimer);
        done({ code, signal, timedOut });
      });
    });
  } finally {
    clearInterval(heartbeat);
  }
  if (status.timedOut || status.code !== 0 || status.signal) {
    if (capture) {
      process.stderr.write(truncate(stdout, 16000));
      process.stderr.write(truncate(stderr, 16000));
    }
    throw new Error(`${label} FAILED (exit=${status.code}, signal=${status.signal ?? "none"}, timedOut=${status.timedOut}, budget=${timeoutMs}ms)`);
  }
  return { stdout, stderr };
}

function assert(condition, message) {
  if (!condition) throw new Error(message);
}

function digest(path) {
  return createHash("sha256").update(readFileSync(path)).digest("hex");
}

function artifact(path) {
  const stat = statSync(path);
  return {
    path: relative(ROOT, path).replaceAll("\\", "/"),
    bytes: stat.size,
    sha256: digest(path),
  };
}

function gitStatusClean(porcelain) {
  // Untracked changes inside the release source tree affect shipped resources.
  // Do not silently build an uncommitted or partly integrated source tree.
  assert(
    porcelain.trim() === "",
    `release gate requires a clean committed tree; pending entries:\n${porcelain.slice(0, 8000)}`,
  );
}

async function preflight() {
  assert(process.platform === "win32" && process.arch === "x64", "release gate needs a native Windows x64 host");
  assert(existsSync(join(ROOT, "bun.lock")), "bun.lock is missing; lockfile is required");
  assert(existsSync(join(TAURI, "Cargo.lock")), "Cargo.lock is missing");
  const packageVersion = JSON.parse(readFileSync(join(ROOT, "package.json"), "utf8")).version;
  const tauriVersion = JSON.parse(readFileSync(join(TAURI, "tauri.conf.json"), "utf8")).version;
  assert(packageVersion === tauriVersion,
    `frontend/package version (${packageVersion}) differs from Tauri bundle version (${tauriVersion})`);
  assert(!process.env.CARGO_TARGET_DIR,
    "CARGO_TARGET_DIR override would put release artifacts outside the verified bundle directory");
  assert(!process.env.CARGO_BUILD_TARGET
    || process.env.CARGO_BUILD_TARGET === "x86_64-pc-windows-msvc",
  "release gate only supports native x86_64-pc-windows-msvc builds");
  assert(existsSync(UI_SMOKE), `mandatory packaged-app IPC harness missing: ${UI_SMOKE}`);
  assert(existsSync(MSYS_SMOKE), `mandatory packaged MSYS compatibility harness missing: ${MSYS_SMOKE}`);
  assert(existsSync(MSYS_SHIM_BUILD), `mandatory pinned MSYS shim build missing: ${MSYS_SHIM_BUILD}`);
  assert(existsSync(CURATED_GGUF_VERIFY), `mandatory curated GGUF check missing: ${CURATED_GGUF_VERIFY}`);
  assert(existsSync(PUBLISHED_LLAMA_VERIFY), `mandatory published llama.cpp check missing: ${PUBLISHED_LLAMA_VERIFY}`);
  assert(existsSync(CURATED_INFERENCE_CERTIFY), `real 20-model GGUF inference certification harness missing: ${CURATED_INFERENCE_CERTIFY}`);
  assert(existsSync(join(ROOT, "scripts", "run-tests.mjs")), "complete frontend test runner is missing");
  assert(!process.env.RUSTFLAGS && !process.env.CARGO_BUILD_RUSTFLAGS,
    "RUSTFLAGS/CARGO_BUILD_RUSTFLAGS must be unset for the public installer");
  const gitRoot = (await run("Git root", "git", ["rev-parse", "--show-toplevel"], { capture: true })).stdout.trim();
  assert(resolve(gitRoot).toLowerCase() === ROOT.toLowerCase(), `Git root mismatch: ${gitRoot}`);
  const commit = (await run("source revision", "git", ["rev-parse", "HEAD"], { capture: true })).stdout.trim();
  assert(/^[a-f0-9]{40}$/.test(commit), `invalid full source SHA: ${commit}`);
  const status = (await run("source cleanliness", "git", ["status", "--porcelain=v1", "--untracked-files=normal"], { capture: true })).stdout;
  gitStatusClean(status);
  for (const [tool, toolArgs] of [
    ["git", ["--version"]],
    ["bun", ["--version"]],
    ["cargo", ["--version"]],
    ["rustc", ["--version"]],
  ]) {
    const output = await run(`prerequisite ${tool}`, tool, toolArgs, { capture: true });
    assert(output.stdout.trim().length > 0, `${tool} returned no version`);
    console.log(`[release-gate] ${tool}: ${output.stdout.trim()}`);
  }
  const target = await run("Rust host target", "rustc", ["-vV"], { capture: true });
  assert(target.stdout.includes("host: x86_64-pc-windows-msvc"),
    "the release gate requires the native x86_64-pc-windows-msvc Rust host");
  const oracle = join(TAURI, "flint-oracle", "cases-v1.json");
  assert(existsSync(oracle), `release requires the internal Flint oracle corpus: ${oracle}`);
  // The three heavy tests return early if they cannot find Git Bash. Requiring
  // the exact executable they use prevents a fake green "0 assertions" pass.
  const bash = [
    "C:\\Program Files\\Git\\bin\\bash.exe",
    "C:\\Program Files\\Git\\usr\\bin\\bash.exe",
  ].find((candidate) => existsSync(candidate));
  assert(bash, "Git Bash not found in the paths used by the Flint differential harness");
  await run("reference Git Bash", bash, ["--version"], { capture: true });
  console.log(`[release-gate] verified clean source ${commit}`);
  return commit;
}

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

async function certifyCuratedInference() {
  // Users can recommend models far beyond the developer's hardware.
  // A full 20-model execution certificate is a valuable OPTIONAL deep test,
  // not a condition for shipping a legitimate curated GGUF repository.
  // When requested, the certificate itself remains all-or-nothing and never
  // passes through metadata inspection or a smaller substitute model.
  if (!Object.keys(process.env).some((key) => key.startsWith("CDW_CURATED_INFERENCE_"))) {
    console.log("[release-gate] 20-model deep inference: NOT RUN (optional; requires provisioned model weights)");
    return { status: "not-run", reason: "optional full-catalog inference certification was not requested" };
  }
  const manifest = process.env.CDW_CURATED_INFERENCE_MANIFEST;
  const runtimeRoot = process.env.CDW_CURATED_INFERENCE_RUNTIME_ROOT;
  const maxModelGiB = process.env.CDW_CURATED_INFERENCE_MAX_MODEL_GIB;
  const maxTotalHashGiB = process.env.CDW_CURATED_INFERENCE_MAX_TOTAL_HASH_GIB;
  const wallMinutes = process.env.CDW_CURATED_INFERENCE_WALL_MINUTES;
  assert(manifest && runtimeRoot && maxModelGiB && maxTotalHashGiB && wallMinutes,
    "Incomplete optional inference configuration. To request the full 20-model check, " +
    "Set CDW_CURATED_INFERENCE_MANIFEST, CDW_CURATED_INFERENCE_RUNTIME_ROOT, " +
    "CDW_CURATED_INFERENCE_MAX_MODEL_GIB, CDW_CURATED_INFERENCE_MAX_TOTAL_HASH_GIB, " +
    "CDW_CURATED_INFERENCE_WALL_MINUTES. See scripts/certify-curated-inference.mjs");
  for (const [key, value, limit] of [
    ["MAX_MODEL_GIB", maxModelGiB, 8192],
    ["MAX_TOTAL_HASH_GIB", maxTotalHashGiB, 65536],
    ["WALL_MINUTES", wallMinutes, 1440],
  ]) {
    assert(/^\d+$/.test(value) && Number(value) >= 1 && Number(value) <= limit,
      `CDW_CURATED_INFERENCE_${key} must be an integer from 1 to ${limit}`);
  }
  const candidate = mkdtempSync(join(tmpdir(), "cdw-gguf-cert-"));
  const reportPath = join(candidate, "inference-report.json");
  try {
    await run("actual llama.cpp inference across all 20 curated models", "bun",
      [CURATED_INFERENCE_CERTIFY, "--manifest", manifest, "--runtime-root", runtimeRoot,
        "--report", reportPath, "--max-model-gib", maxModelGiB,
        "--max-total-hash-gib", maxTotalHashGiB, "--max-wall-minutes", wallMinutes],
      { timeoutMs: (Number(wallMinutes) + 3) * 60_000 });
    assert(existsSync(reportPath), "inference certifier exited without writing a result");
    const cert = JSON.parse(readFileSync(reportPath, "utf8"));
    const picks = JSON.parse(readFileSync(join(TAURI, "resources", "recommended-models.json"), "utf8"));
    const lock = JSON.parse(readFileSync(join(TAURI, "resources", "llama-runtime-lock.json"), "utf8"));
    assert(cert.schemaVersion === 1 && cert.status === "PASS"
      && cert.runtime?.identitySha256 === lock.lanes?.cuda?.componentSha256
      && cert.runtime?.upstreamCommit === lock.lanes?.cuda?.upstreamCommit
      && Array.isArray(cert.failures) && cert.failures.length === 0
      && Array.isArray(cert.models) && cert.models.length === 20
      && picks.length === 20,
    "inference report lacks a verified complete 20-model success on the pinned runtime");
    for (const [i, model] of cert.models.entries()) {
      assert(model.id === picks[i].id && model.repo === picks[i].hf_repo
        && model.status === "PASS" && /^[a-f0-9]{40}$/i.test(model.revision)
        && model.evidence?.inference?.health === "ok"
        && model.evidence?.inference?.inventoryAliasVerified === true
        && model.evidence?.inference?.decodedTokens > 0
        && Array.isArray(model.evidence?.files) && model.evidence.files.length > 0,
      `NO-GO: curated model ${i + 1} has no proven real native inference`);
    }
    return {
      status: "passed",
      completedAt: cert.completedAt,
      runtimeSha256: cert.runtime.identitySha256,
      models: cert.models.map((model) => ({
        id: model.id, repo: model.repo, revision: model.revision,
        decodedTokens: model.evidence.inference.decodedTokens,
      })),
    };
  } finally {
    rmSync(candidate, { recursive: true, force: true, maxRetries: 4 });
  }
}

function installersNewerThan(started) {
  const packages = [];
  for (const folder of ["msi", "nsis"]) {
    const directory = join(BUNDLE_DIR, folder);
    if (!existsSync(directory)) continue;
    for (const entry of readdirSync(directory, { withFileTypes: true })) {
      if (!entry.isFile()) continue;
      if (!(folder === "msi" && entry.name.endsWith(".msi"))
        && !(folder === "nsis" && entry.name.toLowerCase().endsWith(".exe"))) continue;
      const file = join(directory, entry.name);
      if (statSync(file).mtimeMs >= started - 2000) packages.push(file);
    }
  }
  assert(packages.length > 0, "installer build succeeded but produced no fresh MSI/NSIS bundle");
  return packages;
}

async function verifyBuiltBinary(commit, buildId, started) {
  assert(existsSync(EXE), `release exe missing: ${EXE}`);
  const stat = statSync(EXE);
  assert(stat.size >= 100_000, `release exe implausibly small: ${stat.size}`);
  assert(stat.mtimeMs >= started - 2000, "release EXE is stale (not rebuilt in this run)");
  assert(readFileSync(EXE).subarray(0, 2).toString("ascii") === "MZ", "release exe is not a Windows PE");
  const temp = mkdtempSync(join(tmpdir(), "cdw-build-probe-"));
  try {
    const outputPath = join(temp, "build-info.json");
    await run("packaged executable provenance probe", EXE, ["--cdw-build-info", outputPath]);
    assert(existsSync(outputPath), "release EXE exited without writing build identity");
    const actual = JSON.parse(readFileSync(outputPath, "utf8"));
    assert(actual.commit === commit, `release exe commit differs from source HEAD: ${actual.commit}`);
    assert(actual.buildId === buildId, `release exe build id differs from current run: ${actual.buildId}`);
    assert(actual.cdpSmokeBuild === false,
      "public release executable was compiled with test-only CDP support");
    assert(actual.version === JSON.parse(readFileSync(join(ROOT, "package.json"), "utf8")).version,
      "release exe version differs from package.json");
    return actual;
  } finally {
    rmSync(temp, { recursive: true, force: true });
  }
}

async function main() {
  const commit = await preflight();
  if (args.has("--dry-run")) {
    for (const [key, description] of phases.slice(1)) console.log(`[DRY RUN] ${key}: ${description}`);
    console.log("[release-gate] prerequisites PASS; no tests or packaging executed");
    return;
  }
  const smoke = await discoverSmoke();
  await run("verify live MCC Explorer GGUF downloads", "bun", [CURATED_GGUF_VERIFY], { timeoutMs: 150_000 });
  if (args.has("--check")) {
    console.log(`[release-gate] preflight PASS; ${smoke.length} smoke tests compile and are discoverable (not run)`);
    console.log("[release-gate] the heavy Flint banks have only been preflight-checked, not executed");
    return;
  }
  // Fail public packaging while users would still install an old unsupported
  // backend. A tested CUDA-only candidate does not cover CPU/Vulkan/ROCm/SYCL.
  await run("verify published llama.cpp runtimes", "bun",
    [PUBLISHED_LLAMA_VERIFY], { timeoutMs: 150_000 });
  const curatedInference = await certifyCuratedInference();

  // Once a real release run starts, a previous green report cannot survive
  // a later failed release attempt and be confused with its result.
  if (existsSync(REPORT)) rmSync(REPORT);
  const buildId = randomUUID();
  const releaseEnv = {
    ...process.env,
    CODE_DWELLER_RELEASE_COMMIT: commit,
    CODE_DWELLER_RELEASE_BUILD_ID: buildId,
  };
  await run("complete frontend suite", "bun", ["run", "test"]);
  // The all-targets suite includes msys_compat tests. Build the exact
  // reproducible DLL before compiling that suite so its debug pin and the
  // dedicated MSYS phase below use the same bytes.
  await run("pinned MSYS compatibility shim build", "bun", ["run", "build:msys-shim"]);
  // Strict Windows tests launch the app alongside the test harness with
  // --cdw-runner. Cargo's binary test harness is not that executable.
  await run("debug app runner build", "cargo", ["build", "--locked", "--bin", "code-dweller"], { cwd: TAURI });
  await run("standard Rust suite", "cargo", ["test", "--locked", "--all-targets"], { cwd: TAURI });
  const executed = await executeSmoke(smoke);
  const msys = await verifyMsys();
  await verifyHeavyCases();
  const buildStarted = Date.now();
  await run("release installer build", "bun", ["run", "build:installer"], { env: releaseEnv });
  const builtInfo = await verifyBuiltBinary(commit, buildId, buildStarted);
  const shippedDigest = digest(EXE);
  // Ship the ordinary release binary ONLY. For WebView2 IPC acceptance, build
  // a second, unbundled executable with a compile-time test-only CDP feature.
  // An environment-only opt-in in the shipped binary would be a backdoor.
  const backup = join(BUILD_DIR, `.cdw-production-${buildId}.exe`);
  rmSync(CDP_SMOKE_EXE, { force: true });
  copyFileSync(EXE, backup);
  const home = homedir();
  const remaps = [...new Set([home, home.replaceAll("\\", "/")])]
    .map((prefix) => `--remap-path-prefix=${prefix}=/build-home`);
  const encodedFlags = [releaseEnv.CARGO_ENCODED_RUSTFLAGS, ...remaps].filter(Boolean).join("\x1f");
  try {
    await run("build unbundled CDP acceptance executable", "cargo",
      ["build", "--locked", "--offline", "--release", "--bin", "code-dweller",
        "--features", "tauri/custom-protocol,msys-compat-shim,release-cdp-smoke"],
      { cwd: TAURI, env: { ...releaseEnv, CARGO_ENCODED_RUSTFLAGS: encodedFlags } });
    copyFileSync(EXE, CDP_SMOKE_EXE);
  } finally {
    copyFileSync(backup, EXE);
    rmSync(backup, { force: true });
  }
  assert(digest(EXE) === shippedDigest, "test build changed the packaged production executable");
  let msysSmoke;
  try {
    const msysSmokeRun = await run("isolated release MSYS shim + fail-closed IPC smoke",
      "bun", [MSYS_SMOKE, "--exe", CDP_SMOKE_EXE, "--commit", commit, "--build-id", buildId], { env: releaseEnv });
    msysSmoke = JSON.parse(msysSmokeRun.stdout.trim().split(/\r?\n/).at(-1));
    const bundledShim = join(BUILD_DIR, "resources", "msys-shim", "cdw-msys-shim.dll");
    assert(existsSync(bundledShim), `packaged MSYS shim is missing: ${bundledShim}`);
    assert(msysSmoke.status === "PASS", "isolated release MSYS smoke did not report PASS");
    assert(msysSmoke.pinnedInExecutable === true && msysSmoke.containmentEnabled === true,
      "isolated release MSYS smoke did not confirm shim pinning and containment enablement");
    assert(msysSmoke.adHocRunCommand === "refused-before-spawn",
      "isolated release MSYS smoke did not confirm fail-closed ad-hoc execution refusal");
    assert(msysSmoke.shimSha256 === digest(bundledShim),
      `isolated release MSYS shim hash ${msysSmoke.shimSha256} != bundled ${digest(bundledShim)}`);
    await run("isolated release UI + actual Tauri IPC and production CDP denial",
      "bun", [UI_SMOKE, "--exe", CDP_SMOKE_EXE, "--production-exe", EXE,
        "--commit", commit, "--build-id", buildId], { env: releaseEnv });
  } finally {
    rmSync(CDP_SMOKE_EXE, { force: true });
  }
  assert(digest(EXE) === shippedDigest, "post-smoke production executable hash changed");
  const packages = installersNewerThan(buildStarted);
  const signedPackages = packages.map((file) => {
    const signaturePath = `${file}.sig`;
    assert(existsSync(signaturePath), `release installer has no updater signature: ${signaturePath}`);
    assert(statSync(signaturePath).mtimeMs >= buildStarted - 2000,
      `updater signature is stale: ${signaturePath}`);
    const signature = readFileSync(signaturePath, "utf8").trim();
    checkUpdaterSignatureEnvelope(signature, basename(file), JSON.parse(readFileSync(join(ROOT, "package.json"), "utf8")).version);
    return { installer: artifact(file), signature: artifact(signaturePath) };
  });

  // Guard source drift while the expensive build/tests were underway.
  const finalHead = (await run("post-build Git revision", "git", ["rev-parse", "HEAD"], { capture: true })).stdout.trim();
  assert(finalHead === commit, "Git HEAD moved during release gate");
  gitStatusClean((await run("post-build source cleanliness", "git",
    ["status", "--porcelain=v1", "--untracked-files=normal"], { capture: true })).stdout);
  const report = {
    gate: "windows-execution-runtime-v1",
    passed: true,
    cdpReleasePolicy: "production EXE refuses debugger; UI/MSYS IPC tests use separate unbundled, test-feature EXE",
    // A reliable runtime is necessary for launch but is not a substitute for
    // an installed-app human approval/agent-turn acceptance across fresh and
    // upgraded Windows profiles. Never report this technical gate as the
    // product's entire public-release signoff.
    publicLaunchApproved: false,
    remainingPublicAcceptance: [
      "installed MSI/NSIS: user-facing approval -> resumed agent native command -> output/diff",
      "three consecutive fresh-install and upgrade user-journey runs",
      "real optional integration and crash/recovery acceptance on supported release configurations",
    ],
    verifiedAt: new Date().toISOString(),
    commit,
    buildId,
    appVersion: builtInfo.version,
    windowsHostSmokeTests: executed,
    msysCompatibility: {
      unitTests: msys.unitTests,
      productionShimTests: msys.productionShimTests,
      stdioCapture: msys.stdioCapture,
      packagedSmoke: {
        status: "passed",
        shimSha256: msysSmoke.shimSha256,
        pinnedInExecutable: true,
        containmentEnabled: true,
        adHocRunCommand: msysSmoke.adHocRunCommand,
        containedShellExecution: msysSmoke.containedShellExecution,
      },
    },
    heavyweightFlintAcceptance: HEAVY_CASES.map((name) => ({ name, status: "passed" })),
    curatedModelInference: curatedInference,
    executable: artifact(EXE),
    installers: packages.map(artifact),
    signedUpdaterPackages: signedPackages,
  };
  writeFileSync(REPORT, JSON.stringify(report, null, 2) + "\n", { flag: "w" });
  console.log(`\n[release-gate] CORE RUNTIME PASS ${commit} build ${buildId}`);
  console.log("[release-gate] PUBLIC LAUNCH: NOT YET APPROVED; installed human-approval and upgrade acceptance remain.");
  console.log(`[release-gate] SHA256 provenance report: ${REPORT}`);
}

main().catch((error) => {
  console.error(`\n[release-gate] FAIL: ${error?.message ?? error}`);
  process.exitCode = 1;
});
