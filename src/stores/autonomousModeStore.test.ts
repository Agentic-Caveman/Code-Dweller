import { describe, expect, test } from "bun:test";
import { autonomousStatePatchForMode } from "./autonomousModeStore";

describe("autonomous mode transitions", () => {
  test("ask mode revokes FAFO and clears a paused posture", () => {
    expect(autonomousStatePatchForMode("ask")).toEqual({ enabled: false, paused: false, fafo: false });
  });

  test("autonomous mode remains distinct from FAFO and resumes explicitly", () => {
    expect(autonomousStatePatchForMode("autonomous")).toEqual({ enabled: true, paused: false, fafo: false });
  });

  test("FAFO is an exact mode transition rather than an overlay", () => {
    expect(autonomousStatePatchForMode("fafo")).toEqual({ enabled: true, paused: false, fafo: true });
  });
});
