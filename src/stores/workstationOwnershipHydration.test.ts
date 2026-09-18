import { beforeEach, expect, test, vi } from "vitest";

const { listCatalog, resolveOwners } = vi.hoisted(() => ({
  listCatalog: vi.fn(async (): Promise<any[]> => []),
  resolveOwners: vi.fn(async () => new Map()),
}));
vi.mock("./sessionCatalog", () => ({ listSessionCatalog: listCatalog }));
vi.mock("./agentRunStore", () => ({ resolveRunOwnersFromMainRosters: resolveOwners }));
vi.mock("./chatHistoryStore", () => ({ openSessionStore: vi.fn() }));

import { resolveWorkstationSurfaceRunOwners } from "./workstationOwnershipHydration";

beforeEach(() => { vi.clearAllMocks(); listCatalog.mockResolvedValue([]); });

test("known main and run panels require no session catalog reads", async () => {
  await resolveWorkstationSurfaceRunOwners([
    { id: "main", kind: "main", title: "Main" },
    { id: "projectRoot", kind: "projectRoot", title: "Project Root", ownerSessionId: "parent" },
    { id: "run-panel", kind: "artifacts", title: "Artifacts", ownerSessionId: "run" },
    { id: "run", kind: "subagent", title: "Run", resourceId: "run" },
  ], { "surface-1": "parent" }, new Map(), new Map([
    ["run", { parentSessionId: "parent", displayName: "CODING 1" }],
  ]));
  expect(listCatalog).not.toHaveBeenCalled();
  expect(resolveOwners).not.toHaveBeenCalled();
});

test("a restored panel can resolve its main owner from the catalog without querying run rosters", async () => {
  listCatalog.mockResolvedValue([{ sessionId: "parent", mainAgentDisplayName: "CAVEMAN 1" }]);
  const names = new Map<string, string>();
  await resolveWorkstationSurfaceRunOwners([
    { id: "projectRoot", kind: "projectRoot", title: "Project Root", ownerSessionId: "parent" },
  ], {}, names, new Map());
  expect(listCatalog).toHaveBeenCalledTimes(1);
  expect(names.get("parent")).toBe("CAVEMAN 1");
  expect(resolveOwners).not.toHaveBeenCalled();
});
