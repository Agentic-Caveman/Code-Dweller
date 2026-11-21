import { afterEach, describe, expect, test } from "bun:test";
import { useWorkshopStore } from "./workshopStore";

describe("Cave Workshop section navigation", () => {
  afterEach(() => {
    useWorkshopStore.setState({ activeTab: "Souls", editor: null });
  });

  test("remembers the last selected section when the view is reopened", () => {
    const store = useWorkshopStore.getState();
    expect(store.activeTab).toBe("Souls");

    store.setActiveTab("Pulse");
    // WorkshopView unmounts on navigation, but the same store remains alive.
    expect(useWorkshopStore.getState().activeTab).toBe("Pulse");

    useWorkshopStore.getState().setActiveTab("Skills");
    expect(useWorkshopStore.getState().activeTab).toBe("Skills");
  });

  test("changing sections preserves unsaved Soul editor content", () => {
    useWorkshopStore.setState({
      editor: {
        soulId: "CAVEMAN",
        versions: [],
        activeVersion: "default",
        selectedVersion: "default",
        path: "boot/CAVEMAN.md",
        original: "Original Soul",
        draft: "Uncommitted edits",
        loading: false,
        saving: false,
        error: null,
      },
    });

    useWorkshopStore.getState().setActiveTab("Pulse");
    useWorkshopStore.getState().setActiveTab("Souls");
    expect(useWorkshopStore.getState().editor?.draft).toBe("Uncommitted edits");
  });
});
