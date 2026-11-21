import TestRenderer, { act } from "react-test-renderer";
import { afterEach, expect, test, vi } from "vitest";
import ChatMessageMarkdownRenderer from "./ChatMessageMarkdownRenderer";
import { openAgentRunSource } from "../../lib/openAgentRunSource";

vi.mock("../../stores/chatHistoryContext", () => ({
  useChatHistoryStoreForSurface: () => (selector: (state: unknown) => unknown) =>
    selector({ sessionId: "parent", workspaceRoot: "E:/repo" }),
}));
vi.mock("../../lib/openAgentRunSource", () => ({ openAgentRunSource: vi.fn().mockResolvedValue(undefined) }));

let renderer: TestRenderer.ReactTestRenderer;
afterEach(() => {
  act(() => renderer?.unmount());
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

test.each(["E:/worker/the_cave/audit.md", "docs/actual-audit.md", "/worker/the_cave/audit.md", "E:/worker/audit%20notes.md:12"])("a code-formatted citation label opens %s without a nested file link", async (destination) => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  await act(async () => {
    renderer = TestRenderer.create(<ChatMessageMarkdownRenderer streaming={false}
      content={`[\`the_cave/audit.md\`](${destination})`} />);
  });
  const anchors = renderer.root.findAllByType("a");
  expect(anchors).toHaveLength(1);
  await act(async () => anchors[0].props.onClick({ preventDefault() {} }));
  const source = vi.mocked(openAgentRunSource).mock.calls[0][0];
  expect(source.sourcePath).toBe(decodeURIComponent(destination).replace(/:12$/, ""));
  if (destination.endsWith(":12")) expect(source.lineStart).toBe(12);
});

test("a standalone inline file path remains clickable", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  await act(async () => {
    renderer = TestRenderer.create(<ChatMessageMarkdownRenderer streaming={false} content="`src/App.tsx`" />);
  });
  const anchor = renderer.root.findByType("a");
  await act(async () => anchor.props.onClick({ preventDefault() {} }));
  expect(vi.mocked(openAgentRunSource).mock.calls[0][0].sourcePath).toBe("src/App.tsx");
});

test("fenced Markdown code uses the shared Code Dweller code block", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  await act(async () => {
    renderer = TestRenderer.create(<ChatMessageMarkdownRenderer streaming={false}
      content={`\`\`\`rust\nfn main() {}\n\`\`\``} />);
  });
  const blocks = renderer.root.findAllByProps({ "data-caveman-code-block": true });
  expect(blocks.length).toBe(1);
  expect(blocks[0].props["data-visible-lines"]).toBe(24);
});

test.each(["z.object", "Callout.description", "TextContent.text", "props.title", "some.method"])(
  "inline expression %s does not open Files or get a file context menu",
  async (value) => {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    await act(async () => {
      renderer = TestRenderer.create(<ChatMessageMarkdownRenderer streaming={false} content={`The API uses \`${value}\`.`} />);
    });
    expect(renderer.root.findAllByType("a")).toHaveLength(0);
    expect(renderer.root.findByType("code").props.children).toBe(value);
  },
);

test("an inline basename uses the only explicit full citation to that file in the same message", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  await act(async () => {
    renderer = TestRenderer.create(<ChatMessageMarkdownRenderer streaming={false}
      content={'`App.css` applies the table styles. [Table styles](E:/experimental/src/App.css:467-518)'} />);
  });
  const inline = renderer.root.findAllByType("a").find((anchor) => anchor.props["data-source-reference-path"]);
  expect(inline?.props["data-source-reference-path"]).toBe("E:/experimental/src/App.css");
  expect(inline?.props["data-source-markdown"]).toBe("`App.css`");
  await act(async () => inline?.props.onClick({ preventDefault() {} }));
  expect(vi.mocked(openAgentRunSource).mock.calls[0][0].sourcePath).toBe("E:/experimental/src/App.css");
});

test("ambiguous full citations never turn a basename into an arbitrary absolute file", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  await act(async () => {
    renderer = TestRenderer.create(<ChatMessageMarkdownRenderer streaming={false}
      content={'`App.css` [first](E:/one/App.css:1) [second](E:/two/App.css:2)'} />);
  });
  const inline = renderer.root.findAllByType("a").find((anchor) => anchor.props["data-source-reference-path"]);
  expect(inline?.props["data-source-reference-path"]).toBe("App.css");
});

test.each([
  "https_proxy = http://127.0.0.1:62351",
  "HTTP_PROXY=http://127.0.0.1:62351",
  "--config=src/App.tsx",
])("inline code containing configuration text stays nonclickable: %s", async (value) => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  await act(async () => {
    renderer = TestRenderer.create(<ChatMessageMarkdownRenderer streaming={false} content={`\`${value}\``} />);
  });
  expect(renderer.root.findAllByType("a")).toHaveLength(0);
  expect(renderer.root.findAllByType("code")).toHaveLength(1);
  expect(vi.mocked(openAgentRunSource)).not.toHaveBeenCalled();
});

test("a real web link still routes as a URL", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  await act(async () => {
    renderer = TestRenderer.create(<ChatMessageMarkdownRenderer streaming={false} content="[Documentation](https://example.test:62351/docs)" />);
  });
  const anchor = renderer.root.findByType("a");
  await act(async () => anchor.props.onClick({ preventDefault() {} }));
  expect(vi.mocked(openAgentRunSource).mock.calls[0][0].sourceUrl).toBe("https://example.test:62351/docs");
});

test("a shortened citation label preserves the complete project-relative href and exact line", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  await act(async () => {
    renderer = TestRenderer.create(<ChatMessageMarkdownRenderer streaming={false}
      content="[`executor.rs:2702`](src/flint/executor.rs:2702)" />);
  });
  const anchors = renderer.root.findAllByType("a");
  expect(anchors).toHaveLength(1);
  expect(anchors[0].props.href).toContain("src%2Fflint%2Fexecutor.rs");
  await act(async () => anchors[0].props.onClick({ preventDefault() {} }));
  const source = vi.mocked(openAgentRunSource).mock.calls[0][0];
  expect(source.sourcePath).toBe("src/flint/executor.rs");
  expect(source.lineStart).toBe(2702);
  expect(anchors[0].props["data-source-markdown"])
    .toBe("[`executor.rs:2702`](src/flint/executor.rs:2702)");
  expect(anchors[0].props["data-context-session-id"]).toBe("parent");
  expect(anchors[0].props.onMouseEnter).toBeTypeOf("function");
});

test("inline references retain their existing appearance and preserve full text when selected", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  await act(async () => {
    renderer = TestRenderer.create(<ChatMessageMarkdownRenderer streaming={false} content="`docs/diagnostics/report.md`" />);
  });
  const anchor = renderer.root.findByType("a");
  expect(anchor.props["data-source-markdown"]).toBe("`docs/diagnostics/report.md`");
  expect(anchor.props.className).toContain("rounded-control");
  expect(anchor.props.title).toBe("docs/diagnostics/report.md");
  expect(anchor.props["data-context-session-id"]).toBe("parent");
});

test("a completed report link from chat navigates through the shared source router on the first click", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  await act(async () => {
    renderer = TestRenderer.create(<ChatMessageMarkdownRenderer streaming={false}
      content="[Top 10 AI Coding-Agent Harnesses vs. Code Dweller](http://citation.invalid/the_cave%2F2026-10-07-top-10-agent-harnesses-vs-code-dweller.md)" />);
  });
  const anchor = renderer.root.findByType("a");
  const preventDefault = vi.fn();
  await act(async () => anchor.props.onClick({ preventDefault }));
  expect(preventDefault).toHaveBeenCalledOnce();
  expect(vi.mocked(openAgentRunSource)).toHaveBeenCalledOnce();
  const source = vi.mocked(openAgentRunSource).mock.calls[0][0];
  expect(source.sourcePath).toBe("the_cave/2026-10-07-top-10-agent-harnesses-vs-code-dweller.md");
  expect(source.sourceUrl).toBeNull();
});
