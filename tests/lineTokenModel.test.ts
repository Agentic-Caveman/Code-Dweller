import { describe, expect, test } from "bun:test";
import { highlightLines, maxLineLength } from "../src/lib/lineTokenModel";

function lineText(lines: ReturnType<typeof highlightLines>, index: number): string {
  return lines[index].map((token) => token.text).join("");
}

describe("lineTokenModel", () => {
  test("preserves line count and reconstructs source text exactly", () => {
    const code = "const a = 1;\n\nfunction b() {\n  return a;\n}\n";
    const lines = highlightLines(code, "typescript");
    expect(lines.length).toBe(6);
    expect(lines[1]).toEqual([]);
    for (let i = 0; i < lines.length; i++) {
      expect(lineText(lines, i)).toBe(code.split("\n")[i]);
    }
  });

  test("tokens spanning multiple lines are split per line and keep their class", () => {
    const code = "const s = `first\nsecond`;";
    const lines = highlightLines(code, "typescript");
    expect(lines.length).toBe(2);
    const openingToken = lines[0].find((token) => token.text.includes("first"));
    const closingToken = lines[1].find((token) => token.text.includes("second"));
    expect(openingToken?.className).toBeTruthy();
    expect(closingToken?.className).toBeTruthy();
    expect(closingToken?.className).toBe(openingToken?.className);
  });

  test("unknown or plain languages fall back to untokenized lines", () => {
    const lines = highlightLines("hello\nworld", "not-a-language");
    expect(lines).toEqual([[{ text: "hello" }], [{ text: "world" }]]);
    expect(highlightLines("x", "text")).toEqual([[{ text: "x" }]]);
  });

  test("tsx is registered and CRLF input is normalized", () => {
    const lines = highlightLines("const x = <div>{1}</div>;\r\nexport default x;", "tsx");
    expect(lines.length).toBe(2);
    expect(lineText(lines, 1)).toBe("export default x;");
  });

  test("maxLineLength reports the longest line in characters", () => {
    const lines = highlightLines("ab\nabcdef\nabc", "typescript");
    expect(maxLineLength(lines)).toBe(6);
  });
});
