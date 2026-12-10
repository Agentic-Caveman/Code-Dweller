// Internal extended native qualification. No packaging, signing, or release report.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { createNativeQualification } from "./lib/native-qualification.mjs";
const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const tauri = join(root, "src-tauri");
const args = process.argv.slice(2).filter(arg => arg !== "--");
assert(args.length <= 1 && args.every(arg => arg === "--list" || arg === "--help"), "Usage: bun run verify:extended [--list]");
if (args.length) {
  console.log("Internal extended qualification (prepared Windows test host): locked frontend install/test/build; pinned shim and debug runner; full Rust all-targets suite; mandatory privileged file symlink; real Windows host smoke; MSYS section ACL probe build, units/six production tests/stdio; three private Flint banks; public differential subset. No installer or release approval.");
  process.exit(0);
}
assert(process.platform === "win32" && process.arch === "x64", "Extended qualification requires Windows x64");
assert(existsSync(join(tauri, "flint-oracle", "cases-v1.json")), "Extended qualification requires the internal Flint oracle corpus; public contributors use verify:pr");
assert(!process.env.CARGO_TARGET_DIR && (!process.env.CARGO_BUILD_TARGET || process.env.CARGO_BUILD_TARGET === "x86_64-pc-windows-msvc"), "Use the native Cargo build layout");
for (const file of ["src-tauri/msys-shim/section-probe/build.ts", "src-tauri/msys-shim/section-probe/section_probe.cpp"]) {
  assert(existsSync(join(root, file)), `Mandatory MSYS section ACL probe input missing: ${file}`);
}
const bash = ["C:\\Program Files\\Git\\bin\\bash.exe", "C:\\Program Files\\Git\\usr\\bin\\bash.exe"].find(existsSync);
assert(bash, "Git for Windows Bash is required for Flint qualification");
const env = { ...process.env, CODE_DWELLER_INTERNAL_FLINT_ORACLE: "1" };
for (const key of Object.keys(env)) if (/^(TAURI_SIGNING_PRIVATE_KEY|TAURI_SIGNING_PRIVATE_KEY_PASSWORD|CODE_DWELLER_RELEASE_COMMIT|CODE_DWELLER_RELEASE_BUILD_ID|CODE_DWELLER_RELEASE_REAL_HOST|RUSTC_BOOTSTRAP)$/i.test(key)) delete env[key];
async function run(label, command, argv, { cwd = root, capture = false, env: extraEnv = {} } = {}) {
  console.log(`\n[extended] ${label}: ${command} ${argv.join(" ")}`);
  // Shared qualification helpers explicitly enable the real-host witness. Keep
  // the internal corpus enabled and strip credentials even in that phase.
  const childEnv = { ...env };
  if (extraEnv.CODE_DWELLER_RELEASE_REAL_HOST === "1") childEnv.CODE_DWELLER_RELEASE_REAL_HOST = "1";
  const result = spawnSync(command, argv, { cwd, env: childEnv, shell: false, windowsHide: true, encoding: "utf8", maxBuffer: 64 * 1024 * 1024, stdio: capture ? ["ignore", "pipe", "pipe"] : "inherit" });
  if (result.error) throw result.error;
  if (capture) { process.stdout.write(result.stdout ?? ""); process.stderr.write(result.stderr ?? ""); }
  assert.equal(result.status, 0, `${label} failed (${result.status}, ${result.signal ?? "no signal"})`);
  return { stdout: result.stdout ?? "", stderr: result.stderr ?? "" };
}
const { discoverSmoke, runNativeQualification, testSummary } = createNativeQualification({ run, assert, TAURI: tauri });
const host = await run("native Rust host", "rustc", ["-vV"], { capture: true });
assert(host.stdout.includes("host: x86_64-pc-windows-msvc"), "Native MSVC Rust toolchain required");
await run("reference Git Bash", bash, ["--version"]);
await run("locked frontend install", "bun", ["install", "--frozen-lockfile"]);
const smoke = await discoverSmoke();
await run("complete frontend suite", "bun", ["run", "test"]);
await run("production frontend build", "bun", ["run", "build"]);
await runNativeQualification(smoke);
const differential = await run("public Flint differential subset", "cargo", ["test", "--locked", "--lib", "--", "--ignored", "--exact", "flint::executor::tests::public_flint_differential_fixtures", "--nocapture"], { cwd: tauri, capture: true });
const fixtures = JSON.parse(readFileSync(join(tauri, "flint-public-fixtures", "differential-v1.json"), "utf8"));
const summary = testSummary(differential.stdout, "public Flint differential");
assert(summary.result === "ok" && summary.passed === 1 && summary.failed === 0 && summary.ignored === 0 && differential.stdout.includes(`public Flint differential fixtures: ${fixtures.length}/${fixtures.length} passed`), "public Flint differential qualification incomplete");
console.log("EXTENDED QUALIFICATION PASS (no packaged-app/installer or production release certification)");
