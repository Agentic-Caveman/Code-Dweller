import { describe, expect, test } from "bun:test";
import {
  CONTINUITY_HELP,
  CONTINUITY_TIER_COPY,
  defaultGenerationConfig,
} from "../src/ipc/generationConfig";

/**
 * §6.4's help text is not decoration — the spec names it as the one way this
 * control can mislead. The unchecked state must not read as "discard
 * evidence", and the tier must not read as though it governs whether evidence
 * survives at all: the §6.1/§6.2/§6.5 floor is available at every tier,
 * including Off, and regardless of the checkbox.
 */
describe("continuity settings copy (§6.4)", () => {
  test("the tier help disclaims control over evidence retrievability", () => {
    expect(CONTINUITY_HELP.tier).toContain("what was ruled out");
    expect(CONTINUITY_HELP.tier).toContain("does not control whether tool evidence stays retrievable");
  });

  test("the unchecked help states what is kept, not what is dropped", () => {
    expect(CONTINUITY_HELP.transcriptUnchecked).toContain("addressable index");
    expect(CONTINUITY_HELP.transcriptUnchecked).toContain("retrievable by tool-call ID");
    for (const word of ["discard", "delete", "lost", "removed"]) {
      expect(CONTINUITY_HELP.transcriptUnchecked.toLowerCase()).not.toContain(word);
    }
  });

  test("the checked help names its cost instead of implying it is free", () => {
    expect(CONTINUITY_HELP.transcriptChecked).toContain("more context");
    // "while context policy permits" — durable retention is not permanent
    // active-context residency, and the setting must not promise otherwise.
    expect(CONTINUITY_HELP.transcriptChecked).toContain("while context policy permits");
  });

  test("full transcript is off by default and the tier stays Balanced", () => {
    const config = defaultGenerationConfig();
    expect(config.keepFullToolTranscript).toBe(false);
    expect(config.toolCallCompaction).toBe(false);
    expect(CONTINUITY_HELP.toolCallCompaction).toContain("prompt-cache reuse");
    // Route-aware gating is the whole point of the compaction policy: local
    // cadence, frontier pressure. The copy must say so rather than implying
    // one behavior everywhere.
    expect(CONTINUITY_HELP.toolCallCompaction).toContain("local routes");
    expect(CONTINUITY_HELP.toolCallCompaction).toContain("frontier routes");
    expect(CONTINUITY_HELP.toolCallCompaction).toContain("context pressure");
    expect(config.continuityTier).toBe("balanced");
    // The tier label means exactly one thing — cadence — so no tier copy may
    // describe what the transcript carries.
    for (const copy of Object.values(CONTINUITY_TIER_COPY)) {
      expect(copy.description.toLowerCase()).not.toContain("transcript");
    }
  });

  test("compaction explains why it is unavailable when checkpoints are Off", () => {
    expect(CONTINUITY_HELP.toolCallCompactionDisabled).toContain("Requires continuity checkpoints");
    expect(CONTINUITY_HELP.toolCallCompactionDisabled).toContain("last choice is remembered");
  });
});
