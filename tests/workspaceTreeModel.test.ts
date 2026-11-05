import { describe, expect, test } from "bun:test";
import type { PendingDiff, WorkspaceDirectoryEntry, WorkspaceFileEntry } from "../src/ipc/codeMode";
import {
  buildWorkspaceTreeNodes,
  diffScopeLabel,
  diffsInScope,
  isFolderExpanded,
  toggleFolderExpansion,
  touchedFiles,
  workspaceDirectoryEntriesToNodes,
  type WorkspaceTreeFolderNode,
} from "../src/lib/workspaceTreeModel";

function entry(path: string, added = 0, removed = 0, pending = false): WorkspaceFileEntry {
  return { path, added, removed, pending };
}

function diff(path: string, added = 1, removed = 1): PendingDiff {
  return { path, oldContent: "old", newContent: "new", added, removed, registeredAt: "2026-06-10T00:00:00Z" };
}

const FILES: WorkspaceFileEntry[] = [
  entry("electron/modules/appPaths.ts", 1, 0),
  entry("electron/modules/inferenceModule.ts", 24, 21, true),
  entry("electron/main.ts"),
  entry("src/App.tsx", 3, 2),
  entry("package.json"),
  entry("CAVEMAN.md"),
];

describe("buildWorkspaceTreeNodes", () => {
  test("nests files under their folders with folders sorted before files", () => {
    const nodes = buildWorkspaceTreeNodes(FILES);

    expect(nodes.map((node) => `${node.kind}:${node.name}`)).toEqual([
      "folder:electron",
      "folder:src",
      "file:CAVEMAN.md",
      "file:package.json",
    ]);

    const electron = nodes[0] as WorkspaceTreeFolderNode;
    expect(electron.path).toBe("electron");
    expect(electron.children.map((node) => `${node.kind}:${node.name}`)).toEqual([
      "folder:modules",
      "file:main.ts",
    ]);

    const modules = electron.children[0] as WorkspaceTreeFolderNode;
    expect(modules.path).toBe("electron/modules");
    expect(modules.children.map((node) => node.path)).toEqual([
      "electron/modules/appPaths.ts",
      "electron/modules/inferenceModule.ts",
    ]);
  });

  test("folders aggregate added/removed counts and pending flags from descendants", () => {
    const nodes = buildWorkspaceTreeNodes(FILES);
    const electron = nodes[0] as WorkspaceTreeFolderNode;

    expect(electron.added).toBe(25);
    expect(electron.removed).toBe(21);
    expect(electron.pending).toBe(true);

    const src = nodes[1] as WorkspaceTreeFolderNode;
    expect(src.added).toBe(3);
    expect(src.removed).toBe(2);
    expect(src.pending).toBe(false);
  });

  test("returns an empty list for no files", () => {
    expect(buildWorkspaceTreeNodes([])).toEqual([]);
  });

  test("uses complete backend directory statistics when the compact status snapshot omits descendants", () => {
    const nodes = buildWorkspaceTreeNodes(
      [entry("src/visible.ts", 2, 1)],
      [
        { path: "src", added: 102, removed: 51, pending: false },
        { path: "tests", added: 20, removed: 0, pending: true },
      ],
    );
    const src = nodes.find((node) => node.path === "src") as WorkspaceTreeFolderNode;
    const tests = nodes.find((node) => node.path === "tests") as WorkspaceTreeFolderNode;

    expect(src).toMatchObject({ added: 102, removed: 51, pending: false });
    expect(tests).toMatchObject({ added: 20, removed: 0, pending: true, children: [] });
  });
});

describe("workspaceDirectoryEntriesToNodes", () => {
  test("projects one lazy directory page without fabricating children", () => {
    const entries: WorkspaceDirectoryEntry[] = [
      {
        name: "the_cave",
        path: "the_cave",
        isDirectory: true,
      },
      {
        name: "README.md",
        path: "README.md",
        isDirectory: false,
      },
    ];
    expect(workspaceDirectoryEntriesToNodes(
      entries,
      [{ path: "README.md", added: 1, removed: 0, pending: false, untracked: false, modified: true }],
      [{ path: "the_cave", added: 4, removed: 2, pending: true }],
    )).toEqual([
      {
        kind: "folder",
        name: "the_cave",
        path: "the_cave",
        children: [],
        added: 4,
        removed: 2,
        pending: true,
      },
      {
        kind: "file",
        name: "README.md",
        path: "README.md",
        added: 1,
        removed: 0,
        pending: false,
        untracked: false,
        modified: true,
      },
    ]);
  });
});

describe("touchedFiles", () => {
  test("keeps only files with pending or git changes", () => {
    expect(touchedFiles(FILES).map((file) => file.path)).toEqual([
      "electron/modules/appPaths.ts",
      "electron/modules/inferenceModule.ts",
      "src/App.tsx",
    ]);
  });
});

describe("diffsInScope", () => {
  const diffs = [
    diff("electron/modules/appPaths.ts"),
    diff("electron/modules/inferenceModule.ts"),
    diff("src/App.tsx"),
  ];

  test("no scope shows every pending diff", () => {
    expect(diffsInScope(diffs, null)).toEqual(diffs);
  });

  test("file scope shows exactly that file's diff", () => {
    expect(diffsInScope(diffs, { path: "src/App.tsx", kind: "file" }).map((d) => d.path)).toEqual(["src/App.tsx"]);
  });

  test("folder scope combines the diffs of every changed file inside the folder", () => {
    expect(diffsInScope(diffs, { path: "electron", kind: "folder" }).map((d) => d.path)).toEqual([
      "electron/modules/appPaths.ts",
      "electron/modules/inferenceModule.ts",
    ]);
    expect(diffsInScope(diffs, { path: "electron/modules", kind: "folder" }).map((d) => d.path)).toEqual([
      "electron/modules/appPaths.ts",
      "electron/modules/inferenceModule.ts",
    ]);
  });

  test("folder scope does not match sibling folders sharing a name prefix", () => {
    const prefixed = [diff("electron/x.ts"), diff("electron-extras/y.ts")];
    expect(diffsInScope(prefixed, { path: "electron", kind: "folder" }).map((d) => d.path)).toEqual([
      "electron/x.ts",
    ]);
  });
});

describe("folder expansion state", () => {
  test("every folder is collapsed by default", () => {
    const initial: ReadonlySet<string> = new Set();
    const nodes = buildWorkspaceTreeNodes(FILES);
    const folderPaths = nodes.filter((node) => node.kind === "folder").map((node) => node.path);

    expect(folderPaths.length).toBeGreaterThan(0);
    for (const path of folderPaths) {
      expect(isFolderExpanded(initial, path)).toBe(false);
    }
  });

  test("user can expand and collapse a folder", () => {
    const initial: ReadonlySet<string> = new Set();
    const opened = toggleFolderExpansion(initial, "electron");
    expect(isFolderExpanded(opened, "electron")).toBe(true);

    const closed = toggleFolderExpansion(opened, "electron");
    expect(isFolderExpanded(closed, "electron")).toBe(false);
  });

  test("expanding one folder leaves siblings collapsed", () => {
    const opened = toggleFolderExpansion(new Set(), "electron");
    expect(isFolderExpanded(opened, "src")).toBe(false);
    expect(isFolderExpanded(opened, "electron/modules")).toBe(false);
  });

  test("a tree refresh preserves user expansion instead of re-expanding everything", () => {
    // Expansion state lives outside the node list, so rebuilding the tree
    // (what a workspace refresh does) cannot change which folders are open.
    const opened = toggleFolderExpansion(new Set(), "electron");
    const refreshedNodes = buildWorkspaceTreeNodes([...FILES, entry("src/new-file.ts", 5, 0)]);
    const refreshedFolders = refreshedNodes.filter((node) => node.kind === "folder").map((node) => node.path);

    expect(isFolderExpanded(opened, "electron")).toBe(true);
    for (const path of refreshedFolders.filter((folder) => folder !== "electron")) {
      expect(isFolderExpanded(opened, path)).toBe(false);
    }
  });

  test("toggle does not mutate the previous state snapshot", () => {
    const initial: ReadonlySet<string> = new Set();
    const next = toggleFolderExpansion(initial, "src");
    expect(initial.has("src")).toBe(false);
    expect(next.has("src")).toBe(true);
  });
});

describe("diffScopeLabel", () => {
  test("labels are user-facing", () => {
    expect(diffScopeLabel(null)).toBe("All changes");
    expect(diffScopeLabel({ path: "src/App.tsx", kind: "file" })).toBe("src/App.tsx");
    expect(diffScopeLabel({ path: "electron", kind: "folder" })).toBe("electron/");
  });
});
