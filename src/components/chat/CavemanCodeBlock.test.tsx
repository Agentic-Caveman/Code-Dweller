import { describe, expect, it, vi } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import TestRenderer, { act } from "react-test-renderer";
import { CavemanCodeBlock, CODE_BLOCK_VISIBLE_LINES } from "./CavemanCodeBlock";

vi.mock("../../lib/shikiHighlighter", () => ({
  requestDocumentHighlight: () => null,
}));

describe("shared Caveman code blocks", () => {
  it("shows a 24-line default viewport with language, wrap, copy and expand controls", () => {
    const code = Array.from({ length: 36 }, (_, i) => `line ${i + 1}`).join("\n");
    const html = renderToStaticMarkup(<CavemanCodeBlock codeString={code} language="rust" />);
    expect(CODE_BLOCK_VISIBLE_LINES).toBe(24);
    expect(html).toContain('data-visible-lines="24"');
    expect(html).toContain('data-word-wrap="false"');
    expect(html).toContain('data-view-control="code-wrap"');
    expect(html).not.toContain("No wrap");
    expect(html).toContain("Wrap");
    expect(html).toContain('aria-label="Expand code"');
    expect(html).toContain('aria-label="Copy code"');
    expect(html).toContain("line 36"); // The rest remains accessible by scrolling.
    expect(html).toContain('data-code-line-number="true"');
    expect(html).toContain("whitespace-nowrap");
    expect(html).toContain("overflow-wrap:normal");
    expect(html).toContain("504px");
  });

  it("makes word wrap a real user toggle, not a decorative control", async () => {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    let tree!: TestRenderer.ReactTestRenderer;
    await act(async () => { tree = TestRenderer.create(
      <CavemanCodeBlock codeString="one long line" language="rust" />,
    ); });
    const getWrap = () => tree.root.findByProps({ "data-control-option": "wrap" });
    expect(getWrap().props["aria-pressed"]).toBe(false);
    await act(async () => { getWrap().props.onClick(); });
    expect(getWrap().props["aria-pressed"]).toBe(true);
    expect(tree.root.findByProps({ "data-caveman-code-block": true }).props["data-word-wrap"]).toBe(true);
    await act(async () => { tree.unmount(); });
    vi.unstubAllGlobals();
  });
});
