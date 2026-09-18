import { beforeEach, describe, expect, test } from "bun:test";
import {
  applyWriteEvent,
  planProjectionForSession,
  usePlanArtifactStore,
} from "./planArtifactStore";
import type { ExecutionEvent } from "../ipc/executionStream";
import { artifactPanelAlreadyVisible } from "../lib/artifactPanelOpener";
import { useSessionUiStore } from "./sessionUiStore";
import { openSessionWorkspaceSurface, useWorkspaceLayoutStore } from "./workspaceLayoutStore";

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
