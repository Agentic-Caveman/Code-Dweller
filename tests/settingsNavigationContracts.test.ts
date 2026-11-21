import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";

const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
const mccSource = readFileSync(new URL("../src/components/ModelControlCenter.tsx", import.meta.url), "utf8");

describe("settings section navigation", () => {
  test("the Settings sidebar names the sections that actually remain in Settings", () => {
    for (const label of [
      "Personalization",
      "Session Trash",
      "Data Portability",
      "Permissions",
      "Danger Zone",
    ]) {
      expect(appSource).toContain(`label: "${label}"`);
    }

    // Workspace settings now live under Personalization, not a separate sidebar entry.
    expect(appSource).not.toContain('label: "Workspace"');
    expect(appSource).not.toContain('label: "What you know"');
    expect(appSource).toContain("onClick={() => onSelect(item.id)}");
    expect(appSource).toContain("data-settings-section={activeSection}");
  });

  test("language server controls are no longer mounted from Settings", () => {
    expect(appSource).not.toContain('label: "Language Servers"');
    expect(appSource).not.toContain("function LanguageServerSettings");
    expect(appSource).not.toContain("<ProjectLspCheckbox");
    expect(appSource).not.toContain("<ProjectLspServerOverrides");
  });

  test("MCC owns project opt-in and language tooling", () => {
    const mccLspStart = mccSource.indexOf('id: "language-server-protocol"');
    expect(mccLspStart).toBeGreaterThan(-1);
    expect(mccSource.slice(mccLspStart)).toContain('label: "Language Server Protocol"');
    expect(mccSource).toContain("<ProjectLspIntegration />");
  });

  test("integration-owned settings are no longer mounted from Settings", () => {
    expect(appSource).not.toContain("<ExecutionCapacitySettingsCard");
    expect(appSource).not.toContain("<TtsSettingsCard");
    expect(appSource).not.toContain("<MessagingSettingsCard");
  });

  test("Auto Compact exposes the persisted threshold choices instead of the legacy 75% toggle", () => {
    expect(appSource).toContain('data-auto-compact-threshold');
    expect(appSource).toContain('{ value: "off", label: "Off" }');
    expect(appSource).toContain('{ value: "75", label: "75%" }');
    expect(appSource).toContain('{ value: "85", label: "85%" }');
    expect(appSource).toContain('{ value: "95", label: "95%" }');
    expect(appSource).not.toContain('label="Auto-compact at 75% context"');
  });
});

describe("MCC integration section navigation", () => {
  test("exposes the requested integration destinations", () => {
    for (const label of [
      "Web Search",
      "Local Runtime & Engines",
      "MCP Servers",
      "Language Server Protocol",
      "Messaging Bridges",
      "Voice Engines · Speech to Text",
      "Voice Engines · Text to Speech",
    ]) {
      expect(mccSource).toContain(`label: "${label}"`);
    }

    expect(mccSource).toContain("onClick={() => setActiveSection(item.id)}");
    expect(mccSource).toContain("data-integration-section={activeSection}");
  });

  test("loads remote and integration state only for the selected section", () => {
    expect(mccSource).toContain('if (activeSection === "web-search")');
    expect(mccSource).toContain('if (activeSection === "messaging-bridges")');
    expect(mccSource).toContain('if (activeSection === "voice-stt" || activeSection === "voice-tts")');
    expect(mccSource).toContain('{activeSection === "mcp-servers" && (');
    expect(mccSource).toContain('{activeSection === "local-runtime" && (');
  });

  test("moved controls live with their owning integration sections", () => {
    expect(mccSource).toContain("<ExecutionCapacityIntegrationsCard");
    expect(mccSource).toContain('label="Send speech straight to agent"');
    expect(mccSource).toContain('label="Auto read aloud"');
    expect(mccSource).toContain('label="System voice"');
    expect(mccSource).toContain('data-messaging-quickstart');
    expect(mccSource).toContain('data-messaging-expand-allowlist');
  });
});
