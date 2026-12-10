import assert from "node:assert/strict";

export function quickNames(manifest) {
  assert.equal(manifest.schemaVersion, 1, "unsupported development manifest version");
  assert(Array.isArray(manifest.groups) && manifest.groups.length > 0, "empty development manifest");
  const names = manifest.groups.flatMap(group => {
    assert(typeof group.name === "string" && group.name.length && Array.isArray(group.tests) && group.tests.length, "invalid development group");
    return group.tests;
  });
  assert(names.every(name => typeof name === "string" && /^\w+(?:::\w+)+$/.test(name)), "development entries must be exact Rust test names");
  assert.equal(new Set(names).size, names.length, "duplicate development test name");
  return names;
}

export function assertQuickInventory(expected, listing, ignoredListing) {
  const parse = text => text.split(/\r?\n/).map(line => /^([\w:]+): test$/.exec(line.trim())?.[1]).filter(Boolean);
  assert.deepEqual(parse(listing).sort(), [...expected].sort(), "development inventory drift: missing, duplicate or unexpected test");
  assert.deepEqual(parse(ignoredListing), [], "development manifest contains ignored tests");
}

export function assertQuickResult(expected, output) {
  const summaries = [...output.matchAll(/test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored; (\d+) measured; (\d+) filtered out/g)];
  assert.equal(summaries.length, 1, "expected one Rust library test summary");
  const [, status, passed, failed, ignored, measured] = summaries[0];
  assert(status === "ok" && Number(passed) === expected.length && Number(failed) === 0 && Number(ignored) === 0 && Number(measured) === 0, "development test run incomplete");
  const observed = output.split(/\r?\n/).map(line => /^test ([\w:]+) \.\.\. ok$/.exec(line.trim())?.[1]).filter(Boolean);
  assert.deepEqual(observed.sort(), [...expected].sort(), "development test completion names differ from inventory");
}
