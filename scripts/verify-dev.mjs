// Fast local developer gate. Never used to certify a PR or release.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { quickNames, assertQuickInventory, assertQuickResult } from "./lib/development-verification.mjs";
const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const tauri = join(root, "src-tauri");
const manifest = JSON.parse(readFileSync(join(root, "scripts", "verification-dev-rust.json"), "utf8"));
const names = quickNames(manifest);
const args = process.argv.slice(2).filter(arg => arg !== "--");
assert(args.length <= 1 && args.every(arg => arg === "--list" || arg === "--help"), "Usage: bun run verify:dev [--list]");
if (args.length) {
  console.log(`Development verification: full frontend tests + ${names.length} exact native regression witnesses (not PR/release certification).`);
  if (args[0] === "--list") for (const group of manifest.groups) console.log(`${group.name}:\n  ${group.tests.join("\n  ")}`);
  process.exit(0);
}
assert(process.platform === "win32" && process.arch === "x64", "Development verification requires Windows x64");
const env = { ...process.env };
// Do not inherit libtest execution overrides or request real-host smoke.
for (const key of Object.keys(env)) if (/^(RUST_TEST_THREADS|RUST_TEST_NOCAPTURE|RUSTC_BOOTSTRAP|CODE_DWELLER_RELEASE_REAL_HOST)$/i.test(key)) delete env[key];
function run(command, argv, { cwd = root, capture = false } = {}) {
  console.log(`\n[development] ${command} ${argv.length > 10 ? argv.slice(0, 6).join(" ") + " (exact manifest)" : argv.join(" ")}`);
  const result = spawnSync(command, argv, { cwd, env, shell: false, windowsHide: true, encoding: "utf8", maxBuffer: 16 * 1024 * 1024, stdio: capture ? ["ignore", "pipe", "pipe"] : "inherit" });
  if (result.error) throw result.error;
  if (capture) { process.stdout.write(result.stdout ?? ""); process.stderr.write(result.stderr ?? ""); }
  assert.equal(result.status, 0, `${command} failed (${result.status}, ${result.signal ?? "no signal"})`);
  return result.stdout ?? "";
}
const host = run("rustc", ["-vV"], { capture: true });
assert(host.includes("host: x86_64-pc-windows-msvc"), "Native MSVC Rust toolchain required");
const native = ["test", "--locked", "--lib", "--", "--exact", ...names];
const listing = run("cargo", [...native, "--list", "--format", "terse"], { cwd: tauri, capture: true });
const ignored = run("cargo", [...native, "--list", "--ignored", "--format", "terse"], { cwd: tauri, capture: true });
assertQuickInventory(names, listing, ignored);
run(process.execPath, ["run", "test"]);
assertQuickResult(names, run("cargo", [...native, "--format", "pretty"], { cwd: tauri, capture: true }));
console.log(`DEVELOPMENT VERIFICATION PASS: full frontend + ${names.length} selected Rust tests. Full PR/extended/release gates not executed.`);
