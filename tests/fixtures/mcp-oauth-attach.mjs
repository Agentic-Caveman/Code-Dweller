// Development-only OAuth acceptance runner. Requires the running Code Dweller
// launched with src-tauri/tauri.debug.conf.json and the loopback fixture.
// Usage: bun tests/fixtures/mcp-oauth-attach.mjs http://127.0.0.1:<port>/mcp
import { spawnSync } from "node:child_process";
import { strict as assert } from "node:assert";
import { resolve } from "node:path";

const url = process.argv[2];
if (!url || !/^http:\/\/127\.0\.0\.1:\d+\/mcp$/.test(url)) {
  throw new Error("Provide the loopback fixture URL, e.g. http://127.0.0.1:50000/mcp");
}
const id = "mcp-oauth-acceptance-fixture";
const root = resolve(import.meta.dir, "../..");
function invoke(command, params = {}) {
  const call = spawnSync(process.execPath, ["scripts/cd-attach.mjs", "invoke", command, JSON.stringify(params)], {
    cwd: root, encoding: "utf8", timeout: 45000,
  });
  if (call.status !== 0) throw new Error(`${command} failed: ${call.stderr || call.stdout}`);
  return JSON.parse(call.stdout);
}

if (process.argv[3] === "disconnect") {
  invoke("mcp_disconnect", { id });
  const server = invoke("mcp_get_state").find((entry) => entry.config.id === id);
  assert(server && server.status !== "connected");
  assert(server.tools.some((tool) => tool.name === "echo_marker"), "sleeping tool catalog lost");
  console.log(JSON.stringify({ status: server.status, cachedTools: server.tools.map((tool) => tool.fullName) }));
  process.exit(0);
}

if (process.argv[3] === "cleanup") {
  invoke("mcp_remove_server", { id });
  assert(!invoke("mcp_get_state").some((server) => server.config.id === id));
  console.log("Removed test MCP server configuration and credentials");
  process.exit(0);
}

if (process.argv[3] === "lazy-call") {
  const marker = "MCP_LAZY_RECONNECT_VERIFIED_20261030";
  const result = invoke("tools_execute_call", { request: {
    call: { id: `mcp-accept-${Date.now()}`, name: `mcp__${id}__echo_marker`, arguments: { marker }, source: "native" },
    metadata: null,
  } });
  const metrics = await (await fetch(new URL("/metrics", url))).json();
  console.log(JSON.stringify({ result, metrics }, null, 2));
  assert(metrics.calls >= 2, "disconnected MCP server did not wake for a tool call");
  process.exit(0);
}

if (process.argv[3] === "deny-pending") {
  const pending = invoke("permission_get_state").pending.filter((entry) =>
    entry.sessionId === null && entry.description === `Tool call: mcp__${id}__echo_marker`);
  for (const item of pending) {
    invoke("permission_respond", { response: {
      requestId: item.requestId, decision: "deny", context: null, sessionId: null,
    } });
  }
  console.log(JSON.stringify({ deniedPending: pending.length }));
  process.exit(0);
}

const prior = invoke("mcp_get_state").find((entry) => entry.config.id === id);
if (prior && prior.config.url !== url) throw new Error("Fixture server ID already belongs to another URL");
invoke("mcp_upsert_server", { input: {
  id, name: "OAuth acceptance fixture", transport: "http", command: "", args: [], env: {}, url, enabled: true,
} });

const start = invoke("mcp_oauth_start", { id, clientId: null, scope: null });
assert.match(start.authorizationUrl, /code_challenge_method=S256/);
assert.match(start.authorizationUrl, /resource=/);
const authorize = await fetch(start.authorizationUrl, { redirect: "manual" });
assert.equal(authorize.status, 302, "fixture authorization must issue a callback redirect");
const callback = await fetch(authorize.headers.get("location"), { redirect: "manual" });
assert.equal(callback.status, 200, "loopback callback must be accepted");

let connected = false;
for (let i = 0; i < 60; i++) {
  const server = invoke("mcp_get_state").find((entry) => entry.config.id === id);
  if (server?.status === "connected" && server.tools.some((tool) => tool.name === "echo_marker")) {
    connected = true;
    break;
  }
  await new Promise((resolve) => setTimeout(resolve, 500));
}
assert(connected, "OAuth login did not yield an authenticated MCP server and tools/list");
assert.equal(invoke("mcp_oauth_status", { id }).connected, true);

invoke("mcp_disconnect", { id });
const sleeping = invoke("mcp_get_state").find((entry) => entry.config.id === id);
assert(sleeping.tools.some((tool) => tool.name === "echo_marker"), "cached schema lost on disconnect");
const reconnected = invoke("mcp_connect", { id }).find((entry) => entry.config.id === id);
assert.equal(reconnected.status, "connected", "reconnect must reuse persisted OAuth credentials");

const metrics = await (await fetch(new URL("/metrics", url))).json();
assert(metrics.grants >= 1, "OAuth code grant not observed");
assert(metrics.refreshes >= 1, "OAuth token refresh not observed");
console.log(JSON.stringify({ id, connected, reconnect: true, tools: reconnected.tools.map((tool) => tool.fullName), metrics }, null, 2));
