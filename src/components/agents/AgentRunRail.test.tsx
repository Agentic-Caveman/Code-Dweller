import { beforeEach, describe, expect, test, vi } from "vitest";
import { createElement } from "react";
import TestRenderer, { act } from "react-test-renderer";

/**
 * P9.3: the rail surfaces blocking operational truth (unresolved fallout,
 * failed cleanup) as badges, derived ONLY from the backend projection, and
 * keeps internal identifiers out of the visible row text.
 */

vi.mock("@tauri-apps/api/core", () => ({
  invoke: async () => null,
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: async () => () => undefined,
  emit: async () => undefined,
}));

import { AgentRunRail } from "./AgentRunRail";
import { useAgentRunStore } from "../../stores/agentRunStore";
import type {
  AgentRun,
  AgentRunSession,
  RunDetailProjection,
} from "../../ipc/agentRuns";

const PARENT = "sess-rail-parent";
const RUN_ID = "sess-rail-run-1";

function detail(overrides: Partial<RunDetailProjection> = {}): RunDetailProjection {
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

function railSession(overrides: Partial<AgentRun> = {}): AgentRunSession {
  return {
    sessionId: RUN_ID,
    run: {
      parentSessionId: PARENT,
      soulId: "CODING",
      ordinal: 1,
      displayName: "CODING 1",
      objective: "rail badge fixture",
      status: "ready_for_review",
      correctionRound: 0,
      lastActivityAt: new Date().toISOString(),
      finishedAt: null,
      detail: detail(),
      ...overrides,
    } as AgentRun,
  } as AgentRunSession;
}

function seed(runs: AgentRunSession[]) {
  useAgentRunStore.setState({
    rostersBySession: {
      [PARENT]: { runs, loading: false, lastError: null },
    },
    loading: false,
    lastError: null,
  });
}

async function renderRailToText(): Promise<{
  text: string;
  hasAttribute: (attr: string) => boolean;
}> {
  let renderer: TestRenderer.ReactTestRenderer | undefined;
  await act(async () => {
    renderer = TestRenderer.create(
      createElement(AgentRunRail, {
        parentSessionId: PARENT,
        onOpenRun: () => undefined,
      }),
    );
  });
  const json = renderer?.toJSON();
  const text: string[] = [];
  let markup = "";
  const walk = (node: TestRenderer.ReactTestNode | null): void => {
    if (!node) return;
    const props = (node.props ?? {}) as Record<string, unknown>;
    markup += ` <${node.type}`;
    for (const [key, value] of Object.entries(props)) {
      if (typeof value === "string" || typeof value === "number" || value === true) {
        markup += ` ${key}=${String(value)}`;
      }
    }
    markup += ">";
    if (typeof node.children === "string") text.push(node.children);
    for (const child of node.children ?? []) {
      if (typeof child === "string") text.push(child);
      else walk(child);
    }
  };
  if (Array.isArray(json)) json.forEach(walk);
  else walk(json as TestRenderer.ReactTestNode);
  renderer?.unmount();
  return { text: text.join(" "), hasAttribute: (attr: string) => markup.includes(attr) };
}

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
});

describe("AgentRunRail operational badges", () => {
  test("badges unresolved fallout as impossible to miss", async () => {
    seed([railSession({ fallout: { resultRevision: 1, disposition: "unresolved" } })]);
    const { hasAttribute, text } = await renderRailToText();
    expect(hasAttribute(`data-run-fallout=${RUN_ID}`)).toBe(true);
    expect(text).toContain("fallout");
  });

  test("badges failed cleanup", async () => {
    seed([
      railSession({
        status: "completed",
        cleanup: {
          status: "failed",
          failure: {
            category: "locked",
            detail: "locked",
            attemptedAt: new Date().toISOString(),
            retryable: true,
          },
          attempts: 1,
          lastAttemptAt: null,
          disposalReason: "accepted_result",
          resultRevision: 1,
        },
      }),
    ]);
    const { hasAttribute, text } = await renderRailToText();
    expect(hasAttribute(`data-run-cleanup-failed=${RUN_ID}`)).toBe(true);
    expect(text).toContain("cleanup");
  });

  test("does not badge healthy runs and keeps labels human", async () => {
    seed([railSession()]);
    const { hasAttribute, text } = await renderRailToText();
    expect(hasAttribute("data-run-fallout")).toBe(false);
    expect(hasAttribute("data-run-cleanup-failed")).toBe(false);
    // Internal identifiers stay out of the visible row text: the label is the
    // backend display name, and the status stays a human phrase.
    expect(text).toContain("CODING 1");
    expect(text).toContain("ready for review");
  });
});
