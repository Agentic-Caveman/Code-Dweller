import { describe, expect, it } from "vitest";
import { createEditor, $getRoot, $createParagraphNode, $createTextNode } from "lexical";
import { SlashCommandNode, $createSlashCommandNode, $isSlashCommandNode } from "./SlashCommandNode";

describe("SlashCommandNode", () => {
  const editor = createEditor({ nodes: [SlashCommandNode] });

  it("has type slash-command, is a text entity node, and is in token mode", () => {
    editor.update(() => {
      const node = $createSlashCommandNode("example-skill");
      expect(SlashCommandNode.getType()).toBe("slash-command");
      expect(node.getType()).toBe("slash-command");
      expect(node.isTextEntity()).toBe(true);
      expect(node.isToken()).toBe(true);
    });
  });

  it("preserves literal command text in getTextContent", () => {
    editor.update(() => {
      const node = $createSlashCommandNode("plan", "/plan");
      expect(node.getTextContent()).toBe("/plan");
    });
  });

  it("exports and imports JSON correctly", () => {
    editor.update(() => {
      const node = $createSlashCommandNode("check-repo", "/check-repo");
      const json = node.exportJSON();
      expect(json.commandName).toBe("check-repo");
      expect(json.text).toBe("/check-repo");

      const imported = SlashCommandNode.importJSON(json);
      expect(imported.__commandName).toBe("check-repo");
      expect(imported.getTextContent()).toBe("/check-repo");
      expect(imported.isToken()).toBe(true);
    });
  });

  it("behaves as an atomic token node during deletion", () => {
    editor.update(() => {
      const root = $getRoot();
      root.clear();

      const paragraph = $createParagraphNode();
      const chip = $createSlashCommandNode("plan", "/plan");
      const text = $createTextNode(" args");
      paragraph.append(chip, text);
      root.append(paragraph);

      expect($isSlashCommandNode(chip)).toBe(true);
      expect(chip.isToken()).toBe(true);

      // Remove the chip as an atomic unit
      chip.remove();

      expect(root.getTextContent()).toBe(" args");
    });
  });
});
