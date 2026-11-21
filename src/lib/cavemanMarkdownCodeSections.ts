/**
 * Split standalone fenced code sections from OpenUI's Markdown fields.
 * The surrounding text still goes through the official OpenUI Markdown
 * renderer (links, citations, tables, math, etc. are untouched); only complete
 * top-level fences are routed through Code Dweller's shared Shiki code block.
 * Nested / incomplete fences stay with the vendor Markdown renderer.
 */
export type MarkdownCodeSection =
  | { kind: "markdown"; text: string }
  | { kind: "code"; language: string; code: string };

export function splitStandaloneMarkdownCode(text: string): MarkdownCodeSection[] {
  const result: MarkdownCodeSection[] = [];
  const opening = /^[ \t]{0,3}(`{3,}|~{3,})([^\r\n]*)\r?\n/gm;
  let last = 0;
  let match: RegExpExecArray | null;
  while ((match = opening.exec(text)) !== null) {
    const fence = match[1];
    const afterOpen = opening.lastIndex;
    const closing = new RegExp(`^[ \\t]{0,3}${fence[0]}{${fence.length},}[ \\t]*$`, "gm");
    closing.lastIndex = afterOpen;
    const end = closing.exec(text);
    if (!end) break;
    if (match.index > last) result.push({ kind: "markdown", text: text.slice(last, match.index) });
    result.push({
      kind: "code",
      language: match[2].trim().split(/\s+/)[0] || "text",
      code: text.slice(afterOpen, end.index).replace(/\r?\n$/, ""),
    });
    last = closing.lastIndex;
    opening.lastIndex = last;
  }
  if (last < text.length || !result.length) result.push({ kind: "markdown", text: text.slice(last) });
  return result;
}
