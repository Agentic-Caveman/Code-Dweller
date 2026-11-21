// Windows integration gate: real Vite HTTP reads against real Rust session commits.
import { spawnSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import assert from "node:assert/strict";
assert.equal(process.platform, "win32", "this regression exercises Windows replacement semantics");
const repo = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const out = resolve(repo, "src-tauri/target/session-persistence-tests/results");
mkdirSync(out, { recursive: true });
const env = { ...process.env, TMP: out, TEMP: out };
const build = spawnSync("cargo", ["test", "--manifest-path", "src-tauri/Cargo.toml", "--lib", "--no-run", "--message-format=json"], {
  cwd: repo, env, encoding: "utf8", timeout: 600_000, maxBuffer: 32 * 1024 * 1024, windowsHide: true,
});
writeFileSync(resolve(out, "build.jsonl"), build.stdout ?? "");
writeFileSync(resolve(out, "build.stderr.log"), build.stderr ?? "");
assert.equal(build.status, 0, `${build.error ?? ""}\n${(build.stderr ?? "").slice(-5000)}`);
const artifacts = build.stdout.split(/\r?\n/).filter(line => line.startsWith("{")).map(line => JSON.parse(line));
const exe = artifacts.findLast(value => value.reason === "compiler-artifact" && value.target.name === "code_dweller_lib" && value.profile.test && value.executable)?.executable;
assert.ok(exe);
function run(name, ignored, ordinal) {
  const args = ignored ? ["--exact", `sessions::session_persistence_tests::${name}`, "--ignored"] : ["sessions::session_persistence_tests"];
  args.push("--nocapture", "--test-threads=1");
  const test = spawnSync(exe, args, { cwd: repo, env, encoding: "utf8", timeout: 100_000, maxBuffer: 8 * 1024 * 1024, windowsHide: true });
  const output = `${test.stdout ?? ""}\n${test.stderr ?? ""}`;
  writeFileSync(resolve(out, `${name}-${ordinal}.log`), output);
  assert.equal(test.status, 0, `${test.error ?? ""}\n${output.slice(-5000)}`);
  const marker = "SESSION_PERSISTENCE_RESULT ";
  const records = output.split(/\r?\n/).filter(line => line.includes(marker)).map(line => JSON.parse(line.slice(line.indexOf(marker) + marker.length)));
  if (ignored) assert.equal(records.length, 1, "integration case must actually run");
  return records[0];
}
run("contracts", false, 0);
const results = [];
for (let ordinal = 1; ordinal <= 5; ordinal++) {
  const result = run("vite_fallback_and_checkpoint", true, ordinal);
  assert.equal(result.failure, null); assert.equal(result.after.disk.temps, 0);
  assert.equal(JSON.parse(result.done.slice(10)).reads, 120);
  const fallbacks = result.records.filter(record => record.api === "SetFileInformationByHandle(FileRenameInfoEx)");
  assert.ok(fallbacks.every(record => record.flags === 3 && record.nativeError === null));
  const summary = { ordinal, reads: 120, replacements: result.records.filter(record => record.nativeError === null).length, successfulPosixFallbacks: fallbacks.length };
  results.push(summary); console.log(JSON.stringify(summary));
}
assert.ok(results.some(result => result.successfulPosixFallbacks > 0), "zero failures alone does not verify fallback coverage");
run("vite_idle_control_and_checkpoint", true, 0);
const denied = run("vite_correlates_a_genuine_commit_failure", true, 0);
const logs = denied.finalView.logs;
assert.equal(logs["session-persistence-failures.jsonl"][0].attemptId, logs["vite-session-persistence-failures.jsonl"][0].attemptId);
writeFileSync(resolve(out, "summary.json"), JSON.stringify(results, null, 2));
console.log("Replacement contracts, five Vite runs, idle control, and failure diagnostics passed.");
