import type { CSSProperties } from "react";
import { oneDark } from "react-syntax-highlighter/dist/esm/styles/prism";

// Chalk-on-stone syntax palette: oneDark's structure with token colors pulled
// from the cave-wall brand sheet (chalk purple / blue / green / orange / pink).
const chalk = {
  purple: "#c08fe0",
  blue: "#5fa8dc",
  teal: "#57b0a8",
  green: "#6ec495",
  orange: "#e8a45c",
  pink: "#d878a8",
  gold: "#dcbd6e",
  grey: "#8d8371",
  text: "#e7e5e0",
};

const base = oneDark as Record<string, CSSProperties>;

function tint(names: string[], color: string): Record<string, CSSProperties> {
  const out: Record<string, CSSProperties> = {};
  for (const name of names) {
    out[name] = { ...(base[name] ?? {}), color };
  }
  return out;
}

export const chalkDark: Record<string, CSSProperties> = {
  ...base,
  'code[class*="language-"]': { ...base['code[class*="language-"]'], color: chalk.text },
  'pre[class*="language-"]': { ...base['pre[class*="language-"]'], color: chalk.text, background: "transparent" },
  ...tint(["comment", "prolog", "cdata"], chalk.grey),
  ...tint(["doctype", "punctuation"], "#a49a87"),
  ...tint(["keyword", "atrule", "important"], chalk.purple),
  ...tint(["string", "char", "attr-value", "regex", "url"], chalk.orange),
  ...tint(["function", "selector", "inserted"], chalk.blue),
  ...tint(["number", "boolean", "constant", "symbol"], chalk.green),
  ...tint(["operator", "entity", "deleted"], chalk.pink),
  ...tint(["class-name", "maybe-class-name", "builtin"], chalk.gold),
  ...tint(["property", "attr-name", "variable", "tag"], chalk.teal),
};
