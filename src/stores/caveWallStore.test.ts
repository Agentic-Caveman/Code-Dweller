import { afterEach, describe, expect, test } from "bun:test";
import { useCaveWallStore } from "./caveWallStore";

describe("caveWallStore", () => {
  afterEach(() => {
    useCaveWallStore.setState({ openPaintingId: null });
  });

  test("remembers the active painting across surface unmounts", () => {
    useCaveWallStore.getState().setOpenPaintingId("painting-123");
    expect(useCaveWallStore.getState().openPaintingId).toBe("painting-123");
  });

  test("back-to-wall navigation clears the remembered painting", () => {
    useCaveWallStore.getState().setOpenPaintingId("painting-123");
    useCaveWallStore.getState().setOpenPaintingId(null);
    expect(useCaveWallStore.getState().openPaintingId).toBeNull();
  });
});
