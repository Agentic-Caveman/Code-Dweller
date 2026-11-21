import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { SLASH_COMMANDS } from "../src/lib/slashCommands";

const root = resolve(import.meta.dir, "..");
const references = "src-tauri/resources/skills/code-dweller-guide/references";
const read = (path: string) => readFileSync(resolve(root, path), "utf8");
const mapping = JSON.parse(read(`${references}/source-map.json`)) as {
  version: number;
  slashCommands: string[];
  dataDirectories: string[];
  toolFamilies: string[];
  configFiles: { extensions: string; mcp: string };
  sources: Array<{ source: string; reference: string; anchors: string[] }>;
};

describe("built-in environment guide source mapping", () => {
  test("command catalog changes require a documentation review", () => {
    expect(SLASH_COMMANDS.map(command => command.name)).toEqual(mapping.slashCommands);
  });

  test("data directory changes require a documentation review", () => {
    const source = read("src-tauri/src/paths.rs");
    const block = source.split("const APP_DATA_DIRS:")[1]?.split("];", 1)[0] ?? "";
    expect([...block.matchAll(/"([^"]+)"/g)].map(match => match[1])).toEqual(mapping.dataDirectories);
  });

  test("tool discovery families require a documentation review", () => {
    const source = read("src-tauri/src/tools.rs");
    const block = source.split("pub(crate) const CAVE_TOOL_FAMILIES:")[1]?.split("];", 1)[0] ?? "";
    const mcpFamily = source.match(/pub\(crate\) const CAVE_MCP_TOOL_FAMILY: &str = "([^"]+)"/)?.[1];
    const declared = [...block.matchAll(/"([^"]+)"/g)].map(match => match[1]);
    if (block.includes("CAVE_MCP_TOOL_FAMILY") && mcpFamily) declared.push(mcpFamily);
    expect(declared).toEqual(mapping.toolFamilies);
    const reference = read(`${references}/verification.md`);
    for (const family of mapping.toolFamilies) expect(reference).toContain(`\`${family}\``);
  });

  test("extension config filename changes require a documentation review", () => {
    const registry = read("src-tauri/src/extension_registry.rs");
    const mcp = read("src-tauri/src/mcp.rs");
    expect(registry.match(/paths\.config\.join\("([^"]+)"\)/)?.[1]).toBe(mapping.configFiles.extensions);
    expect(mcp.match(/const CONFIG_FILE: &str = "([^"]+)"/)?.[1]).toBe(mapping.configFiles.mcp);
    const guide = read(`${references}/extensions.md`);
    for (const filename of Object.values(mapping.configFiles)) expect(guide).toContain(filename);
  });

  test("documented implementation anchors exist in both the source and reference", () => {
    expect(mapping.version).toBe(1);
    for (const item of mapping.sources) {
      const source = read(item.source);
      const reference = read(`${references}/${item.reference}`);
      for (const anchor of item.anchors) {
        expect(source.toLowerCase()).toContain(anchor.toLowerCase());
        expect(reference.toLowerCase()).toContain(anchor.toLowerCase());
      }
    }
  });

  test("guide remains a real package with references and no permission promises", () => {
    const guide = read("src-tauri/resources/skills/code-dweller-guide/SKILL.md");
    expect(guide).toContain("name: code-dweller-guide");
    expect(guide).toContain("references/environment.md");
    expect(read(`${references}/environment.md`)).not.toContain("everything runs");
  });
});
