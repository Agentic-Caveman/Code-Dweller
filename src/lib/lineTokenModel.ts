import { refractor } from "refractor";
import jsx from "refractor/jsx";
import tsx from "refractor/tsx";

refractor.register(jsx);
refractor.register(tsx);

export interface LineToken {
  text: string;
  className?: string;
  /**
   * A literal colour, used by tokens that came from the shared Shiki
   * highlighter rather than from refractor's class names. Takes precedence
   * over `className` so one surface can render either source.
   */
  color?: string;
}

export type TokenLine = LineToken[];

interface HastText {
  type: "text";
  value: string;
}

interface HastElement {
  type: "element";
  properties?: { className?: string[] };
  children: HastNode[];
}

type HastNode = HastText | HastElement | { type: string };

/**
 * Tokenize a whole file once and split the token stream into per-line token
 * arrays. Whole-file tokenization is required for correctness (template
 * literals, block comments, and JSX spans cross line boundaries); the split
 * exists so a virtualized surface can render only the visible lines.
 */
export function highlightLines(code: string, language: string): TokenLine[] {
  const normalized = code.replace(/\r\n/g, "\n");
  if (!language || language === "text" || !refractor.registered(language)) {
    return normalized.split("\n").map((text) => (text.length > 0 ? [{ text }] : []));
  }

  const lines: TokenLine[] = [[]];
  const pushText = (value: string, className?: string) => {
    const parts = value.split("\n");
    for (let i = 0; i < parts.length; i++) {
      if (i > 0) lines.push([]);
      if (parts[i].length > 0) lines[lines.length - 1].push({ text: parts[i], className });
    }
  };

  const walk = (nodes: HastNode[], inherited?: string) => {
    for (const node of nodes) {
      if (node.type === "text") {
        pushText((node as HastText).value, inherited);
      } else if (node.type === "element") {
        const element = node as HastElement;
        const own = (element.properties?.className ?? []).filter((name) => name !== "token").join(" ");
        const merged = [inherited, own].filter(Boolean).join(" ") || undefined;
        walk(element.children, merged);
      }
    }
  };

  try {
    walk(refractor.highlight(normalized, language).children as HastNode[]);
  } catch {
    return normalized.split("\n").map((text) => (text.length > 0 ? [{ text }] : []));
  }
  return lines;
}

/** Longest line length in characters, used to give the horizontal scroll area a stable width. */
export function maxLineLength(lines: TokenLine[]): number {
  let max = 0;
  for (const line of lines) {
    let length = 0;
    for (const token of line) length += token.text.length;
    if (length > max) max = length;
  }
  return max;
}
