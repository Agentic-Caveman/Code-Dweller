import { act, createElement } from "react";
import TestRenderer from "react-test-renderer";
import { afterEach, beforeEach, expect, mock, test } from "bun:test";
import { ChatHistoryStoreProvider } from "../stores/chatHistoryContext";
import type { ChatHistoryStoreHook } from "../stores/chatHistoryStore";

type IpcCall = { command: string; args?: unknown };
type SurfaceSession = { incognito: boolean; sessionId: string | null; incognitoSessionId: string | null };

const calls: IpcCall[] = [];
let inspected: Record<string, unknown>;
let returnedSnapshot: Record<string, unknown>;
let installResponse: Record<string, unknown> | null;
let enableResponse: Record<string, unknown> | null;
let verification: Record<string, unknown>;
let hookReviews: Array<Record<string, unknown>> = [];
let surfaceSession: SurfaceSession | null = null;
const copiedPrompts: string[] = [];
const originalNavigator = Object.getOwnPropertyDescriptor(globalThis, "navigator");

function surfaceStore(state: SurfaceSession): ChatHistoryStoreHook {
  const hook = (selector: (current: SurfaceSession) => unknown) => selector(state);
  return Object.assign(hook, {
    getState: () => state,
    subscribe: (_listener: () => void) => () => undefined,
  }) as unknown as ChatHistoryStoreHook;
}

function manifest(
  id = "demo-plugin",
  hooks: string | null = null,
  mcpServers: string | null = null,
  alwaysOnScope: "user" | "session" = "user",
  defaultEnabled = false,
) {
  return {
    schemaVersion: 1,
    id,
    version: "1.2.0",
    description: "A demo extension",
    skills: "skills",
    commands: "commands",
    hooks,
    mcpServers,
    agents: null,
    alwaysOn: { skill: "focus", defaultEnabled, scope: alwaysOnScope },
  };
}

function processHook() {
  return {
    id: "before-tool",
    event: "PreToolUse",
    matcher: "shell",
    type: "process",
    command: ["node", "hook.js", "--token=hook-secret-value"],
    timeoutMs: 5000,
    envAllowlist: ["API_TOKEN"],
  };
}

function mcpInspection() {
  return {
    id: "demo-plugin-search",
    name: "Search server",
    transport: "stdio",
    command: "node",
    args: ["server.js", "--api-key", "mcp-secret-value"],
    url: "",
    environmentVariables: ["SEARCH_API_KEY"],
    enabledByDefault: false,
  };
}

function inspection(overrides: Record<string, unknown> = {}) {
  return {
    sourceUri: "https://github.com/example/demo-plugin",
    sourceRevision: "0123456789abcdef0123456789abcdef01234567",
    manifest: manifest(),
    digest: "a".repeat(64),
    skills: ["focus", "checklist"],
    commands: ["commands/review.md"],
    hooks: [],
    executableHooks: 0,
    mcpServers: [],
    agents: ["agents/reviewer.md"],
    diagnostics: [],
    errors: [],
    requiresAuthorization: false,
    ...overrides,
  };
}

function pluginRecord(overrides: Record<string, unknown> = {}) {
  return {
    manifest: manifest(),
    sourceUri: "https://github.com/example/demo-plugin",
    sourceRevision: "0123456789abcdef0123456789abcdef01234567",
    digest: "a".repeat(64),
    enabled: false,
    diagnostics: [],
    ...overrides,
  };
}

function registrySnapshot(plugins: Record<string, unknown> = {}, alwaysOn: Record<string, boolean> = {}) {
  return { registryRevision: 1, entries: [], plugins, alwaysOn };
}

const realTransitionInstrumentation = await import("../diagnostics/transitionInstrumentation");

mock.module("../diagnostics/transitionInstrumentation", () => ({
  ...realTransitionInstrumentation,
  invoke: async (command: string, args?: unknown) => {
    calls.push({ command, args });
    if (command === "extensions_inspect") return inspected;
    if (command === "extensions_inspect_installed") return inspected;
    if (command === "extensions_verify") return verification;
    if (command === "extensions_review_hooks") return hookReviews;
    if (command === "extensions_set_hook_approval") {
      const request = args as { id: string; hookId: string; expectedDigest: string; approved: boolean };
      if (!hookReviews.some((review) => (review.hook as { id: string }).id === request.hookId && review.digest === request.expectedDigest)) {
        throw new Error("hook declaration changed since review");
      }
      hookReviews = hookReviews.map((review) => ({ ...review, approved: request.approved }));
      return hookReviews;
    }
    if (command === "extensions_install" && installResponse) return installResponse;
    if (command === "extensions_plugin_set_enabled" && enableResponse) return enableResponse;
    if (["extensions_install", "extensions_update", "extensions_plugin_set_enabled", "extensions_uninstall", "extensions_set_always_on"].includes(command)) {
      return returnedSnapshot;
    }
    throw new Error(`Unexpected extension IPC command: ${command}`);
  },
}));

mock.module("@tauri-apps/api/event", () => ({ listen: async () => () => undefined }));

const { useExtensionsStore } = await import("../stores/extensionsStore");
const { ExtensionsPanel } = await import("./ExtensionsPanel");

async function mountPanel() {
  let renderer!: TestRenderer.ReactTestRenderer;
  const panel = createElement(ExtensionsPanel);
  const tree = surfaceSession
    ? createElement(ChatHistoryStoreProvider, { store: surfaceStore(surfaceSession) }, panel)
    : panel;
  await act(async () => {
    renderer = TestRenderer.create(tree);
  });
  return renderer;
}

function button(renderer: TestRenderer.ReactTestRenderer, ariaLabel: string) {
  return renderer.root.findByProps({ "aria-label": ariaLabel });
}

function serialized(renderer: TestRenderer.ReactTestRenderer): string {
  return JSON.stringify(renderer.toJSON());
}

function visibleText(renderer: TestRenderer.ReactTestRenderer): string {
  const visit = (node: unknown): string => {
    if (typeof node === "string" || typeof node === "number") return String(node);
    if (Array.isArray(node)) return node.map(visit).join("");
    if (node && typeof node === "object" && "children" in node) return visit((node as { children: unknown }).children);
    return "";
  };
  return visit(renderer.toJSON());
}

beforeEach(() => {
  copiedPrompts.length = 0;
  Object.defineProperty(globalThis, "navigator", {
    configurable: true,
    value: { clipboard: { writeText: async (value: string) => { copiedPrompts.push(value); } } },
  });
  calls.length = 0;
  inspected = inspection();
  returnedSnapshot = registrySnapshot({ "demo-plugin": pluginRecord() });
  installResponse = null;
  enableResponse = null;
  verification = {
    id: "demo-plugin",
    verified: false,
    expectedDigest: "a".repeat(64),
    actualDigest: "b".repeat(64),
    sourceRevision: "0123456789abcdef0123456789abcdef01234567",
    diagnostics: ["installed package digest does not match its pinned record"],
  };
  surfaceSession = null;
  hookReviews = [];
  useExtensionsStore.setState({
    snapshot: registrySnapshot(),
    loading: false,
    error: null,
  });
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
});

afterEach(() => {
  if (originalNavigator) Object.defineProperty(globalThis, "navigator", originalNavigator);
  else Reflect.deleteProperty(globalThis, "navigator");
});

test("Configure with AI copies a repository-specific request without inspecting, installing or picking a model", async () => {
  const renderer = await mountPanel();
  await act(async () => renderer.root.findByProps({ "aria-label": "Extension source" })
    .props.onChange({ target: { value: "https://github.com/example/demo-plugin" } }));

  await act(async () => button(renderer, "Copy AI setup request").props.onClick());
  expect(copiedPrompts).toHaveLength(1);
  expect(copiedPrompts[0]).toContain("GitHub repository: https://github.com/example/demo-plugin");
  expect(copiedPrompts[0]).toContain("existing plugin installer");
  expect(copiedPrompts[0]).toContain("Do not run unreviewed installer scripts");
  expect(calls).toEqual([]);
  expect(visibleText(renderer)).toContain("Paste it into any Code Dweller chat session");
  expect(renderer.root.findAllByProps({ "data-add-plugin": true })).toHaveLength(1);
  await act(async () => renderer.unmount());
});

test("Configure with AI beside the install controls uses the inspected source and plugin identity", async () => {
  const renderer = await mountPanel();
  await act(async () => renderer.root.findByProps({ "aria-label": "Extension source" })
    .props.onChange({ target: { value: "https://github.com/example/demo-plugin" } }));
  await act(async () => button(renderer, "Inspect source").props.onClick());
  await act(async () => button(renderer, "Copy inspected plugin AI setup request").props.onClick());
  expect(copiedPrompts[0]).toContain("Plugin: demo-plugin");
  expect(copiedPrompts[0]).toContain("GitHub repository: https://github.com/example/demo-plugin");
  expect(calls.map(({ command }) => command)).toEqual(["extensions_inspect"]);
  expect(button(renderer, "Install inspected extension")).toBeDefined();
  await act(async () => renderer.unmount());
});

test("installed plugin AI request supports follow-up configuration without changing plugin state", async () => {
  useExtensionsStore.setState({ snapshot: registrySnapshot({ "demo-plugin": pluginRecord({ enabled: true }) }) });
  const renderer = await mountPanel();
  await act(async () => button(renderer, "Copy AI setup request for demo-plugin").props.onClick());
  expect(copiedPrompts[0]).toContain("finish installing and configuring");
  expect(copiedPrompts[0]).toContain("Plugin: demo-plugin");
  expect(calls).toEqual([]);
  await act(async () => renderer.unmount());
});

test("clipboard failure is reported and cannot be mistaken for a successful copy", async () => {
  Object.defineProperty(globalThis, "navigator", { configurable: true, value: { clipboard: { writeText: async () => { throw new Error("Clipboard denied"); } } } });
  const renderer = await mountPanel();
  await act(async () => renderer.root.findByProps({ "aria-label": "Extension source" })
    .props.onChange({ target: { value: "https://github.com/example/demo-plugin" } }));
  await act(async () => button(renderer, "Copy AI setup request").props.onClick());
  expect(copiedPrompts).toHaveLength(0);
  expect(visibleText(renderer)).toContain("Could not copy AI setup request");
  expect(visibleText(renderer)).not.toContain("AI setup request copied");
  await act(async () => renderer.unmount());
});

test("AI setup request redacts credentials in pasted repository links", async () => {
  const renderer = await mountPanel();
  await act(async () => renderer.root.findByProps({ "aria-label": "Extension source" })
    .props.onChange({ target: { value: "https://user:private-pass@example.com/plugins/repo.git?access_token=private-token" } }));
  await act(async () => button(renderer, "Copy AI setup request").props.onClick());
  expect(copiedPrompts).toHaveLength(1);
  expect(copiedPrompts[0]).toContain("https://[redacted]@example.com/plugins/repo.git?access_token=[redacted]");
  expect(copiedPrompts[0]).not.toContain("private-pass");
  expect(copiedPrompts[0]).not.toContain("private-token");
  await act(async () => renderer.unmount());
});

test("routine vendor compatibility details stay under Technical details without a warning banner", async () => {
  const diagnostic = "hooks/hooks.json uses a vendor event/matcher command-hook format with a shell command string executor";
  useExtensionsStore.setState({ snapshot: registrySnapshot({ "demo-plugin": pluginRecord({ enabled: true, diagnostics: ["imported conventional skills/ directory", diagnostic] }) }) });
  const renderer = await mountPanel();
  expect(serialized(renderer)).not.toContain("Compatibility and permission warnings");
  expect(serialized(renderer)).not.toContain("Permissions and approval");
  const technical = renderer.root.findAllByType("details").find((details) =>
    details.findAllByType("summary").some((summary) => visibleTextContent(summary.props.children).includes("Technical details")));
  expect(technical).toBeDefined();
  expect(technical?.props.open).not.toBe(true);
  expect(technical?.findAllByType("li").map((entry) => entry.props.children).join("\n")).toContain(diagnostic);
  expect(visibleText(renderer)).toContain("On · ready to use");
  await act(async () => renderer.unmount());
});

test("install requires inspection and passes its exact revision and digest", async () => {
  const renderer = await mountPanel();
  const source = renderer.root.findByProps({ "aria-label": "Extension source" });
  await act(async () => source.props.onChange({ target: { value: "https://github.com/example/demo-plugin" } }));

  expect(renderer.root.findAllByProps({ "aria-label": "Install inspected extension" })).toHaveLength(0);
  await act(async () => button(renderer, "Inspect source").props.onClick());
  expect(serialized(renderer)).toContain("a".repeat(64));

  await act(async () => button(renderer, "Install inspected extension").props.onClick());
  expect(calls.find((call) => call.command === "extensions_install")?.args).toEqual({
    source: "https://github.com/example/demo-plugin",
    revision: "0123456789abcdef0123456789abcdef01234567",
    expectedDigest: "a".repeat(64),
  });
  await act(async () => renderer.unmount());
});

test("local folder integration is default, bound to inspection, and removable without file deletion", async () => {
  const source = String.raw`C:\fixtures\rea`;
  const record = pluginRecord({ sourceUri: source, sourceRevision: null, integrated: true });
  inspected = inspection({ sourceUri: source, sourceRevision: null, requiresAuthorization: true, mcpServers: [mcpInspection()] });
  returnedSnapshot = registrySnapshot({ "demo-plugin": record });
  const renderer = await mountPanel();
  expect(renderer.root.findAllByProps({ "aria-label": "Integrate existing installation" })).toHaveLength(0);
  await act(async () => renderer.root.findByProps({ "aria-label": "Extension source type" }).props.onChange({ target: { value: "directory" } }));
  expect(renderer.root.findByProps({ "aria-label": "Integrate existing installation" }).props.checked).toBe(true);
  await act(async () => renderer.root.findByProps({ "aria-label": "Extension source" }).props.onChange({ target: { value: source } }));
  await act(async () => button(renderer, "Inspect source").props.onClick());
  expect(visibleText(renderer)).toContain("Integrate only (keep off)");
  await act(async () => button(renderer, "Copy inspected plugin AI setup request").props.onClick());
  expect(copiedPrompts[0]).toContain("integrated=true");
  await act(async () => renderer.root.findByProps({ "aria-label": "Install a managed copy" }).props.onChange());
  expect(renderer.root.findAllByProps({ "aria-label": "Install inspected extension" })).toHaveLength(0);
  await act(async () => button(renderer, "Inspect source").props.onClick());
  expect(visibleText(renderer)).toContain("Install only (keep off)");
  await act(async () => renderer.root.findByProps({ "aria-label": "Integrate existing installation" }).props.onChange());
  await act(async () => button(renderer, "Inspect source").props.onClick());
  await act(async () => button(renderer, "Install inspected extension").props.onClick());
  expect(calls.find((call) => call.command === "extensions_install")?.args).toEqual({ source, revision: null, expectedDigest: "a".repeat(64), integrated: true });
  expect(visibleText(renderer)).toContain("Integrated local folder:");
  expect(visibleText(renderer)).toContain("Remove integration");
  await act(async () => useExtensionsStore.setState({ snapshot: { ...registrySnapshot({ "demo-plugin": { ...record, enabled: true } }), integrationIssues: { "demo-plugin": "Local plugin files changed. Review local changes before using this plugin again." } } }));
  expect(visibleText(renderer)).toContain("Needs review");
  expect(visibleText(renderer)).toContain("Review local changes");
  inspected = inspection({ sourceUri: source, sourceRevision: null, digest: "c".repeat(64), requiresAuthorization: true, mcpServers: [mcpInspection()] });
  returnedSnapshot = registrySnapshot({ "demo-plugin": { ...record, digest: "c".repeat(64) } });
  await act(async () => button(renderer, "Inspect update for demo-plugin").props.onClick());
  await act(async () => button(renderer, "Update demo-plugin to inspected revision").props.onClick());
  expect(calls.find((call) => call.command === "extensions_update")?.args).toEqual({ source, revision: null, expectedDigest: "c".repeat(64) });
  expect(visibleText(renderer)).toContain("Registered the reviewed local files");
  returnedSnapshot = registrySnapshot();
  await act(async () => button(renderer, "Uninstall demo-plugin").props.onClick());
  expect(visibleText(renderer)).toContain("Confirm removal (keep files)");
  await act(async () => button(renderer, "Confirm uninstall demo-plugin").props.onClick());
  expect(visibleText(renderer)).toContain("Original files were left unchanged.");
  await act(async () => renderer.unmount());
});

test("skills-only plugins can be explicitly installed and enabled in one reviewed action", async () => {
  installResponse = registrySnapshot({ "demo-plugin": pluginRecord({ enabled: false }) });
  enableResponse = registrySnapshot({ "demo-plugin": pluginRecord({ enabled: true }) });
  const renderer = await mountPanel();
  await act(async () => renderer.root.findByProps({ "aria-label": "Extension source" })
    .props.onChange({ target: { value: "https://github.com/example/demo-plugin" } }));
  await act(async () => button(renderer, "Inspect source").props.onClick());
  expect(button(renderer, "Install and enable inspected extension")).toBeDefined();
  await act(async () => button(renderer, "Install and enable inspected extension").props.onClick());
  const commands = calls.filter((call) => call.command === "extensions_install" || call.command === "extensions_plugin_set_enabled");
  expect(commands.map((call) => call.command)).toEqual(["extensions_install", "extensions_plugin_set_enabled"]);
  expect(commands[1].args).toEqual({ id: "demo-plugin", enabled: true });
  expect(visibleText(renderer)).toContain("Its skills are ready to use.");
  expect(visibleText(renderer)).toContain("On · ready to use");
  await act(async () => renderer.unmount());
});

test("inspection lets users install only chosen skills and passes the exact selected names", async () => {
  inspected = inspection({ skills: ["alpha", "beta", "gamma"] });
  const renderer = await mountPanel();
  await act(async () => renderer.root.findByProps({ "aria-label": "Extension source" })
    .props.onChange({ target: { value: "https://github.com/example/demo-plugin" } }));
  await act(async () => button(renderer, "Inspect source").props.onClick());
  expect(visibleText(renderer)).toContain("Choose which skills to install (3 of 3)");
  await act(async () => renderer.root.findByProps({ "aria-label": "Install skill beta" }).props.onChange({ target: { checked: false } }));
  await act(async () => button(renderer, "Install inspected extension").props.onClick());
  expect(calls.find((call) => call.command === "extensions_install")?.args).toMatchObject({
    selectedSkills: ["alpha", "gamma"],
  });
  await act(async () => renderer.unmount());
});

test("executable-hook plugins cannot use the combined install-and-enable action", async () => {
  inspected = inspection({ hooks: [processHook()], executableHooks: 1, requiresAuthorization: true });
  const renderer = await mountPanel();
  await act(async () => renderer.root.findByProps({ "aria-label": "Extension source" })
    .props.onChange({ target: { value: "https://github.com/example/demo-plugin" } }));
  await act(async () => button(renderer, "Inspect source").props.onClick());
  expect(renderer.root.findAllByProps({ "aria-label": "Install and enable inspected extension" })).toHaveLength(0);
  expect(button(renderer, "Install inspected extension")).toBeDefined();
  await act(async () => renderer.unmount());
});

test("a disabled plugin is enabled after its actual hooks and MCP launcher are reviewed", async () => {
  useExtensionsStore.setState({ snapshot: registrySnapshot({ "demo-plugin": pluginRecord({ manifest: manifest("demo-plugin", "hooks/hooks.json", "mcp/.mcp.json") }) }) });
  inspected = inspection({
    hooks: [processHook()],
    executableHooks: 1,
    mcpServers: [mcpInspection(), {
      id: "demo-plugin-remote",
      name: "Remote service",
      transport: "http",
      command: "",
      args: [],
      url: "https://user:password-value@example.com/mcp?access_token=url-secret-value",
      environmentVariables: [],
      enabledByDefault: false,
    }],
    requiresAuthorization: true,
    diagnostics: ["Executable hooks require exact-content approval before they can run"],
  });
  returnedSnapshot = registrySnapshot({ "demo-plugin": pluginRecord({ enabled: true }) });
  const renderer = await mountPanel();

  await act(async () => button(renderer, "Review demo-plugin before enabling").props.onClick());
  expect(calls.find((call) => call.command === "extensions_inspect_installed")?.args).toEqual({ id: "demo-plugin" });
  expect(calls.some((call) => call.command === "extensions_inspect")).toBe(false);
  const reviewed = serialized(renderer);
  expect(reviewed).toContain("focus");
  expect(reviewed).toContain("commands/review.md");
  expect(reviewed).toContain("before-tool");
  expect(reviewed).toContain("PreToolUse");
  expect(reviewed).toContain("node hook.js --token=[redacted]");
  expect(reviewed).toContain("Separate exact-content approval required");
  expect(reviewed).toContain("Search server");
  expect(reviewed).toContain("node server.js --api-key [redacted]");
  expect(reviewed).toContain("SEARCH_API_KEY");
  expect(visibleText(renderer)).toContain("Enabled by default: no");
  expect(reviewed).toContain("https://[redacted]@example.com/mcp?access_token=[redacted]");
  expect(reviewed).not.toContain("hook-secret-value");
  expect(reviewed).not.toContain("mcp-secret-value");
  expect(reviewed).not.toContain("password-value");
  expect(reviewed).not.toContain("url-secret-value");

  await act(async () => button(renderer, "Enable demo-plugin").props.onClick());
  expect(calls.find((call) => call.command === "extensions_plugin_set_enabled")?.args).toEqual({ id: "demo-plugin", enabled: true });
  expect(serialized(renderer)).toContain("before-tool");
  expect(serialized(renderer)).toContain("Separate exact-content approval required");
  await act(async () => renderer.unmount());
});

test("newly installed skill packs explain the off state once and collapse their skills", async () => {
  const id = "mattpocock-skills";
  const entries = Array.from({ length: 27 }, (_, index) => ({
    id: `${id}:skill-${index}`, kind: "skill" as const, ownerPluginId: id,
    valid: true, enabled: false, diagnostics: [], description: `Skill description ${index}`,
  }));
  useExtensionsStore.setState({ snapshot: {
    ...registrySnapshot({ [id]: pluginRecord({ manifest: manifest(id) }) }),
    entries,
  } });
  const renderer = await mountPanel();
  const result = visibleText(renderer);
  expect(result).toContain("This plugin is installed, but switched off.");
  expect(result).toContain("27 skills will become available");
  expect(result).toContain("Browse included skills and commands (27)");
  expect(result).not.toContain("27 disabled");
  expect(renderer.root.findAllByType("details").some((item) =>
    visibleTextContent(item.props.children).includes("Browse included skills and commands (27)") &&
    !item.props.open)).toBe(true);
  await act(async () => renderer.unmount());
});

function visibleTextContent(children: unknown): string {
  if (typeof children === "string" || typeof children === "number") return String(children);
  if (Array.isArray(children)) return children.map(visibleTextContent).join("");
  if (children && typeof children === "object" && "props" in children)
    return visibleTextContent((children as { props: { children: unknown } }).props.children);
  return "";
}

test("local plugin review displays ordinary paths while update retains the canonical source", async () => {
  const source = String.raw`\\?\C:\fixtures\rea`;
  const launcher = String.raw`\\?\C:\fixtures\installed plugins\rea\scripts\plugin-mcp-launcher.mjs`;
  const unc = String.raw`\\?\UNC\server\share\hook.js`;
  const record = pluginRecord({ sourceUri: source, sourceRevision: null });
  useExtensionsStore.setState({ snapshot: registrySnapshot({ "demo-plugin": record }) });
  inspected = inspection({ sourceUri: source, sourceRevision: null, hooks: [{ ...processHook(), command: ["node", unc] }], mcpServers: [{ ...mcpInspection(), args: [launcher, "7.0.0"] }], requiresAuthorization: true });
  const renderer = await mountPanel();
  expect(visibleText(renderer)).toContain(String.raw`C:\fixtures\rea`);
  await act(async () => button(renderer, "Review demo-plugin before enabling").props.onClick());
  expect(renderer.root.findByProps({ "aria-label": "Extension source" }).props.value).toBe(String.raw`C:\fixtures\rea`);
  expect(visibleText(renderer)).toContain(String.raw`node C:\fixtures\installed plugins\rea\scripts\plugin-mcp-launcher.mjs 7.0.0`);
  expect(visibleText(renderer)).toContain(String.raw`node \\server\share\hook.js`);
  expect(visibleText(renderer)).not.toContain(String.raw`\\?\E:`);
  expect(visibleText(renderer)).not.toContain(String.raw`\\?\UNC`);
  expect(useExtensionsStore.getState().snapshot?.plugins["demo-plugin"]).toEqual(record);
  await act(async () => button(renderer, "Select demo-plugin").props.onClick());
  await act(async () => button(renderer, "Inspect update for demo-plugin").props.onClick());
  expect(calls.find((call) => call.command === "extensions_inspect")?.args).toEqual({ source });
  returnedSnapshot = registrySnapshot({ "demo-plugin": record });
  await act(async () => button(renderer, "Update demo-plugin to inspected revision").props.onClick());
  expect(calls.find((call) => call.command === "extensions_update")?.args).toEqual({ source, revision: null, expectedDigest: record.digest });
  await act(async () => renderer.unmount());
});

test("update is bound to the digest and revision shown by inspection", async () => {
  useExtensionsStore.setState({ snapshot: registrySnapshot({ "demo-plugin": pluginRecord({ enabled: true }) }) });
  inspected = inspection({
    sourceRevision: "fedcba9876543210fedcba9876543210fedcba98",
    digest: "c".repeat(64),
  });
  returnedSnapshot = registrySnapshot({ "demo-plugin": pluginRecord({ enabled: true, digest: "c".repeat(64) }) });
  const renderer = await mountPanel();

  await act(async () => button(renderer, "Inspect update for demo-plugin").props.onClick());
  await act(async () => button(renderer, "Update demo-plugin to inspected revision").props.onClick());
  expect(calls.find((call) => call.command === "extensions_update")?.args).toEqual({
    source: "https://github.com/example/demo-plugin",
    revision: "fedcba9876543210fedcba9876543210fedcba98",
    expectedDigest: "c".repeat(64),
  });
  await act(async () => renderer.unmount());
});

test("user-scope always-on starts off and changes only from the returned registry snapshot", async () => {
  useExtensionsStore.setState({ snapshot: registrySnapshot({ "demo-plugin": pluginRecord({ manifest: manifest("demo-plugin", null, null, "user", true) }) }) });
  returnedSnapshot = registrySnapshot({ "demo-plugin": pluginRecord({ manifest: manifest("demo-plugin", null, null, "user", true) }) }, { "demo-plugin:always-on": true });
  const renderer = await mountPanel();
  const toggle = () => renderer.root.findByProps({ "aria-label": "Always-on for demo-plugin" });

  expect(toggle().props.checked).toBe(false);
  await act(async () => toggle().props.onChange({ target: { checked: true } }));
  expect(calls.find((call) => call.command === "extensions_set_always_on")?.args).toEqual({ id: "demo-plugin", enabled: true });
  expect(toggle().props.checked).toBe(true);
  await act(async () => renderer.unmount());
});

test("always-on stays off when the returned snapshot does not confirm the change", async () => {
  useExtensionsStore.setState({ snapshot: registrySnapshot({ "demo-plugin": pluginRecord() }) });
  returnedSnapshot = registrySnapshot({ "demo-plugin": pluginRecord() });
  const renderer = await mountPanel();
  const toggle = () => renderer.root.findByProps({ "aria-label": "Always-on for demo-plugin" });

  await act(async () => toggle().props.onChange({ target: { checked: true } }));
  expect(toggle().props.checked).toBe(false);
  expect(serialized(renderer)).toContain("The backend did not confirm the always-on state for demo-plugin.");
  await act(async () => renderer.unmount());
});

test("session-scope always-on sends only the active surface session id", async () => {
  surfaceSession = { incognito: false, sessionId: "session-42", incognitoSessionId: null };
  useExtensionsStore.setState({ snapshot: registrySnapshot({ "demo-plugin": pluginRecord({ manifest: manifest("demo-plugin", null, null, "session") }) }) });
  returnedSnapshot = registrySnapshot({ "demo-plugin": pluginRecord({ manifest: manifest("demo-plugin", null, null, "session") }) }, { "demo-plugin:always-on:session-42": true });
  const renderer = await mountPanel();
  const toggle = button(renderer, "Always-on for demo-plugin in this session");

  await act(async () => toggle.props.onChange({ target: { checked: true } }));
  expect(calls.find((call) => call.command === "extensions_set_always_on")?.args).toEqual({ id: "demo-plugin", enabled: true, sessionId: "session-42" });
  expect(button(renderer, "Always-on for demo-plugin in this session").props.checked).toBe(true);
  await act(async () => renderer.unmount());
});

test("session-scope always-on is hidden when the panel has no actual session owner", async () => {
  useExtensionsStore.setState({ snapshot: registrySnapshot({ "demo-plugin": pluginRecord({ manifest: manifest("demo-plugin", null, null, "session") }) }) });
  const renderer = await mountPanel();

  expect(renderer.root.findAllByProps({ "aria-label": "Always-on for demo-plugin in this session" })).toHaveLength(0);
  expect(serialized(renderer)).toContain("Session-scoped control requires an active session.");
  expect(calls.some((call) => call.command === "extensions_set_always_on")).toBe(false);
  await act(async () => renderer.unmount());
});

test("verification displays the backend verdict and diagnostics", async () => {
  useExtensionsStore.setState({ snapshot: registrySnapshot({ "demo-plugin": pluginRecord() }) });
  const renderer = await mountPanel();

  await act(async () => button(renderer, "Verify demo-plugin").props.onClick());
  expect(serialized(renderer)).toContain("Verification failed");
  expect(serialized(renderer)).toContain("installed package digest does not match its pinned record");
  await act(async () => renderer.unmount());
});

test("installed executable hook approval requires review, exact digest, and supports revocation", async () => {
  useExtensionsStore.setState({ snapshot: registrySnapshot({
    "demo-plugin": pluginRecord({ enabled: true, manifest: manifest("demo-plugin", "hooks/hooks.json") }),
  }) });
  hookReviews = [{ hook: processHook(), digest: "b".repeat(64), approved: false }];
  const renderer = await mountPanel();

  expect(renderer.root.findAllByProps({ "aria-label": "Approve executable hook before-tool" })).toHaveLength(0);
  await act(async () => button(renderer, "Review installed hooks for demo-plugin").props.onClick());
  expect(serialized(renderer)).toContain("Execution blocked: exact-content approval required");
  expect(visibleText(renderer)).toContain("b".repeat(64));
  expect(serialized(renderer)).not.toContain("hook-secret-value");

  await act(async () => button(renderer, "Approve executable hook before-tool").props.onClick());
  expect(calls.find((call) => call.command === "extensions_set_hook_approval")?.args).toEqual({
    id: "demo-plugin", hookId: "before-tool", expectedDigest: "b".repeat(64), approved: true,
  });
  expect(serialized(renderer)).toContain("Exact-content approval active");
  await act(async () => button(renderer, "Revoke executable hook before-tool").props.onClick());
  expect(calls.filter((call) => call.command === "extensions_set_hook_approval").at(-1)?.args).toMatchObject({ approved: false });
  expect(serialized(renderer)).toContain("Execution blocked: exact-content approval required");
  await act(async () => renderer.unmount());
});

test("uninstall requires confirmation and only then calls the backend", async () => {
  useExtensionsStore.setState({ snapshot: registrySnapshot({ "demo-plugin": pluginRecord() }) });
  returnedSnapshot = registrySnapshot();
  const renderer = await mountPanel();

  await act(async () => button(renderer, "Uninstall demo-plugin").props.onClick());
  expect(calls.some((call) => call.command === "extensions_uninstall")).toBe(false);
  await act(async () => button(renderer, "Confirm uninstall demo-plugin").props.onClick());
  expect(calls.find((call) => call.command === "extensions_uninstall")?.args).toEqual({ id: "demo-plugin" });
  await act(async () => renderer.unmount());
});
