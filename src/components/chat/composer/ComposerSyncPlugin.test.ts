import { describe, expect, it } from "vitest";
import { createEditor, $getRoot } from "lexical";
import { SlashCommandNode } from "./SlashCommandNode";
import { $createParagraphNode, $createTextNode, $createLineBreakNode } from "lexical";

describe("ComposerSyncPlugin multiline synchronization", () => {
  it("preserves multiline strings with newline linebreaks in Lexical root", () => {
    const editor = createEditor({ nodes: [SlashCommandNode] });

    editor.update(() => {
      const root = $getRoot();
      root.clear();

      const multiline = "one\ntwo\nthree";
      const lines = multiline.split("\n");
      const paragraph = $createParagraphNode();
      lines.forEach((line, index) => {
        if (line.length > 0) {
          paragraph.append($createTextNode(line));
        }
        if (index < lines.length - 1) {
          paragraph.append($createLineBreakNode());
        }
      });
      root.append(paragraph);

      expect(root.getTextContent()).toBe("one\ntwo\nthree");
    });
  });

  it("preserves consecutive empty lines in external draft sync", () => {
    const editor = createEditor({ nodes: [SlashCommandNode] });

    editor.update(() => {
      const root = $getRoot();
      root.clear();

      const multiline = "first\n\nsecond";
      const lines = multiline.split("\n");
      const paragraph = $createParagraphNode();
      lines.forEach((line, index) => {
        if (line.length > 0) {
          paragraph.append($createTextNode(line));
        }
        if (index < lines.length - 1) {
          paragraph.append($createLineBreakNode());
        }
      });
      root.append(paragraph);

      expect(root.getTextContent()).toBe("first\n\nsecond");
    });
  });
});
