import { describe, expect, it } from "vitest";
import { splitStandaloneMarkdownCode } from "./cavemanMarkdownCodeSections";

describe("OpenUI markdown code sections", () => {
  it("isolates complete standalone fences and keeps ordinary Markdown intact", () => {
    expect(splitStandaloneMarkdownCode(
      "Description with [source](https://example.com).\n\n```rust\nfn main() {}\n```\n\nFurther text.",
    )).toEqual([
      { kind: "markdown", text: "Description with [source](https://example.com).\n\n" },
      { kind: "code", language: "rust", code: "fn main() {}" },
      { kind: "markdown", text: "\n\nFurther text." },
    ]);
  });

  it("handles tilde fences and longer delimiters without mispairing", () => {
    expect(splitStandaloneMarkdownCode("~~~~js\nconsole.log(1)\n~~~~")).toEqual([
      { kind: "code", language: "js", code: "console.log(1)" },
    ]);
  });

  it("leaves unfinished and nested fences for the official Markdown renderer", () => {
    for (const input of ["before\n```js\ncode", "    ```js\ncode\n    ```"]) {
      expect(splitStandaloneMarkdownCode(input)).toEqual([{ kind: "markdown", text: input }]);
    }
  });
});
