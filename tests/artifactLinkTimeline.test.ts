import { describe, expect, test } from "bun:test";
import {
  appendArtifactLink,
  createTimeline,
  normalizeToolTimeline,
  proseMatchesArtifact,
  type ToolTimelineHost,
} from "../src/lib/toolTimeline";

const HOST: ToolTimelineHost = { messageId: "m1", source: "chat" };

const PLAN = `## Goal
Ship the feature.

## Approach
Do the work carefully.

## Tasks
- [ ] First step
- [ ] Second step
`;

describe("implementation-plan artifact link", () => {
  test("proseMatchesArtifact matches the plan even with whitespace drift", () => {
    // Exact, and with collapsed/extra whitespace (as streaming can introduce).
    expect(proseMatchesArtifact(PLAN, PLAN)).toBe(true);
    expect(proseMatchesArtifact(PLAN.replace(/\n/g, "\n\n"), PLAN)).toBe(true);
    // Unrelated narration is not treated as the plan blob.
    expect(proseMatchesArtifact("Reading the config file now.", PLAN)).toBe(false);
    // Trivially short artifacts never match (guards accidental replacement).
    expect(proseMatchesArtifact("hi", "hi")).toBe(false);
  });

  test("appendArtifactLink adds a compact link that survives normalization", () => {
    const timeline = appendArtifactLink(createTimeline(HOST), {
      artifactType: "implementation_plan",
      label: "Implementation plan",
      planId: "plan-1",
    });
    const link = timeline.items[0];
    expect(link.kind).toBe("artifactLink");

    const normalized = normalizeToolTimeline(timeline);
    expect(normalized?.items).toHaveLength(1);
    expect(normalized?.items[0]).toMatchObject({
      kind: "artifactLink",
      artifactType: "implementation_plan",
      label: "Implementation plan",
      planId: "plan-1",
    });
  });

  test("normalizeToolTimeline drops malformed artifact links", () => {
    const bad = {
      ...createTimeline(HOST),
      items: [{ kind: "artifactLink", id: "x", artifactType: "implementation_plan", label: "" }],
    };
    expect(normalizeToolTimeline(bad)?.items).toHaveLength(0);
  });
});
