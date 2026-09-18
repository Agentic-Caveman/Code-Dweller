import { describe, expect, test } from "bun:test";
import {
  boundedNextRequest,
  canRequestMoreEvidence,
  coverageLabel,
  isCompleteSelectionView,
  isCompleteSourceView,
  isEvidenceView,
  isGeneratedMetadataView,
  isSourceContentView,
  type EvidenceView,
} from "../src/lib/evidenceView";

function view(overrides: Partial<EvidenceView> = {}): EvidenceView {
  return {
    schemaVersion: 1,
    viewKind: "exact",
    toolCallId: "call-evidence-1",
    toolName: "read_file",
    source: "src/example.ts",
    sourceKind: "repository",
    reference: { toolCallId: "call-evidence-1", sourceKind: "repository" },
    coverage: { sourceComplete: true, selectionComplete: true },
    content: "literal [truncated] source",
    annotations: [],
    ...overrides,
  };
}

describe("EvidenceView contract", () => {
  test("distinguishes exact source content from generated metadata", () => {
    const exact = view();
    const summary = view({
      viewKind: "summary",
      content: null,
      summary: "generated summary",
      coverage: { sourceComplete: false, selectionComplete: false },
    });

    expect(isSourceContentView(exact)).toBe(true);
    expect(isCompleteSourceView(exact)).toBe(true);
    expect(isGeneratedMetadataView(summary)).toBe(true);
    expect(isSourceContentView(summary)).toBe(false);
    expect(summary.content).toBeNull();
  });

  test("preserves selected-range coverage without implying a complete file", () => {
    const range = view({
      viewKind: "range",
      coverage: {
        sourceComplete: false,
        selectionComplete: true,
        sourceBytes: 1000,
        returnedBytes: 100,
        startByte: 200,
        endByteExclusive: 300,
        nextCursor: "cursor-2",
      },
      nextRequest: boundedNextRequest("read_file_range", { startLine: 10, endLine: 20 }),
    });

    expect(isCompleteSourceView(range)).toBe(false);
    expect(isCompleteSelectionView(range)).toBe(true);
    expect(isSourceContentView(range)).toBe(true);
    expect(canRequestMoreEvidence(range)).toBe(true);
    expect(coverageLabel(range.coverage)).toBe("complete selected range");
  });

  test("keeps the stable tool-call reference alongside source provenance", () => {
    const artifact = view({
      viewKind: "omitted",
      sourceKind: "generatedArtifact",
      content: null,
      omissionReason: "contextBudget",
      reference: {
        toolCallId: "call-evidence-1",
        sourceKind: "generatedArtifact",
        artifactId: "artifact-1",
      },
    });

    expect(artifact.toolCallId).toBe(artifact.reference.toolCallId);
    expect(artifact.reference.artifactId).toBe("artifact-1");
    expect(canRequestMoreEvidence(artifact)).toBe(false);
  });

  test("validates the additive wire shape without interpreting source content", () => {
    const candidate = view({ annotations: [{ kind: "stagedEdit" }] });
    expect(isEvidenceView(candidate)).toBe(true);
    expect(candidate.content).toBe("literal [truncated] source");
    expect(candidate.annotations[0]).toEqual({ kind: "stagedEdit" });
    expect(isEvidenceView({ viewKind: "exact" })).toBe(false);
  });
});
