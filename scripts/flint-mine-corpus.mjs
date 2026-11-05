#!/usr/bin/env bun
// ---------------------------------------------------------------------------
// flint-mine-corpus — the real corpus miner the Flint design always called for
// (the_cave/Flint_Agent_Shell_Design.md, "the corpus is the spec").
//
// Walks BOTH Code Dweller data roots' execution logs (Tauri: %USERPROFILE%\
// .codedweller, Electron: E:\.codedweller — see project_data_root_split), pulls
// every run_command invocation, dedups, and ranks by real construct frequency.
//
// SAFETY (never-run-raw invariant, verified in this session): it reads the
// backend's already-sanitized `targetView.commandPreview` (secrets pre-redacted,
// capped). Raw commands are NEVER persisted or executed. The miner emits only
// (a) aggregate counts + a construct histogram, and (b) inert, tempdir-confined
// bash fixtures selected from a curated bank, weighted to the observed
// distribution. No mined command string is written to disk or run against bash.
//
// Usage:
//   bun scripts/flint-mine-corpus.mjs --report   # print distribution only
//   bun scripts/flint-mine-corpus.mjs --write    # regenerate corpus + cases
// ---------------------------------------------------------------------------

import { createReadStream } from "node:fs";
import { readdir, writeFile, mkdir } from "node:fs/promises";
import { createInterface } from "node:readline";
import assert from "node:assert/strict";
import path from "node:path";
import os from "node:os";

const ROOTS = [
  { label: "tauri", dir: path.join(os.homedir(), ".codedweller", "logs") },
  { label: "electron", dir: path.join("E:\\", ".codedweller", "logs") },
];

const OUT_DIR = path.resolve(process.argv[1], "..", "..", "src-tauri", "flint-oracle");

// --- Construct classification ------------------------------------------------
// This is a quote-aware feature scanner, not a shell parser. It only answers
// aggregate questions such as "does this preview contain an unquoted pipe?".
// Bash semantics remain owned by Flint and the differential oracle.
function classify(cmd) {
  const families = new Set();
  if (hasBacktickSubstitution(cmd)) {
    families.add("commandSubstitution");
    families.add("backtickSubstitution");
  }
  let quote = null;
  let escaped = false;

  for (let index = 0; index < cmd.length; index += 1) {
    const ch = cmd[index];
    const next = cmd[index + 1];
    const next2 = cmd[index + 2];

    if (escaped) {
      escaped = false;
      continue;
    }
    if (ch === "\\" && quote !== "'") {
      escaped = true;
      continue;
    }
    if (quote === "'") {
      if (ch === "'") quote = null;
      continue;
    }
    if (ch === "'") {
      families.add("quoting");
      quote = "'";
      continue;
    }
    if (ch === '"') {
      families.add("quoting");
      quote = quote === '"' ? null : '"';
      continue;
    }

    if (ch === "`") continue;
    if (ch === "$" && next === "(") {
      if (next2 === "(") families.add("arithmetic");
      else families.add("commandSubstitution");
      continue;
    }
    if (ch === "$" && (next === "{" || /[A-Za-z_]/.test(next ?? ""))) {
      families.add("variableExpansion");
      const tail = cmd.slice(index);
      if (/^\$\{[A-Za-z_][A-Za-z0-9_]*(?:%%?|##?|\/)/.test(tail)) {
        families.add("advancedParameterPattern");
      }
      continue;
    }

    // Operators and globs are syntax only outside quotes.
    if (quote !== null) continue;
    if (ch === "&" && next === "&") {
      families.add("andOr");
      index += 1;
    } else if (ch === "|" && next === "|") {
      families.add("andOr");
      index += 1;
    } else if (ch === "|") {
      families.add("pipeline");
    } else if (ch === ";") {
      families.add("semicolon");
    } else if (ch === ">" || ch === "<") {
      families.add("redirection");
    } else if (ch === "*" || ch === "?") {
      families.add("glob");
    } else if (ch === "[" && cmd.slice(index + 1).match(/^[A-Za-z0-9!^_-]+\]/)) {
      families.add("glob");
    }
  }

  const powershellSpecific = POWERSHELL_SIGNALS.some((rx) => rx.test(cmd));
  const dosVerb = dosLeadingVerb(cmd);
  return { families: [...families], powershellSpecific, dosVerb };
}

// Return the first executable head from the first command segment. This is
// deliberately a small, quote-aware tokenizer rather than a shell parser: the
// corpus needs a privacy-safe inventory key, not execution semantics. Safe
// wrappers and leading assignments are unwrapped so `env FOO=bar timeout 5s
// bun test` is counted as `bun`, while arguments, paths, and secrets never
// enter the generated artifact.
// Every top-level segment's words, split on the same separators the old
// first-segment-only tokenizer stopped at.
//
// The head census used to read the first segment and stop, so `printf x | rg x`
// was recorded as `printf` alone and `npm run build || exit 1` as `npm` alone.
// The right-hand side of a pipe or a list is where `grep`, `head`, `wc` and
// `exit` actually live, and the corpus is what decides which of those Flint
// implements — so half of what the agents ran was invisible to the thing
// choosing the work. `exit` reaching a capability prompt (there is no `exit`
// binary to resolve) is what surfaced it. The construct histogram already
// recorded hundreds of pipes and `&&`/`||` lists, which is the same evidence
// read from the other side.
export function segmentWordLists(command) {
  const segments = [];
  let words = [];
  let word = "";
  let started = false;
  let quote = null;
  let escaped = false;
  // Tracks the previous non-whitespace character so `&` can tell a list
  // separator from the tail of a `>&` / `<&` redirection.
  let lastNonSpace = "";
  const endWord = () => {
    if (started) {
      words.push(word);
      word = "";
      started = false;
    }
  };
  const endSegment = () => {
    endWord();
    if (words.length) segments.push(words);
    words = [];
  };
  for (const ch of String(command ?? "")) {
    if (escaped) {
      word += ch;
      started = true;
      escaped = false;
      continue;
    }
    if (ch === "\\" && quote !== "'") {
      escaped = true;
      started = true;
      continue;
    }
    if (quote) {
      if (ch === quote) quote = null;
      else word += ch;
      started = true;
      continue;
    }
    if (ch === "'" || ch === '"') {
      quote = ch;
      started = true;
      continue;
    }
    // Repeated separators (`&&`, `||`, `;;`) just close an already-closed
    // segment, which `endSegment` drops as empty rather than counting twice.
    //
    // `&` is only a separator when it is not part of a redirection. Splitting
    // `2>&1` produced a segment whose first word was `1`, and the census
    // dutifully recorded 63 commands named "1". The first-segment tokenizer had
    // the same flaw and never showed it, because it had already found its head
    // before reaching the redirection.
    if (ch === "&" && (lastNonSpace === ">" || lastNonSpace === "<")) {
      word += ch;
      started = true;
      lastNonSpace = ch;
      continue;
    }
    if (ch === "|" || ch === ";" || ch === "&") {
      endSegment();
      lastNonSpace = ch;
      continue;
    }
    if (/\s/.test(ch)) {
      endWord();
      continue;
    }
    word += ch;
    started = true;
    lastNonSpace = ch;
  }
  // An unterminated quote or trailing escape means the preview was truncated;
  // the tokenizer cannot honestly segment it, so it yields nothing rather than
  // guessing. Unchanged from the first-segment behaviour.
  if (escaped || quote) return null;
  endSegment();
  return segments;
}

function firstSegmentWords(command) {
  const segments = segmentWordLists(command);
  if (segments == null) return null;
  return segments[0] ?? [];
}

function isAssignment(word) {
  return /^[A-Za-z_][A-Za-z0-9_]*=/.test(word);
}

// Reserved words, not commands. Once the full line is segmented these lead a
// segment, and would otherwise be reported as programs the corpus says Flint
// should run. They fall into two kinds, and conflating them loses real data.
//
// A command follows these, so step past and keep looking: `do rg TODO` runs rg,
// `if grep -q x f` runs grep, `while read line` runs read.
const SHELL_KEYWORDS_BEFORE_COMMAND = new Set([
  "do", "then", "else", "elif", "if", "while", "until", "time",
]);
// These lead a header or close a block, and the segment contains no command at
// all: `for f in *.rs` names a loop variable, `done` closes one.
const SHELL_KEYWORDS_WITHOUT_COMMAND = new Set([
  "for", "case", "esac", "select", "function", "in", "fi", "done", "coproc",
]);

function normalizedExecutableHead(command) {
  return normalizedHeadFromWords(firstSegmentWords(command));
}

/// Every distinct executable head in a command, in first-seen order.
///
/// Deduped within one command: `grep a | grep b` is one command that reached for
/// `grep`, not two, which keeps the count comparable with the by-unique-command
/// figures it feeds.
function allExecutableHeads(command) {
  const segments = segmentWordLists(command);
  if (segments == null) return [];
  const heads = [];
  for (const words of segments) {
    const head = normalizedHeadFromWords(words);
    if (head && !heads.includes(head)) heads.push(head);
  }
  return heads;
}

function normalizedHeadFromWords(words) {
  if (!words?.length) return null;
  let index = 0;
  for (;;) {
    while (index < words.length && isAssignment(words[index])) index += 1;
    if (index >= words.length) return null;
    const wrapper = words[index].toLowerCase();
    if (SHELL_KEYWORDS_WITHOUT_COMMAND.has(wrapper)) return null;
    if (SHELL_KEYWORDS_BEFORE_COMMAND.has(wrapper)) {
      index += 1;
      continue;
    }
    if (wrapper === "env") {
      index += 1;
      while (index < words.length) {
        const option = words[index].toLowerCase();
        if (option === "--") {
          index += 1;
          break;
        }
        if (option === "-u" || option === "--unset") {
          index += 2;
          continue;
        }
        if (option.startsWith("-")) {
          index += 1;
          continue;
        }
        if (isAssignment(words[index])) index += 1;
        else break;
      }
      continue;
    }
    if (wrapper === "timeout") {
      index += 1;
      while (index < words.length && words[index].startsWith("-")) {
        index += words[index].includes("=") ? 1 : 2;
      }
      if (index < words.length) index += 1; // duration, e.g. 30s
      continue;
    }
    const rawHead = words[index];
    if (!rawHead) return null;
    const basename = rawHead.replace(/\\/g, "/").split("/").pop() ?? rawHead;
    // Keep only executable-like basenames. This drops PowerShell variables,
    // drive fragments, prose, and other preview artefacts without retaining
    // their contents in the corpus.
    if (!/^[A-Za-z0-9][A-Za-z0-9._+\-]*$/.test(basename)) return null;
    // A bare number is a file descriptor or an exit code, never a command.
    if (/^\d+$/.test(basename)) return null;
    // Keywords are handled above, where the two kinds can be told apart.
    return basename.toLowerCase().replace(/\.(?:exe|cmd|bat)$/i, "");
  }
}

// Windows CMD/DOS verbs. `aliased` are now served by Flint (move→mv etc., see
// docs/specs/flint-dos-verb-aliasing.md); `unsupported` are counted so a future
// alias/steer decision has evidence instead of laundering them into the bash
// histogram. `type` is intentionally omitted — it collides with bash `type`.
const DOS_ALIASED_VERBS = ["move", "ren", "rename", "copy", "del", "erase", "md", "dir", "findstr"];
// Permanent by design: cmd is shell delegation (bypasses the AST gate, denied
// like sh -c); cls is a live-screen op with no meaning in a batch runtime.
const DOS_PERMANENT_VERBS = ["cmd", "cls"];
// Not built and currently zero-demand, but doable: rd/rmdir map to rm(-r),
// xcopy/robocopy to cp -r (with a flag shim). The occurrence counter resurfaces
// them automatically if usage appears — self-tracking, not a parked TODO.
const DOS_UNBUILT_VERBS = ["rd", "rmdir", "xcopy", "robocopy"];
const DOS_UNSUPPORTED_VERBS = [...DOS_PERMANENT_VERBS, ...DOS_UNBUILT_VERBS];
const DOS_LEADING_VERBS = new Set([...DOS_ALIASED_VERBS, ...DOS_UNSUPPORTED_VERBS]);

// A command is DOS-specific when the first word of any top-level segment is a
// DOS-only verb. This is a crude segment split (a signal scanner, not a shell
// parser) — enough to answer "did the model reach for CMD here?".
function dosLeadingVerb(cmd) {
  for (const segment of cmd.split(/\|\||&&|[;|&]/)) {
    const match = segment.trim().match(/^["']?([A-Za-z][A-Za-z0-9_.-]*)/);
    if (match && DOS_LEADING_VERBS.has(match[1].toLowerCase())) return match[1].toLowerCase();
  }
  return null;
}

function hasBacktickSubstitution(cmd) {
  let quote = null;
  let escaped = false;
  let open = false;
  for (const ch of cmd) {
    if (escaped) {
      escaped = false;
      continue;
    }
    if (ch === "\\" && quote !== "'") {
      escaped = true;
      continue;
    }
    if (open) {
      if (ch === "`") return true;
      continue;
    }
    if (quote === "'") {
      if (ch === "'") quote = null;
      continue;
    }
    if (ch === "'") {
      quote = "'";
      continue;
    }
    if (ch === '"') {
      quote = quote === '"' ? null : '"';
      continue;
    }
    if (ch === "`") open = true;
  }
  return false;
}

// PowerShell-only signals: cmdlet Verb-Noun, PS variables/operators, .NET calls.
const POWERSHELL_SIGNALS = [
  /\b(Get|Set|New|Remove|Start|Stop|Select|Where|ForEach|Invoke|Test|Add|Out|Write|Read|Import|Export|ConvertTo|ConvertFrom|Measure|Sort|Group|Copy|Move|Rename)-[A-Z][A-Za-z]+/,
  /\$env:|\$_|\$PSItem|\$Matches|-eq\b|-ne\b|-match\b|-Path\b|-Recurse\b|-Filter\b/,
  /\[[A-Za-z.]+\]::/,
  /\|\s*(Select|Where|ForEach|Measure|Sort|Group|Out)-/,
];

const OBSERVED_FORM_MATCHERS = {
  advancedParameterPattern: (cmd) => /\$\{[A-Za-z_][A-Za-z0-9_]*(?:%%?|##?|\/)[^}]*\}/.test(cmd),
  backtickSubstitution: hasBacktickSubstitution,
  dollarCommandSubstitution: (cmd) => /\$\((?!\()/.test(cmd),
  shellDelegationShC: (cmd) => /(^|[;&|]\s*|\s)sh\s+-c(?:\s|$)/i.test(cmd),
  grepCount: (cmd) => /(^|[;&|]\s*|\s)grep\s+(?:-[A-Za-z]*c[A-Za-z]*|--count)(?:\s|$)/.test(cmd),
};

const UTILITY_MATCHERS = Object.fromEntries(
  ["grep", "sed", "awk", "head", "tail", "wc", "sort", "uniq"].map((name) => [
    name,
    new RegExp(`(^|[;&|]\\s*|\\s)${name}(?:\\s|$)`),
  ]),
);

// Heavyweight capability closure: the builtins (and fetch aliases) whose flag
// usage is mined so Tier priorities and alias flag-subsets stay
// evidence-driven rather than man-page-driven.
const FLAG_MINED_UTILITIES = [
  "curl", "wget", "fetch", "find", "xargs", "diff", "cut", "tr", "tee", "which", "env", "sleep",
  "date", "seq", "tar", "zip", "unzip", "sha256sum", "md5sum", "nl", "rev", "paste", "comm",
  "du", "df", "realpath", "readlink", "stat", "timeout", "ps", "kill",
  // findstr is aliased to grep; mine its flag usage so the "build a slash-flag
  // shim?" decision is evidence-driven (see flint-dos-verb-aliasing.md).
  "findstr",
];

/** Flags (`-x` / `--long`) observed after a utility name, per utility. */
function mineFlagUsage(cmd, flagUsage) {
  for (const utility of FLAG_MINED_UTILITIES) {
    const matcher = new RegExp(
      `(?:^|[;&|]\\s*|\\s)${utility}((?:\\s+(?:-{1,2}[A-Za-z0-9@=-]+|[^-|;&\\s][^|;&\\s]*))*)`,
    );
    const match = matcher.exec(cmd);
    if (!match) continue;
    const bucket = (flagUsage[utility] ??= {});
    for (const token of (match[1] ?? "").trim().split(/\s+/)) {
      if (/^-{1,2}[A-Za-z0-9@=-]+$/.test(token)) {
        bucket[token] = (bucket[token] ?? 0) + 1;
      } else if (utility === "findstr" && /^\/[A-Za-z](:.*)?$/i.test(token)) {
        // findstr uses DOS slash-flags (/I /S /R /C:"..."). Capture them so the
        // decision to build a slash-flag translation shim stays evidence-driven.
        bucket[token.slice(0, 2).toUpperCase()] = (bucket[token.slice(0, 2).toUpperCase()] ?? 0) + 1;
      }
    }
  }
}

async function listExecutionLogs(dir) {
  let entries;
  try {
    entries = await readdir(dir);
  } catch {
    return [];
  }
  return entries
    .filter((name) => /^execution-.*\.log$/.test(name))
    .map((name) => path.join(dir, name));
}

// Stream a JSONL log, yielding each run_command's sanitized commandPreview once
// per unique (toolCallId) so started/executed/permission events don't triple.
async function mineFile(file, seenCallIds, commands, perFileStats) {
  const stream = createReadStream(file, { encoding: "utf8" });
  const rl = createInterface({ input: stream, crlfDelay: Infinity });
  for await (const line of rl) {
    if (!line.includes("run_command")) continue;
    let obj;
    try {
      obj = JSON.parse(line);
    } catch {
      continue;
    }
    if (obj.toolName !== "run_command") continue;
    const preview = obj.targetView?.commandPreview;
    if (typeof preview !== "string" || !preview.trim()) continue;
    const id = obj.toolCallId ?? `${file}:${preview}`;
    if (seenCallIds.has(id)) continue;
    seenCallIds.add(id);
    perFileStats.invocations += 1;
    commands.set(preview, (commands.get(preview) ?? 0) + 1);
  }
}

async function mine() {
  const seenCallIds = new Set();
  const commands = new Map(); // commandPreview -> occurrence count
  const rootStats = [];
  for (const root of ROOTS) {
    const files = await listExecutionLogs(root.dir);
    const perFileStats = { invocations: 0 };
    for (const file of files) {
      await mineFile(file, seenCallIds, commands, perFileStats);
    }
    rootStats.push({ label: root.label, dir: root.dir, logs: files.length, invocations: perFileStats.invocations });
  }

  // Classify both the deduplicated surface and the real invocation-weighted
  // distribution. Neither view alone is enough: unique counts prevent one noisy
  // session from dominating, while invocation counts show what agents do most.
  const uniqueHistogram = {};
  const invocationHistogram = {};
  const candidateUniqueHistogram = {};
  const candidateInvocationHistogram = {};
  const zeroCounts = (keys) => Object.fromEntries(keys.map((key) => [key, 0]));
  const observedFormsByUniqueCommand = zeroCounts(Object.keys(OBSERVED_FORM_MATCHERS));
  const observedFormsByInvocation = zeroCounts(Object.keys(OBSERVED_FORM_MATCHERS));
  const candidateFormsByUniqueCommand = zeroCounts(Object.keys(OBSERVED_FORM_MATCHERS));
  const candidateFormsByInvocation = zeroCounts(Object.keys(OBSERVED_FORM_MATCHERS));
  const utilityMentionsByUniqueCommand = zeroCounts(Object.keys(UTILITY_MATCHERS));
  const utilityMentionsByInvocation = zeroCounts(Object.keys(UTILITY_MATCHERS));
  const candidateUtilityMentionsByUniqueCommand = zeroCounts(Object.keys(UTILITY_MATCHERS));
  const candidateUtilityMentionsByInvocation = zeroCounts(Object.keys(UTILITY_MATCHERS));
  let powershellSpecific = 0;
  let dosSpecific = 0;
  let bashExpressible = 0;
  const dosVerbsByUniqueCommand = {};
  const dosVerbsByInvocation = {};
  const commandHeadsByUniqueCommand = {};
  const flagUsageByUtility = {};
  for (const [cmd, occurrences] of commands) {
    // Every segment's head, not just the first. See segmentWordLists: counting
    // the first alone hid whatever ran after a pipe or an `&&`, which is most
    // of the text-processing surface and all of `exit`.
    for (const commandHead of allExecutableHeads(cmd)) {
      commandHeadsByUniqueCommand[commandHead] = (commandHeadsByUniqueCommand[commandHead] ?? 0) + 1;
    }
    mineFlagUsage(cmd, flagUsageByUtility);
    const { families, powershellSpecific: ps, dosVerb } = classify(cmd);
    const dos = dosVerb != null;
    // A DOS-led command is not bash. Exclude it from bash candidates exactly as
    // a PowerShell-specific one is, and count it in its own class so it can
    // never again be laundered into the bash histogram.
    const foreign = ps || dos;
    if (dos) {
      dosSpecific += 1;
      dosVerbsByUniqueCommand[dosVerb] = (dosVerbsByUniqueCommand[dosVerb] ?? 0) + 1;
      dosVerbsByInvocation[dosVerb] = (dosVerbsByInvocation[dosVerb] ?? 0) + occurrences;
    } else if (ps) {
      powershellSpecific += 1;
    } else {
      bashExpressible += 1;
    }
    for (const family of families) {
      uniqueHistogram[family] = (uniqueHistogram[family] ?? 0) + 1;
      invocationHistogram[family] = (invocationHistogram[family] ?? 0) + occurrences;
      if (!foreign) {
        candidateUniqueHistogram[family] = (candidateUniqueHistogram[family] ?? 0) + 1;
        candidateInvocationHistogram[family] = (candidateInvocationHistogram[family] ?? 0) + occurrences;
      }
    }
    for (const [form, matches] of Object.entries(OBSERVED_FORM_MATCHERS)) {
      if (!matches(cmd)) continue;
      observedFormsByUniqueCommand[form] = (observedFormsByUniqueCommand[form] ?? 0) + 1;
      observedFormsByInvocation[form] = (observedFormsByInvocation[form] ?? 0) + occurrences;
      if (!foreign) {
        candidateFormsByUniqueCommand[form] = (candidateFormsByUniqueCommand[form] ?? 0) + 1;
        candidateFormsByInvocation[form] = (candidateFormsByInvocation[form] ?? 0) + occurrences;
      }
    }
    let mentionsTextProcessing = false;
    for (const [utility, matcher] of Object.entries(UTILITY_MATCHERS)) {
      if (!matcher.test(cmd)) continue;
      mentionsTextProcessing = true;
      utilityMentionsByUniqueCommand[utility] = (utilityMentionsByUniqueCommand[utility] ?? 0) + 1;
      utilityMentionsByInvocation[utility] = (utilityMentionsByInvocation[utility] ?? 0) + occurrences;
      if (!foreign) {
        candidateUtilityMentionsByUniqueCommand[utility] =
          (candidateUtilityMentionsByUniqueCommand[utility] ?? 0) + 1;
        candidateUtilityMentionsByInvocation[utility] =
          (candidateUtilityMentionsByInvocation[utility] ?? 0) + occurrences;
      }
    }
    if (mentionsTextProcessing) {
      uniqueHistogram.textProcessing = (uniqueHistogram.textProcessing ?? 0) + 1;
      invocationHistogram.textProcessing = (invocationHistogram.textProcessing ?? 0) + occurrences;
      if (!foreign) {
        candidateUniqueHistogram.textProcessing = (candidateUniqueHistogram.textProcessing ?? 0) + 1;
        candidateInvocationHistogram.textProcessing =
          (candidateInvocationHistogram.textProcessing ?? 0) + occurrences;
      }
    }
  }

  return {
    rootStats,
    uniqueCommands: commands.size,
    totalInvocations: rootStats.reduce((sum, r) => sum + r.invocations, 0),
    uniqueHistogram,
    invocationHistogram,
    candidateUniqueHistogram,
    candidateInvocationHistogram,
    observedFormsByUniqueCommand,
    observedFormsByInvocation,
    candidateFormsByUniqueCommand,
    candidateFormsByInvocation,
    utilityMentionsByUniqueCommand,
    utilityMentionsByInvocation,
    candidateUtilityMentionsByUniqueCommand,
    candidateUtilityMentionsByInvocation,
    flagUsageByUtility,
    powershellSpecific,
    dosSpecific,
    dosVerbsByUniqueCommand,
    dosVerbsByInvocation,
    commandHeadsByUniqueCommand: Object.fromEntries(
      Object.entries(commandHeadsByUniqueCommand).sort(([left], [right]) => left.localeCompare(right)),
    ),
    bashExpressible,
  };
}

// --- Inert fixture bank ------------------------------------------------------
// Curated, tempdir-safe bash cases per construct family. The miner SELECTS from
// this bank weighted to the observed histogram (with a per-family floor), so the
// executed corpus is shaped by real usage without ever running a mined command.
const FIXTURE_BANK = {
  quoting: [
    { id: "quote-plain", command: "echo hello" },
    { id: "quote-single-space", command: "printf '%s\\n' 'a b'" },
    { id: "quote-operator-literal", command: "printf '%s\\n' 'a|b;c'" },
    { id: "quote-escaped-double", command: "printf '%s\\n' \"a\\\"b\"" },
    { id: "quote-mixed-adjacent", command: "printf '%s\\n' 'a'\"b\"'c'" },
    { id: "quote-empty-string", command: "printf '[%s]\\n' ''" },
    { id: "quote-dollar-in-single", command: "printf '%s\\n' '$X'" },
  ],
  expansion: [
    { id: "expansion-unquoted-split", command: "X='a b'; printf '<%s>\\n' $X" },
    { id: "expansion-quoted-nosplit", command: "X='a b'; printf '<%s>\\n' \"$X\"" },
    { id: "parameter-default", command: "echo ${MISSING:-fallback}" },
    { id: "parameter-alt", command: "X=set; echo ${X:+present}" },
    { id: "parameter-length", command: "X=abcd; echo ${#X}" },
    { id: "glob-unquoted", command: "touch alpha.txt beta.rs; printf '%s\\n' *.txt" },
    { id: "glob-question", command: "touch a1 a2 b1; printf '%s\\n' a?" },
    { id: "glob-no-match-literal", command: "printf '%s\\n' zzz*.none" },
  ],
  pipeline: [
    { id: "pipeline-grep", command: "printf '%s\\n' alpha beta | grep beta" },
    { id: "pipeline-two-stage", command: "printf '%s\\n' c b a | sort | head -n 1" },
    { id: "pipeline-wc", command: "printf 'a\\nb\\nc\\n' | wc -l" },
    { id: "and-or-recover", command: "false || echo recovered" },
    { id: "and-or-success", command: "true && echo ok" },
    { id: "and-or-chain", command: "true && echo one && echo two" },
    { id: "semicolon-sequence", command: "echo first; echo second" },
    { id: "pipeline-grep-count", command: "printf 'x\\ny\\nx\\n' | grep -c x" },
  ],
  redirection: [
    { id: "redirection-write-read", command: "printf '%s\\n' redirection > result.txt; cat result.txt" },
    { id: "redirection-stdin", command: "printf '%s\\n' input > input.txt; cat < input.txt" },
    { id: "redirection-append", command: "printf a > append.txt; printf b >> append.txt; cat append.txt" },
    { id: "redirection-stderr-file", command: "printf 'kept\\n' 2> errors.txt; cat errors.txt" },
    { id: "redirection-stderr-merge", command: "printf 'merged\\n' 2>&1" },
    { id: "redirection-discard-stderr", command: "printf 'kept\\n' 2>/dev/null" },
  ],
  substitution: [
    { id: "command-substitution", command: "echo $(printf nested)" },
    { id: "command-substitution-backtick", command: "echo `printf back`" },
    { id: "arithmetic-substitution", command: "X=7; echo $((X+5))" },
    { id: "arithmetic-precedence", command: "echo $((2 + 3 * 4))" },
    { id: "command-sub-in-arg", command: "touch $(printf gen).txt; printf '%s\\n' gen.txt" },
  ],
  textProcessing: [
    { id: "sed-substitute", command: "printf 'one one\\n' | sed 's/one/two/'" },
    { id: "sed-substitute-global", command: "printf 'one one\\n' | sed 's/one/two/g'" },
    { id: "sed-print-line", command: "printf 'a\\nb\\nc\\n' | sed -n '2p'" },
    { id: "sed-delete-line", command: "printf 'a\\nb\\nc\\n' | sed '2d'" },
    { id: "awk-field", command: "printf 'a b\\nc d\\n' | awk '{print $2}'" },
    { id: "awk-separator", command: "printf 'a:b\\nc:d\\n' | awk -F: '{print $2}'" },
    { id: "grep-insensitive", command: "printf 'Alpha\\nbeta\\n' | grep -i alpha" },
    { id: "grep-invert", command: "printf 'keep\\ndrop\\n' | grep -v drop" },
    { id: "grep-numbered", command: "printf 'x\\ny\\n' | grep -n y" },
  ],
  // WS-B: the coreutils closure lands with oracle cases. `alwaysAll` because
  // these assert coverage of brand-new builtins, not frequency weighting.
  coreutils: [
    { id: "seq-basic", command: "seq 3" },
    { id: "seq-range", command: "seq 2 5" },
    { id: "cut-fields", command: "printf 'a,b,c\\n' | cut -d, -f2" },
    { id: "cut-chars", command: "printf 'abcdef\\n' | cut -c2-4" },
    { id: "tr-translate", command: "printf 'abc\\n' | tr 'a-c' 'x-z'" },
    { id: "tr-delete", command: "printf 'banana\\n' | tr -d 'a'" },
    { id: "tee-through", command: "printf 'copy\\n' | tee out.txt; cat out.txt" },
    { id: "xargs-batch", command: "printf '1 2 3' | xargs -n 1 echo" },
    { id: "xargs-replace", command: "printf 'a\\nb\\n' | xargs -I {} echo item {}" },
    { id: "find-name", command: "mkdir -p sub; touch sub/keep.txt sub/skip.rs; find . -name '*.txt'" },
    { id: "find-type-dir", command: "mkdir -p d1; touch f1; find . -maxdepth 1 -type d | sort" },
    {
      id: "diff-unified",
      command:
        "printf 'a\\nb\\n' > f1; printf 'a\\nc\\n' > f2; diff -u --label f1 --label f2 f1 f2",
    },
    { id: "nl-number", command: "printf 'x\\ny\\n' | nl" },
    // rev is absent from Git Bash; it is covered by the Rust executor tests.
    { id: "paste-two", command: "printf '1\\n2\\n' > c1; printf 'a\\nb\\n' > c2; paste c1 c2" },
    { id: "comm-both", command: "printf 'a\\nb\\n' > s1; printf 'b\\nc\\n' > s2; comm s1 s2" },
    { id: "head-bytes", command: "printf 'hello' | head -c 3" },
    { id: "sleep-zero", command: "sleep 0" },
  ],
  // WS-B Tier 2: archives and integrity, each system using its own tar/gzip.
  archive: [
    {
      id: "tar-roundtrip",
      command:
        "mkdir pack; printf hello > pack/a.txt; tar -czf out.tgz pack; rm -r pack; tar -xzf out.tgz; cat pack/a.txt",
    },
    {
      id: "tar-list",
      command: "mkdir pack; touch pack/a.txt; tar -cf out.tar pack; tar -tf out.tar",
    },
    // sha256sum/md5sum print binary-mode `*file` markers under Git Bash on
    // Windows; hashing is asserted by the Rust executor tests instead.
  ],
  // WS-E: spec'd divergence class — bash is not the referee; the embedded
  // expectation is the versioned Flint contract (unquoted drive-prefix words
  // keep literal backslashes).
  windowsPaths: [
    {
      id: "winpath-echo-unquoted",
      command: "echo E:\\one\\two.html",
      divergence: "windows-paths",
      expect: { stdout: "E:\\one\\two.html\n", exitCode: 0 },
    },
    {
      id: "winpath-printf-unquoted",
      command: "printf '%s\\n' E:\\data\\file.txt",
      divergence: "windows-paths",
      expect: { stdout: "E:\\data\\file.txt\n", exitCode: 0 },
    },
  ],
  // Implemented builtins that frequency-weighted selection never reached. Every
  // case is bash-arbitrated and tempdir-confined. Absolute paths are reduced to
  // a basename so the two temp roots compare equal.
  builtinCoverage: [
    { id: "colon-noop", command: ": && echo ok" },
    { id: "pwd-basename", command: "mkdir -p work; cd work; basename \"$(pwd)\"" },
    { id: "cd-nested", command: "mkdir -p a/b; cd a/b; basename \"$(pwd)\"" },
    { id: "export-then-unset", command: "export X=1; echo \"$X\"; unset X; echo \"[${X:-gone}]\"" },
    { id: "ls-sorted", command: "touch b.txt a.txt; ls" },
    { id: "cp-copies-content", command: "printf 'x\\n' > a; cp a b; cat b" },
    { id: "mv-renames-and-removes", command: "printf 'x\\n' > a; mv a b; cat b; [ -e a ] || echo gone" },
    { id: "tail-last-two", command: "printf '1\\n2\\n3\\n' | tail -n 2" },
    { id: "uniq-adjacent", command: "printf 'a\\na\\nb\\n' | uniq" },
    { id: "test-file-exists", command: "touch f; test -f f && echo yes" },
    { id: "bracket-string-equal", command: "[ abc = abc ] && echo eq" },
    { id: "basename-path", command: "basename /one/two/three.txt" },
    { id: "basename-strip-suffix", command: "basename /one/two/three.txt .txt" },
    { id: "dirname-path", command: "dirname /one/two/three.txt" },
    { id: "env-wrapper", command: "env FOO=bar printf '%s\\n' ok" },
    { id: "realpath-basename", command: "mkdir -p r; basename \"$(realpath r)\"" },
    { id: "timeout-completes", command: "timeout 5 echo ok" },
    // `exit` is why this coverage family exists: it was never implemented, so it
    // reached operators as a request to resolve a nonexistent binary from PATH.
    { id: "exit-stops-script", command: "echo a; exit 0; echo b" },
    { id: "exit-status", command: "exit 3" },
    { id: "exit-after-or", command: "false || exit 7" },
    { id: "exit-truncates-to-low-byte", command: "exit 300" },
    { id: "exit-halts-remaining-chain", command: "false || exit 1 && echo unreachable" },
  ],
  // Known-answer digests. The hash is a property of the algorithm, but the
  // separator is not portable: GNU coreutils writes two spaces in text mode
  // while Git Bash on Windows writes " *" for binary mode. bash therefore
  // cannot arbitrate the line, so the contract embeds the GNU text-mode form
  // and pins the digest at the same time — a stronger check than comparing
  // against whichever local tool happens to answer.
  digests: [
    {
      id: "sha256sum-known-answer",
      command: "printf 'abc' | sha256sum",
      divergence: "digest-separator",
      expect: {
        stdout: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  -\n",
        exitCode: 0,
      },
    },
    {
      id: "md5sum-known-answer",
      command: "printf 'abc' | md5sum",
      divergence: "digest-separator",
      expect: { stdout: "900150983cd24fb0d6963f7d28e17f72  -\n", exitCode: 0 },
    },
  ],
  // Windows verbs Flint aliases onto POSIX builtins. bash cannot arbitrate
  // these — `ren`, `del`, `md` and `findstr` do not exist there — so each case
  // is a divergence contract whose expectation comes from the POSIX command it
  // aliases, not from observing Flint.
  dosAliases: [
    {
      id: "dos-copy-content",
      command: "printf 'x\\n' > a; copy a b; cat b",
      divergence: "dos-verb-alias",
      expect: { stdout: "x\n", exitCode: 0 },
    },
    {
      id: "dos-move-content",
      command: "printf 'x\\n' > a; move a b; cat b",
      divergence: "dos-verb-alias",
      expect: { stdout: "x\n", exitCode: 0 },
    },
    {
      id: "dos-ren-content",
      command: "printf 'x\\n' > a; ren a b; cat b",
      divergence: "dos-verb-alias",
      expect: { stdout: "x\n", exitCode: 0 },
    },
    {
      id: "dos-rename-content",
      command: "printf 'x\\n' > a; rename a b; cat b",
      divergence: "dos-verb-alias",
      expect: { stdout: "x\n", exitCode: 0 },
    },
    {
      id: "dos-del-removes",
      command: "printf 'x\\n' > a; del a; [ -e a ] || printf '%s\\n' gone",
      divergence: "dos-verb-alias",
      expect: { stdout: "gone\n", exitCode: 0 },
    },
    {
      id: "dos-erase-removes",
      command: "printf 'x\\n' > a; erase a; [ -e a ] || printf '%s\\n' gone",
      divergence: "dos-verb-alias",
      expect: { stdout: "gone\n", exitCode: 0 },
    },
    {
      id: "dos-md-creates",
      command: "md sub; cd sub; basename \"$(pwd)\"",
      divergence: "dos-verb-alias",
      expect: { stdout: "sub\n", exitCode: 0 },
    },
    {
      id: "dos-dir-lists",
      command: "touch a.txt b.txt; dir",
      divergence: "dos-verb-alias",
      expect: { stdout: "a.txt\nb.txt\n", exitCode: 0 },
    },
    {
      id: "dos-findstr-matches",
      command: "printf 'hay\\nneedle\\n' > f; findstr needle f",
      divergence: "dos-verb-alias",
      expect: { stdout: "needle\n", exitCode: 0 },
    },
  ],
};

// Families included in full regardless of observed weight: new-builtin
// coverage and divergence contracts are gates, not frequency samples.
const ALWAYS_ALL_FAMILIES = new Set([
  "coreutils",
  "archive",
  "windowsPaths",
  // Coverage families are never frequency-weighted. Selecting them by observed
  // frequency is what left 43 of 69 builtins ungraded: a builtin that is
  // implemented but unpopular was never compared against bash at all, so `mv`
  // could stop honouring a flag and no fixture would notice. What decides
  // whether a builtin is graded is that it exists, not how often it is used.
  "builtinCoverage",
  "dosAliases",
  "digests",
]);

// Families in the bank that are bash-expressible construct scores. The oracle's
// per-construct floors key off these names.
const SCORED_FAMILIES = Object.keys(FIXTURE_BANK);

// Map the mined histogram (which uses finer family names) onto the scored
// bank families so weighting reflects real observed frequency.
function bankWeight(histogram, family) {
  switch (family) {
    case "quoting":
      return histogram.quoting ?? 0;
    case "expansion":
      return (histogram.variableExpansion ?? 0) + (histogram.advancedParameterPattern ?? 0) + (histogram.glob ?? 0);
    case "pipeline":
      return (histogram.pipeline ?? 0) + (histogram.andOr ?? 0) + (histogram.semicolon ?? 0);
    case "redirection":
      return histogram.redirection ?? 0;
    case "substitution":
      return (histogram.commandSubstitution ?? 0) + (histogram.arithmetic ?? 0);
    case "textProcessing":
      return histogram.textProcessing ?? 0;
    default:
      return 0;
  }
}

function selectCases(histogram) {
  const FLOOR = 3; // every family gets at least this many, even if rarely observed
  const cases = [];
  for (const family of SCORED_FAMILIES) {
    const bank = FIXTURE_BANK[family];
    const weight = bankWeight(histogram, family);
    // Proportional-ish: floor + one extra case per (weight/2), capped at bank
    // size. Coverage/divergence families always ship whole.
    const target = ALWAYS_ALL_FAMILIES.has(family)
      ? bank.length
      : Math.min(bank.length, Math.max(FLOOR, FLOOR + Math.floor(weight / 2)));
    for (const fixture of bank.slice(0, target)) {
      if (fixture.divergence) {
        // Divergence contracts score only their own family.
        cases.push({
          id: fixture.id,
          families: [family],
          command: fixture.command,
          divergence: fixture.divergence,
          expect: fixture.expect,
        });
        continue;
      }
      // Attach every scored family this fixture legitimately belongs to.
      const { families } = classify(fixture.command);
      const scored = SCORED_FAMILIES.filter((f) => f === family || mapsToScored(families, f));
      cases.push({ id: fixture.id, families: scored.length ? scored : [family], command: fixture.command });
    }
  }
  // Dedup by id (a fixture may match multiple families).
  const byId = new Map();
  for (const c of cases) {
    if (byId.has(c.id)) {
      const existing = byId.get(c.id);
      existing.families = [...new Set([...existing.families, ...c.families])];
    } else {
      byId.set(c.id, c);
    }
  }
  return [...byId.values()];
}

function mapsToScored(fineFamilies, scored) {
  const map = {
    quoting: ["quoting"],
    expansion: ["variableExpansion", "advancedParameterPattern", "glob"],
    pipeline: ["pipeline", "andOr", "semicolon"],
    redirection: ["redirection"],
    substitution: ["commandSubstitution", "arithmetic"],
    textProcessing: ["textProcessing"],
  };
  return fineFamilies.some((f) => map[scored]?.includes(f));
}

function fmt(mined) {
  const lines = [];
  lines.push("Flint corpus mining — both data roots");
  for (const r of mined.rootStats) {
    lines.push(`  ${r.label.padEnd(9)} ${r.logs} logs, ${r.invocations} run_command invocations  (${r.dir})`);
  }
  lines.push(`  total invocations: ${mined.totalInvocations}`);
  lines.push(`  unique commands:   ${mined.uniqueCommands}`);
  lines.push(`  bash-expressible (no PowerShell/DOS): ${mined.bashExpressible}`);
  lines.push(`  PowerShell-specific:                  ${mined.powershellSpecific}`);
  lines.push(`  DOS/CMD-specific:                     ${mined.dosSpecific}`);
  const dosVerbs = Object.entries(mined.dosVerbsByUniqueCommand).sort((a, b) => b[1] - a[1]);
  if (dosVerbs.length) {
    lines.push("  DOS verbs (unique / invocation-weighted):");
    for (const [verb, count] of dosVerbs) {
      const served = DOS_ALIASED_VERBS.includes(verb) ? "aliased" : "unsupported";
      lines.push(
        `    ${verb.padEnd(12)} ${String(count).padStart(3)} / ${mined.dosVerbsByInvocation[verb] ?? 0}  (${served})`,
      );
    }
  }
  lines.push("  construct histogram (unique / invocation-weighted):");
  for (const [family, count] of Object.entries(mined.uniqueHistogram).sort((a, b) => b[1] - a[1])) {
    lines.push(`    ${family.padEnd(24)} ${String(count).padStart(3)} / ${mined.invocationHistogram[family] ?? 0}`);
  }
  lines.push("  non-PowerShell candidate constructs (unique / invocation-weighted):");
  for (const [family, count] of Object.entries(mined.candidateUniqueHistogram).sort((a, b) => b[1] - a[1])) {
    lines.push(
      `    ${family.padEnd(24)} ${String(count).padStart(3)} / ${mined.candidateInvocationHistogram[family] ?? 0}`,
    );
  }
  lines.push("  observed forms (unique / invocation-weighted):");
  for (const form of Object.keys(OBSERVED_FORM_MATCHERS)) {
    lines.push(
      `    ${form.padEnd(24)} ${String(mined.observedFormsByUniqueCommand[form] ?? 0).padStart(3)} / ${mined.observedFormsByInvocation[form] ?? 0}` +
        `  (candidate ${mined.candidateFormsByUniqueCommand[form] ?? 0} / ${mined.candidateFormsByInvocation[form] ?? 0})`,
    );
  }
  lines.push("  text utility mentions (unique / invocation-weighted):");
  for (const utility of Object.keys(UTILITY_MATCHERS)) {
    lines.push(
      `    ${utility.padEnd(24)} ${String(mined.utilityMentionsByUniqueCommand[utility] ?? 0).padStart(3)} / ${mined.utilityMentionsByInvocation[utility] ?? 0}` +
        `  (candidate ${mined.candidateUtilityMentionsByUniqueCommand[utility] ?? 0} / ${mined.candidateUtilityMentionsByInvocation[utility] ?? 0})`,
    );
  }
  return lines.join("\n");
}

function selfTest() {
  assert.deepEqual(classify("printf '%s\\n' 'a|b;c'").families, ["quoting"]);
  assert(!classify("printf '%s\\n' '*.txt'").families.includes("glob"));
  assert(classify("printf '%s\\n' *.txt").families.includes("glob"));
  assert(classify("echo ${X%.txt}").families.includes("advancedParameterPattern"));
  assert(!classify("printf '%s\\n' '`literal`'").families.includes("backtickSubstitution"));
  assert(classify("echo `printf nested`").families.includes("backtickSubstitution"));
  assert(classify("Get-ChildItem | Select-Object Name").powershellSpecific);

  // Command-head inventory is quote-aware, unwraps only safe wrappers, and
  // never retains arguments or filesystem paths.
  assert.equal(normalizedExecutableHead("printf '%s\\n' hello"), "printf");
  assert.equal(normalizedExecutableHead("FOO=bar bun test"), "bun");
  assert.equal(normalizedExecutableHead("env FOO=bar timeout 5s bun test"), "bun");
  assert.equal(normalizedExecutableHead("printf hello | rg hello"), "printf");
  assert.equal(normalizedExecutableHead('"C:\\\\Program Files\\\\Tool.EXE" --secret value'), "tool");
  assert.equal(normalizedExecutableHead("Get-ChildItem | Select-Object Name"), "get-childitem");
  assert.equal(normalizedExecutableHead("$env:LIBCLANG_PATH=foo"), null);
  assert.equal(normalizedExecutableHead(""), null);
  assert.equal(normalizedExecutableHead("echo 'unterminated"), null);

  // Full-line head census. `normalizedExecutableHead` still answers "what led
  // this command"; `allExecutableHeads` answers "what did this command run",
  // which is the question the corpus is actually asked.
  assert.deepEqual(allExecutableHeads("printf hello | rg hello"), ["printf", "rg"]);
  assert.deepEqual(allExecutableHeads("npm run build || exit 1"), ["npm", "exit"]);
  assert.deepEqual(allExecutableHeads("cd src && cargo test; echo done"), ["cd", "cargo", "echo"]);
  // Deduped within a command: one command reached for grep, not two.
  assert.deepEqual(allExecutableHeads("grep a f | grep b"), ["grep"]);
  // Wrapper unwrapping and basename normalization apply per segment, not just
  // to the first one.
  assert.deepEqual(allExecutableHeads("echo x | env FOO=bar timeout 5s bun test"), ["echo", "bun"]);
  // Non-executable segments drop out without taking the rest of the line down.
  assert.deepEqual(allExecutableHeads("git log | $env:FOO | wc -l"), ["git", "wc"]);
  // A truncated preview still yields nothing rather than a guess.
  assert.deepEqual(allExecutableHeads("echo 'unterminated"), []);
  assert.deepEqual(allExecutableHeads(""), []);
  // `&` in a redirection is not a list separator. Splitting here reported 63
  // commands named "1" on the first honest run of this census.
  assert.deepEqual(allExecutableHeads("cargo test 2>&1 | rg fail"), ["cargo", "rg"]);
  assert.deepEqual(allExecutableHeads("node build.js >&2"), ["node"]);
  // A real background/list `&` still separates.
  assert.deepEqual(allExecutableHeads("bun dev & sleep 2"), ["bun", "sleep"]);
  assert.deepEqual(allExecutableHeads("cargo build && cargo test"), ["cargo"]);
  // Bare numbers are descriptors or exit codes, never commands.
  assert.deepEqual(allExecutableHeads("npm run build || exit 1"), ["npm", "exit"]);
  // Shell keywords lead segments without being programs.
  assert.deepEqual(allExecutableHeads("for f in *.rs; do rg TODO $f; done"), ["rg"]);
  assert.equal(normalizedExecutableHead("done"), null);

  // DOS-verb detection: leading verb of any top-level segment, and DOS-led
  // commands must not count as bash candidates.
  assert.equal(classify('move "a" "b"').dosVerb, "move");
  assert.equal(classify("dir E:\\x").dosVerb, "dir");
  assert.equal(classify("cd /d E:\\x && ren a.txt b.txt").dosVerb, "ren");
  assert.equal(classify("echo hello").dosVerb, null);
  assert.equal(classify("git commit -m 'move stuff'").dosVerb, null); // 'move' not leading
  assert(DOS_ALIASED_VERBS.includes("move"));
  assert(DOS_ALIASED_VERBS.includes("findstr")); // aliased to grep
  assert(!DOS_UNSUPPORTED_VERBS.includes("findstr"));
  assert(!DOS_LEADING_VERBS.has("type")); // reserved for bash `type`

  // findstr slash-flags are mined so the flag-shim decision has evidence.
  const findstrFlags = {};
  mineFlagUsage('findstr /I /S "foo" *.c', findstrFlags);
  assert.equal(findstrFlags.findstr["/I"], 1);
  assert.equal(findstrFlags.findstr["/S"], 1);

  const cases = selectCases({
    quoting: 10,
    variableExpansion: 10,
    pipeline: 10,
    redirection: 10,
    commandSubstitution: 10,
    textProcessing: 10,
  });
  assert.equal(new Set(cases.map((item) => item.id)).size, cases.length);
  assert(cases.some((item) => item.id === "command-substitution-backtick"));
  assert(cases.some((item) => item.id === "sed-substitute"));
  assert(cases.every((item) => !item.command.includes("sh -c")));
  assert(cases.every((item) => !OBSERVED_FORM_MATCHERS.advancedParameterPattern(item.command)));

  // Heavyweight closure: coverage families always ship whole, divergence
  // contracts carry their embedded expectation, and flag mining sees flags.
  assert.equal(
    cases.filter((item) => item.families.includes("coreutils")).length >= FIXTURE_BANK.coreutils.length,
    true,
  );
  const divergent = cases.filter((item) => item.divergence === "windows-paths");
  assert.equal(divergent.length, FIXTURE_BANK.windowsPaths.length);
  assert(divergent.every((item) => typeof item.expect?.stdout === "string"));
  const flagUsage = {};
  mineFlagUsage("curl -s -o out.html http://127.0.0.1:8000/x | xargs -n 1 echo", flagUsage);
  assert.equal(flagUsage.curl["-s"], 1);
  assert.equal(flagUsage.curl["-o"], 1);
  assert.equal(flagUsage.xargs["-n"], 1);
}

async function main() {
  if (process.argv.includes("--self-test")) {
    selfTest();
    console.log("flint-mine-corpus self-test passed");
    return;
  }
  const write = process.argv.includes("--write");
  const mined = await mine();
  console.log(fmt(mined));

  if (!write) {
    console.log("\n(report only — pass --write to regenerate corpus-v1.json + cases-v1.json)");
    return;
  }

  const cases = selectCases(mined.candidateInvocationHistogram);
  const familyCounts = {};
  for (const c of cases) for (const f of c.families) familyCounts[f] = (familyCounts[f] ?? 0) + 1;

  const corpus = {
    version: 1,
    frozenAt: new Date().toISOString().slice(0, 10),
    source: {
      dataRootsInspected: mined.rootStats.map((r) => r.label),
      rootStats: mined.rootStats.map(({ label, logs, invocations }) => ({ label, logs, invocations })),
      logsScanned: mined.rootStats.reduce((s, r) => s + r.logs, 0),
      totalRunCommandInvocations: mined.totalInvocations,
      uniqueCommands: mined.uniqueCommands,
      commandsWithoutPowerShellSpecificSignals: mined.bashExpressible,
      commandsWithPowerShellSpecificSignals: mined.powershellSpecific,
      commandsWithDosSpecificSignals: mined.dosSpecific,
      previewField: "targetView.commandPreview",
      dedupeKey: "toolCallId for invocations; commandPreview for unique commands",
      rawCommandsPersisted: false,
      minedBy: "scripts/flint-mine-corpus.mjs",
      notes:
        "Distribution mined from the backend's pre-sanitized commandPreview across BOTH data roots. " +
        "Raw command strings are never persisted or executed. Executed fixtures are inert, " +
        "tempdir-confined bash cases selected from a curated bank and weighted to the observed " +
        "invocation histogram (per-family floor applied). PowerShell signals are classification " +
        "evidence, not a claim that every remaining preview is valid bash.",
    },
    observed: {
      constructsByUniqueCommand: mined.uniqueHistogram,
      constructsByInvocation: mined.invocationHistogram,
      nonPowerShellCandidateConstructsByUniqueCommand: mined.candidateUniqueHistogram,
      nonPowerShellCandidateConstructsByInvocation: mined.candidateInvocationHistogram,
      formsByUniqueCommand: mined.observedFormsByUniqueCommand,
      formsByInvocation: mined.observedFormsByInvocation,
      nonPowerShellCandidateFormsByUniqueCommand: mined.candidateFormsByUniqueCommand,
      nonPowerShellCandidateFormsByInvocation: mined.candidateFormsByInvocation,
      textUtilityMentionsByUniqueCommand: mined.utilityMentionsByUniqueCommand,
      textUtilityMentionsByInvocation: mined.utilityMentionsByInvocation,
      nonPowerShellCandidateTextUtilityMentionsByUniqueCommand:
        mined.candidateUtilityMentionsByUniqueCommand,
      nonPowerShellCandidateTextUtilityMentionsByInvocation:
        mined.candidateUtilityMentionsByInvocation,
      // Heavyweight closure: observed flag usage per new builtin/alias so the
      // supported flag subsets stay evidence-driven.
      flagUsageByUtility: mined.flagUsageByUtility,
      // DOS-verb-led commands, split from the bash histogram (a DOS verb is not
      // bash). Counted so the alias/steer decision stays evidence-driven.
      dosVerbsByUniqueCommand: mined.dosVerbsByUniqueCommand,
      dosVerbsByInvocation: mined.dosVerbsByInvocation,
      commandHeadsByUniqueCommand: mined.commandHeadsByUniqueCommand,
    },
    oracleFixtures: {
      count: cases.length,
      familyCounts,
      provenance:
        "Inert hand-audited rewrites selected from a fixture bank using the observed invocation distribution; no mined preview is executed.",
      scopeDecisions: {
        advancedParameterPattern: {
          observedUniqueCommands: mined.observedFormsByUniqueCommand.advancedParameterPattern ?? 0,
          nonPowerShellCandidateUniqueCommands:
            mined.candidateFormsByUniqueCommand.advancedParameterPattern ?? 0,
          fixtures: 0,
          disposition: "deferred until corpus or feedback-loop evidence demands pattern semantics",
        },
        backtickSubstitution: {
          observedUniqueCommands: mined.observedFormsByUniqueCommand.backtickSubstitution ?? 0,
          nonPowerShellCandidateUniqueCommands:
            mined.candidateFormsByUniqueCommand.backtickSubstitution ?? 0,
          fixtures: cases.filter((item) => item.id === "command-substitution-backtick").length,
          disposition:
            "seeded design-surface case normalized to dollar-parenthesis command substitution by Flint",
        },
        shellDelegationShC: {
          observedUniqueCommands: mined.observedFormsByUniqueCommand.shellDelegationShC ?? 0,
          nonPowerShellCandidateUniqueCommands:
            mined.candidateFormsByUniqueCommand.shellDelegationShC ?? 0,
          fixtures: 0,
          disposition: "excluded because delegating to a host shell bypasses Flint's AST and broker boundary",
        },
        grepCount: {
          observedUniqueCommands: mined.observedFormsByUniqueCommand.grepCount,
          nonPowerShellCandidateUniqueCommands: mined.candidateFormsByUniqueCommand.grepCount,
          fixtures: cases.filter((item) => item.id === "pipeline-grep-count").length,
          disposition: "seeded common-option case supported by Flint's first-party grep subset",
        },
        powerShellSpecificSignals: {
          observedUniqueCommands: mined.powershellSpecific,
          fixtures: 0,
          disposition: "reported as migration demand, not scored as bash-language compatibility",
        },
        dosShellSignals: {
          observedUniqueCommands: mined.dosSpecific,
          byVerb: mined.dosVerbsByUniqueCommand,
          aliasedVerbs: DOS_ALIASED_VERBS,
          permanentlyOutOfScopeVerbs: DOS_PERMANENT_VERBS,
          unbuiltZeroDemandVerbs: DOS_UNBUILT_VERBS,
          fixtures: 0,
          disposition:
            "Aliased to coreutils by Flint (move/ren/rename/copy/del/erase/md/dir → " +
            "mv/cp/rm/mkdir/ls, findstr → grep with an /I,/N shim); see " +
            "docs/specs/flint-dos-verb-aliasing.md. Two tiers remain, neither a user TODO: " +
            "(1) PERMANENT by design — cmd/cmd.exe is shell delegation (denied like sh -c, would " +
            "bypass the AST gate) and cls is a live-screen op with no batch meaning; " +
            "(2) NOT BUILT, currently zero demand — rd/rmdir (→ rm -r) and xcopy/robocopy " +
            "(→ cp -r with a flag shim) are doable but unbuilt. The occurrence counter resurfaces " +
            "tier 2 automatically if usage appears, so it self-tracks rather than sitting on a " +
            "list. A DOS verb is a foreign shell, not deferred bash.",
        },
      },
    },
    compatibilityTarget: {
      global: 0.95,
      perConstructFloors: {
        quoting: 0.98,
        pipeline: 0.95,
        redirection: 0.95,
        substitution: 0.9,
        expansion: 0.9,
        textProcessing: 0.9,
        coreutils: 0.95,
        archive: 0.9,
        // Divergence contracts are exact: the case embeds the expectation.
        windowsPaths: 1.0,
        dosAliases: 1.0,
        digests: 1.0,
        // Coverage, not a sample: a builtin that ships must match bash.
        builtinCoverage: 0.95,
      },
    },
    authority: {
      languageSemantics: "GNU bash on Linux CI",
      windowsBoundarySemantics: "Git Bash on Windows CI or a versioned Flint contract fixture",
      divergences: {
        "windows-paths":
          "In an unquoted word, a token matching [A-Za-z]:\\ at word start is a Windows drive path; backslashes within that word are literal separators, not escapes. Quoted words keep exact POSIX semantics.",
      },
    },
  };

  await mkdir(OUT_DIR, { recursive: true });
  await writeFile(path.join(OUT_DIR, "corpus-v1.json"), JSON.stringify(corpus, null, 2) + "\n");
  await writeFile(path.join(OUT_DIR, "cases-v1.json"), JSON.stringify(cases, null, 2) + "\n");
  console.log(`\nwrote ${cases.length} inert cases and regenerated corpus-v1.json`);
  console.log("case family coverage:", JSON.stringify(familyCounts));
}

// Only run when invoked directly. The audit tooling imports `segmentWordLists`
// from here so a reconciliation uses this splitter itself rather than a
// reconstruction of it, and an import must not also mine the corpus.
if (import.meta.main) {
  main().catch((error) => {
    console.error(error);
    process.exit(1);
  });
}
