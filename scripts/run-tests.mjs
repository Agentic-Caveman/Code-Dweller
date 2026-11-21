// The frontend test suite — all of it.
//
// This project has two test runners and neither can load the other's files:
// `bun test` cannot resolve `vitest`, and `vitest run` cannot resolve
// `bun:test`. Run either one over the whole tree and it reports the other's
// files as failures, so the natural habit is to narrow the command until it
// looks green — which is how a thousand tests in `tests/` went unrun for a
// whole session while "the tests pass" was being said out loud.
//
// So the split is discovered, never written down. Every test file is read and
// assigned to a runner by the import it actually uses. A new file joins the
// suite by existing; it cannot quietly fall outside a hardcoded glob. A file
// that imports neither runner, or both, stops the run rather than being
// skipped silently.

import { spawnSync } from "node:child_process";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative, resolve } from "node:path";

const ROOTS = ["src", "tests"];
const TEST_FILE = /\.test\.(ts|tsx|js|jsx)$/;
const SKIP_DIRS = new Set(["node_modules", "dist", "target", ".git"]);

function testFiles(dir) {
  const found = [];
  let entries;
  try {
    entries = readdirSync(dir, { withFileTypes: true });
  } catch {
    return found;
  }
  for (const entry of entries) {
    if (entry.isDirectory()) {
      if (SKIP_DIRS.has(entry.name)) continue;
      found.push(...testFiles(join(dir, entry.name)));
    } else if (TEST_FILE.test(entry.name)) {
      found.push(join(dir, entry.name));
    }
  }
  return found;
}

const bun = [];
const vitest = [];
const unclaimed = [];

for (const file of ROOTS.flatMap(testFiles)) {
  const source = readFileSync(file, "utf8");
  const usesBun = /from\s+["']bun:test["']/.test(source);
  const usesVitest = /from\s+["']vitest["']/.test(source);
  if (usesBun && usesVitest) unclaimed.push([file, "imports both runners"]);
  else if (usesBun) bun.push(file);
  else if (usesVitest) vitest.push(file);
  else unclaimed.push([file, "imports neither bun:test nor vitest"]);
}

if (unclaimed.length > 0) {
  console.error("\nThese test files belong to no runner, so nothing would run them:\n");
  for (const [file, why] of unclaimed) {
    console.error(`  ${relative(process.cwd(), file)} — ${why}`);
  }
  console.error("\nGive each one a runner, or delete it.\n");
  process.exit(1);
}

function run(label, command, args) {
  if (args.length === 0) {
    console.log(`\n=== ${label}: no files ===`);
    return true;
  }
  console.log(`\n=== ${label}: ${args.length} files ===`);
  const result = spawnSync(process.execPath, [...command, ...args.map((file) => resolve(file))], {
    stdio: "inherit",
    shell: false,
  });
  return result.status === 0;
}

// Both run even when the first fails: one red runner should not hide the other
// runner's state, which is the whole failure this script exists to prevent.
const bunOk = run("bun:test", ["test", "--isolate"], bun);
const vitestOk = run("vitest", ["x", "vitest", "run", "--exclude", "**/target/**"], vitest);

console.log(
  `\n=== frontend suite: bun:test ${bunOk ? "pass" : "FAIL"} · vitest ${vitestOk ? "pass" : "FAIL"} ===`,
);
process.exit(bunOk && vitestOk ? 0 : 1);
