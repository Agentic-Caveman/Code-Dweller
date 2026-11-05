import { act, create } from "react-test-renderer";
import { describe, expect, test, vi } from "vitest";
import { useWorkspaceGitEntry } from "./WorkspaceGitModal";
import type { InteractionMode } from "../stores/chatHistoryStore";

function Entry({ sessionId, mode, ensureSession }: { sessionId: string | null; mode: InteractionMode; ensureSession: () => Promise<string> }) {
  const entry = useWorkspaceGitEntry({ sessionId, mode, ensureSession });
  return <button onClick={entry.open} data-owner={entry.owner}>{entry.error}</button>;
}

describe("Workspace Git entry ownership", () => {
  test("an open dialog is dismissed when the visible session changes", async () => {
    const ensureSession = async () => "a";
    let renderer: ReturnType<typeof create>;
    await act(async () => { renderer = create(<Entry sessionId="a" mode="code" ensureSession={ensureSession} />); });
    await act(async () => renderer!.root.findByType("button").props.onClick());
    expect(renderer!.root.findByType("button").props["data-owner"]).toBe("a");
    await act(async () => renderer!.update(<Entry sessionId="b" mode="code" ensureSession={ensureSession} />));
    expect(renderer!.root.findByType("button").props["data-owner"]).toBeNull();
  });

  test("a late session creation cannot open Git on another session or after a mode round trip", async () => {
    for (const change of ["session", "mode"] as const) {
      let finish!: (owner: string) => void;
      const ensureSession = () => new Promise<string>((resolve) => { finish = resolve; });
      let renderer: ReturnType<typeof create>;
      await act(async () => { renderer = create(<Entry sessionId="a" mode="code" ensureSession={ensureSession} />); });
      act(() => { void renderer!.root.findByType("button").props.onClick(); });
      await act(async () => renderer!.update(<Entry sessionId={change === "session" ? "b" : "a"} mode={change === "mode" ? "caveman" : "code"} ensureSession={ensureSession} />));
      if (change === "mode") await act(async () => renderer!.update(<Entry sessionId="a" mode="code" ensureSession={ensureSession} />));
      await act(async () => finish("a"));
      expect(renderer!.root.findByType("button").props["data-owner"]).toBeNull();
      await act(async () => renderer!.unmount());
    }
  });

  test("a failed entry error stays with the session and mode that requested it", async () => {
    const ensureSession = vi.fn().mockRejectedValue(new Error("Cannot create session"));
    let renderer: ReturnType<typeof create>;
    await act(async () => { renderer = create(<Entry sessionId="a" mode="code" ensureSession={ensureSession} />); });
    await act(async () => renderer!.root.findByType("button").props.onClick());
    expect(JSON.stringify(renderer!.toJSON())).toContain("Cannot create session");
    await act(async () => renderer!.update(<Entry sessionId="b" mode="caveman" ensureSession={ensureSession} />));
    expect(JSON.stringify(renderer!.toJSON())).not.toContain("Cannot create session");
  });
});
