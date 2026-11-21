import { createParser } from "@openuidev/lang-core";
import type { InferenceStreamRun } from "../stores/inferenceStreamStore";

export const OPENUI_REPAIR_STATE_KEY = "__codeDwellerOpenUIRepair";
export type OpenUIRepairRecord = {
  fingerprint: string;
  status: "attempted" | "repaired" | "failed";
  statementId: string;
  replacement?: string;
};

type Node = {
  type?: string;
  typeName?: string;
  statementId?: string;
  props?: Record<string, unknown>;
};
type ComponentLibrary = {
  root: string | undefined;
  toJSONSchema: () => unknown;
  components: Record<string, { props?: {
    safeParse: (value: unknown) => { success: boolean; error?: { issues: Array<{ path: PropertyKey[]; message: string }> } };
    shape?: Record<string, { safeParse: (value: unknown) => { success: boolean } }>;
  } }>;
};
export type OpenUIFailure = { statementId: string; component: string; property: string; reason: string };

/**
 * Older generated answers used literal null for optional subtitle/subtext,
 * and sometimes passed a boolean as SnippetCardBlock's second argument
 * (responsive, now the third argument after layout). Normalize these exact
 * legacy forms before schema validation. Never coerce unrelated invalid props,
 * required fields, dynamic expressions, or strings containing "null".
 *
 * Work on a display-only source copy: saved model text and its fingerprint
 * must remain unchanged. The validator and renderer use the same copy.
 */
export function normalizeOpenUIOptionalText(source: string, library: ComponentLibrary): string {
  if (!source.includes("null") && !source.includes("SnippetCardBlock")) return source;
  const indexes = new Map<string, Set<number>>();
  for (const [component, definition] of Object.entries(library.components)) {
    const shape = definition.props?.shape;
    if (!shape) continue;
    const accepted = new Set<number>();
    Object.entries(shape).forEach(([name, schema], index) => {
      if ((name === "subtitle" || name === "subtext") &&
          schema.safeParse(undefined).success && schema.safeParse("").success &&
          !schema.safeParse(null).success) accepted.add(index);
    });
    if (accepted.size) indexes.set(component, accepted);
  }
  const snippetShape = library.components.SnippetCardBlock?.props?.shape;
  const acceptsLegacySnippetBoolean = Boolean(
    snippetShape?.layout?.safeParse("grid").success &&
    !snippetShape?.layout?.safeParse(true).success &&
    snippetShape?.responsive?.safeParse(true).success &&
    snippetShape?.responsive?.safeParse(false).success,
  );
  if (!indexes.size && !acceptsLegacySnippetBoolean) return source;

  // Find component calls and split positional arguments without matching
  // text inside quoted strings or confusing nested calls/arrays/objects.
  const skipString = (from: number): number => {
    let at = from + 1;
    while (at < source.length) {
      if (source[at] === "\\") { at += 2; continue; }
      if (source[at++] === '"') break;
    }
    return at;
  };
  const replacements: Array<{ start: number; end: number; text: string }> = [];
  const readArgs = (open: number): Array<{ start: number; end: number }> | null => {
    const closers = [")"];
    const args: Array<{ start: number; end: number }> = [];
    let start = open + 1;
    for (let at = start; at < source.length; at++) {
      const char = source[at];
      if (char === '"') { at = skipString(at) - 1; continue; }
      if (char === "(" || char === "[" || char === "{") {
        closers.push(char === "(" ? ")" : char === "[" ? "]" : "}");
      } else if (char === closers[closers.length - 1]) {
        closers.pop();
        if (!closers.length) {
          if (source.slice(start, at).trim() || args.length) args.push({ start, end: at });
          return args;
        }
      } else if (char === "," && closers.length === 1) {
        args.push({ start, end: at });
        start = at + 1;
      }
    }
    return null;
  };
  for (let at = 0; at < source.length;) {
    if (source[at] === '"') { at = skipString(at); continue; }
    if (!/[A-Za-z_]/.test(source[at]!)) { at++; continue; }
    const start = at++;
    while (at < source.length && /[A-Za-z_0-9]/.test(source[at]!)) at++;
    const component = source.slice(start, at);
    const optional = indexes.get(component);
    const legacySnippet = acceptsLegacySnippetBoolean && component === "SnippetCardBlock";
    if ((!optional && !legacySnippet) || (start > 0 && /[\w.@$]/.test(source[start - 1]!))) continue;
    let open = at;
    while (open < source.length && /\s/.test(source[open]!)) open++;
    if (source[open] !== "(") continue;
    const args = readArgs(open);
    if (!args) continue;
    for (const index of optional ?? []) {
      const arg = args[index];
      if (arg && source.slice(arg.start, arg.end).trim() === "null") {
        const offset = source.slice(arg.start, arg.end).indexOf("null");
        replacements.push({ start: arg.start + offset, end: arg.start + offset + 4, text: '""' });
      }
    }
    // The historical two-argument form meant (items, responsive). Preserve
    // that boolean, supplying the only valid current layout in memory.
    if (legacySnippet && args.length === 2) {
      const arg = args[1]!;
      const value = source.slice(arg.start, arg.end).trim();
      if (value === "true" || value === "false") {
        replacements.push({ start: arg.start, end: arg.end, text: ` "grid", ${value}` });
      }
    }
  }
  let result = source;
  for (const { start, end, text } of replacements.reverse()) {
    result = result.slice(0, start) + text + result.slice(end);
  }
  return result;
}

export function openUIFingerprint(source: string): string {
  // Non-security checksum: binds a persisted display repair to the exact
  // model-authored source, so edits/regenerations cannot reuse stale results.
  let hash = 2166136261;
  for (let i = 0; i < source.length; i++) {
    hash = Math.imul(hash ^ source.charCodeAt(i), 16777619);
  }
  return `${source.length}:${(hash >>> 0).toString(16)}`;
}

/** Zod is the same per-component schema used by the actual renderer. Inspect
 * the parsed AST before rendering; the parser alone accepts some malformed
 * expressions as dynamic props even when a component cannot use them. */
export function findOpenUIFailures(source: string, library: ComponentLibrary): OpenUIFailure[] {
  if (!library.root) return [];
  const parsed = createParser(library.toJSONSchema() as Parameters<typeof createParser>[0], library.root)
    .parse(normalizeOpenUIOptionalText(source, library));
  const failures: OpenUIFailure[] = [];
  const visited = new Set<unknown>();
  const isDynamic = (value: unknown): boolean => {
    if (!value || typeof value !== "object") return false;
    if (Array.isArray(value)) return value.some(isDynamic);
    const record = value as Record<string, unknown>;
    return typeof record.k === "string" || record.type === "element" ||
      Object.values(record).some(isDynamic);
  };
  function inspect(value: unknown): void {
    if (!value || typeof value !== "object" || visited.has(value)) return;
    visited.add(value);
    if (Array.isArray(value)) { value.forEach(inspect); return; }
    const node = value as Node;
    if (node.type === "element" && node.typeName && node.props) {
      const component = library.components[node.typeName];
      const validation = component?.props?.safeParse(node.props);
      if (validation && !validation.success && node.statementId) {
        for (const issue of validation.error?.issues ?? []) {
          const path = issue.path.map(String);
          // Nested component slots contain AST nodes, not raw Zod values.
          // Their own nodes are validated separately; don't misdiagnose them.
          const field = path[0];
          if (!field || ["children", "items", "content"].includes(field)) continue;
          const offending = path.reduce<unknown>((current, part) =>
            current && typeof current === "object" ? (current as Record<string, unknown>)[part] : undefined, node.props);
          // Legitimate reactive expressions are resolved by OpenUI at runtime.
          // A numeric member lookup (e.g. -73. स9588) is not a valid
          // coordinate or numeric literal and must never be guessed.
          if (isDynamic(node.props[field]) &&
              !(offending && typeof offending === "object" &&
                (offending as { k?: string }).k === "Member" &&
                (offending as { obj?: { k?: string } }).obj?.k === "Num")) continue;
          failures.push({
            statementId: node.statementId,
            component: node.typeName,
            property: path.join("."),
            reason: issue.message,
          });
        }
      }
      // The map's schema validates individual coordinate values, while its
      // renderer also requires equal-length arrays. Catch that cross-field
      // failure here so it cannot silently disappear.
      if (node.typeName === "GeoMap" && node.statementId) {
        const { labels, latitudes, longitudes, details } = node.props;
        if (Array.isArray(labels) && Array.isArray(latitudes) && Array.isArray(longitudes) &&
            (labels.length !== latitudes.length || labels.length !== longitudes.length ||
              (details !== undefined && Array.isArray(details) && details.length !== labels.length))) {
          failures.push({
            statementId: node.statementId, component: "GeoMap",
            property: "locations", reason: "Map labels and coordinates must have matching array lengths",
          });
        }
      }
      Object.values(node.props).forEach(inspect);
      return;
    }
    Object.values(value).forEach(inspect);
  }
  inspect(parsed.root);
  // The OpenUI parser reports malformed positional arguments even when it
  // cannot retain them as valid AST properties. Zod traversal alone misses
  // those failures (notably SnippetCardBlock layout=true and required nulls).
  for (const error of parsed.meta.errors) {
    if ((error.code !== "type-mismatch" && error.code !== "null-required") ||
        !error.statementId || !error.component || !error.path) continue;
    const property = error.path.replace(/^\//, "").replace(/\//g, ".");
    if (!failures.some((failure) => failure.statementId === error.statementId &&
        failure.component === error.component && failure.property === property)) {
      failures.push({
        statementId: error.statementId,
        component: error.component,
        property,
        reason: error.message,
      });
    }
  }
  return failures;
}

export function replaceOpenUIStatement(source: string, statementId: string, replacement: string): string | null {
  if (!/^[A-Za-z_$][\w$]*$/.test(statementId) || replacement.length > 8000) return null;
  const original = source.split(/\r?\n/);
  const pos = original.findIndex((line) => line.trimStart().startsWith(`${statementId} =`));
  const candidate = replacement.trim().replace(/^\x60{3}(?:openui)?\s*\n/i, "").replace(/\n\x60{3}$/, "").trim();
  if (pos < 0 || candidate.includes("\n") || !candidate.startsWith(`${statementId} = `)) return null;
  const next = [...original];
  next[pos] = candidate;
  return next.join("\n");
}

export function repairPrompt(source: string, failure: OpenUIFailure): Array<{ role: "system" | "user"; content: string }> {
  const original = source.split(/\r?\n/).find((line) => line.trimStart().startsWith(`${failure.statementId} =`)) ?? "";
  return [
    { role: "system", content: "Repair exactly one invalid OpenUI Lang component assignment. Return ONE single-line assignment, no Markdown, no fences, no explanation, no other statements. Preserve the component name, number and order of data points and all correct values. For an invalid geographic coordinate, use a verified value already available in the assignment or context; if you cannot establish the correct value, return UNREPAIRABLE. Never invent a coordinate, source, image, or rating." },
    { role: "user", content: `Component: ${failure.component}\nStatement: ${failure.statementId}\nInvalid property: ${failure.property}\nValidation: ${failure.reason}\nOriginal assignment:\n${original}\n\nRespond with only the corrected assignment. Do not rewrite any other part of the answer.` },
  ];
}

export function validateOpenUIRepair(
  source: string, failure: OpenUIFailure, response: string, library: ComponentLibrary,
): string | null {
  // A repair can fix a specific field, not replace a map/chart with a
  // different widget, alter established data, or insert new actions.
  if (failure.property === "locations" || !library.root) return null;
  const replaced = replaceOpenUIStatement(source, failure.statementId, response);
  if (!replaced || replaced === source) return null;
  const parser = createParser(library.toJSONSchema() as Parameters<typeof createParser>[0], library.root);
  const findTarget = (value: unknown): Node | undefined => {
    if (!value || typeof value !== "object") return undefined;
    if (Array.isArray(value)) {
      for (const item of value) {
        const found = findTarget(item);
        if (found) return found;
      }
      return undefined;
    }
    const node = value as Node;
    if (node.type === "element" && node.statementId === failure.statementId) return node;
    for (const child of Object.values(node)) {
      const found = findTarget(child);
      if (found) return found;
    }
    return undefined;
  };
  const oldNode = findTarget(parser.parse(source).root);
  const newNode = findTarget(parser.parse(replaced).root);
  if (!oldNode?.props || !newNode?.props || newNode.typeName !== oldNode.typeName) return null;
  const oldProps = JSON.parse(JSON.stringify(oldNode.props)) as Record<string, unknown>;
  const newProps = JSON.parse(JSON.stringify(newNode.props)) as Record<string, unknown>;
  const removePath = (props: Record<string, unknown>): void => {
    const parts = failure.property.split(".");
    let current: unknown = props;
    for (const part of parts.slice(0, -1)) {
      current = current && typeof current === "object" ? (current as Record<string, unknown>)[part] : undefined;
    }
    if (current && typeof current === "object") delete (current as Record<string, unknown>)[parts[parts.length - 1]!];
  };
  removePath(oldProps);
  removePath(newProps);
  if (JSON.stringify(oldProps) !== JSON.stringify(newProps)) return null;
  const remaining = findOpenUIFailures(replaced, library);
  if (remaining.some((item) => item.statementId === failure.statementId)) return null;
  // If replacement introduced a new failure anywhere else, reject it.
  const before = findOpenUIFailures(source, library);
  if (remaining.some((item) => !before.some((old) =>
    old.statementId === item.statementId && old.property === item.property))) return null;
  return replaced;
}

export function repairResponseText(run: Pick<InferenceStreamRun, "content">): string {
  return run.content.trim();
}
