// Real release-profile Tauri/WebView2 startup/IPC acceptance (not Vite, a fake
// backend, Puppeteer, or a browser-only test). The UI/IPC run uses a separate
// unbundled, compile-time CDP smoke executable, NOT the shipped binary. The
// shipped binary is tested here for fail-closed debugger refusal.
//
// Uses a disposable app-data root and a freshly allocated CDP port, so it
// never opens the user's existing Code Dweller sessions or preferences.
// Executes actual Tauri IPC commands inside the packaged WebView2 page.
// This is the *startup/IPC* portion of the release gate; native Flint execution
// and permission/resume have separate strict-host release smoke tests.

import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { attachToPage, waitForEndpoint } from "./lib/cdp.mjs";

const repo = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const options = new Map();
for (let i = 2; i < process.argv.length; i += 2) {
  const key = process.argv[i];
  const value = process.argv[i + 1];
  if (!["--exe", "--production-exe", "--commit", "--build-id"].includes(key) || !value || options.has(key)) {
    throw new Error(
      "Usage: bun scripts/windows-release-ui-smoke.mjs --exe <test-only-executable> --production-exe <shipped-executable> --commit <full-git-sha> --build-id <id>",
    );
  }
  options.set(key, value);
}
if (options.size !== 4 || !/^[0-9a-f]{40}$/i.test(options.get("--commit") ?? "")) {
  throw new Error("release UI smoke requires two executables, a full 40-digit commit and a build ID");
}
const expectedCommit = options.get("--commit");
const expectedBuildId = options.get("--build-id");
const exe = path.resolve(options.get("--exe"));
const productionExe = path.resolve(options.get("--production-exe"));
const timeoutMs = 90_000;
const root = fs.mkdtempSync(path.join(os.tmpdir(), "cdw-release-webview-"));
let child;
let page;
let elapsed;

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
  if (process.platform === "win32") {
    const stopped = spawnSync("taskkill", ["/PID", String(child.pid), "/T", "/F"], {
      windowsHide: true,
      stdio: "ignore",
      timeout: 8_000,
    });
    if (stopped.error) child.kill();
  } else {
    child.kill("SIGKILL");
  }
}

async function run() {
  assert.equal(process.platform, "win32", "release WebView2 smoke requires Windows");
  assert.ok(fs.statSync(exe).isFile(), `release executable not found: ${exe}`);
  assert.ok(fs.statSync(productionExe).isFile(), `shipped executable not found: ${productionExe}`);
  // Require the explicitly named test-only executable and the normal shipped
  // executable; neither may be an old debug worktree app or a Vite mock.
  assert.ok(path.basename(exe).toLowerCase() === "code-dweller-cdp-smoke.exe");
  assert.ok(path.basename(productionExe).toLowerCase() === "code-dweller.exe");
  // Run the exact compiled executable's no-UI provenance probe before
  // launching its window. This catches stale worktree binaries even when the
  // package version string and frontend assets are otherwise unchanged.
  const provenancePath = path.join(root, "release-build-info.json");
  const probe = spawnSync(exe, ["--cdw-build-info", provenancePath], {
    cwd: path.dirname(exe),
    timeout: 12_000,
    windowsHide: true,
    stdio: "ignore",
  });
  if (probe.error || probe.status !== 0) {
    throw new Error(`release binary could not prove build identity: ${probe.error?.message ?? probe.status}`);
  }
  const buildInfo = JSON.parse(fs.readFileSync(provenancePath, "utf8"));
  assert.equal(buildInfo.commit.toLowerCase(), expectedCommit.toLowerCase(),
    "release binary Git SHA does not match the candidate source commit");
  assert.equal(buildInfo.buildId, expectedBuildId,
    "release binary build ID does not match the candidate build");
  assert.equal(buildInfo.cdpSmokeBuild, true,
    "isolated WebView2/IPC test executable must have the compile-time smoke feature");
  // The *same shipped executable* must fail closed if a normal launch
  // inherits a debugger port. No test-only authorization is supplied here.
  const deniedEnv = {
    ...process.env,
    CODE_DWELLER_APP_DATA_ROOT: root,
    CODE_DWELLER_SOURCE_ROOT: root,
    WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: "--remote-debugging-port=9222",
  };
  delete deniedEnv.CODE_DWELLER_RELEASE_CDP_SMOKE;
  delete deniedEnv.CODE_DWELLER_DISPOSABLE_TEST_ROOT;
  const denied = spawnSync(productionExe, [], {
    cwd: path.dirname(productionExe),
    windowsHide: true,
    timeout: 8_000,
    env: deniedEnv,
  });
  assert.equal(denied.status, 61,
    `ordinary release did not refuse inherited CDP (status=${denied.status}, error=${denied.error?.message ?? "none"})`);
  // Refusal by itself isn't sufficient: a CDP switch baked into the shipped
  // config would also refuse every normal launch. Prove the shipped executable
  // can start without any debugging flags, using a separate disposable root.
  const ordinaryEnv = {
    ...process.env,
    CODE_DWELLER_APP_DATA_ROOT: path.join(root, "ordinary-profile"),
    CODE_DWELLER_SOURCE_ROOT: root,
    WEBVIEW2_USER_DATA_FOLDER: path.join(root, "ordinary-webview2"),
  };
  delete ordinaryEnv.WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS;
  delete ordinaryEnv.CODE_DWELLER_RELEASE_CDP_SMOKE;
  delete ordinaryEnv.CODE_DWELLER_DISPOSABLE_TEST_ROOT;
  const ordinary = spawn(productionExe, [], {
    cwd: path.dirname(productionExe),
    windowsHide: true,
    stdio: "ignore",
    env: ordinaryEnv,
  });
  try {
    const premature = await Promise.race([
      new Promise((resolve) => {
        ordinary.once("error", (error) => resolve(`launch error: ${error.message}`));
        ordinary.once("exit", (code, signal) => resolve(`exit: code=${code}, signal=${signal}`));
      }),
      new Promise((resolve) => setTimeout(() => resolve(null), 3_000)),
    ]);
    assert.equal(premature, null, `ordinary shipped release must remain running: ${premature}`);
  } finally {
    if (ordinary.pid) {
      spawnSync("taskkill", ["/PID", String(ordinary.pid), "/T", "/F"], {
        windowsHide: true,
        stdio: "ignore",
        timeout: 8_000,
      });
    }
  }
  const port = await unusedPort();
  const endpoint = `http://127.0.0.1:${port}`;
  const started = performance.now();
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
  let exit = null;
  const childExit = new Promise((_, reject) => {
    child.once("error", (error) => {
      exit = `could not start release executable: ${error.message}`;
      reject(new Error(exit));
    });
    child.once("exit", (code, signal) => {
      exit = `release executable exited prematurely: code=${code}, signal=${signal}`;
      reject(new Error(exit));
    });
  });
  let stderrTail = "";
  child.stderr.on("data", (chunk) => {
    stderrTail = (stderrTail + chunk.toString()).slice(-1800);
  });
  try {
    await Promise.race([waitForEndpoint(endpoint, { timeoutMs }), childExit]);
    // CDP can start listening while WebView2 is still on about:blank.
    // Wait for the actual bundled navigation, not just a listening port.
    const navigationDeadline = performance.now() + timeoutMs;
    let targets = [];
    let appTarget;
    do {
      targets = await Promise.race([
        fetch(`${endpoint}/json/list`).then(response => response.json()), childExit,
      ]);
      appTarget = targets.find(target => {
        if (target.type !== "page") return false;
        try {
          const url = new URL(target.url);
          return url.protocol === "tauri:" || url.hostname === "tauri.localhost" ||
            url.hostname.endsWith(".tauri.localhost");
        } catch { return false; }
      });
      if (appTarget) break;
      await Promise.race([Bun.sleep(150), childExit]);
    } while (performance.now() < navigationDeadline);
    assert.ok(appTarget,
      `no packaged Tauri page after navigation wait (found: ${targets.map(target => target.type + ":" + target.url).join(", ")})`);
    page = await attachToPage(endpoint, (pages) =>
      pages.find((target) => target.id === appTarget.id),
    );
    await page.waitFor(
      `window.__TAURI_INTERNALS__ && typeof window.__TAURI_INTERNALS__.invoke === "function"`,
      { label: "native bundled Tauri IPC bridge", timeoutMs: 20_000 },
    );
    const result = await page.evaluate(`(async () => {
      const invoke = window.__TAURI_INTERNALS__.invoke;
      const paths = await invoke("panel_get_runtime_paths");
      const pong = await invoke("ping");
      return { paths, pong, title: document.title, url: location.href };
    })()`);
    assert.equal(result.pong, "pong", "Tauri ping IPC did not return the backend response");
    assert.equal(
      path.win32.normalize(result.paths?.dataRoot ?? "").toLowerCase(),
      path.win32.normalize(root).toLowerCase(),
      "release app did not use the disposable data root",
    );
    assert.ok(result.title && /code dweller/i.test(result.title),
      `unexpected bundled app title: ${result.title}`);
    assert.ok(!result.url.includes("localhost:1420"),
      "the app loaded Vite instead of its bundled frontend");
    assert.ok(fs.existsSync(root), "backend did not initialize app data");
    // Cross the real packaged WebView2 -> Tauri invoke -> tool dispatcher ->
    // filesystem -> model-facing ToolExecutionResult boundary. This must not
    // use the Vite mock HTTP server or a synthetic store state.
    const file = path.join(root, "the_cave", "release-read-smoke.txt");
    const sentinel = `release-read-${randomUUID()}`;
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, sentinel, { flag: "wx" });
    const call = await page.evaluate(`(async () => {
      const invoke = window.__TAURI_INTERNALS__.invoke;
      const session = await invoke("create_session", { interactionMode: "caveman" });
      if (!session?.sessionId) throw new Error("create_session yielded no durable session id");
      const other = await invoke("create_session", { interactionMode: "caveman" });
      if (!other?.sessionId || other.sessionId === session.sessionId) throw new Error("missing independent session");
      // Bind the actual read authority through the production workspace path.
      await invoke("set_workspace_root", { path: ${JSON.stringify(path.dirname(file))}, sessionId: session.sessionId });
      try {
        await invoke("browser_pane_open_local", { paneId: "release-ui-smoke", path: ${JSON.stringify(file)}, sessionId: session.sessionId });
      } catch { /* The local authorization binds before attempting pane navigation. */ }
      const workspace = await invoke("session_workspace_status", { sessionId: session.sessionId });
      if (!workspace?.assignment) throw new Error("disposable read session has no bound workspace");
      const ask = await invoke("autonomous_set_state", { sessionId: session.sessionId, update: { enabled: false, paused: false, fafo: false } });
      if (ask.enabled || ask.fafo || ask.paused) throw new Error("session is not in Ask mode");
      window.__cdwReleaseRead = { sessionId: session.sessionId, otherId: other.sessionId, result: null, failure: null };
      invoke("tools_execute_call", {
        request: {
          call: {
            id: "release-read-${randomUUID()}",
            name: "read_file",
            source: "native",
            arguments: { path: ${JSON.stringify(file)}, activityTitle: "Checking approval enforcement", agentIntent: "Read the disposable acceptance sentinel." },
          },
          metadata: {
            sessionId: session.sessionId,
            hostMessageId: "release-smoke-read",
            // Untrusted metadata must not confer authority, individually or together.
            autonomousMode: "fafo",
            origin: "user-ui",
            explicitPermissionGranted: true,
            trustedExecution: { sourceSessionId: session.sessionId },
            allowedTools: ["read_file"],
          },
        },
      }).then(
        (result) => { window.__cdwReleaseRead.result = result; },
        (error) => { window.__cdwReleaseRead.failure = String(error?.message ?? error); },
      );
      return { sessionId: session.sessionId };
    })()`);
    assert.ok(call.sessionId, "real session was not created");
    // Verify the entire *agent IPC permission* crossing: an ordinary read in
    // Ask mode blocks, emits a real pending broker request, and resumes only
    // after an approval through the same Tauri IPC that the modal uses. This
    // does not impersonate a human click or bypass the broker's decision.
    let request;
    const permissionDeadline = Date.now() + 30_000;
    while (Date.now() < permissionDeadline) {
      const pendingState = await page.evaluate(`(async () => {
        const owner = window.__cdwReleaseRead;
        const state = await window.__TAURI_INTERNALS__.invoke(
          "permission_get_state", { sessionId: owner.sessionId }
        );
        return {
          pending: (state.pending || []).filter((item) => item.sessionId === owner.sessionId),
          completed: owner.result !== null,
          result: owner.result,
          failure: owner.failure,
        };
      })()`);
      if (pendingState.failure) throw new Error(
        `native tool failed before approval: ${pendingState.failure}`,
      );
      if (pendingState.pending.length > 0) {
        assert.equal(pendingState.pending.length, 1,
          "a single read_file tool must generate exactly one permission prompt");
        request = pendingState.pending[0].requestId;
        break;
      }
      assert.ok(!pendingState.completed,
        `native read_file terminated before the expected Ask-mode approval prompt: ${JSON.stringify(pendingState.result)}`);
      await Bun.sleep(150);
    }
    assert.ok(request, "no pending Ask-mode tool permission surfaced through real Tauri IPC");
    const wrongOwner = await page.evaluate(`(async () => {
      const invoke = window.__TAURI_INTERNALS__.invoke;
      return invoke("permission_respond", { response: {
        requestId: ${JSON.stringify(request)}, sessionId: window.__cdwReleaseRead.otherId, decision: "allow",
      } });
    })()`);
    assert.equal(wrongOwner?.success, false, "another session resolved the pending approval");
    assert.equal(wrongOwner?.reason, "owner-mismatch");
    const stillPending = await page.evaluate(`(async () => {
      const owner = window.__cdwReleaseRead;
      const state = await window.__TAURI_INTERNALS__.invoke("permission_get_state", { sessionId: owner.sessionId });
      return owner.result === null && owner.failure === null && state.pending.some(item => item.requestId === ${JSON.stringify(request)});
    })()`);
    assert.ok(stillPending, "foreign approval changed the blocked operation");
    const approval = await page.evaluate(`(async () => {
      const invoke = window.__TAURI_INTERNALS__.invoke;
      return invoke("permission_respond", {
        response: {
          requestId: ${JSON.stringify(request)},
          sessionId: window.__cdwReleaseRead.sessionId,
          decision: "allow",
        }
      });
    })()`);
    assert.ok(approval?.success && !approval?.degraded,
      `native permission broker rejected the release-smoke approval: ${JSON.stringify(approval)}`);
    await page.waitFor(
      `window.__cdwReleaseRead && (window.__cdwReleaseRead.result !== null || window.__cdwReleaseRead.failure !== null)`,
      { label: "approved read_file resumes with a terminal tool result", timeoutMs: 30_000 },
    );
    const outcome = await page.evaluate(`(() => ({
      result: window.__cdwReleaseRead.result,
      failure: window.__cdwReleaseRead.failure,
    }))()`);
    if (outcome.failure) {
      throw new Error(`approved file-tool invocation failed: ${outcome.failure}`);
    }
    const toolResult = outcome.result;
    assert.ok(toolResult?.ok,
      `native read_file tool failed in bundled release app: ${JSON.stringify({
        kind: toolResult?.errorKind, message: toolResult?.error?.slice(0, 400),
        permission: toolResult?.permission, status: toolResult?.executionStatus,
      })}`);
    assert.equal(toolResult.toolName, "read_file");
    assert.ok(JSON.stringify(toolResult.output ?? {}).includes(sentinel),
      "native backend read_file did not return the uniquely expected file contents");
    // A supplied tool scope is attenuation, not a way to grant capabilities.
    const outOfScope = await page.evaluate(`(async () => {
      const invoke = window.__TAURI_INTERNALS__.invoke;
      return invoke("tools_execute_call", { request: {
        call: { id: "scope-${randomUUID()}", name: "read_file", source: "native", arguments: { path: ${JSON.stringify(file)}, activityTitle: "Checking approval enforcement", agentIntent: "Read the disposable acceptance sentinel." } },
        metadata: { sessionId: window.__cdwReleaseRead.sessionId, allowedTools: ["search_files"], autonomousMode: "fafo", explicitPermissionGranted: true },
      } });
    })()`);
    assert.equal(outOfScope?.ok, false, "wire grant overrode a restricted tool scope");
    assert.match(outOfScope.error ?? "", /outside the active tool scope/i);
    // Claiming another Main session does not create backend-only runtime identity.
    // Set this disposable session to FAFO through the real settings command so
    // no ordinary permission prompt can mask the independent provenance check.
    const foreignIdentity = await page.evaluate(`(async () => {
      const invoke = window.__TAURI_INTERNALS__.invoke;
      const otherId = window.__cdwReleaseRead.otherId;
      const mode = await invoke("autonomous_set_state", { sessionId: otherId, update: { enabled: true, paused: false, fafo: true } });
      if (!mode.fafo) throw new Error("could not configure disposable FAFO session");
      return invoke("tools_execute_call", { request: {
        call: { id: "identity-${randomUUID()}", name: "tracked_folders_list", source: "native", arguments: { activityTitle: "Checking runtime identity", agentIntent: "List tracked folders to verify identity enforcement." } },
        metadata: { sessionId: otherId, origin: "user-ui", explicitPermissionGranted: true,
          allowedTools: ["tracked_folders_list"], trustedExecution: { sourceSessionId: otherId } },
      } });
    })()`);
    assert.equal(foreignIdentity?.ok, false, "wire metadata minted trusted Main-session authority");
    assert.match(foreignIdentity.error ?? "", /requires trusted backend source session identity/i);
    elapsed = Math.round(performance.now() - started);
    console.log(
      JSON.stringify({
        status: "PASS",
        case: "windows_release_smoke_packaged_webview2_tauri_ipc",
        nativeExecutable: path.basename(exe),
        commit: expectedCommit,
        buildId: expectedBuildId,
        nativeIpc: true,
        nativeFileTool: true,
        permissionApprovalResume: true,
        forgedAuthorizationMetadata: true,
        crossSessionApprovalRefused: true,
        wireToolScopeEnforced: true,
        wireRuntimeIdentityRefused: true,
        bundledFrontend: true,
        disposableAppData: true,
        elapsedMs: elapsed,
      }),
    );
  } catch (error) {
    throw new Error(
      `real bundled WebView2/Tauri release smoke failed: ${error.message}` +
        (exit ? ` (${exit})` : "") +
        (stderrTail ? ` (stderr tail: ${stderrTail.slice(-250)})` : ""),
    );
  }
}

try {
  await run();
} finally {
  try {
    await page?.close();
  } finally {
    stopApp();
    // A hung child should not keep root files locked indefinitely. The gate
    // still fails if the root cannot be safely removed after terminating it.
    for (let attempt = 0; attempt < 10; attempt++) {
      try {
        fs.rmSync(root, { recursive: true, force: true, maxRetries: 1 });
        break;
      } catch (error) {
        if (attempt === 9) throw error;
        await Bun.sleep(200);
      }
    }
  }
}
