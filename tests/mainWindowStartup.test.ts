import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";

describe("main window startup", () => {
  // Only the primary configuration ships: tauri.debug.conf.json is a local,
  // intentionally ignored file that may expose a CDP port. Do not make a
  // version-controlled test depend on its presence.
  const config = JSON.parse(
    readFileSync(new URL("../src-tauri/tauri.conf.json", import.meta.url), "utf8"),
  );

  test("opens maximized while retaining normal desktop window controls", () => {
    const main = config.app.windows.find((window: { label: string }) => window.label === "main");
    expect(main).toBeDefined();
    expect(main.maximized).toBe(true);
    expect(main.fullscreen ?? false).toBe(false);
  });

  test("remains hidden until the webview is painted", () => {
    const main = config.app.windows.find((window: { label: string }) => window.label === "main");
    expect(main.visible).toBe(false);
  });
});
