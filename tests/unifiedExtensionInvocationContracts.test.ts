import { expect, test } from "bun:test";
import { qualifiedExtensionName } from "../src/lib/slashCommands";
import type { ExtensionEntry } from "../src/ipc/extensions";

function entry(id: string, origin: string, namespace = origin): ExtensionEntry {
  return { id, kind: "skill", namespace, origin, packagePath: "", enabled: true,
    valid: true, diagnostics: [], digest: "digest", registryRevision: 1, description: "Use this skill", disableModelInvocation: false };
}

test("builtin and manual skill references retain their canonical invocation names", () => {
  expect(qualifiedExtensionName(entry("code-dweller-guide", "builtin"))).toBe("code-dweller-guide");
  expect(qualifiedExtensionName(entry("test-skill", "user"))).toBe("test-skill");
});

test("plugin skill reference retains its stable package namespace", () => {
  expect(qualifiedExtensionName(entry("example:review", "plugin", "example"))).toBe("example:review");
});
