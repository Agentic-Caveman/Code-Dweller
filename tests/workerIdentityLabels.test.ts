import { describe, expect, test } from "bun:test";

import {
  rootLabel,
  workspacePrimaryLabel,
} from "../src/lib/workspaceIdentity";
import { attentionSessionLabel } from "../src/lib/attentionSessionLabel";
import type { SessionMetadata } from "../src/ipc/sessions";
import type { OwnerIdentity } from "../src/lib/sessionIdentity";

const appSource = await Bun.file(new URL("../src/App.tsx", import.meta.url)).text();
const agentRunsSource = await Bun.file(
  new URL("../src/ipc/agentRuns.ts", import.meta.url),
).text();

/**
 * P9.1 identity rules: physical worker paths are legitimate operational data
 * but must never be the user's primary ownership identity. A taken-over
 * workspace's primary label is the run's backend display name; the physical
 * checkout is demoted to tooltip/diagnostic detail.
 */
describe("workspace primary identity labels", () => {
  test("a taken-over worker checkout is named by the run, not by its path", () => {
    const identity = workspacePrimaryLabel(
      "C:\\projects\\demo\\.codedweller\\worker-workspaces\\p-1a2b\\sess-run-9\\checkout",
      "CODING 3",
    );
    expect(identity.label).toBe("CODING 3 — private workspace (taken over)");
    expect(identity.label).not.toContain("checkout");
    expect(identity.label).not.toContain("codedweller");
    expect(identity.physicalPath).toBeNull();
  });

  test("the user's own project keeps its readable leaf label with the path as detail", () => {
    const identity = workspacePrimaryLabel("C:\\projects\\demo", null);
    expect(identity.label).toBe("demo");
    expect(identity.physicalPath).toBe("C:\\projects\\demo");
  });

  test("no project folder stays explicit and pathless", () => {
    expect(workspacePrimaryLabel(null, null)).toEqual({
      label: "No project folder",
      physicalPath: null,
    });
  });

  test("rootLabel reads the final segment across separators", () => {
    expect(rootLabel("C:\\projects\\demo")).toBe("demo");
    expect(rootLabel("/home/user/demo/")).toBe("demo");
  });
});

/**
 * Attention toasts surface a logical session label: raw session ids remain
 * internal/diagnostic and are never the normal toast headline.
 */
describe("attention session labels", () => {
  const catalog: SessionMetadata[] = [
    {
      sessionId: "sess-caveman-2",
      mainAgentDisplayName: "CAVEMAN 2",
      createdAt: "",
      updatedAt: "",
      messageCount: 0,
      preview: "",
      title: "My build chat",
      tokenCount: 0,
      contextSize: 0,
      interactionMode: "caveman",
      pinned: false,
      archived: false,
    },
    {
      sessionId: "sess-run-9",
      createdAt: "",
      updatedAt: "",
      messageCount: 0,
      preview: "",
      title: "CODING 3",
      tokenCount: 0,
      contextSize: 0,
      interactionMode: "caveman",
      pinned: false,
      archived: false,
      run: {
        parentSessionId: "sess-caveman-2",
        soulId: "CODING",
        ordinal: 3,
        displayName: "CODING 3",
        objective: "",
        status: "taken_over",
        correctionRound: 0,
        lastActivityAt: "",
      },
    },
  ];

  const sources = { getCatalog: () => Promise.resolve(catalog) };

  test("run-owned records compose the backend ownership label", async () => {
    const owner: OwnerIdentity = {
      sessionId: "sess-run-9",
      runId: "sess-run-9",
      parentSessionId: "sess-caveman-2",
    };
    expect(await attentionSessionLabel(owner, sources)).toBe("CAVEMAN 2 · CODING 3");
  });

  test("main agents use their durable Main Agent display name", async () => {
    const owner: OwnerIdentity = { sessionId: "sess-caveman-2" };
    expect(await attentionSessionLabel(owner, sources)).toBe("CAVEMAN 2");
  });

  test("an unknown session projects absence instead of a raw id", async () => {
    const owner: OwnerIdentity = { sessionId: "sess-gone" };
    expect(
      await attentionSessionLabel(owner, {
        getCatalog: () => Promise.resolve([]),
      }),
    ).toBeNull();
  });

  test("catalog failures fail truthfully instead of throwing", async () => {
    const owner: OwnerIdentity = { sessionId: "sess-run-9" };
    expect(
      await attentionSessionLabel(owner, {
        getCatalog: () => Promise.reject(new Error("catalog unavailable")),
      }),
    ).toBeNull();
  });

  test("the toast fallback never renders a raw session id while a label is loading or unavailable", async () => {
    const toastSource = await Bun.file(
      new URL("../src/components/WorkFinishedElsewhereToast.tsx", import.meta.url),
    ).text();
    expect(toastSource).not.toContain("sessionLabel ?? record.owner.sessionId");
    expect(toastSource).not.toContain("${sessionLabel ?? record.owner.sessionId}");
  });

  test("an unreadable durable worker record is typed and surfaced instead of looking absent", () => {
    expect(agentRunsSource).toContain("workerTruthUnavailable?:");
    expect(appSource).toContain("Worker state unavailable");
  });
});
