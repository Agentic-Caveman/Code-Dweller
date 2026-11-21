import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { citationSelectionMarkdown } from "./citationSelectionClipboard";

const nodeTypes = { ELEMENT_NODE: 1, TEXT_NODE: 3, DOCUMENT_FRAGMENT_NODE: 11 };
beforeEach(() => vi.stubGlobal("Node", nodeTypes));
afterEach(() => vi.unstubAllGlobals());

type Fixture = { nodeType: number; tagName?: string; textContent?: string; childNodes: Fixture[];
  getAttribute?: (name: string) => string | null; querySelector?: (selector: string) => unknown };
const txt = (textContent: string): Fixture => ({ nodeType: 3, textContent, childNodes: [] });
const el = (tagName: string, childNodes: Fixture[], copy?: string): Fixture => ({
  nodeType: 1, tagName, childNodes, getAttribute: (name) => name === "data-source-markdown" ? copy ?? null : null,
});
const selection = (elements: Fixture[], hasReference = true) => ({
  isCollapsed: false, rangeCount: 1,
  getRangeAt: () => ({ cloneContents: () => ({
    nodeType: 11, childNodes: elements,
    querySelector: () => hasReference ? {} : null,
  }) }),
}) as unknown as Selection;

test("selection copy restores original complete file citation, not the shortened chip label", () => {
  const link = el("A", [txt("boot.rs")], "[boot.rs](src-tauri/src/boot.rs:42)");
  expect(citationSelectionMarkdown(selection([el("P", [txt("Changed "), link, txt(" today.")])])))
    .toBe("Changed [boot.rs](src-tauri/src/boot.rs:42) today.");
});

test("inline path references remain backticked while ordinary emphasis survives", () => {
  const code = el("A", [el("CODE", [txt("docs/report.md")])], "`docs/report.md`");
  expect(citationSelectionMarkdown(selection([el("P", [el("STRONG", [txt("Read ")]), code])])))
    .toBe("**Read **`docs/report.md`");
});

test("ordinary selection without a file chip does not override native copy", () => {
  expect(citationSelectionMarkdown(selection([el("P", [txt("ordinary text")])], false))).toBeNull();
});
