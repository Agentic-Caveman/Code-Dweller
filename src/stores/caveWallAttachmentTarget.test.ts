import { afterEach, beforeEach, describe, expect, it } from "vitest";
import {
  createChatHistoryStore,
  registerChatHistoryStore,
  resetChatHistoryRegistryForTests,
} from "./chatHistoryStore";
import {
  caveWallChatAttachmentTarget,
  useSurfaceFocusStore,
} from "./surfaceFocusStore";
import {
  WORKSTATION_LAYOUT_ID,
  defaultWorkspaceLayout,
  useWorkspaceLayoutStore,
} from "./workspaceLayoutStore";

beforeEach(() => {
  useSurfaceFocusStore.setState({ sessionBySurface: {}, focusedSurfaceId: null });
  useWorkspaceLayoutStore.setState((state) => ({
    layoutsBySession: {
      ...state.layoutsBySession,
      [WORKSTATION_LAYOUT_ID]: defaultWorkspaceLayout(),
    },
  }));
});

afterEach(() => {
  useSurfaceFocusStore.getState().releaseSurface("surface-1");
  resetChatHistoryRegistryForTests();
  useSurfaceFocusStore.setState({ sessionBySurface: {}, focusedSurfaceId: null });
});

describe("Cave Wall Send to Agent destination", () => {
  it("uses the current Main chat even when app-level focus is absent", async () => {
    const main = createChatHistoryStore();
    main.setState({ sessionId: "main-session" });
    registerChatHistoryStore(main, "main-session");
    useSurfaceFocusStore.setState({
      sessionBySurface: { "surface-1": "main-session" },
      focusedSurfaceId: null,
    });
    const target = caveWallChatAttachmentTarget();
    expect(target?.surfaceId).toBe("surface-1");
    expect(target?.store).toBe(main);
    const attachment = await target!.store.getState().addPaintingAttachment({
      manifest: "Painted image",
      imageBase64: "image-pixels",
      title: "Test",
      objectCount: 2,
    });
    expect(main.getState().smartPasteAttachments).toContainEqual(attachment);
  });

  it("does not send to a previously focused agent instead of the returning Main chat", () => {
    const main = createChatHistoryStore();
    const worker = createChatHistoryStore();
    main.setState({ sessionId: "main-session" });
    worker.setState({ sessionId: "worker-session" });
    registerChatHistoryStore(main, "main-session");
    registerChatHistoryStore(worker, "worker-session");
    useSurfaceFocusStore.setState({
      sessionBySurface: {
        "surface-1": "main-session",
        "run:worker": "worker-session",
      },
      focusedSurfaceId: "run:worker",
    });
    expect(caveWallChatAttachmentTarget()?.store).toBe(main);
  });

  it("uses a stable blank Main chat when sending before the first chat session", async () => {
    useSurfaceFocusStore.setState({
      sessionBySurface: { "surface-1": null },
      focusedSurfaceId: "surface-1",
    });
    const first = caveWallChatAttachmentTarget();
    const second = caveWallChatAttachmentTarget();
    expect(first?.store).toBe(second?.store);
    expect(first?.store.getState().sessionId).toBeNull();
    const attachment = await first!.store.getState().addPaintingAttachment({
      manifest: "First painting",
      imageBase64: "image-pixels",
      title: "New chat",
      objectCount: 1,
    });
    expect(second?.store.getState().smartPasteAttachments).toContainEqual(attachment);
  });

  it("returns no target for a registered session whose owner store is missing", () => {
    useSurfaceFocusStore.setState({
      sessionBySurface: { "surface-1": "unavailable-session" },
      focusedSurfaceId: "surface-1",
    });
    expect(caveWallChatAttachmentTarget()).toBeNull();
  });
});
