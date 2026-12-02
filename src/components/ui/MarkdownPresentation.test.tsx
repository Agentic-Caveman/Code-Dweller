import { describe, expect, it, vi } from "vitest";
import { act, create } from "react-test-renderer";
import { openUrl } from "@tauri-apps/plugin-opener";
import { renderToStaticMarkup } from "react-dom/server";
import MarkdownViewRenderer from "./MarkdownViewRenderer";
import ChatMessageMarkdownRenderer from "../chat/ChatMessageMarkdownRenderer";

vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn().mockResolvedValue(undefined) }));

vi.mock("../../stores/chatHistoryContext", () => ({
  useChatHistoryStoreForSurface: () => (selector: (state: unknown) => unknown) =>
    selector({ sessionId: "parent", workspaceRoot: "E:/repo" }),
}));
vi.mock("../../lib/openAgentRunSource", () => ({ openAgentRunSource: vi.fn().mockResolvedValue(undefined) }));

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
  it.each([true, false])("chat tables have no vertical height cap (streaming=%s)", (streaming) => {
    const content = ["| Item | Details |", "| --- | --- |", ...Array.from({ length: 30 }, (_, index) => `| ${index} | Long table content |`)].join("\n");
    const html = renderToStaticMarkup(<ChatMessageMarkdownRenderer streaming={streaming} content={content} />);
    expect(html).toContain('data-streamdown="table-wrapper"');
    expect(html).not.toContain("max-height:");
    expect(html).toContain("overflow-x-auto");
    expect(html.match(/<tr(?:\s|>)/g)).toHaveLength(31);
  });
  it("keeps small data tables native and retains their controls", () => {
    const html = renderToStaticMarkup(<MarkdownViewRenderer markdown={testReport} />);
    expect(html).toContain("dw-markdown-surface");
    expect(html).toContain('data-streamdown="table-wrapper"');
    expect(html).toContain("Copy table");
    expect(html).toContain("Working tree");
    expect(html).toContain("clean");
    expect(html).not.toContain("max-height:300px");
    expect(html).toContain("overflow-x-auto");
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


describe("Hugging Face model-card images", () => {
  const repo = "peculiar-ragdoll/Cyber-Tiel-Coder-35B-A3B-GGUF-MTP";
  const base = `https://huggingface.co/${repo}/resolve/main/`;
  it("resolves HTML, Markdown, and reference-style images from the selected repository", () => {
    const markdown = [
      '<p align="center"><img src="assets/cybertiel_banner_crt.gif" alt="CyberTiel" width="100%"></p>',
      '', '![Chart](./assets/chart.png)', '', '![Reference][chart]', '', '[chart]: assets/reference.webp',
      '', '![Remote](https://huggingface.co/other/repo/resolve/main/logo.png)',
    ].join("\n");
    const html = renderToStaticMarkup(<MarkdownViewRenderer markdown={markdown} huggingFaceRepo={repo} />);
    for (const path of ["assets/cybertiel_banner_crt.gif", "assets/chart.png", "assets/reference.webp"]) {
      expect(html).toContain(`src="${base}${path}"`);
    }
    expect(html).toContain('src="https://huggingface.co/other/repo/resolve/main/logo.png"');
    expect(html).toContain('alt="CyberTiel"');
  });
  it("keeps the sanitizer and blocks unsafe media destinations", () => {
    const markdown = '<img src="assets/ok.gif" onerror="alert(1)"><img src="javascript:alert(2)"><img src="file:///C:/secret.png"><img src="../../secret.png"><script>alert(3)</script>';
    const html = renderToStaticMarkup(<MarkdownViewRenderer markdown={markdown} huggingFaceRepo={repo} />);
    expect(html).toContain(`src="${base}assets/ok.gif"`);
    expect(html).not.toMatch(/onerror=|javascript:|file:\/\/\/|src="[^"]*secret\.png|<script/i);
  });
  it("resolves picture source candidates and does not rewrite ordinary Markdown surfaces", () => {
    const markdown = '<picture><source media="(min-width: 600px)" srcset="assets/chart.png 1x, assets/chart2.png 2x"><img src="assets/chart.png" alt="chart"></picture>';
    const html = renderToStaticMarkup(<MarkdownViewRenderer markdown={markdown} huggingFaceRepo={repo} />);
    expect(html).toContain(`${base}assets/chart.png 1x, ${base}assets/chart2.png 2x`);
    expect(html).toContain(`src="${base}assets/chart.png"`);
    expect(renderToStaticMarkup(<MarkdownViewRenderer markdown={markdown} />)).not.toContain(base);
  });
});


describe("Hugging Face model-card links", () => {
  const repo = "example/model-GGUF";
  const page = `https://huggingface.co/${repo}`;
  const markdown = [
    "[External](https://example.org/docs)",
    "[File](./docs/guide.md)",
    "[Hub](/collections/example/models)",
    "[Section](#usage)",
    "[Reference][ref]",
    "[ref]: README.md#notes",
    '<a href="https://example.org/about">HTML link</a>',
  ].join("\n\n");
  const destinations = ["https://example.org/docs", `${page}/blob/main/docs/guide.md`,
    "https://huggingface.co/collections/example/models", `${page}#usage`,
    `${page}/blob/main/README.md#notes`, "https://example.org/about"];

  it("renders web, repository-file, hub-root, section, reference and HTML links correctly", () => {
    const html = renderToStaticMarkup(<MarkdownViewRenderer markdown={markdown} huggingFaceRepo={repo} />);
    for (const url of destinations) expect(html).toContain(`href="${url}"`);
    expect(html).not.toContain("citation.invalid");
    expect(html).toContain('rel="noopener noreferrer"');
    expect(renderToStaticMarkup(<MarkdownViewRenderer markdown="[Source](src/main.rs#L12)" />)).toContain("citation.invalid");
  });

  it("does not reuse a previous repository's media or link resolver", () => {
    const content = "[File](README.md)\n\n![Chart](assets/chart.png)";
    for (const selectedRepo of ["other/first-GGUF", "other/second-GGUF", "other/first-GGUF"]) {
      const selectedPage = `https://huggingface.co/${selectedRepo}`;
      const html = renderToStaticMarkup(<MarkdownViewRenderer markdown={content} huggingFaceRepo={selectedRepo} />);
      expect(html).toContain(`href="${selectedPage}/blob/main/README.md"`);
      expect(html).toContain(`src="${selectedPage}/resolve/main/assets/chart.png"`);
    }
  });

  it("rejects dangerous and application-local destinations", () => {
    const html = renderToStaticMarkup(<MarkdownViewRenderer huggingFaceRepo={repo} markdown={[
      '<a href="javascript:alert(1)">JS</a>', '<a href="file:///C:/secret.txt">File</a>',
      '<a href="data:text/html,test">Data</a>', '<a href="https://user:pass@example.org/">Credentials</a>',
      '<a href="http://citation.invalid/src/main.rs">Citation</a>', '<a href="C:\\secret.txt">Local</a>',
    ].join("\n\n")} />);
    expect(html).not.toMatch(/href="(?:javascript:|file:|data:|https:\/\/user:pass|http:\/\/citation\.invalid|C:)/i);
  });

  it("opens the actual destination for every link and prevents in-app navigation", async () => {
    const mockOpen = vi.mocked(openUrl);
    mockOpen.mockClear();
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    let renderer: ReturnType<typeof create> | undefined;
    try {
      await act(async () => { renderer = create(<MarkdownViewRenderer markdown={markdown} huggingFaceRepo={repo} />); });
      const anchors = renderer!.root.findAllByType("a");
      expect(anchors.map((anchor) => anchor.props.href)).toEqual(destinations);
      for (const anchor of anchors) {
        const event = { preventDefault: vi.fn(), stopPropagation: vi.fn(), button: 0 };
        await act(async () => { anchor.props.onClick(event); });
        expect(event.preventDefault).toHaveBeenCalledOnce();
        expect(event.stopPropagation).toHaveBeenCalledOnce();
      }
      expect(mockOpen.mock.calls.map(([url]) => url)).toEqual(destinations);
      const event = { preventDefault: vi.fn(), stopPropagation: vi.fn(), button: 1 };
      await act(async () => { anchors[0].props.onAuxClick(event); });
      expect(mockOpen).toHaveBeenLastCalledWith(destinations[0]);
      expect(event.preventDefault).toHaveBeenCalledOnce();
      mockOpen.mockRejectedValueOnce(new Error("browser unavailable"));
      await act(async () => { anchors[0].props.onClick(event); });
      expect(renderer!.root.findByProps({ role: "alert" }).children.join("")).toContain("Could not open the link");
    } finally { if (renderer) await act(async () => { renderer!.unmount(); }); }
  });
});
