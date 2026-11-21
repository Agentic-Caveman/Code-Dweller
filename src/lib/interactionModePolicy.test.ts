import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { modeExperiencePolicy } from "./interactionModePolicy";
import { createChatHistoryStore } from "../stores/chatHistoryStore";
import { useWorkspaceLayoutStore } from "../stores/workspaceLayoutStore";
import type { InteractionMode } from "../stores/chatHistoryStore";

const MODES: InteractionMode[] = ["caveman", "agentic", "code"];

function source(path: string): string {
  return readFileSync(resolve(import.meta.dir, "..", path), "utf8");
}

function sourceBetween(text: string, start: string, end: string): string {
  const from = text.indexOf(start);
  const to = text.indexOf(end, from);
  expect(from).toBeGreaterThanOrEqual(0);
  expect(to).toBeGreaterThan(from);
  return text.slice(from, to);
}

describe("the three modes are three presentations of one capability set", () => {
  test("each mode has its product role and Code Dweller workspace presentation", () => {
    expect(modeExperiencePolicy("caveman").role).toBe("chat");
    expect(modeExperiencePolicy("agentic").role).toBe("project_automation");
    expect(modeExperiencePolicy("code").role).toBe("codebase_workflow");
    expect(MODES.map((mode) => modeExperiencePolicy(mode).workspaceTitle)).toEqual(["Workspace", "Workspace", "Workspace"]);
    expect(MODES.map((mode) => modeExperiencePolicy(mode).workspaceInterface)).toEqual(["office", "coding", "coding"]);
  });

  test("detail rises from human outcome to full technical record", () => {
    expect(MODES.map((mode) => modeExperiencePolicy(mode).toolDetail)).toEqual(["human", "operational", "technical"]);
    expect(MODES.map((mode) => modeExperiencePolicy(mode).evidenceDetail)).toEqual(["summary", "compact", "full"]);
    expect(MODES.map((mode) => modeExperiencePolicy(mode).diffDetail)).toEqual(["summary", "compact", "full"]);
    expect(MODES.map((mode) => modeExperiencePolicy(mode).artifactPresentation)).toEqual(["simple", "workflow", "full"]);
  });

  test("Caveman promotes nothing technical, Code promotes everything, and Subagents are promoted outside Caveman", () => {
    const caveman = modeExperiencePolicy("caveman");
    expect([caveman.promoteCode, caveman.promoteGit, caveman.promoteLiveDiff, caveman.promoteTerminal, caveman.promoteSubagents]).toEqual([false, false, false, false, false]);
    const code = modeExperiencePolicy("code");
    expect([code.promoteCode, code.promoteGit, code.promoteLiveDiff, code.promoteTerminal, code.promoteSubagents]).toEqual([true, true, true, true, true]);
    expect(modeExperiencePolicy("agentic").promoteSubagents).toBe(true);
  });

  test("created documents open themselves in Caveman and steal focus least in Code", () => {
    expect(modeExperiencePolicy("caveman").autoOpenCreatedDocuments).toBe(true);
    expect(modeExperiencePolicy("caveman").artifactArrival).toBe("created_documents");
    expect(modeExperiencePolicy("agentic").artifactArrival).toBe("presented_created");
    expect(modeExperiencePolicy("code").autoOpenCreatedDocuments).toBe(false);
    expect(modeExperiencePolicy("code").artifactArrival).toBe("presented_created_documents");
  });

  test("a renderer given no mode keeps the full technical presentation", () => {
    expect(modeExperiencePolicy(undefined)).toEqual(modeExperiencePolicy("code"));
  });
});

describe("no security or authority state is derived from the interaction mode", () => {
  const AUTHORITY = /permission|isolat|authori|binding|bound|placement|assignment|flint|capabil|allow|trust|owner|revision|root/i;

  test("the policy carries presentation fields only", () => {
    for (const mode of MODES) {
      for (const key of Object.keys(modeExperiencePolicy(mode))) {
        expect(key).not.toMatch(AUTHORITY);
      }
    }
  });

  test("the policy module reads no authority state and calls no backend", () => {
    const policy = source("lib/interactionModePolicy.ts");
    const imports = policy.split("\n").filter((line) => line.startsWith("import"));
    expect(imports).toEqual(['import type { InteractionMode } from "../stores/chatHistoryStore";']);
    expect(policy).not.toContain("invoke");
  });

  test("workspace authorization ignores interaction mode; only automatic panel presentation uses it", () => {
    const app = source("App.tsx");
    const controls = sourceBetween(app, "function WorkspaceSetupControls", "function DiffReviewChip");
    const displayOpen = sourceBetween(controls,
      "const openProjectRootForSelectedMode = async",
      "const handleRootClick");
    expect(displayOpen).toContain('modeExperiencePolicy(chipChatStore.getState().interactionMode).workspaceInterface === "coding"');
    expect(displayOpen).toContain('openPanelDocked("projectRoot", ownerSessionId)');
    const authorityControls = controls.replace(displayOpen, "");
    expect(authorityControls).not.toContain("interactionMode");
    expect(authorityControls).not.toContain("modeExperiencePolicy");
    const isolation = source("components/WorkspaceIsolationControls.tsx");
    expect(isolation).not.toContain("interactionMode");
    expect(isolation).not.toContain("modeExperiencePolicy");
    const sessions = source("ipc/sessions.ts");
    const setPolicy = sourceBetween(sessions, "export function setSessionWorkspacePolicy", "\n}\n");
    expect(setPolicy).not.toContain("interactionMode");
    const permissions = source("components/chat/PermissionsChip.tsx");
    expect(permissions).not.toContain("interactionMode");
    expect(permissions).not.toContain("modeExperiencePolicy");
  });

  test("the backend workspace-assignment owner never reads the interaction mode", () => {
    // Production code only; its tests deliberately drive mode switches.
    const assignment = readFileSync(resolve(import.meta.dir, "..", "..", "src-tauri", "src", "workspace_assignment.rs"), "utf8")
      .replace(/\r\n/g, "\n")
      .split("\nmod tests {")[0];
    expect(assignment).toContain("pub(crate) fn update_session_workspace_policy(");
    expect(assignment).not.toContain("interaction_mode");
    const permissions = readFileSync(resolve(import.meta.dir, "..", "..", "src-tauri", "src", "permissions.rs"), "utf8");
    expect(permissions).not.toContain("interaction_mode");
    // Edit staging/ledger follows the session's policy in every mode; no tool
    // path branches on which mode the chat is displayed in.
    const tools = readFileSync(resolve(import.meta.dir, "..", "..", "src-tauri", "src", "tools.rs"), "utf8");
    expect(tools).not.toMatch(/interaction_mode\.as_deref\(\)\s*[!=]=\s*Some\("(?:code|agentic|caveman)"\)/);
  });
});

describe("switching modes changes presentation and nothing else", () => {
  function authorityState(store: ReturnType<typeof createChatHistoryStore>) {
    const { interactionMode: _mode, modeEventSequence: _modeSeq, verificationSequence: _verifySeq, ...rest } = store.getState();
    return Object.fromEntries(Object.entries(rest).filter(([, value]) => typeof value !== "function"));
  }

  test("Caveman → Agentic → Code → Caveman leaves project, policy, takeover and messages untouched", async () => {
    const store = createChatHistoryStore();
    store.setState({
      workspaceRoot: "E:/project",
      editPolicy: "staging",
      activeTakeoverRunId: "run-7",
      messages: [{ id: "m1", role: "user", content: "hello", status: "ready", createdAt: 1 }],
    });
    const before = authorityState(store);

    for (const mode of ["agentic", "code", "caveman"] as const) {
      await store.getState().setInteractionMode(mode, { persist: false });
      expect(store.getState().interactionMode).toBe(mode);
      expect(authorityState(store)).toEqual(before);
    }
  });

  test("a mode switch closes no surface the user opened", async () => {
    const layoutsBefore = useWorkspaceLayoutStore.getState().layoutsBySession;
    const store = createChatHistoryStore();
    for (const mode of ["code", "caveman", "agentic", "caveman"] as const) {
      await store.getState().setInteractionMode(mode, { persist: false });
    }
    expect(useWorkspaceLayoutStore.getState().layoutsBySession).toBe(layoutsBefore);
  });
});
