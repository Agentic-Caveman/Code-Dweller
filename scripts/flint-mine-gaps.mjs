#!/usr/bin/env bun
// ---------------------------------------------------------------------------
// flint-mine-gaps — the other half of the instrument.
//
// `flint-mine-corpus` measures DEMAND: what agents successfully typed into the
// shell. The differential oracle measures SUPPLY: whether Flint honours the
// fixtures someone already decided to write. Both are derived from the same
// observed distribution, so they agree with each other by construction — a
// construct nobody managed to express has no fixture, no floor, and no gap on
// either side. It is invisible to both.
//
// This miner reads the third thing: what agents asked for and did NOT get.
// Every Flint refusal carries a typed `construct` naming exactly what could not
// be honoured, in the same vocabulary the fixtures use. Nothing consumed it.
//
// Two columns, deliberately:
//
//   refused  — Flint was asked and said no. Direct unmet demand.
//   routed   — the request never reached Flint, because the redirect layer
//              classified it as a native-tool equivalent. Historically these
//              were refusals (`decision: "redirect"`); since REDIRECT-FLIP-001
//              they execute (`decision: "executed"`) and the row is a record of
//              which shell surface agents reach for rather than a denial.
//
// The second column matters because a register that counts only refusals
// systematically under-ranks whatever the harness already substitutes for. Read
// alone it would say `grep with multiple files: 2` and rank recursive search
// near the bottom — while 64 redirects were steering every repo-wide search away
// from the shell before it could ever fail.
//
// SAFETY: reads the backend's already-sanitized event payloads. No raw command
// string is persisted or executed; commands appear only as the previews the
// backend redacted, capped, and already wrote to its own log.
//
// Usage:
//   bun scripts/flint-mine-gaps.mjs            # print the register
//   bun scripts/flint-mine-gaps.mjs --write    # also emit gaps-v1.json
// ---------------------------------------------------------------------------

import { createReadStream } from "node:fs";
import { readdir, writeFile } from "node:fs/promises";
import { createInterface } from "node:readline";
import path from "node:path";
import os from "node:os";

const ROOTS = [
  { label: "tauri", dir: path.join(os.homedir(), ".codedweller", "logs") },
  { label: "electron", dir: path.join("E:\\", ".codedweller", "logs") },
];

const OUT_DIR = path.resolve(process.argv[1], "..", "..", "src-tauri", "flint-oracle");
const WRITE = process.argv.includes("--write");

// Refusal payloads arrive in two shapes: a JSON envelope Flint produced, or a
// prose instruction the tool layer wrote. Both are parsed; neither is trusted to
// be present.
function parseRefusal(text) {
  if (typeof text !== "string" || text.length === 0) return null;
  const trimmed = text.trim();
  if (trimmed.startsWith("{")) {
    try {
      const body = JSON.parse(trimmed);
      return {
        construct: body.construct ?? null,
        decision: body.decision ?? body.code ?? null,
        message: typeof body.message === "string" ? body.message : null,
        steer: body.steer?.useInstead ?? null,
      };
    } catch {
      return null;
    }
  }
  // Prose refusals from the routing layer. These are not capability gaps and
  // must not be ranked as if they were: one says the request was steered at a
  // native tool, the other that the wrong shell was active. Mixing them in is
  // what would make the register unreadable — together they outnumber every
  // real gap combined.
  const reason = /Reason:\s*([^\n]+)/.exec(trimmed);
  if (reason) {
    const message = reason[1].trim();
    const klass = /native tool|file discovery|directory listing|text search/i.test(message)
      ? "routed"
      : /PowerShell|POSIX/i.test(message)
        ? "runtime-mismatch"
        : "not_executed";
    return { construct: null, decision: klass, message, steer: null, klass };
  }
  return null;
}

// Ordinary failure, not an unmet capability: the file was missing, the path was
// wrong, the OS said no. Real, and someone else's problem.
function isPlainIoFailure(refusal) {
  const text = `${refusal.construct ?? ""} ${refusal.message ?? ""}`;
  return /could not (read|open|copy|write)|Access is denied|os error|process creation failed/i.test(
    text,
  );
}

// A construct name for grouping. Flint's own typed `construct` is preferred;
// otherwise the message is normalized enough to collapse duplicates without
// inventing a taxonomy the fixtures do not share.
function bucket(refusal) {
  if (refusal.construct) return refusal.construct;
  if (!refusal.message) return refusal.decision ?? "unclassified";
  return refusal.message
    .replace(/[A-Za-z]:\\[^\s"']+/g, "<path>")
    .replace(/\s+/g, " ")
    .slice(0, 90)
    .trim();
}

async function* logFiles() {
  for (const root of ROOTS) {
    let names = [];
    try {
      names = await readdir(root.dir);
    } catch {
      continue;
    }
    for (const name of names.sort()) {
      if (name.startsWith("execution-") && name.endsWith(".log")) {
        yield { label: root.label, file: path.join(root.dir, name) };
      }
    }
  }
}

const refused = new Map(); // construct -> { count, decision, steer }
const routed = new Map(); // useTool or prose class -> { count, decisions }
const runtimeMismatch = new Map(); // wrong-shell steers
const ioFailures = new Map(); // ordinary failures, kept out of the ranking
const stats = { logs: 0, runCommands: 0, refusals: 0, redirects: 0 };

function tally(map, key, mutate) {
  const entry = map.get(key) ?? { count: 0 };
  entry.count += 1;
  mutate?.(entry);
  map.set(key, entry);
}

for await (const { file } of logFiles()) {
  stats.logs += 1;
  const stream = createInterface({ input: createReadStream(file), crlfDelay: Infinity });
  for await (const line of stream) {
    // Cheap pre-filter before JSON.parse: these logs are tens of megabytes.
    if (!line.includes("run_command") && !line.includes("edirected")) continue;
    let event;
    try {
      event = JSON.parse(line);
    } catch {
      continue;
    }
    const payload = event.payload ?? event;
    const type = event.eventType ?? event.type ?? "";

    if (type === "toolRedirected" || type === "ToolRedirected") {
      stats.redirects += 1;
      tally(routed, payload.useTool ?? "unknown", (entry) => {
        entry.decisions ??= {};
        const decision = payload.decision ?? "unknown";
        entry.decisions[decision] = (entry.decisions[decision] ?? 0) + 1;
        entry.reasonCode ??= payload.reasonCode ?? null;
      });
      continue;
    }

    if (payload.toolName !== "run_command") continue;
    if (type !== "toolExecuted") continue;
    stats.runCommands += 1;
    if (payload.status === "success") continue;

    const view = payload.outputView ?? {};
    const refusal =
      parseRefusal(view.instruction) ?? parseRefusal(view.text) ?? parseRefusal(payload.error);
    if (!refusal) continue;
    // A command that ran and exited non-zero is not an unmet capability.
    if (typeof view.exitCode === "number") continue;
    stats.refusals += 1;
    if (refusal.klass === "routed") {
      tally(routed, "shell read/search steered to a native tool (pre-flip)", (entry) => {
        entry.decisions ??= {};
        entry.decisions.refused = (entry.decisions.refused ?? 0) + 1;
      });
      continue;
    }
    if (refusal.klass === "runtime-mismatch") {
      tally(runtimeMismatch, bucket(refusal));
      continue;
    }
    if (isPlainIoFailure(refusal)) {
      tally(ioFailures, bucket(refusal));
      continue;
    }
    tally(refused, bucket(refusal), (entry) => {
      entry.decision ??= refusal.decision;
      entry.steer ??= refusal.steer;
    });
  }
}

const rank = (map) => [...map.entries()].sort((a, b) => b[1].count - a[1].count);

const pad = (value, width) => String(value).padStart(width);
console.log(`\nFlint gap register`);
console.log(`  logs scanned          ${stats.logs}`);
console.log(`  run_command executed  ${stats.runCommands}`);
console.log(`  refusals classified   ${stats.refusals}`);
console.log(`  redirect events       ${stats.redirects}`);

console.log(`\nRefused — Flint was asked and could not honour it:`);
if (refused.size === 0) console.log("  (none)");
for (const [construct, entry] of rank(refused)) {
  const steer = entry.steer ? `  [steer: ${entry.steer}]` : "";
  console.log(`  ${pad(entry.count, 4)}  ${construct}${steer}`);
}

console.log(`\nRouted — classified as a native-tool equivalent:`);
if (routed.size === 0) console.log("  (none)");
for (const [useTool, entry] of rank(routed)) {
  const decisions = Object.entries(entry.decisions ?? {})
    .map(([name, count]) => `${name}=${count}`)
    .join(" ");
  console.log(`  ${pad(entry.count, 4)}  ${useTool}  (${decisions})`);
}

const total = (map) => [...map.values()].reduce((sum, entry) => sum + entry.count, 0);
console.log(`\nRuntime mismatch — right intent, wrong shell active:  ${total(runtimeMismatch)}`);
console.log(
  `Ordinary I/O failures (missing path, permission) — not capability gaps:  ${total(ioFailures)}`,
);

console.log(
  `\nRefusals name what to build next. Routed rows are demand the harness\n` +
    `already absorbs — suppressed, not absent. Since REDIRECT-FLIP-001 those\n` +
    `read decision=executed; any lingering decision=redirect rows are history.\n`,
);

if (WRITE) {
  const artifact = {
    version: 1,
    minedAt: new Date().toISOString(),
    source: {
      dataRootsInspected: ROOTS.map((root) => root.label),
      logsScanned: stats.logs,
      runCommandExecutions: stats.runCommands,
      rawCommandsPersisted: false,
      minedBy: "scripts/flint-mine-gaps.mjs",
      notes:
        "Unmet-demand register. `refused` is direct: Flint was asked and said no. " +
        "`routed` is suppressed demand the redirect layer classified as a native-tool " +
        "equivalent, kept because a refusal-only count under-ranks whatever the harness " +
        "already substitutes for.",
    },
    refused: rank(refused).map(([construct, entry]) => ({
      construct,
      count: entry.count,
      decision: entry.decision ?? null,
      steer: entry.steer ?? null,
    })),
    routed: rank(routed).map(([useTool, entry]) => ({
      useTool,
      count: entry.count,
      reasonCode: entry.reasonCode ?? null,
      decisions: entry.decisions ?? {},
    })),
    runtimeMismatch: rank(runtimeMismatch).map(([reason, entry]) => ({
      reason,
      count: entry.count,
    })),
    excluded: {
      note:
        "Ordinary I/O failures. Counted so the register can prove it is not " +
        "quietly dropping them, ranked separately because a missing file is not " +
        "an unmet capability.",
      ioFailures: total(ioFailures),
    },
  };
  const out = path.join(OUT_DIR, "gaps-v1.json");
  await writeFile(out, `${JSON.stringify(artifact, null, 2)}\n`, "utf8");
  console.log(`wrote ${out}`);
}
