// Real release-profile executable with test-only CDP enabled: contained MSYS
// compatibility smoke. This acceptance variant is never bundled for users.
//
// Drives the packaged WebView2 app over its own Tauri IPC (no Vite mock, no
// injected DLL, no diagnostic shell wrapper), enables the production
// dedicated-user containment, and proves the shipped binary carries the
// pinned `resources/msys-shim/cdw-msys-shim.dll` exactly as an installed copy
// does.
//
// Contained shell execution itself cannot be reached from raw IPC: `run_command`
// requires backend-only execution authority minted by a real agent turn, so an
// ad-hoc `tools_execute_call` is refused fail-closed. This smoke asserts that
// refusal (never a spawn) and leaves Bun/Node/Git contained execution to the
// `flint_windows_release_smoke` production launch tests.
//
// Usage:
//   bun scripts/windows-release-msys-smoke.mjs --exe <release-exe> \
//     --commit <full-git-sha> --build-id <id>
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { attachToPage, waitForEndpoint } from "./lib/cdp.mjs";

const options = new Map();
for (let i = 2; i < process.argv.length; i += 2) {
  const key = process.argv[i];
  const value = process.argv[i + 1];
  if (!["--exe", "--commit", "--build-id"].includes(key) || !value || options.has(key)) {
    throw new Error(
      "Usage: bun scripts/windows-release-msys-smoke.mjs --exe <release-exe> --commit <full-git-sha> --build-id <id>",
    );
  }
  options.set(key, value);
}
if (options.size !== 3 || !/^[0-9a-f]{40}$/i.test(options.get("--commit") ?? "")) {
  throw new Error("release MSYS smoke requires an executable, a full 40-digit commit and a build ID");
}
const exe = path.resolve(options.get("--exe"));
const expectedCommit = options.get("--commit");
const expectedBuildId = options.get("--build-id");
const root = fs.mkdtempSync(path.join(os.tmpdir(), "cdw-release-msys-"));
const workspace = path.join(root, "repo");
const timeoutMs = 90_000;
let child;
let page;
let exit = null;
let stderrTail = "";

function canonicalState() {
  const home = process.env.USERPROFILE;
  if (!home) throw new Error("USERPROFILE is unavailable");
  const source = path.join(home, ".codedweller");
  for (const name of ["installation-id", "sandbox-account.json", "sandbox-account-credential.dpapi"]) {
    if (!fs.existsSync(path.join(source, name))) {
      throw new Error(`canonical sandbox launch state is missing ${path.join(source, name)}`);
    }
  }
  return source;
}

function prepareWorkspace() {
  const source = canonicalState();
  for (const name of ["installation-id", "sandbox-account.json", "sandbox-account-credential.dpapi"]) {
    fs.copyFileSync(path.join(source, name), path.join(root, name));
  }
  fs.mkdirSync(workspace, { recursive: true });
  const git = (args) => {
    const result = spawnSync("git", args, { cwd: workspace, encoding: "utf8" });
    if (result.error || result.status !== 0) {
      throw new Error(`fixture git ${args.join(" ")} failed: ${result.error?.message ?? result.stderr}`);
    }
  };
  git(["init", "--initial-branch", "main"]);
  git(["config", "user.name", "Release MSYS smoke"]);
  git(["config", "user.email", "release-msys@example.invalid"]);
  git(["config", "commit.gpgsign", "false"]);
  fs.writeFileSync(path.join(workspace, "README.md"), "release msys smoke\n");
  git(["add", "README.md"]);
}

async function unusedPort() {
  const server = net.createServer();
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  const address = server.address();
  const port = typeof address === "object" ? address?.port : null;
  await new Promise((resolve, reject) =>
    server.close((error) => (error ? reject(error) : resolve())),
  );
  if (!port) throw new Error("could not allocate a fresh WebView2 CDP port");
  return port;
}

function stopApp() {
  if (!child || !child.pid) return;
  spawnSync("taskkill", ["/PID", String(child.pid), "/T", "/F"], {
    windowsHide: true,
    stdio: "ignore",
    timeout: 8_000,
  });
}

async function invoke(expression) {
  return page.evaluate(`(async () => { const invoke = window.__TAURI_INTERNALS__.invoke; ${expression} })()`);
}

async function approveAndAwait(slot, invokeExpression, deadlineMs = 45_000) {
  const deadline = Date.now() + deadlineMs;
  while (Date.now() < deadline) {
    const state = await invoke(`const s = await invoke("permission_get_state", { sessionId: ${JSON.stringify(slot)} });
      return { pending: s.pending || [], done: window.__cdwRun.result !== null || window.__cdwRun.failure !== null };`);
    if (state.done) return;
    const pending = state.pending.find((item) => item.sessionId === slot);
    if (pending) {
      const approval = await invoke(`return invoke("permission_respond", { response: {
        requestId: ${JSON.stringify(pending.requestId)}, sessionId: ${JSON.stringify(slot)}, decision: "allow" } });`);
      assert.ok(approval?.success && !approval?.degraded,
        `release permission broker rejected approval: ${JSON.stringify(approval)}`);
      continue;
    }
    await Bun.sleep(150);
  }
  throw new Error(`timed out waiting for the contained run to finish: ${invokeExpression}`);
}

async function runCommand(sessionId, command, cwd) {
  const callId = randomUUID();
  await page.evaluate(`(() => {
    const invoke = window.__TAURI_INTERNALS__.invoke;
    window.__cdwRun = { result: null, failure: null };
    invoke("tools_execute_call", { request: {
      call: { id: ${JSON.stringify(callId)}, name: "run_command", source: "native",
        arguments: { command: ${JSON.stringify(command)}, cwd: ${JSON.stringify(cwd)}, runtime: "flint", activityTitle: "Checking shell admission", agentIntent: "Exercise the disposable shell admission fixture." } },
      metadata: { sessionId: ${JSON.stringify(sessionId)}, hostMessageId: "release-msys-${callId}",
        requestId: ${JSON.stringify(callId)}, toolCallId: ${JSON.stringify(callId)} },
    } }).then(
      (result) => { window.__cdwRun.result = result; },
      (error) => { window.__cdwRun.failure = String(error?.message ?? error); },
    );
  })()`);
  await approveAndAwait(sessionId, command);
  const outcome = await invoke(`return { result: window.__cdwRun.result, failure: window.__cdwRun.failure };`);
  return outcome;
}

async function run() {
  assert.equal(process.platform, "win32", "release MSYS smoke requires Windows");
  assert.ok(fs.statSync(exe).isFile(), `release executable not found: ${exe}`);
  assert.ok(path.basename(exe).toLowerCase() === "code-dweller-cdp-smoke.exe");
  assert.ok(fs.existsSync(path.join(path.dirname(exe), "resources/msys-shim/cdw-msys-shim.dll")),
    "release layout is missing resources/msys-shim/cdw-msys-shim.dll next to the executable");
  prepareWorkspace();

  const port = await unusedPort();
  const endpoint = `http://127.0.0.1:${port}`;
  child = spawn(exe, [], {
    cwd: path.dirname(exe),
    windowsHide: true,
    stdio: ["ignore", "pipe", "pipe"],
    env: {
      ...process.env,
      CODE_DWELLER_APP_DATA_ROOT: root,
      CODE_DWELLER_SOURCE_ROOT: root,
      CODE_DWELLER_RELEASE_CDP_SMOKE: "1",
      CODE_DWELLER_DISPOSABLE_TEST_ROOT: root,
      WEBVIEW2_USER_DATA_FOLDER: path.join(root, "webview2"),
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port}`,
    },
  });
  const childExit = new Promise((_, reject) => {
    child.once("error", (error) => { exit = error.message; reject(error); });
    child.once("exit", (code, signal) => {
      exit = `release executable exited prematurely: code=${code}, signal=${signal}`;
      reject(new Error(exit));
    });
  });
  child.stderr.on("data", (chunk) => { stderrTail = (stderrTail + chunk.toString()).slice(-1800); });

  await Promise.race([waitForEndpoint(endpoint, { timeoutMs }), childExit]);
  // The CDP endpoint can be ready before WebView2 has created/navigated the
  // packaged Tauri page. Wait for that actual target, not just the endpoint.
  let appTarget;
  let seenTargets = [];
  let targetError = "";
  const targetDeadline = Date.now() + 20_000;
  while (Date.now() < targetDeadline) {
    try {
      seenTargets = await fetch(`${endpoint}/json/list`).then((response) => response.json());
      appTarget = seenTargets.find((target) => {
        if (target.type !== "page") return false;
        try {
          const url = new URL(target.url);
          return url.protocol === "tauri:" || url.hostname === "tauri.localhost" || url.hostname.endsWith(".tauri.localhost");
        } catch { return false; }
      });
      if (appTarget) break;
    } catch (error) {
      targetError = String(error);
    }
    await Promise.race([Bun.sleep(150), childExit]);
  }
  assert.ok(appTarget,
    `no packaged Tauri page found after endpoint readiness; targets=${JSON.stringify(seenTargets)} error=${targetError}`);
  page = await attachToPage(endpoint, (pages) => pages.find((target) => target.id === appTarget.id));
  await page.waitFor(
    `window.__TAURI_INTERNALS__ && typeof window.__TAURI_INTERNALS__.invoke === "function"`,
    { label: "native bundled Tauri IPC bridge", timeoutMs: 20_000 },
  );

  const containment = await invoke(`return invoke("containment_get_state");`);
  assert.equal(containment.integratedShell, "flint", "release app must select Flint");
  const enabled = await invoke(`return invoke("containment_set_enabled", { enabled: true });`);
  assert.equal(enabled.enabled, true, "containment was not enabled");

  const session = await invoke(`return invoke("create_session", { interactionMode: "caveman" });`);
  assert.ok(session?.sessionId, "create_session yielded no session id");
  const sessionId = session.sessionId;

  // The release app binds a session's authoritative workspace on the first
  // project operation. Selecting the root and authorizing a local file inside
  // it is that same production path (the navigation afterwards is irrelevant).
  await invoke(`return invoke("set_workspace_root", { path: ${JSON.stringify(workspace)}, sessionId: ${JSON.stringify(sessionId)} });`);
  try {
    await invoke(`return invoke("browser_pane_open_local", {
      paneId: "release-msys-smoke",
      path: ${JSON.stringify(path.join(workspace, "README.md"))},
      sessionId: ${JSON.stringify(sessionId)},
    });`);
  } catch {
    // Binding happens before navigation; there is no pane in the harness.
  }
  const status = await invoke(`return invoke("session_workspace_status", { sessionId: ${JSON.stringify(sessionId)} });`);
  assert.ok(status?.assignment, `release session did not bind a workspace assignment: ${JSON.stringify(status)}`);

  // A raw IPC `run_command` is not a trusted agent turn. It must be refused
  // before any spawn, which is the fail-closed property the release build
  // depends on: a compromised renderer cannot execute a command this way.
  const refused = await runCommand(sessionId, "bun -e \"console.log('CDW_RELEASE_BUN_OK')\"", workspace);
  assert.equal(refused.result?.ok, false, "ad-hoc run_command unexpectedly executed");
  const refusal = JSON.stringify(refused.result?.error ?? refused.failure ?? "");
  assert.ok(/trusted execution authority is missing/.test(refusal) && /no command was spawned/.test(refusal),
    `ad-hoc run_command was not refused fail-closed: ${refusal.slice(0, 600)}`);

  const shimPath = path.join(path.dirname(exe), "resources/msys-shim/cdw-msys-shim.dll");
  const shimHash = createHash("sha256").update(fs.readFileSync(shimPath)).digest("hex");
  const exeBytes = fs.readFileSync(exe);
  assert.ok(exeBytes.includes(Buffer.from(shimHash, "utf8")),
    `release executable does not pin the bundled shim (${shimHash})`);
  for (const marker of [
    "MSYS shim architecture mismatch",
    "does not match the pinned build hash",
    "cdw-msys-shim.dll",
  ]) {
    assert.ok(exeBytes.includes(Buffer.from(marker, "utf8")),
      `release executable is missing the fail-closed marker: ${marker}`);
  }
  assert.ok(!exeBytes.includes(Buffer.from("msys-2.0S5", "utf8")),
    "release executable embeds a shared MSYS instance name instead of discovering it at runtime");

  console.log(JSON.stringify({
    status: "PASS",
    case: "windows_release_msys_packaging_and_fail_closed",
    nativeExecutable: path.basename(exe),
    commit: expectedCommit,
    buildId: expectedBuildId,
    containmentEnabled: true,
    shimResource: "resources/msys-shim/cdw-msys-shim.dll",
    shimSha256: shimHash,
    pinnedInExecutable: true,
    adHocRunCommand: "refused-before-spawn",
    containedShellExecution: "NOT TESTED HERE: requires a real agent turn; covered by flint_windows_release_smoke",
  }));
}

try {
  await run();
} catch (error) {
  throw new Error(
    `real release contained MSYS smoke failed: ${error.message}` +
      (exit ? ` (${exit})` : "") +
      (stderrTail ? ` (stderr tail: ${stderrTail.slice(-400)})` : ""),
  );
} finally {
  try { await page?.close(); } finally {
    stopApp();
    for (let attempt = 0; attempt < 10; attempt++) {
      try { fs.rmSync(root, { recursive: true, force: true, maxRetries: 1 }); break; }
      catch (error) { if (attempt === 9) throw error; await Bun.sleep(200); }
    }
  }
}
