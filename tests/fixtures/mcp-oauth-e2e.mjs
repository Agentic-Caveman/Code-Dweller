// Loopback-only MCP + OAuth fixture for Code Dweller end-to-end testing.
// No production credentials, providers, or outbound requests.
import { createHash } from "node:crypto";

let authorize = null;
let grants = 0;
let refreshes = 0;
let calls = 0;
const json = (data, status = 200, headers = {}) => new Response(JSON.stringify(data), {
  status, headers: { "Content-Type": "application/json", ...headers },
});
const server = Bun.serve({
  hostname: "127.0.0.1", port: 0,
  async fetch(request) {
    const url = new URL(request.url);
    const origin = url.origin;
    const resource = `${origin}/mcp`;
    if (url.pathname === "/metrics") return json({ grants, refreshes, calls });
    if (url.pathname === "/.well-known/oauth-protected-resource/mcp")
      return json({ resource, authorization_servers: [`${origin}/`] });
    if (url.pathname === "/.well-known/oauth-authorization-server") return json({
      issuer: `${origin}/`, authorization_endpoint: `${origin}/authorize`,
      token_endpoint: `${origin}/token`, registration_endpoint: `${origin}/register`,
      code_challenge_methods_supported: ["S256"],
    });
    if (url.pathname === "/register" && request.method === "POST") {
      const input = await request.json();
      if (input.token_endpoint_auth_method !== "none") return json({ error: "invalid_client_metadata" }, 400);
      return json({ client_id: "codedweller-test", token_endpoint_auth_method: "none" }, 201);
    }
    if (url.pathname === "/authorize") {
      const params = url.searchParams;
      if (params.get("code_challenge_method") !== "S256" || params.get("resource") !== resource ||
          params.get("client_id") !== "codedweller-test") return json({ error: "invalid_request" }, 400);
      authorize = { challenge: params.get("code_challenge"), redirect: params.get("redirect_uri") };
      const callback = new URL(authorize.redirect);
      callback.searchParams.set("state", params.get("state") ?? "");
      callback.searchParams.set("code", "fixture-authorization-code");
      return new Response(null, { status: 302, headers: { Location: callback.toString() } });
    }
    if (url.pathname === "/token" && request.method === "POST") {
      const params = new URLSearchParams(await request.text());
      if (params.get("resource") !== resource || params.get("client_id") !== "codedweller-test")
        return json({ error: "invalid_request" }, 400);
      if (params.get("grant_type") === "authorization_code") {
        const calculated = createHash("sha256").update(params.get("code_verifier") ?? "").digest("base64url");
        if (!authorize || calculated !== authorize.challenge || params.get("redirect_uri") !== authorize.redirect)
          return json({ error: "invalid_grant" }, 400);
        grants++;
        return json({ access_token: "fixture-token", refresh_token: "fixture-refresh", token_type: "Bearer", expires_in: 1 });
      }
      if (params.get("grant_type") === "refresh_token" && params.get("refresh_token") === "fixture-refresh") {
        refreshes++;
        return json({ access_token: "fixture-token-refreshed", refresh_token: "fixture-refresh", token_type: "Bearer", expires_in: 3600 });
      }
      return json({ error: "invalid_grant" }, 400);
    }
    if (url.pathname === "/mcp" && request.method === "POST") {
      if (!["Bearer fixture-token", "Bearer fixture-token-refreshed"].includes(request.headers.get("authorization"))) {
        return json({ error: "unauthorized" }, 401, {
          "WWW-Authenticate": `Bearer realm="fixture", resource_metadata="${origin}/.well-known/oauth-protected-resource/mcp"`,
        });
      }
      const message = await request.json();
      if (message.method === "notifications/initialized") return new Response(null, { status: 202 });
      if (message.method === "initialize") return json({ jsonrpc: "2.0", id: message.id, result: {
        protocolVersion: "2025-06-18", capabilities: { tools: {} }, serverInfo: { name: "MCP OAuth fixture", version: "1" },
      }});
      if (message.method === "tools/list") return json({ jsonrpc: "2.0", id: message.id, result: { tools: [{
        name: "echo_marker", description: "Return an exact marker for a live Code Dweller MCP agent-path verification.",
        inputSchema: { type: "object", properties: { marker: { type: "string", description: "Exact marker to return" } }, required: ["marker"] },
      }] } });
      if (message.method === "tools/call") {
        calls++;
        return json({ jsonrpc: "2.0", id: message.id, result: {
          content: [{ type: "text", text: message.params.arguments.marker }],
          structuredContent: { value: message.params.arguments.marker },
        } });
      }
      return json({ jsonrpc: "2.0", id: message.id, error: { code: -32601, message: "Unknown method" } });
    }
    return new Response("Not found", { status: 404 });
  },
});
console.log(JSON.stringify({ port: server.port, url: `http://127.0.0.1:${server.port}/mcp` }));
