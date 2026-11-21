import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { act, create, type ReactTestRenderer } from "react-test-renderer";
import { DeliverableCard } from "./ArtifactsTab";

const ipc = vi.hoisted(() => ({ read: vi.fn() }));
vi.mock("../ipc/codeMode", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../ipc/codeMode")>()),
  codeModeReadOutputArtifact: ipc.read,
}));

const artifact = { path: "E:\\flint_standalone\\report.md", filename: "report.md", ext: "md" };
let renderer: ReactTestRenderer | undefined;

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  ipc.read.mockReset();
});
afterEach(async () => {
  if (renderer) await act(async () => renderer?.unmount());
  renderer = undefined;
});

describe("DeliverableCard session-owned preview", () => {
  test("sends the owning session ID with the recovered artifact path", async () => {
    ipc.read.mockResolvedValue({ content: "# Recovered report", tooLarge: false });
    await act(async () => {
      renderer = create(<DeliverableCard artifact={artifact} sessionId="sess-report-owner" />);
    });
    expect(ipc.read).toHaveBeenCalledWith(artifact.path, "sess-report-owner");
    expect(JSON.stringify(renderer?.toJSON())).toContain("Recovered report");
  });

  test("reports the backend refusal, without hiding its reason", async () => {
    ipc.read.mockRejectedValue({ code: "tool_failed", message: "artifact is outside this session's authorized project" });
    await act(async () => {
      renderer = create(<DeliverableCard artifact={artifact} sessionId="sess-wrong-owner" />);
    });
    const markup = JSON.stringify(renderer?.toJSON());
    expect(markup).toContain("outside this session's authorized project");
    expect(markup).toContain("Reveal");
    expect(markup).not.toContain("[object Object]");
  });

  test("refuses preview without an owning session", async () => {
    await act(async () => {
      renderer = create(<DeliverableCard artifact={artifact} sessionId={null} />);
    });
    expect(ipc.read).not.toHaveBeenCalled();
    expect(JSON.stringify(renderer?.toJSON())).toContain("no owning session is selected");
  });
});
