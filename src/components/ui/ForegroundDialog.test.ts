import { describe, expect, test } from "bun:test";
import { openForegroundDialog } from "./ForegroundDialog";

describe("foreground modal top-layer lifecycle", () => {
  test("uses showModal rather than a pane-relative fixed overlay and closes on unmount", () => {
    const actions: string[] = [];
    const dialog = {
      open: false,
      showModal() {
        actions.push("showModal");
        this.open = true;
      },
      close() {
        actions.push("close");
        this.open = false;
      },
    };
    const dispose = openForegroundDialog(dialog);
    expect(actions).toEqual(["showModal"]);
    expect(dialog.open).toBe(true);
    dispose();
    expect(actions).toEqual(["showModal", "close"]);
    expect(dialog.open).toBe(false);
  });
});
