import { describe, expect, it } from "vitest";
import { composerTimelineClearance } from "./composerTimelineClearance";

describe("composerTimelineClearance", () => {
  it("keeps the normal chat bottom clearance without a goal or attachments", () => {
    expect(composerTimelineClearance(900, 752, null)).toBe(164);
  });

  it("reserves space for unsent image attachments above the composer", () => {
    expect(composerTimelineClearance(900, 752, 590)).toBe(318);
  });

  it("includes both the gallery and goal strip without overlapping either", () => {
    expect(composerTimelineClearance(900, 735, 590)).toBe(318);
    expect(composerTimelineClearance(900, 735, null)).toBe(173);
  });

  it("tracks added image rows and returns to the default after removal", () => {
    expect(composerTimelineClearance(900, 752, 445)).toBe(463);
    expect(composerTimelineClearance(900, 752, null)).toBe(164);
  });

  it("moves the chat boundary as a plain composer grows, wraps, and shrinks", () => {
    expect(composerTimelineClearance(900, 752, null)).toBe(164);
    expect(composerTimelineClearance(900, 530, null)).toBe(378);
    expect(composerTimelineClearance(900, 510.5, null)).toBe(398);
    expect(composerTimelineClearance(900, 752, null)).toBe(164);
  });
});
