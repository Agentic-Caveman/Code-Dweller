import { beforeEach, describe, expect, test, vi } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import type { ReactElement } from "react";
import TestRenderer, { act } from "react-test-renderer";

/**
 * P9.3: the run-operational panel renders backend-owned truth (capability,
 * workspace, result, environment, validation, cleanup, fallout) and invokes
 * real backend IPC for every recovery action. React never infers state, and
 * no internal identifiers leak into the normal flow.
 */

const invokeCalls: Array<{ command: string; args?: Record<string, unknown> }> = [];
const invokeFailures = new Map<string, string>();

vi.mock("@tauri-apps/api/core", () => ({
  invoke: async (command: string, args?: Record<string, unknown>) => {
    invokeCalls.push({ command, args });
    const failure = invokeFailures.get(command);
    if (failure) throw new Error(failure);
    return null;
  },
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: async () => () => undefined,
  emit: async () => undefined,
}));

import { AgentRunOperationalPanel } from "./AgentRunOperationalPanel";
import { useAgentRunStore } from "../../stores/agentRunStore";
import type {
  AgentRun,
  AgentRunSession,
  RunDetailProjection,
} from "../../ipc/agentRuns";

const PARENT = "sess-p93-parent";
const RUN_ID = "sess-p93-run-1";

function detailFixture(overrides: Partial<RunDetailProjection> = {}): RunDetailProjection {
  return {
    capability: { state: "ready" },
    workspace: { kind: "private_worker", selectedScope: null, projectId: null },
    result: {
      state: "ready_for_review",
      latestRevision: 1,
      gitDeltaPresent: true,
      retained: null,
      disposition: null,
      pendingArtifacts: 0,
    },
    execution: null,
    validation: null,
    actions: {
      retryCleanup: false,
      resolveFallout: false,
      materializeRetained: false,
      prepareEnvironment: false,
      runValidation: false,
    },
    ...overrides,
  };
}

function runFixture(overrides: Partial<AgentRun> = {}): AgentRun {
  return {
    parentSessionId: PARENT,
    soulId: "CODING",
    ordinal: 1,
    displayName: "CODING 1",
    objective: "P9.3 panel fixture",
    status: "ready_for_review",
    correctionRound: 0,
    lastActivityAt: new Date().toISOString(),
    finishedAt: null,
    detail: detailFixture(),
    ...overrides,
  } as AgentRun;
}

function sessionFixture(overrides: Partial<AgentRun> = {}): AgentRunSession {
  return {
    sessionId: RUN_ID,
    run: runFixture(overrides),
  } as AgentRunSession;
}

function renderPanel(session: AgentRunSession): string {
  return renderToStaticMarkup(
    createElement(AgentRunOperationalPanel, {
      session,
      onError: () => undefined,
    }) as ReactElement,
  );
}

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  invokeCalls.length = 0;
  invokeFailures.clear();
  useAgentRunStore.setState({ rostersBySession: {}, loading: false, lastError: null });
});

describe("AgentRunOperationalPanel", () => {
  test("keeps operational diagnostics collapsed by default", () => {
    const markup = renderPanel(sessionFixture());
    expect(markup).toContain('data-run-operational-details="true"');
    expect(markup).toContain("Run details");
    expect(markup).not.toContain('data-run-operational-details="true" open');
  });

  test("renders a private worker that is preparing its environment", () => {
    const markup = renderPanel(
      sessionFixture({
        status: "working",
        detail: detailFixture({
          execution: {
            state: "preparing",
            policy: "automatic_bounded",
            estimatedBytes: 1_500_000,
            generation: "gen-1234567890",
            captureQuality: "best_effort",
            failureKind: null,
            blockers: null,
          },
        }),
      }),
    );
    expect(markup).toContain("Private worker workspace");
    expect(markup).toContain("Environment preparing");
    expect(markup).toContain("1.4 MB");
  });

  test("renders a source-only worker without claiming preparation", () => {
    const markup = renderPanel(
      sessionFixture({
        detail: detailFixture({
          execution: {
            state: "source_only",
            policy: "source_only",
            estimatedBytes: null,
            generation: null,
            captureQuality: null,
            failureKind: null,
            blockers: null,
          },
        }),
      }),
    );
    expect(markup).toContain("Source-only");
    expect(markup).not.toContain("prepared");
  });

  test("renders shared/private placement and result semantics from backend-owned projection", () => {
    const shared = renderPanel(
      sessionFixture({
        detail: detailFixture({
          workspace: {
            kind: "shared_project_read_write",
            selectedScope: null,
            projectId: null,
            placement: "shared_parent",
            placementReason: "shared_default",
            isolationRequest: "omitted",
            sourceAccess: "read_write",
          },
          result: {
            state: "ready_for_review",
            latestRevision: 1,
            gitDeltaPresent: false,
            sourceDisposition: "already_in_effective_workspace",
            retained: null,
            disposition: null,
            pendingArtifacts: 0,
          },
        }),
      }),
    );
    expect(shared).toContain("Uses Main&#x27;s workspace; source changes apply immediately.");
    expect(shared).toContain("review/acknowledgement only");
    expect(shared).toContain('data-workspace-placement="shared_parent"');

    const selectivePrivate = renderPanel(
      sessionFixture({
        detail: detailFixture({
          workspace: {
            kind: "private_worker",
            selectedScope: null,
            projectId: null,
            placement: "private_child",
            placementReason: "delegation_request",
            isolationRequest: "required",
            sourceAccess: "read_write",
          },
          result: {
            state: "ready_for_review",
            latestRevision: 1,
            gitDeltaPresent: true,
            sourceDisposition: "pending_private_integration",
            retained: null,
            disposition: null,
            pendingArtifacts: 0,
          },
        }),
      }),
    );
    expect(selectivePrivate).toContain("Private workspace; source changes require integration.");
    expect(selectivePrivate).toContain("requested for this delegation");
    expect(selectivePrivate).toContain("Private source changes remain behind an integration boundary.");
    expect(selectivePrivate).toContain('data-workspace-placement-reason="delegation_request"');
  });

  test("renders ready for review with current passing validation", () => {
    const markup = renderPanel(
      sessionFixture({
        detail: detailFixture({
          validation: {
            state: "passed",
            reason: "all configured mandatory validation commands produced current evidence",
            current: true,
            workerResultRevision: 1,
            candidateHead: "a".repeat(40),
            environmentGeneration: "gen-1234567890",
            backendProfile: "direct_argv_process_tree",
            validatedRepositoryFingerprint: "b".repeat(64),
            commands: [
              {
                id: "probe",
                label: "Probe suite",
                outcome: "passed",
                exitCode: 0,
                cacheHit: false,
                durationMs: 1200,
              },
            ],
            updatedAt: new Date().toISOString(),
          },
        }),
      }),
    );
    expect(markup).toContain("Ready for review");
    expect(markup).toContain("validation passed");
    expect(markup).toContain("Probe suite");
    expect(markup).toContain("validation provenance");
  });

  test("renders validation blocked with the backend's reason", () => {
    const markup = renderPanel(
      sessionFixture({
        detail: detailFixture({
          validation: {
            state: "blocked",
            reason: "worker environment is not prepared",
            current: null,
            commands: [],
          },
        }),
      }),
    );
    expect(markup).toContain("validation blocked");
    expect(markup).toContain("Validation could not complete under the current run state");
    expect(markup).not.toContain("worker environment is not prepared");
  });

  test("makes unresolved fallout impossible to miss and offers the real disposition action", () => {
    const markup = renderPanel(
      sessionFixture({
        fallout: { resultRevision: 1, disposition: "unresolved" },
        detail: detailFixture({
          actions: {
            retryCleanup: false,
            resolveFallout: true,
            materializeRetained: false,
            prepareEnvironment: false,
            runValidation: false,
          },
        }),
      }),
    );
    expect(markup).toContain("Unresolved command fallout");
    expect(markup).toContain("outlive a released private workspace");
    expect(markup).toContain("Worker Result r1");
    expect(markup).toContain("Mark fallout resolved");
  });

  test("shows accepted result and failed cleanup simultaneously", () => {
    const markup = renderPanel(
      sessionFixture({
        status: "completed",
          cleanup: {
            status: "failed",
            failure: {
              category: "locked",
              detail: "worker checkout E:\\internal\\worker is locked by a running process",
              attemptedAt: new Date().toISOString(),
              retryable: true,
            },
          attempts: 1,
          lastAttemptAt: null,
          disposalReason: "accepted_result",
          resultRevision: 1,
        },
        detail: detailFixture({
          result: {
            state: "accepted",
            latestRevision: 1,
            gitDeltaPresent: true,
            retained: null,
            disposition: { review: "accepted", git: "accepted", retained: "materialized", dispositionRevision: 3 },
            pendingArtifacts: 0,
          },
          actions: {
            retryCleanup: true,
            resolveFallout: false,
            materializeRetained: false,
            prepareEnvironment: false,
            runValidation: false,
          },
        }),
      }),
    );
    expect(markup).toContain("Result accepted");
    expect(markup).toContain("Workspace cleanup failed");
    expect(markup).toContain("Workspace files are still in use");
    expect(markup).not.toContain("E:\\internal\\worker");
    expect(markup).toContain("Retry cleanup");
  });

  test("shows a retained-only result even when the Git delta is empty", () => {
    const markup = renderPanel(
      sessionFixture({
        detail: detailFixture({
          result: {
            state: "ready_for_review",
            latestRevision: 1,
            gitDeltaPresent: false,
            retained: {
              count: 2,
              totalBytes: 4096,
              destinations: ["the_cave/report-a.md", "the_cave/report-b.md"],
              hiddenDestinations: 0,
              managedArtifacts: 2,
              mediatedWrites: 0,
              observedFilesystem: 0,
            },
            disposition: null,
            pendingArtifacts: 0,
          },
        }),
      }),
    );
    expect(markup).toContain("No Git changes");
    expect(markup).toContain("2 retained output files");
    expect(markup).toContain("the_cave/report-a.md");
  });

  test("labels pending managed artifacts as worker-owned, not written to the parent project", () => {
    const markup = renderPanel(
      sessionFixture({
        detail: detailFixture({
          workspace: { kind: "shared_project_read_only", selectedScope: "src/api", projectId: null },
          result: {
            state: "collecting",
            latestRevision: null,
            gitDeltaPresent: null,
            retained: null,
            disposition: null,
            pendingArtifacts: 3,
          },
        }),
      }),
    );
    expect(markup).toContain("Shared project · read-only");
    expect(markup).toContain("3 staged output files");
    expect(markup).toContain("worker-owned");
    expect(markup).not.toContain("already written");
  });

  test("keeps internal identifiers and physical paths out of the normal flow", () => {
    const markup = renderPanel(
      sessionFixture({
        detail: detailFixture({
          capability: {
            state: "blocked",
            transition: {
              state: "failed",
              fromRevision: 1,
              toRevision: 2,
              requestedProfile: "execute",
              failure: "workspace E:\\internal\\worker preparation failed",
            },
          },
          workspace: { kind: "private_worker", selectedScope: null, projectId: null },
          validation: {
            state: "passed",
            reason: "validated E:\\internal\\worker",
            current: true,
            candidateHead: "a".repeat(40),
            validatedRepositoryFingerprint: "b".repeat(64),
            commands: [],
          },
        }),
      }),
    );
    expect(markup).not.toContain(PARENT);
    expect(markup).not.toContain(RUN_ID);
    expect(markup).not.toContain("sess-");
    expect(markup).not.toContain("E:\\");
    expect(markup).not.toContain("validated E:");
    // Hashes render as short display forms by default.
    expect(markup).not.toContain("a".repeat(40));
    expect(markup).not.toContain("b".repeat(64));
  });

  test("bounds large retained inventories with a compact preview", () => {
    // Backend shape: the durable total is 12, but the projection itself has
    // already bounded the destination list to 8 and reports the other 4 via
    // hiddenDestinations. The UI trims that bounded preview to 5, so seven
    // destinations are hidden from the normal panel in total.
    const destinations = Array.from({ length: 8 }, (_, index) => `the_cave/output-${index}.txt`);
    const markup = renderPanel(
      sessionFixture({
        detail: detailFixture({
          result: {
            state: "ready_for_review",
            latestRevision: 1,
            gitDeltaPresent: false,
            retained: {
              count: 12,
              totalBytes: 2048,
              destinations,
              hiddenDestinations: 4,
              managedArtifacts: 12,
              mediatedWrites: 0,
              observedFilesystem: 0,
            },
            disposition: null,
            pendingArtifacts: 0,
          },
        }),
      }),
    );
    expect(markup).toContain("12 retained output files");
    expect(markup).toContain("and 7 more");
    // Compact preview only — never the full inventory.
    expect(markup).toContain("output-4.txt");
    expect(markup).not.toContain("output-5.txt");
  });

  test("renders only actions the backend says are executable and routes them to real IPC", async () => {
    let renderer: TestRenderer.ReactTestRenderer | undefined;
    await act(async () => {
      renderer = TestRenderer.create(
        createElement(AgentRunOperationalPanel, {
          session: sessionFixture({
            detail: detailFixture({
              actions: {
                retryCleanup: true,
                resolveFallout: true,
                materializeRetained: true,
                prepareEnvironment: true,
                runValidation: true,
              },
            }),
          }),
          onError: () => undefined,
        }),
      );
    });
    const root = renderer!.root;
    const buttonByLabel = (label: string) =>
      root.findAll((node) => node.props?.["data-run-action"] === label);

    expect(
      invokeCalls.some((call) => call.command === "agent_run_detail"),
    ).toBe(true);

    expect(buttonByLabel("retry_cleanup").length).toBe(1);
    expect(buttonByLabel("resolve_fallout").length).toBe(1);
    expect(buttonByLabel("materialize_retained").length).toBe(1);
    expect(buttonByLabel("prepare_environment").length).toBe(1);
    expect(buttonByLabel("run_validation").length).toBe(1);

    await act(async () => {
      buttonByLabel("retry_cleanup")[0].props.onClick();
    });
    const retryCall = invokeCalls.find((call) => call.command === "agent_run_retry_cleanup");
    expect(retryCall).toBeDefined();
    expect(retryCall?.args?.runId).toBe(RUN_ID);
    expect(retryCall?.args?.parentSessionId).toBe(PARENT);

    await act(async () => {
      buttonByLabel("resolve_fallout")[0].props.onClick();
    });
    expect(invokeCalls.some((call) => call.command === "agent_run_disposition_fallout")).toBe(true);
    await act(async () => {
      renderer?.unmount();
    });
  });

  test("renders no action buttons when the backend offers none", () => {
    const markup = renderPanel(sessionFixture());
    expect(markup).not.toContain("data-run-action");
    expect(markup).not.toContain("Retry cleanup");
    expect(markup).not.toContain("Mark fallout resolved");
    expect(markup).not.toContain("Accept retained outputs");
    expect(markup).not.toContain("Run validation");
  });

  test("does not echo internal backend paths when a recovery action fails", async () => {
    invokeFailures.set(
      "agent_run_retry_cleanup",
      "worker checkout E:\\internal\\worker still exists after removal attempts",
    );
    let observedError: string | null = null;
    let renderer: TestRenderer.ReactTestRenderer | undefined;
    await act(async () => {
      renderer = TestRenderer.create(
        createElement(AgentRunOperationalPanel, {
          session: sessionFixture({
            cleanup: {
              status: "failed",
              failure: {
                category: "locked",
                detail: "worker checkout E:\\internal\\worker is locked",
                attemptedAt: new Date().toISOString(),
                retryable: true,
              },
              attempts: 1,
              lastAttemptAt: null,
              disposalReason: "accepted_result",
              resultRevision: 1,
            },
            detail: detailFixture({
              actions: {
                retryCleanup: true,
                resolveFallout: false,
                materializeRetained: false,
                prepareEnvironment: false,
                runValidation: false,
              },
            }),
          }),
          onError: (message) => {
            observedError = message;
          },
        }),
      );
    });
    const button = renderer!.root.find(
      (node) => node.props?.["data-run-action"] === "retry_cleanup",
    );
    await act(async () => {
      button.props.onClick();
      await Promise.resolve();
    });
    expect(observedError).toContain("Workspace cleanup could not be retried");
    expect(observedError).not.toContain("E:\\internal\\worker");
    await act(async () => {
      renderer?.unmount();
    });
  });
});
