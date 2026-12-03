import { describe, expect, it, vi } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { act, create } from "react-test-renderer";
import { ParserProfilesOpenUIPreview, buildParserProfileOpenUI } from "./ParserProfilesOpenUIPreview";
import type { ParserProfile } from "../../ipc/parserProfiles";

const profile: ParserProfile = {
  profileKey: "local:test",
  provider: "local",
  modelId: "models/Qwen3.8-Flash-Next-Q3_K_XL.gguf",
  modelName: "Qwen3.8 Flash Next",
  schemaVersion: 1,
  enabled: true,
  createdAt: "2026-10-14T00:00:00Z",
  updatedAt: "2026-10-14T01:00:00Z",
  observationCounts: { ToolCallShapeSeen: 17 },
  preferredReasoningTags: [],
  providerReasoningFields: [],
  toolCallShapeHints: [{
    value: "ProviderNative", state: "promoted", count: 17,
    distinctRequestCount: 8, confidence: 1, contradictionCount: 0,
  }],
  repairPatternCounts: {},
  malformedPatternCounts: {},
  confidenceByHint: {},
};

describe("OpenUI Parser Profiles", () => {
  it("serializes actual profile data into a restricted OpenUI program", () => {
    const source = buildParserProfileOpenUI(profile);
    expect(source).toContain("root = ProfileDashboard(");
    expect(source).toContain("ProfilePattern(");
    expect(source).toContain("Qwen3.8 Flash Next");
    expect(source).toContain("ProviderNative");
    expect(source).toContain("17, 8, 0");
    expect(source).not.toContain("Mutation(");
    expect(source).not.toContain("Query(");
  });

  it("renders the real evidence without claiming 100% success or showing privileged controls", () => {
    const html = renderToStaticMarkup(<ParserProfilesOpenUIPreview profile={profile} />);
    expect(html).toContain("Qwen3.8 Flash Next");
    expect(html).toContain("This model uses standard tool calls");
    expect(html).toContain("At least 8 requests");
    expect(html).toContain("Unknown");
    expect(html).not.toContain("100%");
    expect(html).not.toContain(">Reset<");
    expect(html).not.toContain(">Disable<");
  });

  it("routes the controls tab to trusted callbacks and confirms reset", async () => {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    const onToggleEnabled = vi.fn(async () => {});
    const onReset = vi.fn(async () => {});
    let renderer: ReturnType<typeof create> | undefined;
    try {
      await act(async () => {
        renderer = create(<ParserProfilesOpenUIPreview profile={profile} onToggleEnabled={onToggleEnabled} onReset={onReset} />);
      });
      const root = renderer!.root;
      const button = (label: string) => root.findAllByType("button").find((node) =>
        node.children.some((child) => typeof child === "string" && child.trim() === label))!;
      await act(async () => { button("Controls").props.onClick(); });
      await act(async () => { button("Disable").props.onClick(); });
      expect(onToggleEnabled).toHaveBeenCalledTimes(1);
      await act(async () => { button("Reset").props.onClick(); });
      expect(onReset).not.toHaveBeenCalled();
      await act(async () => { button("Confirm Reset").props.onClick(); });
      expect(onReset).toHaveBeenCalledTimes(1);
    } finally {
      await act(async () => { renderer?.unmount(); });
      vi.unstubAllGlobals();
    }
  });
});
