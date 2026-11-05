import { describe, expect, test } from "bun:test";
import { createOwnedSurfaceFocusRegistry } from "./ownedSurfaceFocus";

describe("owned surface focus", () => {
  test("tracks focus by immutable owner session", () => {
    const registry = createOwnedSurfaceFocusRegistry();
    const dispose = registry.register("main-chat", "session-a", "chat");
    registry.setFocused("main-chat", true);

    expect(registry.isOwnerFocused("session-a")).toBe(true);
    expect(registry.isOwnerFocused("session-b")).toBe(false);

    dispose();
    expect(registry.isOwnerFocused("session-a")).toBe(false);
  });

  test("a detached owner remains focused when the main session changes", () => {
    const registry = createOwnedSurfaceFocusRegistry();
    registry.register("detached-agent-runs", "session-a", "agents");
    registry.setFocused("detached-agent-runs", true);

    registry.register("main-chat", "session-b", "chat");
    registry.setFocused("main-chat", true);

    expect(registry.isOwnerFocused("session-a")).toBe(true);
    expect(registry.isOwnerFocused("session-b")).toBe(true);
  });

  test("disposing one surface cannot remove another surface with the same panel type", () => {
    const registry = createOwnedSurfaceFocusRegistry();
    const disposeA = registry.register("task-a", "session-a", "agents");
    registry.register("task-b", "session-b", "agents");
    registry.setFocused("task-a", true);
    registry.setFocused("task-b", true);

    disposeA();

    expect(registry.isOwnerFocused("session-a")).toBe(false);
    expect(registry.isOwnerFocused("session-b")).toBe(true);
  });
});
