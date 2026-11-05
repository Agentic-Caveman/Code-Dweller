import { beforeEach, describe, expect, test } from "bun:test";
import { usePermissionSurfaceRegistry } from "./permissionSurfaceRegistry";

describe("permission surface registry", () => {
  beforeEach(() => {
    usePermissionSurfaceRegistry.getState().reset();
  });

  test("one session stays owned until its last mounted surface closes", () => {
    const registry = usePermissionSurfaceRegistry.getState();
    const releaseFirst = registry.register("worker-b");
    const releaseSecond = registry.register("worker-b");

    expect(usePermissionSurfaceRegistry.getState().mountedBySession["worker-b"]).toBe(2);
    releaseFirst();
    expect(usePermissionSurfaceRegistry.getState().mountedBySession["worker-b"]).toBe(1);
    releaseSecond();
    expect(usePermissionSurfaceRegistry.getState().mountedBySession["worker-b"]).toBeUndefined();
  });

  test("an empty session registration is a no-op", () => {
    const release = usePermissionSurfaceRegistry.getState().register("  ");
    expect(usePermissionSurfaceRegistry.getState().mountedBySession).toEqual({});
    release();
  });
});
