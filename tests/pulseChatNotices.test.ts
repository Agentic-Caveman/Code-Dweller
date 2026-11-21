import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { hostEvidencePresentation } from "../src/lib/hostEvidencePresentation";

describe("Pulse chat notices", () => {
  test("makes existing HTTP 402 host evidence understandable without repetitive disclaimers", () => {
    expect(hostEvidencePresentation(
      "Pulse model attempt failed: provider quota or payment limit exhausted (HTTP 402). No assistant answer was committed.",
    )).toEqual({
      title: "Model attempt failed",
      body: "Provider credits or quota exhausted (HTTP 402).",
    });
  });

  test("keeps the important explanation when fallback was stopped for replay safety", () => {
    expect(hostEvidencePresentation(
      "Pulse model attempt failed: provider unavailable. No assistant answer was committed. Automatic fallback was blocked because output or tool activity had already begun.",
    )).toEqual({
      title: "Model attempt failed",
      body: "Provider unavailable. Automatic fallback was blocked because output or tool activity had already begun.",
    });
  });

  test("keeps unrelated host notices and distinguishes cancelled model attempts", () => {
    expect(hostEvidencePresentation("Disk evidence recovered")).toEqual({ title: "Host notice", body: "Disk evidence recovered" });
    expect(hostEvidencePresentation("Pulse model attempt cancelled. No assistant answer was committed.")).toEqual({
      title: "Pulse model cancelled",
      body: "The model attempt was cancelled.",
    });
  });

  test("does not expose internal execution IDs or redundant host notes in either timeline card", () => {
    const app = readFileSync("src/App.tsx", "utf8");
    const switchCard = app.slice(app.indexOf('data-model-switch-provenance="true"'), app.indexOf('data-model-switch-provenance="true"') + 1500);
    const evidenceCard = app.slice(app.indexOf('data-chat-record-kind="hostRecoveredEvidence"'), app.indexOf('data-chat-record-kind="hostRecoveredEvidence"') + 1500);
    expect(switchCard).not.toContain("Execution ${entry.record.executionId}");
    expect(evidenceCard).not.toContain("{message.recordNote}");
    expect(evidenceCard).toContain("{notice.title}");
    expect(evidenceCard).toContain("{notice.body}");
  });
});
