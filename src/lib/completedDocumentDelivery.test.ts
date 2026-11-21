import { beforeEach, describe, expect, test } from "bun:test";
import { publishCompletedDocumentArtifacts } from "./completedDocumentDelivery";
import { planProjectionForSession, usePlanArtifactStore } from "../stores/planArtifactStore";
import type { CompletedArtifactMessage } from "../stores/planArtifactStore";

const SESSION = "sess-reloaded-planets";
const REPORT = "E:/sample_project/the_cave/reload_recovery_test/planets_combined.md";

function completedWrite(path: string): CompletedArtifactMessage {
  return {
    role: "assistant",
    status: "ready",
    content: "Completed successfully",
    toolTimeline: {
      items: [{
        kind: "toolGroup",
        tools: [{
          toolName: "write_file",
          status: "success",
          target: { path, summary: "Write requested Markdown document" },
          semantics: { kind: "fileEdit", path, op: "created", added: 12, removed: 0 },
        }],
      }],
    } as never,
  };
}

function projection() {
  return planProjectionForSession(usePlanArtifactStore.getState(), SESSION);
}

describe("completed document delivery after WebView reload", () => {
  beforeEach(() => {
    usePlanArtifactStore.setState({ projections: {}, activeProjectionBySession: {} });
  });

  test("recovers successful writes from saved tool timeline, then presents Markdown in Artifacts", () => {
    // The original write events were lost when the renderer reloaded.
    const answer = "Created [planets_combined.md](the_cave/reload_recovery_test/planets_combined.md).";
    const evidence = [completedWrite(REPORT)];
    expect(projection().createdPaths).toEqual([]);

    const paths = publishCompletedDocumentArtifacts(SESSION, evidence, answer, "presented_created_documents");
    expect(paths).toEqual([REPORT]);
    expect(projection().deliverables.map((file) => file.path)).toEqual([REPORT]);
    expect(projection().activeArtifactKey).toBe("file:" + REPORT);
    expect(projection().artifactFocusNonce).toBe(1);

    publishCompletedDocumentArtifacts(SESSION, evidence, answer, "presented_created_documents");
    expect(projection().artifactFocusNonce).toBe(1);
  });

  test("a made-up answer link cannot open an uncreated file", () => {
    publishCompletedDocumentArtifacts(SESSION, [], "[Fake report](the_cave/reload_recovery_test/fake.md)", "presented_created_documents");
    expect(projection().artifactFocusNonce).toBe(0);
    expect(projection().createdPaths).toEqual([]);
  });

  test("a produced report in another session never attaches to this session", () => {
    publishCompletedDocumentArtifacts("another-session", [completedWrite(REPORT)],
      "[Report](the_cave/reload_recovery_test/planets_combined.md)", "presented_created_documents");
    publishCompletedDocumentArtifacts(SESSION, [], "[Report](the_cave/reload_recovery_test/planets_combined.md)",
      "presented_created_documents");
    expect(projection().artifactFocusNonce).toBe(0);
  });

  test("four created Markdown files surface together and select the final combined deliverable", () => {
    const filenames = ["auralis.md", "bronthea.md", "cindervale.md", "planets_combined.md"];
    const artifacts = filenames.map((name) =>
      completedWrite("E:/sample_project/the_cave/reload_recovery_test/" + name));
    const answer = "Created in the_cave/reload_recovery_test:\n" +
      filenames.map((name) => "- [" + name + "](the_cave/reload_recovery_test/" + name + ")").join("\n");
    publishCompletedDocumentArtifacts(SESSION, artifacts, answer, "presented_created_documents");
    expect(projection().deliverables.map((item) => item.filename)).toEqual(filenames);
    expect(projection().activeArtifactKey).toBe("file:" + REPORT);
  });
});
