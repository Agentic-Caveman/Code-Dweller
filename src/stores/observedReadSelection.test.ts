import { describe, expect, test } from "bun:test";
import { createCodeModeStore } from "./codeModeStore";

describe("agent file observations and user Files selection", () => {
  test("successive tool reads update evidence without stealing the active file, preview or error", () => {
    const store = createCodeModeStore("read-selection");
    const userPreview = { path: "docs/selected.md", content: "user-selected", readOnly: true } as never;
    store.setState({
      workspaceRoot: "E:/repo",
      activeFilePath: "docs/selected.md",
      activeFileContent: "user-selected",
      activeFilePreview: userPreview,
      activeFileObservation: null,
      lastError: "A prior explicit navigation failed",
    });
    const selection = () => {
      const state = store.getState();
      return [state.activeFilePath, state.activeFileContent, state.activeFilePreview, state.activeFileObservation, state.lastError];
    };
    const original = selection();
    for (const [toolCallId, path, content] of [
      ["one", "E:/repo/src/local_probes.rs", "partial source"],
      ["two", "E:/repo/src/flint/http.rs", "other source"],
      ["three", "E:/repo/docs/selected.md", "new observation"],
    ]) {
      store.getState().recordObservedRead({
        type: "toolExecuted", sessionId: "read-selection", toolName: "read_file_range",
        toolCallId, output: { path, content, startLine: 20, endLine: 22, coverage: { complete: false } },
      });
      expect(selection()).toEqual(original);
    }
    expect(Object.keys(store.getState().observedReads)).toEqual([
      "src/local_probes.rs", "src/flint/http.rs", "docs/selected.md",
    ]);
    expect(store.getState().observedReads["src/flint/http.rs"].content).toBe("other source");
  });

  test("explicit selection uses previously recorded partial observations", async () => {
    const store = createCodeModeStore("read-explicit");
    store.setState({ workspaceRoot: "E:/repo" });
    store.getState().recordObservedRead({
      type: "toolExecuted", sessionId: "read-explicit", toolName: "read_file_range",
      output: { path: "E:/repo/src/partial.ts", content: "observed lines", startLine: 45, endLine: 46, coverage: { complete: false } },
    });
    expect(store.getState().activeFilePath).toBeNull();
    await store.getState().selectFile("src/partial.ts");
    expect(store.getState().activeFilePath).toBe("src/partial.ts");
    expect(store.getState().activeFileContent).toBe("observed lines");
    expect(store.getState().activeFilePreview?.content).toBe("observed lines");
    expect(store.getState().activeFileObservation?.startLine).toBe(45);
  });

  test("other sessions' tool reads cannot alter evidence or Files selection", () => {
    const store = createCodeModeStore("read-owner");
    store.setState({ activeFilePath: "docs/keep.md", activeFileContent: "keep" });
    store.getState().recordObservedRead({
      type: "toolExecuted", sessionId: "read-other", toolName: "read_file",
      output: { path: "src/alien.ts", content: "wrong session" },
    });
    expect(store.getState().observedReads).toEqual({});
    expect(store.getState().activeFilePath).toBe("docs/keep.md");
    expect(store.getState().activeFileContent).toBe("keep");
  });
});
