import { expect, test } from "bun:test";
import { pluginAiSetupPrompt } from "./pluginAiSetupPrompt";

test("creates a source-specific Code Dweller prompt without selecting a model", () => {
  const prompt = pluginAiSetupPrompt({
    kind: "github",
    source: "  https://github.com/example/example-plugin  ",
  });
  expect(prompt).toContain("GitHub repository: https://github.com/example/example-plugin");
  expect(prompt).toContain("install and configure a third-party plugin for Code Dweller");
  expect(prompt).toContain("Check what was actually registered and works");
  expect(prompt).toContain("Ask for approval when an action requires it");
  expect(prompt).not.toContain("use GPT");
});

test("existing plugin prompt references its installed identity and local folder", () => {
  const prompt = pluginAiSetupPrompt({
    kind: "directory", source: "C:\\plugins\\local-tool", pluginId: "local-tool", installed: true,
  });
  expect(prompt).toContain("finish installing and configuring");
  expect(prompt).toContain("Plugin: local-tool");
  expect(prompt).toContain("Local folder: C:\\plugins\\local-tool");
});

test("a missing source cannot produce a generic misleading setup instruction", () => {
  expect(() => pluginAiSetupPrompt({ kind: "git", source: "  " })).toThrow("Enter a plugin");
});
