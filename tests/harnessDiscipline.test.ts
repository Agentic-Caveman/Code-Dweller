import { describe, expect, test } from "bun:test";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";

// The JavaScript half of the same invariant the Rust `test_discipline` module
// enforces: `cargo test` and `bun test` may use controlled loopback
// networking, but neither may need the public Internet, and neither may launch
// a browser engine the project does not own.
//
// Code Dweller's browser architecture is an in-app WebView2 pane plus an
// explicitly supplied local CDP endpoint. The owned headless browser was
// deleted in 39abb9bc and came back through a single test in 88ea88ed, so the
// cheap place to notice is before a dependency that downloads a Chromium is
// added to the manifest in the first place.

const repoRoot = new URL("..", import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, "$1");

function read(...parts: string[]): string {
  return readFileSync(join(repoRoot, ...parts), "utf8").replace(/\r\n/g, "\n");
}

/** Every file under `directory` ending in one of `extensions`. */
function walk(directory: string, extensions: string[]): string[] {
  const found: string[] = [];
  for (const entry of readdirSync(directory)) {
    if (entry === "node_modules" || entry === "dist" || entry === "target" || entry === ".git") continue;
    const path = join(directory, entry);
    if (statSync(path).isDirectory()) found.push(...walk(path, extensions));
    else if (extensions.some((extension) => entry.endsWith(extension))) found.push(path);
  }
  return found;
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

  test("no script launches a headless browser", () => {
    const launchers = [
      "puppeteer.launch(",
      "chromium.launch(",
      "playwright.chromium.launch(",
      "chrome-headless-shell",
      "headless: true",
    ];
    // `import ... from "puppeteer-core"` is the connect-only client and is
    // fine; a `launch` is not, anywhere, in anything the repo runs.
    const files = [
      ...walk(join(repoRoot, "scripts"), [".mjs", ".js", ".ts"]),
      ...walk(join(repoRoot, "tests"), [".ts", ".tsx", ".mjs"]),
      ...walk(join(repoRoot, "src"), [".ts", ".tsx", ".mjs"]),
    ].filter((file) => !file.endsWith("harnessDiscipline.test.ts"));
    const offences: string[] = [];
    for (const file of files) {
      const text = readFileSync(file, "utf8");
      for (const line of text.split("\n")) {
        if (launchers.some((launcher) => line.includes(launcher))) {
          offences.push(`${file.replace(repoRoot, "")}: ${line.trim()}`);
        }
      }
    }
    expect(offences).toEqual([]);
  });

  test("no script reaches the public Internet during a test run", () => {
    // A test that needs the network is a live test and must be opted into
    // explicitly, the same rule the Rust suite enforces for its own tests.
    const network = [
      "fetch(\"http://",
      "fetch('http://",
      "fetch(\"https://",
      "fetch('https://",
      "curl ",
      "wget ",
    ];
    const files = walk(join(repoRoot, "tests"), [".ts", ".tsx", ".mjs"]).filter(
      (file) => !file.endsWith("harnessDiscipline.test.ts"),
    );
    const offences: string[] = [];
    for (const file of files) {
      const text = readFileSync(file, "utf8");
      for (const line of text.split("\n")) {
        const isLoopback = line.includes("127.0.0.1") || line.includes("localhost");
        if (isLoopback) continue;
        if (network.some((needle) => line.includes(needle))) {
          offences.push(`${file.replace(repoRoot, "")}: ${line.trim()}`);
        }
      }
    }
    expect(offences).toEqual([]);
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
