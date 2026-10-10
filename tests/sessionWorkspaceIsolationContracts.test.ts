import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";

describe("session-owned workspace root contracts", () => {
  test("Code Mode IPC carries the owning session for every workspace operation", () => {
    const source = readFileSync(new URL("../src/ipc/codeMode.ts", import.meta.url), "utf8");

    expect(source).toContain("sessionId?: string | null");
    expect(source).toContain("codeModeGetWorkspaceRoot(sessionId?: string | null)");
    expect(source).toContain("codeModeClearWorkspaceRoot(sessionId?: string | null)");
    expect(source).toContain("sessionId: sessionId ?? null");
  });

  test("frontend workspace hydration uses the visible session rather than a process-global root", () => {
    const store = readFileSync(new URL("../src/stores/codeModeStore.ts", import.meta.url), "utf8");
    // Hydration is a shared hook used by Code and Live Diff, so the session
    // scoping contract lives with it.
    const hydration = readFileSync(
      new URL("../src/hooks/useWorkspaceCodeHydration.ts", import.meta.url),
      "utf8",
    );

    expect(store).toContain("const sessionId = get().sessionId;");
    expect(store).toContain("codeModeGetWorkspaceRoot(sessionId)");
    expect(hydration).toContain("const chatStore = useChatHistoryStoreForSurface();");
    expect(hydration).toContain("const sessionWorkspaceRoot = chatStore((state) => state.workspaceRoot);");
    expect(hydration).not.toContain("codeModeGetWorkspaceRoot()");
  });

  test("backend workspace resolution is explicitly session-scoped", () => {
    const source = readFileSync(new URL("../src-tauri/src/code_mode.rs", import.meta.url), "utf8");
    const inference = readFileSync(new URL("../src-tauri/src/inference.rs", import.meta.url), "utf8");

    expect(source).toContain("workspace_root_for_session");
    expect(source).toContain("session_id: Option<String>");
    expect(inference).toContain("active_workspace_root(app, paths, session_id.as_deref())");
  });
});
