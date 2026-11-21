import { afterEach, describe, expect, it, vi } from "vitest";
import TestRenderer, { act } from "react-test-renderer";
import { CenterStageCard } from "./CenterStageCard";
import { useCenterStageStore } from "../stores/centerStageStore";

const shiki = vi.hoisted(() => ({ calls: [] as Array<[string, string | null]> }));
vi.mock("../hooks/useShikiLines", () => ({
  useShikiLines: (code: string, language: string | null) => {
    shiki.calls.push([code, language]);
    return { lines: [[{ text: code, color: "#aabbcc" }]], onVisibleRangeChange: () => {} };
  },
}));
vi.mock("../lib/useDismissableOverlay", () => ({
  useDismissableOverlay: () => ({ current: null }),
}));
vi.mock("./contextMenu/ContextMenuProvider", () => ({ useOptionalContextMenu: () => null }));
vi.mock("./ui/VirtualizedLineSurface", () => ({
  VirtualizedLineSurface: (props: { lines: unknown; wrap?: boolean }) =>
    <div data-code-lines="true" data-wrap={Boolean(props.wrap)} data-lines={JSON.stringify(props.lines)} />,
}));
vi.mock("./diff/PatchView", () => ({
  PatchView: ({ layout, wrap }: { layout?: string; wrap?: boolean }) =>
    <div data-patch-layout={layout} data-patch-wrap={Boolean(wrap)} />,
  isPatchTooLargeToRender: (patch: string) => patch.length > 600_000,
}));

afterEach(() => {
  useCenterStageStore.getState().closeCenterStage();
  shiki.calls.length = 0;
  vi.unstubAllGlobals();
});

describe("expanded code and diff presentation", () => {
  it("renders the Files Shiki colors and toggles wrap without changing file ownership", async () => {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    useCenterStageStore.getState().openCenterStage({
      kind: "code", path: "src/main.tsx", content: 'import App from "./App";',
      language: "tsx", sessionId: "owner-1",
    });
    let tree!: TestRenderer.ReactTestRenderer;
    await act(async () => { tree = TestRenderer.create(<CenterStageCard />); });
    const card = tree.root.findByProps({ "data-center-stage-card": "true" });
    expect(card.props["data-context-session-id"]).toBe("owner-1");
    expect(card.props["data-code-mode-file"]).toBe("src/main.tsx");
    expect(shiki.calls.at(-1)).toEqual(['import App from "./App";', "tsx"]);
    expect(tree.root.findByProps({ "data-code-lines": "true" }).props["data-lines"]).toContain("#aabbcc");
    expect(tree.root.findAllByProps({ "data-code-file-actions": true })).toHaveLength(1);
    const wrap = tree.root.findByProps({ "data-view-control": "wrap" });
    expect(wrap.props["aria-pressed"]).toBe(false);
    await act(async () => { wrap.props.onClick(); });
    expect(tree.root.findByProps({ "data-code-lines": "true" }).props["data-wrap"]).toBe(true);
    await act(async () => { tree.unmount(); });
  });

  it("toggles expanded diff layout and wrapping using the same live controls", async () => {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    useCenterStageStore.getState().openCenterStage({ kind: "diff", path: "src/main.tsx", diff: "@@ -1 +1 @@\n-old\n+new" });
    let tree!: TestRenderer.ReactTestRenderer;
    await act(async () => { tree = TestRenderer.create(<CenterStageCard />); });
    const initialLayout = tree.root.findByProps({ "data-view-control": "diff-layout" });
    const before = tree.root.findByProps({ "data-patch-layout": "unified" });
    expect(before.props["data-patch-wrap"]).toBe(false);
    expect(initialLayout.props.children).toBe("unified");
    await act(async () => { initialLayout.props.onClick(); });
    expect(tree.root.findByProps({ "data-patch-layout": "split" })).toBeDefined();
    await act(async () => { tree.root.findByProps({ "data-view-control": "diff-wrap" }).props.onClick(); });
    expect(tree.root.findByProps({ "data-patch-wrap": true })).toBeDefined();
    await act(async () => { tree.unmount(); });
  });
});
