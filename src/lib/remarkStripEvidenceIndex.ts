interface AstNode {
  type: string;
  value?: string;
  children?: AstNode[];
  [key: string]: unknown;
}

/**
 * Remark plugin that removes the host-appended tool evidence index
 * ("[Tool evidence index — N operations, …]") from the user-facing render of an
 * assistant turn. That block is model-facing plumbing (chatHistoryStore §6.1):
 * it replays the turn's execution branch into model history so the model can
 * address durable tool output via read_tool_output. The Workspace SOURCES
 * panel and the tool timeline already present the same provenance to the user,
 * so the raw index is pure duplication in the bubble.
 *
 * The block is always the trailing paragraph of the turn content (the store
 * appends it after the answer), so the first matching paragraph ends the kept
 * prefix. The model payload path never runs through this plugin — it consumes
 * the composed content directly — so the evidence contract is untouched.
 */
const INDEX_HEADER_PREFIX = "[Tool evidence index —";

function isEvidenceIndexParagraph(node: AstNode): boolean {
  if (node.type !== "paragraph" || !Array.isArray(node.children)) return false;
  const firstText = node.children.find(
    (child) => child && child.type === "text" && typeof child.value === "string",
  );
  return (
    !!firstText &&
    typeof (firstText as AstNode).value === "string" &&
    ((firstText as AstNode).value as string).trimStart().startsWith(INDEX_HEADER_PREFIX)
  );
}

export function remarkStripEvidenceIndex() {
  return (tree: AstNode) => {
    if (!Array.isArray(tree.children)) return;
    const kept: AstNode[] = [];
    for (const child of tree.children) {
      if (isEvidenceIndexParagraph(child)) break;
      kept.push(child);
    }
    tree.children = kept;
  };
}
