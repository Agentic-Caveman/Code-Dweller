import { describe, expect, test } from "bun:test";
import { completedSmartPasteSummary, SMART_PASTE_SUMMARY_MAX_TOKENS } from "./smartPasteSummary";
import type { InferenceStreamRun } from "../stores/inferenceStreamStore";

function runResult({
  content,
  reasoningContent = "",
  finishReason = "stop",
  status = "done",
}: {
  content: string;
  reasoningContent?: string;
  finishReason?: string;
  status?: InferenceStreamRun["status"];
}) {
  return {
    status,
    content,
    reasoningContent,
    done: { finishReason },
    errors: [],
  } as unknown as InferenceStreamRun;
}

describe("Smart Paste summary completion", () => {
  test("the observed 402-line log failure is not accepted as a summary", () => {
    const result = completedSmartPasteSummary(runResult({
      content: "**Preparing the_cave workspace**",
      reasoningContent: "I should summarize the entire log.",
      finishReason: "output_limit_reached",
    }));
    expect(result.summary).toBeNull();
    expect(result.error).toContain("output limit");
  });

  test("provider-specific length and max-token endings reject nonempty partial text", () => {
    for (const finishReason of ["length", "max_tokens", "max_output_tokens"]) {
      expect(completedSmartPasteSummary(runResult({ content: "Partial result", finishReason })).summary).toBeNull();
    }
  });

  test("a standalone heading is incomplete even if the provider reports stop", () => {
    expect(completedSmartPasteSummary(runResult({ content: "## Preparing the_cave workspace" })).summary).toBeNull();
    expect(completedSmartPasteSummary(runResult({ content: "**Preparing the_cave workspace**" })).summary).toBeNull();
  });

  test("reasoning-only output cannot masquerade as a visible summary", () => {
    const result = completedSmartPasteSummary(runResult({
      content: "",
      reasoningContent: "Reasoning about the document is not the summary.",
    }));
    expect(result.summary).toBeNull();
  });

  test("valid one-line prose and completed multi-section summaries are preserved", () => {
    const prose = "The log shows both CUDA devices initialized successfully; the run later reached its output limit.";
    expect(completedSmartPasteSummary(runResult({ content: prose })).summary).toBe(prose);
    const complete = "### CUDA setup\nBoth GPUs were recognized.\n\n### Timing\nThe measured run processed 30,030 tokens.";
    expect(completedSmartPasteSummary(runResult({ content: complete, finishReason: "end_turn" })).summary).toBe(complete);
    expect(SMART_PASTE_SUMMARY_MAX_TOKENS).toBeGreaterThan(220);
  });

  test("cancelled and failed runs never produce summary attachments", () => {
    expect(completedSmartPasteSummary(runResult({ content: "Partial", status: "cancelled" })).summary).toBeNull();
    expect(completedSmartPasteSummary(runResult({ content: "Partial", status: "error" })).summary).toBeNull();
    expect(completedSmartPasteSummary(runResult({ content: "Partial", finishReason: "abort" })).summary).toBeNull();
  });
});
