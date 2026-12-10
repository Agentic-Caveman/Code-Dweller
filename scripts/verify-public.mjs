// Public, unsigned verification. This is not the internal production release gate.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync } from "node:fs";
import { delimiter, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const tauri = join(root, "src-tauri");
const args = process.argv.slice(2).filter(arg => arg !== "--");
assert(args.length <= 1 && args.every(arg => arg === "--ipc" || arg === "--help"),
  "Usage: bun run verify:public [--ipc]");
if (args.includes("--help")) {
  console.log("bun run verify:public       frontend, native build/tests, public Flint differential fixtures\n" +
    "bun run verify:public --ipc   build separate unsigned release-profile binaries and run actual WebView2 IPC acceptance\n" +
    "Neither command constitutes production release certification.");
  process.exit(0);
}
assert(process.platform === "win32" && process.arch === "x64", "Public verification requires Windows x64");
const env = { ...process.env, CODE_DWELLER_INTERNAL_FLINT_ORACLE: "0" };
// Never inherit release credentials, identities or target overrides into public verification.
for (const key of Object.keys(env)) {
  if (/^(TAURI_SIGNING_PRIVATE_KEY|TAURI_SIGNING_PRIVATE_KEY_PASSWORD|CODE_DWELLER_RELEASE_COMMIT|CODE_DWELLER_RELEASE_BUILD_ID|CARGO_TARGET_DIR|CARGO_BUILD_TARGET|CODE_DWELLER_TEST_SANDBOX_ROOT|CODE_DWELLER_APP_DATA_ROOT)$/i.test(key)) delete env[key];
}
function run(command, argv, { cwd = root, extraEnv = {}, capture = false } = {}) {
  console.log(`\n[public-verification] ${command} ${argv.join(" ")}`);
  const result = spawnSync(command, argv, {
    cwd, env: { ...env, ...extraEnv }, shell: false, windowsHide: true,
    stdio: capture ? ["ignore", "pipe", "pipe"] : "inherit", encoding: "utf8",
  });
  if (result.error) throw result.error;
  if (capture) { process.stdout.write(result.stdout ?? ""); process.stderr.write(result.stderr ?? ""); }
  assert.equal(result.status, 0, `${command} ${argv.join(" ")} failed (${result.status}, ${result.signal ?? "no signal"})`);
  return result.stdout ?? "";
}
const bun = process.execPath;
const host = run("rustc", ["-vV"], { capture: true });
assert(host.includes("host: x86_64-pc-windows-msvc"), "Native MSVC Rust toolchain required");
const bash = ["C:\\Program Files\\Git\\bin\\bash.exe", "C:\\Program Files\\Git\\usr\\bin\\bash.exe"].find(existsSync);
assert(bash, "Git for Windows Bash required");
run(bash, ["--version"]);
run(bun, ["install", "--frozen-lockfile"]);
if (!args.includes("--ipc")) {
  run(bun, ["run", "test"]);
  run(bun, ["run", "build"]);
  run(bun, ["run", "build:msys-shim"]);
  run("cargo", ["build", "--locked", "--bin", "code-dweller"], { cwd: tauri });
  // A clean elevated Windows machine is required for the real dedicated-user
  // tests. Never use or alter the developer's existing installation.
  const artifactRoot = join(dirname(root), "code-dweller-dev-artifacts");
  mkdirSync(artifactRoot, { recursive: true });
  const fixture = realpathSync(mkdtempSync(join(artifactRoot, "cd-public-verification-")));
  const temp = join(fixture, "temp");
  mkdirSync(temp);
  const extraEnv = { CODE_DWELLER_TEST_SANDBOX_ROOT: fixture,
    CODE_DWELLER_APP_DATA_ROOT: fixture, TEMP: temp, TMP: temp };
  const provision = "sandbox_account::tests::public_verification_provision_isolated_sandbox";
  const cleanup = "sandbox_account::tests::public_verification_cleanup_isolated_sandbox";
  // Keep Cargo's target set stable so the filtered phases reuse the same test binaries.
  const nativeTests = ["test", "--locked", "--all-targets"];
  const lifecycle = (test) => {
    const output = run("cargo", [...nativeTests, "--", "--ignored", "--exact", test, "--nocapture"],
      { cwd: tauri, extraEnv, capture: true });
    assert(/test result: ok\. 1 passed; 0 failed;/.test(output), "Sandbox lifecycle operation did not execute");
  };
  const rg = spawnSync("rg", ["--version"], { env, encoding: "utf8", windowsHide: true });
  if (rg.status !== 0) {
    const tooling = join(fixture, "tooling");
    run("cargo", ["install", "ripgrep", "--version", "14.1.1", "--locked", "--root", tooling]);
    const pathKey = Object.keys(env).find((key) => key.toLowerCase() === "path") ?? "PATH";
    extraEnv[pathKey] = join(tooling, "bin") + delimiter + (env[pathKey] ?? "");
  }
  run("rg", ["--version"], { extraEnv });
  console.log("Disposable public verification root:", fixture);
  lifecycle(provision);
  try {
    run("cargo", nativeTests, { cwd: tauri, extraEnv });
    // Windows file symlinks need privilege; this mandatory witness must actually run.
    lifecycle("plugin_packages::tests::rejects_package_file_symlink_escape");
    const differential = run("cargo", [...nativeTests, "--", "--ignored", "--exact", "flint::executor::tests::public_flint_differential_fixtures", "--nocapture"], { cwd: tauri, extraEnv, capture: true });
    const fixtures = JSON.parse(readFileSync(join(tauri, "flint-public-fixtures", "differential-v1.json"), "utf8"));
    assert(differential.includes(`public Flint differential fixtures: ${fixtures.length}/${fixtures.length} passed`), "No complete public differential result");
    assert(/test result: ok\. 1 passed; 0 failed;/.test(differential), "Public differential test did not execute exactly once");
  } finally {
    // SID-verified cleanup revokes owned ACLs before deleting the account.
    // Keep the disposable directory for evidence, including on failure.
    lifecycle(cleanup);
  }
  console.log("PUBLIC VERIFICATION PASS (not production release certification)");
} else {
  // Keep the test-only binary away from normal release artifacts and never sign it.
  // Require clean source at entry so baked identity describes the actual inputs.
  const status = run("git", ["status", "--porcelain"], { capture: true });
  assert(!status.trim(), "IPC verification requires a clean committed checkout");
  const commit = run("git", ["rev-parse", "HEAD"], { capture: true }).trim();
  const buildId = `public-ipc-${randomUUID()}`;
  const target = join(tauri, "target", "public-ipc");
  const release = join(target, "release");
  const extraEnv = { CODE_DWELLER_RELEASE_COMMIT: commit, CODE_DWELLER_RELEASE_BUILD_ID: buildId, CARGO_TARGET_DIR: target };
  run(bun, ["run", "build:msys-shim"]);
  run(bun, ["run", "build:voice-runtime"]);
  run(bun, ["run", "build"]);
  run("cargo", ["build", "--locked", "--release", "--bin", "code-dweller", "--features", "tauri/custom-protocol,msys-compat-shim"], { cwd: tauri, extraEnv });
  // Preserve the ordinary binary before recompiling the same target with CDP.
  const ordinaryDir = join(release, "ordinary");
  mkdirSync(ordinaryDir, { recursive: true });
  const production = join(ordinaryDir, "code-dweller.exe");
  const executable = join(release, "code-dweller.exe");
  copyFileSync(executable, production);
  run("cargo", ["build", "--locked", "--release", "--bin", "code-dweller", "--features", "tauri/custom-protocol,msys-compat-shim,release-cdp-smoke"], { cwd: tauri, extraEnv });
  const smoke = join(release, "code-dweller-cdp-smoke.exe");
  copyFileSync(executable, smoke);
  // Restore ordinary binary at its original path even if the smoke fails.
  copyFileSync(production, executable);
  run(bun, ["scripts/windows-release-ui-smoke.mjs", "--exe", smoke, "--production-exe", executable, "--commit", commit, "--build-id", buildId]);
  console.log("PUBLIC IPC VERIFICATION PASS (unsigned test binaries; not production release certification)");
}
