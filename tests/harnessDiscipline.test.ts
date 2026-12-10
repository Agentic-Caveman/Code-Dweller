import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";

// Code Dweller's browser architecture is an in-app WebView2 pane plus an
// explicitly supplied local CDP endpoint. The owned headless browser was
// deleted in 39abb9bc and came back through a single test in 88ea88ed, so the
// cheap place to notice is before a dependency that downloads a Chromium is
// added to the manifest in the first place.

const repoRoot = new URL("..", import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1");

function read(...parts: string[]): string {
  return readFileSync(join(repoRoot, ...parts), "utf8").replace(/\r\n/g, "\n");
}

// Packages that bring a browser download or a driver with them. `puppeteer`
// is the one that matters here: it installs a Chromium of its own, which is
// exactly the architecture the project removed. `puppeteer-core` is the
// connect-only client the live CDP harnesses use, and is allowed.
const BROWSER_PACKAGES = [
  "puppeteer",
  "playwright",
  "playwright-core",
  "chrome-headless-shell",
  "@playwright/test",
  "cypress",
  "selenium-webdriver",
];

describe("the test and verification harness owns no browser", () => {
  test("no dependency downloads a browser engine", () => {
    const manifest = JSON.parse(read("package.json")) as {
      dependencies?: Record<string, string>;
      devDependencies?: Record<string, string>;
    };
    const declared = Object.keys({
      ...manifest.dependencies,
      ...manifest.devDependencies,
    });
    const offenders = declared.filter((name) => BROWSER_PACKAGES.includes(name));
    expect(offenders).toEqual([]);
  });

  test("the lockfile agrees with the manifest", () => {
    // A package removed from package.json but still resolved in the lockfile
    // would be reinstalled, and with it the Chromium it downloads.
    const lock = read("bun.lock");
    for (const name of BROWSER_PACKAGES) {
      expect(lock.includes(`"${name}":`)).toBe(false);
    }
  });
});
