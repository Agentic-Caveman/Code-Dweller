import { describe, expect, it } from "vitest";
import {
  createEditor,
  $getRoot,
  $createParagraphNode,
  $createTextNode,
  $createLineBreakNode,
} from "lexical";
import { SlashCommandNode, $createSlashCommandNode } from "./SlashCommandNode";
import { getPlainTextSelectionInfo, setPlainTextCaret } from "./composerSelection";

describe("composerSelection helpers", () => {
  it("calculates correct plain text caret offset across multiline lines", () => {
    const editor = createEditor({ nodes: [SlashCommandNode] });

    editor.update(() => {
      const root = $getRoot();
      root.clear();

      const paragraph = $createParagraphNode();
      const line1 = $createTextNode("hello");
      const br = $createLineBreakNode();
      const line2 = $createTextNode("world");
      paragraph.append(line1, br, line2);
      root.append(paragraph);

      // Select offset 2 in line2 ("wo" -> total offset: 5 ('hello') + 1 ('\n') + 2 ('wo') = 8)
      line2.select(2, 2);

      const info = getPlainTextSelectionInfo();
      expect(info).not.toBeNull();
      expect(info?.caret).toBe(8);
      expect(info?.collapsed).toBe(true);
    });
  });

  it("calculates correct offset when selection is after a SlashCommandNode entity", () => {
    const editor = createEditor({ nodes: [SlashCommandNode] });

    editor.update(() => {
      const root = $getRoot();
      root.clear();

      const paragraph = $createParagraphNode();
      const chip = $createSlashCommandNode("example-skill", "/example-skill");
      const trailing = $createTextNode(" execute task");
      paragraph.append(chip, trailing);
      root.append(paragraph);

      // Select after the chip: the caret is the chip's serialized length plus
      // the offset into the trailing text ('/example-skill'.length = 14, + 8).
      trailing.select(8, 8);

      const info = getPlainTextSelectionInfo();
      expect(info).not.toBeNull();
      expect(info?.caret).toBe("/example-skill".length + 8);
    });
  });

  it("sets plain text caret precisely at target offset across line breaks", () => {
    const editor = createEditor({ nodes: [SlashCommandNode] });

    editor.update(() => {
      const root = $getRoot();
      root.clear();

      const paragraph = $createParagraphNode();
      const line1 = $createTextNode("alpha");
      const br = $createLineBreakNode();
      const line2 = $createTextNode("beta");
      paragraph.append(line1, br, line2);
      root.append(paragraph);

      // Target offset 8: 'alpha' (5) + '\n' (1) + 'be' (2) = 8
      setPlainTextCaret(root, 8);

      const info = getPlainTextSelectionInfo();
      expect(info?.caret).toBe(8);
    });
  });
});
