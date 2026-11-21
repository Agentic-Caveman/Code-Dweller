import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import MarkdownViewRenderer from "./MarkdownViewRenderer";

const testReport = [
  "## Git status",
  "",
  "| Branch | main |",
  "| --- | --- |",
  "| Working tree | clean |",
  "",
  "## Failure",
  "",
  "```text",
  "assertion `left == right` failed",
  " left: 0",
  " right: 7",
  "```",
].join("\n");

describe("shared Markdown presentation", () => {
  it("keeps small data tables native and retains their controls", () => {
    const html = renderToStaticMarkup(<MarkdownViewRenderer markdown={testReport} />);
    expect(html).toContain("dw-markdown-surface");
    expect(html).toContain('data-streamdown="table-wrapper"');
    expect(html).toContain("Copy table");
    expect(html).toContain("Working tree");
    expect(html).toContain("clean");
  });

  it("identifies terminal assertions separately from source-language code fences", () => {
    const html = renderToStaticMarkup(<MarkdownViewRenderer markdown={testReport} />);
    expect(html).toContain('data-streamdown="code-block"');
    expect(html).toContain('data-language="test-output"');
    expect(html).toContain("right: 7");

    const rust = renderToStaticMarkup(<MarkdownViewRenderer markdown={"```rust\nfn main() {}\n```"} />);
    expect(rust).toContain('data-language="rust"');
    expect(rust).not.toContain('data-language="test-output"');
  });

  it("sizes inline code relative to the surrounding text in tables and prose", () => {
    const html = renderToStaticMarkup(<MarkdownViewRenderer markdown={"| Value |\n| --- |\n| `src/App.tsx` |\n\n`outside.md`"} />);
    expect(html.match(/text-\[0\.94em\]/g)).toHaveLength(2);
    expect(html).not.toContain("text-body");
  });
});
