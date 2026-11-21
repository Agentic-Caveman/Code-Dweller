/** Reconstruct file references when copying a selection from rendered chat.
 * The full source destination stays in an attribute even when the visible
 * label is shortened. Ordinary selections without references use the native
 * clipboard behavior. */
export function citationSelectionMarkdown(selection: Selection | null): string | null {
  if (!selection || selection.isCollapsed || selection.rangeCount !== 1) return null;
  const fragment = selection.getRangeAt(0).cloneContents();
  if (!fragment.querySelector("[data-source-markdown]")) return null;
  const render = (node: Node): string => {
    if (node.nodeType === Node.TEXT_NODE) return node.textContent ?? "";
    if (node.nodeType !== Node.ELEMENT_NODE && node.nodeType !== Node.DOCUMENT_FRAGMENT_NODE) return "";
    const element = node as Element;
    if (node.nodeType === Node.ELEMENT_NODE) {
      const authored = element.getAttribute("data-source-markdown");
      if (authored !== null) return authored;
    }
    const children = Array.from(node.childNodes).map(render).join("");
    if (node.nodeType === Node.DOCUMENT_FRAGMENT_NODE) return children;
    switch (element.tagName) {
      case "BR": return "\n";
      case "P": return children + "\n\n";
      case "LI": return "- " + children.trim() + "\n";
      case "H1": return "# " + children + "\n\n";
      case "H2": return "## " + children + "\n\n";
      case "H3": return "### " + children + "\n\n";
      case "STRONG": case "B": return "**" + children + "**";
      case "EM": case "I": return "*" + children + "*";
      case "CODE": return "`" + children + "`";
      case "PRE": return "```\n" + (element.textContent ?? "") + "\n```\n\n";
      default: return children;
    }
  };
  return render(fragment).replace(/\n{3,}/g, "\n\n").trim();
}
