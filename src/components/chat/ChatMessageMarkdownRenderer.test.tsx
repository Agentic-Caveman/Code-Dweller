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
