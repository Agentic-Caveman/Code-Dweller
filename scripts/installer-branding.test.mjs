import { readFileSync } from "node:fs";
import { test, expect } from "bun:test";

const config = JSON.parse(readFileSync(new URL("../src-tauri/tauri.conf.json", import.meta.url), "utf8"));
const cargo = readFileSync(new URL("../src-tauri/Cargo.toml", import.meta.url), "utf8");

test("Windows installer and desktop shortcuts display Code Dweller", () => {
  expect(config.productName).toBe("Code Dweller");
  expect(config.app.windows[0].title).toBe("Code Dweller");
  // The executable's internal name stays unchanged for runtime and release scripts.
  expect(cargo).toMatch(/^name = "code-dweller"$/m);
});

test("renaming the installer does not change the existing MSI upgrade identity", () => {
  expect(config.bundle.windows.wix.upgradeCode).toBe("b4c81f1d-2607-5bdd-b6b2-5da996117072");
});
