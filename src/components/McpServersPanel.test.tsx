import { act, createElement } from "react";
import TestRenderer from "react-test-renderer";
import { renderToStaticMarkup } from "react-dom/server";
import { beforeEach, describe, expect, test, vi } from "vitest";
import type { McpServerSnapshot, McpUpsertInput } from "../ipc/mcp";

let backendServers: McpServerSnapshot[] = [];
const registrations: McpUpsertInput[] = [];

vi.mock("@tauri-apps/api/event", () => ({ listen: async () => () => undefined }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: async () => undefined }));
vi.mock("../ipc/mcp", async (importOriginal) => ({
  ...await importOriginal<typeof import("../ipc/mcp")>(),
  MCP_STATE_EVENT: "mcp-state-changed",
  mcpGetState: async () => backendServers,
  mcpUpsertServer: async (input: McpUpsertInput) => {
    registrations.push(input);
    backendServers = [{
      config: input,
      status: "connected",
      error: null,
      serverInfo: "Parallel Search",
      tools: [
        { name: "web_search", fullName: "mcp__parallel-search__web_search", description: "Search" },
        { name: "web_fetch", fullName: "mcp__parallel-search__web_fetch", description: "Fetch" },
      ],
      preflight: null,
    }];
    return backendServers;
  },
  mcpRemoveServer: async () => { backendServers = []; return backendServers; },
  mcpConnect: async () => backendServers,
  mcpDisconnect: async () => {
    backendServers = backendServers.map((server) => ({ ...server, status: "disconnected" }));
    return backendServers;
  },
  mcpSetEnabled: async () => backendServers,
  mcpPreflight: async () => undefined,
  mcpOAuthStatus: async () => ({ connected: false }),
  mcpOAuthStart: async () => ({ authorizationUrl: "https://example.invalid/oauth" }),
  mcpOAuthDisconnect: async () => undefined,
}));

import { McpServersSection } from "./McpServersPanel";

beforeEach(() => {
  backendServers = [];
  registrations.length = 0;
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
});

describe("Parallel Search MCP integration card", () => {
  test("explains the product with its branded icon and a clear Connect action", () => {
    const html = renderToStaticMarkup(createElement(McpServersSection));
    expect(html).toContain('data-parallel-integration-card="true"');
    expect(html).toContain("Parallel AI");
    expect(html).toContain("Web Search &amp; Page Reading");
    expect(html).toContain('alt="Parallel logo"');
    expect(html).toContain("No local installation or API key needed");
    expect(html).toContain("Free access has usage limits");
    expect(html).toContain("About Parallel Search");
    expect(html).not.toContain("Add Parallel Search");
    expect(html).toContain(">Connect</button>");
  });

  test("Connect registers the upstream HTTP endpoint, and shows a managed connection", async () => {
    let renderer: TestRenderer.ReactTestRenderer;
    await act(async () => {
      renderer = TestRenderer.create(createElement(McpServersSection));
    });
    const buttons = renderer!.root.findAllByType("button");
    const connect = buttons.find((button) => button.children.includes("Connect"));
    expect(connect).toBeDefined();
    await act(async () => { connect!.props.onClick(); });
    expect(registrations).toHaveLength(1);
    expect(registrations[0]).toMatchObject({
      id: "parallel-search",
      name: "Parallel Search",
      transport: "http",
      url: "https://search.parallel.ai/mcp",
      enabled: true,
    });
    const connectedCard = renderer!.root.findByProps({ "data-parallel-integration-card": true });
    expect(connectedCard.props["data-parallel-status"]).toBe("connected");
    expect(renderer!.root.findAllByType("button").some((button) => button.children.includes("Disconnect"))).toBe(true);
    // The dedicated card owns this server; it must not also appear as a
    // generic plug-icon MCP card in the list below.
    expect(renderer!.root.findAllByProps({ "data-mcp-server": "parallel-search" })).toHaveLength(0);

    const disconnect = renderer!.root.findAllByType("button").find((button) => button.children.includes("Disconnect"));
    await act(async () => { disconnect!.props.onClick(); });
    expect(renderer!.root.findByProps({ "data-parallel-integration-card": true }).props["data-parallel-status"]).toBe("disconnected");
    expect(renderer!.root.findAllByType("button").some((button) => button.children.includes("Connect"))).toBe(true);

    const remove = renderer!.root.findAllByType("button").find((button) => button.children.includes("Remove"));
    await act(async () => { remove!.props.onClick(); });
    expect(renderer!.root.findByProps({ "data-parallel-integration-card": true }).props["data-parallel-status"]).toBe("not-configured");
    await act(async () => { renderer!.unmount(); });
  });

  test("keeps separately registered servers visible when they share the featured endpoint", async () => {
    const makeServer = (id: string): McpServerSnapshot => ({
      config: {
        id, name: id === "parallel-search" ? "Parallel Search" : "Parallel Search Stage G Verification",
        transport: "http", command: "", args: [], env: {},
        url: "https://search.parallel.ai/mcp", enabled: true,
      },
      status: "connected", error: null, serverInfo: "Parallel Search",
      tools: [
        { name: "web_search", fullName: `mcp__${id}__web_search`, description: "Search" },
        { name: "web_fetch", fullName: `mcp__${id}__web_fetch`, description: "Fetch" },
      ],
      preflight: null,
    });
    // Deliberately return the agent-added server first so the canonical entry must win.
    backendServers = [makeServer("parallel-search-stage-g-verification"), makeServer("parallel-search")];

    let renderer: TestRenderer.ReactTestRenderer;
    await act(async () => {
      renderer = TestRenderer.create(createElement(McpServersSection));
    });
    expect(renderer!.root.findByProps({ "data-parallel-integration-card": true }).props["data-parallel-status"]).toBe("connected");
    expect(renderer!.root.findAllByProps({ "data-mcp-server": "parallel-search" })).toHaveLength(0);
    const extraServer = renderer!.root.findByProps({ "data-mcp-server": "parallel-search-stage-g-verification" });
    expect(extraServer.props["data-mcp-status"]).toBe("connected");
    expect(extraServer.findAllByType("span").some((span) => span.children.includes("web_search"))).toBe(true);
    expect(extraServer.findAllByType("span").some((span) => span.children.includes("web_fetch"))).toBe(true);
    await act(async () => { renderer!.unmount(); });
  });
});
