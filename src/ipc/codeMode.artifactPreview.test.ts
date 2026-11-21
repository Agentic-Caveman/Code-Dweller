import { describe, expect, test, vi } from "vitest";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("../diagnostics/transitionInstrumentation", () => ({ invoke }));

import { codeModeReadOutputArtifact } from "./codeMode";

describe("codeModeReadOutputArtifact", () => {
  test("includes the sessionId in the backend request", async () => {
    invoke.mockResolvedValue({ content: "ok", tooLarge: false });
    await codeModeReadOutputArtifact("E:\\flint_standalone\\report.md", "sess-owner");
    expect(invoke).toHaveBeenCalledWith("read_output_artifact", {
      path: "E:\\flint_standalone\\report.md",
      sessionId: "sess-owner",
    });
  });
});
