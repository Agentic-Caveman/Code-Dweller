import TestRenderer, { act } from "react-test-renderer";
import { afterEach, expect, test, vi } from "vitest";
import { CodePanel } from "./CodePanel";

const fixture = vi.hoisted(() => ({
  state: {
    activeFilePath: "docs/diagnostics/report.md",
    activeFileContent: "# Report\n\nStatus: passed.",
    activeFilePreview: { path: "docs/diagnostics/report.md", content: "# Report\n\nStatus: passed.", tooLarge: false },
    activeFileObservation: null,
    lastError: null,
    sessionId: "parent",
    codeFocusLine: null,
    activeCitationLineOffset: 0,
    activeCitationPath: null,
    pendingDiffs: [],
    workspaceRoot: "E:/project",
    tree: { root: "E:/project", files: [], directoryStats: [] },
  },
}));
vi.mock("../stores/codeModeContext", () => ({
  useCodeModeStoreForSurface: () => {
    const store = (selector: (state: unknown) => unknown) => selector(fixture.state);
    return Object.assign(store, { getState: () => fixture.state });
  },
}));
vi.mock("../hooks/useWorkspaceCodeHydration", () => ({ useWorkspaceCodeHydration: () => {} }));
vi.mock("../stores/planArtifactStore", () => ({
  usePlanArtifactStore: (selector: (state: unknown) => unknown) => selector({}),
  planProjectionForSession: () => ({ deliverables: [] }),
}));
vi.mock("../lib/shikiHighlighter", () => ({
  languageFromPath: () => null,
  requestDocumentHighlight: () => null,
  MAX_HIGHLIGHT_CHARS: 200000,
}));
vi.mock("./ui/VirtualizedLineSurface", () => ({
  VirtualizedLineSurface: () => <div data-test-source="true" />,
}));
vi.mock("./ui/MarkdownView", () => ({
  MarkdownView: ({ markdown }: { markdown: string }) => <div data-test-markdown="true">{markdown}</div>,
}));

let renderer: TestRenderer.ReactTestRenderer;
afterEach(() => {
  act(() => renderer?.unmount());
  vi.unstubAllGlobals();
  fixture.state.activeFilePath = "docs/diagnostics/report.md";
  fixture.state.activeFileContent = "# Report\n\nStatus: passed.";
});

test("Files preserves source by default and toggles rendered Markdown without changing the selected file", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  await act(async () => { renderer = TestRenderer.create(<CodePanel />); });
  expect(renderer.root.findAllByProps({ "data-test-source": "true" })).toHaveLength(1);
  const toggle = renderer.root.findByProps({ "data-code-render-toggle": "source" });
  await act(async () => toggle.props.onClick());
  expect(renderer.root.findAllByProps({ "data-test-markdown": "true" })).toHaveLength(1);
  expect(renderer.root.findByProps({ "data-code-panel": "true" }).props["data-code-mode-file"])
    .toBe("docs/diagnostics/report.md");
  await act(async () => renderer.root.findByProps({ "data-code-render-toggle": "rendered" }).props.onClick());
  expect(renderer.root.findAllByProps({ "data-test-source": "true" })).toHaveLength(1);
});

test("Files HTML preview is static, sandboxed, and switches back to source", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  fixture.state.activeFilePath = "docs/site.html";
  fixture.state.activeFileContent = "<h1>Site</h1><script>alert('unsafe')</script>";
  await act(async () => { renderer = TestRenderer.create(<CodePanel />); });
  expect(renderer.root.findAllByProps({ "data-test-source": "true" })).toHaveLength(1);
  const toggle = renderer.root.findByProps({ "data-code-render-toggle": "source" });
  expect(toggle.props.title).toBe("Show static HTML preview");
  await act(async () => toggle.props.onClick());
  const frame = renderer.root.findByProps({ "data-code-rendered-html": "true" });
  expect(frame.props.sandbox).toBe("");
  expect(frame.props.referrerPolicy).toBe("no-referrer");
  expect(frame.props.srcDoc).toContain("default-src 'none'");
  expect(frame.props.srcDoc).toContain("<h1>Site</h1>");
  expect(renderer.root.findByProps({ "data-code-panel": "true" }).props["data-code-mode-file"])
    .toBe("docs/site.html");
  await act(async () => renderer.root.findByProps({ "data-code-render-toggle": "rendered" }).props.onClick());
  expect(renderer.root.findAllByProps({ "data-code-rendered-html": "true" })).toHaveLength(0);
  expect(renderer.root.findAllByProps({ "data-test-source": "true" })).toHaveLength(1);
});
