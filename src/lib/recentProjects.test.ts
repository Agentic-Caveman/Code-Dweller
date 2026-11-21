import { describe, expect, test } from "bun:test";
import { recentProjects } from "./recentProjects";
import type { ProjectRecord, SessionMetadata } from "../ipc/sessions";

function session(root: string | null, updatedAt: string, patch: Partial<SessionMetadata> = {}): SessionMetadata {
  return {
    sessionId: `session-${updatedAt}-${root ?? "chat"}`,
    createdAt: updatedAt,
    updatedAt,
    messageCount: 1,
    preview: "",
    title: "session",
    tokenCount: 0,
    contextSize: 0,
    interactionMode: "caveman",
    workspaceRoot: root,
    pinned: false,
    archived: false,
    ...patch,
  };
}

describe("recentProjects", () => {
  test("orders by actual recent session use and limits the picker", () => {
    const projects: ProjectRecord[] = [
      { workspaceRoot: "E:/old", createdAt: "2026-09-01T00:00:00Z" },
      { workspaceRoot: "E:/new", createdAt: "2026-09-20T00:00:00Z" },
    ];
    const sessions = [
      session("E:/old", "2026-10-01T12:00:00Z"),
      session("E:/third", "2026-09-30T12:00:00Z"),
    ];

    expect(recentProjects(projects, sessions, 2).map((item) => item.workspaceRoot)).toEqual([
      "E:/old",
      "E:/third",
    ]);
  });

  test("deduplicates equivalent Windows path spellings and ignores chats/runs/archives", () => {
    const projects: ProjectRecord[] = [
      { workspaceRoot: "E:\\Code", createdAt: "2026-09-01T00:00:00Z" },
    ];
    const sessions = [
      session("e:/code/", "2026-10-01T12:00:00Z"),
      session(null, "2026-10-02T12:00:00Z"),
      session("E:/worker", "2026-10-02T12:00:00Z", { run: {} as SessionMetadata["run"] }),
      session("E:/archive", "2026-10-02T12:00:00Z", { archived: true }),
    ];

    expect(recentProjects(projects, sessions)).toEqual([
      { workspaceRoot: "e:/code/", lastUsedAt: "2026-10-01T12:00:00Z" },
    ]);
  });

  test("merges Windows canonical project roots with ordinary session roots, preserving newest use", () => {
    const projects: ProjectRecord[] = [
      { workspaceRoot: "\\\\?\\E:\\sample_project", createdAt: "2026-08-01T00:00:00Z" },
      { workspaceRoot: "\\\\?\\E:\\codex-chatgpt-web", createdAt: "2026-08-02T00:00:00Z" },
    ];
    const sessions = [
      session("E:\\sample_project\\", "2026-10-26T10:00:00Z"),
      session("e:/sample_project", "2026-10-26T12:00:00Z"),
      session("E:/codex-chatgpt-web", "2026-10-25T10:00:00Z"),
    ];

    expect(recentProjects(projects, sessions)).toEqual([
      { workspaceRoot: "e:/sample_project", lastUsedAt: "2026-10-26T12:00:00Z" },
      { workspaceRoot: "E:/codex-chatgpt-web", lastUsedAt: "2026-10-25T10:00:00Z" },
    ]);
  });

  test("merges canonical UNC paths with ordinary network-share paths", () => {
    const projects: ProjectRecord[] = [
      { workspaceRoot: "\\\\?\\UNC\\server\\share\\repo", createdAt: "2026-08-01T00:00:00Z" },
    ];
    const sessions = [session("\\\\server\\share\\repo", "2026-10-26T12:00:00Z")];

    expect(recentProjects(projects, sessions)).toEqual([
      { workspaceRoot: "\\\\server\\share\\repo", lastUsedAt: "2026-10-26T12:00:00Z" },
    ]);
  });
});
