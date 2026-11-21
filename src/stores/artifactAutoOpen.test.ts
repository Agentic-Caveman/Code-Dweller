import { beforeEach, describe, expect, test } from "bun:test";
import {
  applyWriteEvent,
  planProjectionForSession,
  usePlanArtifactStore,
} from "./planArtifactStore";
import type { ExecutionEvent } from "../ipc/executionStream";
import {
  artifactPanelAlreadyVisible,
  ensureResultArrivalPresenter,
  hasPendingArtifactArrival,
  resetResultArrivalPresenterForTests,
} from "../lib/resultArrivalPresenter";
import { useSurfaceFocusStore } from "./surfaceFocusStore";
import { useSessionUiStore } from "./sessionUiStore";
import { takeBrowserLocalOpen } from "../lib/browserLocalOpen";
import { repairVaultedDocumentLinksForDisplay } from "../lib/deliverableArtifacts";
import { parseSourceReference } from "../lib/sourceReference";
import {
  closeSessionWorkspaceSurface,
  openSessionWorkspaceSurface,
  sessionWorkspaceHasSurface,
  useWorkspaceLayoutStore,
} from "./workspaceLayoutStore";

/**
 * When the Artifacts panel shows up on its own.
 *
 * Auto-open is a convenience, not a contract: everything the agent names is
 * listed and clickable either way. It slides in only where two independent
 * signals meet — the tool events say the agent created the file, and the final
 * answer hands it over by name.
 *
 * Neither half is enough. Prose alone may be a file the agent read; a write
 * alone is the twelve implementation files it touched getting there. Missing a
 * real deliverable costs a click, so these tests guard the false positives.
 */
const REPORT = String.raw`E:\project\report.md`;
const SUMMARY = String.raw`E:\project\summary.md`;
const NOTES = String.raw`E:\project\notes.md`;

/** A completed write, as the tool reports it. */
function wrote(path: string, created: boolean, toolName = "write_file"): ExecutionEvent {
  return {
    type: "toolExecuted",
    toolName,
    ok: true,
    output: { path, created },
  } as unknown as ExecutionEvent;
}

/** Current Code Mode write_file contract: it reports whether the file existed
 * before the mutation, rather than a redundant `created` field. */
function wroteWithExisted(path: string, existed: boolean, toolName = "write_file"): ExecutionEvent {
  return {
    type: "toolExecuted",
    toolName,
    ok: true,
    output: { path, existed },
  } as unknown as ExecutionEvent;
}

/** The session these cases act on; write evidence and answers are per session. */
const SESSION = "artifact-session";
const OTHER = "artifact-other";

function projection(sessionId = SESSION) {
  return planProjectionForSession(usePlanArtifactStore.getState(), sessionId);
}

/** Drive the exact reducer the live subscription drives, for one session. */
function deliver(event: ExecutionEvent, sessionId = SESSION): void {
  usePlanArtifactStore.getState().recordWriteEvent(sessionId, event);
}

/** The real two-argument production call. */
function answer(markdown: string, sessionId = SESSION): void {
  usePlanArtifactStore.getState().recognizeAnswerDeliverables(sessionId, markdown);
}

describe("the Artifacts panel arrives for a file that was created and presented", () => {
  beforeEach(() => {
    usePlanArtifactStore.setState({ projections: {}, activeProjectionBySession: {} });
  });

  test("ordinary non-plan chat creates its own artifact projection", () => {
    deliver(wrote(REPORT, true));
    answer(`I created ${REPORT}.`);

    const state = usePlanArtifactStore.getState();
    expect(state.activeProjectionBySession[SESSION]).toBeDefined();
    expect(projection().createdPaths).toEqual([REPORT]);
    expect(projection().deliverables.map((artifact) => artifact.path)).toEqual([REPORT]);
    expect(projection().artifactFocusNonce).toBe(1);
  });

  test("another session's open Artifacts UI cannot suppress this session's opener", () => {
    const sessionA = "artifact-ui-a";
    const sessionB = "artifact-ui-b";
    useWorkspaceLayoutStore.setState({ layoutsBySession: {} });
    useSessionUiStore.getState().setActiveSessionId(sessionA);
    useSessionUiStore.getState().setPanelModeForSession(sessionA, "artifacts", "detached");
    useSessionUiStore.getState().setPanelModeForSession(sessionB, "artifacts", "closed");

    expect(artifactPanelAlreadyVisible(sessionB)).toBe(false);

    openSessionWorkspaceSurface(sessionB, {
      id: "artifacts",
      kind: "artifacts",
      title: "Artifacts",
    });
    expect(artifactPanelAlreadyVisible(sessionB)).toBe(true);
  });

  test("created, then presented in the answer, opens once", () => {
    deliver(wrote(REPORT, true));
    answer(`I created the handoff markdown: ${REPORT}`);

    const state = projection();
    expect(state.deliverables.map((artifact) => artifact.path)).toEqual([REPORT]);
    expect(state.artifactFocusNonce).toBe(1);
    expect(state.activeArtifactKey).toBe(`file:${REPORT}`);
  });

  test("created but never mentioned stays out of the way", () => {
    deliver(wrote(REPORT, true));
    answer("Done.");

    const state = projection();
    expect(state.artifactFocusNonce).toBe(0);
    expect(state.activeArtifactKey).toBeNull();
  });

  test("a path the answer merely names is listed and does not arrive", () => {
    answer(`See ${NOTES} for the details.`);

    const state = projection();
    expect(state.deliverables.map((artifact) => artifact.path)).toEqual([NOTES]);
    expect(state.artifactFocusNonce).toBe(0);
  });

  test("editing a file that already existed is not a deliverable, even when named", () => {
    // Ordinary implementation work: the tool reports the write, and reports
    // that the file was already there.
    deliver(wrote(SUMMARY, false, "edit_file"));
    answer(`Updated ${SUMMARY} with the new section.`);

    const state = projection();
    expect(state.deliverables.map((artifact) => artifact.path)).toEqual([SUMMARY]);
    expect(state.artifactFocusNonce).toBe(0);
  });

  test("twelve more edits and twelve more mentions never steal focus again", () => {
    deliver(wrote(REPORT, true));
    answer(`Wrote ${REPORT}.`);
    const afterArrival = projection().artifactFocusNonce;

    for (let pass = 0; pass < 12; pass += 1) {
      deliver(wrote(REPORT, false, "edit_file"));
      answer(`Revised ${REPORT} again.`);
    }

    const state = projection();
    expect(state.deliverables).toHaveLength(1);
    expect(state.artifactFocusNonce).toBe(afterArrival);
    expect(afterArrival).toBe(1);
  });

  test("a forward-slash path in the answer matches the backslash write evidence", () => {
    deliver(wrote(REPORT, true));
    answer("I created the handoff markdown: E:/project/report.md");

    const state = projection();
    expect(state.deliverables).toHaveLength(1);
    expect(state.artifactFocusNonce).toBe(1);
  });

  test("a closed artifact is not dragged back by a later mention", () => {
    deliver(wrote(REPORT, true));
    answer(`Wrote ${REPORT}.`);
    const afterArrival = projection().artifactFocusNonce;

    usePlanArtifactStore.getState().closeArtifact(SESSION, `file:${REPORT}`);
    answer(`Updated ${REPORT}.`);

    expect(projection().artifactFocusNonce).toBe(afterArrival);
  });

  test("each presented deliverable is its own arrival", () => {
    deliver(wrote(REPORT, true));
    deliver(wrote(SUMMARY, true));
    answer(`Wrote ${REPORT}.`);
    answer(`And ${SUMMARY}.`);

    const state = projection();
    expect(state.deliverables).toHaveLength(2);
    expect(state.artifactFocusNonce).toBe(2);
  });
});

describe("arrival follows the session's mode, never prose alone", () => {
  const PAGE = String.raw`E:\project\site\index.html`;
  const MODULE = String.raw`E:\project\src\helper.ts`;

  beforeEach(() => {
    usePlanArtifactStore.setState({ projections: {}, activeProjectionBySession: {} });
  });

  function answerIn(arrival: "created_documents" | "presented_created" | "presented_created_documents", markdown: string): void {
    usePlanArtifactStore.getState().recognizeAnswerDeliverables(SESSION, markdown, arrival);
  }

  test("Caveman: a created document arrives even when the answer forgets its name", () => {
    deliver(wrote(REPORT, true));
    answerIn("created_documents", "Done — your report is ready.");

    const state = projection();
    expect(state.deliverables.map((artifact) => artifact.path)).toEqual([REPORT]);
    expect(state.artifactFocusNonce).toBe(1);
    expect(state.activeArtifactKey).toBe(`file:${REPORT}`);
  });

  test("Caveman: created source code is work, not a result", () => {
    deliver(wrote(MODULE, true));
    answerIn("created_documents", "Done.");

    expect(projection().artifactFocusNonce).toBe(0);
    expect(projection().deliverables).toEqual([]);
  });

  test("Caveman: an unnamed document never trusts prose — a path only mentioned stays listed, not arrived", () => {
    answerIn("created_documents", `See ${NOTES}.`);
    expect(projection().deliverables.map((artifact) => artifact.path)).toEqual([NOTES]);
    expect(projection().artifactFocusNonce).toBe(0);
  });

  test("Caveman: several created documents are listed together, the newest takes focus, and none resurfaces later", () => {
    deliver(wrote(REPORT, true));
    deliver(wrote(PAGE, true));
    answerIn("created_documents", "Both are done.");
    expect(projection().deliverables).toHaveLength(2);
    expect(projection().activeArtifactKey).toBe(`file:${PAGE}`);
    expect(projection().artifactFocusNonce).toBe(1);

    answerIn("created_documents", "Anything else?");
    expect(projection().artifactFocusNonce).toBe(1);
  });

  test("Caveman: a document the user closed is not dragged back", () => {
    usePlanArtifactStore.getState().closeArtifact(SESSION, `file:${REPORT}`);
    deliver(wrote(REPORT, true));
    answerIn("created_documents", "Done.");
    expect(projection().artifactFocusNonce).toBe(0);
  });

  test("Agentic: created and handed over by name, exactly as before", () => {
    deliver(wrote(REPORT, true));
    answerIn("presented_created", "Done.");
    expect(projection().artifactFocusNonce).toBe(0);
    answerIn("presented_created", `Wrote ${REPORT}.`);
    expect(projection().artifactFocusNonce).toBe(1);
  });

  test("Code: a named new source file is implementation and does not steal focus", () => {
    deliver(wrote(MODULE, true));
    answerIn("presented_created_documents", `Added ${MODULE}.`);
    expect(projection().deliverables.map((artifact) => artifact.path)).toEqual([MODULE]);
    expect(projection().artifactFocusNonce).toBe(0);
  });

  test("Code: a named new document still arrives", () => {
    deliver(wrote(REPORT, true));
    answerIn("presented_created_documents", `Migration notes: ${REPORT}`);
    expect(projection().artifactFocusNonce).toBe(1);
  });

  test("Code: current existed:false write evidence recognizes a new HTML result", () => {
    deliver(wroteWithExisted(PAGE, false));
    answerIn("presented_created_documents", `Done. The file is at ${PAGE}`);
    expect(projection().createdPaths).toContain(PAGE);
    expect(projection().activeArtifactKey).toBe(`file:${PAGE}`);
    expect(projection().artifactFocusNonce).toBe(1);
  });

  test("Code: completed no-crash report arrives from relative markdown link and trusted absolute write target", () => {
    const report = String.raw`E:\sample_project\the_cave\2026-10-07-top-10-agent-harnesses-vs-code-dweller.md`;
    deliver({
      type: "toolExecuted", sessionId: SESSION, toolName: "write_file", ok: true,
      output: { path: "the_cave/2026-10-07-top-10-agent-harnesses-vs-code-dweller.md", existed: false },
      targetView: { path: report, summary: "Write comparison report" },
    } as unknown as ExecutionEvent);
    answerIn("presented_created_documents",
      "Completed [Top 10 AI Coding-Agent Harnesses vs. Code Dweller](the_cave/2026-10-07-top-10-agent-harnesses-vs-code-dweller.md)");
    expect(projection().createdPaths).toEqual([report]);
    expect(projection().deliverables.map((artifact) => artifact.path)).toEqual([report]);
    expect(projection().activeArtifactKey).toBe(`file:${report}`);
    expect(projection().artifactFocusNonce).toBe(1);
  });

  test("a relative link cannot manufacture a deliverable without matching write evidence", () => {
    answerIn("presented_created_documents", "[Read me](the_cave/unknown.md)");
    expect(projection().deliverables).toEqual([]);
    expect(projection().artifactFocusNonce).toBe(0);
  });

  test("reopening an older completed session restores its report from its saved tool timeline", () => {
    const report = String.raw`E:\sample_project\the_cave\comparison.md`;
    const message = {
      role: "assistant", status: "ready",
      content: "Completed [the comparison](the_cave/comparison.md)",
      toolTimeline: {
        schemaVersion: 2, host: { messageId: "assistant-1", source: "code" },
        items: [{ kind: "toolGroup", id: "tool-group", title: "Wrote 1 file", tools: [{
          toolCallId: "call-write", toolName: "write_file", status: "success",
          target: { path: report, summary: "Write comparison.md" },
          correlation: { toolCallId: "call-write" },
          output: { text: JSON.stringify({ path: "the_cave/comparison.md", existed: false }) },
        }] }],
      },
    };
    usePlanArtifactStore.getState().restoreCompletedDeliverables(
      SESSION, [message], "presented_created_documents");
    expect(projection().deliverables.map((artifact) => artifact.path)).toEqual([report]);
    expect(projection().activeArtifactKey).toBe(`file:${report}`);
    expect(projection().artifactFocusNonce).toBe(0); // reopening is not a new arrival
    usePlanArtifactStore.getState().restoreCompletedDeliverables(
      SESSION, [message], "presented_created_documents");
    expect(projection().deliverables).toHaveLength(1);
  });

  test("a saved created-file manifest restores docs even when tool detail was pruned", () => {
    const report = String.raw`E:\sample_project\the_cave\later-report.md`;
    usePlanArtifactStore.getState().restoreCompletedDeliverables(SESSION, [{
      role: "assistant", status: "ready", content: "[Result](the_cave/later-report.md)",
      producedArtifactPaths: [report],
    }], "presented_created_documents");
    expect(projection().deliverables.map((artifact) => artifact.path)).toEqual([report]);
    expect(projection().artifactFocusNonce).toBe(0);
  });

  test("restores a proven report whose tool path and final link were vaulted", () => {
    const report = String.raw`E:\flint_standalone\the_cave\convergence_resume\STATUS_REPORT_2026-10-10.md`;
    const token = "{{secret:ref-94d97e96-b1c3-4e4e-a8ea-4d1ad9eb4051}}";
    const event = {
      type: "toolExecuted", sessionId: SESSION, toolName: "write_file", ok: true,
      output: { path: token + ".md", existed: false },
      targetView: { path: report },
    } as unknown as ExecutionEvent;
    deliver(event);
    expect(projection().createdPaths).toContain(report);

    const content = `Report: [STATUS_REPORT_2026-10-10.md]({{secret:${token}\n`;
    answerIn("presented_created_documents", content);
    expect(projection().deliverables.map((artifact) => artifact.path)).toContain(report);
    const repaired = repairVaultedDocumentLinksForDisplay(content, projection().createdPaths);
    expect(repaired).not.toContain("]({{secret:");
    const href = repaired.match(/\]\(([^)]+)\)/)?.[1] ?? null;
    expect(parseSourceReference(href)?.path).toBe(report);
    expect(repairVaultedDocumentLinksForDisplay(content, [])).toBe(content);

    usePlanArtifactStore.setState({ projections: {}, activeProjectionBySession: {} });
    usePlanArtifactStore.getState().restoreCompletedDeliverables(SESSION, [{
      role: "assistant", status: "ready", content,
      toolTimeline: {
        schemaVersion: 2, host: { messageId: "assistant-1", source: "code" },
        items: [{ kind: "toolGroup", id: "tool-group", title: "Wrote 1 file", tools: [{
          toolCallId: "call-write", toolName: "write_file", status: "success",
          target: { path: report, summary: "Write status report" },
          correlation: { toolCallId: "call-write" },
          output: { text: JSON.stringify(event.output) },
        }] }],
      },
    }], "presented_created_documents");
    expect(projection().createdPaths).toContain(report);
    expect(projection().deliverables.map((artifact) => artifact.path)).toContain(report);
  });

  test("ambiguous or unproven redacted file links are never revived", () => {
    const report = "[report.md]({{secret:{{secret:ref-11111111-1111-1111-1111-111111111111}}";
    const a = String.raw`E:\a\report.md`;
    const b = String.raw`E:\b\report.md`;
    expect(repairVaultedDocumentLinksForDisplay(report, [a, b])).toBe(report);
    expect(repairVaultedDocumentLinksForDisplay(report, [String.raw`E:\a\other.md`])).toBe(report);
  });
});

describe("arrival steals no focus from another session (§4.5, matrix N/O)", () => {
  const A = "attention-a";
  const B = "attention-b";
  const REPORT_A = String.raw`E:\a\report.md`;
  const REPORT_B = String.raw`E:\b\report.md`;
  const settle = () => new Promise((resolve) => setTimeout(resolve, 20));

  beforeEach(() => {
    resetResultArrivalPresenterForTests();
    usePlanArtifactStore.setState({ projections: {}, activeProjectionBySession: {} });
    useWorkspaceLayoutStore.setState({ layoutsBySession: {} });
    useSurfaceFocusStore.setState({ sessionBySurface: { "surface-1": A, "surface-2": B }, focusedSurfaceId: "surface-1" });
    ensureResultArrivalPresenter();
  });

  test("a background session records its result without touching the foreground layout, and delivers it once when focused", async () => {
    deliver(wrote(REPORT_B, true), B);
    answer(`Wrote ${REPORT_B}`, B);
    await settle();
    expect(hasPendingArtifactArrival(B)).toBe(true);
    expect(sessionWorkspaceHasSurface(B, "artifacts")).toBe(false);
    expect(useWorkspaceLayoutStore.getState().layoutsBySession.__workstation__).toBeUndefined();

    useSurfaceFocusStore.getState().focusSurface("surface-2");
    await settle();
    expect(sessionWorkspaceHasSurface(B, "artifacts")).toBe(true);
    expect(hasPendingArtifactArrival(B)).toBe(false);
  });

  test("the foreground owning session opens its own result", async () => {
    deliver(wrote(REPORT_A, true), A);
    answer(`Wrote ${REPORT_A}`, A);
    await settle();
    expect(sessionWorkspaceHasSurface(A, "artifacts")).toBe(true);
    expect(sessionWorkspaceHasSurface(B, "artifacts")).toBe(false);
  });

  test("a foreground HTML result opens the built-in Browser instead of Artifacts", async () => {
    const page = String.raw`E:\a\page.html`;
    deliver(wrote(page, true), A);
    answer(`Wrote ${page}`, A);
    await settle();

    expect(sessionWorkspaceHasSurface(A, "browser")).toBe(true);
    expect(sessionWorkspaceHasSurface(A, "artifacts")).toBe(false);
    expect(takeBrowserLocalOpen(A)).toEqual({ path: page, sandboxHtml: true });
  });

  test("current write_file existed:false creation evidence auto-opens HTML", async () => {
    const page = String.raw`E:\a\current-write-result.html`;
    deliver(wroteWithExisted(page, false), A);
    answer(`Done. The file is at ${page}`, A);
    await settle();

    expect(projection(A).createdPaths).toContain(page);
    expect(sessionWorkspaceHasSurface(A, "browser")).toBe(true);
    expect(takeBrowserLocalOpen(A)).toEqual({ path: page, sandboxHtml: true });
  });

  test("dismissed content is not reopened by duplicates, later mentions or unrelated store changes", async () => {
    deliver(wrote(REPORT_A, true), A);
    answer(`Wrote ${REPORT_A}`, A);
    await settle();
    closeSessionWorkspaceSurface(A, "artifacts");
    expect(sessionWorkspaceHasSurface(A, "artifacts")).toBe(false);

    answer(`Wrote ${REPORT_A} again`, A);
    usePlanArtifactStore.getState().setActiveArtifact(A, `file:${REPORT_A}`);
    // A mode switch is not an arrival: nothing in the opener depends on it,
    // and no arrival nonce moves.
    await settle();
    expect(sessionWorkspaceHasSurface(A, "artifacts")).toBe(false);
  });

  test("a genuinely new result arrives once", async () => {
    deliver(wrote(REPORT_A, true), A);
    answer(`Wrote ${REPORT_A}`, A);
    await settle();
    closeSessionWorkspaceSurface(A, "artifacts");
    const summary = String.raw`E:\a\summary.md`;
    deliver(wrote(summary, true), A);
    answer(`And ${summary}`, A);
    await settle();
    expect(sessionWorkspaceHasSurface(A, "artifacts")).toBe(true);
  });
});
